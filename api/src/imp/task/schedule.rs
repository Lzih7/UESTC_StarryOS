use axerrno::{LinuxError, LinuxResult};
use axhal::time::TimeValue;
use axtask::{AxCpuMask, current};
use core::{ffi::c_int, time::Duration};
use linux_raw_sys::general::{
    __kernel_clockid_t, CLOCK_MONOTONIC, CLOCK_PROCESS_CPUTIME_ID, CLOCK_REALTIME,
    CLOCK_THREAD_CPUTIME_ID, PRIO_PGRP, PRIO_PROCESS, PRIO_USER, TIMER_ABSTIME, timespec,
};
use starry_core::task::{get_process, get_process_group};

use crate::{
    ptr::{UserConstPtr, UserPtr, nullable},
    signal::have_signals,
    time::TimeValueLike,
};

pub fn sys_sched_yield() -> LinuxResult<isize> {
    axtask::yield_now();
    Ok(0)
}

const MAX_SLEEP_SLICE: Duration = Duration::from_millis(50);

fn sleep_impl(clock: impl Fn() -> TimeValue, dur: TimeValue) -> TimeValue {
    debug!("sleep_impl <= {:?}", dur);
    let start = clock();
    let deadline = start + dur;

    while let Some(remaining) = deadline.checked_sub(clock()) {
        if remaining.is_zero() {
            break;
        }
        if have_signals() {
            break;
        }
        // 中文注释：axtask 的底层定时器使用 realtime/wall clock deadline，
        // 这里先把"还剩多久"折算成相对时长，再挂到 wall clock 上，避免把
        // CLOCK_MONOTONIC 的绝对时间直接喂给另一个时钟域。
        let sleep_for = remaining.min(MAX_SLEEP_SLICE);
        axtask::sleep_until(axhal::time::wall_time() + sleep_for);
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

    // TODO: support other threads
    if pid != 0 {
        return Err(LinuxError::EPERM);
    }

    let mask = current().cpumask();
    let mask_bytes = mask.as_bytes();
    user_mask
        .get_as_mut_slice(mask_bytes.len())?
        .copy_from_slice(mask_bytes);

    // 中文注释：Linux 成功返回的是"实际写回的 cpumask 字节数"，不是 0。
    // 一些用户态程序会据此判断 affinity mask 是否有效；返回 0 会把"成功"
    // 误读成"没有可用 CPU"，进而在后续解析 CPU 号时直接报 EINVAL。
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

    // TODO: support other threads
    if pid != 0 {
        return Err(LinuxError::EPERM);
    }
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

pub fn sys_sched_get_priority_max(policy: i32) -> LinuxResult<isize> {
    match policy {
        1 => Ok(99),  // SCHED_FIFO
        2 => Ok(99),  // SCHED_RR
        0 => Ok(0),   // SCHED_OTHER
        _ => Err(LinuxError::EINVAL),
    }
}

pub fn sys_sched_get_priority_min(policy: i32) -> LinuxResult<isize> {
    match policy {
        1 => Ok(1),   // SCHED_FIFO
        2 => Ok(1),   // SCHED_RR
        0 => Ok(0),   // SCHED_OTHER
        _ => Err(LinuxError::EINVAL),
    }
}

pub fn sys_getpriority(which: u32, who: u32) -> LinuxResult<isize> {
    debug!("sys_getpriority <= which: {}, who: {}", which, who);

    match which {
        PRIO_PROCESS => {
            if who != 0 {
                let _proc = get_process(who)?;
            }
            Ok(20)
        }
        PRIO_PGRP => {
            if who != 0 {
                let _pg = get_process_group(who)?;
            }
            Ok(20)
        }
        PRIO_USER => {
            if who == 0 {
                Ok(20)
            } else {
                Err(LinuxError::ESRCH)
            }
        }
        _ => Err(LinuxError::EINVAL),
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
    // Linux 不同版本 `struct sched_attr` 的大小不同。musl 的
    // `sched_getparam()` 在 LoongArch 上可能内部转调 `sched_getattr`
    // 并传入 `sizeof(struct sched_param) = 4`。这里只拒绝明显非法的
    // size，其余全部接受并填充零值。
    if size < 4 {
        return Err(LinuxError::EINVAL);
    }
    let fill_len = 48.min(size as usize);
    let zeros = [0u8; 48];
    attr.write_bytes(&zeros[..fill_len])?;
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
