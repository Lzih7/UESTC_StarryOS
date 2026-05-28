use alloc::{string::String, vec::Vec};
use core::ffi::{c_char, c_int};

use axerrno::{LinuxError, LinuxResult};
use axfs_ng_vfs::{Location, NodePermission};
use axsync::RawMutex;
use linux_raw_sys::general::{
    __kernel_fsid_t, AT_EMPTY_PATH, AT_NO_AUTOMOUNT, AT_STATX_SYNC_TYPE, AT_SYMLINK_NOFOLLOW,
    R_OK, STATX_BASIC_STATS, STATX_BTIME, STATX_DIOALIGN, STATX_MNT_ID, STATX_MNT_ID_UNIQUE,
    STATX_SUBVOL, STATX_WRITE_ATOMIC, STATX__RESERVED, W_OK, X_OK, stat, statfs, statx,
};

use crate::{
    file::{Directory, File, Pipe, Socket, UnixSocket, get_file_like, resolve_at, with_fs},
    ptr::{UserConstPtr, UserPtr, nullable},
    sys_getegid, sys_geteuid, sys_getgid, sys_getuid,
};

fn check_search_perm_bits(mode_bits: u16, uid: u32, gid: u32, euid: u32, egid: u32) -> LinuxResult<()> {
    if euid == 0 {
        return Ok(());
    }

    let check_bits = if euid == uid {
        NodePermission::OWNER_EXEC.bits()
    } else if egid == gid {
        NodePermission::GROUP_EXEC.bits()
    } else {
        NodePermission::OTHER_EXEC.bits()
    };

    if (mode_bits & check_bits) == 0 {
        return Err(LinuxError::EACCES);
    }
    Ok(())
}

fn check_parent_search_perm_stat(dirfd: c_int, path: &str) -> LinuxResult<()> {
    let euid = sys_geteuid()? as u32;
    if euid == 0 {
        return Ok(());
    }
    let egid = sys_getegid()? as u32;

    let is_absolute = path.starts_with('/');
    let mut parts = Vec::new();
    for part in path.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                if parts.pop().is_none() && !is_absolute {
                    return Err(LinuxError::ENOENT);
                }
            }
            _ => parts.push(part),
        }
    }

    let mut current = if is_absolute {
        String::from("/")
    } else {
        String::new()
    };
    for part in parts.iter().take(parts.len().saturating_sub(1)) {
        if !current.is_empty() && current != "/" {
            current.push('/');
        }
        current.push_str(part);

        let stat =
            with_fs(dirfd, |fs| Ok(crate::file::metadata_to_kstat(&fs.resolve(current.as_str())?.metadata()?)))?;
        check_search_perm_bits(stat.mode as u16, stat.uid, stat.gid, euid, egid)?;
    }
    Ok(())
}

/// Get the file metadata by `path` and write into `statbuf`.
///
/// Return 0 if success.
#[cfg(target_arch = "x86_64")]
pub fn sys_stat(path: UserConstPtr<c_char>, statbuf: UserPtr<stat>) -> LinuxResult<isize> {
    use linux_raw_sys::general::AT_FDCWD;

    sys_fstatat(AT_FDCWD, path, statbuf, 0)
}

/// Get file metadata by `fd` and write into `statbuf`.
///
/// Return 0 if success.
pub fn sys_fstat(fd: i32, statbuf: UserPtr<stat>) -> LinuxResult<isize> {
    sys_fstatat(fd, 0.into(), statbuf, AT_EMPTY_PATH)
}

/// Get the metadata of the symbolic link and write into `buf`.
///
/// Return 0 if success.
#[cfg(target_arch = "x86_64")]
pub fn sys_lstat(path: UserConstPtr<c_char>, statbuf: UserPtr<stat>) -> LinuxResult<isize> {
    use linux_raw_sys::general::{AT_FDCWD, AT_SYMLINK_NOFOLLOW};

    sys_fstatat(AT_FDCWD, path, statbuf, AT_SYMLINK_NOFOLLOW)
}

pub fn sys_fstatat(
    dirfd: i32,
    path: UserConstPtr<c_char>,
    statbuf: UserPtr<stat>,
    flags: u32,
) -> LinuxResult<isize> {
    if path.is_null() && flags & AT_EMPTY_PATH == 0 {
        return Err(LinuxError::EFAULT);
    }
    let path = nullable!(path.get_as_str())?;
    let statbuf = statbuf.get_as_mut()?;

    if let Some(path) = path {
        check_parent_search_perm_stat(dirfd, path)?;
    }

    *statbuf = resolve_at(dirfd, path, flags)?.stat()?.into();

    Ok(0)
}

