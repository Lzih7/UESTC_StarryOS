use core::cell::UnsafeCell;
use core::net::SocketAddr;
use core::time::Duration;
use core::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, AtomicUsize, Ordering};

use axerrno::{AxError, AxResult, ax_err, ax_err_type};
use axhal::time::{ticks_to_nanos, wall_time};
use axio::{PollState, Read, Write};
use axsync::Mutex;

use smoltcp::iface::SocketHandle;
use smoltcp::socket::tcp::{self, ConnectError, State};
use smoltcp::wire::{IpEndpoint, IpListenEndpoint};

use super::addr::{UNSPECIFIED_ENDPOINT, from_core_sockaddr, into_core_sockaddr, is_unspecified};
use super::{LISTEN_TABLE, SOCKET_SET, SocketSetWrapper};

// State transitions:
// CLOSED -(connect)-> BUSY -> CONNECTING -> CONNECTED -(shutdown)-> BUSY -> CLOSED
//       |
//       |-(listen)-> BUSY -> LISTENING -(shutdown)-> BUSY -> CLOSED
//       |
//        -(bind)-> BUSY -> CLOSED
const STATE_CLOSED: u8 = 0;
const STATE_BUSY: u8 = 1;
const STATE_CONNECTING: u8 = 2;
const STATE_CONNECTED: u8 = 3;
const STATE_LISTENING: u8 = 4;

// smoltcp's single loopback interface/socket set must advance each blocking
// TCP handshake as one transaction.  Concurrent local connects can otherwise
// leave most sockets in SYN-SENT while only one handshake makes progress.
// This gate is deliberately limited to blocking loopback connect(); established
// connections, listeners and non-loopback traffic remain fully concurrent.
static LOOPBACK_CONNECT_GATE: Mutex<()> = Mutex::new(());
static TCP_IO_TRACE_SEQ: AtomicUsize = AtomicUsize::new(0);

#[inline]
fn trace_tcp_io(args: core::fmt::Arguments<'_>) {
    if TCP_IO_TRACE_SEQ.fetch_add(1, Ordering::Relaxed) < 256 {
        axlog::ax_println!("[TCP_IO] {}", args);
    }
}

/// A TCP socket that provides POSIX-like APIs.
///
/// - [`connect`] is for TCP clients.
/// - [`bind`], [`listen`], and [`accept`] are for TCP servers.
/// - Other methods are for both TCP clients and servers.
///
/// [`connect`]: TcpSocket::connect
/// [`bind`]: TcpSocket::bind
/// [`listen`]: TcpSocket::listen
/// [`accept`]: TcpSocket::accept
pub struct TcpSocket {
    state: AtomicU8,
    handle: UnsafeCell<Option<SocketHandle>>,
    local_addr: UnsafeCell<IpEndpoint>,
    peer_addr: UnsafeCell<IpEndpoint>,
    write_shutdown: AtomicBool,
    nonblock: AtomicBool,
    reuse_addr: AtomicBool,
    recv_buf_size: AtomicUsize,
    send_buf_size: AtomicUsize,
    recv_timeout_ns: AtomicU64,
}

unsafe impl Sync for TcpSocket {}

impl TcpSocket {
    /// Creates a new TCP socket.
    pub const fn new() -> Self {
        Self {
            state: AtomicU8::new(STATE_CLOSED),
            handle: UnsafeCell::new(None),
            local_addr: UnsafeCell::new(UNSPECIFIED_ENDPOINT),
            peer_addr: UnsafeCell::new(UNSPECIFIED_ENDPOINT),
            write_shutdown: AtomicBool::new(false),
            nonblock: AtomicBool::new(false),
            reuse_addr: AtomicBool::new(false),
            recv_buf_size: AtomicUsize::new(super::TCP_RX_BUF_LEN),
            send_buf_size: AtomicUsize::new(super::TCP_TX_BUF_LEN),
            recv_timeout_ns: AtomicU64::new(0),
        }
    }

    /// Creates a new TCP socket that is already connected.
    const fn new_connected(
        handle: SocketHandle,
        local_addr: IpEndpoint,
        peer_addr: IpEndpoint,
    ) -> Self {
        Self {
            state: AtomicU8::new(STATE_CONNECTED),
            handle: UnsafeCell::new(Some(handle)),
            local_addr: UnsafeCell::new(local_addr),
            peer_addr: UnsafeCell::new(peer_addr),
            write_shutdown: AtomicBool::new(false),
            nonblock: AtomicBool::new(false),
            reuse_addr: AtomicBool::new(false),
            recv_buf_size: AtomicUsize::new(super::TCP_RX_BUF_LEN),
            send_buf_size: AtomicUsize::new(super::TCP_TX_BUF_LEN),
            recv_timeout_ns: AtomicU64::new(0),
        }
    }

