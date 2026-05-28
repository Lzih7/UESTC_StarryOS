use axerrno::{LinuxError, LinuxResult};
use axhal::time::TimeValue;
use axprocess::{Pid, Thread};
use axtask::current;
use linux_raw_sys::general::{__kernel_old_timeval, RLIM_NLIMITS, RLIMIT_NOFILE, rlimit64, rusage};
use starry_core::{
    resources::AX_FILE_LIMIT,
    task::{ProcessData, StarryTaskExt, ThreadData, get_process},
};

use crate::{
    ptr::{UserConstPtr, UserPtr, nullable},
    time::TimeValueLike,
};

pub fn sys_prlimit64(
    pid: Pid,
    resource: u32,
    new_limit: UserConstPtr<rlimit64>,
    old_limit: UserPtr<rlimit64>,
) -> LinuxResult<isize> {
    if resource >= RLIM_NLIMITS {
        return Err(LinuxError::EINVAL);
    }

    let proc = if pid == 0 {
        StarryTaskExt::of(&current()).thread.process().clone()
    } else {
        get_process(pid)?
    };
    let proc_data: &ProcessData = proc.data().unwrap();

    if let Some(old_limit) = nullable!(old_limit.get_as_mut())? {
        let limit = &proc_data.rlim.read()[resource];
        old_limit.rlim_cur = limit.current;
        old_limit.rlim_max = limit.max;
    }

    if let Some(new_limit) = nullable!(new_limit.get_as_ref())? {
        if new_limit.rlim_cur > new_limit.rlim_max {
            return Err(LinuxError::EINVAL);
        }

        if resource == RLIMIT_NOFILE && new_limit.rlim_max > AX_FILE_LIMIT as u64 {
            // 中文注释：即便是 root，`RLIMIT_NOFILE` 的 hard limit 也不能超过
            // 系统允许的最大打开文件数；LTP 的 setrlimit03 会专门验证这里返回 `EPERM`。
            return Err(LinuxError::EPERM);
        }

        let limit = &mut proc_data.rlim.write()[resource];
        let euid = proc_data
            .euid
            .load(core::sync::atomic::Ordering::Relaxed);
        // 中文注释：root 允许提升 hard limit；非特权进程只能把新 hard limit
        // 设到不超过当前 hard limit 的范围内，否则像 madvise08 里的
        // `setrlimit(RLIMIT_CORE, RLIM_INFINITY)` 会被错误地拦成 EPERM。
        if new_limit.rlim_max > limit.max && euid != 0 {
            return Err(LinuxError::EPERM);
        }

        limit.max = new_limit.rlim_max;
        limit.current = new_limit.rlim_cur;
    }

    Ok(0)
}

#[derive(Default)]
struct Rusage {
    utime: TimeValue,
    stime: TimeValue,
}
impl Rusage {
    fn from_thread(thr: &Thread) -> Self {
        let thr_data = thr.data::<ThreadData>().unwrap();
        let (utime, stime) = thr_data.time.borrow().output();
        Self { utime, stime }
    }

    fn collate(mut self, other: Rusage) -> Self {
        self.utime += other.utime;
        self.stime += other.stime;
        self
    }

    fn to_ctype(&self, usage: &mut rusage) {
        usage.ru_utime = __kernel_old_timeval::from_time_value(self.utime);
        usage.ru_stime = __kernel_old_timeval::from_time_value(self.stime);
    }
}

pub fn sys_getrusage(who: i32, usage: UserPtr<rusage>) -> LinuxResult<isize> {
    const RUSAGE_SELF: i32 = linux_raw_sys::general::RUSAGE_SELF as i32;
    const RUSAGE_CHILDREN: i32 = linux_raw_sys::general::RUSAGE_CHILDREN;
    const RUSAGE_THREAD: i32 = linux_raw_sys::general::RUSAGE_THREAD as i32;

    let curr = current();
    let curr_ext = StarryTaskExt::of(&curr);

    let result = match who {
        RUSAGE_SELF => curr_ext
            .thread
            .process()
            .threads()
            .iter()
            .fold(Rusage::default(), |acc, child| {
                acc.collate(Rusage::from_thread(child))
            }),
        RUSAGE_CHILDREN => {
            let tid = curr_ext.thread.tid();
            curr_ext
                .thread
                .process()
                .threads()
                .iter()
                .filter(|child| child.tid() != tid)
                .fold(Rusage::default(), |acc, child| {
                    acc.collate(Rusage::from_thread(child))
                })
        }
        RUSAGE_THREAD => Rusage::from_thread(&curr_ext.thread),
        _ => return Err(LinuxError::EINVAL),
    };
    result.to_ctype(usage.get_as_mut()?);

    Ok(0)
}
