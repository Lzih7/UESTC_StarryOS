use core::{ffi::c_int, net::SocketAddr};

use alloc::sync::Arc;
use axerrno::{AxError, LinuxError, LinuxResult};
use axhal::time::nanos_to_ticks;
use axio::PollState;
use axnet::{TcpSocket, UdpSocket};
use axsync::Mutex;
use linux_raw_sys::general::S_IFSOCK;
use linux_raw_sys::net::{SOCK_DGRAM, SOCK_STREAM};

use crate::file::get_file_like;

use super::{FileLike, Kstat};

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
            // diff: must bind before sendto
            Socket::Udp(udpsocket) => {
                let inner = udpsocket.lock();
                // 中文注释：UDP `sendto()` 允许未显式 `bind()` 就直接发送，
                // 这里仅补一个临时端口，不强行改成本地 loopback 地址。
                inner.bind(SocketAddr::from(([0, 0, 0, 0], 0))).ok();
                Ok(inner.send_to(buf, addr)?)
            }
            Socket::Tcp(_) => Err(LinuxError::EISCONN),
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
            Socket::Tcp(tcpsocket) => tcpsocket
                .lock()
                .accept()
                .map(|socket| Socket::Tcp(Mutex::new(socket)))
                .map_err(Into::into),
        }
    }

    impl_socket!(pub fn poll(&self) -> LinuxResult<PollState>);
    impl_socket!(pub fn local_addr(&self) -> LinuxResult<SocketAddr>);
    impl_socket!(pub fn peer_addr(&self) -> LinuxResult<SocketAddr>);
    impl_socket!(pub fn bind(&self, addr: SocketAddr) -> LinuxResult);
    impl_socket!(pub fn connect(&self, addr: SocketAddr) -> LinuxResult);
    impl_socket!(pub fn shutdown(&self) -> LinuxResult);

    pub fn send(&self, buf: &[u8]) -> LinuxResult<usize> {
        match self {
            Socket::Udp(udpsocket) => Ok(udpsocket.lock().send(buf)?),
            Socket::Tcp(tcpsocket) => {
                let inner = tcpsocket.lock();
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

    // 中文注释：`FileLike::close` 默认实现是 no-op。socket 走 `sys_close` 或进程
    // 退出时如果不主动 unlisten，`LISTEN_TABLE` 里的 entry 会一直占着端口，
    // 下一轮 `iperf3 -s` / `netserver` 就会在 `listen()` 上撞 `EADDRINUSE`。
    // 这里在 FD drop 路径上同步 unlisten，并把 smoltcp 的 socket 标记为 closed。
    fn close(self: Arc<Self>) -> LinuxResult {
        // 中文注释：这里**不能**直接调 `inner.shutdown()`。
        // `Arc<dyn FileLike>` 可能被 `dup` / `fork` 出多份（如 netperf 主进程和它
        // fork 出来的子进程会同时持有控制连接的 Arc），这时关掉一个 fd 不应终结
        // 底层 socket；只有最后一个 Arc 走 `Drop` 路径时再 unlisten/发 FIN 即可。
        // 之前在这里 `shutdown()` 会导致 LISTENING 状态的 socket 在子进程 close 监听
        // fd 时被误 unlisten，把 netserver 的 12865 提前释放掉，后续 netperf 全部
        // `establish_control could not establish` 失败。
        // UDP 没有 listen 状态，smoltcp socket 由 SOCKET_SET 管理，同样无需在此操作。
        Ok(())
    }
}

// 中文注释：netserver / iperf3 走 `kill -9` 或被父进程清掉时不会走 `sys_close`，
// 而是直接被内核从 task 列表里摘掉；这时 `FileLike::close` 不会被调用。
// 必须再补 `Drop`，让 `Arc<dyn FileLike>` 引用计数归零时仍能 unlisten。
// 用 `try_lock` 避免和并发 send/recv 互锁。
impl Drop for Socket {
    fn drop(&mut self) {
        match self {
            Socket::Tcp(tcpsocket) => {
                warn!("[DBG] Socket::Drop TCP, state={}, is_listening={}", 0, tcpsocket.try_lock().is_some());
                if let Some(inner) = tcpsocket.try_lock() {
                    // smoltcp 升级后 `local_addr` 字段已私有化，
                    // 改走公开的 `local_addr()` 访问器；未 bind 时回退为 0。
                    // 注意：这里 `SocketAddr` 是 `core::net::SocketAddr`，`port` 是方法。
                    let port_before = inner.local_addr().map(|a| a.port()).unwrap_or(0);
                    warn!("[DBG] Socket::Drop TCP port={}, calling shutdown", port_before);
                    inner.shutdown().ok();
                }
            }
            Socket::Udp(_) => {
                warn!("[DBG] Socket::Drop UDP");
            }
        }
    }
}
