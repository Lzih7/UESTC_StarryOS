use core::sync::atomic::Ordering;

use axerrno::{LinuxError, LinuxResult};
use axtask::current;
use linux_raw_sys::general::{__user_cap_data_struct, __user_cap_header_struct};
use starry_core::task::{StarryTaskExt, get_process};

use crate::ptr::UserPtr;

fn validate_cap_header(header: &mut __user_cap_header_struct) -> LinuxResult<()> {
    if header.version != 0x20080522 {
        header.version = 0x20080522;
        return Err(LinuxError::EINVAL);
    }
    let _ = get_process(header.pid as u32)?;
    Ok(())
}

pub fn sys_capget(
    header: UserPtr<__user_cap_header_struct>,
    data: UserPtr<__user_cap_data_struct>,
) -> LinuxResult<isize> {
    let header = header.get_as_mut()?;
    validate_cap_header(header)?;

    *data.get_as_mut()? = __user_cap_data_struct {
        effective: u32::MAX,
        permitted: u32::MAX,
        inheritable: u32::MAX,
    };
    Ok(0)
}

pub fn sys_capset(
    header: UserPtr<__user_cap_header_struct>,
    _data: UserPtr<__user_cap_data_struct>,
) -> LinuxResult<isize> {
    let header = header.get_as_mut()?;
    validate_cap_header(header)?;

    Ok(0)
}

pub fn sys_umask(mask: u32) -> LinuxResult<isize> {
    let curr = current();
    let ptr = &StarryTaskExt::of(&curr).process_data().umask;
    let old = ptr.swap(mask, Ordering::SeqCst);
    Ok(old as isize)
}

fn can_switch_uid(target: u32, ruid: u32, euid: u32, suid: u32) -> bool {
    target == u32::MAX || target == ruid || target == euid || target == suid
}

fn can_switch_gid(target: u32, rgid: u32, egid: u32, sgid: u32) -> bool {
    target == u32::MAX || target == rgid || target == egid || target == sgid
}

pub fn sys_setreuid(ruid: u32, euid: u32) -> LinuxResult<isize> {
    let curr = current();
    let proc_data = StarryTaskExt::of(&curr).process_data();
    let old_ruid = proc_data.uid.load(Ordering::Relaxed);
    let old_euid = proc_data.euid.load(Ordering::Relaxed);
    let old_suid = proc_data.suid.load(Ordering::Relaxed);
    let privileged = old_euid == 0;

    // 中文注释：非特权进程只能在 ruid/euid/suid 之间切换。
    if !privileged
        && (!can_switch_uid(ruid, old_ruid, old_euid, old_suid)
            || !can_switch_uid(euid, old_ruid, old_euid, old_suid))
    {
        return Err(LinuxError::EPERM);
    }

    let new_ruid = if ruid == u32::MAX { old_ruid } else { ruid };
    let new_euid = if euid == u32::MAX { old_euid } else { euid };

    proc_data.uid.store(new_ruid, Ordering::Relaxed);
    proc_data.euid.store(new_euid, Ordering::Relaxed);

    // 中文注释：Linux 的 setreuid 会在改变 real uid 或把 euid 设成非旧 ruid 时同步 suid。
    if ruid != u32::MAX || (euid != u32::MAX && new_euid != old_ruid) {
        proc_data.suid.store(new_euid, Ordering::Relaxed);
    }

    Ok(0)
}

pub fn sys_setresuid(ruid: u32, euid: u32, suid: u32) -> LinuxResult<isize> {
    let curr = current();
    let proc_data = StarryTaskExt::of(&curr).process_data();
    let old_ruid = proc_data.uid.load(Ordering::Relaxed);
    let old_euid = proc_data.euid.load(Ordering::Relaxed);
    let old_suid = proc_data.suid.load(Ordering::Relaxed);
    let privileged = old_euid == 0;

    // 中文注释：seteuid() 常走 setresuid(-1, euid, -1)，这里保留 suid 以支持恢复 root。
    if !privileged
        && (!can_switch_uid(ruid, old_ruid, old_euid, old_suid)
            || !can_switch_uid(euid, old_ruid, old_euid, old_suid)
            || !can_switch_uid(suid, old_ruid, old_euid, old_suid))
    {
        return Err(LinuxError::EPERM);
    }

    if ruid != u32::MAX {
        proc_data.uid.store(ruid, Ordering::Relaxed);
    }
    if euid != u32::MAX {
        proc_data.euid.store(euid, Ordering::Relaxed);
    }
    if suid != u32::MAX {
        proc_data.suid.store(suid, Ordering::Relaxed);
    }

    Ok(0)
}

pub fn sys_setresgid(rgid: u32, egid: u32, sgid: u32) -> LinuxResult<isize> {
    let curr = current();
    let proc_data = StarryTaskExt::of(&curr).process_data();
    let old_rgid = proc_data.gid.load(Ordering::Relaxed);
    let old_egid = proc_data.egid.load(Ordering::Relaxed);
    let old_sgid = proc_data.sgid.load(Ordering::Relaxed);
    let privileged = old_egid == 0;

    if !privileged
        && (!can_switch_gid(rgid, old_rgid, old_egid, old_sgid)
            || !can_switch_gid(egid, old_rgid, old_egid, old_sgid)
            || !can_switch_gid(sgid, old_rgid, old_egid, old_sgid))
    {
        return Err(LinuxError::EPERM);
    }

    if rgid != u32::MAX {
        proc_data.gid.store(rgid, Ordering::Relaxed);
    }
    if egid != u32::MAX {
        proc_data.egid.store(egid, Ordering::Relaxed);
    }
    if sgid != u32::MAX {
        proc_data.sgid.store(sgid, Ordering::Relaxed);
    }

    Ok(0)
}

pub fn sys_setregid(rgid: u32, egid: u32) -> LinuxResult<isize> {
    let curr = current();
    let proc_data = StarryTaskExt::of(&curr).process_data();
    let old_rgid = proc_data.gid.load(Ordering::Relaxed);
    let old_egid = proc_data.egid.load(Ordering::Relaxed);
    let old_sgid = proc_data.sgid.load(Ordering::Relaxed);
    let privileged = old_egid == 0;

    if !privileged
        && (!can_switch_gid(rgid, old_rgid, old_egid, old_sgid)
            || !can_switch_gid(egid, old_rgid, old_egid, old_sgid))
    {
        return Err(LinuxError::EPERM);
    }

    let new_rgid = if rgid == u32::MAX { old_rgid } else { rgid };
    let new_egid = if egid == u32::MAX { old_egid } else { egid };

    proc_data.gid.store(new_rgid, Ordering::Relaxed);
    proc_data.egid.store(new_egid, Ordering::Relaxed);

    // Mirror setreuid: sync sgid when real gid changes or egid is set to non-old-rgid
    if rgid != u32::MAX || (egid != u32::MAX && new_egid != old_rgid) {
        proc_data.sgid.store(new_egid, Ordering::Relaxed);
    }

    Ok(0)
}
