use axerrno::{LinuxError, LinuxResult};
use linux_raw_sys::general::{EFD_CLOEXEC, EFD_NONBLOCK, EFD_SEMAPHORE};

use crate::file::{EventFd, FileLike, set_fd_cloexec};

pub fn sys_eventfd2(initval: u32, flags: i32) -> LinuxResult<isize> {
    let valid = (EFD_CLOEXEC | EFD_NONBLOCK | EFD_SEMAPHORE) as i32;
    if flags & !valid != 0 {
        return Err(LinuxError::EINVAL);
    }
    let fd = EventFd::new(
        initval.into(),
        flags & EFD_NONBLOCK as i32 != 0,
        flags & EFD_SEMAPHORE as i32 != 0,
    )
    .add_to_fd_table()?;
    if flags & EFD_CLOEXEC as i32 != 0 {
        set_fd_cloexec(fd, true)?;
    }
    Ok(fd as isize)
}
