//! Platform-specific operations for StarFive VisionFive 2 (JH7110).
//!
//! This platform boots via OpenSBI in S-mode, same as QEMU virt.
//! The main difference is the physical memory layout:
//! DDR starts at 0x4000_0000 instead of 0x8000_0000.

mod boot;

pub mod console;
pub mod mem;
pub mod misc;
pub mod time;

#[cfg(feature = "irq")]
pub mod irq;

#[cfg(feature = "smp")]
pub mod mp;

unsafe extern "C" {
    fn rust_main(cpu_id: usize, dtb: usize);
    #[cfg(feature = "smp")]
    fn rust_main_secondary(cpu_id: usize);
}

/// Map physical hartid to logical CPU index.
///
/// JH7110 has 5 harts: hart 0 is S7 monitor (M-mode only), harts 1-4
/// are U74 application cores. OpenSBI boots from hart 1.
/// We map hart 1..4 → CPU 0..3.
fn hartid_to_cpu_id(hartid: usize) -> usize {
    hartid.saturating_sub(1)
}

unsafe extern "C" fn rust_entry(hartid: usize, dtb: usize) {
    let cpu_id = hartid_to_cpu_id(hartid);
    crate::mem::clear_bss();
    crate::cpu::init_primary(cpu_id);
    #[cfg(feature = "uspace")]
    riscv::register::sstatus::set_sum();
    self::time::init_early();
    rust_main(cpu_id, dtb);
}

#[cfg(feature = "smp")]
unsafe extern "C" fn rust_entry_secondary(hartid: usize) {
    let cpu_id = hartid_to_cpu_id(hartid);
    crate::cpu::init_secondary(cpu_id);
    #[cfg(feature = "uspace")]
    riscv::register::sstatus::set_sum();
    rust_main_secondary(cpu_id);
}

/// Initializes the platform devices for the primary CPU.
pub fn platform_init() {
    #[cfg(feature = "irq")]
    self::irq::init_percpu();
    self::time::init_percpu();
}

/// Initializes the platform devices for secondary CPUs.
#[cfg(feature = "smp")]
pub fn platform_init_secondary() {
    #[cfg(feature = "irq")]
    self::irq::init_percpu();
    self::time::init_percpu();
}
