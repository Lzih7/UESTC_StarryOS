use core::sync::atomic::{AtomicBool, Ordering};

use alloc::{format, string::String, vec};
use axerrno::{LinuxError, LinuxResult};
use axfs_ng::{FS_CONTEXT, FileFlags, OpenOptions};
use axhal::{
    arch::TrapFrame,
    paging::PageSize,
    trap::{POST_TRAP, register_trap_handler},
};
use axprocess::{Process, ProcessGroup, Thread};
use axsignal::{SignalInfo, SignalOSAction, SignalSet, Signo};
use axtask::current;
use starry_core::{
    mm::access_user_memory,
    task::{ProcessData, StarryTaskExt, ThreadData, core_pattern},
};

use crate::do_exit;

fn format_core_dump_path(pattern: &str, pid: u32) -> String {
    pattern.replace("%p", &format!("{pid}"))
}

fn write_core_dump() -> LinuxResult<()> {
    let curr = current();
    let ext = StarryTaskExt::of(&curr);
    let process = ext.thread.process();
    let Some(proc_data) = process.data::<ProcessData>() else {
        return Err(LinuxError::EINVAL);
    };

    let path = format_core_dump_path(&core_pattern(), process.pid());
    let file = OpenOptions::new()
        .create(true)
        .truncate(true)
        .write(true)
        .open(&FS_CONTEXT.lock(), path.as_str())?
        .into_file()?;
    let file = file.access(FileFlags::WRITE)?;
    let dump_ranges = proc_data.madvise_dodump_ranges.read().clone();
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
            force_exit_current(signo);
        }
        SignalOSAction::CoreDump => {
            match write_core_dump() {
                Ok(()) => do_exit(signo as i32 | 0x80, true),
                Err(err) => {
                    warn!("write core dump failed: {:?}", err);
                    force_exit_current(signo);
                }
            }
        }
        SignalOSAction::Stop => {
            let curr = current();
            let process = StarryTaskExt::of(&curr).thread.process();
            let Some(proc_data) = process.data::<ProcessData>() else {
                do_exit(1 << 8, true);
            };

            // 中文注释：先把 stop 事件记到进程上，再唤醒父进程里的 waitpid。
            proc_data.mark_stopped(signo);
            if let Some(parent) = process.parent()
                && let Some(parent_data) = parent.data::<ProcessData>()
            {
                parent_data.child_exit_wq.notify_all(false);
            }

            // 中文注释：这里做一个最小 stop/continue 语义，当前线程会一直睡到
            // `SIGCONT` 把 stopped 状态清掉为止，满足 waitpid08/13 的需求。
            proc_data.stop_wq.wait_until(|| !proc_data.is_stopped());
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
            // `sigreturn()` 判断是否要跳过一次“同信号立即重入”的检查。
            ext.thread_data()
                .current_handler_signo
                .store(signo as u32, Ordering::SeqCst);
        }
    }
    true
}

pub fn have_signals() -> bool {
    !StarryTaskExt::of(&current())
        .thread_data()
        .signal
        .pending()
        .is_empty()
}

pub static BLOCK_NEXT_SIGNAL_CHECK: AtomicBool = AtomicBool::new(false);

#[register_trap_handler(POST_TRAP)]
fn post_trap_callback(tf: &mut TrapFrame, from_user: bool) {
    if !from_user {
        return;
    }
    let curr = current();
    if curr.exit_pending() {
        let ext = StarryTaskExt::of(&curr);
        // execve de-thread publishes a thread-only request (no group code),
        // while exit_group publishes the process-wide code first.
        if let Some(exit_code) = ext.process_data().group_exit_status() {
            do_exit(exit_code, true);
        } else {
            do_exit(0, false);
        }
    }
    if BLOCK_NEXT_SIGNAL_CHECK.swap(false, Ordering::SeqCst) {
        return;
    }

    check_signals(tf, None);
}

/// 直接终止当前进程，不通过信号机制。用于 SIGSEGV 死循环等无法正常处理信号的情况。
pub fn force_exit_current(signo: Signo) -> ! {
    do_exit(signo as i32, true)
}

pub fn send_signal_thread(thr: &Thread, sig: SignalInfo) -> LinuxResult<()> {
    info!("Send signal {:?} to thread {}", sig.signo(), thr.tid());
    let Some(thr) = thr.data::<ThreadData>() else {
        return Err(LinuxError::EPERM);
    };
    thr.signal.send_signal(sig);
    Ok(())
}

pub fn send_signal_process(proc: &Process, sig: SignalInfo) -> LinuxResult<()> {
    info!("Send signal {:?} to process {}", sig.signo(), proc.pid());
    let Some(proc_data) = proc.data::<ProcessData>() else {
        return Err(LinuxError::EPERM);
    };
    if sig.signo() == axsignal::Signo::SIGCONT {
        proc_data.resume_stopped();
    }
    proc_data.signal.send_signal(sig);
    // A process-directed signal must make progress even after the thread-group
    // leader has exited.  QEMU commonly leaves worker threads asleep in a
    // private futex; merely queueing SIGTERM leaves every worker asleep, so the
    // parent blocks forever in wait4().  Wake the process futex waiters so one
    // of the live threads returns through the signal-check path and handles the
    // pending process signal.  Spurious futex wakeups are permitted by Linux.
    proc_data.wake_private_futex_waiters();
    Ok(())
}

pub fn send_signal_process_group(pg: &ProcessGroup, sig: SignalInfo) -> LinuxResult<()> {
    info!(
        "Send signal {:?} to process group {}",
        sig.signo(),
        pg.pgid()
    );
    for proc in pg.processes() {
        send_signal_process(&proc, sig.clone())?;
    }
    Ok(())
}
