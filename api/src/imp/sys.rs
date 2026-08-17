use core::ffi::c_char;

use axerrno::{LinuxError, LinuxResult};
use axfs_ng::FS_CONTEXT;
use axtask::current;
use linux_raw_sys::{
    general::{GRND_INSECURE, GRND_NONBLOCK, GRND_RANDOM, membarrier_cmd},
    prctl::{PR_GET_DUMPABLE, PR_SET_DUMPABLE},
    system::{new_utsname, sysinfo},
};
use starry_core::task::{processes, StarryTaskExt};

use crate::ptr::UserPtr;

const NGROUPS_MAX: usize = 65536;

const SUPPORTED_MEMBARRIER_COMMANDS: u32 = membarrier_cmd::MEMBARRIER_CMD_PRIVATE_EXPEDITED as u32
    | membarrier_cmd::MEMBARRIER_CMD_REGISTER_PRIVATE_EXPEDITED as u32
    | membarrier_cmd::MEMBARRIER_CMD_PRIVATE_EXPEDITED_SYNC_CORE as u32
    | membarrier_cmd::MEMBARRIER_CMD_REGISTER_PRIVATE_EXPEDITED_SYNC_CORE as u32
    | membarrier_cmd::MEMBARRIER_CMD_PRIVATE_EXPEDITED_RSEQ as u32
    | membarrier_cmd::MEMBARRIER_CMD_REGISTER_PRIVATE_EXPEDITED_RSEQ as u32;

pub fn sys_prctl(
    option: i32,
    arg2: usize,
    _arg3: usize,
    _arg4: usize,
    _arg5: usize,
) -> LinuxResult<isize> {
    match option as u32 {
        PR_GET_DUMPABLE => Ok(1),
        PR_SET_DUMPABLE => {
            if arg2 > 1 {
                return Err(LinuxError::EINVAL);
            }
            Ok(0)
        }
        _ => Err(LinuxError::EINVAL),
    }
}

pub fn sys_membarrier(cmd: i32, flags: u32, _cpu_id: i32) -> LinuxResult<isize> {
    if flags != 0 {
        return Err(LinuxError::EINVAL);
    }

    match cmd as u32 {
        x if x == membarrier_cmd::MEMBARRIER_CMD_QUERY as u32 => {
            Ok(SUPPORTED_MEMBARRIER_COMMANDS as isize)
        }
        x if x == membarrier_cmd::MEMBARRIER_CMD_PRIVATE_EXPEDITED as u32
            || x == membarrier_cmd::MEMBARRIER_CMD_REGISTER_PRIVATE_EXPEDITED as u32
            || x == membarrier_cmd::MEMBARRIER_CMD_PRIVATE_EXPEDITED_SYNC_CORE as u32
            || x == membarrier_cmd::MEMBARRIER_CMD_REGISTER_PRIVATE_EXPEDITED_SYNC_CORE as u32
            || x == membarrier_cmd::MEMBARRIER_CMD_PRIVATE_EXPEDITED_RSEQ as u32
            || x == membarrier_cmd::MEMBARRIER_CMD_REGISTER_PRIVATE_EXPEDITED_RSEQ as u32 =>
        {
            // 中文注释：当前内核没有跨 CPU 内存屏障需求，线程库这里只需要
            // 看到 syscall 存在并返回成功即可继续运行。
            Ok(0)
        }
        _ => Err(LinuxError::EINVAL),
    }
}

pub fn sys_getuid() -> LinuxResult<isize> {
    let curr = current();
    let proc_data = StarryTaskExt::of(&curr).process_data();
    Ok(proc_data.uid.load(core::sync::atomic::Ordering::Relaxed) as isize)
}

pub fn sys_geteuid() -> LinuxResult<isize> {
    let curr = current();
    let proc_data = StarryTaskExt::of(&curr).process_data();
    Ok(proc_data.euid.load(core::sync::atomic::Ordering::Relaxed) as isize)
}

pub fn sys_getgid() -> LinuxResult<isize> {
    let curr = current();
    let proc_data = StarryTaskExt::of(&curr).process_data();
    Ok(proc_data.gid.load(core::sync::atomic::Ordering::Relaxed) as isize)
}

pub fn sys_getegid() -> LinuxResult<isize> {
    let curr = current();
    let proc_data = StarryTaskExt::of(&curr).process_data();
    Ok(proc_data.egid.load(core::sync::atomic::Ordering::Relaxed) as isize)
}

