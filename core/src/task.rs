//! User task management.

mod stat;

use core::{
    cell::RefCell,
    ops::Deref,
    sync::atomic::{AtomicBool, AtomicI32, AtomicU32, AtomicUsize, Ordering},
    time::Duration,
};

use alloc::{
    string::String,
    sync::{Arc, Weak},
    vec::Vec,
};
use axerrno::{LinuxError, LinuxResult};
use axhal::{arch::UspaceContext, time::monotonic_time_nanos};
use axmm::AddrSpace;
use axprocess::{Pid, Process, ProcessGroup, Session, Thread, init_proc};
use axsignal::{
    SignalInfo, Signo,
    api::{ProcessSignalManager, SignalActions, ThreadSignalManager},
};
use axsync::{Mutex, RawMutex};
use axtask::{AxTaskRef, TaskExt, TaskInner, WaitQueue, WeakAxTaskRef};

pub use axtask::current;
use extern_trait::extern_trait;
use linux_raw_sys::general::SI_KERNEL;
use scope_local::{ActiveScope, Scope};
use spin::{Once, RwLock};
use weak_map::WeakMap;

use crate::{
    futex::{FutexKey, FutexTable},
    resources::Rlimits,
    time::TimeManager,
};

pub use stat::TaskStat;

/// Sentinel for a process that has not requested a group exit.
pub const NO_GROUP_EXIT: i32 = i32::MIN;

/// Create a new user task.
pub fn new_user_task(
    name: &str,
    uctx: UspaceContext,
    set_child_tid: Option<&'static mut Pid>,
) -> TaskInner {
    TaskInner::new(
        move || {
            let curr = axtask::current();
            if let Some(tid) = set_child_tid {
                *tid = curr.id().as_u64() as Pid;
            }

            let kstack_top = curr.kernel_stack_top().unwrap();
            info!(
                "Enter user space: entry={:#x}, ustack={:#x}, kstack={:#x}",
                uctx.ip(),
                uctx.sp(),
                kstack_top,
            );
            unsafe { uctx.enter_uspace(kstack_top) }
        },
        name.into(),
        starry_config::KERNEL_STACK_SIZE,
    )
}

/// Task extended data for the monolithic kernel.
pub struct StarryTaskExt {
    /// The thread associated with this task.
    pub thread: Arc<Thread>,
}

#[extern_trait]
unsafe impl TaskExt for StarryTaskExt {
    fn on_enter(&self) {
        let scope = self.process_data().scope.read();
        unsafe { ActiveScope::set(&scope) };
        core::mem::forget(scope);
    }

    fn on_leave(&self) {
        ActiveScope::set_global();
        unsafe { self.process_data().scope.force_read_decrement() };
    }
}

impl StarryTaskExt {
    /// Create a new [`StarryTaskExt`].
    pub fn new(thread: Arc<Thread>) -> Self {
        Self { thread }
    }

    /// Convenience function for getting the extended data for a task.
    /// # Panics
    /// Panics if the current task is a kernel task.
    pub fn of(task: &TaskInner) -> &Self {
        unsafe { task.task_ext().unwrap().downcast_ref() }
    }

    /// Get the [`ThreadData`] associated with this task.
    pub fn thread_data(&self) -> &ThreadData {
        self.thread.data().unwrap()
    }

    /// Get the [`ProcessData`] associated with this task.
    pub fn process_data(&self) -> &ProcessData {
        self.thread.process().data().unwrap()
    }
}

/// Update the time statistics to reflect a switch from kernel mode to user mode.
pub fn time_stat_from_kernel_to_user() {
    let curr = current();
    let thr_data = StarryTaskExt::of(&curr).thread_data();
    thr_data
        .time
        .borrow_mut()
        .switch_into_user_mode(monotonic_time_nanos() as usize, |signo| {
            thr_data
                .signal
                .send_signal(SignalInfo::new(signo, SI_KERNEL as _))
        });
}

/// Update the time statistics to reflect a switch from user mode to kernel mode.
pub fn time_stat_from_user_to_kernel() {
    let curr = current();
    let thr_data = StarryTaskExt::of(&curr).thread_data();
    thr_data
        .time
        .borrow_mut()
        .switch_into_kernel_mode(monotonic_time_nanos() as usize, |signo| {
            thr_data
                .signal
                .send_signal(SignalInfo::new(signo, SI_KERNEL as _))
        });
}

