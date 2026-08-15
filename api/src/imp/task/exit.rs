use core::sync::atomic::Ordering;

use alloc::{sync::Arc, vec::Vec};

use axprocess::Pid;
use axsignal::{SignalInfo, Signo};
use axtask::current;
use linux_raw_sys::general::{CLD_EXITED, CLD_KILLED, SI_KERNEL, robust_list_head};
use starry_core::{
    futex::FutexKey,
    task::{ProcessData, StarryTaskExt, ThreadData},
};

use crate::{
    file::{FD_CLOEXEC_TABLE, FD_TABLE, FileLike},
    clear_process_file_mappings,
    clear_proc_shm, exit_robust_list,
    flush_process_file_mappings_on_exit,
    ptr::{UserPtr, nullable},
    signal::{send_signal_process, send_signal_thread},
};

fn sigchld_code_and_status(exit_code: i32) -> (i32, i32) {
    if exit_code & 0xff == 0 {
        // 中文注释：普通 `exit(n)` 在内核里保存的是 wait status，
        // 这里需要还原成 `siginfo_t.si_status` 期望的纯退出码。
        (CLD_EXITED as i32, (exit_code >> 8) & 0xff)
    } else if exit_code >= 128 {
        // 中文注释：当前信号终止路径保存的是 `128 + signo` 风格状态，
        // 先按最小修复还原出实际信号编号，供 `SIGCHLD` handler 判断来源。
        (CLD_KILLED as i32, exit_code - 128)
    } else {
        (CLD_EXITED as i32, exit_code & 0xff)
    }
}

fn fill_sigchld_siginfo(sig: &mut SignalInfo, child_pid: Pid, child_uid: u32, exit_code: i32) {
    let (code, status) = sigchld_code_and_status(exit_code);
    sig.set_code(code);
    unsafe {
        let fields = &mut sig.0.__bindgen_anon_1.__bindgen_anon_1._sifields._sigchld;
        fields._pid = child_pid as _;
        fields._uid = child_uid as _;
        fields._status = status;
    }
}

const NO_GROUP_EXIT: i32 = i32::MIN;

/// Publish one process-wide exit request and wake every sibling through the
/// scheduler, regardless of the concrete wait queue on which it is blocked.
fn prepare_group_exit(
    process: &Arc<axprocess::Process>,
    current_tid: Pid,
    requested_code: i32,
    group_exit: bool,
) -> i32 {
    let Some(data) = process.data::<ProcessData>() else {
        return requested_code;
    };
    if !group_exit {
        let published = data.group_exit_code.load(Ordering::Acquire);
        return if published == NO_GROUP_EXIT {
            requested_code
        } else {
            published
        };
    }

    let winner = data
        .group_exit_code
        .compare_exchange(
            NO_GROUP_EXIT,
            requested_code,
            Ordering::AcqRel,
            Ordering::Acquire,
        )
        .is_ok();
    let exit_code = data.group_exit_code.load(Ordering::Acquire);
    if winner {
        process.group_exit();
        let sig = SignalInfo::new(Signo::SIGKILL, SI_KERNEL as _);
        for sibling in process.threads() {
            if sibling.tid() == current_tid {
                continue;
            }
            if let Some(thread_data) = sibling.data::<ThreadData>()
                && let Ok(task) = thread_data.get_task()
            {
                axtask::request_task_exit(&task);
            }
            let _ = send_signal_thread(&sibling, sig.clone());
        }
    }
    exit_code
}

