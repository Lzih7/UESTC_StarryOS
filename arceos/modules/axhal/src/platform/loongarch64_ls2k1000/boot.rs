//! Boot entry for Loongson 2K1000LA.
//!
//! PMON loads the kernel to DDR bank 0 at 0x0020_0000.
//! The DMW windows map physical → virtual via VSEG 0x8 (uncached) and
//! 0x9 (cached), identical to QEMU loongarch64-virt.
//!
//! Key differences from QEMU:
//! - DDR at 0x0020_0000, so page table [0] covers both DDR + peripherals
//! - No DDR at 0x8000_0000, so [2] entry is removed

use axconfig::TASK_STACK_SIZE;
use loongArch64::register::{crmd, pgdh, pgdl};
use page_table_entry::{GenericPTE, MappingFlags, loongarch64::LA64PTE};

use crate::arch::flush_tlb;

#[unsafe(link_section = ".bss.stack")]
static mut BOOT_STACK: [u8; TASK_STACK_SIZE] = [0; TASK_STACK_SIZE];

#[unsafe(link_section = ".data.boot_page_table")]
static mut BOOT_PT_L0: [LA64PTE; 512] = [LA64PTE::empty(); 512];

#[unsafe(link_section = ".data.boot_page_table")]
static mut BOOT_PT_L1: [LA64PTE; 512] = [LA64PTE::empty(); 512];

unsafe fn init_boot_page_table() {
    unsafe {
        let l1_va = va!(&raw const BOOT_PT_L1 as usize);
        // 0x0000_0000_0000 ~ 0x0080_0000_0000, table
        BOOT_PT_L0[0] = LA64PTE::new_table(crate::mem::virt_to_phys(l1_va));
        // 0x0000_0000..0x4000_0000, VPWXGD, 1G block
        // ★ 2K1000: covers DDR bank 0+1 (0x0020_0000-0x0F00_0000) + all MMIO
        BOOT_PT_L1[0] = LA64PTE::new_page(
            pa!(0),
            MappingFlags::READ | MappingFlags::WRITE | MappingFlags::EXECUTE,
            true,
        );
    }
}

unsafe fn init_mmu() {
    crate::arch::init_tlb();

    let paddr = crate::mem::virt_to_phys(va!(&raw const BOOT_PT_L0 as usize));
    pgdh::set_base(paddr.as_usize());
    pgdl::set_base(0);
    flush_tlb(None);
    crmd::set_pg(true);
}

/// The earliest entry point for the primary CPU.
///
/// PMON loads us at 0x0020_0000. We set up DMW windows identical to QEMU
/// virt (VSEG 0x8 uncached, VSEG 0x9 cached) since the DMW maps the full
/// physical address space regardless of where DDR lives.
#[unsafe(naked)]
#[unsafe(no_mangle)]
#[unsafe(link_section = ".text.boot")]
unsafe extern "C" fn _start() -> ! {
    core::arch::naked_asm!("
        ori         $t0, $zero, 0x1     # CSR_DMW1_PLV0
        lu52i.d     $t0, $t0, -2048     # UC, PLV0, 0x8000 xxxx xxxx xxxx
        csrwr       $t0, 0x180          # LOONGARCH_CSR_DMWIN0
        ori         $t0, $zero, 0x11    # CSR_DMW1_MAT | CSR_DMW1_PLV0
        lu52i.d     $t0, $t0, -1792     # CA, PLV0, 0x9000 xxxx xxxx xxxx
        csrwr       $t0, 0x181          # LOONGARCH_CSR_DMWIN1

        # Early real-board markers. UART0 is accessed through uncached DMW0;
        # these bytes do not depend on Rust, the stack, MMU, or logger.
        li.d        $t1, 0x800000001fe20000
        li.w        $t2, 0x41            # A: entered _start, DMW ready
        st.b        $t2, $t1, 0

        # PMON supplies the FDT pointer in a1. a1 is caller-saved, so preserve
        # it across the Rust initialization calls below.
        move        $s0, $a1

        # Setup Stack
        la.global   $sp, {boot_stack}
        li.d        $t0, {boot_stack_size}
        add.d       $sp, $sp, $t0       # setup boot stack
        li.w        $t2, 0x42            # B: boot stack ready
        st.b        $t2, $t1, 0

        # Init MMU
        bl          {init_boot_page_table}
        li.d        $t1, 0x800000001fe20000
        li.w        $t2, 0x43            # C: boot page table ready
        st.b        $t2, $t1, 0
        bl          {init_mmu}          # setup boot page table and enable MMU
        li.d        $t1, 0x800000001fe20000
        li.w        $t2, 0x44            # D: MMU enabled
        st.b        $t2, $t1, 0

        # Restore PMON fw_arg1 (DTB physical address) for rust_entry.
        move        $a1, $s0
        csrrd       $a0, 0x20            # a0 = cpuid
        li.w        $t2, 0x45            # E: jumping to rust_entry
        st.b        $t2, $t1, 0
        la.global   $t0, {entry}
        jirl        $zero, $t0, 0",
        boot_stack_size = const TASK_STACK_SIZE,
        boot_stack = sym BOOT_STACK,
        init_boot_page_table = sym init_boot_page_table,
        init_mmu = sym init_mmu,
        entry = sym super::rust_entry,
    )
}

/// The earliest entry point for secondary CPUs.
#[cfg(feature = "smp")]
#[unsafe(naked)]
#[unsafe(no_mangle)]
#[unsafe(link_section = ".text.boot")]
unsafe extern "C" fn _start_secondary() -> ! {
    core::arch::naked_asm!("
        ori          $t0, $zero, 0x1     # CSR_DMW1_PLV0
        lu52i.d      $t0, $t0, -2048     # UC, PLV0, 0x8000 xxxx xxxx xxxx
        csrwr        $t0, 0x180          # LOONGARCH_CSR_DMWIN0
        ori          $t0, $zero, 0x11    # CSR_DMW1_MAT | CSR_DMW1_PLV0
        lu52i.d      $t0, $t0, -1792     # CA, PLV0, 0x9000 xxxx xxxx xxxx
        csrwr        $t0, 0x181          # LOONGARCH_CSR_DMWIN1
        la.abs       $t0, {sm_boot_stack_top}
        ld.d         $sp, $t0,0          # read boot stack top

        # Init MMU
        bl           {init_mmu}          # setup boot page table and enable MMU

        csrrd        $a0, 0x20                  # cpuid
        la.global    $t0, {entry}
        jirl         $zero, $t0, 0",
        sm_boot_stack_top = sym super::mp::SMP_BOOT_STACK_TOP,
        init_mmu = sym init_mmu,
        entry = sym super::rust_entry_secondary,
    )
}
