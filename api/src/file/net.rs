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

    fn close(self: Arc<Self>) -> LinuxResult {
        // 中文注释：fd 被 `close()` 或进程退出回收时，需要立刻把底层
        // socket 的绑定/监听状态释放掉。否则即使 fd 表里已经删掉，
        // 只要 `Arc<dyn FileLike>` 还没马上 drop，后续测试就可能在
        // `bind()` 阶段撞到残留的 `EADDRINUSE`。
        self.shutdown()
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
