use core::sync::atomic::{AtomicU32, Ordering};

use alloc::sync::Arc;
use axerrno::{LinuxError, LinuxResult};
use axfs_ng::FS_CONTEXT;
use axhal::arch::{TrapFrame, UspaceContext};
use axprocess::Pid;
use axsignal::Signo;
use axsync::Mutex;
use axtask::{TaskExtProxy, current};
use bitflags::bitflags;
use linux_raw_sys::general::*;
use starry_core::{
    mm::copy_from_kernel,
    task::{ProcessData, StarryTaskExt, ThreadData, add_thread_to_table, new_user_task},
};

use crate::{
    apply_wipe_on_fork_ranges, clone_process_file_mappings,
    file::{FD_CLOEXEC_TABLE, FD_TABLE},
    imp::ipc::inherit_proc_shm,
    ptr::{UserConstPtr, UserPtr},
};

bitflags! {
    /// Options for use with [`sys_clone`].
    #[derive(Debug, Clone, Copy, Default)]
    struct CloneFlags: u32 {
        /// The calling process and the child process run in the same
        /// memory space.
        const VM = CLONE_VM;
        /// The caller and the child process share the same  filesystem
        /// information.
        const FS = CLONE_FS;
        /// The calling process and the child process share the same file
        /// descriptor table.
        const FILES = CLONE_FILES;
        /// The calling process and the child process share the same table
        /// of signal handlers.
        const SIGHAND = CLONE_SIGHAND;
        /// If the calling process is being traced, then trace the child
        /// also.
        const PTRACE = CLONE_PTRACE;
        /// The execution of the calling process is suspended until the
        /// child releases its virtual memory resources via a call to
        /// execve(2) or _exit(2) (as with vfork(2)).
        const VFORK = CLONE_VFORK;
        /// The parent of the new child  (as returned by getppid(2))
        /// will be the same as that of the calling process.
        const PARENT = CLONE_PARENT;
        /// The child is placed in the same thread group as the calling
        /// process.
        const THREAD = CLONE_THREAD;
        /// The cloned child is started in a new mount namespace.
        const NEWNS = CLONE_NEWNS;
        /// The child and the calling process share a single list of System
        /// V semaphore adjustment values
        const SYSVSEM = CLONE_SYSVSEM;
        /// The TLS (Thread Local Storage) descriptor is set to tls.
        const SETTLS = CLONE_SETTLS;
        /// Store the child thread ID in the parent's memory.
        const PARENT_SETTID = CLONE_PARENT_SETTID;
        /// Clear (zero) the child thread ID in child memory when the child
        /// exits, and do a wakeup on the futex at that address.
        const CHILD_CLEARTID = CLONE_CHILD_CLEARTID;
        /// A tracing process cannot force `CLONE_PTRACE` on this child
        /// process.
        const UNTRACED = CLONE_UNTRACED;
        /// Store the child thread ID in the child's memory.
        const CHILD_SETTID = CLONE_CHILD_SETTID;
        /// Create the process in a new cgroup namespace.
        const NEWCGROUP = CLONE_NEWCGROUP;
        /// Create the process in a new UTS namespace.
        const NEWUTS = CLONE_NEWUTS;
        /// Create the process in a new IPC namespace.
        const NEWIPC = CLONE_NEWIPC;
        /// Create the process in a new user namespace.
        const NEWUSER = CLONE_NEWUSER;
        /// Create the process in a new PID namespace.
        const NEWPID = CLONE_NEWPID;
        /// Create the process in a new network namespace.
        const NEWNET = CLONE_NEWNET;
        /// The new process shares an I/O context with the calling process.
        const IO = CLONE_IO;
    }
}

/// 每隔 N 次 fork 主动回收一次 tmpfs 内存，防止 fork 风暴时 OOM。
/// 开启 COW 后 fork 不再复制数据页，内存压力大幅降低，调大间隔减少干扰。
static FORK_COUNT: core::sync::atomic::AtomicUsize = core::sync::atomic::AtomicUsize::new(0);
const FORK_RECLAIM_INTERVAL: usize = 500;

