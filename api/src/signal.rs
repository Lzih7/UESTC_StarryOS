use core::sync::atomic::Ordering;

use alloc::{format, string::String, vec};
use axerrno::{LinuxError, LinuxResult};
use axfs_ng::{FS_CONTEXT, FileFlags, OpenOptions};
use axhal::{
    arch::TrapFrame,
    paging::PageSize,
    trap::{POST_TRAP, register_trap_handler},
};
use axprocess::{Process, ProcessGroup, Thread};
use axsignal::{SignalInfo, SignalOSAction, SignalSet};
use axtask::current;
use starry_core::{
    mm::access_user_memory,
    task::{ProcessData, StarryTaskExt, ThreadData, core_pattern},
};

use crate::do_exit;

fn format_core_dump_path(pattern: &str, pid: u32) -> String {
    pattern.replace("%p", &format!("{pid}"))
}

fn encode_signaled_wait_status(signo: axsignal::Signo, dumped_core: bool) -> i32 {
    // 中文注释：`wait()/waitpid()` 返回给父进程的是 wait status，而不是 shell 常见的
    // 128+signo 约定。低 7 位是信号号，bit7 才表示 core dump。
    (signo as i32) | ((dumped_core as i32) << 7)
}

fn write_core_dump() -> LinuxResult<()> {
    let curr = current();
    let ext = StarryTaskExt::of(&curr);
    let process = ext.thread.process();
    let Some(proc_data) = process.data::<ProcessData>() else {
        return Err(LinuxError::EINVAL);
    };
    let dump_ranges = proc_data.madvise_dodump_ranges.read().clone();
    // 中文注释：当前 core dump 仅按 `MADV_DODUMP` 记录的区间导出内容。
    // 如果没有任何可导出区间，就直接短路，避免像 lmbench `lat_sig_prot`
    // 这类只关心信号退出语义的场景额外走一遍 VFS/FD 慢路径。
    if dump_ranges.is_empty() {
        return Ok(());
    }

    let path = format_core_dump_path(&core_pattern(), process.pid());
    let file = OpenOptions::new()
        .create(true)
        .truncate(true)
        .write(true)
        .open(&FS_CONTEXT.lock(), path.as_str())?
        .into_file()?;
    let file = file.access(FileFlags::WRITE)?;
    let aspace = proc_data.aspace.lock();
    let mut offset = 0u64;

    for (start, end) in dump_ranges {
        if start >= end {
            continue;
        }
        let mut buf = vec![0u8; end - start];
        aspace
            .read(memory_addr::VirtAddr::from(start), PageSize::Size4K, &mut buf)
            .map_err(|_| LinuxError::ENOMEM)?;
        offset += file.write_at(&buf, offset)? as u64;
    }

    Ok(())
}