/// 在长时间停留内核态的阻塞循环里，刷新当前线程的实时时钟定时器。
///
/// 中文注释：`ITIMER_REAL` 统计的是实际流逝时间，不应因为线程反复在
/// 内核态 `yield_now()` 而停住；这里只推进 real timer，不改用户态统计。
pub fn time_stat_refresh_itimer_real_in_kernel() {
    let curr = current();
    let thr_data = StarryTaskExt::of(&curr).thread_data();
    thr_data
        .time
        .borrow_mut()
        .switch_to_new_task(monotonic_time_nanos() as usize, |signo| {
            thr_data
                .signal
                .send_signal(SignalInfo::new(signo, SI_KERNEL as _))
        });
}

#[doc(hidden)]
pub struct WaitQueueWrapper(WaitQueue);
impl Default for WaitQueueWrapper {
    fn default() -> Self {
        Self(WaitQueue::new())
    }
}
impl axsignal::api::WaitQueue for WaitQueueWrapper {
    fn wait_timeout(&self, timeout: Option<Duration>) -> bool {
        if let Some(timeout) = timeout {
            self.0.wait_timeout(timeout)
        } else {
            self.0.wait();
            true
        }
    }

    fn notify_one(&self) -> bool {
        self.0.notify_one(false)
    }
}

///  A wrapper type that assumes the inner type is `Sync`.
#[repr(transparent)]
pub struct AssumeSync<T>(T);
unsafe impl<T> Sync for AssumeSync<T> {}
impl<T> Deref for AssumeSync<T> {
    type Target = T;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

/// Extended data for [`Thread`].
pub struct ThreadData {
    /// Weak reference to the associated task.
    task: Arc<Once<WeakAxTaskRef>>,

    /// The clear thread tid field
    ///
    /// See <https://manpages.debian.org/unstable/manpages-dev/set_tid_address.2.en.html#clear_child_tid>
    ///
    /// When the thread exits, the kernel clears the word at this address if it is not NULL.
    pub clear_child_tid: AtomicUsize,

    /// The head of the robust list
    pub robust_list_head: AtomicUsize,

    /// The thread-level signal manager
    pub signal: ThreadSignalManager<RawMutex, WaitQueueWrapper>,

    /// 当前正在执行的用户态 signal handler 对应的 signo。
    ///
    /// 这里只记录最近一次进入 handler 的信号号，供 `sigreturn()` 判断
    /// “是否仍有同一个信号 pending，需要先跳过一次立即重入检查”。
    pub current_handler_signo: AtomicU32,

    /// Time manager
    ///
    /// This is assumed to be `Sync` because it's only borrowed mutably during
    /// context switches, which is exclusive to the current thread.
    pub time: AssumeSync<RefCell<TimeManager>>,

    /// The bitset used for futex operations (FUTEX_{WAIT,WAKE}_BITSET).
    pub futex_bitset: AtomicU32,

    /// The OOM score adjustment value.
    pub oom_score_adj: AtomicI32,
}

impl ThreadData {
    /// Create a new [`ThreadData`].
    #[allow(clippy::new_without_default)]
    pub fn new(proc: &ProcessData) -> Self {
        Self {
            task: Arc::new(Once::new()),

            clear_child_tid: AtomicUsize::new(0),
            robust_list_head: AtomicUsize::new(0),

            signal: ThreadSignalManager::new(proc.signal.clone()),
            current_handler_signo: AtomicU32::new(0),

            time: AssumeSync(RefCell::new(TimeManager::new())),

            futex_bitset: AtomicU32::new(0),

            oom_score_adj: AtomicI32::new(200),
        }
    }

    /// Get the clear child tid field.
    pub fn clear_child_tid(&self) -> usize {
        self.clear_child_tid.load(Ordering::Relaxed)
    }

    /// Set the clear child tid field.
    pub fn set_clear_child_tid(&self, clear_child_tid: usize) {
        self.clear_child_tid
            .store(clear_child_tid, Ordering::Relaxed);
    }

    /// Initialize the task reference.
    pub fn init_task(&self, f: impl FnOnce() -> WeakAxTaskRef) {
        self.task.call_once(f);
    }

    /// Get the task reference.
    pub fn get_task(&self) -> LinuxResult<AxTaskRef> {
        self.task
            .get()
            .and_then(Weak::upgrade)
            .ok_or(LinuxError::ESRCH)
    }
}

/// Extended data for [`Process`].
pub struct ProcessData {
    /// The executable path
    pub exe_path: RwLock<String>,
    /// The virtual memory address space.
    pub aspace: Arc<Mutex<AddrSpace>>,
    /// The resource scope
    pub scope: RwLock<Scope>,
    /// The user heap bottom
    heap_bottom: AtomicUsize,
    /// The user heap top
    heap_top: AtomicUsize,

