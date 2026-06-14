use core::{
    any::Any,
    sync::atomic::{AtomicBool, AtomicUsize, Ordering},
    time::Duration,
};

use alloc::{sync::Arc, vec, vec::Vec};
use axerrno::{LinuxError, LinuxResult};
use axio::PollState;
use axsync::Mutex;
use linux_raw_sys::general::{PIPE_BUF, SI_KERNEL, S_IFIFO};
use axsignal::{SignalInfo, Signo};
use axtask::{WaitQueue, current};
use memory_addr::PAGE_SIZE_4K;
use starry_core::task::StarryTaskExt;

use crate::signal::have_signals;

use super::{FileLike, Kstat};

#[derive(Copy, Clone, PartialEq)]
enum RingBufferStatus {
    Full,
    Empty,
    Normal,
}

const PIPE_BUF_MIN: usize = 4096;
const PIPE_BUF_MAX: usize = 65536; // 64 KiB (must be >= PIPE_MAX to prevent pipe-to-pipe splice deadlock)
/// 中文注释：将 pipe 等待切片从 100ms 降到 10ms，确保 hackbench 等密集
/// pipe 场景下线程能及时响应 SIGINT/SIGKILL，避免 kill 命令长时间阻塞。
const PIPE_WAIT_SLICE: Duration = Duration::from_millis(10);

struct PipeRingBuffer {
    arr: Vec<u8>,
    head: usize,
    tail: usize,
    status: RingBufferStatus,
}

impl PipeRingBuffer {
    fn new() -> Self {
        Self {
            arr: vec![0; PIPE_BUF_MIN],
            head: 0,
            tail: 0,
            status: RingBufferStatus::Empty,
        }
    }

    /// 中文注释：默认只给 pipe 分配 1 页缓冲；真正写入较多数据时，再按 2 倍扩到
    /// 当前逻辑容量上限。扩容时把环形队列中的有效数据重排成连续布局，避免 head/tail
    /// 在底层数组长度变化后失效。
    fn ensure_storage(&mut self, required: usize, max_capacity: usize) {
        let required = required.min(max_capacity);
        if required <= self.arr.len() {
            return;
        }

        let old_len = self.arr.len();
        let used = self.available_read();
        let mut new_len = old_len.max(PIPE_BUF_MIN);
        while new_len < required {
            new_len = (new_len.saturating_mul(2)).min(max_capacity);
            if new_len == old_len {
                break;
            }
        }
        if new_len <= old_len {
            return;
        }

        let mut new_arr = vec![0; new_len];
        if used > 0 {
            if self.head < self.tail {
                new_arr[..used].copy_from_slice(&self.arr[self.head..self.tail]);
            } else {
                let first_part = old_len - self.head;
                new_arr[..first_part].copy_from_slice(&self.arr[self.head..]);
                new_arr[first_part..used].copy_from_slice(&self.arr[..self.tail]);
            }
        }

        self.arr = new_arr;
        self.head = 0;
        self.tail = if used == new_len { 0 } else { used };
        self.status = if used == 0 {
            RingBufferStatus::Empty
        } else if used == new_len {
            RingBufferStatus::Full
        } else {
            RingBufferStatus::Normal
        };
    }

    fn write_byte(&mut self, byte: u8) {
        self.status = RingBufferStatus::Normal;
        self.arr[self.tail] = byte;
        self.tail = (self.tail + 1) % self.arr.len();
        if self.tail == self.head {
            self.status = RingBufferStatus::Full;
        }
    }

    fn read_byte(&mut self) -> u8 {
        self.status = RingBufferStatus::Normal;
        let c = self.arr[self.head];
        self.head = (self.head + 1) % self.arr.len();
        if self.head == self.tail {
            self.status = RingBufferStatus::Empty;
        }
        c
    }

    /// Get the length of remaining data in the buffer
    fn available_read(&self) -> usize {
        if matches!(self.status, RingBufferStatus::Empty) {
            0
        } else if self.tail > self.head {
            self.tail - self.head
        } else {
            self.tail + self.arr.len() - self.head
        }
    }

    /// Get the length of remaining space in the buffer
    fn available_write(&self, capacity: usize) -> usize {
        capacity.saturating_sub(self.available_read())
    }
}

