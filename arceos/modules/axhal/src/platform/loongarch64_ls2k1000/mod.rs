//! Platform-specific operations for Loongson 2K1000LA (LoongArch64).
//!
//! Boots via PMON firmware. No SBI — all hardware is driven directly.
//! Key differences from QEMU loongarch64-virt:
//! - DDR at 0x0020_0000 (not 0x8000_0000)
//! - UART at 0x1FE2_0000 (NS16550A)
//! - PMC poweroff instead of GED
//! - PMON passes DTB in a1 (fw_arg1)

mod boot;

pub mod console;
#[cfg(feature = "irq")]
pub mod irq;
pub mod mem;
pub mod misc;
#[cfg(feature = "smp")]
pub mod mp;
pub mod time;

/// Initializes the platform devices for the primary CPU.
pub fn platform_init() {}

/// Initializes the platform devices for secondary CPUs.
#[cfg(feature = "smp")]
pub fn platform_init_secondary() {}

unsafe extern "C" {
    fn rust_main(cpu_id: usize, dtb: usize);
    #[cfg(feature = "smp")]
    fn rust_main_secondary(cpu_id: usize);
}

#[inline]
/// Emits one byte without taking the console/logging locks.
///
/// This is kept platform-local because it is only intended for early 2K1000
/// bring-up diagnostics, where the normal logger itself may be the failing
/// component.
pub fn early_marker(byte: u8) {
    const UART0_UNCACHED: usize = 0x8000_0000_1fe2_0000;
    const UART_THR: *mut u8 = UART0_UNCACHED as *mut u8;
    const UART_LSR: *const u8 = (UART0_UNCACHED + 5) as *const u8;
    const LSR_THR_EMPTY: u8 = 1 << 5;
    const POLL_LIMIT: usize = 1_000_000;
    unsafe {
        for _ in 0..POLL_LIMIT {
            if core::ptr::read_volatile(UART_LSR) & LSR_THR_EMPTY != 0 {
                core::ptr::write_volatile(UART_THR, byte);
                return;
            }
            core::hint::spin_loop();
        }
        core::ptr::write_volatile(UART_THR, byte);
    }
}

/// Rust temporary entry point
///
/// Called from assembly `_start` after DMW + MMU setup.
/// PMON passes: a0 = fw_arg0 (0 for non-EFI), a1 = FDT pointer.
unsafe extern "C" fn rust_entry(cpu_id: usize, dtb: usize) {
    early_marker(b'F');
    crate::mem::clear_bss();
    early_marker(b'G');
    super::console::init_early();
    early_marker(b'H');
    crate::cpu::init_primary(cpu_id);
    early_marker(b'I');
    super::time::init_primary();
    super::time::init_early();
    super::time::init_percpu();
    early_marker(b'J');

    unsafe {
        rust_main(cpu_id, dtb);
    }
}

#[cfg(feature = "smp")]
/// The entry point for the second core.
pub(crate) extern "C" fn rust_entry_secondary(cpu_id: usize) {
    crate::cpu::init_secondary(cpu_id);
    super::time::init_percpu();

    unsafe {
        rust_main_secondary(cpu_id);
    }
}
