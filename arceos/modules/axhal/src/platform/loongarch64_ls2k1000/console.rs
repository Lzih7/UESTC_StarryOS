//! NS16550A UART console for Loongson 2K1000LA.
//!
//! UART0 is at 0x1FE2_0000 with a 125 MHz clock.
//! The ns16550a crate handles all register-level access.

use kspin::SpinNoIrq;
use lazyinit::LazyInit;
use memory_addr::PhysAddr;
use ns16550a::Uart;
use core::sync::atomic::{AtomicUsize, Ordering};

const UART_BASE: PhysAddr = pa!(axconfig::devices::UART_PADDR);

static UART: LazyInit<SpinNoIrq<Uart>> = LazyInit::new();
static TX_TIMEOUTS: AtomicUsize = AtomicUsize::new(0);

// A broken/stale UART status bit must never stop kernel initialization.  At
// 800 MHz this is deliberately much longer than one character time at 115200
// baud, while still being finite during early boot.
const TX_POLL_LIMIT: usize = 1_000_000;

/// Writes bytes to the console from input u8 slice.
pub fn write_bytes(bytes: &[u8]) {
    for &c in bytes {
        let uart = UART.lock();
        match c {
            b'\n' => {
                put_blocking(&uart, b'\r');
                put_blocking(&uart, b'\n');
            }
            c => {
                put_blocking(&uart, c);
            }
        }
    }
}

#[inline]
fn put_blocking(uart: &Uart, byte: u8) {
    for _ in 0..TX_POLL_LIMIT {
        if uart.put(byte).is_some() {
            return;
        }
        core::hint::spin_loop();
    }
    TX_TIMEOUTS.fetch_add(1, Ordering::Relaxed);
    // Best effort after a status timeout. U-Boot has already configured UART0;
    // forcing THR is preferable to deadlocking the whole kernel on diagnostics.
    unsafe {
        core::ptr::write_volatile(0x8000_0000_1fe2_0000 as *mut u8, byte);
    }
}

/// Number of console bytes dropped because UART TX never became ready.
pub fn tx_timeout_count() -> usize {
    TX_TIMEOUTS.load(Ordering::Relaxed)
}

/// Reads bytes from the console into the given mutable slice.
/// Returns the number of bytes read.
pub fn read_bytes(bytes: &mut [u8]) -> usize {
    for (i, byte) in bytes.iter_mut().enumerate() {
        match UART.lock().get() {
            Some(c) => *byte = c,
            None => return i,
        }
    }
    bytes.len()
}

/// Early stage initialization for ns16550a
pub(super) fn init_early() {
    // Device registers must use the uncached DMW0 alias. The generic
    // phys_to_virt() returns the cached DMW1 alias used for normal RAM; polling
    // the UART LSR through it can retain a stale value and hang console output.
    const UNCACHED_DMW: usize = 0x8000_0000_0000_0000;
    let uart_vaddr = UNCACHED_DMW | UART_BASE.as_usize();
    UART.init_once(SpinNoIrq::new(Uart::new(uart_vaddr)));
}