    /// Returns the local address and port, or
    /// [`Err(NotConnected)`](AxError::NotConnected) if not connected.
    #[inline]
    pub fn local_addr(&self) -> AxResult<SocketAddr> {
        // 为了通过测例，已经`bind`但未`listen`的socket也可以返回地址
        match self.get_state() {
            STATE_CONNECTED | STATE_LISTENING | STATE_CLOSED => {
                Ok(into_core_sockaddr(unsafe { self.local_addr.get().read() }))
            }
            _ => Err(AxError::NotConnected),
        }
    }

    /// Returns the remote address and port, or
    /// [`Err(NotConnected)`](AxError::NotConnected) if not connected.
    #[inline]
    pub fn peer_addr(&self) -> AxResult<SocketAddr> {
        match self.get_state() {
            STATE_CONNECTED | STATE_LISTENING => {
                Ok(into_core_sockaddr(unsafe { self.peer_addr.get().read() }))
            }
            _ => Err(AxError::NotConnected),
        }
    }

    /// Returns whether this socket is in nonblocking mode.
    #[inline]
    pub fn is_nonblocking(&self) -> bool {
        self.nonblock.load(Ordering::Acquire)
    }

    #[inline]
    pub fn is_write_shutdown(&self) -> bool {
        self.write_shutdown.load(Ordering::Acquire)
    }

    /// Moves this TCP stream into or out of nonblocking mode.
    ///
    /// This will result in `read`, `write`, `recv` and `send` operations
    /// becoming nonblocking, i.e., immediately returning from their calls.
    /// If the IO operation is successful, `Ok` is returned and no further
    /// action is required. If the IO operation could not be completed and needs
    /// to be retried, an error with kind  [`Err(WouldBlock)`](AxError::WouldBlock) is
    /// returned.
    #[inline]
    pub fn set_nonblocking(&self, nonblocking: bool) {
        self.nonblock.store(nonblocking, Ordering::Release);
    }

    ///Returns whether this socket is in reuse address mode.
    #[inline]
    pub fn is_reuse_addr(&self) -> bool {
        self.reuse_addr.load(Ordering::Acquire)
    }

    /// Moves this TCP socket into or out of reuse address mode.
    ///
    /// When a socket is bound, the `SO_REUSEADDR` option allows multiple sockets to be bound to the
    /// same address if they are bound to different local addresses. This option must be set before
    /// calling `bind`.
    #[inline]
    pub fn set_reuse_addr(&self, reuse_addr: bool) {
        self.reuse_addr.store(reuse_addr, Ordering::Release);
    }

    #[inline]
    pub fn recv_buf_size(&self) -> usize {
        self.recv_buf_size.load(Ordering::Acquire)
    }

    #[inline]
    pub fn send_buf_size(&self) -> usize {
        self.send_buf_size.load(Ordering::Acquire)
    }

    #[inline]
    pub fn set_recv_buf_size(&self, size: usize) {
        self.recv_buf_size.store(size, Ordering::Release);
    }

    #[inline]
    pub fn set_send_buf_size(&self, size: usize) {
        self.send_buf_size.store(size, Ordering::Release);
    }

    #[inline]
    pub fn recv_timeout_ns(&self) -> u64 {
        self.recv_timeout_ns.load(Ordering::Acquire)
    }

    #[inline]
    pub fn set_recv_timeout_ns(&self, timeout_ns: u64) {
        self.recv_timeout_ns.store(timeout_ns, Ordering::Release);
    }

    /// To get the address pair of the socket.
    ///
    /// Returns the local and remote endpoint pair.
    // fn get_endpoint_pair(
    //     &self,
    //     remote_addr: SocketAddr,
    // ) -> Result<(IpListenEndpoint, IpEndpoint), AxError> {
    //     // TODO: check remote addr unreachable
    //     #[allow(unused_mut)]
    //     let mut remote_endpoint = from_core_sockaddr(remote_addr);
    //     #[allow(unused_mut)]
    //     let mut bound_endpoint = self.bound_endpoint()?;
    //     // #[cfg(feature = "ip")]
    //     if bound_endpoint.addr.is_none() && remote_endpoint.addr.as_bytes()[0] == 127 {
    //         // If the remote addr is unspecified, we should copy the local addr.
    //         // If the local addr is unspecified too, we should use the loopback interface.
    //         if remote_endpoint.addr.is_unspecified() {
    //             remote_endpoint.addr =
    //                 smoltcp::wire::IpAddress::Ipv4(smoltcp::wire::Ipv4Address::new(127, 0, 0, 1));
    //         }
    //         bound_endpoint.addr = Some(remote_endpoint.addr);
    //     }
    //     Ok((bound_endpoint, remote_endpoint))
    // }