pub fn sys_clone(
    tf: &TrapFrame,
    flags: u32,
    stack: usize,
    parent_tid: usize,
    #[cfg(any(target_arch = "x86_64", target_arch = "loongarch64"))] child_tid: usize,
    tls: usize,
    #[cfg(not(any(target_arch = "x86_64", target_arch = "loongarch64")))] child_tid: usize,
) -> LinuxResult<isize> {
    debug!("[sys_clone] fork start: flags={:#x}, stack={:#x}, pid={}",
        flags, stack, current().id().as_u64());

    // 预判式回收：fork 频繁时主动释放 tmpfs 避免 OOM
    // 2026-init.sh 预热了工具链到 tmpfs，不能 truncate
    if option_env!("INIT_SH") != Some("2026-init.sh") {
        let n = FORK_COUNT.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
        if n % FORK_RECLAIM_INTERVAL == 0 {
            starry_core::vfs::reclaim_all_tmpfs();
        }
    }

    const FLAG_MASK: u32 = 0xff;
    const NAMESPACE_FLAGS: CloneFlags = CloneFlags::NEWNS
        .union(CloneFlags::NEWUTS)
        .union(CloneFlags::NEWIPC)
        .union(CloneFlags::NEWUSER)
        .union(CloneFlags::NEWPID)
        .union(CloneFlags::NEWNET)
        .union(CloneFlags::NEWCGROUP);
    let exit_signal = flags & FLAG_MASK;
    let flags = CloneFlags::from_bits_truncate(flags & !FLAG_MASK);

    if exit_signal != 0 && flags.contains(CloneFlags::THREAD | CloneFlags::PARENT) {
        return Err(LinuxError::EINVAL);
    }
    if flags.contains(CloneFlags::THREAD) && !flags.contains(CloneFlags::VM | CloneFlags::SIGHAND) {
        return Err(LinuxError::EINVAL);
    }
    if flags.intersects(NAMESPACE_FLAGS)
        && StarryTaskExt::of(&current())
            .process_data()
            .euid
            .load(Ordering::SeqCst)
            != 0
    {
        // 中文注释：当前还没有实现 namespace 的真正隔离，
        // 对非特权进程先按 Linux 语义返回 `EPERM`，避免把请求误当成普通 `fork()`。
        return Err(LinuxError::EPERM);
    }
    let exit_signal = Signo::from_repr(exit_signal as u8);

    let mut new_uctx = UspaceContext::from(tf);
    if stack != 0 {
        new_uctx.set_sp(stack);
    }
    if flags.contains(CloneFlags::SETTLS) {
        new_uctx.set_tls(tls);
    }
    new_uctx.set_retval(0);
    // fork/vfork 子进程清零 a1-a7，避免父进程残留的 a4=0x91d
    // 导致子进程 jr a4 → 0x91c page fault
    if !flags.contains(CloneFlags::THREAD) {
        new_uctx.zero_args();
    }
    debug!(
        "[clone] parent tid={} tp={:#x} -> child tp={:#x} flags={:#x} stack={:#x}",
        current().id().as_u64(),
        tf.regs.tp, new_uctx.regs.tp, flags, stack
    );

    let set_child_tid = if flags.contains(CloneFlags::CHILD_SETTID) {
        Some(UserPtr::<u32>::from(child_tid).get_as_mut()?)
    } else {
        None
    };

    let curr = current();
    let ext = StarryTaskExt::of(&curr);
    let mut new_task = new_user_task(curr.name(), new_uctx, set_child_tid);

    let tid = new_task.id().as_u64() as Pid;
    if flags.contains(CloneFlags::PARENT_SETTID) {
        *UserPtr::<Pid>::from(parent_tid).get_as_mut()? = tid;
    }

    let process = if flags.contains(CloneFlags::THREAD) {
        new_task
            .ctx_mut()
            .set_page_table_root(ext.process_data().aspace.lock().page_table_root());

        ext.thread.process()
    } else {
        let parent = if flags.contains(CloneFlags::PARENT) {
            ext.thread.process().parent().ok_or(LinuxError::EINVAL)?
        } else {
            ext.thread.process().clone()
        };
        let builder = parent.fork(tid);

        let aspace = if flags.contains(CloneFlags::VM) && !flags.contains(CloneFlags::VFORK) {
            ext.process_data().aspace.clone()
        } else {
            // 中文注释：`vfork()` 子进程虽然会先阻塞父进程，但子进程后续一旦
            // `execve()`，新的程序镜像不能把父进程正在等待的旧地址空间一起替换掉。
            // 这里对 `CLONE_VFORK` 走独立地址空间副本，避免父进程恢复后写回
            // `waitpid()` 状态时访问到已经被子进程 `execve()` 改写的用户栈。
            let mut aspace = {
                let result = ext.process_data().aspace.lock().try_clone();
                match result {
                    Ok(a) => a,
                    Err(_) => {
                        starry_core::vfs::reclaim_all_tmpfs();
                        ext.process_data().aspace.lock().try_clone()?
                    }
                }
            };
            copy_from_kernel(&mut aspace)?;
            Arc::new(Mutex::new(aspace))
        };
        new_task
            .ctx_mut()
            .set_page_table_root(aspace.lock().page_table_root());

        let signal_actions = if flags.contains(CloneFlags::SIGHAND) {
            parent
                .data::<ProcessData>()
                .map_or_else(Arc::default, |it| it.signal.actions.clone())
        } else {
            Arc::default()
        };
        let mut process_data = ProcessData::new(
            ext.process_data().exe_path.read().clone(),
            aspace,
            signal_actions,
            exit_signal,
        );
        process_data.umask = AtomicU32::new(ext.process_data().umask.load(Ordering::SeqCst));

        // Inherit uid/gid from parent process
        process_data.uid.store(
            ext.process_data().uid.load(Ordering::SeqCst),
            Ordering::SeqCst,
        );
        process_data.euid.store(
            ext.process_data().euid.load(Ordering::SeqCst),
            Ordering::SeqCst,
        );
        process_data.suid.store(
            ext.process_data().suid.load(Ordering::SeqCst),
            Ordering::SeqCst,
        );
        process_data.gid.store(
            ext.process_data().gid.load(Ordering::SeqCst),
            Ordering::SeqCst,
        );
        process_data.egid.store(
            ext.process_data().egid.load(Ordering::SeqCst),
            Ordering::SeqCst,
        );
        process_data.sgid.store(
            ext.process_data().sgid.load(Ordering::SeqCst),
            Ordering::SeqCst,
        );
        process_data
            .supplementary_gids
            .write()
            .clone_from(&ext.process_data().supplementary_gids.read());
        process_data
            .mlock_ranges
            .write()
            .clone_from(&ext.process_data().mlock_ranges.read());
        process_data.coredump_filter.store(
            ext.process_data().coredump_filter.load(Ordering::SeqCst),
            Ordering::SeqCst,
        );
        process_data
            .madvise_dontdump_ranges
            .write()
            .clone_from(&ext.process_data().madvise_dontdump_ranges.read());
        process_data
            .madvise_dodump_ranges
            .write()
            .clone_from(&ext.process_data().madvise_dodump_ranges.read());
        process_data
            .wipe_on_fork_ranges
            .write()
            .clone_from(&ext.process_data().wipe_on_fork_ranges.read());
        if !flags.contains(CloneFlags::VM) {
            let wipe_on_fork_ranges = process_data.wipe_on_fork_ranges.read().clone();
            // 中文注释：`MADV_WIPEONFORK` 的效果发生在 fork 出来的子进程视角，
            // 因此这里在复制完地址空间后，立刻把子进程对应范围清零。
            apply_wipe_on_fork_ranges(&mut process_data.aspace.lock(), &wipe_on_fork_ranges)?;
        }

        {
            let mut scope = process_data.scope.write();
            if flags.contains(CloneFlags::FILES) {
                FD_TABLE.scope_mut(&mut scope).clone_from(&FD_TABLE);
                FD_CLOEXEC_TABLE
                    .scope_mut(&mut scope)
                    .clone_from(&FD_CLOEXEC_TABLE);
            } else {
                FD_TABLE
                    .scope_mut(&mut scope)
                    .write()
                    .clone_from(&FD_TABLE.read());
                // 中文注释：`fork()` 后子进程需要继承父进程当前的 cloexec 标记，
                // 否则后续 `execve()` 无法正确关闭这些 fd，会把 pipe/socket 意外泄漏给新程序。
                FD_CLOEXEC_TABLE
                    .scope_mut(&mut scope)
                    .write()
                    .clone_from(&FD_CLOEXEC_TABLE.read());
            }

            if flags.contains(CloneFlags::FS) {
                FS_CONTEXT.scope_mut(&mut scope).clone_from(&FS_CONTEXT);
            } else {
                FS_CONTEXT
                    .scope_mut(&mut scope)
                    .lock()
                    .clone_from(&FS_CONTEXT.lock());
            }
        }
        &builder.data(process_data).build()
    };

    let thread_data = ThreadData::new(process.data().unwrap());
    if !flags.contains(CloneFlags::THREAD) {
        // 中文注释：`fork()` 后子进程会继承父进程已经 attach 的 SysV shm，
        // 因此这里要把共享内存管理器里的 attach 计数和 pid 映射一并补齐。
        inherit_proc_shm(ext.thread.process().pid(), process.pid());
        // 中文注释：文件映射元数据不在 `AddrSpace` 本身里，`fork()` 出来的新进程
        // 需要补一份副本，后续 `msync()/munmap()/exit()` 才知道该回写哪个文件区间。
        clone_process_file_mappings(ext.thread.process().pid(), process.pid());
    }
    if flags.contains(CloneFlags::CHILD_CLEARTID) {
        thread_data.set_clear_child_tid(child_tid);
    }

    let thread = process.new_thread(tid).data(thread_data).build();
    add_thread_to_table(&thread);
    *new_task.task_ext_mut() = Some(unsafe { TaskExtProxy::from_impl(StarryTaskExt::new(thread)) });
    let task = axtask::spawn_task(new_task);
    StarryTaskExt::of(&task)
        .thread_data()
        .init_task(|| Arc::downgrade(&task));

    Ok(tid as _)
}