#[cfg(target_arch = "loongarch64")]
pub fn do_exit(exit_code: i32, group_exit: bool) -> ! {
    let curr = current();
    let ext = StarryTaskExt::of(&curr);
    trace!(
        "[EXIT] pid={} tid={} code={} group={}",
        ext.thread.process().pid(),
        curr.id().as_u64(),
        exit_code,
        group_exit
    );

    let thread = &ext.thread;
    let process = thread.process();

    let clear_child_tid = UserPtr::<Pid>::from(ext.thread_data().clear_child_tid());
    let clear_child_tid_addr = clear_child_tid.address().as_usize();
    if clear_child_tid_addr != 0 && clear_child_tid.write_bytes(&0i32.to_ne_bytes()).is_ok() {
        let key = FutexKey::new_current(clear_child_tid_addr);
        let guard = ext.process_data().futex_table_for(&key).get(&key);
        if let Some(futex) = guard {
            futex.wq.notify_one(false);
        }
        axtask::yield_now();
    }
    let head: UserPtr<robust_list_head> = ext
        .thread_data()
        .robust_list_head
        .load(Ordering::SeqCst)
        .into();
    if let Ok(Some(head)) = nullable!(head.get_as_mut())
        && let Err(err) = exit_robust_list(head)
    {
        debug!("exit robust list failed: {:?}", err);
    }

    // Only the task itself removes its Thread from the group.  Blocked
    // siblings are made runnable by prepare_group_exit and converge here.
    let effective_exit_code =
        prepare_group_exit(process, thread.tid(), exit_code, group_exit);
    let is_last = thread.exit(effective_exit_code);

    if is_last {
        // 中文注释：`ProcessData.scope` 会跟着 zombie 进程一起存活到父进程 wait/reap，
        // 如果这里不主动把作用域里的 fd 表清空，像 `iperf3 -s -D` 这种 daemon
        // 即使已经被 `kill -9`，监听 socket 也会因为 `Arc<dyn FileLike>` 还挂在
        // scope 里而迟迟不 drop，下一轮 `listen()` 就会撞 `EADDRINUSE`。
        let files_to_close: Vec<Arc<dyn FileLike>> = {
            let mut fd_table = FD_TABLE.write();
            // 中文注释：这里只遍历当前进程真实持有的 fd，避免像 lmbench 这类
            // 高频 fork/exit 场景每次都把整张 1024 槽位表扫一遍。
            let fds: Vec<_> = fd_table.ids().collect();
            let mut files = Vec::with_capacity(fds.len());
            for fd in fds {
                if let Some(file) = fd_table.remove(fd) {
                    files.push(file);
                }
            }
            files
        };
        FD_CLOEXEC_TABLE.write().clear();
        for file in files_to_close {
            if let Err(err) = file.close() {
                warn!("close file on exit failed: {:?}", err);
            }
        }

        if let Some(data) = process.data::<ProcessData>()
            && let Err(err) =
                flush_process_file_mappings_on_exit(&data.aspace.lock(), process.pid())
        {
            warn!("flush shared file mappings failed: {:?}", err);
        }
        // 中文注释：loongArch64/aarch64 使用分离用户/内核页表（PGDL/PGDH），
        // 在 do_exit 中 unmap 用户页是安全的。riscv64/x86_64 共享页表，
        // 高頻 fork/exit 时在进程上下文操作页表会触发 QEMU 静默退出，
        // 改为等 GC task drop 时自然回收。
        if let Some(data) = process.data::<ProcessData>() {
            if Arc::strong_count(&data.aspace) <= 1 {
                let mut aspace = data.aspace.lock();
                let _ = aspace.unmap_user_areas();
                drop(aspace);
            }
        }
        let process_exit_code = effective_exit_code;
        process.exit();
        if let Some(parent) = process.parent() {
            if let Some(signo) = process.data::<ProcessData>().and_then(|it| it.exit_signal) {
                let mut sig = SignalInfo::new(signo, SI_KERNEL as _);
                if signo == Signo::SIGCHLD
                    && let Some(data) = process.data::<ProcessData>()
                {
                    fill_sigchld_siginfo(
                        &mut sig,
                        process.pid(),
                        data.uid.load(Ordering::SeqCst),
                        process_exit_code,
                    );
                }
                let _ = send_signal_process(&parent, sig);
            }
            if let Some(data) = parent.data::<ProcessData>() {
                data.child_exit_wq.notify_all(false);
                if process
                    .data::<ProcessData>()
                    .is_some_and(|child_data| child_data.is_vfork_child)
                {
                    data.vfork_done.store(true, Ordering::Release);
                    data.vfork_wq.notify_all(false);
                }
            }
        }

        clear_proc_shm(process.pid());
        clear_process_file_mappings(process.pid());
    }
    axtask::exit(exit_code)
}