    /// The resource limits
    pub rlim: RwLock<Rlimits>,

    /// The child exit wait queue
    pub child_exit_wq: WaitQueue,
    /// `vfork()` / `clone(CLONE_VFORK)` 的逐子进程完成队列。
    /// 创建该子进程的父线程阻塞在这里，等待其 `execve()` 或 `_exit()`。
    pub vfork_wq: WaitQueue,
    /// `vfork_wq` 的伴随标志；状态属于这个子进程，不能由父进程下的
    /// 多个并发 vfork 共享。
    pub vfork_done: AtomicBool,
    /// 当前进程是否由 `vfork()` / `clone(CLONE_VFORK)` 创建。
    pub is_vfork_child: bool,
    /// 进程因默认 stop 信号进入停止态时，用这个等待队列挂起/恢复执行。
    pub stop_wq: WaitQueue,
    /// The exit signal of the thread
    pub exit_signal: Option<Signo>,

    /// The process signal manager
    pub signal: Arc<ProcessSignalManager<RawMutex, WaitQueueWrapper>>,

    /// 最近一次可向父进程汇报的 stop 信号；0 表示当前未停止。
    stopped_signal: AtomicU32,
    /// `waitpid(WUNTRACED)` 只应消费一次 stop 事件，这里记录该事件是否待汇报。
    stop_report_pending: AtomicBool,

    /// The futex table.
    futex_table: FutexTable,

    /// The default mask for file permissions.
    pub umask: AtomicU32,
    
    /// Real user ID
    pub uid: AtomicU32,
    /// Effective user ID
    pub euid: AtomicU32,
    /// Saved user ID
    pub suid: AtomicU32,
    /// Real group ID
    pub gid: AtomicU32,
    /// Effective group ID
    pub egid: AtomicU32,
    /// Saved group ID
    pub sgid: AtomicU32,
    /// 补充组列表，不包含 real/effective/saved gid
    pub supplementary_gids: RwLock<Vec<u32>>,
    /// 被 mlock 锁住的用户虚拟地址区间，元素为 [start, end)
    pub mlock_ranges: RwLock<Vec<(usize, usize)>>,
    /// `/proc/self/coredump_filter` 的最小实现，当前只需要匿名私有内存位。
    pub coredump_filter: AtomicU32,
    /// 被 `MADV_DONTDUMP` 标记的地址区间，元素为 [start, end)。
    pub madvise_dontdump_ranges: RwLock<Vec<(usize, usize)>>,
    /// 被 `MADV_DODUMP` 显式要求写入 core dump 的地址区间，元素为 [start, end)。
    pub madvise_dodump_ranges: RwLock<Vec<(usize, usize)>>,
    /// 被 `MADV_WIPEONFORK` 标记的地址区间，元素为 [start, end)。
    pub wipe_on_fork_ranges: RwLock<Vec<(usize, usize)>>,
    /// CPU pin：>=0 时进程及子线程只在该 CPU 上运行。
    /// init 脚本通过 `STARRY_PIN_CPU=N` 环境变量控制。
    pub cpu_pin: AtomicI32,
    /// First group-exit request, encoded as a wait status.
    pub group_exit_code: AtomicI32,
    /// 进程的 nice 值，范围 [-20, 19]，由 `setpriority(2)` 设置、fork 继承、execve 保留。
    pub nice: AtomicI32,
}

static CORE_PATTERN: RwLock<String> = RwLock::new(String::new());

impl ProcessData {
    /// Create a new [`ProcessData`].
    pub fn new(
        exe_path: String,
        aspace: Arc<Mutex<AddrSpace>>,
        signal_actions: Arc<Mutex<SignalActions>>,
        exit_signal: Option<Signo>,
        is_vfork_child: bool,
    ) -> Self {
        Self {
            exe_path: RwLock::new(exe_path),
            aspace,
            scope: RwLock::new(Scope::new()),
            heap_bottom: AtomicUsize::new(starry_config::USER_HEAP_BASE),
            heap_top: AtomicUsize::new(starry_config::USER_HEAP_BASE + starry_config::USER_HEAP_SIZE),

            rlim: RwLock::default(),

            child_exit_wq: WaitQueue::new(),
            vfork_wq: WaitQueue::new(),
            vfork_done: AtomicBool::new(false),
            is_vfork_child,
            stop_wq: WaitQueue::new(),
            exit_signal,

            signal: Arc::new(ProcessSignalManager::new(
                signal_actions,
                starry_config::SIGNAL_TRAMPOLINE,
            )),

            stopped_signal: AtomicU32::new(0),
            stop_report_pending: AtomicBool::new(false),

            futex_table: FutexTable::new(),

            umask: AtomicU32::new(0o022),
            
            // Default to root user (uid=0, gid=0)
            uid: AtomicU32::new(0),
            euid: AtomicU32::new(0),
            suid: AtomicU32::new(0),
            gid: AtomicU32::new(0),
            egid: AtomicU32::new(0),
            sgid: AtomicU32::new(0),
            supplementary_gids: RwLock::new(Vec::new()),
            mlock_ranges: RwLock::new(Vec::new()),
            coredump_filter: AtomicU32::new(0x1),
            madvise_dontdump_ranges: RwLock::new(Vec::new()),
            madvise_dodump_ranges: RwLock::new(Vec::new()),
            wipe_on_fork_ranges: RwLock::new(Vec::new()),
            cpu_pin: AtomicI32::new(-1),
            group_exit_code: AtomicI32::new(NO_GROUP_EXIT),
            nice: AtomicI32::new(0),
        }
    }

