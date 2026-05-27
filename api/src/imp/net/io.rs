use axerrno::LinuxResult;
use linux_raw_sys::net::{sockaddr, socklen_t};

use crate::{
    file::{FileLike, Socket, UnixSocket},
    ptr::{UserConstPtr, UserPtr, nullable},
    socket::{SocketAddrExt, UnixAddr},
};

pub fn sys_sendto(
    fd: i32,
    buf: UserConstPtr<u8>,
    len: usize,
    flags: u32,
    addr: UserConstPtr<sockaddr>,
    addrlen: u32,
) -> LinuxResult<isize> {
    let bytes = buf.get_as_slice(len)?;
    
    // Try UnixSocket first
    if let Ok(unix_sock) = UnixSocket::from_fd(fd) {
        if addr.is_null() || addrlen == 0 {
            // Send to connected peer (if connected)
            debug!("sys_sendto <= fd: {}, len: {}, unix connected", fd, len);
            let sent = unix_sock.send(bytes)?;
            return Ok(sent as isize);
        } else {
            // Send to specific address
            let unix_addr = UnixAddr::read_from_user(addr, addrlen)?;
            debug!("sys_sendto <= fd: {}, len: {}, unix_addr: {:?}", fd, len, unix_addr);
            let sent = unix_sock.sendto(bytes, unix_addr)?;
            return Ok(sent as isize);
        }
    }
    
    // Fall back to Socket (Tcp/Udp)
    let addr = if addr.is_null() || addrlen == 0 {
        None
    } else {
        Some(core::net::SocketAddr::read_from_user(addr, addrlen)?)
    };

    debug!(
        "sys_sendto <= fd: {}, len: {}, flags: {}, addr: {:?}",
        fd, len, flags, addr
    );

    let socket = Socket::from_fd(fd)?;

    let sent = if let Some(addr) = addr {
        socket.sendto(bytes, addr)?
    } else {
        socket.send(bytes)?
    };

    Ok(sent as isize)
}

pub fn sys_recvfrom(
    fd: i32,
    buf: UserPtr<u8>,
    len: usize,
    flags: u32,
    addr: UserPtr<sockaddr>,
    addrlen: UserPtr<socklen_t>,
) -> LinuxResult<isize> {
    debug!("sys_recvfrom <= fd: {}, len: {}, flags: {}", fd, len, flags);

    let buf = buf.get_as_mut_slice(len)?;
    
    // Try UnixSocket first
    if let Ok(unix_sock) = UnixSocket::from_fd(fd) {
        let (recv, remote_addr) = unix_sock.recvfrom(buf)?;
        
        if let Some(remote_addr) = remote_addr
            && !addr.is_null()
        {
            let len = remote_addr.write_to_user(addr)?;
            if let Some(addrlen) = nullable!(addrlen.get_as_mut())? {
                *addrlen = len;
            }
        }
        
        debug!("sys_recvfrom => fd: {}, recv: {} (unix)", fd, recv);
        return Ok(recv as isize);
    }
    
    // Fall back to Socket (Tcp/Udp)
    let socket = Socket::from_fd(fd)?;
    let (recv, remote_addr) = socket.recvfrom(buf)?;

    if let Some(remote_addr) = remote_addr
        && !addr.is_null()
    {
        let len = remote_addr.write_to_user(addr)?;
        if let Some(addrlen) = nullable!(addrlen.get_as_mut())? {
            *addrlen = len;
        }
    }

    debug!("sys_recvfrom => fd: {}, recv: {}", fd, recv);
    Ok(recv as isize)
}