pub fn sys_statx(
    dirfd: c_int,
    path: UserConstPtr<c_char>,
    flags: u32,
    mask: u32,
    statxbuf: UserPtr<statx>,
) -> LinuxResult<isize> {
    // `statx()` uses pathname, dirfd, and flags to identify the target
    // file in one of the following ways:

    // An absolute pathname(situation 1)
    //        If pathname begins with a slash, then it is an absolute
    //        pathname that identifies the target file.  In this case,
    //        dirfd is ignored.

    // A relative pathname(situation 2)
    //        If pathname is a string that begins with a character other
    //        than a slash and dirfd is AT_FDCWD, then pathname is a
    //        relative pathname that is interpreted relative to the
    //        process's current working directory.

    // A directory-relative pathname(situation 3)
    //        If pathname is a string that begins with a character other
    //        than a slash and dirfd is a file descriptor that refers to
    //        a directory, then pathname is a relative pathname that is
    //        interpreted relative to the directory referred to by dirfd.
    //        (See openat(2) for an explanation of why this is useful.)

    // By file descriptor(situation 4)
    //        If pathname is an empty string (or NULL since Linux 6.11)
    //        and the AT_EMPTY_PATH flag is specified in flags (see
    //        below), then the target file is the one referred to by the
    //        file descriptor dirfd.

    if path.is_null() && flags & AT_EMPTY_PATH == 0 {
        return Err(LinuxError::EFAULT);
    }
    let supported_flags = AT_EMPTY_PATH | AT_SYMLINK_NOFOLLOW | AT_NO_AUTOMOUNT | AT_STATX_SYNC_TYPE;
    if flags & !supported_flags != 0 {
        return Err(LinuxError::EINVAL);
    }
    let supported_mask = STATX_BASIC_STATS
        | STATX_BTIME
        | STATX_MNT_ID
        | STATX_DIOALIGN
        | STATX_MNT_ID_UNIQUE
        | STATX_SUBVOL
        | STATX_WRITE_ATOMIC;
    if mask & STATX__RESERVED != 0 || mask & !supported_mask != 0 {
        return Err(LinuxError::EINVAL);
    }
    let path = nullable!(path.get_as_str())?;
    debug!(
        "sys_statx <= dirfd: {}, path: {:?}, flags: {}",
        dirfd, path, flags
    );

    let statxbuf = statxbuf.get_as_mut()?;
    if let Some(path) = path {
        check_parent_search_perm_stat(dirfd, path)?;
    }
    *statxbuf = resolve_at(dirfd, path, flags)?.stat()?.into();

    Ok(0)
}

#[cfg(target_arch = "x86_64")]
pub fn sys_access(path: UserConstPtr<c_char>, mode: u32) -> LinuxResult<isize> {
    use linux_raw_sys::general::AT_FDCWD;

    sys_faccessat2(AT_FDCWD, path, mode, 0)
}

fn check_mode_bits(stat: &crate::file::Kstat, uid: u32, gid: u32, mode: u32) -> LinuxResult<()> {
    let mode_bits = stat.mode as u16;

    // access() 对 root 有特殊语义：读/写总是允许，执行需要至少有一个执行位。
    if uid == 0 {
        if mode == 0 || (mode & (R_OK | W_OK)) == mode {
            return Ok(());
        }
        if mode & X_OK != 0
            && (mode_bits
                & (NodePermission::OWNER_EXEC.bits()
                    | NodePermission::GROUP_EXEC.bits()
                    | NodePermission::OTHER_EXEC.bits()))
                == 0
        {
            return Err(LinuxError::EACCES);
        }
        return Ok(());
    }

    let check_bits = if uid == stat.uid {
        let mut bits = 0u16;
        if mode & R_OK != 0 {
            bits |= NodePermission::OWNER_READ.bits();
        }
        if mode & W_OK != 0 {
            bits |= NodePermission::OWNER_WRITE.bits();
        }
        if mode & X_OK != 0 {
            bits |= NodePermission::OWNER_EXEC.bits();
        }
        bits
    } else if gid == stat.gid {
        let mut bits = 0u16;
        if mode & R_OK != 0 {
            bits |= NodePermission::GROUP_READ.bits();
        }
        if mode & W_OK != 0 {
            bits |= NodePermission::GROUP_WRITE.bits();
        }
        if mode & X_OK != 0 {
            bits |= NodePermission::GROUP_EXEC.bits();
        }
        bits
    } else {
        let mut bits = 0u16;
        if mode & R_OK != 0 {
            bits |= NodePermission::OTHER_READ.bits();
        }
        if mode & W_OK != 0 {
            bits |= NodePermission::OTHER_WRITE.bits();
        }
        if mode & X_OK != 0 {
            bits |= NodePermission::OTHER_EXEC.bits();
        }
        bits
    };

    if (mode_bits & check_bits) != check_bits {
        return Err(LinuxError::EACCES);
    }
    Ok(())
}

