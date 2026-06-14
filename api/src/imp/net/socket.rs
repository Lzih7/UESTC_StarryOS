use core::{
    mem::size_of,
    net::{IpAddr, Ipv4Addr, SocketAddr},
};

use axerrno::{LinuxError, LinuxResult};
use axhal::time::monotonic_time_nanos;
use axnet::{TcpSocket, UdpSocket};
use axsignal::SignalInfo;
use axsync::Mutex;
use axtask::current;
use linux_raw_sys::{
    general::{O_CLOEXEC, O_NONBLOCK, SI_KERNEL},
    net::{
        __kernel_sa_family_t, AF_INET, AF_INET6, AF_UNIX, IPPROTO_TCP, IPPROTO_UDP, SOCK_DGRAM,
        SOCK_RAW, SOCK_STREAM, sockaddr, socklen_t,
    },
};
use starry_core::task::StarryTaskExt;
use crate::{
    file::{FileLike, Socket, UnixSocket, set_fd_cloexec},
    ptr::{UserConstPtr, UserPtr, nullable},
    socket::{SocketAddrExt, UnixAddr},
};

fn write_addrlen(addrlen: UserPtr<socklen_t>, value: socklen_t) -> LinuxResult<()> {
    addrlen.write_bytes(&value.to_ne_bytes())
}

fn current_ipv4_addr() -> Option<Ipv4Addr> {
    option_env!("AX_IP").and_then(|ip| ip.parse().ok())
}

fn is_local_bind_addr(addr: &SocketAddr) -> bool {
    match addr.ip() {
        IpAddr::V4(ip) => {
            ip.is_unspecified() || ip.is_loopback() || current_ipv4_addr().is_some_and(|it| it == ip)
        }
        IpAddr::V6(ip) => ip.is_unspecified() || ip.is_loopback(),
    }
}

fn sockaddr_family(addr: UserConstPtr<sockaddr>, addrlen: socklen_t) -> LinuxResult<u32> {
    if size_of::<__kernel_sa_family_t>() > addrlen as usize {
        return Err(LinuxError::EINVAL);
    }
    let src_addr = addr.get_as_ref()?;
    Ok(unsafe {
        src_addr
            .__storage
            .__bindgen_anon_1
            .__bindgen_anon_1
            .ss_family as u32
    })
}

fn has_unblocked_pending_signals() -> bool {
    let curr = current();
    let signal = &StarryTaskExt::of(&curr).thread_data().signal;
    let pending = signal.pending();
    let blocked = signal.blocked();
    !(pending & !blocked).is_empty()
}

fn advance_current_kernel_itimer() {
    let curr = current();
    let thread = StarryTaskExt::of(&curr).thread_data();
    thread
        .time
        .borrow_mut()
        .switch_to_new_task(monotonic_time_nanos() as usize, |signo| {
            thread.signal.send_signal(SignalInfo::new(signo, SI_KERNEL as _));
        });
}

pub fn sys_socket(domain: u32, raw_ty: u32, proto: u32) -> LinuxResult<isize> {
    debug!(
        "sys_socket <= domain: {}, ty: {}, proto: {}",
        domain, raw_ty, proto
    );
    let ty = raw_ty & 0xFF;

    match domain {
        AF_INET | AF_INET6 => {
            let socket = match ty {
                SOCK_STREAM => {
                    if proto != 0 && proto != IPPROTO_TCP as _ {
                        return Err(LinuxError::EPROTONOSUPPORT);
                    }
                    Socket::Tcp(Mutex::new(TcpSocket::new()))
                }
                SOCK_DGRAM => {
                    if proto != 0 && proto != IPPROTO_UDP as _ {
                        return Err(LinuxError::EPROTONOSUPPORT);
                    }
                    Socket::Udp(Mutex::new(UdpSocket::new()))
                }
                SOCK_RAW => return Err(LinuxError::EPROTONOSUPPORT),
                _ => return Err(LinuxError::EINVAL),
            };
            if raw_ty & O_NONBLOCK != 0 {
                socket.set_nonblocking(true)?;
            }
            let fd = socket.add_to_fd_table()?;
            if raw_ty & O_CLOEXEC != 0 {
                // 中文注释：`SOCK_CLOEXEC` 需要把新创建的 socket fd 标记为 close-on-exec。
                set_fd_cloexec(fd, true)?;
            }
            Ok(fd as isize)
        }
        AF_UNIX => {
            // Unix domain socket
            let socket = match ty {
                SOCK_STREAM | SOCK_DGRAM => UnixSocket::new(ty),
                SOCK_RAW => return Err(LinuxError::EPROTONOSUPPORT),
                _ => return Err(LinuxError::EINVAL),
            };
            if raw_ty & O_NONBLOCK != 0 {
                // TODO: set nonblocking for UnixSocket
            }
            let fd = socket.add_to_fd_table()?;
            if raw_ty & O_CLOEXEC != 0 {
                set_fd_cloexec(fd, true)?;
            }
            Ok(fd as isize)
        }
        _ => Err(LinuxError::EAFNOSUPPORT),
    }
}