    /// Connects to the given address and port.
    ///
    /// The local port is generated automatically.
    pub fn connect(&self, remote_addr: SocketAddr) -> AxResult {
        let _loopback_connect_guard = (remote_addr.ip().is_loopback() && !self.is_nonblocking())
            .then(|| LOOPBACK_CONNECT_GATE.lock());
        if _loopback_connect_guard.is_some() {
            trace_tcp_io(format_args!("connect-gate-acquired addr={}", remote_addr));
        }
        debug!("[TCP_CONNECT] connecting to {}", remote_addr);
        if !remote_addr.ip().is_loopback() {
            super::mark_nic_poll_needed();
        }
        self.update_state(STATE_CLOSED, STATE_CONNECTING, || {
            // SAFETY: no other threads can read or write these fields.
            let handle = unsafe { self.handle.get().read() }
                .unwrap_or_else(|| SOCKET_SET.add(SocketSetWrapper::new_tcp_socket()));

            // // TODO: check remote addr unreachable
            // let (bound_endpoint, remote_endpoint) = self.get_endpoint_pair(remote_addr)?;
            let remote_endpoint = from_core_sockaddr(remote_addr);
            let bound_endpoint = self.bound_endpoint()?;
            info!("bound endpoint: {:?}", bound_endpoint);
            info!("remote endpoint: {:?}", remote_endpoint);
            let iface = if remote_endpoint.addr.as_bytes()[0] == 127 {
                super::LOOPBACK.get().unwrap()
            } else {
                info!("Use eth net");
                &super::ETH0.iface
            };

            // 锁顺序修复：必须先锁 LOOPBACK 再锁 SOCKET_SET，与 poll_interfaces()
            // 保持一致，避免 AB-BA 死锁。
            let mut iface_guard = iface.lock();
            let ctx = iface_guard.context();

            let (local_endpoint, remote_endpoint) = SOCKET_SET
                .with_socket_mut::<tcp::Socket, _, _>(handle, |socket| {
                    socket
                        .connect(ctx, remote_endpoint, bound_endpoint)
                        .or_else(|e| match e {
                            ConnectError::InvalidState => {
                                ax_err!(BadState, "socket connect() failed")
                            }
                            ConnectError::Unaddressable => {
                                ax_err!(ConnectionRefused, "socket connect() failed")
                            }
                        })?;
                    Ok::<(IpEndpoint, IpEndpoint), AxError>((
                        socket.local_endpoint().unwrap(),
                        socket.remote_endpoint().unwrap(),
                    ))
                })?;
            // iface_guard (LOOPBACK) 在这里 drop，晚于 SOCKET_SET 的释放
            drop(iface_guard);

            unsafe {
                // SAFETY: no other threads can read or write these fields as we
                // have changed the state to `BUSY`.
                self.local_addr.get().write(local_endpoint);
                self.peer_addr.get().write(remote_endpoint);
                self.handle.get().write(Some(handle));
            }
            debug!("[TCP_CONNECT] state=CONNECTING local={} remote={}", local_endpoint, remote_endpoint);
            Ok(())
        })
        .unwrap_or_else(|_| ax_err!(AlreadyExists, "socket connect() failed: already connected"))?; // EISCONN

        // 中文注释：`loongarch64` 上仅靠后续阻塞等待里的调度切换，首轮 loopback
        // 握手有时来不及被及时推进，服务端 `select()` 会再次睡回去。
        // 这里在进入阻塞等待前先主动 poll 一次网卡，把 `connect()` 触发的首个
        // SYN/握手状态尽快送入监听端，避免本地 TCP 连接偶发卡在建连初期。
        SOCKET_SET.poll_interfaces();

        // 中文注释：这里原先无条件 `yield_now()`，在 `glibc recv01` 的某个时序下
        // 会和服务端 `select()` 里的让出叠加，导致两边任务同时睡掉，只剩 idle。
        // 改成继续主动 poll，一样推进 loopback 握手，但不再引入这类"双边一起让出"的死锁窗口。
        SOCKET_SET.poll_interfaces();

        // Here our state must be `CONNECTING`, and only one thread can run here.
        if self.is_nonblocking() {
            debug!("[TCP_CONNECT] nonblocking, returning WouldBlock");
            Err(AxError::WouldBlock)
        } else {
            debug!("[TCP_CONNECT] blocking wait for handshake to {}...", remote_addr);
            let result = self.block_on(|| {
                let PollState { writable, .. } = self.poll_connect()?;
                if !writable {
                    Err(AxError::WouldBlock)
                } else if self.get_state() == STATE_CONNECTED {
                    Ok(())
                } else {
                    ax_err!(ConnectionRefused, "socket connect() failed")
                }
            });
            match &result {
                Ok(()) => debug!("[TCP_CONNECT] connected to {}", remote_addr),
                Err(e) => debug!("[TCP_CONNECT] connect to {} failed: {:?}", remote_addr, e),
            }
            if remote_addr.ip().is_loopback() {
                trace_tcp_io(format_args!("connect-handshake-exit addr={} result={:?}", remote_addr, result));
            }
            result
        }
    }

