//! Architecture policy for COW state transitions.

use axhal::paging::{MappingFlags, PageSize, PageTable};
use memory_addr::{PhysAddr, VirtAddr};

use crate::backend::dealloc_frame;

static TRANSITION_LOCK: kspin::SpinRaw<()> = kspin::SpinRaw::new(());

pub(crate) fn lock_transition() -> kspin::SpinRawGuard<'static, ()> {
    // LA SMP serializes the refcount decision with fork's PTE transitions.
    // SpinRaw keeps interrupts enabled so a waiting CPU can acknowledge a
    // remote TLB shootdown held by the current owner.
    TRANSITION_LOCK.lock()
}

/// Re-read the mapping after acquiring `TRANSITION_LOCK`.
///
/// The page-fault path performs an initial query before entering the COW
/// handler. Another CPU may complete COW and retire that frame while this CPU
/// is waiting for the transition lock, so the pre-lock physical address must
/// not be used on LA SMP.
pub(crate) fn current_frame(
    pt: &PageTable,
    vaddr: VirtAddr,
) -> Option<PhysAddr> {
    pt.query(vaddr).ok().map(|(frame, _, _)| frame)
}

pub(crate) fn commit_copied_page(
    pt: &mut PageTable,
    vaddr: VirtAddr,
    old_frame: PhysAddr,
    new_frame: PhysAddr,
    flags: MappingFlags,
    align: PageSize,
) -> bool {
    // A remote LA CPU may still write through an old TLB entry. Publish the
    // new PTE and wait for every CPU's shootdown ACK before the allocator can
    // reuse the old physical frame.
    let remapped = pt
        .remap(vaddr, new_frame, flags)
        .map(|(_, tlb)| {
            tlb.flush();
            axhal::arch::shootdown_tlb(vaddr);
        })
        .is_ok();
    if remapped {
        dealloc_frame(old_frame, align);
    }
    remapped
}
