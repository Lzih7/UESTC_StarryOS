use alloc::{boxed::Box, collections::VecDeque};
use core::ops::DerefMut;

use axerrno::{AxError, AxResult, ax_err};
use axsync::Mutex;
use smoltcp::iface::{SocketHandle, SocketSet};
use smoltcp::socket::tcp::{self, State};
use smoltcp::wire::{IpAddress, IpEndpoint, IpListenEndpoint};

use super::{LISTEN_QUEUE_SIZE, SOCKET_SET, SocketSetWrapper};

const PORT_NUM: usize = 65536;

struct ListenTableEntry {
    listen_endpoint: IpListenEndpoint,
    syn_queue: VecDeque<SocketHandle>,
}

impl ListenTableEntry {
    pub fn new(listen_endpoint: IpListenEndpoint) -> Self {
        Self {
            listen_endpoint,
            syn_queue: VecDeque::with_capacity(LISTEN_QUEUE_SIZE),
        }
    }

    #[inline]
    fn can_accept(&self, dst: IpAddress) -> bool {
        match self.listen_endpoint.addr {
            Some(addr) => addr == dst,
            None => true,
        }
    }
}

impl Drop for ListenTableEntry {
    fn drop(&mut self) {
        for &handle in &self.syn_queue {
            SOCKET_SET.remove(handle);
        }
    }
}

pub struct ListenTable {
    tcp: Box<[Mutex<Option<Box<ListenTableEntry>>>]>,
}

impl ListenTable {
    pub fn new() -> Self {
        let tcp = unsafe {
            let mut buf = Box::new_uninit_slice(PORT_NUM);
            for i in 0..PORT_NUM {
                buf[i].write(Mutex::new(None));
            }
            buf.assume_init()
        };
        Self { tcp }
    }

    pub fn can_listen(&self, port: u16) -> bool {
        self.tcp[port as usize].lock().is_none()
    }

    pub fn listen(&self, listen_endpoint: IpListenEndpoint) -> AxResult {
        let port = listen_endpoint.port;
        assert_ne!(port, 0);
        let mut entry = self.tcp[port as usize].lock();
        if entry.is_none() {
            *entry = Some(Box::new(ListenTableEntry::new(listen_endpoint)));
            Ok(())
        } else {
            ax_err!(AddrInUse, "socket listen() failed")
        }
    }

    pub fn unlisten(&self, port: u16) {
        debug!("TCP socket unlisten on {}", port);
        // Dropping an entry removes its queued sockets.  Do that after
        // releasing the per-port lock, otherwise the order would be
        // LISTEN_TABLE -> SOCKET_SET, opposite to packet polling.
        let entry = self.tcp[port as usize].lock().take();
        drop(entry);
    }

    pub fn can_accept(&self, port: u16) -> AxResult<bool> {
        let handles = {
            let table = self.tcp[port as usize].lock();
            let entry = table
                .as_ref()
                .ok_or_else(|| AxError::InvalidInput)?;
            entry.syn_queue.iter().copied().collect::<VecDeque<_>>()
        };
        let has_connected = handles
            .iter()
            .any(|&handle| !matches!(get_state(handle), State::Listen | State::SynReceived));
        if !has_connected && !handles.is_empty() {
            debug!("[LISTEN_TABLE] port {}: {} entries in syn_queue but none connected yet", port, handles.len());
        }
        Ok(has_connected)
    }

    pub fn accept(&self, port: u16) -> AxResult<(SocketHandle, (IpEndpoint, IpEndpoint))> {
        loop {
            let (handles, queue_len) = {
                let table = self.tcp[port as usize].lock();
                let entry = table
                    .as_ref()
                    .ok_or_else(|| AxError::InvalidInput)?;
                (
                    entry.syn_queue.iter().copied().collect::<VecDeque<_>>(),
                    entry.syn_queue.len(),
                )
            };
            let Some(handle) = handles.into_iter().find(|&handle| is_connected(handle)) else {
                if queue_len > 0 {
                    debug!("[LISTEN_TABLE] port {}: {} entries in queue but none connected (all still SynReceived/Listen)", port, queue_len);
                } else {
                    debug!("[LISTEN_TABLE] port {}: syn_queue is empty, WouldBlock", port);
                }
                return Err(AxError::WouldBlock);
            };

            // Another accepting CPU may have selected the same handle while
            // the table lock was released for the socket-state query.
            let removed = {
                let mut table = self.tcp[port as usize].lock();
                let entry = table
                    .as_mut()
                    .ok_or_else(|| AxError::InvalidInput)?;
                entry
                    .syn_queue
                    .iter()
                    .position(|&queued| queued == handle)
                    .and_then(|idx| entry.syn_queue.swap_remove_front(idx))
            };
            if removed.is_none() {
                continue;
            }
            // If the connection is reset, return ConnectionReset error
            // Otherwise, return the handle and the address tuple
            if is_closed(handle) {
                debug!("[LISTEN_TABLE] port {}: connection {} was reset", port, handle);
                return ax_err!(ConnectionReset, "socket accept() failed: connection reset");
            } else {
                let addr_tuple = get_addr_tuple(handle);
                debug!("[LISTEN_TABLE] port {}: accepted handle={} local={} peer={} (queue_was={})",
                    port, handle, addr_tuple.0, addr_tuple.1, queue_len);
                return Ok((handle, addr_tuple));
            }
        }
    }

    pub fn incoming_tcp_packet(
        &self,
        _src: IpEndpoint,
        dst: IpEndpoint,
        sockets: &mut SocketSet<'_>,
    ) {
        let mut entry_guard = self.tcp[dst.port as usize].lock();
        let Some(entry) = entry_guard.deref_mut() else {
            return;
        };
        {
            if !entry.can_accept(dst.addr) {
                // not listening on this address
                return;
            }
            if entry.syn_queue.len() >= LISTEN_QUEUE_SIZE {
                // SYN queue is full, drop the packet
                return;
            }
            let mut socket = SocketSetWrapper::new_tcp_socket();
            if socket.listen(entry.listen_endpoint).is_ok() {
                let handle = sockets.add(socket);
                entry.syn_queue.push_back(handle);
            }
        }
    }
}

fn is_connected(handle: SocketHandle) -> bool {
    SOCKET_SET.with_socket::<tcp::Socket, _, _>(handle, |socket| {
        !matches!(socket.state(), State::Listen | State::SynReceived)
    })
}

fn is_closed(handle: SocketHandle) -> bool {
    SOCKET_SET
        .with_socket::<tcp::Socket, _, _>(handle, |socket| matches!(socket.state(), State::Closed))
}

fn get_addr_tuple(handle: SocketHandle) -> (IpEndpoint, IpEndpoint) {
    SOCKET_SET.with_socket::<tcp::Socket, _, _>(handle, |socket| {
        (
            socket.local_endpoint().unwrap(),
            socket.remote_endpoint().unwrap(),
        )
    })
}

fn get_state(handle: SocketHandle) -> State {
    SOCKET_SET.with_socket::<tcp::Socket, _, _>(handle, |socket| socket.state())
}