pub fn sys_socketpair(
    domain: u32,
    raw_ty: u32,
    proto: u32,
    sv: UserPtr<[i32; 2]>,
) -> LinuxResult<isize> {
    debug!(
        "sys_socketpair <= domain: {}, ty: {}, proto: {}",
        domain, raw_ty, proto
    );
    let ty = raw_ty & 0xFF;

    if domain != AF_UNIX {
        return Err(LinuxError::EAFNOSUPPORT);
    }
    if proto != 0 {
        return Err(LinuxError::EPROTONOSUPPORT);
    }
    if ty != SOCK_STREAM {
        return Err(LinuxError::EOPNOTSUPP);
    }

    let (left, right) = UnixSocket::new_pair(ty);
    let left = alloc::sync::Arc::new(left);
    let right = alloc::sync::Arc::new(right);
    *left.peer_socket.lock() = Some(right.clone());
    *right.peer_socket.lock() = Some(left.clone());
    *left.peer_addr.lock() = Some(UnixAddr::Abstract(alloc::vec![]));
    *right.peer_addr.lock() = Some(UnixAddr::Abstract(alloc::vec![]));

    let fd0 = crate::file::add_file_like(left)?;
    let fd1 = crate::file::add_file_like(right)?;
    if raw_ty & O_CLOEXEC != 0 {
        // 中文注释：`socketpair(..., SOCK_CLOEXEC, ...)` 两端都要继承 cloexec 标志。
        set_fd_cloexec(fd0, true)?;
        set_fd_cloexec(fd1, true)?;
    }
    let sv = sv.get_as_mut()?;
    sv[0] = fd0;
    sv[1] = fd1;
    Ok(0)
}

pub fn sys_bind(fd: i32, addr: UserConstPtr<sockaddr>, addrlen: u32) -> LinuxResult<isize> {
    let family = sockaddr_family(addr, addrlen)?;
    
    match family {
        AF_UNIX => {
            let unix_addr = UnixAddr::read_from_user(addr, addrlen)?;
            debug!("sys_bind <= fd: {}, unix_addr: {:?}", fd, unix_addr);
            
            // Try to get UnixSocket first, fall back to error handling for other socket types
            let socket = UnixSocket::from_fd(fd);
            if let Ok(unix_sock) = socket {
                unix_sock.bind(unix_addr)?;
                return Ok(0);
            }
            
            // If not UnixSocket, check if it's a regular socket and return appropriate error
            let sock = Socket::from_fd(fd);
            if let Ok(_) = sock {
                // Regular socket trying to bind to Unix address - wrong address family
                return Err(LinuxError::EAFNOSUPPORT);
            }
            
            // File descriptor exists but not a socket
            Err(LinuxError::ENOTSOCK)
        }
        AF_INET | AF_INET6 => {
            let addr = SocketAddr::read_from_user(addr, addrlen)?;
            debug!("sys_bind <= fd: {}, addr: {:?}", fd, addr);

            if !is_local_bind_addr(&addr) {
                return Err(LinuxError::EADDRNOTAVAIL);
            }

            Socket::from_fd(fd)?.bind(addr)?;

            Ok(0)
        }
        _ => Err(LinuxError::EAFNOSUPPORT),
    }
}

