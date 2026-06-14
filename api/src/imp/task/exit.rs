use core::sync::atomic::Ordering;

use alloc::{sync::Arc, vec::Vec};

use axprocess::Pid;
use axsignal::{SignalInfo, Signo};
use axtask::current;
use linux_raw_sys::general::{SI_KERNEL, robust_list_head};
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

pub fn do_exit(exit_code: i32, group_exit: bool) -> ! {
    let curr = current();
    let ext = StarryTaskExt::of(&curr);

    let thread = &ext.thread;
    let process = thread.process();
    let debug_exit = group_exit || exit_code >= 128;
    if debug_exit {
        #[cfg(feature = "task_diag")]
        {
            let exe_path = process
                .data::<ProcessData>()
                .map(|data| data.exe_path.read().clone())
                .unwrap_or_default();
            warn!(
                "[DEBUG] do_exit entry pid={} tid={} group_exit={} exit_code={} exe={}",
                process.pid(),
                thread.tid(),
                group_exit,
                exit_code,
                exe_path
            );
        }
    }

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
        warn!("exit robust list failed: {:?}", err);
    }

    if thread.exit(exit_code) {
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
        if debug_exit {
            #[cfg(feature = "task_diag")]
            {
                warn!(
                    "[DEBUG] do_exit closing_fds pid={} tid={} fd_count={}",
                    process.pid(),
                    thread.tid(),
                    files_to_close.len()
                );
            }
        }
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
        #[cfg(any(target_arch = "loongarch64", target_arch = "aarch64", target_arch = "riscv64"))]
        if let Some(data) = process.data::<ProcessData>() {
            if Arc::strong_count(&data.aspace) <= 1 {
                let mut aspace = data.aspace.lock();
                let _ = aspace.unmap_user_areas();
                drop(aspace);
            }
        }
        process.exit();
        if let Some(parent) = process.parent() {
            if let Some(signo) = process.data::<ProcessData>().and_then(|it| it.exit_signal) {
                let _ = send_signal_process(&parent, SignalInfo::new(signo, SI_KERNEL as _));
            }
            if let Some(data) = parent.data::<ProcessData>() {
                data.child_exit_wq.notify_all(false)
            }
        }

        clear_proc_shm(process.pid());
        clear_process_file_mappings(process.pid());
    }
    if group_exit && !process.is_group_exited() {
        process.group_exit();
        let sig = SignalInfo::new(Signo::SIGKILL, SI_KERNEL as _);
        for thr in process.threads() {
            let _ = send_signal_thread(&thr, sig.clone());
        }
        if let Some(data) = process.data::<ProcessData>() {
            // 中文注释：glibc 的 `pthread_cond_wait()` 最终会睡在 futex 上。
            // `exit_group()` 只投递 `SIGKILL` 还不够，阻塞线程可能永远醒不过来，
            // 这里补一次显式唤醒，让它们回到内核路径后尽快观察到组退出。
            data.wake_private_futex_waiters();
        }
    }
    axtask::exit(exit_code)
}

pub fn sys_exit(exit_code: i32) -> ! {
    do_exit(exit_code << 8, false)
}

pub fn sys_exit_group(exit_code: i32) -> ! {
    do_exit(exit_code << 8, true)
}
