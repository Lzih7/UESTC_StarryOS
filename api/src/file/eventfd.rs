use core::any::Any;
use core::sync::atomic::{AtomicBool, Ordering};
use alloc::sync::Arc;
use axerrno::{LinuxError, LinuxResult};
use axio::PollState;
use axsync::Mutex;

use super::{FileLike, Kstat};

/// Minimal eventfd: a 64-bit counter with read/write/poll support.
pub struct EventFd {
    counter: Mutex<u64>,
    nonblocking: AtomicBool,
    semaphore: bool,
}

impl EventFd {
    pub fn new(initval: u64, nonblocking: bool, semaphore: bool) -> Self {
        Self {
            counter: Mutex::new(initval),
            nonblocking: AtomicBool::new(nonblocking),
            semaphore,
        }
    }
}

impl FileLike for EventFd {
    fn read(&self, buf: &mut [u8]) -> LinuxResult<usize> {
        if buf.len() < 8 { return Err(LinuxError::EINVAL); }
        loop {
            let mut c = self.counter.lock();
            if *c > 0 {
                let val = if self.semaphore && *c > 1 { 1 } else { *c };
                *c = c.wrapping_sub(val);
                buf[..8].copy_from_slice(&val.to_ne_bytes());
                return Ok(8);
            }
            drop(c);
            if self.nonblocking.load(Ordering::Acquire) { return Err(LinuxError::EAGAIN); }
            axtask::yield_now();
        }
    }

    fn write(&self, buf: &[u8]) -> LinuxResult<usize> {
        if buf.len() < 8 { return Err(LinuxError::EINVAL); }
        let val = u64::from_ne_bytes(buf[..8].try_into().unwrap());
        if val == u64::MAX { return Err(LinuxError::EINVAL); }
        loop {
            let mut c = self.counter.lock();
            if u64::MAX - *c >= val {
                *c += val;
                return Ok(8);
            }
            drop(c);
            if self.nonblocking.load(Ordering::Acquire) { return Err(LinuxError::EAGAIN); }
            axtask::yield_now();
        }
    }

    fn stat(&self) -> LinuxResult<Kstat> { Ok(Kstat::default()) }
    fn into_any(self: Arc<Self>) -> Arc<dyn Any + Send + Sync> { self }
    fn poll(&self) -> LinuxResult<PollState> {
        let c = *self.counter.lock();
        Ok(PollState { readable: c > 0, writable: c < u64::MAX - 1 })
    }
    fn set_nonblocking(&self, nb: bool) -> LinuxResult {
        self.nonblocking.store(nb, Ordering::Release);
        Ok(())
    }
    fn is_nonblocking(&self) -> bool { self.nonblocking.load(Ordering::Acquire) }
}