    /// Get the bottom address of the user heap.
    pub fn get_heap_bottom(&self) -> usize {
        self.heap_bottom.load(Ordering::Acquire)
    }

    /// Set the bottom address of the user heap.
    pub fn set_heap_bottom(&self, bottom: usize) {
        self.heap_bottom.store(bottom, Ordering::Release)
    }

    /// Get the top address of the user heap.
    pub fn get_heap_top(&self) -> usize {
        self.heap_top.load(Ordering::Acquire)
    }

    /// Set the top address of the user heap.
    pub fn set_heap_top(&self, top: usize) {
        self.heap_top.store(top, Ordering::Release)
    }

    /// Linux manual: A "clone" child is one which delivers no signal, or a
    /// signal other than SIGCHLD to its parent upon termination.
    pub fn is_clone_child(&self) -> bool {
        self.exit_signal != Some(Signo::SIGCHLD)
    }

    /// Wait status published by the first caller to request a group exit.
    pub fn group_exit_status(&self) -> Option<i32> {
        let status = self.group_exit_code.load(Ordering::Acquire);
        (status != NO_GROUP_EXIT).then_some(status)
    }

    /// Wait status from the group exit request or the last ordinary thread exit.
    pub fn exit_status(&self, process: &Process) -> i32 {
        // axprocess stops updating its exit code once the group is marked exited.
        self.group_exit_status().unwrap_or_else(|| process.exit_code())
    }

    /// 记录一个默认 stop 信号，让父进程后续可通过 `waitpid(WUNTRACED)` 观察到。
    pub fn mark_stopped(&self, signo: Signo) {
        self.stopped_signal.store(signo as u32, Ordering::SeqCst);
        self.stop_report_pending.store(true, Ordering::SeqCst);
    }

    /// 清除停止态，并唤醒在 stop 状态上等待继续执行的线程。
    pub fn resume_stopped(&self) {
        if self.stopped_signal.swap(0, Ordering::SeqCst) != 0 {
            self.stop_wq.notify_all(false);
        }
    }

    /// 当前进程是否还处于 stop 状态。
    pub fn is_stopped(&self) -> bool {
        self.stopped_signal.load(Ordering::SeqCst) != 0
    }

    /// 读取一次待汇报的 stop 信号；`consume=true` 时会把这次 stop 事件消费掉。
    pub fn waitable_stop_signal(&self, consume: bool) -> Option<Signo> {
        let pending = if consume {
            self.stop_report_pending.swap(false, Ordering::SeqCst)
        } else {
            self.stop_report_pending.load(Ordering::SeqCst)
        };
        if !pending {
            return None;
        }
        Signo::from_repr(self.stopped_signal.load(Ordering::SeqCst) as u8)
    }

    /// Returns the futex table for the given key.
    pub fn futex_table_for(&self, key: &FutexKey) -> &FutexTable {
        match key {
            FutexKey::Private { .. } => &self.futex_table,
            FutexKey::Shared { .. } => &SHARED_FUTEX_TABLE,
        }
    }