pub struct Pipe {
    readable: bool,
    nonblocking: AtomicBool,
    buffer: Arc<Mutex<PipeRingBuffer>>,
    capacity: Arc<AtomicUsize>,
    wait_queue: Arc<WaitQueue>,
}

impl Pipe {
    pub fn new() -> (Pipe, Pipe) {
        let buffer = Arc::new(Mutex::new(PipeRingBuffer::new()));
        let capacity = Arc::new(AtomicUsize::new(PIPE_BUF_MAX));
        let wait_queue = Arc::new(WaitQueue::new());
        let read_end = Pipe {
            readable: true,
            nonblocking: AtomicBool::new(false),
            buffer: buffer.clone(),
            capacity: capacity.clone(),
            wait_queue: wait_queue.clone(),
        };
        let write_end = Pipe {
            readable: false,
            nonblocking: AtomicBool::new(false),
            buffer,
            capacity,
            wait_queue,
        };
        (read_end, write_end)
    }

    pub const fn readable(&self) -> bool {
        self.readable
    }

    pub const fn writable(&self) -> bool {
        !self.readable
    }

    pub fn closed(&self) -> bool {
        Arc::strong_count(&self.buffer) == 1
    }

    pub fn capacity(&self) -> usize {
        self.capacity.load(Ordering::Relaxed)
    }

    pub fn available_read_len(&self) -> usize {
        self.buffer.lock().available_read()
    }

    pub fn available_write_len(&self) -> usize {
        let ring_buffer = self.buffer.lock();
        ring_buffer.available_write(self.capacity())
    }

    fn has_readable_data(&self) -> bool {
        self.buffer
            .try_lock()
            .is_some_and(|ring_buffer| ring_buffer.available_read() > 0)
    }

    fn has_writable_room(&self, remaining: usize, atomic_write: bool) -> bool {
        self.buffer.try_lock().is_some_and(|ring_buffer| {
            let available = ring_buffer.available_write(self.capacity());
            if atomic_write {
                available >= remaining
            } else {
                available > 0
            }
        })
    }

    pub fn set_capacity(&self, size: usize) -> LinuxResult<usize> {
        if size > i32::MAX as usize {
            return Err(LinuxError::EINVAL);
        }

        let used = self.available_read_len();
        let size = size.max(PAGE_SIZE_4K);
        let new_capacity = size.div_ceil(PAGE_SIZE_4K) * PAGE_SIZE_4K;

        if new_capacity < used {
            return Err(LinuxError::EBUSY);
        }
        if new_capacity > PIPE_BUF_MAX {
            return Err(LinuxError::EPERM);
        }

        self.capacity.store(new_capacity, Ordering::Relaxed);
        self.wait_queue.notify_all(false);
        Ok(new_capacity)
    }

    /// Write as much as possible to the pipe buffer without blocking.
    /// Returns the number of bytes written.
    pub fn write_available(&self, buf: &[u8]) -> usize {
        let mut ring_buffer = self.buffer.lock();
        let avail = ring_buffer.available_write(self.capacity()).min(buf.len());
        let target_used = ring_buffer.available_read() + avail;
        ring_buffer.ensure_storage(target_used, self.capacity());
        for i in 0..avail {
            ring_buffer.write_byte(buf[i]);
        }
        if avail > 0 {
            self.wait_queue.notify_all(false);
        }
        avail
    }

    fn write_broken_pipe(&self) -> LinuxResult<usize> {
        let curr = current();
        // 中文注释：向已无读端的 pipe 写数据时，需要同时触发 `SIGPIPE`
        // 并让本次写调用以 `EPIPE` 失败。
        StarryTaskExt::of(&curr)
            .thread_data()
            .signal
            .send_signal(SignalInfo::new(Signo::SIGPIPE, SI_KERNEL as _));
        Err(LinuxError::EPIPE)
    }
}

