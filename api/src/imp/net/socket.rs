use core::{
    net::{IpAddr, Ipv4Addr, SocketAddr},
};

use axerrno::{LinuxError, LinuxResult};
use axnet::{TcpSocket, UdpSocket};
use axsync::Mutex;
use linux_raw_sys::{
    general::{O_CLOEXEC, O_NONBLOCK},
    net::{
        AF_INET, AF_INET6, AF_UNIX, IPPROTO_TCP, IPPROTO_UDP, SHUT_RD, SHUT_RDWR, SHUT_WR,
        SOCK_DGRAM, SOCK_RAW, SOCK_STREAM, sockaddr, socklen_t,
    },
};
use crate::{
    file::{FileLike, Socket, UnixSocket, set_fd_cloexec},
    ptr::{UserConstPtr, UserPtr, nullable},
    socket::{SocketAddrExt, UnixAddr, read_sockaddr_family},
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
    read_sockaddr_family(addr, addrlen)
}

fn normalize_peer_addr(addr: SocketAddr) -> SocketAddr {
    match addr {
        SocketAddr::V4(v4) if v4.ip().is_unspecified() => {
            // 中文注释：LTP 的多组 socket 用例会把目标地址写成 `0.0.0.0:port`，
            // Linux 会把它当成本地监听地址处理；这里收敛到 loopback，避免误判
            // 成真正的"远端不可达/连接拒绝"。
            SocketAddr::from((Ipv4Addr::LOCALHOST, v4.port()))
        }
        _ => addr,
    }
}

fn vf2_reject_inet_socket() -> LinuxResult<()> {
    if axconfig::PLATFORM == "riscv64-starfive-vf2" {
        // 中文注释：VF2 真机当前目标先聚焦"SD rootfs + shell"闭环，没有接通 NIC
        // 和 axnet 初始化；因此把 AF_INET/AF_INET6 明确返回不支持，避免走进
        // 未初始化的网络栈。
        return Err(LinuxError::EAFNOSUPPORT);
    }
    Ok(())
}

