use core::ffi::c_char;
use core::sync::atomic::Ordering;

use alloc::{string::{String, ToString}, vec::Vec};
use axerrno::{LinuxError, LinuxResult};
use axfs_ng::FS_CONTEXT;
use axfs_ng_vfs::NodePermission;
use axhal::arch::TrapFrame;
use axtask::{current, yield_now};
use linux_raw_sys::general::SI_KERNEL;
use starry_core::{
    mm::{copy_from_kernel, load_user_app, map_trampoline, new_user_aspace_empty},
    task::StarryTaskExt,
};

use crate::{
    file::{FD_CLOEXEC_TABLE, close_file_like},
    ptr::{UserConstPtr, nullable},
};

fn check_exec_permission(mode: NodePermission, uid: u32, gid: u32, euid: u32, egid: u32) -> LinuxResult<()> {
    let mode_bits = mode.bits();

    // 中文注释：`execve()` 这里按 Linux 的执行权限语义做最小检查：
    // root 也至少需要 owner/group/other 任一执行位存在。
    if euid == 0 {
        let any_exec = NodePermission::OWNER_EXEC.bits()
            | NodePermission::GROUP_EXEC.bits()
            | NodePermission::OTHER_EXEC.bits();
        return if (mode_bits & any_exec) != 0 {
            Ok(())
        } else {
            Err(LinuxError::EACCES)
        };
    }

    let required = if euid == uid {
        NodePermission::OWNER_EXEC.bits()
    } else if egid == gid {
        NodePermission::GROUP_EXEC.bits()
    } else {
        NodePermission::OTHER_EXEC.bits()
    };

    if (mode_bits & required) != 0 {
        Ok(())
    } else {
        Err(LinuxError::EACCES)
    }
}

