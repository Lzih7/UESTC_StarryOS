use core::sync::atomic::Ordering;

use alloc::{sync::Arc, vec::Vec};

use axprocess::Pid;
use axsignal::{SignalInfo, Signo};
use axtask::current;
use linux_raw_sys::general::{CLD_EXITED, CLD_KILLED, SI_KERNEL, robust_list_head};
use starry_core::{
    futex::FutexKey,
    task::{ProcessData, StarryTaskExt},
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

    // LA 会在进程级退出时主动解除用户页映射。exit_group 发起者必须先
    // 标记组退出、唤醒兄弟线程；只有真正的最后线程才允许清理地址空间。
    // 否则 rustc 主线程退出时仍在运行的辅助线程会从已 unmap 的代码页
    // 继续取指，表现为 EXECUTE | USER page fault。
    let joining_group_exit = group_exit && process.is_group_exited();
    let initiating_group_exit = group_exit && !process.is_group_exited();
    if initiating_group_exit {
        if let Some(data) = process.data::<ProcessData>() {
            data.group_exit_code.store(exit_code, Ordering::Release);
        }
    }

    let initiating_thread_was_last = if initiating_group_exit {
        let was_last = thread.exit(exit_code);
        process.group_exit();
        let sig = SignalInfo::new(Signo::SIGKILL, SI_KERNEL as _);
        for thr in process.threads() {
            let _ = send_signal_thread(&thr, sig.clone());
        }
        if let Some(data) = process.data::<ProcessData>() {
            data.wake_private_futex_waiters();
        }
        Some(was_last)
    } else {
        None
    };
    let thread_exit_code = if joining_group_exit {
        process
            .data::<ProcessData>()
            .map_or(exit_code, |data| data.group_exit_code.load(Ordering::Acquire))
    } else {
        exit_code
    };
    let is_last = initiating_thread_was_last.unwrap_or_else(|| thread.exit(thread_exit_code));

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
        let process_exit_code = process.exit_code();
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

    let is_last = thread.exit(exit_code);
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

    // group_exit 时先杀其他线程，确保它们在地址空间被 unmap 前退出。
    // 多核下如果在 unmap 后才发 SIGKILL，其他线程还在用户空间跑
    // (如 glibc _dl_fini)，会因代码段被 unmap 而 page fault / 断言失败。
    if group_exit && !process.is_group_exited() {
        process.group_exit();
        let sig = SignalInfo::new(Signo::SIGKILL, SI_KERNEL as _);
        for thr in process.threads() {
            let _ = send_signal_thread(&thr, sig.clone());
        }
        if let Some(data) = process.data::<ProcessData>() {
            data.wake_private_futex_waiters();
        }
    }

    // 只有最后一个退出的线程才执行进程级退出。RV 不在这里主动 unmap
    // 用户地址空间，由后续 GC 回收，避免其他 CPU 上的收尾线程访问失效映射。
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
        let process_exit_code = process.exit_code();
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
