use core::sync::atomic::{AtomicU64, Ordering};

use alloc::sync::Arc;
use axerrno::{LinuxError, LinuxResult};
use axio::PollState;

use super::{FileLike, Kstat};
use crate::signal::have_signals;

pub struct EventFd {
    counter: AtomicU64,
    semaphore: bool,
    nonblocking: bool,
}

impl EventFd {
    pub fn new(initval: u32, semaphore: bool, nonblocking: bool) -> Self {
        Self {
            counter: AtomicU64::new(initval as u64),
            semaphore,
            nonblocking,
        }
    }
}

impl FileLike for EventFd {
    fn read(&self, buf: &mut [u8]) -> LinuxResult<usize> {
        if buf.len() < size_of::<u64>() {
            return Err(LinuxError::EINVAL);
        }
        loop {
            let value = self.counter.load(Ordering::Acquire);
            if value == 0 {
                if self.nonblocking {
                    return Err(LinuxError::EAGAIN);
                }
                if have_signals() {
                    return Err(LinuxError::EINTR);
                }
                axtask::yield_now();
                continue;
            }
            let result = if self.semaphore { 1 } else { value };
            let next = if self.semaphore { value - 1 } else { 0 };
            if self
                .counter
                .compare_exchange_weak(value, next, Ordering::AcqRel, Ordering::Acquire)
                .is_ok()
            {
                buf[..8].copy_from_slice(&result.to_ne_bytes());
                return Ok(8);
            }
        }
    }

    fn write(&self, buf: &[u8]) -> LinuxResult<usize> {
        if buf.len() < size_of::<u64>() {
            return Err(LinuxError::EINVAL);
        }
        let value = u64::from_ne_bytes(buf[..8].try_into().unwrap());
        if value == u64::MAX {
            return Err(LinuxError::EINVAL);
        }
        loop {
            let current = self.counter.load(Ordering::Acquire);
            let Some(next) = current.checked_add(value).filter(|v| *v < u64::MAX) else {
                if self.nonblocking {
                    return Err(LinuxError::EAGAIN);
                }
                if have_signals() {
                    return Err(LinuxError::EINTR);
                }
                axtask::yield_now();
                continue;
            };
            if self
                .counter
                .compare_exchange_weak(current, next, Ordering::AcqRel, Ordering::Acquire)
                .is_ok()
            {
                return Ok(8);
            }
        }
    }

    fn stat(&self) -> LinuxResult<Kstat> {
        Ok(Kstat {
            mode: 0o600,
            ..Default::default()
        })
    }

    fn into_any(self: Arc<Self>) -> Arc<dyn core::any::Any + Send + Sync> {
        self
    }

    fn poll(&self) -> LinuxResult<PollState> {
        let value = self.counter.load(Ordering::Acquire);
        Ok(PollState {
            readable: value != 0,
            writable: value < u64::MAX - 1,
        })
    }

    fn is_nonblocking(&self) -> bool {
        self.nonblocking
    }
}