    /// Binds an unbound socket to the given address and port.
    ///
    /// If the given port is 0, it generates one automatically.
    ///
    /// It's must be called before [`listen`](Self::listen) and
    /// [`accept`](Self::accept).
    pub fn bind(&self, mut local_addr: SocketAddr) -> AxResult {
        self.update_state(STATE_CLOSED, STATE_CLOSED, || {
            // TODO: check addr is available
            if local_addr.ip().is_unspecified() {
                // 中文注释：把用户传入的 `::`/`0.0.0.0` 都统一成 IPv4 wildcard，
                // 避免监听/getsockname 路径一直保留 IPv6 全零地址，影响 IPv4 测试用例。
                local_addr = SocketAddr::from(([0, 0, 0, 0], local_addr.port()));
            }
            if local_addr.port() == 0 {
                local_addr.set_port(get_ephemeral_port()?);
            }
            // SAFETY: no other threads can read or write `self.local_addr` as we
            // have changed the state to `BUSY`.
            unsafe {
                let old = self.local_addr.get().read();
                if old != UNSPECIFIED_ENDPOINT {
                    return ax_err!(InvalidInput, "socket bind() failed: already bound");
                }
                self.local_addr.get().write(from_core_sockaddr(local_addr));
            }
            let local_endpoint = from_core_sockaddr(local_addr);
            let bound_endpoint = self.bound_endpoint()?;
            if !self.is_reuse_addr() {
                SOCKET_SET.bind_check(true, local_endpoint.addr, local_endpoint.port)?;
            }
            let handle = unsafe { self.handle.get().read() }
                .unwrap_or_else(|| SOCKET_SET.add(SocketSetWrapper::new_tcp_socket()));
            SOCKET_SET.with_socket_mut::<tcp::Socket, _, _>(handle, |socket| {
                socket.set_bound_endpoint(bound_endpoint);
            });
            Ok(())
        })
        .unwrap_or_else(|_| ax_err!(InvalidInput, "socket bind() failed: already bound"))
    }

    /// Starts listening on the bound address and port.
    ///
    /// It's must be called after [`bind`](Self::bind) and before
    /// [`accept`](Self::accept).
    pub fn listen(&self) -> AxResult {
        self.update_state(STATE_CLOSED, STATE_LISTENING, || {
            let bound_endpoint = self.bound_endpoint()?;
            unsafe {
                (*self.local_addr.get()).port = bound_endpoint.port;
            }
            LISTEN_TABLE.listen(bound_endpoint)?;
            debug!("TCP socket listening on {}", bound_endpoint);
            Ok(())
        })
        .unwrap_or(Ok(())) // ignore simultaneous `listen`s.
    }

    /// Accepts a new connection.
    ///
    /// This function will block the calling thread until a new TCP connection
    /// is established. When established, a new [`TcpSocket`] is returned.
    ///
    /// It's must be called after [`bind`](Self::bind) and [`listen`](Self::listen).
    pub fn accept(&self) -> AxResult<TcpSocket> {
        if !self.is_listening() {
            return ax_err!(InvalidInput, "socket accept() failed: not listen");
        }

        debug!("[TCP_ACCEPT] blocking accept on port {}", unsafe { self.local_addr.get().read().port });
        let result = self.block_on(|| {
            self.accept_once()
        });
        match &result {
            Ok(sock) => {
                if let Ok(peer) = sock.peer_addr() {
                    debug!("[TCP_ACCEPT] accepted connection from {}", peer);
                }
            }
            Err(e) => debug!("[TCP_ACCEPT] accept failed: {:?}", e),
        }
        result
    }

    /// Tries to accept a connection once without sleeping.
    ///
    /// This is used by the syscall layer to add Linux-specific `EINTR`
    /// handling around blocking `accept()`.
    pub fn accept_once(&self) -> AxResult<TcpSocket> {
        if !self.is_listening() {
            return ax_err!(InvalidInput, "socket accept() failed: not listen");
        }

        // 中文注释：先主动 poll 一次网卡，把已到达的新连接推进到监听队列，
        // 然后只检查一次队列状态；是否继续等待由上层决定。
        SOCKET_SET.poll_interfaces();

        // SAFETY: `self.local_addr` should be initialized after `bind()`.
        let local_port = unsafe { self.local_addr.get().read().port };
        match LISTEN_TABLE.accept(local_port) {
            Ok((handle, (local_addr, peer_addr))) => {
                debug!("[TCP_ACCEPT_ONCE] accepted new connection {} on port {}", peer_addr, local_port);
                Ok(TcpSocket::new_connected(handle, local_addr, peer_addr))
            }
            Err(AxError::WouldBlock) => {
                debug!("[TCP_ACCEPT_ONCE] no pending connections on port {}", local_port);
                Err(AxError::WouldBlock)
            }
            Err(e) => {
                debug!("[TCP_ACCEPT_ONCE] error on port {}: {:?}", local_port, e);
                Err(e)
            }
        }
    }

