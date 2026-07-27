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

/// Rust temporary entry point
///
/// Called from assembly `_start` after DMW + MMU setup.
/// PMON passes: a0 = fw_arg0 (0 for non-EFI), a1 = FDT pointer.
unsafe extern "C" fn rust_entry(cpu_id: usize, dtb: usize) {
    crate::mem::clear_bss();
    super::console::init_early();
    crate::cpu::init_primary(cpu_id);
    super::time::init_primary();
    super::time::init_early();
    super::time::init_percpu();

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
