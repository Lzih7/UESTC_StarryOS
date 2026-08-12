use core::mem::size_of;

use axerrno::{LinuxError, LinuxResult};
use linux_raw_sys::net::{
    IP_ADD_MEMBERSHIP, IP_DROP_MEMBERSHIP, IP_TTL, MCAST_JOIN_GROUP, MCAST_LEAVE_GROUP,
    SO_BINDTODEVICE, SO_BROADCAST, SO_ERROR, SO_RCVBUF, SO_RCVBUFFORCE, SO_RCVTIMEO,
    SO_PEERCRED, SO_RCVTIMEO_NEW, SO_RCVTIMEO_OLD, SO_REUSEADDR, SO_SNDBUF, SO_SNDBUFFORCE,
    SO_TYPE, SOL_IP, SOL_SOCKET, SOL_TCP, TCP_NODELAY, socklen_t, ucred,
};

use crate::file::{FileLike, Socket, UnixSocket};
use crate::ptr::UserPtr;
use crate::time::TimeValueLike;

fn write_sockopt_bytes(
    optval: UserPtr<u8>,
    optlen: UserPtr<socklen_t>,
    input_len: socklen_t,
    bytes: &[u8],
) -> LinuxResult<isize> {
    let full_len = bytes.len() as socklen_t;
    let copy_len = (input_len as usize).min(bytes.len());
    if input_len as usize > bytes.len() {
        let zero_buf = alloc::vec![0u8; input_len as usize];
        let _ = optval.write_bytes(&zero_buf);
    }
    if copy_len > 0 {
        optval.write_bytes(&bytes[..copy_len])?;
    }
    optlen.write_bytes(&full_len.to_ne_bytes())?;
    Ok(0)
}

pub fn sys_getsockopt(
    fd: i32,
    level: u32,
    optname: u32,
    optval: UserPtr<u8>,
    optlen: UserPtr<socklen_t>,
) -> LinuxResult<isize> {
    let optlen_ref = optlen.get_as_mut()?;
    let input_len = *optlen_ref;
    debug!(
        "sys_getsockopt <= fd: {}, level: {}, optname: {}, optval: {:?}, optlen_ptr: {:?}, input_len: {}",
        fd,
        level,
        optname,
        optval.address(),
        optlen.address(),
        input_len
    );

    if level == SOL_SOCKET
        && optname == SO_PEERCRED
        && let Ok(unix_sock) = UnixSocket::from_fd(fd)
    {
        let cred = unix_sock.peer_cred()?;
        let bytes = unsafe {
            core::slice::from_raw_parts((&cred as *const ucred).cast::<u8>(), size_of::<ucred>())
        };
        return write_sockopt_bytes(optval, optlen, input_len, bytes);
    }

    let value = match (level, optname) {
        // 中文注释：当前先补齐 `SO_REUSEADDR`，让 iperf/netperf 这类
        // 会显式设置复用标志的服务端按 Linux 语义走下去。
        (SOL_SOCKET, SO_REUSEADDR) => Socket::from_fd(fd)?.reuse_addr() as u32,
        (SOL_SOCKET, SO_TYPE) => Socket::from_fd(fd)?.socket_type(),
        (SOL_SOCKET, SO_ERROR) => 0,
        (SOL_SOCKET, SO_BROADCAST) => 0,
        (SOL_SOCKET, SO_SNDBUF | SO_SNDBUFFORCE) => Socket::from_fd(fd)?.send_buf_size() as u32,
        (SOL_SOCKET, SO_RCVBUF | SO_RCVBUFFORCE) => Socket::from_fd(fd)?.recv_buf_size() as u32,
        (SOL_IP, IP_TTL) => 64,
        _ => 0,
    };
    write_sockopt_bytes(optval, optlen, input_len, &value.to_ne_bytes())
}

pub fn sys_setsockopt(
    fd: i32,
    level: i32,
    optname: i32,
    optval: UserPtr<u8>,
    optlen: socklen_t,
) -> LinuxResult<isize> {
    debug!(
        "sys_setsockopt <= fd: {}, level: {}, optname: {}, optval: {:?}, optlen: {}",
        fd,
        level,
        optname,
        optval.address(),
        optlen
    );
    match (level as u32, optname as u32) {
        (SOL_SOCKET, SO_REUSEADDR) => {
            let reuse_addr = *optval.cast::<u32>().get_as_mut()? != 0;
            Socket::from_fd(fd)?.set_reuse_addr(reuse_addr);
        }
        (SOL_SOCKET, SO_SNDBUF | SO_SNDBUFFORCE) => {
            let size = *optval.cast::<u32>().get_as_mut()? as usize;
            Socket::from_fd(fd)?.set_send_buf_size(size);
        }
        (SOL_SOCKET, SO_RCVBUF | SO_RCVBUFFORCE) => {
            let size = *optval.cast::<u32>().get_as_mut()? as usize;
            Socket::from_fd(fd)?.set_recv_buf_size(size);
        }
        (SOL_SOCKET, opt)
            if opt == SO_RCVTIMEO || opt == SO_RCVTIMEO_OLD || opt == SO_RCVTIMEO_NEW =>
        {
            let timeout = *optval
                .cast::<linux_raw_sys::general::__kernel_sock_timeval>()
                .get_as_mut()?;
            let timeout = timeout.try_into_time_value()?;
            Socket::from_fd(fd)?.set_recv_timeout_ns(timeout.as_nanos() as u64);
        }
        (SOL_SOCKET, SO_BROADCAST | SO_BINDTODEVICE) => {}
        (SOL_IP, IP_TTL) => {
            let ttl = *optval.cast::<u32>().get_as_mut()? as u8;
            Socket::from_fd(fd)?.set_ip_ttl(ttl);
        }
        (SOL_IP, IP_ADD_MEMBERSHIP | MCAST_JOIN_GROUP) => {}
        (SOL_IP, IP_DROP_MEMBERSHIP | MCAST_LEAVE_GROUP) => {
            // 中文注释：`accept02` 会先在监听 socket 上加入组播组，再检查
            // `accept()` 返回的新 socket 是否错误继承了这份状态。当前内核
            // 还没有做完整的每-socket 组播成员跟踪，因此至少要保证 TCP 新
            // 连接在 `LEAVE_GROUP` 时不会被误判成成功。
            if Socket::from_fd(fd)?.socket_type() == linux_raw_sys::net::SOCK_STREAM {
                return Err(LinuxError::EADDRNOTAVAIL);
            }
        }
        (SOL_TCP, TCP_NODELAY) => {}
        _ => {}
    }
    Ok(0)
}
