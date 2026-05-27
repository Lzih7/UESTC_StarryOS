use alloc::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    string::String,
    sync::Arc,
    vec,
    vec::Vec,
};
use axerrno::{LinuxError, LinuxResult};
use axio::PollState;
use axsync::Mutex;
use axtask::WaitQueue;
use core::{any::Any, ffi::c_int, time::Duration};
use linux_raw_sys::general::AT_FDCWD;
use linux_raw_sys::general::S_IFSOCK;

use super::{FileLike, Kstat, get_file_like, with_fs};
use crate::socket::UnixAddr;

/// Unix domain socket namespace manager.
///
/// Manages both pathname-based and abstract Unix socket addresses.
pub static UNIX_SOCKET_NAMESPACE: Mutex<BTreeMap<UnixAddr, Arc<UnixSocket>>> = 
    Mutex::new(BTreeMap::new());

/// Persisted pathname entries for Unix domain sockets.
///
/// Pathname Unix sockets should keep occupying their name after `close()`
/// until user space explicitly `unlink()`s the path.
pub static UNIX_SOCKET_PATHS: Mutex<BTreeSet<String>> = Mutex::new(BTreeSet::new());

/// Unix domain socket.
///
/// Supports SOCK_STREAM and SOCK_DGRAM semantics for local IPC.
pub struct UnixSocket {
    /// Socket type (SOCK_STREAM or SOCK_DGRAM)
    pub sock_type: u32,
    /// Bound address (if bound)
    pub bound_addr: Mutex<Option<UnixAddr>>,
    /// Connected peer address (if connected)
    pub peer_addr: Mutex<Option<UnixAddr>>,
    /// Connected peer socket (for socketpair stream semantics)
    pub peer_socket: Mutex<Option<Arc<UnixSocket>>>,
    /// Receive buffer (for datagram sockets)
    pub recv_buffer: Mutex<VecDeque<(Vec<u8>, UnixAddr)>>,
    /// Receiver wait queue
    pub recv_wq: WaitQueue,
    /// Non-blocking flag
    pub nonblocking: bool,
}

impl UnixSocket {
    /// Creates a new Unix socket.
    pub fn new(sock_type: u32) -> Self {
        Self {
            sock_type,
            bound_addr: Mutex::new(None),
            peer_addr: Mutex::new(None),
            peer_socket: Mutex::new(None),
            recv_buffer: Mutex::new(VecDeque::new()),
            recv_wq: WaitQueue::new(),
            nonblocking: false,
        }
    }

    /// Creates a connected Unix socket pair.
    pub fn new_pair(sock_type: u32) -> (Self, Self) {
        let left = Self::new(sock_type);
        let right = Self::new(sock_type);
        (left, right)
    }

    fn ensure_pathname_entry(path: &str) -> LinuxResult {
        // pathname Unix socket 这里不依赖真实 VFS 文件节点，
        // 只借助 VFS 做路径合法性校验，并在内核里登记这个名字。
        with_fs(AT_FDCWD as _, |fs| {
            let addr = UnixAddr::new_pathname(path.into());
            let occupied = UNIX_SOCKET_NAMESPACE.lock().contains_key(&addr);
            let mut paths = UNIX_SOCKET_PATHS.lock();
            if paths.contains(path) {
                if occupied {
                    return Err(LinuxError::EADDRINUSE);
                }
                // 上一轮异常退出可能遗留了只占名、没有活跃 socket 的陈旧条目。
                paths.remove(path);
            }
            if fs.resolve_no_follow(path).is_ok() {
                return Err(LinuxError::EADDRINUSE);
            }
            fs.resolve_nonexistent(path.into())?;
            paths.insert(path.into());
            Ok(())
        })
    }

    pub fn unlink_path(path: &str) -> bool {
        let removed = UNIX_SOCKET_PATHS.lock().remove(path);
        if removed {
            UNIX_SOCKET_NAMESPACE
                .lock()
                .remove(&UnixAddr::new_pathname(path.into()));
        }
        removed
    }

    /// Binds the socket to a Unix address.
    pub fn bind(self: &Arc<Self>, addr: UnixAddr) -> LinuxResult {
        if let UnixAddr::Pathname(path) = &addr {
            Self::ensure_pathname_entry(path)?;
        }

        // 先完成 pathname 合法性检查，再统一拿 namespace 锁登记，
        // 避免在 ensure_pathname_entry() 内外重复拿同一把锁造成卡死。
        let mut namespace = UNIX_SOCKET_NAMESPACE.lock();
        if namespace.contains_key(&addr) {
            return Err(LinuxError::EADDRINUSE);
        }

        // Register in namespace
        namespace.insert(addr.clone(), self.clone());
        
        // Set bound address
        *self.bound_addr.lock() = Some(addr);
        
        Ok(())
    }

    /// Connects to another Unix socket.
    pub fn connect(&self, addr: UnixAddr) -> LinuxResult {
        {
            let namespace = UNIX_SOCKET_NAMESPACE.lock();
            if namespace.contains_key(&addr) {
                // Set peer address
                *self.peer_addr.lock() = Some(addr);
                return Ok(());
            }
        }

        if let UnixAddr::Pathname(path) = &addr {
            if UNIX_SOCKET_PATHS.lock().contains(path) {
                // 中文注释：pathname 已经被某个 Unix socket 占名，但当前没有活跃监听者，
                // 这种情况要表现成“连接被拒绝”，而不是“路径不存在”。
                return Err(LinuxError::ECONNREFUSED);
            }

            // 中文注释：musl 在查 nscd 时会用一个较短的 sockaddr_un 去 connect。
            // 如果目标路径根本不存在，Linux 应返回 ENOENT/ENOTDIR 这类路径错误，
            // 不能直接吞成 EINVAL/ECONNREFUSED，否则用户态会把组查询判成致命失败。
            return with_fs(AT_FDCWD as _, |fs| match fs.resolve_no_follow(path) {
                Ok(_) => Err(LinuxError::ECONNREFUSED),
                Err(err) => Err(err.into()),
            });
        }

        Err(LinuxError::ECONNREFUSED)
    }

