use core::{
    ffi::c_int,
    net::{Ipv4Addr, SocketAddr},
};

use alloc::sync::Arc;
use axerrno::{AxError, LinuxError, LinuxResult};
use axhal::time::nanos_to_ticks;
use axio::PollState;
use axnet::{TcpSocket, UdpSocket};
use axsync::Mutex;
use axtask::yield_now;
use linux_raw_sys::general::S_IFSOCK;
use linux_raw_sys::net::{SHUT_RD, SHUT_RDWR, SHUT_WR, SOCK_DGRAM, SOCK_STREAM};
use starry_core::task::time_stat_refresh_itimer_real_in_kernel;

use crate::file::get_file_like;
use crate::signal::have_signals;

use super::{FileLike, Kstat};

fn current_ipv4_addr() -> Option<Ipv4Addr> {
    axnet::configured_ipv4_addr().map(|ip| Ipv4Addr::from(ip.0))
}

pub enum Socket {
    Udp(Mutex<UdpSocket>),
    Tcp(Mutex<TcpSocket>),
}

macro_rules! impl_socket {
    ($pub:vis fn $name:ident(&self $(,$arg:ident: $arg_ty:ty)*) -> $ret:ty) => {
        $pub fn $name(&self, $($arg: $arg_ty),*) -> $ret {
            match self {
                Socket::Udp(udpsocket) => Ok(udpsocket.lock().$name($($arg),*)?),
                Socket::Tcp(tcpsocket) => Ok(tcpsocket.lock().$name($($arg),*)?),
            }
        }
    };
}

impl Socket {
    pub fn recv(&self, buf: &mut [u8]) -> LinuxResult<usize> {
        match self {
            Socket::Udp(udpsocket) => {
                let inner = udpsocket.lock();
                let timeout_ns = inner.recv_timeout_ns();
                if timeout_ns == 0 {
                    Ok(inner.recv_from(buf)?.0)
                } else {
                    match inner.recv_from_timeout(buf, nanos_to_ticks(timeout_ns)) {
                        Ok((len, _addr)) => Ok(len),
                        Err(AxError::Unsupported) => Err(LinuxError::EAGAIN),
                        Err(e) => Err(e.into()),
                    }
                }
            }
            Socket::Tcp(tcpsocket) => {
                let inner = tcpsocket.lock();
                let timeout_ns = inner.recv_timeout_ns();
                if timeout_ns == 0 {
                    Ok(inner.recv(buf)?)
                } else {
                    match inner.recv_timeout(buf, nanos_to_ticks(timeout_ns)) {
                        Ok(len) => Ok(len),
                        Err(AxError::Unsupported) => Err(LinuxError::EAGAIN),
                        Err(e) => Err(e.into()),
                    }
                }
            }
        }
    }

    pub fn sendto(&self, buf: &[u8], addr: SocketAddr) -> LinuxResult<usize> {
        match self {
            Socket::Udp(udpsocket) => {
                let inner = udpsocket.lock();
                if buf.len() > inner.send_buf_size() {
                    // 中文注释：UDP 单个报文长度已经超过发送缓冲能力时，Linux
                    // 直接返回 `EMSGSIZE`，不能把它当成可重试的 `WouldBlock`。
                    return Err(LinuxError::EMSGSIZE);
                }
                if inner.local_addr().is_err() {
                    // 中文注释：Linux 允许未显式 `bind()` 的 UDP socket 直接
                    // `sendto()`；内核会在真正发送前自动补一个临时端口和可用本地 IP。
                    // 之前统一绑成 `0.0.0.0:ephemeral`，对 DNS 这类外发 UDP 来说，
                    // smoltcp 后续不一定能替我们补出真实源地址，结果就是报文入队了
                    // 但迟迟看不到真正的 `ETH0 TX`。这里按目标地址选择本地 IP：
                    // - loopback -> 127.0.0.1
                    // - 其他 IPv4 -> AX_IP
                    // 这样尽量贴近 Linux 的自动选源地址语义。
                    let bind_addr = if addr.ip().is_loopback() {
                        SocketAddr::from((Ipv4Addr::LOCALHOST, 0))
                    } else if let Some(ip) = current_ipv4_addr() {
                        SocketAddr::from((ip, 0))
                    } else {
                        SocketAddr::from(([0, 0, 0, 0], 0))
                    };
                    inner.bind(bind_addr)?;
                }
                Ok(inner.send_to(buf, addr)?)
            }
            Socket::Tcp(tcpsocket) => {
                let inner = tcpsocket.lock();
                if inner.is_write_shutdown() {
                    return Err(LinuxError::EPIPE);
                }
                // 中文注释：Linux 上已连接 TCP 的 `sendto()` 会忽略额外的目标地址，
                // 直接按普通 `send()` 发送；未连接时则优先给出 `EPIPE`。
                if !inner.is_connected() {
                    return Err(LinuxError::EPIPE);
                }
                let _ = addr;
                Ok(inner.send(buf)?)
            }
        }
    }

