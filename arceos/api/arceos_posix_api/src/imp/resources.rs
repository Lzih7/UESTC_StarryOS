use crate::ctypes;
use axerrno::LinuxError;
use core::ffi::c_int;
use linux_raw_sys::general::RLIMIT_FSIZE;
use starry_core::task::{current, StarryTaskExt};

/// Get resource limitations
///
/// TODO: support more resource types
pub unsafe fn sys_getrlimit(resource: c_int, rlimits: *mut ctypes::rlimit) -> c_int {
    debug!("sys_getrlimit <= {} {:#x}", resource, rlimits as usize);
    syscall_body!(sys_getrlimit, {
        match resource as u32 {
            ctypes::RLIMIT_DATA => {}
            ctypes::RLIMIT_STACK => {}
            ctypes::RLIMIT_NOFILE => {}
            RLIMIT_FSIZE => {}
            _ => return Err(LinuxError::EINVAL),
        }
        if rlimits.is_null() {
            return Ok(0);
        }
        match resource as u32 {
            ctypes::RLIMIT_STACK => unsafe {
                (*rlimits).rlim_cur = axconfig::TASK_STACK_SIZE as _;
                (*rlimits).rlim_max = axconfig::TASK_STACK_SIZE as _;
            },
            #[cfg(feature = "fd")]
            ctypes::RLIMIT_NOFILE => unsafe {
                (*rlimits).rlim_cur = super::fd_ops::AX_FILE_LIMIT as _;
                (*rlimits).rlim_max = super::fd_ops::AX_FILE_LIMIT as _;
            },
            RLIMIT_FSIZE => unsafe {
                let curr = current();
                let proc = StarryTaskExt::of(&curr).process_data();
                let rlim = proc.rlim.read();
                let fsize_limit = &rlim[RLIMIT_FSIZE];
                (*rlimits).rlim_cur = fsize_limit.current;
                (*rlimits).rlim_max = fsize_limit.max;
            },
            _ => {}
        }
        Ok(0)
    })
}

/// Set resource limitations
///
/// TODO: support more resource types
pub unsafe fn sys_setrlimit(resource: c_int, rlimits: *mut crate::ctypes::rlimit) -> c_int {
    debug!("sys_setrlimit <= {} {:#x}", resource, rlimits as usize);
    syscall_body!(sys_setrlimit, {
        match resource as u32 {
            crate::ctypes::RLIMIT_DATA => {}
            crate::ctypes::RLIMIT_STACK => {}
            crate::ctypes::RLIMIT_NOFILE => {}
            RLIMIT_FSIZE => {}
            _ => return Err(LinuxError::EINVAL),
        }
        if rlimits.is_null() {
            return Ok(0);
        }
        match resource as u32 {
            crate::ctypes::RLIMIT_NOFILE => unsafe {
                let curr = current();
                let proc = StarryTaskExt::of(&curr).process_data();
                let mut rlim = proc.rlim.write();
                let cur = (*rlimits).rlim_cur;
                let max = (*rlimits).rlim_max;
                if cur > max {
                    return Err(LinuxError::EINVAL);
                }
                // 中文注释：`RLIMIT_NOFILE` 不能提升到系统支持的最大打开文件数
                // 之上；LTP 的 setrlimit03 会把 hard limit 设成 `nr_open + 1`
                //，这里需要返回 `EPERM`。
                if max > super::fd_ops::AX_FILE_LIMIT as u64 {
                    return Err(LinuxError::EPERM);
                }
                rlim[crate::ctypes::RLIMIT_NOFILE] =
                    starry_core::resources::Rlimit::new(cur, max);
            },
            RLIMIT_FSIZE => unsafe {
                let curr = current();
                let proc = StarryTaskExt::of(&curr).process_data();
                let mut rlim = proc.rlim.write();
                let cur = (*rlimits).rlim_cur;
                let max = (*rlimits).rlim_max;
                if cur > max {
                    return Err(LinuxError::EINVAL);
                }
                if max > rlim[RLIMIT_FSIZE].max {
                    return Err(LinuxError::EPERM);
                }
                rlim[RLIMIT_FSIZE] = starry_core::resources::Rlimit::new(cur, max);
            },
            _ => {}
        }
        Ok(0)
    })
}
