use core::mem::size_of;

use axerrno::LinuxResult;
use linux_raw_sys::net::{
    IP_TTL, SO_BINDTODEVICE, SO_BROADCAST, SO_ERROR, SO_RCVBUF, SO_RCVBUFFORCE, SO_RCVTIMEO,
    SO_RCVTIMEO_NEW, SO_RCVTIMEO_OLD, SO_REUSEADDR, SO_SNDBUF, SO_SNDBUFFORCE, SO_TYPE, SOL_IP,
    SOL_SOCKET, SOL_TCP, TCP_NODELAY, socklen_t,
};

use crate::file::{FileLike, Socket};
use crate::ptr::UserPtr;
use crate::time::TimeValueLike;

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

    // 中文注释：先统一校验 `fd` 仍然是一个有效 socket。
    // 否则像 netperf 的 TCP_CRR 路径里，数据 socket 已经 `close(fd)` 之后，
    // `getsockopt(fd, SO_ERROR)` 还会错误地返回成功，接着把后续
    // `shutdown/recvfrom` 的状态机一起带偏。
    let socket = Socket::from_fd(fd)?;

    let value = match (level, optname) {
        // 中文注释：当前先补齐 `SO_REUSEADDR`，让 iperf/netperf 这类
        // 会显式设置复用标志的服务端按 Linux 语义走下去。
        (SOL_SOCKET, SO_REUSEADDR) => socket.reuse_addr() as u32,
        (SOL_SOCKET, SO_TYPE) => socket.socket_type(),
        (SOL_SOCKET, SO_ERROR) => 0,
        (SOL_SOCKET, SO_BROADCAST) => 0,
        (SOL_SOCKET, SO_SNDBUF | SO_SNDBUFFORCE) => socket.send_buf_size() as u32,
        (SOL_SOCKET, SO_RCVBUF | SO_RCVBUFFORCE) => socket.recv_buf_size() as u32,
        (SOL_IP, IP_TTL) => 64,
        _ => 0,
    };
    let bytes = value.to_ne_bytes();
    let full_len = size_of::<u32>() as socklen_t;
    let copy_len = (input_len as usize).min(bytes.len());
    // 对于部分支持的选项（如 TCP_INFO），调用者可能传入大于实际返回值的缓冲区。
    // 清零整个缓冲区以防止未初始化内存（iperf3 glibc 的 Retr=774909488 即源于此）。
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
    // 中文注释：和 `getsockopt()` 一样，先确认 `fd` 还有效，避免对
    // 已关闭 socket 的 `setsockopt()` 误报成功。
    let socket = Socket::from_fd(fd)?;
    match (level as u32, optname as u32) {
        (SOL_SOCKET, SO_REUSEADDR) => {
            let reuse_addr = *optval.cast::<u32>().get_as_mut()? != 0;
            socket.set_reuse_addr(reuse_addr);
        }
        (SOL_SOCKET, SO_SNDBUF | SO_SNDBUFFORCE) => {
            let size = *optval.cast::<u32>().get_as_mut()? as usize;
            socket.set_send_buf_size(size);
        }
        (SOL_SOCKET, SO_RCVBUF | SO_RCVBUFFORCE) => {
            let size = *optval.cast::<u32>().get_as_mut()? as usize;
            socket.set_recv_buf_size(size);
        }
        (SOL_SOCKET, opt)
            if opt == SO_RCVTIMEO || opt == SO_RCVTIMEO_OLD || opt == SO_RCVTIMEO_NEW =>
        {
            let timeout = *optval
                .cast::<linux_raw_sys::general::__kernel_sock_timeval>()
                .get_as_mut()?;
            let timeout = timeout.try_into_time_value()?;
            socket.set_recv_timeout_ns(timeout.as_nanos() as u64);
        }
        (SOL_SOCKET, SO_BROADCAST | SO_BINDTODEVICE) => {}
        (SOL_IP, IP_TTL) => {
            let ttl = *optval.cast::<u32>().get_as_mut()? as u8;
            socket.set_ip_ttl(ttl);
        }
        (SOL_TCP, TCP_NODELAY) => {}
        _ => {}
    }
    Ok(0)
}