pub fn sys_execve(
    tf: &mut TrapFrame,
    path: UserConstPtr<c_char>,
    argv: UserConstPtr<UserConstPtr<c_char>>,
    envp: UserConstPtr<UserConstPtr<c_char>>,
) -> LinuxResult<isize> {
    let path = path.get_as_str()?.to_string();

    let args = nullable!(argv.get_as_null_terminated())?
        .unwrap_or(&[])
        .iter()
        .map(|arg| arg.get_as_str().map(Into::into))
        .collect::<Result<Vec<_>, _>>()?;
    let envs: Vec<String> = nullable!(envp.get_as_null_terminated())?
        .unwrap_or(&[])
        .iter()
        .map(|env| env.get_as_str().map(Into::into))
        .collect::<Result<Vec<_>, _>>()?;

    // 解析 STARRY_PIN_CPU=N，钉住进程到指定 CPU
    for env in &envs {
        if let Some(val) = env.strip_prefix("STARRY_PIN_CPU=") {
            if let Ok(cpu) = val.parse::<i32>() {
                StarryTaskExt::of(&current()).process_data().cpu_pin.store(cpu, Ordering::Relaxed);
            }
        }
    }

    let curr = current();
    let ext = StarryTaskExt::of(&curr);
    warn!(
        "[EXEC] tid={} pid={} path='{}'",
        curr.id().as_u64(),
        ext.thread.process().pid(),
        path
    );

    if ext.thread.process().threads().len() > 1 {
        let process = ext.thread.process().clone();
        let my_tid = ext.thread.tid();
        let n = process.threads().len();
        warn!("[execve] process has {} threads, terminating others...", n);

        // 仿照 exit_group：先标记组退出，投递 SIGKILL 唤醒阻塞中的线程，
        // 再逐个从线程组移除。只靠 thread.exit() 是不够的——线程可能正
        // 阻塞在 mutex/futex 上，SIGKILL 能打断它们让它们回到 exit 路径。
        process.group_exit();
        let sigkill = axsignal::SignalInfo::new(
            axsignal::Signo::SIGKILL,
            SI_KERNEL as _,
        );
        for thread in process.threads() {
            if thread.tid() != my_tid {
                let _ = crate::signal::send_signal_thread(&thread, sigkill.clone());
            }
        }
        // 唤醒可能睡在私有 futex 上的线程（pthread_cond_wait 等）
        if let Some(data) = process.data::<starry_core::task::ProcessData>() {
            data.wake_private_futex_waiters();
        }
        // 从线程组移除
        for thread in process.threads() {
            if thread.tid() != my_tid {
                thread.exit(0);
            }
        }
        // yield 等待它们实际停止
        let mut yield_count = 0;
        while process.threads().len() > 1 && yield_count < 1000 {
            yield_now();
            yield_count += 1;
        }
        warn!(
            "[execve] de-threaded {} of {} threads, proceeding",
            n - process.threads().len(),
            n
        );
    }

    let metadata = {
        let resolve_result = FS_CONTEXT.lock().resolve(path.as_str());
        match resolve_result {
            Ok(loc) => loc.metadata(),
            Err(LinuxError::ENOENT) => {
                // ext4 write-back 缓存的目录块可能被 fork 页表分配覆盖，
                // sync 落盘后重试一次 resolve，避免误报 ENOENT。
                // 注意：必须先 drop FS_CONTEXT 锁再 sync，否则 sync 内部会尝试获取
                // ext4 fs 锁导致递归死锁。
                drop(resolve_result);
                trace!("[execve] first resolve ENOENT for '{}', syncing and retrying...", path);
                axfs_ng::sync_all();
                FS_CONTEXT.lock().resolve(path.as_str())?.metadata()
            }
            Err(e) => return Err(e),
        }
    }?;
    check_exec_permission(
        metadata.mode,
        metadata.uid,
        metadata.gid,
        ext.process_data().euid.load(core::sync::atomic::Ordering::Relaxed),
        ext.process_data().egid.load(core::sync::atomic::Ordering::Relaxed),
    )?;

    // 中文注释：`execve()` 失败时必须保留旧地址空间，不能像成功路径那样
    // 先拆掉当前进程镜像，否则用户态拿到错误码后已经没有原程序可返回了。
    let mut new_aspace = new_user_aspace_empty()?;
    copy_from_kernel(&mut new_aspace)?;
    map_trampoline(&mut new_aspace)?;
    let (entry_point, user_stack_base, _tp) =
        load_user_app(&mut new_aspace, Some(&path), &args, &envs).map_err(|err| {
            error!("Failed to load app {path}: {err:?}");
            err
        })?;

    let new_root = new_aspace.page_table_root();
    let mut aspace = ext.process_data().aspace.lock();
    // 中文注释：加载全部成功后再一次性切换页表根并替换进程地址空间。
    unsafe { curr.set_page_table_root(new_root) };
    #[cfg(target_arch = "loongarch64")]
    unsafe {
        axhal::arch::write_page_table_root0(new_root);
    }
    #[cfg(target_arch = "riscv64")]
    unsafe {
        axhal::arch::write_page_table_root(new_root);
    }
    *aspace = new_aspace;
    #[cfg(target_arch = "loongarch64")]
    {
        // LA: 必须做远程 shootdown 刷新所有 CPU 的用户空间 TLB，
        // 否则其他 CPU 的 stale TLB 会读到旧 FileCache 页的损坏数据。
        axhal::arch::shootdown_tlb_range(
            memory_addr::VirtAddr::from(starry_config::USER_SPACE_BASE),
            starry_config::USER_SPACE_SIZE,
        );
    }
    #[cfg(not(target_arch = "loongarch64"))]
    axhal::arch::flush_tlb(None);
    drop(aspace);

    let name = path
        .rsplit_once('/')
        .map_or(path.as_str(), |(_, name)| name);
    let exec_path = FS_CONTEXT.lock().resolve(&path)
        .and_then(|loc| loc.absolute_path())
        .map(|p| p.to_string())
        .unwrap_or_else(|_| path.clone());
    curr.set_name(name);
    *ext.process_data().exe_path.write() = exec_path;

    // 中文注释：`execve()` 成功后要关闭所有带 `FD_CLOEXEC` 的 fd。
    // 否则像 pipe 这类仅靠"对端全部关闭"才能结束的场景，会把旧程序持有的端点泄漏到新程序里。
    let cloexec_fds = FD_CLOEXEC_TABLE
        .read()
        .iter()
        .copied()
        .collect::<Vec<_>>();
    for fd in cloexec_fds {
        close_file_like(fd)?;
    }

    // 中文注释：LoongArch 和 RISC-V 的 `execve()` 都不能继续复用旧
    // TrapFrame 里的用户寄存器。否则新程序会带着上一次 syscall 的参数
    // 寄存器和旧线程状态进入 `_start`，可能导致：
    //   - 从 init 继承的脏寄存器残留到 fork 后的子进程
    //   - 子进程执行间接跳转 `jr a4`(a4=残留值) → page fault
    // 用干净的 TrapFrame 完全替换，确保新程序从干净状态启动。
    #[cfg(target_arch = "loongarch64")]
    {
        let argc = args.len();
        let argv = user_stack_base.as_usize() + core::mem::size_of::<usize>();
        let envp = argv + (argc + 1) * core::mem::size_of::<usize>();
        let mut uctx = axhal::arch::UspaceContext::new(
            entry_point.as_usize(),
            user_stack_base,
            argc,
            _tp,
        );
        uctx.set_arg1(argv);
        uctx.set_arg2(envp);
        *tf = *uctx;
        warn!(
            "[EXEC_OK] tid={} pid={} path='{}' entry={:#x} sp={:#x} tp={:#x} argc={} argv={:#x} envp={:#x}",
            curr.id().as_u64(),
            ext.thread.process().pid(),
            path, entry_point.as_usize(), user_stack_base.as_usize(), _tp, argc, argv, envp
        );
    }
    #[cfg(not(target_arch = "loongarch64"))]
    {
        *tf = *axhal::arch::UspaceContext::new(
            entry_point.as_usize(),
            user_stack_base,
            0,
            _tp,
        );
        warn!(
            "[EXEC_OK] tid={} pid={} path='{}' entry={:#x} sp={:#x} tp={:#x}",
            curr.id().as_u64(),
            ext.thread.process().pid(),
            path, entry_point.as_usize(), user_stack_base.as_usize(), _tp
        );
    }

    // 中文注释：诊断性节流，在成功切到新镜像后先主动让出一次 CPU，
    // 把密集 posix_spawn/exec 尖峰摊平，便于判断 cagent 是否主要受时序影响。
    super::maybe_pace_process_launch();

    // `vfork()` / `clone(CLONE_VFORK)` 子进程 `execve()` 成功后必须唤醒父进程。
    // 此时子进程已经切换到新地址空间，父进程可以安全恢复执行。
    if ext.process_data().is_vfork_child
        && let Some(parent) = ext.thread.process().parent()
        && let Some(parent_data) = parent.data::<starry_core::task::ProcessData>()
    {
        parent_data.vfork_done.store(true, Ordering::Release);
        parent_data.vfork_wq.notify_all(false);
    }

    Ok(0)
}