    /// 唤醒当前进程私有 futex 上阻塞的线程，避免 `exit_group()` 时线程永久睡眠。
    pub fn wake_private_futex_waiters(&self) {
        self.futex_table.notify_all();
    }
}

/// 返回当前全局 core pattern。
pub fn core_pattern() -> String {
    let pattern = CORE_PATTERN.read();
    if pattern.is_empty() {
        String::from("core")
    } else {
        pattern.clone()
    }
}

/// 更新全局 core pattern。
pub fn set_core_pattern(pattern: &str) {
    let mut dst = CORE_PATTERN.write();
    dst.clear();
    dst.push_str(pattern.trim_end_matches('\n'));
}

static SHARED_FUTEX_TABLE: FutexTable = FutexTable::new();

static THREAD_TABLE: RwLock<WeakMap<Pid, Weak<Thread>>> = RwLock::new(WeakMap::new());
static PROCESS_TABLE: RwLock<WeakMap<Pid, Weak<Process>>> = RwLock::new(WeakMap::new());
static PROCESS_GROUP_TABLE: RwLock<WeakMap<Pid, Weak<ProcessGroup>>> = RwLock::new(WeakMap::new());
static SESSION_TABLE: RwLock<WeakMap<Pid, Weak<Session>>> = RwLock::new(WeakMap::new());

/// Add the thread and possibly its process, process group and session to the
/// corresponding tables.
pub fn add_thread_to_table(thread: &Arc<Thread>) {
    let mut thread_table = THREAD_TABLE.write();
    thread_table.insert(thread.tid(), thread);

    let mut process_table = PROCESS_TABLE.write();
    let process = thread.process();
    if process_table.contains_key(&process.pid()) {
        return;
    }
    process_table.insert(process.pid(), process);

    let mut process_group_table = PROCESS_GROUP_TABLE.write();
    let process_group = process.group();
    if process_group_table.contains_key(&process_group.pgid()) {
        return;
    }
    process_group_table.insert(process_group.pgid(), &process_group);

    let mut session_table = SESSION_TABLE.write();
    let session = process_group.session();
    if session_table.contains_key(&session.sid()) {
        return;
    }
    session_table.insert(session.sid(), &session);
}

/// Lists all processes.
pub fn processes() -> Vec<Arc<Process>> {
    PROCESS_TABLE.read().values().collect()
}

fn find_linux_init_process_alias() -> Option<Arc<Process>> {
    processes()
        .into_iter()
        .filter(|proc| !proc.is_zombie() && !proc.threads().is_empty())
        .min_by_key(|proc| proc.pid())
}

/// Finds the thread with the given TID.
pub fn get_thread(tid: Pid) -> LinuxResult<Arc<Thread>> {
    THREAD_TABLE.read().get(&tid).ok_or(LinuxError::ESRCH)
}
/// Finds the process with the given PID.
pub fn get_process(pid: Pid) -> LinuxResult<Arc<Process>> {
    if let Some(proc) = PROCESS_TABLE.read().get(&pid) {
        return Ok(proc);
    }

    let init = init_proc();
    if init.pid() == pid {
        // 中文注释：内核启动早期会先创建 init 进程，再陆续把用户线程加入进程表。
        // 像 `getpgid(1)` 这种直接查询 init 的场景，不能因为表里暂时还没有缓存就误报 `ESRCH`。
        return Ok(init);
    }

    if pid == 1 {
        // 中文注释：当前系统里的第一个可见用户进程未必真的分配到 PID 1，
        // 但很多 Linux 用户态（如 LTP 的 getpgid01）会直接把 `/proc/1`
        // 和 `getpgid(1)` 当成“init 可见入口”。这里给出一个最小兼容别名。
        if let Some(proc) = find_linux_init_process_alias() {
            return Ok(proc);
        }
    }

    Err(LinuxError::ESRCH)
}
/// Finds the process group with the given PGID.
pub fn get_process_group(pgid: Pid) -> LinuxResult<Arc<ProcessGroup>> {
    PROCESS_GROUP_TABLE
        .read()
        .get(&pgid)
        .ok_or(LinuxError::ESRCH)
}
/// Finds the session with the given SID.
pub fn get_session(sid: Pid) -> LinuxResult<Arc<Session>> {
    SESSION_TABLE.read().get(&sid).ok_or(LinuxError::ESRCH)
}

/// Returns umask of the current process.
pub fn current_umask() -> u32 {
    StarryTaskExt::of(&current())
        .process_data()
        .umask
        .load(Ordering::SeqCst)
}