#[cfg(target_arch = "riscv64")]
pub fn do_exit(exit_code: i32, group_exit: bool) -> ! {
    let curr = current();
    let ext = StarryTaskExt::of(&curr);
    trace!(
        "[EXIT] pid={} tid={} code={} group={}",
        ext.thread.process().pid(),
        curr.id().as_u64(),
        exit_code,
        group_exit
    );

    let thread = &ext.thread;
    let process = thread.process();

    let clear_child_tid = UserPtr::<Pid>::from(ext.thread_data().clear_child_tid());
    let clear_child_tid_addr = clear_child_tid.address().as_usize();
    if clear_child_tid_addr != 0 && clear_child_tid.write_bytes(&0i32.to_ne_bytes()).is_ok() {
        let key = FutexKey::new_current(clear_child_tid_addr);
        let guard = ext.process_data().futex_table_for(&key).get(&key);
        if let Some(futex) = guard {
            futex.wq.notify_one(false);
        }
        axtask::yield_now();
    }
    let head: UserPtr<robust_list_head> = ext
        .thread_data()
        .robust_list_head
        .load(Ordering::SeqCst)
        .into();
    if let Ok(Some(head)) = nullable!(head.get_as_mut())
        && let Err(err) = exit_robust_list(head)
    {
        debug!("exit robust list failed: {:?}", err);
    }

    let effective_exit_code =
        prepare_group_exit(process, thread.tid(), exit_code, group_exit);
    let is_last = thread.exit(effective_exit_code);
    if is_last {
        warn!(
            "[PROCESS_EXIT] pid={} tid={} code={} group={}",
            process.pid(),
            curr.id().as_u64(),
            exit_code,
            group_exit
        );
    }
    if !is_last {
        warn!(
            "[THREAD_EXIT] pid={} tid={} code={} clear_child_tid={:#x}",
            process.pid(),
            curr.id().as_u64(),
            exit_code,
            clear_child_tid_addr
        );
        axtask::yield_now();
    }

    // Only the real last task may publish zombie state and wake the parent.
    // RV leaves address-space destruction to GC; LA performs it in its branch.
    if is_last {
        // 中文注释：`ProcessData.scope` 会跟着 zombie 进程一起存活到父进程 wait/reap，
        // 如果这里不主动把作用域里的 fd 表清空，像 `iperf3 -s -D` 这种 daemon
        // 即使已经被 `kill -9`，监听 socket 也会因为 `Arc<dyn FileLike>` 还挂在
        // scope 里而迟迟不 drop，下一轮 `listen()` 就会撞 `EADDRINUSE`。
        let files_to_close: Vec<Arc<dyn FileLike>> = {
            let mut fd_table = FD_TABLE.write();
            // 中文注释：这里只遍历当前进程真实持有的 fd，避免像 lmbench 这类
            // 高频 fork/exit 场景每次都把整张 1024 槽位表扫一遍。
            let fds: Vec<_> = fd_table.ids().collect();
            let mut files = Vec::with_capacity(fds.len());
            for fd in fds {
                if let Some(file) = fd_table.remove(fd) {
                    files.push(file);
                }
            }
            files
        };
        FD_CLOEXEC_TABLE.write().clear();
        for file in files_to_close {
            if let Err(err) = file.close() {
                warn!("close file on exit failed: {:?}", err);
            }
        }

        if let Some(data) = process.data::<ProcessData>()
            && let Err(err) =
                flush_process_file_mappings_on_exit(&data.aspace.lock(), process.pid())
        {
            warn!("flush shared file mappings failed: {:?}", err);
        }
        let process_exit_code = effective_exit_code;
        process.exit();
        if let Some(parent) = process.parent() {
            if let Some(signo) = process.data::<ProcessData>().and_then(|it| it.exit_signal) {
                let mut sig = SignalInfo::new(signo, SI_KERNEL as _);
                if signo == Signo::SIGCHLD
                    && let Some(data) = process.data::<ProcessData>()
                {
                    fill_sigchld_siginfo(
                        &mut sig,
                        process.pid(),
                        data.uid.load(Ordering::SeqCst),
                        process_exit_code,
                    );
                }
                let _ = send_signal_process(&parent, sig);
            }
            if let Some(data) = parent.data::<ProcessData>() {
                data.child_exit_wq.notify_all(false);
                if process
                    .data::<ProcessData>()
                    .is_some_and(|child_data| child_data.is_vfork_child)
                {
                    data.vfork_done.store(true, Ordering::Release);
                    data.vfork_wq.notify_all(false);
                }
            }
        }

        clear_proc_shm(process.pid());
        clear_process_file_mappings(process.pid());
    }
    axtask::exit(exit_code)
}

pub fn sys_exit(exit_code: i32) -> ! {
    do_exit(exit_code << 8, false)
}

pub fn sys_exit_group(exit_code: i32) -> ! {
    do_exit(exit_code << 8, true)
}
