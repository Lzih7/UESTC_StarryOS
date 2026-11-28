use axerrno::{LinuxError, LinuxResult};
use axhal::time::TimeValue;
use axtask::{AxCpuMask, current};
use core::ffi::c_int;
use linux_raw_sys::general::{
    __kernel_clockid_t, CLOCK_MONOTONIC, CLOCK_PROCESS_CPUTIME_ID, CLOCK_REALTIME,
    CLOCK_THREAD_CPUTIME_ID, PRIO_PGRP, PRIO_PROCESS, PRIO_USER, TIMER_ABSTIME, timespec,
};
use alloc::{sync::Arc, vec, vec::Vec};
use axprocess::Process;
use core::sync::atomic::Ordering;
use starry_core::task::{
    ProcessData, StarryTaskExt, ThreadData, get_process, get_process_group, get_thread,
    processes,
};

use crate::{
    ptr::{UserConstPtr, UserPtr, nullable},
    signal::have_signals,
    time::TimeValueLike,
};

pub fn sys_sched_yield() -> LinuxResult<isize> {
    axtask::yield_now();
    Ok(0)
}

fn sleep_impl(clock: impl Fn() -> TimeValue, dur: TimeValue) -> TimeValue {
    debug!("sleep_impl <= {:?}", dur);
    let start = clock();

    while clock() < start + dur {
        if have_signals() {
            break;
        }
        axtask::yield_now();
    }

    clock() - start
}

/// Sleep some nanoseconds
pub fn sys_nanosleep(req: UserConstPtr<timespec>, rem: UserPtr<timespec>) -> LinuxResult<isize> {
    let req = req.get_as_ref()?;

    let dur = req.try_into_time_value()?;
    debug!("sys_nanosleep <= req: {:?}", dur);

    let actual = sleep_impl(axhal::time::monotonic_time, dur);

    if let Some(diff) = dur.checked_sub(actual) {
        debug!("sys_nanosleep => rem: {:?}", diff);
        if let Some(rem) = nullable!(rem.get_as_mut())? {
            *rem = timespec::from_time_value(diff);
        }
        Err(LinuxError::EINTR)
    } else {
        Ok(0)
    }
}

pub fn sys_clock_nanosleep(
    clock_id: __kernel_clockid_t,
    flags: u32,
    req: UserConstPtr<timespec>,
    rem: UserPtr<timespec>,
) -> LinuxResult<isize> {
    let clock = match clock_id as u32 {
        CLOCK_REALTIME => axhal::time::wall_time,
        CLOCK_MONOTONIC => axhal::time::monotonic_time,
        // CPU 时间时钟在当前内核里还没有完整实现，按 Linux 语义返回不支持。
        CLOCK_PROCESS_CPUTIME_ID | CLOCK_THREAD_CPUTIME_ID => {
            return Err(LinuxError::EOPNOTSUPP);
        }
        _ => {
            warn!("Unsupported clock_id: {}", clock_id);
            return Err(LinuxError::EINVAL);
        }
    };

    let req = req.get_as_ref()?.try_into_time_value()?;
    debug!(
        "sys_clock_nanosleep <= clock_id: {}, flags: {}, req: {:?}",
        clock_id, flags, req
    );

    let dur = if flags & TIMER_ABSTIME != 0 {
        req.saturating_sub(clock())
    } else {
        req
    };

    let actual = sleep_impl(clock, dur);

    if let Some(diff) = dur.checked_sub(actual) {
        debug!("sys_clock_nanosleep => rem: {:?}", diff);
        if let Some(rem) = nullable!(rem.get_as_mut())? {
            *rem = timespec::from_time_value(diff);
        }
        Err(LinuxError::EINTR)
    } else {
        Ok(0)
    }
}

pub fn sys_sched_getaffinity(
    pid: i32,
    cpusetsize: usize,
    user_mask: UserPtr<u8>,
) -> LinuxResult<isize> {
    if cpusetsize * 8 < axconfig::SMP {
        return Err(LinuxError::EINVAL);
    }

    let _ = pid;

    let mask = current().cpumask();
    let mask_bytes = mask.as_bytes();
    user_mask
        .get_as_mut_slice(mask_bytes.len())?
        .copy_from_slice(mask_bytes);

    // 中文注释：Linux 成功返回的是“实际写回的 cpumask 字节数”，不是 0。
    // 一些用户态程序会据此判断 affinity mask 是否有效；返回 0 会把“成功”
    // 误读成“没有可用 CPU”，进而在后续解析 CPU 号时直接报 EINVAL。
    Ok(mask_bytes.len() as isize)
}