pub fn sys_socket(domain: u32, raw_ty: u32, proto: u32) -> LinuxResult<isize> {
    let ty = raw_ty & 0xFF;
    debug!("[SYS_SOCKET] domain={} ty={} proto={}", domain, ty, proto);

    match domain {
        AF_INET | AF_INET6 => {
            vf2_reject_inet_socket()?;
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
            warn!(
                "[NET_STAGE] socket pid={} fd={} type={}",
                starry_core::task::StarryTaskExt::of(&axtask::current())
                    .thread
                    .process()
                    .pid(),
                fd,
                if ty == SOCK_STREAM { "TCP" } else { "UDP" }
            );
            debug!("[SYS_SOCKET] created fd={} type={}", fd, if ty == SOCK_STREAM { "TCP" } else { "UDP" });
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
    // SOCK_SEQPACKET = 5 not in linux_raw_sys
    if ty != SOCK_STREAM && ty != SOCK_DGRAM && ty != 5 {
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
            debug!("[SYS_BIND] fd={} addr={}", fd, addr);

            if !is_local_bind_addr(&addr) {
                return Err(LinuxError::EADDRNOTAVAIL);
            }

            Socket::from_fd(fd)?.bind(addr)?;
            debug!("[SYS_BIND] fd={} bound to {}", fd, addr);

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
            let addr = normalize_peer_addr(SocketAddr::read_from_user(addr, addrlen)?);
            warn!(
                "[NET_STAGE] connect-enter pid={} fd={} addr={}",
                starry_core::task::StarryTaskExt::of(&axtask::current())
                    .thread
                    .process()
                    .pid(),
                fd,
                addr
            );
            debug!("[SYS_CONNECT] fd={} addr={}", fd, addr);

            let result = Socket::from_fd(fd)?.connect(addr).map_err(|e| {
                if e == LinuxError::EAGAIN {
                    LinuxError::EINPROGRESS
                } else if e == LinuxError::EEXIST {
                    // 中文注释：TCP 重复 `connect()` 在 Linux 上应返回 `EISCONN`，
                    // 底层 axnet 目前把"已经连上"映射成了 `AlreadyExists`。
                    LinuxError::EISCONN
                } else {
                    e
                }
            });
            match &result {
                Ok(()) => debug!("[SYS_CONNECT] fd={} connected to {}", fd, addr),
                Err(e) => debug!("[SYS_CONNECT] fd={} connect to {} failed: {:?}", fd, addr, e),
            }
            warn!(
                "[NET_STAGE] connect-exit pid={} fd={} addr={} result={:?}",
                starry_core::task::StarryTaskExt::of(&axtask::current())
                    .thread
                    .process()
                    .pid(),
                fd,
                addr,
                result
            );
            result?;

            Ok(0)
        }
        _ => Err(LinuxError::EAFNOSUPPORT),
    }
}

pub fn sys_accept4(
    fd: i32,
    addr: UserPtr<sockaddr>,
    addrlen: UserPtr<socklen_t>,
    flags: i32,
) -> LinuxResult<isize> {
    let valid_flags = (O_CLOEXEC | O_NONBLOCK) as i32;
    if flags & !valid_flags != 0 {
        return Err(LinuxError::EINVAL);
    }

    let new_fd = sys_accept(fd, addr, addrlen)? as i32;
    if flags & O_NONBLOCK as i32 != 0 {
        Socket::from_fd(new_fd)?.set_nonblocking(true)?;
    }
    if flags & O_CLOEXEC as i32 != 0 {
        set_fd_cloexec(new_fd, true)?;
    }
    Ok(new_fd as isize)
}

pub fn sys_listen(fd: i32, backlog: i32) -> LinuxResult<isize> {
    debug!("[SYS_LISTEN] fd={} backlog={}", fd, backlog);

    if backlog < 0 {
        return Err(LinuxError::EINVAL);
    }

    if let Ok(unix_sock) = UnixSocket::from_fd(fd) {
        unix_sock.listen()?;
        return Ok(0);
    }

    Socket::from_fd(fd)?.listen()?;
    debug!("[SYS_LISTEN] fd={} now listening", fd);

    Ok(0)
}

pub fn sys_accept(
    fd: i32,
    addr: UserPtr<sockaddr>,
    addrlen: UserPtr<socklen_t>,
) -> LinuxResult<isize> {
    if let Ok(unix_sock) = UnixSocket::from_fd(fd) {
        let socket = unix_sock.accept()?;
        let fd = crate::file::add_file_like(socket.clone())? as isize;

        if !addr.is_null() {
            if let Some(addrlen) = nullable!(addrlen.get_as_mut())? {
                let input_len = *addrlen;
                if let Some(remote_addr) = socket.peer_addr.lock().clone() {
                    let len = remote_addr.write_to_user_limited(addr, input_len)?;
                    write_addrlen(UserPtr::from(addrlen as *mut socklen_t), len)?;
                } else {
                    write_addrlen(UserPtr::from(addrlen as *mut socklen_t), 0)?;
                }
            }
        }

        return Ok(fd);
    }

    debug!("[SYS_ACCEPT] fd={} entering blocking accept", fd);
    let socket = Socket::from_fd(fd)?;
    let socket = socket.accept()?;

    // 中文注释：`accept()` 需要把新连接的对端地址返回给用户态，
    // 这里之前误用了本地地址，导致用户态看到的客户端地址总是服务端自己。
    let remote_addr = socket.peer_addr()?;
    let fd = socket.add_to_fd_table().map(|fd| fd as isize)?;
    debug!("[SYS_ACCEPT] fd={} accepted new fd={} from {}", fd, fd, remote_addr);

    if !addr.is_null() {
        if let Some(addrlen) = nullable!(addrlen.get_as_mut())? {
            let input_len = *addrlen;
            let len = remote_addr.write_to_user_limited(addr, input_len)?;
            write_addrlen(UserPtr::from(addrlen as *mut socklen_t), len)?;
        }
    }

    Ok(fd)
}

pub fn sys_shutdown(fd: i32, how: i32) -> LinuxResult<isize> {
    debug!("sys_shutdown <= fd: {}, how: {}", fd, how);

    match how as u32 {
        SHUT_RD | SHUT_WR | SHUT_RDWR => {}
        _ => return Err(LinuxError::EINVAL),
    }

    // 中文注释：优先保留 Linux 的 `how` 语义；
    // 其中 `SHUT_WR` 会走 TCP 半关闭，减少对 netperf 控制连接的干扰。
    let result = Socket::from_fd(fd)?.shutdown_how(how);
    result?;

    Ok(0)
}