    /// Close the connection.
    pub fn shutdown(&self) -> AxResult {
        // stream
        self.update_state(STATE_CONNECTED, STATE_CLOSED, || {
            // SAFETY: `self.handle` should be initialized in a connected socket, and
            // no other threads can read or write it.
            let handle = unsafe { self.handle.get().read().unwrap() };
            debug!("[TCP_SHUTDOWN] handle={} closing stream", handle);
            SOCKET_SET.with_socket_mut::<tcp::Socket, _, _>(handle, |socket| {
                debug!("TCP socket {}: shutting down", handle);
                socket.close();
            });
            self.write_shutdown.store(true, Ordering::Release);
            unsafe { self.local_addr.get().write(UNSPECIFIED_ENDPOINT) }; // clear bound address
            SOCKET_SET.poll_interfaces();
            Ok(())
        })
        .unwrap_or(Ok(()))?;

        // listener
        self.update_state(STATE_LISTENING, STATE_CLOSED, || {
            // SAFETY: `self.local_addr` should be initialized in a listening socket,
            // and no other threads can read or write it.
            let local_port = unsafe { self.local_addr.get().read().port };
            debug!("[TCP_SHUTDOWN] closing listener on port {}", local_port);
            unsafe { self.local_addr.get().write(UNSPECIFIED_ENDPOINT) }; // clear bound address
            LISTEN_TABLE.unlisten(local_port);
            SOCKET_SET.poll_interfaces();
            Ok(())
        })
        .unwrap_or(Ok(()))?;

        // ignore for other states
        Ok(())
    }

    /// Close the transmit half of the tcp socket.
    /// It will call `close()` on smoltcp::socket::tcp::Socket. It should send FIN to remote half.
    ///
    /// This function is for shutdown(fd, SHUT_WR) syscall.
    ///
    /// It won't change TCP state.
    /// It won't affect unconnected sockets (listener).
    pub fn close(&self) {
        let handle = match unsafe { self.handle.get().read() } {
            Some(h) => h,
            None => return,
        };
        // 中文注释：`shutdown(fd, SHUT_WR)` 走这里，只关闭本端发送半部；
        // 额外记一个标志，供上层把后续 `send()` 翻译成 Linux 期望的 `EPIPE`。
        self.write_shutdown.store(true, Ordering::Release);
        SOCKET_SET.with_socket_mut::<tcp::Socket, _, _>(handle, |socket| socket.close());
        SOCKET_SET.poll_interfaces();
    }