pub fn sys_sched_setaffinity(
    pid: i32,
    cpusetsize: usize,
    user_mask: UserConstPtr<u8>,
) -> LinuxResult<isize> {
    let size = cpusetsize.min(axconfig::SMP.div_ceil(8));
    let user_mask = user_mask.get_as_slice(size)?;
    let mut cpu_mask = AxCpuMask::new();

    for i in 0..(size * 8).min(axconfig::SMP) {
        if user_mask[i / 8] & (1 << (i % 8)) != 0 {
            cpu_mask.set(i, true);
        }
    }

    let _ = pid;
    if !axtask::set_current_affinity(cpu_mask) {
        // 中文注释：空 mask 或当前实现无法接受的 affinity，按 Linux 语义返回 EINVAL。
        return Err(LinuxError::EINVAL);
    }

    Ok(0)
}

#[repr(C)]
pub struct sched_param {
    sched_priority: c_int,
}

pub fn sys_sched_getscheduler(pid: i32) -> LinuxResult<isize> {
    // Only current task is supported
    if pid != 0 {
        return Err(LinuxError::EPERM);
    }
    Ok(0) // SCHED_OTHER
}

pub fn sys_sched_setscheduler(
    pid: i32,
    policy: i32,
    param: UserConstPtr<sched_param>,
) -> LinuxResult<isize> {
    if pid != 0 {
        return Err(LinuxError::EPERM);
    }
    match policy {
        1 | 2 | 0 => {} // SCHED_FIFO, SCHED_RR, SCHED_OTHER
        _ => return Err(LinuxError::EINVAL),
    }
    let _param = param.get_as_ref()?;
    Ok(0)
}

pub fn sys_sched_getparam(
    pid: i32,
    param: UserPtr<sched_param>,
) -> LinuxResult<isize> {
    if pid != 0 {
        return Err(LinuxError::EPERM);
    }
    let p = param.get_as_mut()?;
    p.sched_priority = 0;
    Ok(0)
}

/// nice 值的合法范围（Linux 的 MIN_NICE / MAX_NICE）。
const MIN_NICE: i32 = -20;
const MAX_NICE: i32 = 19;

fn proc_data_of(proc: &Process) -> LinuxResult<&ProcessData> {
    proc.data::<ProcessData>().ok_or(LinuxError::ESRCH)
}

/// 按 `which`/`who` 收集 `getpriority`/`setpriority` 的目标进程。
///
/// - `PRIO_PROCESS`：`who` 为 PID（也接受 TID，作用到其所属进程），0 表示调用者；
/// - `PRIO_PGRP`：`who` 为进程组 ID，0 表示调用者所在进程组；
/// - `PRIO_USER`：`who` 为真实 UID，0 表示调用者的真实 UID。
///
/// 没有任何匹配进程时返回 `ESRCH`，`which` 非法时返回 `EINVAL`。
fn priority_targets(which: u32, who: u32) -> LinuxResult<Vec<Arc<Process>>> {
    let curr = current();
    let curr_proc = StarryTaskExt::of(&curr).thread.process().clone();

    let targets: Vec<Arc<Process>> = match which {
        PRIO_PROCESS => {
            if who == 0 {
                vec![curr_proc]
            } else {
                let proc = get_process(who)
                    .or_else(|_| get_thread(who).map(|t| t.process().clone()))?;
                vec![proc]
            }
        }
        PRIO_PGRP => {
            let group = if who == 0 {
                curr_proc.group()
            } else {
                get_process_group(who)?
            };
            group.processes().into_iter().filter(|p| !p.is_zombie()).collect()
        }
        PRIO_USER => {
            let uid = if who == 0 {
                proc_data_of(&curr_proc)?.uid.load(Ordering::Relaxed)
            } else {
                who
            };
            processes()
                .into_iter()
                .filter(|p| !p.is_zombie())
                .filter(|p| {
                    proc_data_of(p).is_ok_and(|d| d.uid.load(Ordering::Relaxed) == uid)
                })
                .collect()
        }
        _ => return Err(LinuxError::EINVAL),
    };

    if targets.is_empty() {
        Err(LinuxError::ESRCH)
    } else {
        Ok(targets)
    }
}

