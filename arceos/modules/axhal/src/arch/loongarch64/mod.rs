#[macro_use]
mod macros;

mod context;
mod trap;

use core::arch::asm;
use loongArch64::register::{
    asid, crmd, ecfg, eentry, pgdh, pgdl, stlbps, tlbidx, tlbrehi, tlbrentry,
};
use memory_addr::{PhysAddr, VirtAddr};
use page_table_multiarch::loongarch64::LA64MetaData;

use crate::paging::MappingFlags;

pub use self::context::{TaskContext, TrapFrame};

#[cfg(feature = "uspace")]
pub use self::context::UspaceContext;

/// Allows the current CPU to respond to interrupts.
#[inline]
pub fn enable_irqs() {
    crmd::set_ie(true)
}

/// Makes the current CPU to ignore interrupts.
#[inline]
pub fn disable_irqs() {
    crmd::set_ie(false)
}

/// Returns whether the current CPU is allowed to respond to interrupts.
#[inline]
pub fn irqs_enabled() -> bool {
    crmd::read().ie()
}

/// Relaxes the current CPU and waits for interrupts.
///
/// It must be called with interrupts enabled, otherwise it will never return.
#[inline]
pub fn wait_for_irqs() {
    unsafe { loongArch64::asm::idle() }
}

/// Halt the current CPU.
#[inline]
pub fn halt() {
    disable_irqs();
    unsafe { loongArch64::asm::idle() }
}

/// Reads the register that stores the current kernel page table root.
///
/// Returns the physical address of the kernel page table root.
#[inline]
pub fn read_page_table_root() -> PhysAddr {
    PhysAddr::from(pgdh::read().base())
}

/// Reads the register that stores the current user page table root.
///
/// Returns the physical address of the user page table root.
#[inline]
pub fn read_page_table_root0() -> PhysAddr {
    PhysAddr::from(pgdl::read().base())
}

/// Writes the `pgdl` register.
///
/// # Safety
///
/// This function is unsafe as it changes the user virtual memory address space.
pub unsafe fn write_page_table_root0(root_paddr: PhysAddr) {
    let old_root = read_page_table_root0();
    trace!(
        "set user page table root: {:#x} => {:#x}",
        old_root, root_paddr
    );

    // Starry currently does not allocate per-address-space ASIDs on LoongArch.
    // Keep the machine in the single-ASID (0) mode explicitly so page-level
    // invtlb operations cannot observe a stale firmware/previous-task ASID.
    asid::set_asid(0);
    pgdl::set_base(root_paddr.as_usize() as _);
    flush_tlb(None);
}

/// Writes the register to update the current page table root.
///
/// # Safety
///
/// This function is unsafe as it changes the kernel virtual memory address space.
/// NOTE: Compiler optimize inline on release mode, kernel raise error about
/// page table. So we prohibit inline operation.
#[inline(never)]
pub unsafe fn write_page_table_root(root_paddr: PhysAddr) {
    let old_root = read_page_table_root();
    trace!("set page table root: {:#x} => {:#x}", old_root, root_paddr);

    // Keep kernel and user halves aligned to the same single-ASID mode.
    asid::set_asid(0);
    pgdh::set_base(root_paddr.as_usize());
    flush_tlb(None);
}

/// Flushes the TLB.
///
/// If `vaddr` is [`None`], flushes the entire TLB. Otherwise, flushes the TLB
/// entry that maps the given virtual address.
#[inline]
pub fn flush_tlb(vaddr: Option<VirtAddr>) {
    unsafe {
        if let Some(vaddr) = vaddr {
            let current_asid = asid::read().asid();
            asm!(
                "dbar 0; invtlb 0x05, {asid}, {addr}",
                asid = in(reg) current_asid,
                addr = in(reg) vaddr.as_usize()
            );
        } else {
            // op 0x0: Clear all page table entries
            asm!("dbar 0; invtlb 0x00, $r0, $r0");
        }
    }
}

#[cfg(feature = "smp")]
pub fn shootdown_tlb(vaddr: VirtAddr) {
    crate::mp::shootdown_tlb_page(vaddr);
}

#[cfg(not(feature = "smp"))]
pub fn shootdown_tlb(vaddr: VirtAddr) {
    flush_tlb(Some(vaddr));
}

#[cfg(feature = "smp")]
pub fn shootdown_tlb_range(start: VirtAddr, size: usize) {
    crate::mp::shootdown_tlb_range(start, size);
}

