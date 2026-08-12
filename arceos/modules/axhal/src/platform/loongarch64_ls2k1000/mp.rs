//! Multi-processor support for Loongson 2K1000LA.
//!
//! 2K1000 has dual LA264 cores. SMP is not yet supported.

use crate::mem::PhysAddr;

/// Top of the secondary CPU's boot stack.
/// Referenced by `_start_secondary` in boot.rs (cfg(smp)).
pub static mut SMP_BOOT_STACK_TOP: usize = 0;

/// Starts the given secondary CPU with its boot stack.
pub fn start_secondary_cpu(_cpu_id: usize, _stack_top: PhysAddr) {
    // TODO: IPI-based wake-up for the second LA264 core.
    warn!("SMP not yet supported on 2K1000");
}

pub fn init_tlb_shootdown_ipi() {}

pub fn shootdown_tlb_page(vaddr: crate::mem::VirtAddr) {
    crate::arch::flush_tlb(Some(vaddr));
}

pub fn shootdown_tlb_range(start: crate::mem::VirtAddr, size: usize) {
    if size <= crate::mem::PAGE_SIZE_4K {
        crate::arch::flush_tlb(Some(start));
    } else {
        crate::arch::flush_tlb(None);
    }
}

pub fn maybe_report_stalled_shootdown() {}