    /// Receives data from the socket, stores it in the given buffer.
    pub fn recv(&self, buf: &mut [u8]) -> AxResult<usize> {
        if self.is_connecting() {
            return Err(AxError::WouldBlock);
        } else if !self.is_connected() {
            return ax_err!(NotConnected, "socket recv() failed");
        }

        // SAFETY: `self.handle` should be initialized in a connected socket.
        let handle = unsafe { self.handle.get().read().unwrap() };
        trace_tcp_io(format_args!("recv-enter handle={} want={}", handle, buf.len()));
        debug!("[TCP_RECV] handle={} buf_len={} entering recv", handle, buf.len());
        let result = self.block_on(|| {
            SOCKET_SET.with_socket_mut::<tcp::Socket, _, _>(handle, |socket| {
                if socket.recv_queue() > 0 {
                    // data available
                    // TODO: use socket.recv(|buf| {...})
                    let len = socket
                        .recv_slice(buf)
                        .map_err(|_| ax_err_type!(BadState, "socket recv() failed"))?;
                    Ok(len)
                } else if !socket.may_recv() {
                    // 中文注释：对端已经正常关闭发送方向时，Linux 更接近返回 EOF(0)，
                    // 不能因为 smoltcp 此时 `is_active()==false` 就误报 `ECONNREFUSED`。
                    Ok(0)
                } else if !socket.is_active() {
                    // not open
                    ax_err!(ConnectionRefused, "socket recv() failed")
                } else {
                    // no more data
                    Err(AxError::WouldBlock)
                }
            })
        });
        match &result {
            Ok(0) => debug!("[TCP_RECV] handle={} EOF (peer closed)", handle),
            Ok(n) => debug!("[TCP_RECV] handle={} read {} bytes", handle, n),
            Err(AxError::WouldBlock) => {} // block_on already logs
            Err(e) => debug!("[TCP_RECV] handle={} error: {:?}", handle, e),
        }
        trace_tcp_io(format_args!("recv-exit handle={} result={:?}", handle, result));
        result
    }
    /// Receives data from the socket, stores it in the given buffer.
    ///
    /// It will return [`Err(Timeout)`](AxError::Timeout) if expired.
    pub fn recv_timeout(&self, buf: &mut [u8], ticks: u64) -> AxResult<usize> {
        if self.is_connecting() {
            return Err(AxError::WouldBlock);
        } else if !self.is_connected() {
            return ax_err!(NotConnected, "socket recv() failed");
        }

        let deadline = wall_time() + Duration::from_nanos(ticks_to_nanos(ticks));

        // SAFETY: `self.handle` should be initialized in a connected socket.
        let handle = unsafe { self.handle.get().read().unwrap() };
        if self.is_nonblocking() {
            SOCKET_SET.with_socket_mut::<tcp::Socket, _, _>(handle, |socket| {
                if socket.recv_queue() > 0 {
                    let len = socket
                        .recv_slice(buf)
                        .map_err(|_| ax_err_type!(BadState, "socket recv() failed"))?;
                    Ok(len)
                } else if !socket.may_recv() {
                    Ok(0)
                } else if !socket.is_active() {
                    ax_err!(ConnectionRefused, "socket recv() failed")
                } else {
                    Err(AxError::WouldBlock)
                }
            })
        } else {
            loop {
                SOCKET_SET.poll_interfaces();
                let result = SOCKET_SET.with_socket_mut::<tcp::Socket, _, _>(handle, |socket| {
                    if socket.recv_queue() > 0 {
                        let len = socket
                            .recv_slice(buf)
                            .map_err(|_| ax_err_type!(BadState, "socket recv() failed"))?;
                        Ok(len)
                    } else if !socket.may_recv() {
                        Ok(0)
                    } else if !socket.is_active() {
                        ax_err!(ConnectionRefused, "socket recv() failed")
                    } else if wall_time() >= deadline {
                        // 中文注释：这里要在"当前无数据"分支直接检查截止时间，
                        // 否则阻塞接收会一直循环 `WouldBlock`，永远不会超时。
                        Err(AxError::Unsupported)
                    } else {
                        Err(AxError::WouldBlock)
                    }
                });
                match result {
                    Ok(value) => return Ok(value),
                    Err(AxError::WouldBlock) => axtask::yield_now(),
                    Err(e) => return Err(e),
                }
            }
        }
    }

    /// Transmits data in the given buffer.
    pub fn send(&self, buf: &[u8]) -> AxResult<usize> {
        if self.is_connecting() {
            return Err(AxError::WouldBlock);
        } else if !self.is_connected() {
            return ax_err!(NotConnected, "socket send() failed");
        }

        // SAFETY: `self.handle` should be initialized in a connected socket.
        let handle = unsafe { self.handle.get().read().unwrap() };
        trace_tcp_io(format_args!("send-enter handle={} len={}", handle, buf.len()));
        debug!("[TCP_SEND] handle={} buf_len={} entering send", handle, buf.len());
        let result = self.block_on(|| {
            SOCKET_SET.with_socket_mut::<tcp::Socket, _, _>(handle, |socket| {
                if !socket.is_active() || !socket.may_send() {
                    // closed by remote
                    ax_err!(ConnectionReset, "socket send() failed")
                } else if socket.can_send() {
                    // connected, and the tx buffer is not full
                    // TODO: use socket.send(|buf| {...})
                    let len = socket
                        .send_slice(buf)
                        .map_err(|_| ax_err_type!(BadState, "socket send() failed"))?;
                    Ok(len)
                } else {
                    // tx buffer is full
                    Err(AxError::WouldBlock)
                }
            })
        });
        // 关键修复：send_slice 只把数据拷到 smoltcp tx buffer，必须再 poll
        // 一次才能通过 loopback 交付到对端 rx buffer。否则数据留在本地 tx buffer
        // 里，对端 recv() 永远看不到，双边都在 block_on 里 spin。
        if result.is_ok() {
            SOCKET_SET.poll_interfaces();
            let len = *result.as_ref().unwrap();
            debug!("[TCP_SEND] handle={} sent {} bytes (polled loopback)", handle, len);
        }
        trace_tcp_io(format_args!("send-exit handle={} result={:?}", handle, result));
        result
    }

    /// Whether the socket is readable or writable.
    pub fn poll(&self) -> AxResult<PollState> {
        match self.get_state() {
            STATE_CONNECTING => self.poll_connect(),
            STATE_CONNECTED => self.poll_stream(),
            STATE_LISTENING => self.poll_listener(),
            _ => Ok(PollState {
                readable: false,
                writable: false,
            }),
        }
    }

    /// To set the nagle algorithm enabled or not.
    pub fn set_nagle_enabled(&self, enabled: bool) -> AxResult {
        let handle = unsafe { self.handle.get().read() };

        let Some(handle) = handle else {
            return Err(AxError::NotConnected);
        };

        SOCKET_SET.with_socket_mut::<tcp::Socket, _, _>(handle, |socket| {
            socket.set_nagle_enabled(enabled)
        });

        Ok(())
    }