#[cfg(not(feature = "smp"))]
pub fn shootdown_tlb_range(_start: VirtAddr, _size: usize) {
    flush_tlb(None);
}

/// Writes Exception Entry Base Address Register (`eentry`).
///
/// - ECFG: <https://loongson.github.io/LoongArch-Documentation/LoongArch-Vol1-EN.html#exception-configuration>
/// - EENTRY: <https://loongson.github.io/LoongArch-Documentation/LoongArch-Vol1-EN.html#exception-entry-base-address>
#[inline]
pub fn set_exception_entry_base(eentry: usize) {
    ecfg::set_vs(0);
    eentry::set_eentry(eentry);
}

/// Sets the PWC (Page Walk Controller) registers.
///
/// # Safety
///
/// This function uses `unsafe` inline assembly to write values to
/// `LA_CSR_PWCL` and `LA_CSR_PWCH`.
///
/// - `PWCL` <https://loongson.github.io/LoongArch-Documentation/LoongArch-Vol1-EN.html#page-walk-controller-for-lower-half-address-space>
/// - `PWCH` <https://loongson.github.io/LoongArch-Documentation/LoongArch-Vol1-EN.html#page-walk-controller-for-higher-half-address-space>
#[inline]
pub fn set_pwc(pwcl: u32, pwch: u32) {
    unsafe {
        asm!(
            include_asm_macros!(),
            "csrwr {}, LA_CSR_PWCL",
            "csrwr {}, LA_CSR_PWCH",
            in(reg) pwcl,
            in(reg) pwch
        )
    }
}

/// Init the TLB configuration and set tlb refill handler.
///
/// TLBRENTY: <https://loongson.github.io/LoongArch-Documentation/LoongArch-Vol1-EN.html#tlb-refill-exception-entry-base-address>
pub fn init_tlb() {
    // Page Size 4KB
    const PS_4K: usize = 0x0c;
    tlbidx::set_ps(PS_4K);
    stlbps::set_ps(PS_4K);
    tlbrehi::set_ps(PS_4K);

    set_pwc(LA64MetaData::PWCL_VALUE, LA64MetaData::PWCH_VALUE);

    unsafe extern "C" {
        fn handle_tlb_refill();
    }
    let paddr = crate::mem::virt_to_phys(va!(handle_tlb_refill as usize));
    tlbrentry::set_tlbrentry(paddr.as_usize());
}

/// Reads the thread pointer of the current CPU.
///
/// It is used to implement TLS (Thread Local Storage).
#[inline]
pub fn read_thread_pointer() -> usize {
    let tp;
    unsafe { asm!("move {}, $tp", out(reg) tp) };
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
    unsafe { asm!("move $tp, {}", in(reg) tp) }
}

/// Flushes the entire instruction cache.
///
/// LoongArch maintains ICache/DCache coherency by hardware,
/// we just need "ibar 0" to avoid instruction hazard here.
#[inline]
pub fn flush_icache_all() {
    unsafe { core::arch::asm!("ibar 0") };
}

#[inline]
pub fn lazy_user_mapping_requires_tlb_flush(flags: MappingFlags) -> bool {
    flags.contains(MappingFlags::EXECUTE)
}

#[inline]
pub fn sync_lazy_user_mapping(flags: MappingFlags) {
    if flags.contains(MappingFlags::EXECUTE) {
        flush_icache_all();
    }
}

#[inline]
pub fn user_elf_segment_uses_filecache(flags: MappingFlags) -> bool {
    // LA bring-up: executable FileCache mappings are still the main suspect for
    // rustc/ld.so crashes under SMP. Keep RO data shared, but fall back to the
    // private copy path for RX segments until the executable lazy-map path is
    // proven stable.
    !flags.intersects(MappingFlags::EXECUTE | MappingFlags::WRITE)
}

/// Initializes CPU states on the current CPU.
pub fn cpu_init() {
    // Until LoongArch ASID allocation is implemented, pin each CPU to ASID 0 so
    // page-granular invalidation semantics stay deterministic across context switches.
    asid::set_asid(0);
    #[cfg(feature = "fp_simd")]
    loongArch64::register::euen::set_fpe(true);
    #[cfg(feature = "fp_simd")]
    loongArch64::register::euen::set_sxe(true);

    unsafe extern "C" {
        fn exception_entry_base();
    }
    set_exception_entry_base(exception_entry_base as usize);
}