pub fn check_signals(tf: &mut TrapFrame, restore_blocked: Option<SignalSet>) -> bool {
    let curr = current();
    let ext = StarryTaskExt::of(&curr);
    let Some((sig, os_action)) = access_user_memory(|| {
        ext
            .thread_data()
            .signal
            .check_signals(tf, restore_blocked)
    }) else {
        return false;
    };

    let signo = sig.signo();
    match os_action {
        SignalOSAction::Terminate => {
            do_exit(encode_signaled_wait_status(signo, false), true);
        }
        SignalOSAction::CoreDump => {
            if let Err(err) = write_core_dump() {
                warn!("write core dump failed: {:?}", err);
            }
            do_exit(encode_signaled_wait_status(signo, true), true);
        }
        SignalOSAction::Stop => {
            let curr = current();
            let process = StarryTaskExt::of(&curr).thread.process();
            let Some(proc_data) = process.data::<ProcessData>() else {
                do_exit(1, true);
            };

            // 中文注释：先把 stop 事件记到进程上，再唤醒父进程里的 waitpid。
            proc_data.mark_stopped(signo);
            if let Some(parent) = process.parent()
                && let Some(parent_data) = parent.data::<ProcessData>()
            {
                parent_data.child_exit_wq.notify_all(false);
            }

            // 中文注释：停止态不仅会被 `SIGCONT` 恢复，也必须能继续观察到
            // `SIGKILL` / `SIGTERM` 这类后续信号；否则线程会永远睡在 stop_wq 里。
            loop {
                proc_data.stop_wq.wait_until(|| !proc_data.is_stopped() || have_signals());
                if !proc_data.is_stopped() {
                    break;
                }
                if check_signals(tf, None) {
                    return true;
                }
            }
        }
        SignalOSAction::Continue => {
            let curr = current();
            let process = StarryTaskExt::of(&curr).thread.process();
            if let Some(proc_data) = process.data::<ProcessData>() {
                proc_data.resume_stopped();
            }
        }
        SignalOSAction::Handler => {
            // 中文注释：记录这次进入用户态 handler 的信号号，供后续
            // `sigreturn()` 判断是否要跳过一次”同信号立即重入”的检查。
            ext.thread_data()
                .current_handler_signo
                .store(signo as u32, Ordering::SeqCst);
            // 中文注释：高頻 signal 场景（lmbench lat_prot）不给调度器
            // 和 timer 处理留空隙会导致 QEMU 静默退出。显式处理过期
            // 定时器后再让出 CPU。
            #[cfg(target_arch = "riscv64")]
            {
                axtask::timers::check_events();
                axtask::yield_now();
            }
        }
    }
    true
}

pub fn have_signals() -> bool {
    let curr = current();
    let ext = StarryTaskExt::of(&curr);
    // 检查线程级 pending 信号
    if !ext.thread_data().signal.pending().is_empty() {
        return true;
    }
    // 中文注释：`send_signal_process` 只往进程级 signal manager 投递信号，
    // 不直接投给每个线程。hackbench 的 worker 线程阻塞在 pipe wait 里时，
    // 如果只查线程级 pending，`kill -2` 永远看不到信号。这里补齐进程级检查，
    // 配合 pipe 条件里的 `have_signals()`，让 kill 能及时终止所有阻塞线程。
    if !ext.process_data().signal.pending().is_empty() {
        return true;
    }
    false
}

#[register_trap_handler(POST_TRAP)]
fn post_trap_callback(tf: &mut TrapFrame, from_user: bool) {
    if !from_user {
        return;
    }
    let curr = current();
    if StarryTaskExt::of(&curr)
        .thread_data()
        .block_next_signal_check
        .swap(false, Ordering::SeqCst)
    {
        return;
    }

    check_signals(tf, None);
}

pub fn send_signal_thread(thr: &Thread, sig: SignalInfo) -> LinuxResult<()> {
    let Some(thread_data) = thr.data::<ThreadData>() else {
        return Err(LinuxError::EPERM);
    };
    thread_data.signal.send_signal(sig);
    if let Some(proc) = thr.process().data::<ProcessData>() {
        // 中文注释：被 stop 住的线程不在 signal wait queue 上睡眠，这里额外把
        // stop_wq 唤醒一次，让它重新进入 `check_signals()` 观察新到达的信号。
        proc.stop_wq.notify_all(false);
    }
    Ok(())
}

pub fn send_signal_process(proc: &Process, sig: SignalInfo) -> LinuxResult<()> {
    let Some(proc_data) = proc.data::<ProcessData>() else {
        return Err(LinuxError::EPERM);
    };
    if sig.signo() == axsignal::Signo::SIGCONT {
        proc_data.resume_stopped();
    }
    proc_data.signal.send_signal(sig);
    proc_data.stop_wq.notify_all(false);
    Ok(())
}

pub fn send_signal_process_group(pg: &ProcessGroup, sig: SignalInfo) -> LinuxResult<()> {
    for proc in pg.processes() {
        send_signal_process(&proc, sig.clone())?;
    }
    Ok(())
}