pub fn sys_getgroups(size: usize, list: UserPtr<u32>) -> LinuxResult<isize> {
    let curr = current();
    let proc_data = StarryTaskExt::of(&curr).process_data();
    let supplementary = proc_data.supplementary_gids.read();
    let group_count = supplementary.len();

    if size == 0 {
        return Ok(group_count as isize);
    }
    if size < group_count {
        return Err(LinuxError::EINVAL);
    }

    // 中文注释：Linux 允许先用 size=0 询问长度，再分配足够的用户缓冲区取回补充组。
    let user_groups = list.get_as_mut_slice(group_count)?;
    user_groups.copy_from_slice(&supplementary);
    Ok(group_count as isize)
}

pub fn sys_setgroups(size: usize, list: UserPtr<u32>) -> LinuxResult<isize> {
    let curr = current();
    let proc_data = StarryTaskExt::of(&curr).process_data();

    if proc_data.euid.load(core::sync::atomic::Ordering::Relaxed) != 0 {
        return Err(LinuxError::EPERM);
    }
    if size > NGROUPS_MAX {
        return Err(LinuxError::EINVAL);
    }

    let groups = if size == 0 {
        &[][..]
    } else {
        list.get_as_mut_slice(size)?
    };

    // 中文注释：这里按 Linux 语义只更新补充组列表，不改 real/effective/saved gid。
    let mut supplementary = proc_data.supplementary_gids.write();
    supplementary.clear();
    supplementary.extend_from_slice(groups);
    Ok(0)
}

pub fn sys_setuid(uid: u32) -> LinuxResult<isize> {
    debug!("sys_setuid <= uid: {}", uid);
    let curr = current();
    let proc_data = StarryTaskExt::of(&curr).process_data();
    let euid = proc_data.euid.load(core::sync::atomic::Ordering::Relaxed);
    
    // Only root (euid=0) can set uid to any value
    // Non-root users can only set uid to their current uid, euid, or suid
    if euid == 0 {
        proc_data.uid.store(uid, core::sync::atomic::Ordering::Relaxed);
        proc_data.euid.store(uid, core::sync::atomic::Ordering::Relaxed);
        proc_data.suid.store(uid, core::sync::atomic::Ordering::Relaxed);
    } else {
        let current_uid = proc_data.uid.load(core::sync::atomic::Ordering::Relaxed);
        let current_suid = proc_data.suid.load(core::sync::atomic::Ordering::Relaxed);
        if uid != euid && uid != current_uid && uid != current_suid {
            return Err(LinuxError::EPERM);
        }
        proc_data.euid.store(uid, core::sync::atomic::Ordering::Relaxed);
    }
    Ok(0)
}

pub fn sys_seteuid(euid: u32) -> LinuxResult<isize> {
    debug!("sys_seteuid <= euid: {}", euid);
    let curr = current();
    let proc_data = StarryTaskExt::of(&curr).process_data();
    let current_euid = proc_data.euid.load(core::sync::atomic::Ordering::Relaxed);
    let current_uid = proc_data.uid.load(core::sync::atomic::Ordering::Relaxed);
    let current_suid = proc_data.suid.load(core::sync::atomic::Ordering::Relaxed);
    
    // Root can set euid to any value
    if current_euid == 0 {
        proc_data.euid.store(euid, core::sync::atomic::Ordering::Relaxed);
    } else if euid == current_uid || euid == current_suid || euid == current_euid {
        proc_data.euid.store(euid, core::sync::atomic::Ordering::Relaxed);
    } else {
        return Err(LinuxError::EPERM);
    }
    Ok(0)
}

pub fn sys_setgid(gid: u32) -> LinuxResult<isize> {
    debug!("sys_setgid <= gid: {}", gid);
    let curr = current();
    let proc_data = StarryTaskExt::of(&curr).process_data();
    let egid = proc_data.egid.load(core::sync::atomic::Ordering::Relaxed);
    
    // Only root (egid=0) can set gid to any value
    // Non-root users can only set gid to their current gid, egid, or sgid
    if egid == 0 {
        proc_data.gid.store(gid, core::sync::atomic::Ordering::Relaxed);
        proc_data.egid.store(gid, core::sync::atomic::Ordering::Relaxed);
        proc_data.sgid.store(gid, core::sync::atomic::Ordering::Relaxed);
    } else {
        let current_gid = proc_data.gid.load(core::sync::atomic::Ordering::Relaxed);
        let current_sgid = proc_data.sgid.load(core::sync::atomic::Ordering::Relaxed);
        if gid != egid && gid != current_gid && gid != current_sgid {
            return Err(LinuxError::EPERM);
        }
        proc_data.egid.store(gid, core::sync::atomic::Ordering::Relaxed);
    }
    Ok(0)
}