    /// To get the nagle algorithm enabled or not.
    pub fn nagle_enabled(&self) -> bool {
        let handle = unsafe { self.handle.get().read() };

        match handle {
            Some(handle) => {
                SOCKET_SET.with_socket::<tcp::Socket, _, _>(handle, |socket| socket.nagle_enabled())
            }
            // Nagle algorithm will be enabled by default once the socket is created
            None => true,
        }
    }

    /// To get the socket and call the given function.
    ///
    /// If the socket is not connected, it will return None.
    ///
    /// Or it will return the result of the given function.
    pub fn with_socket<R>(&self, f: impl FnOnce(Option<&tcp::Socket>) -> R) -> R {
        let handle = unsafe { self.handle.get().read() };

        match handle {
            Some(handle) => {
                SOCKET_SET.with_socket::<tcp::Socket, _, _>(handle, |socket| f(Some(socket)))
            }
            None => f(None),
        }
    }

    /// To get the mutable socket and call the given function.
    ///
    /// If the socket is not connected, it will return None.
    ///
    /// Or it will return the result of the given function.
    pub fn with_socket_mut<R>(&self, f: impl FnOnce(Option<&mut tcp::Socket>) -> R) -> R {
        let handle = unsafe { self.handle.get().read() };

        match handle {
            Some(handle) => {
                SOCKET_SET.with_socket_mut::<tcp::Socket, _, _>(handle, |socket| f(Some(socket)))
            }
            None => f(None),
        }
    }
}

/// Private methods
impl TcpSocket {
    #[inline]
    fn get_state(&self) -> u8 {
        self.state.load(Ordering::Acquire)
    }

    #[inline]
    fn set_state(&self, state: u8) {
        self.state.store(state, Ordering::Release);
    }

    /// Update the state of the socket atomically.
    ///
    /// If the current state is `expect`, it first changes the state to `STATE_BUSY`,
    /// then calls the given function. If the function returns `Ok`, it changes the
    /// state to `new`, otherwise it changes the state back to `expect`.
    ///
    /// It returns `Ok` if the current state is `expect`, otherwise it returns
    /// the current state in `Err`.
    fn update_state<F, T>(&self, expect: u8, new: u8, f: F) -> Result<AxResult<T>, u8>
    where
        F: FnOnce() -> AxResult<T>,
    {
        match self
            .state
            .compare_exchange(expect, STATE_BUSY, Ordering::Acquire, Ordering::Acquire)
        {
            Ok(_) => {
                let res = f();
                if res.is_ok() {
                    self.set_state(new);
                } else {
                    self.set_state(expect);
                }
                Ok(res)
            }
            Err(old) => Err(old),
        }
    }

    #[inline]
    fn is_connecting(&self) -> bool {
        self.get_state() == STATE_CONNECTING
    }

    #[inline]
    /// Whether the socket is connected.
    pub fn is_connected(&self) -> bool {
        self.get_state() == STATE_CONNECTED
    }

    #[inline]
    /// Whether the socket is closed.
    pub fn is_closed(&self) -> bool {
        self.get_state() == STATE_CLOSED
    }

    #[inline]
    fn is_listening(&self) -> bool {
        self.get_state() == STATE_LISTENING
    }

    fn bound_endpoint(&self) -> AxResult<IpListenEndpoint> {
        // SAFETY: no other threads can read or write `self.local_addr`.
        let local_addr = unsafe { self.local_addr.get().read() };
        let port = if local_addr.port != 0 {
            local_addr.port
        } else {
            get_ephemeral_port()?
        };
        assert_ne!(port, 0);
        let addr = if !is_unspecified(local_addr.addr) {
            Some(local_addr.addr)
        } else {
            None
        };
        Ok(IpListenEndpoint { addr, port })
    }

    fn poll_connect(&self) -> AxResult<PollState> {
        // SAFETY: `self.handle` should be initialized above.
        let handle = unsafe { self.handle.get().read().unwrap() };
        let writable =
            SOCKET_SET.with_socket::<tcp::Socket, _, _>(handle, |socket| match socket.state() {
                State::SynSent | State::SynReceived => {
                    debug!("[TCP_POLL_CONNECT] handle={} state={:?} waiting for handshake", handle, socket.state());
                    false // wait for handshake
                }
                State::Established
                | State::FinWait1
                | State::FinWait2
                | State::CloseWait
                | State::Closing
                | State::LastAck
                | State::TimeWait => {
                    // 中文注释：Linux 上 `connect()` 一旦三次握手已经完成，
                    // 即使服务端马上 `accept()+close()`，客户端也应该先返回成功，
                    // 后续再通过读到 EOF/错误感知连接被关闭，而不是直接报 `ECONNREFUSED`。
                    self.set_state(STATE_CONNECTED);
                    debug!("[TCP_POLL_CONNECT] handle={} state={:?} connected to {}",
                        handle, socket.state(),
                        socket.remote_endpoint().unwrap(),
                    );
                    true
                }
                State::Closed | State::Listen => {
                    debug!("[TCP_POLL_CONNECT] handle={} state={:?} connection failed", handle, socket.state());
                    unsafe {
                        self.local_addr.get().write(UNSPECIFIED_ENDPOINT);
                        self.peer_addr.get().write(UNSPECIFIED_ENDPOINT);
                    }
                    self.set_state(STATE_CLOSED); // connection failed
                    true
                }
            });
        Ok(PollState {
            readable: false,
            writable,
        })
    }