    pub fn recvfrom(&self, buf: &mut [u8]) -> LinuxResult<(usize, Option<SocketAddr>)> {
        match self {
            Socket::Udp(udpsocket) => {
                let inner = udpsocket.lock();
                let timeout_ns = inner.recv_timeout_ns();
                if timeout_ns == 0 {
                    Ok(inner.recv_from(buf).map(|res| (res.0, Some(res.1)))?)
                } else {
                    match inner.recv_from_timeout(buf, nanos_to_ticks(timeout_ns)) {
                        Ok((len, addr)) => Ok((len, Some(addr))),
                        Err(AxError::Unsupported) => Err(LinuxError::EAGAIN),
                        Err(e) => Err(e.into()),
                    }
                }
            }
            Socket::Tcp(tcpsocket) => Ok(tcpsocket.lock().recv(buf).map(|res| (res, None))?),
        }
    }

    pub fn listen(&self) -> LinuxResult {
        match self {
            Socket::Udp(_) => Err(LinuxError::EOPNOTSUPP),
            Socket::Tcp(tcpsocket) => Ok(tcpsocket.lock().listen()?),
        }
    }

    pub fn accept(&self) -> LinuxResult<Socket> {
        match self {
            Socket::Udp(_) => Err(LinuxError::EOPNOTSUPP),
            Socket::Tcp(tcpsocket) => loop {
                let guard = tcpsocket.lock();
                let nonblocking = guard.is_nonblocking();
                let result = guard.accept_once();
                drop(guard);

                match result {
                    Ok(socket) => return Ok(Socket::Tcp(Mutex::new(socket))),
                    Err(AxError::WouldBlock) => {
                        if nonblocking {
                            return Err(LinuxError::EAGAIN);
                        }
                        // 中文注释：阻塞 `accept()` 反复在内核态让出 CPU 时，
                        // 这里补一次 real timer 刷新，确保 `TCP_CRR` 的
                        // `SIGALRM` 能在监听线程上按实际时间到达。
                        time_stat_refresh_itimer_real_in_kernel();
                        // 中文注释：`TCP_CRR` 会用 `SIGALRM` 打断阻塞 `accept()` 结束测试；
                        // 这里像 pipe 一样先检查待处理信号，避免用户态永久卡在监听循环。
                        if have_signals() {
                            return Err(LinuxError::EINTR);
                        }
                        yield_now();
                    }
                    Err(e) => return Err(e.into()),
                }
            },
        }
    }

    impl_socket!(pub fn poll(&self) -> LinuxResult<PollState>);
    impl_socket!(pub fn local_addr(&self) -> LinuxResult<SocketAddr>);
    impl_socket!(pub fn peer_addr(&self) -> LinuxResult<SocketAddr>);
    impl_socket!(pub fn bind(&self, addr: SocketAddr) -> LinuxResult);
    impl_socket!(pub fn connect(&self, addr: SocketAddr) -> LinuxResult);
    pub fn send(&self, buf: &[u8]) -> LinuxResult<usize> {
        match self {
            Socket::Udp(udpsocket) => {
                let inner = udpsocket.lock();
                if buf.len() > inner.send_buf_size() {
                    return Err(LinuxError::EMSGSIZE);
                }
                Ok(inner.send(buf)?)
            }
            Socket::Tcp(tcpsocket) => {
                let inner = tcpsocket.lock();
                if inner.is_write_shutdown() {
                    return Err(LinuxError::EPIPE);
                }
                Ok(inner.send(buf)?)
            }
        }
    }

    pub fn reuse_addr(&self) -> bool {
        match self {
            Socket::Udp(udpsocket) => udpsocket.lock().is_reuse_addr(),
            Socket::Tcp(tcpsocket) => tcpsocket.lock().is_reuse_addr(),
        }
    }

    pub fn set_reuse_addr(&self, reuse_addr: bool) {
        match self {
            Socket::Udp(udpsocket) => udpsocket.lock().set_reuse_addr(reuse_addr),
            Socket::Tcp(tcpsocket) => tcpsocket.lock().set_reuse_addr(reuse_addr),
        }
    }

    pub fn recv_buf_size(&self) -> usize {
        match self {
            Socket::Udp(udpsocket) => udpsocket.lock().recv_buf_size(),
            Socket::Tcp(tcpsocket) => tcpsocket.lock().recv_buf_size(),
        }
    }

