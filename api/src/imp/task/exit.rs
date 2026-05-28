use core::sync::atomic::Ordering;

use axprocess::Pid;
use axsignal::{SignalInfo, Signo};
use axtask::current;
use linux_raw_sys::general::{SI_KERNEL, robust_list_head};
use starry_core::{
    futex::FutexKey,
    task::{ProcessData, StarryTaskExt},
};

use crate::{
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
    info!("{:?} exit with code: {}", thread, exit_code);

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

    let process = thread.process();
    if thread.exit(exit_code) {
        if let Some(data) = process.data::<ProcessData>()
            && let Err(err) =
                flush_process_file_mappings_on_exit(&data.aspace.lock(), process.pid())
        {
            warn!("flush shared file mappings failed: {:?}", err);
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
