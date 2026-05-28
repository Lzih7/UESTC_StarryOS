use axerrno::{LinuxError, LinuxResult};
use linux_raw_sys::net::{sockaddr, socklen_t};

use crate::{
    file::{FileLike, Socket, UnixSocket},
    ptr::UserPtr,
    socket::SocketAddrExt,
};

fn validate_input_addrlen(addrlen: UserPtr<socklen_t>) -> LinuxResult<()> {
    let input_len = *addrlen.get_as_mut()?;
    if input_len > i32::MAX as socklen_t {
        // 中文注释：用户传入的 socklen_t 可能来自负数，例如 `(socklen_t)-1`。
        // Linux 在 `getpeername()`/`getsockname()` 里会把这种情况当成 `EINVAL`。
        return Err(LinuxError::EINVAL);
    }
    Ok(())
}

fn write_addrlen(addrlen: UserPtr<socklen_t>, value: socklen_t) -> LinuxResult<()> {
    let bytes = value.to_ne_bytes();
    addrlen.write_bytes(&bytes)?;
    Ok(())
}

pub fn sys_getsockname(
    fd: i32,
    addr: UserPtr<sockaddr>,
    addrlen: UserPtr<socklen_t>,
) -> LinuxResult<isize> {
    validate_input_addrlen(addrlen)?;
    // Try UnixSocket first
    if let Ok(unix_sock) = UnixSocket::from_fd(fd) {
        let local_addr = unix_sock.bound_addr.lock().clone();
        if let Some(unix_addr) = local_addr {
            debug!("sys_getsockname <= fd: {}, unix_addr: {:?}", fd, unix_addr);
            let written_len = unix_addr.write_to_user(addr)?;
            write_addrlen(addrlen, written_len)?;
            return Ok(0);
        }
        // Socket is not bound
        return Err(LinuxError::EINVAL);
    }
    
    // Fall back to Socket (Tcp/Udp)
    let socket = Socket::from_fd(fd)?;
    let local_addr = socket.local_addr()?;
    debug!("sys_getsockname <= fd: {}, addr: {:?}", fd, local_addr);

    let written_len = local_addr.write_to_user(addr)?;
    write_addrlen(addrlen, written_len)?;
    Ok(0)
}

pub fn sys_getpeername(
    fd: i32,
    addr: UserPtr<sockaddr>,
    addrlen: UserPtr<socklen_t>,
) -> LinuxResult<isize> {
    validate_input_addrlen(addrlen)?;
    // Try UnixSocket first
    if let Ok(unix_sock) = UnixSocket::from_fd(fd) {
        let peer_addr = unix_sock.peer_addr.lock().clone();
        if let Some(unix_addr) = peer_addr {
            debug!("sys_getpeername <= fd: {}, unix_addr: {:?}", fd, unix_addr);
            let written_len = unix_addr.write_to_user(addr)?;
            write_addrlen(addrlen, written_len)?;
            return Ok(0);
        }
        // Socket is not connected
        return Err(LinuxError::ENOTCONN);
    }
    
    // Fall back to Socket (Tcp/Udp)
    let socket = Socket::from_fd(fd)?;
    let peer_addr = socket.peer_addr()?;
    debug!("sys_getpeername <= fd: {}, addr: {:?}", fd, peer_addr);
    let written_len = peer_addr.write_to_user(addr)?;
    write_addrlen(addrlen, written_len)?;

    Ok(0)
}