/// 把 nice 同步给调度器：进程内每个线程对应一个调度任务，逐个设置。
///
/// 在 CFS 下，nice 决定任务权重，从而决定 vruntime 的增长速度；
/// 在不支持优先级的调度器（RR/FIFO）下 `set_task_priority` 返回 false，这里忽略即可。
pub(crate) fn apply_nice_to_threads(proc: &Process, nice: i32) {
    for thread in proc.threads() {
        if let Some(task) = thread
            .data::<ThreadData>()
            .and_then(|data| data.get_task().ok())
        {
            axtask::set_task_priority(&task, nice as isize);
        }
    }
}

/// `getpriority(2)` 的系统调用层返回值是 `20 - nice`（范围 1..=40，避免与负错误码混淆），
/// 由 libc 再换算回 nice。多个目标时返回其中最高的优先级（即最小的 nice）。
pub fn sys_getpriority(which: u32, who: u32) -> LinuxResult<isize> {
    debug!("sys_getpriority <= which: {}, who: {}", which, who);

    let mut min_nice = MAX_NICE;
    for proc in priority_targets(which, who)? {
        min_nice = min_nice.min(proc_data_of(&proc)?.nice.load(Ordering::Relaxed));
    }
    Ok((20 - min_nice) as isize)
}

/// `setpriority(2)`：把所有匹配进程的 nice 值设置为 `prio`（超出范围时截断到 [-20, 19]）。
///
/// 权限检查遵循 Linux 语义：
/// - 调用者 euid 非 0 时，只能修改真实或有效 UID 与自身 euid 相同的进程，否则 `EPERM`；
/// - 非 root 调用者不能把 nice 调低（即提高优先级），否则 `EACCES`。
///
/// 注意：当前调度器为 round-robin，nice 值会被记录并通过 `getpriority`、
/// `/proc/<pid>/stat` 反映出来，但不影响时间片分配。
pub fn sys_setpriority(which: u32, who: u32, prio: i32) -> LinuxResult<isize> {
    debug!("sys_setpriority <= which: {}, who: {}, prio: {}", which, who, prio);

    let nice = prio.clamp(MIN_NICE, MAX_NICE);
    let targets = priority_targets(which, who)?;

    let curr = current();
    let curr_data = StarryTaskExt::of(&curr).process_data();
    let caller_euid = curr_data.euid.load(Ordering::Relaxed);
    let privileged = caller_euid == 0;

    // Linux 对每个匹配目标逐一尝试，最后报告遇到的错误（若有）。
    let mut error = None;
    for proc in targets {
        let data = proc_data_of(&proc)?;
        if !privileged
            && data.uid.load(Ordering::Relaxed) != caller_euid
            && data.euid.load(Ordering::Relaxed) != caller_euid
        {
            error = Some(LinuxError::EPERM);
            continue;
        }
        if !privileged && nice < data.nice.load(Ordering::Relaxed) {
            error = Some(LinuxError::EACCES);
            continue;
        }
        data.nice.store(nice, Ordering::Relaxed);
        apply_nice_to_threads(&proc, nice);
    }

    match error {
        Some(err) => Err(err),
        None => Ok(0),
    }
}

/// LoongArch 版 cyclictest 使用 sched_getattr（而非 sched_getparam）获取调度参数。
/// 提供最小桩实现，返回 SCHED_OTHER / priority=0。
pub fn sys_sched_getattr(
    pid: i32,
    attr: UserPtr<u8>,
    size: u32,
    _flags: u32,
) -> LinuxResult<isize> {
    if pid != 0 {
        return Err(LinuxError::EPERM);
    }
    // sched_attr: size(4) + policy(4) + flags(8) + nice(4) + priority(4) + runtime(8) + deadline(8) + period(8) = 48 bytes
    if size < 48 {
        return Err(LinuxError::EINVAL);
    }
    let zeros = [0u8; 48];
    attr.write_bytes(&zeros)?;
    Ok(0)
}

pub fn sys_sched_setattr(
    pid: i32,
    _attr: UserConstPtr<u8>,
    _flags: u32,
) -> LinuxResult<isize> {
    if pid != 0 {
        return Err(LinuxError::EPERM);
    }
    Ok(0)
}
