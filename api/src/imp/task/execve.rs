use core::ffi::c_char;
use core::sync::atomic::Ordering;

use alloc::{string::{String, ToString}, vec::Vec};
use axerrno::{LinuxError, LinuxResult};
use axfs_ng::FS_CONTEXT;
use axfs_ng_vfs::NodePermission;
use axhal::arch::TrapFrame;
use axtask::{current, yield_now};
#[cfg(target_arch = "loongarch64")]
use axsync::Mutex;
use starry_core::{
    mm::{copy_from_kernel, load_user_app, map_trampoline, new_user_aspace_empty},
    task::{StarryTaskExt, ThreadData},
};

use crate::{
    file::{FD_CLOEXEC_TABLE, close_file_like},
    ptr::{UserConstPtr, nullable},
};

// LoongArch 的地址空间发布、全核 TLB shootdown 和旧页表回收必须作为一个
// 完整事务串行执行。BuildStorm 的并发 posix_spawn 会让多个 rustc 同时进入
// exec；服务器日志中从某个时刻起所有进程都停在 [EXEC] 而没有 [EXEC_OK]，
// Cargo 主线程则永久等待子进程。这里只限制 exec 镜像装载/替换，rustc 成功
// 启动后的编译仍可并行；RISC-V 不编译也不经过这个门闩。
#[cfg(target_arch = "loongarch64")]
static LA_EXEC_GATE: Mutex<()> = Mutex::new(());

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

    #[cfg(target_arch = "loongarch64")]
    let _la_exec_guard = LA_EXEC_GATE.lock();

    if ext.thread.process().threads().len() > 1 {
        let process = ext.thread.process().clone();
        let my_tid = ext.thread.tid();
        let n = process.threads().len();
        let mut sibling_tasks = Vec::new();
        warn!("[execve] process has {} threads, terminating others...", n);

        // Linux exec de-thread 只终止兄弟线程，不能把整个进程标记成
        // exit_group，也不能从另一颗 CPU 直接调用 Thread::exit()。后者会
        // 让仍在运行的任务与已经移除的线程对象/地址空间发生竞态。
        // 请求兄弟在自己的安全内核边界退出，并把任意阻塞状态唤醒。
        for thread in process.threads() {
            if thread.tid() != my_tid {
                if let Some(data) = thread.data::<ThreadData>()
                    && let Ok(task) = data.get_task()
                {
                    axtask::request_task_exit(&task);
                    sibling_tasks.push(task);
                }
            }
        }

        // 不能只等 process.threads() 收敛。线程可能已经发布逻辑退出并从
        // 进程表移除，但所在 CPU 仍在完成 exit_current/context-switch 尾声；
        // 此时释放旧页表会让该 CPU 在已回收的地址空间上继续执行。
        // 同时等待任务的 on_cpu 所有权清零，形成真正的调度静止点。
        let mut yield_count = 0;
        while (process.threads().len() > 1
            || sibling_tasks.iter().any(axtask::task_is_on_cpu))
            && yield_count < 100_000
        {
            yield_now();
            yield_count += 1;
        }
        let remaining = process.threads().len();
        let siblings_on_cpu = sibling_tasks
            .iter()
            .filter(|task| axtask::task_is_on_cpu(task))
            .count();
        warn!(
            "[execve] de-threaded {} of {} threads, remaining={} on_cpu={}",
            n - remaining,
            n,
            remaining,
            siblings_on_cpu,
        );
        if remaining > 1 || siblings_on_cpu != 0 {
            return Err(LinuxError::EBUSY);
        }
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
    }
    .map_err(|err| {
        #[cfg(target_arch = "loongarch64")]
        warn!("[LA_EXEC_FAIL] stage=resolve_or_metadata path='{}' err={:?}", path, err);
        err
    })?;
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
    // 保留旧地址空间，直到全核都确认看不到它的 TLB 项。RV 同样需要
    // remote shootdown；只做本地 sfence 会留下其他 hart 的 stale TLB，
    // 而旧页表物理页可能马上被 Cargo 的下一次 exec/fork 重新利用。
    let old_aspace = core::mem::replace(&mut *aspace, new_aspace);
    axhal::arch::shootdown_tlb_range(
        memory_addr::VirtAddr::from(starry_config::USER_SPACE_BASE),
        starry_config::USER_SPACE_SIZE,
    );
    drop(aspace);
    drop(old_aspace);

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

    // 新镜像和页表已经发布完成，后续节流及 vfork 通知不属于 exec 事务，
    // 不要占着 LA 门闩主动让出 CPU。
    #[cfg(target_arch = "loongarch64")]
    drop(_la_exec_guard);

    // 中文注释：诊断性节流，在成功切到新镜像后先主动让出一次 CPU，
    // 把密集 posix_spawn/exec 尖峰摊平，便于判断 cagent 是否主要受时序影响。
    super::maybe_pace_process_launch();

    // `vfork()` / `clone(CLONE_VFORK)` 子进程 `execve()` 成功后必须唤醒父进程。
    // 此时子进程已经切换到新地址空间，父进程可以安全恢复执行。
    if ext.process_data().is_vfork_child {
        // Completion is per child. This wakes only the parent thread waiting
        // for this particular vfork, even when Cargo spawns concurrently.
        ext.process_data().vfork_done.store(true, Ordering::Release);
        ext.process_data().vfork_wq.notify_all(false);
    }

    Ok(0)
}