fn check_parent_search_perm(dirfd: c_int, path: &str, uid: u32, gid: u32) -> LinuxResult<()> {
    // root 在 access() 场景下可以绕过目录搜索权限；access01 依赖这个行为。
    if uid == 0 {
        return Ok(());
    }

    let is_absolute = path.starts_with('/');
    let mut parts = Vec::new();
    for part in path.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                if parts.pop().is_none() && !is_absolute {
                    return Err(LinuxError::ENOENT);
                }
            }
            _ => parts.push(part),
        }
    }

    let mut current = if is_absolute {
        String::from("/")
    } else {
        String::new()
    };
    for part in parts.iter().take(parts.len().saturating_sub(1)) {
        if !current.is_empty() && current != "/" {
            current.push('/');
        }
        current.push_str(part);

        let stat =
            with_fs(dirfd, |fs| Ok(crate::file::metadata_to_kstat(&fs.resolve(current.as_str())?.metadata()?)))?;
        check_mode_bits(&stat, uid, gid, X_OK)?;
    }
    Ok(())
}

pub fn sys_faccessat2(
    dirfd: c_int,
    path: UserConstPtr<c_char>,
    mode: u32,
    flags: u32,
) -> LinuxResult<isize> {
    use linux_raw_sys::general::{AT_EACCESS, AT_SYMLINK_NOFOLLOW};

    let path = nullable!(path.get_as_str())?;
    info!("sys_faccessat2 <= dirfd: {}, path: {:?}, mode: {}, flags: {}", dirfd, path, mode, flags);

    const VALID_FLAGS: u32 = AT_EACCESS | AT_SYMLINK_NOFOLLOW | AT_EMPTY_PATH;
    if flags & !VALID_FLAGS != 0 {
        return Err(LinuxError::EINVAL);
    }
    if mode & !(R_OK | W_OK | X_OK) != 0 {
        return Err(LinuxError::EINVAL);
    }

    // access() 默认使用 real uid/gid；只有 faccessat2(..., AT_EACCESS) 才看 effective uid/gid。
    let (uid, gid) = if flags & AT_EACCESS != 0 {
        (sys_geteuid()? as u32, sys_getegid()? as u32)
    } else {
        (sys_getuid()? as u32, sys_getgid()? as u32)
    };

    if let Some(path) = path {
        check_parent_search_perm(dirfd, path, uid, gid)?;
    }

    let file = resolve_at(dirfd, path, flags)?;
    let file_stat = file.stat()?;
    check_mode_bits(&file_stat, uid, gid, mode)?;

    Ok(0)
}

fn statfs(loc: &Location<RawMutex>, buf: UserPtr<statfs>) -> LinuxResult<()> {
    let stat = loc.filesystem().stat()?;
    let dest = buf.get_as_mut()?;
    dest.f_type = stat.fs_type as _;
    dest.f_bsize = stat.block_size as _;
    dest.f_blocks = stat.blocks as _;
    dest.f_bfree = stat.blocks_free as _;
    dest.f_bavail = stat.blocks_available as _;
    dest.f_files = stat.file_count as _;
    dest.f_ffree = stat.free_file_count as _;
    // TODO: fsid
    dest.f_fsid = __kernel_fsid_t {
        val: [0, loc.mountpoint().device() as _],
    };
    dest.f_namelen = stat.name_length as _;
    dest.f_frsize = stat.fragment_size as _;
    dest.f_flags = stat.mount_flags as _;
    Ok(())
}

pub fn sys_statfs(path: UserConstPtr<c_char>, buf: UserPtr<statfs>) -> LinuxResult<isize> {
    let path = path.get_as_str()?;
    check_parent_search_perm_stat(linux_raw_sys::general::AT_FDCWD as _, path)?;
    let loc = match resolve_at(linux_raw_sys::general::AT_FDCWD as _, Some(path), 0)? {
        // 中文注释：`path` 非空且没有 `AT_EMPTY_PATH` 时，这里只会解析成真正的文件/目录节点。
        crate::file::ResolveAtResult::File(loc) => loc,
        crate::file::ResolveAtResult::Other(_) => unreachable!("resolve_at(path) should not yield non-fs handle"),
    };
    statfs(&loc.mountpoint().root_location(), buf)?;
    Ok(0)
}

pub fn sys_fstatfs(fd: i32, buf: UserPtr<statfs>) -> LinuxResult<isize> {
    let f = get_file_like(fd)?;
    let any = f.clone().into_any();
    
    if any.is::<Pipe>() || any.is::<Socket>() || any.is::<UnixSocket>() {
        let dest = buf.get_as_mut()?;
        dest.f_type = 0x50495045;
        dest.f_bsize = 4096;
        dest.f_blocks = 0;
        dest.f_bfree = 0;
        dest.f_bavail = 0;
        dest.f_files = 0;
        dest.f_ffree = 0;
        dest.f_fsid = __kernel_fsid_t { val: [0, 0] };
        dest.f_namelen = 255;
        dest.f_frsize = 4096;
        dest.f_flags = 0;
        return Ok(0);
    }
    
    if any.is::<Directory>() {
        let dir = any.downcast::<Directory>().map_err(|_| LinuxError::EINVAL)?;
        statfs(dir.inner(), buf)?;
        return Ok(0);
    }
    
    let file = any.downcast::<File>().map_err(|_| LinuxError::EINVAL)?;
    statfs(file.inner().inner(), buf)?;
    Ok(0)
}
