use core::ffi::c_int;

use axerrno::{LinuxError, LinuxResult};
use linux_raw_sys::general::{O_CLOEXEC, O_NONBLOCK};

use crate::{
    file::{FileLike, Pipe, close_file_like, set_fd_cloexec},
    ptr::UserPtr,
};

pub fn sys_pipe2(fds: UserPtr<[c_int; 2]>, flags: i32) -> LinuxResult<isize> {
    // Validate flags
    let valid_flags = (O_NONBLOCK | O_CLOEXEC) as i32;
    if flags & !valid_flags != 0 {
        return Err(LinuxError::EINVAL);
    }
    
    if flags != 0 {
        debug!("sys_pipe2: flags: {}", flags);
    }

    let fds = fds.get_as_mut()?;

    let (read_end, write_end) = Pipe::new();
    
    // Set O_NONBLOCK if requested
    if flags & (O_NONBLOCK as i32) != 0 {
        read_end.set_nonblocking(true)?;
        write_end.set_nonblocking(true)?;
    }
    
    let read_fd = read_end.add_to_fd_table()?;
    let write_fd = write_end
        .add_to_fd_table()
        .inspect_err(|_| close_file_like(read_fd).unwrap())?;
    
    // Set O_CLOEXEC if requested
    if flags & (O_CLOEXEC as i32) != 0 {
        set_fd_cloexec(read_fd, true)?;
        set_fd_cloexec(write_fd, true)?;
    }

    fds[0] = read_fd;
    fds[1] = write_fd;

    info!("sys_pipe2 <= fds: {:?}", fds);
    Ok(0)
}
