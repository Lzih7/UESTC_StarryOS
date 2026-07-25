//! Shutdown for Loongson 2K1000LA via PMC (Power Management Controller).
//!
//! Writes to PMC register at 0x1FE2_7014 to trigger system poweroff.

use crate::mem::phys_to_virt;
use memory_addr::PhysAddr;

/// PMC base address.
const PMC_BASE: PhysAddr = pa!(0x1FE2_7000);

/// Shutdown the whole system.
///
/// syscon-poweroff: offset 0x14, value 0x3C00.
pub fn terminate() -> ! {
    info!("Shutting down...");
    let pmc = phys_to_virt(PMC_BASE).as_usize() as *mut u32;
    unsafe { pmc.byte_add(0x14).write_volatile(0x3C00) };
    warn!("It should shutdown!");
    loop {
        crate::arch::halt();
    }
}