    pub fn send_buf_size(&self) -> usize {
        match self {
            Socket::Udp(udpsocket) => udpsocket.lock().send_buf_size(),
            Socket::Tcp(tcpsocket) => tcpsocket.lock().send_buf_size(),
        }
    }

    pub fn set_recv_buf_size(&self, size: usize) {
        match self {
            Socket::Udp(udpsocket) => udpsocket.lock().set_recv_buf_size(size),
            Socket::Tcp(tcpsocket) => tcpsocket.lock().set_recv_buf_size(size),
        }
    }

    pub fn set_recv_timeout_ns(&self, timeout_ns: u64) {
        match self {
            Socket::Udp(udpsocket) => udpsocket.lock().set_recv_timeout_ns(timeout_ns),
            Socket::Tcp(tcpsocket) => tcpsocket.lock().set_recv_timeout_ns(timeout_ns),
        }
    }

    pub fn set_send_buf_size(&self, size: usize) {
        match self {
            Socket::Udp(udpsocket) => udpsocket.lock().set_send_buf_size(size),
            Socket::Tcp(tcpsocket) => tcpsocket.lock().set_send_buf_size(size),
        }
    }

    pub fn socket_type(&self) -> u32 {
        match self {
            Socket::Udp(_) => SOCK_DGRAM,
            Socket::Tcp(_) => SOCK_STREAM,
        }
    }

    pub fn set_ip_ttl(&self, ttl: u8) {
        match self {
            Socket::Udp(udpsocket) => udpsocket.lock().set_socket_ttl(ttl),
            Socket::Tcp(_) => {}
        }
    }

    pub fn shutdown_how(&self, how: c_int) -> LinuxResult {
        match self {
            Socket::Udp(udpsocket) => Ok(udpsocket.lock().shutdown()?),
            Socket::Tcp(tcpsocket) => {
                let socket = tcpsocket.lock();
                match how as u32 {
                    // 中文注释：`SHUT_WR` 只关闭发送方向，保留读方向，
                    // netperf 这类控制连接更依赖这种半关闭语义。
                    SHUT_WR => {
                        socket.close();
                        Ok(())
                    }
                    SHUT_RD | SHUT_RDWR => Ok(socket.shutdown()?),
                    _ => Err(LinuxError::EINVAL),
                }
            }
        }
    }
}

impl FileLike for Socket {
    fn read(&self, buf: &mut [u8]) -> LinuxResult<usize> {
        self.recv(buf)
    }

    fn write(&self, buf: &[u8]) -> LinuxResult<usize> {
        self.send(buf)
    }

    fn stat(&self) -> LinuxResult<Kstat> {
        // not really implemented
        Ok(Kstat {
            mode: S_IFSOCK | 0o777u32, // rwxrwxrwx
            blksize: 4096,
            ..Default::default()
        })
    }

    fn into_any(self: Arc<Self>) -> Arc<dyn core::any::Any + Send + Sync> {
        self
    }

    fn poll(&self) -> LinuxResult<PollState> {
        self.poll()
    }

    fn is_nonblocking(&self) -> bool {
        match self {
            Socket::Udp(udpsocket) => udpsocket.lock().is_nonblocking(),
            Socket::Tcp(tcpsocket) => tcpsocket.lock().is_nonblocking(),
        }
    }

    fn set_nonblocking(&self, nonblocking: bool) -> LinuxResult {
        match self {
            Socket::Udp(udpsocket) => udpsocket.lock().set_nonblocking(nonblocking),
            Socket::Tcp(tcpsocket) => tcpsocket.lock().set_nonblocking(nonblocking),
        }
        Ok(())
    }

    fn close(self: Arc<Self>) -> LinuxResult {
        // 中文注释：只有最后一个文件引用关闭时，才真正回收底层 socket。
        // 这样既保留“最后一次 close 立即释放端口”的行为，也避免像
        // `netserver -D` 这类 fork/daemon 场景里，父进程先关 fd 就把
        // 子进程仍在使用的监听 socket 一并 `shutdown()` 掉。
        if Arc::strong_count(&self) == 1 {
            self.shutdown_how(SHUT_RDWR as c_int)
        } else {
            Ok(())
        }
    }

    fn from_fd(fd: c_int) -> LinuxResult<Arc<Self>>
    where
        Self: Sized + 'static,
    {
        get_file_like(fd)?
            .into_any()
            .downcast::<Self>()
            .map_err(|any| {
                // O_PATH fd 在 Linux 上不能参与 accept/socket 等操作，
                // 这类“路径句柄”应优先返回 EBADF，而不是 ENOTSOCK。
                if let Ok(file) = any.downcast::<super::File>() {
                    if file.is_path_only() {
                        return LinuxError::EBADF;
                    }
                }
                LinuxError::ENOTSOCK
            })
    }
}