const fn pad_str(info: &str) -> [c_char; 65] {
    let mut data: [c_char; 65] = [0; 65];
    // this needs #![feature(const_copy_from_slice)]
    // data[..info.len()].copy_from_slice(info.as_bytes());
    unsafe {
        core::ptr::copy_nonoverlapping(info.as_ptr().cast(), data.as_mut_ptr(), info.len());
    }
    data
}

#[cfg(target_arch = "loongarch64")]
const UTS_MACHINE: &str = "loongarch64";
#[cfg(target_arch = "riscv64")]
const UTS_MACHINE: &str = "riscv64";

const UTSNAME: new_utsname = new_utsname {
    // 中文注释：LTP 的 uname01 只要求 `sysname` 与 Linux 保持一致。
    sysname: pad_str("Linux"),
    nodename: pad_str("Starry - machine[0]"),
    release: pad_str("10.0.0"),
    version: pad_str("10.0.0"),
    machine: pad_str(UTS_MACHINE),
    domainname: pad_str("https://github.com/oscomp/starry-next"),
};

pub fn sys_uname(name: UserPtr<new_utsname>) -> LinuxResult<isize> {
    // 逐字段写入，避免 LA 上 const 整体赋值只写前 4 字段的问题
    let buf = name.get_as_mut()?;
    buf.sysname = pad_str("Linux");
    buf.nodename = pad_str("Starry");
    buf.release = pad_str("10.0.0");
    buf.version = pad_str("10.0.0");
    buf.machine = pad_str(UTS_MACHINE);
    buf.domainname = pad_str("");
    Ok(0)
}

pub fn sys_sysinfo(info: UserPtr<sysinfo>) -> LinuxResult<isize> {
    let info = info.get_as_mut()?;
    info.uptime = 0;
    info.loads = [0, 0, 0];
    info.totalram = 0;
    info.freeram = 0;
    info.sharedram = 0;
    info.bufferram = 0;
    info.totalswap = 0;
    info.freeswap = 0;
    info.procs = processes().len() as _;
    info.totalhigh = 0;
    info.freehigh = 0;
    info.mem_unit = 1;
    Ok(0)
}

#[cfg(target_arch = "riscv64")]
pub fn sys_syslog(action: i32, _buf: UserPtr<c_char>, level: usize) -> LinuxResult<isize> {
    // Linux SYSLOG_ACTION_CONSOLE_LEVEL.  BuildStorm uses `dmesg -n` to
    // temporarily expose the RV-only diagnostics without making the whole
    // test run noisy.  The kernel is built with warn as its static ceiling.
    const SYSLOG_ACTION_CONSOLE_LEVEL: i32 = 8;

    if action != SYSLOG_ACTION_CONSOLE_LEVEL {
        return Ok(0);
    }
    let runtime_level = match level {
        1..=3 => "error",
        4..=8 => "warn",
        _ => return Err(LinuxError::EINVAL),
    };
    axlog::set_max_level(runtime_level);
    Ok(0)
}

#[cfg(target_arch = "loongarch64")]
pub fn sys_syslog(action: i32, _buf: UserPtr<c_char>, level: usize) -> LinuxResult<isize> {
    const SYSLOG_ACTION_CONSOLE_LEVEL: i32 = 8;

    if action != SYSLOG_ACTION_CONSOLE_LEVEL {
        return Ok(0);
    }
    let runtime_level = match level {
        1..=3 => "error",
        4..=8 => "warn",
        _ => return Err(LinuxError::EINVAL),
    };
    axlog::set_max_level(runtime_level);
    Ok(0)
}

bitflags::bitflags! {
    #[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
    pub struct GetRandomFlags: u32 {
        const NONBLOCK = GRND_NONBLOCK;
        const RANDOM = GRND_RANDOM;
        const INSECURE = GRND_INSECURE;
    }
}

pub fn sys_getrandom(buf: UserPtr<u8>, len: usize, flags: u32) -> LinuxResult<isize> {
    if len == 0 {
        return Ok(0);
    }
    let buf = buf.get_as_mut_slice(len)?;
    let flags = GetRandomFlags::from_bits_retain(flags);

    debug!(
        "sys_getrandom <= buf: {:p}, len: {}, flags: {:?}",
        buf, len, flags
    );

    let path = if flags.contains(GetRandomFlags::RANDOM) {
        "/dev/random"
    } else {
        "/dev/urandom"
    };

    let mut f = axfs_ng::File::open(&FS_CONTEXT.lock(), path)?;
    let len = f.read_at(buf, 0)?;

    Ok(len as _)
}
