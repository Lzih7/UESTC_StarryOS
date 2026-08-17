#[macro_use]
mod macros;

mod context;
mod trap;

use memory_addr::{PhysAddr, VirtAddr};
use riscv::asm;
use riscv::register::{satp, sstatus, stvec};

use crate::paging::MappingFlags;

#[cfg(feature = "uspace")]
pub use self::context::UspaceContext;
pub use self::context::{GeneralRegisters, TaskContext, TrapFrame};

/// Allows the current CPU to respond to interrupts.
#[inline]
pub fn enable_irqs() {
    unsafe { sstatus::set_sie() }
}

/// Makes the current CPU to ignore interrupts.
#[inline]
pub fn disable_irqs() {
    unsafe { sstatus::clear_sie() }
}

/// Returns whether the current CPU is allowed to respond to interrupts.
#[inline]
pub fn irqs_enabled() -> bool {
    sstatus::read().sie()
}

/// Relaxes the current CPU and waits for interrupts.
///
/// It must be called with interrupts enabled, otherwise it will never return.
#[inline]
pub fn wait_for_irqs() {
    riscv::asm::wfi()
}

/// Halt the current CPU.
#[inline]
pub fn halt() {
    disable_irqs();
    riscv::asm::wfi() // should never return
}

/// Reads the register that stores the current page table root.
///
/// Returns the physical address of the page table root.
#[inline]
pub fn read_page_table_root() -> PhysAddr {
    pa!(satp::read().ppn() << 12)
}

/// Writes the register to update the current page table root.
///
/// # Safety
///
/// This function is unsafe as it changes the virtual memory address space.
pub unsafe fn write_page_table_root(root_paddr: PhysAddr) {
    let old_root = read_page_table_root();
    trace!("set page table root: {:#x} => {:#x}", old_root, root_paddr);
    if old_root != root_paddr {
        satp::set(satp::Mode::Sv39, 0, root_paddr.as_usize() >> 12);
        asm::sfence_vma_all();
    }
}

/// Flushes the TLB.
///
/// If `vaddr` is [`None`], flushes the entire TLB. Otherwise, flushes the TLB
/// entry that maps the given virtual address.
#[inline]
pub fn flush_tlb(vaddr: Option<VirtAddr>) {
    if let Some(vaddr) = vaddr {
        asm::sfence_vma(0, vaddr.as_usize())
    } else {
        asm::sfence_vma_all();
    }
}

/// Synchronize instruction caches after userspace has generated or modified
/// executable code. SBI RFENCE function 0 performs a remote `fence.i`.
#[inline]
pub fn flush_icache_all_harts(local_only: bool) {
    unsafe {
        core::arch::asm!("fence.i", options(nostack, preserves_flags));
    }
    if !local_only {
        unsafe {
            core::arch::asm!(
                "ecall",
                in("a7") 0x52464E43u64, // EID = "RFNC"
                in("a6") 0u64,          // FID = remote_fence_i
                in("a0") u64::MAX,      // hart_mask = all harts
                in("a1") 0u64,          // hart_mask_base
            );
        }
    }
}

/// TLB shootdown: invalidate `vaddr` on ALL harts via SBI RFENCE.
/// Must be called after modifying page tables that may be cached in remote TLBs.
pub fn shootdown_tlb(vaddr: VirtAddr) {
    // Flush local first
    asm::sfence_vma(0, vaddr.as_usize());
    // SBI RFENCE: invalidate on all other harts
    unsafe {
        core::arch::asm!(
            "ecall",
            in("a7") 0x52464E43u64, // EID = "RFNC"
            in("a6") 1u64,            // FID = remote_sfence_vma
            in("a0") u64::MAX,        // hart_mask = all harts
            in("a1") 0u64,            // hart_mask_base
            in("a2") vaddr.as_usize(),
            in("a3") 0x1000u64,       // size = 4K
        );
    }
}

/// TLB shootdown for a virtual address range on ALL harts.
///
/// This is cheaper than calling [`shootdown_tlb`] page-by-page when a clone or
/// mprotect-style operation downgrades a long run of mappings. Locally we flush
/// the whole TLB once, then use SBI RFENCE to invalidate just `[start, start +
/// size)` on remote harts.
pub fn shootdown_tlb_range(start: VirtAddr, size: usize) {
    if size == 0 {
        return;
    }
    asm::sfence_vma_all();
    unsafe {
        core::arch::asm!(
            "ecall",
            in("a7") 0x52464E43u64, // EID = "RFNC"
            in("a6") 1u64,          // FID = remote_sfence_vma
            in("a0") u64::MAX,      // hart_mask = all harts
            in("a1") 0u64,          // hart_mask_base
            in("a2") start.as_usize(),
            in("a3") size as u64,
        );
    }
}

/// RV uses SBI RFENCE for remote shootdown — no software IPI, no stall tracking.
#[inline]
pub fn handle_tlb_ipi() {}

/// RV uses SBI RFENCE for remote shootdown — no software IPI, no stall tracking.
#[inline]
pub fn maybe_report_stalled_shootdown() {}

#[inline]
pub fn lazy_user_mapping_requires_tlb_flush(_flags: MappingFlags) -> bool {
    false
}

#[inline]
pub fn sync_lazy_user_mapping(_flags: MappingFlags) {}

#[inline]
pub fn user_elf_segment_uses_filecache(_flags: MappingFlags) -> bool {
    true
}

/// Writes Supervisor Trap Vector Base Address Register (`stvec`).
#[inline]
pub fn set_trap_vector_base(stvec: usize) {
    let mut reg = stvec::read();
    reg.set_address(stvec);
    reg.set_trap_mode(stvec::TrapMode::Direct);
    unsafe { stvec::write(reg) }
}

/// Reads the thread pointer of the current CPU.
///
/// It is used to implement TLS (Thread Local Storage).
#[inline]
pub fn read_thread_pointer() -> usize {
    let tp;
    unsafe { core::arch::asm!("mv {}, tp", out(reg) tp) };
    tp
}

/// Writes the thread pointer of the current CPU.
///
/// It is used to implement TLS (Thread Local Storage).
///
/// # Safety
///
/// This function is unsafe as it changes the CPU states.
#[inline]
pub unsafe fn write_thread_pointer(tp: usize) {
    core::arch::asm!("mv tp, {}", in(reg) tp)
}

/// Initializes CPU states on the current CPU.
///
/// On RISC-V, it sets the trap vector base address.
pub fn cpu_init() {
    unsafe extern "C" {
        fn trap_vector_base();
    }
    set_trap_vector_base(trap_vector_base as usize);
}