    fn poll_stream(&self) -> AxResult<PollState> {
        // SAFETY: `self.handle` should be initialized in a connected socket.
        let handle = unsafe { self.handle.get().read().unwrap() };
        SOCKET_SET.with_socket::<tcp::Socket, _, _>(handle, |socket| {
            Ok(PollState {
                readable: !socket.may_recv() || socket.can_recv(),
                writable: !socket.may_send() || socket.can_send(),
            })
        })
    }

    fn poll_listener(&self) -> AxResult<PollState> {
        // SAFETY: `self.local_addr` should be initialized in a listening socket.
        let local_addr = unsafe { self.local_addr.get().read() };
        Ok(PollState {
            readable: LISTEN_TABLE.can_accept(local_addr.port)?,
            writable: false,
        })
    }

    /// Block the current thread until the given function completes or fails.
    ///
    /// If the socket is non-blocking, it calls the function once and returns
    /// immediately. Otherwise, it may call the function multiple times if it
    /// returns [`Err(WouldBlock)`](AxError::WouldBlock).
    fn block_on<F, T>(&self, mut f: F) -> AxResult<T>
    where
        F: FnMut() -> AxResult<T>,
    {
        if self.is_nonblocking() {
            f()
        } else {
            let mut iter: u64 = 0;
            loop {
                SOCKET_SET.poll_interfaces();
                match f() {
                    Ok(t) => {
                        if iter > 100 {
                            debug!("[TCP_BLOCK_ON] completed after {} iterations", iter);
                        }
                        return Ok(t);
                    }
                    Err(AxError::WouldBlock) => {
                        iter += 1;
                        if iter % 1000 == 0 {
                            debug!("[TCP_BLOCK_ON] still waiting after {} iterations, state={}", iter, self.get_state());
                        }
                        // 前 100 次纯 yield 保快速操作；之后 sleep 1ms
                        // 避免大量任务同时 spin 抢占 CPU 导致 server 无法调度
                        if iter <= 100 {
                            axtask::yield_now()
                        } else {
                            axtask::sleep(core::time::Duration::from_millis(1));
                        }
                    }
                    Err(e) => {
                        debug!("[TCP_BLOCK_ON] failed after {} iterations: {:?}", iter, e);
                        return Err(e);
                    }
                }
            }
        }
    }
}

impl Read for TcpSocket {
    fn read(&mut self, buf: &mut [u8]) -> AxResult<usize> {
        self.recv(buf)
    }
}

impl Write for TcpSocket {
    fn write(&mut self, buf: &[u8]) -> AxResult<usize> {
        self.send(buf)
    }

    fn flush(&mut self) -> AxResult {
        Err(AxError::Unsupported)
    }
}

impl Drop for TcpSocket {
    fn drop(&mut self) {
        self.shutdown().ok();
        // Safe because we have mut reference to `self`.
        if let Some(handle) = unsafe { self.handle.get().read() } {
            SOCKET_SET.remove(handle);
        }
    }
}

fn get_ephemeral_port() -> AxResult<u16> {
    const PORT_START: u16 = 0xc000;
    const PORT_END: u16 = 0xffff;
    static CURR: Mutex<u16> = Mutex::new(PORT_START);

    let mut curr = CURR.lock();
    let mut tries = 0;
    while tries <= PORT_END - PORT_START {
        let port = *curr;
        if *curr == PORT_END {
            *curr = PORT_START;
        } else {
            *curr += 1;
        }
        // 中文注释：临时 TCP 端口除了避开监听表，还要避开当前 socket 集里
        // 已经占住的本地端口；否则 client/server 同机回环压测时，端口池回绕后
        // 会把新的连接撞到仍存活的 TCP socket 上，表现成随机连不上。
        if LISTEN_TABLE.can_listen(port)
            && SOCKET_SET
                .bind_check(true, UNSPECIFIED_ENDPOINT.addr, port)
                .is_ok()
        {
            return Ok(port);
        }
        tries += 1;
    }
    ax_err!(AddrInUse, "no avaliable ports!")
}