impl FileLike for Pipe {
    fn read(&self, buf: &mut [u8]) -> LinuxResult<usize> {
        if !self.readable() {
            return Err(LinuxError::EBADF);
        }
        if buf.is_empty() {
            return Ok(0);
        }

        loop {
            let mut ring_buffer = self.buffer.lock();
            let read_size = ring_buffer.available_read().min(buf.len());
            if read_size == 0 {
                if self.closed() {
                    return Ok(0);
                }
                if self.is_nonblocking() {
                    return Err(LinuxError::EAGAIN);
                }
                drop(ring_buffer);
                // Data not ready, wait for write end
                if have_signals() {
                    return Err(LinuxError::EINTR);
                }
                self.wait_queue.wait_timeout_until(PIPE_WAIT_SLICE, || {
                    // 中文注释：条件闭包运行时已经持有 wait queue 的内部 guard，
                    // 这里只能做 `try_lock()` 探测，不能再阻塞拿 pipe buffer 锁。
                    // `have_signals()` 让阻塞线程在收到信号时立即退出等待，
                    // 避免 kill 在 hackbench 等密集 pipe 场景下长时间挂起。
                    self.closed() || self.has_readable_data() || have_signals()
                });
                continue;
            }
            for c in buf.iter_mut().take(read_size) {
                *c = ring_buffer.read_byte();
            }
            drop(ring_buffer);
            self.wait_queue.notify_all(false);
            return Ok(read_size);
        }
    }

    fn write(&self, buf: &[u8]) -> LinuxResult<usize> {
        if !self.writable() {
            return Err(LinuxError::EBADF);
        }
        if self.closed() {
            return self.write_broken_pipe();
        }
        if buf.is_empty() {
            return Ok(0);
        }

        let mut write_size = 0usize;
        let total_len = buf.len();
        let atomic_write = total_len <= PIPE_BUF as usize;
        loop {
            let mut ring_buffer = self.buffer.lock();
            let remaining = total_len - write_size;
            let loop_write = ring_buffer.available_write(self.capacity());
            let need_atomic_wait = write_size == 0 && atomic_write && loop_write < remaining;
            if loop_write == 0 || need_atomic_wait {
                if self.closed() {
                    return if write_size == 0 {
                        self.write_broken_pipe()
                    } else {
                        Ok(write_size)
                    };
                }
                if self.is_nonblocking() {
                    // 中文注释：非阻塞 pipe 在当前没有足够空间时不能睡眠。
                    // 对 `<= PIPE_BUF` 的写入，还要保证“要么整块写入，要么直接 EAGAIN”。
                    return if write_size == 0 {
                        Err(LinuxError::EAGAIN)
                    } else {
                        Ok(write_size)
                    };
                }
                drop(ring_buffer);
                // Buffer is full, wait for read end to consume
                if have_signals() {
                    return Err(LinuxError::EINTR);
                }
                self.wait_queue.wait_timeout_until(PIPE_WAIT_SLICE, || {
                    self.closed()
                        || self.has_writable_room(remaining, atomic_write)
                        || have_signals()
                });
                continue;
            }
            let chunk_write = loop_write.min(remaining);
            let target_used = ring_buffer.available_read() + chunk_write;
            ring_buffer.ensure_storage(target_used, self.capacity());
            for _ in 0..chunk_write {
                ring_buffer.write_byte(buf[write_size]);
                write_size += 1;
            }
            drop(ring_buffer);
            self.wait_queue.notify_all(false);

            // 中文注释：如果这轮刚好把用户缓冲区写完，即使 pipe 也刚好写满，
            // 也应该立刻返回，不能再进入下一轮等待可写空间。
            if write_size == total_len {
                return Ok(write_size);
            }

            if self.is_nonblocking() {
                return Ok(write_size);
            }
        }
    }

    fn stat(&self) -> LinuxResult<Kstat> {
        Ok(Kstat {
            mode: S_IFIFO | 0o600u32, // rw-------
            ..Default::default()
        })
    }

    fn into_any(self: Arc<Self>) -> Arc<dyn Any + Send + Sync> {
        self
    }

    fn poll(&self) -> LinuxResult<PollState> {
        let buf = self.buffer.lock();

        match self.readable {
            true => {
                if buf.available_read() == 0 && self.closed() {
                    return Err(LinuxError::EPIPE);
                }
                Ok(PollState {
                    readable: buf.available_read() > 0,
                    writable: false,
                })
            }
            false => Ok(PollState {
                readable: false,
                writable: buf.available_write(self.capacity()) > 0,
            }),
        }
    }

    fn is_nonblocking(&self) -> bool {
        self.nonblocking.load(Ordering::Relaxed)
    }

    fn set_nonblocking(&self, nonblocking: bool) -> LinuxResult {
        self.nonblocking.store(nonblocking, Ordering::Relaxed);
        Ok(())
    }
}
