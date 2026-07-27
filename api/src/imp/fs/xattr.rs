use axerrno::{LinuxError, LinuxResult};

use crate::ptr::{UserConstPtr, UserPtr};

use core::ffi::c_char;

// ========== listxattr — 直接返回 0（无扩展属性） ==========

pub fn sys_listxattr(
    _path: UserConstPtr<c_char>,
    _list: UserPtr<c_char>,
    _size: usize,
) -> LinuxResult<isize> {
    Ok(0)
}

pub fn sys_llistxattr(
    _path: UserConstPtr<c_char>,
    _list: UserPtr<c_char>,
    _size: usize,
) -> LinuxResult<isize> {
    Ok(0)
}

pub fn sys_flistxattr(
    fd: i32,
    _list: UserPtr<c_char>,
    _size: usize,
) -> LinuxResult<isize> {
    let _f = crate::file::get_file_like(fd)?;
    Ok(0)
}

// ========== getxattr — 返回 ENOENT（属性不存在） ==========
// ENODATA 在 axerrno 中未定义，用 ENOENT 近似

pub fn sys_getxattr(
    _path: UserConstPtr<c_char>,
    _name: UserConstPtr<c_char>,
    _value: UserPtr<c_char>,
    _size: usize,
) -> LinuxResult<isize> {
    Err(LinuxError::ENOENT)
}

pub fn sys_lgetxattr(
    _path: UserConstPtr<c_char>,
    _name: UserConstPtr<c_char>,
    _value: UserPtr<c_char>,
    _size: usize,
) -> LinuxResult<isize> {
    Err(LinuxError::ENOENT)
}

pub fn sys_fgetxattr(
    fd: i32,
    _name: UserConstPtr<c_char>,
    _value: UserPtr<c_char>,
    _size: usize,
) -> LinuxResult<isize> {
    let _f = crate::file::get_file_like(fd)?;
    Err(LinuxError::ENOENT)
}

// ========== setxattr / removexattr — 返回 ENOSYS（不支持） ==========

#[allow(unused)]
pub fn sys_setxattr(
    _path: UserConstPtr<c_char>,
    _name: UserConstPtr<c_char>,
    _value: UserConstPtr<c_char>,
    _size: usize,
    _flags: i32,
) -> LinuxResult<isize> {
    Err(LinuxError::ENOSYS)
}

#[allow(unused)]
pub fn sys_lsetxattr(
    _path: UserConstPtr<c_char>,
    _name: UserConstPtr<c_char>,
    _value: UserConstPtr<c_char>,
    _size: usize,
    _flags: i32,
) -> LinuxResult<isize> {
    Err(LinuxError::ENOSYS)
}

#[allow(unused)]
pub fn sys_fsetxattr(
    fd: i32,
    _name: UserConstPtr<c_char>,
    _value: UserConstPtr<c_char>,
    _size: usize,
    _flags: i32,
) -> LinuxResult<isize> {
    let _f = crate::file::get_file_like(fd)?;
    Err(LinuxError::ENOSYS)
}

#[allow(unused)]
pub fn sys_removexattr(
    _path: UserConstPtr<c_char>,
    _name: UserConstPtr<c_char>,
) -> LinuxResult<isize> {
    Err(LinuxError::ENOSYS)
}

#[allow(unused)]
pub fn sys_lremovexattr(
    _path: UserConstPtr<c_char>,
    _name: UserConstPtr<c_char>,
) -> LinuxResult<isize> {
    Err(LinuxError::ENOSYS)
}

#[allow(unused)]
pub fn sys_fremovexattr(
    fd: i32,
    _name: UserConstPtr<c_char>,
) -> LinuxResult<isize> {
    let _f = crate::file::get_file_like(fd)?;
    Err(LinuxError::ENOSYS)
}