/// 使用 Linux 可扩展的 `clone3` 参数结构创建子任务。
pub fn sys_clone3(
    tf: &TrapFrame,
    args: UserConstPtr<clone_args>,
    size: usize,
) -> LinuxResult<isize> {
    // 小于 VER0 的长度无效；对于更大的结构，需要专门处理，不能静默接受
    // 内核尚不认识且内容非零的尾部字段。
    if size < CLONE_ARGS_SIZE_VER0 as usize{
        return Err(LinuxError::EINVAL);
    }
    if size > CLONE_ARGS_SIZE_VER2 as usize{
        return Err(LinuxError::E2BIG);
    }
    // 从用户空间安全读取 `args`。空指针或其他不可读指针必须
    // 返回 EFAULT，绝不能直接解引用原始地址。
    let a =args.get_as_ref()?;


    // 在缩窄类型前检查 u64 类型的 flags 和其他字段。
    // 第一阶段先拒绝尚不支持的 PIDFD、set_tid 和 cgroup 功能。
    let flags = u32::try_from(a.flags).map_err(|_| LinuxError::EINVAL)?;
    let stack = usize::try_from(a.stack).map_err(|_| LinuxError::EINVAL)?;
    let parent_tid = usize::try_from(a.parent_tid).map_err(|_| LinuxError::EINVAL)?;
    let tls = usize::try_from(a.tls).map_err(|_| LinuxError::EINVAL)?;
    let stack_size = usize::try_from(a.stack_size).map_err(|_| LinuxError::EINVAL)?;
    let child_tid = usize::try_from(a.child_tid).map_err(|_| LinuxError::EINVAL)?;
    let exit_signal = u32::try_from(a.exit_signal).map_err(|_| LinuxError::EINVAL)?;
    if flags & 0xff != 0 {
        return Err(LinuxError::EINVAL);
    }
    if a.flags & CLONE_PIDFD as u64 != 0 || a.set_tid != 0 || a.cgroup != 0 || a.set_tid_size != 0 {
        return Err(LinuxError::EINVAL);
    }
     if exit_signal & !0xff != 0   {
        return Err(LinuxError::EINVAL);
    }
    // 将 clone3 描述的栈区间转换为 sys_clone 需要的子进程栈指针，
    // 同时检查 stack + stack_size 是否发生整数溢出。
    let child_stack = stack.checked_add(stack_size).ok_or(LinuxError::EINVAL)?;
    // 合并 flags 和 exit_signal，然后复用 sys_clone，确保已有的
    // 进程/线程创建逻辑以及架构上下文处理仍然只有一份。
    let flag = flags | exit_signal;
   #[cfg(any(target_arch = "x86_64", target_arch = "loongarch64"))]
{
    sys_clone(tf, flag, child_stack, parent_tid, child_tid, tls)
}

#[cfg(not(any(target_arch = "x86_64", target_arch = "loongarch64")))]
{
    sys_clone(tf, flag, child_stack, parent_tid, tls, child_tid)
}
}

pub fn sys_fork(tf: &TrapFrame) -> LinuxResult<isize> {
    sys_clone(tf, SIGCHLD, 0, 0, 0, 0)
}