pub fn sys_connect(fd: i32, addr: UserConstPtr<sockaddr>, addrlen: u32) -> LinuxResult<isize> {
    let family = sockaddr_family(addr, addrlen)?;
    
    match family {
        AF_UNIX => {
            let unix_addr = UnixAddr::read_from_user(addr, addrlen)?;
            debug!("sys_connect <= fd: {}, unix_addr: {:?}", fd, unix_addr);
            
            UnixSocket::from_fd(fd)?.connect(unix_addr)?;
            Ok(0)
        }
        AF_INET | AF_INET6 => {
            let addr = SocketAddr::read_from_user(addr, addrlen)?;
            debug!("sys_connect <= fd: {}, addr: {:?}", fd, addr);

            Socket::from_fd(fd)?.connect(addr).map_err(|e| {
                if e == LinuxError::EAGAIN {
                    LinuxError::EINPROGRESS
                } else {
                    e
                }
            })?;

            Ok(0)
        }
        _ => Err(LinuxError::EAFNOSUPPORT),
    }
}

/// `shutdown(sockfd, how)` — 关闭 socket 的读/写半边。
/// 复用 `TcpSocket::shutdown()`，对 LISTENING socket 同样会 unlisten。
/// `how`: 0=SHUT_RD, 1=SHUT_WR, 2=SHUT_RDWR。
pub fn sys_shutdown(fd: i32, how: i32) -> LinuxResult<isize> {
    match how {
        0 | 1 | 2 => {}
        _ => return Err(LinuxError::EINVAL),
    }
    debug!("sys_shutdown <= fd: {}, how: {}", fd, how);
    Socket::from_fd(fd)?.shutdown().map_err(|_| LinuxError::EIO)?;
    Ok(0)
}

pub fn sys_listen(fd: i32, backlog: i32) -> LinuxResult<isize> {
    debug!("sys_listen <= fd: {}, backlog: {}", fd, backlog);

    if backlog < 0 {
        return Err(LinuxError::EINVAL);
    }

    Socket::from_fd(fd)?.listen()?;

    Ok(0)
}

pub fn sys_accept(
    fd: i32,
    addr: UserPtr<sockaddr>,
    addrlen: UserPtr<socklen_t>,
) -> LinuxResult<isize> {
    let socket = Socket::from_fd(fd)?;
    let was_nonblocking = socket.is_nonblocking();
    if !was_nonblocking {
        // 中文注释：`netperf TCP_CRR` 的服务端会在最后一次短连接后再次阻塞
        // `accept()` 等下一轮连接，并依赖 `SIGALRM` 把这次等待打断后回写控制响应。
        // 底层 `TcpSocket::accept()` 之前一直在内核里死循环 `WouldBlock`，导致
        // worker 永远回不到用户态。这里临时切到 nonblocking，自行轮询并补上
        // `EINTR` 语义，避免改动更深层的 smoltcp 路径。
        socket.set_nonblocking(true)?;
    }
    let accept_result = loop {
        match socket.accept() {
            Ok(socket) => break Ok(socket),
            Err(LinuxError::EAGAIN) if !was_nonblocking => {
                    // 中文注释：`setitimer(ITIMER_REAL)` 目前主要靠用户态/内核态切换推进。
                    // `TCP_CRR` 的 worker 会长时间困在内核里的 `accept()` 轮询里，
                    // 如果这里不手动补一次“内核态时间前进”，该线程的 `SIGALRM`
                    // 就永远不会变成 pending，自然也不可能返回 `EINTR`。
                    advance_current_kernel_itimer();
                if has_unblocked_pending_signals() {
                    break Err(LinuxError::EINTR);
                }
                axnet::poll_interfaces();
                axtask::yield_now();
            }
            Err(err) => break Err(err),
        }
    };
    if !was_nonblocking {
        socket.set_nonblocking(false)?;
    }
    let socket = accept_result?;

    // 中文注释：`accept()` 需要把新连接的对端地址返回给用户态，
    // 这里之前误用了本地地址，导致用户态看到的客户端地址总是服务端自己。
    let remote_addr = socket.peer_addr()?;
    let fd = socket.add_to_fd_table().map(|fd| fd as isize)?;

    if !addr.is_null() {
        if let Some(addrlen) = nullable!(addrlen.get_as_mut())? {
            let input_len = *addrlen;
            let len = remote_addr.write_to_user_limited(addr, input_len)?;
            write_addrlen(UserPtr::from(addrlen as *mut socklen_t), len)?;
        }
    }

    Ok(fd)
}