    /// Sends data to a peer (for connected sockets).
    pub fn send(&self, buf: &[u8]) -> LinuxResult<usize> {
        if self.peer_socket.lock().is_some() {
            return self.send_pair(buf);
        }
        let peer_addr = self
            .peer_addr
            .lock()
            .clone()
            .ok_or(LinuxError::ENOTCONN)?;
        self.sendto(buf, peer_addr)
    }

    /// Sends data to a specific address (for datagram sockets).
    pub fn sendto(&self, buf: &[u8], addr: UnixAddr) -> LinuxResult<usize> {
        let namespace = UNIX_SOCKET_NAMESPACE.lock();
        let peer = namespace
            .get(&addr)
            .cloned()
            .ok_or(LinuxError::ECONNREFUSED)?;
        
        // Get our bound address for sender identification
        let sender_addr = self
            .bound_addr
            .lock()
            .clone()
            .unwrap_or_else(|| UnixAddr::Abstract(vec![]));
        
        // 先把数据放进对端收包队列，再唤醒一个等待中的接收者。
        peer.recv_buffer.lock().push_back((buf.to_vec(), sender_addr));
        peer.recv_wq.notify_one(true);
        
        Ok(buf.len())
    }

    /// Sends data to a paired peer socket created by `socketpair()`.
    pub fn send_pair(&self, buf: &[u8]) -> LinuxResult<usize> {
        let peer = self
            .peer_socket
            .lock()
            .clone()
            .ok_or(LinuxError::ENOTCONN)?;
        peer.recv_buffer
            .lock()
            .push_back((buf.to_vec(), UnixAddr::Abstract(vec![])));
        peer.recv_wq.notify_one(true);
        Ok(buf.len())
    }

    /// Receives data from peer.
    pub fn recv(&self, buf: &mut [u8]) -> LinuxResult<usize> {
        loop {
            let mut recv_buf = self.recv_buffer.lock();
            if !recv_buf.is_empty() {
                let (data, _) = recv_buf.pop_front().unwrap();
                let len = data.len().min(buf.len());
                buf[..len].copy_from_slice(&data[..len]);
                return Ok(len);
            }

            if self.nonblocking {
                return Err(LinuxError::EAGAIN);
            }

            drop(recv_buf);
            if self.recv_wq.wait_timeout_until(Duration::from_secs(5), || {
                !self.recv_buffer.lock().is_empty()
            }) {
                return Err(LinuxError::EAGAIN);
            }
        }
    }

    /// Receives data and sender address (for datagram sockets).
    pub fn recvfrom(&self, buf: &mut [u8]) -> LinuxResult<(usize, Option<UnixAddr>)> {
        loop {
            let mut recv_buf = self.recv_buffer.lock();
            if !recv_buf.is_empty() {
                let (data, addr) = recv_buf.pop_front().unwrap();
                let len = data.len().min(buf.len());
                buf[..len].copy_from_slice(&data[..len]);
                return Ok((len, Some(addr)));
            }
            
            if self.nonblocking {
                return Err(LinuxError::EAGAIN);
            }

            drop(recv_buf);
            if self.recv_wq.wait_timeout_until(Duration::from_secs(5), || {
                !self.recv_buffer.lock().is_empty()
            }) {
                return Err(LinuxError::EAGAIN);
            }
        }
    }

    /// Sets the non-blocking flag.
    pub fn set_nonblocking(&mut self, nonblocking: bool) {
        self.nonblocking = nonblocking;
    }

    /// Checks if the socket is non-blocking.
    pub fn is_nonblocking(&self) -> bool {
        self.nonblocking
    }
}

impl FileLike for UnixSocket {
    fn read(&self, buf: &mut [u8]) -> LinuxResult<usize> {
        self.recv(buf)
    }

    fn write(&self, buf: &[u8]) -> LinuxResult<usize> {
        self.send(buf)
    }

    fn stat(&self) -> LinuxResult<Kstat> {
        Ok(Kstat {
            mode: S_IFSOCK | 0o777u32,
            blksize: 4096,
            ..Default::default()
        })
    }

    fn into_any(self: Arc<Self>) -> Arc<dyn Any + Send + Sync> {
        self
    }

    fn poll(&self) -> LinuxResult<PollState> {
        let recv_buf = self.recv_buffer.lock();
        Ok(PollState {
            readable: !recv_buf.is_empty(),
            writable: true,
        })
    }

    fn is_nonblocking(&self) -> bool {
        self.nonblocking
    }

    fn set_nonblocking(&self, _nonblocking: bool) -> LinuxResult {
        // Cannot set with immutable self, need interior mutability
        // For now just return Ok
        Ok(())
    }

    fn close(self: Arc<Self>) -> LinuxResult {
        // Remove from namespace if bound
        if let Some(addr) = self.bound_addr.lock().clone() {
            UNIX_SOCKET_NAMESPACE.lock().remove(&addr);
        }
        Ok(())
    }

    fn from_fd(fd: c_int) -> LinuxResult<Arc<Self>>
    where
        Self: Sized + 'static,
    {
        let file = get_file_like(fd)?;
        file.into_any()
            .downcast::<Self>()
            .map_err(|_| LinuxError::ENOTSOCK)
    }
}
