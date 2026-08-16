use super::context::TrapFrame;
use loongArch64::register::{
    badv,
    estat::{self, Exception, Trap},
};
use memory_addr::VirtAddr;
use page_table_entry::MappingFlags;

core::arch::global_asm!(
    include_asm_macros!(),
    include_str!("trap.S"),
    trapframe_size = const (core::mem::size_of::<TrapFrame>()),
);

#[cfg(platform_family = "loongarch64-ls2k1000")]
fn early_hex(value: usize) {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    crate::early_debug_marker(b'[');
    for shift in (0..16).rev() {
        crate::early_debug_marker(HEX[(value >> (shift * 4)) & 0xf]);
    }
    crate::early_debug_marker(b']');
}

fn handle_breakpoint(era: &mut usize) {
    debug!("Exception(Breakpoint) @ {:#x} ", era);
    *era += 4;
}

/// Emulate unaligned scalar accesses used by the kernel and user programs.
/// LA264 raises ALE for these accesses while QEMU may silently permit them.
/// Keep this workaround scoped to LS2K1000. It applies to both kernel and user
/// code, matching Linux's software handling on CPUs without usable unaligned
/// scalar accesses.
#[cfg(platform_family = "loongarch64-ls2k1000")]
fn emulate_ls2k1000_unaligned_access(tf: &mut TrapFrame, fault_addr: usize) -> bool {
    if tf.era & 3 != 0 {
        return false;
    }

    let insn = unsafe { core::ptr::read_volatile(tf.era as *const u32) };
    let rd = (insn & 0x1f) as usize;
    // st.h/st.w/st.d and stptr.w/stptr.d: rd is the source register. BADV
    // already contains the effective address, so write one byte at a time.
    const ST_H_OPCODE: u32 = 0x2940_0000;
    const ST_W_OPCODE: u32 = 0x2980_0000;
    const ST_D_MASK: u32 = 0xffc0_0000;
    const ST_D_OPCODE: u32 = 0x29c0_0000;
    const STPTR_MASK: u32 = 0xff00_0000;
    const STPTR_W_OPCODE: u32 = 0x2500_0000;
    const STPTR_D_OPCODE: u32 = 0x2700_0000;
    const STX_MASK: u32 = 0xffff_8000;
    const STX_H_OPCODE: u32 = 0x3814_0000;
    const STX_W_OPCODE: u32 = 0x3818_0000;
    const STX_D_OPCODE: u32 = 0x381c_0000;
    let store_width = match insn & STX_MASK {
        STX_H_OPCODE => 2,
        STX_W_OPCODE => 4,
        STX_D_OPCODE => 8,
        _ => match insn & STPTR_MASK {
            STPTR_W_OPCODE => 4,
            STPTR_D_OPCODE => 8,
            _ => match insn & ST_D_MASK {
                ST_H_OPCODE => 2,
                ST_W_OPCODE => 4,
                ST_D_OPCODE => 8,
                _ => 0,
            },
        },
    };
    if store_width != 0 {
        // GeneralRegisters is repr(C) and follows architectural r0..r31.
        let regs = &tf.regs as *const _ as *const usize;
        let value = if rd == 0 {
            0
        } else {
            unsafe { core::ptr::read(regs.add(rd)) }
        };
        for (offset, byte) in value.to_le_bytes()[..store_width].iter().enumerate() {
            unsafe {
                core::ptr::write_volatile((fault_addr + offset) as *mut u8, *byte);
            }
        }
        tf.era += 4;
        return true;
    }

    let value = if insn & LD_H_MASK == LD_H_OPCODE {
        let mut bytes = [0u8; 2];
        for (offset, byte) in bytes.iter_mut().enumerate() {
            *byte = unsafe { core::ptr::read_volatile((fault_addr + offset) as *const u8) };
        }
        i16::from_le_bytes(bytes) as isize as usize
    } else if insn & LD_W_MASK == LD_W_OPCODE {
        let mut bytes = [0u8; 4];
        for (offset, byte) in bytes.iter_mut().enumerate() {
            *byte = unsafe { core::ptr::read_volatile((fault_addr + offset) as *const u8) };
        }
        i32::from_le_bytes(bytes) as isize as usize
    } else if insn & LD_D_MASK == LD_D_OPCODE {
        let mut bytes = [0u8; 8];
        for (offset, byte) in bytes.iter_mut().enumerate() {
            *byte = unsafe { core::ptr::read_volatile((fault_addr + offset) as *const u8) };
        }
        u64::from_le_bytes(bytes) as usize
    } else if insn & LDX_H_MASK == LDX_H_OPCODE {
        let lo = unsafe { core::ptr::read_volatile(fault_addr as *const u8) };
        let hi = unsafe { core::ptr::read_volatile((fault_addr + 1) as *const u8) };
        i16::from_le_bytes([lo, hi]) as isize as usize
    } else if insn & LDX_W_MASK == LDX_W_OPCODE {
        let mut bytes = [0u8; 4];
        for (offset, byte) in bytes.iter_mut().enumerate() {
            *byte = unsafe { core::ptr::read_volatile((fault_addr + offset) as *const u8) };
        }
        i32::from_le_bytes(bytes) as isize as usize
    } else if insn & LDX_D_MASK == LDX_D_OPCODE {
        let mut bytes = [0u8; 8];
        for (offset, byte) in bytes.iter_mut().enumerate() {
            *byte = unsafe { core::ptr::read_volatile((fault_addr + offset) as *const u8) };
        }
        u64::from_le_bytes(bytes) as usize
    } else if insn & LD_HU_MASK == LD_HU_OPCODE {
        let lo = unsafe { core::ptr::read_volatile(fault_addr as *const u8) };
        let hi = unsafe { core::ptr::read_volatile((fault_addr + 1) as *const u8) };
        u16::from_le_bytes([lo, hi]) as usize
    } else if insn & LD_WU_MASK == LD_WU_OPCODE {
        let mut bytes = [0u8; 4];
        for (offset, byte) in bytes.iter_mut().enumerate() {
            *byte = unsafe { core::ptr::read_volatile((fault_addr + offset) as *const u8) };
        }
        u32::from_le_bytes(bytes) as usize
    } else if insn & LDX_WU_MASK == LDX_WU_OPCODE {
        let mut bytes = [0u8; 4];
        for (offset, byte) in bytes.iter_mut().enumerate() {
            *byte = unsafe { core::ptr::read_volatile((fault_addr + offset) as *const u8) };
        }
        u32::from_le_bytes(bytes) as usize
    } else if insn & LDPTR_W_MASK == LDPTR_W_OPCODE {
        let mut bytes = [0u8; 4];
        for (offset, byte) in bytes.iter_mut().enumerate() {
            *byte = unsafe { core::ptr::read_volatile((fault_addr + offset) as *const u8) };
        }
        i32::from_le_bytes(bytes) as isize as usize
    } else if insn & LDPTR_D_MASK == LDPTR_D_OPCODE {
        let mut bytes = [0u8; 8];
        for (offset, byte) in bytes.iter_mut().enumerate() {
            *byte = unsafe { core::ptr::read_volatile((fault_addr + offset) as *const u8) };
        }
        u64::from_le_bytes(bytes) as usize
    } else {
        return false;
    };

    // ld.h/ld.w/ld.d rd, rj, si12: opcode is bits 31..22.
    const LD_H_MASK: u32 = 0xffc0_0000;
    const LD_H_OPCODE: u32 = 0x2840_0000;
    const LD_W_MASK: u32 = 0xffc0_0000;
    const LD_W_OPCODE: u32 = 0x2880_0000;
    const LD_D_MASK: u32 = 0xffc0_0000;
    const LD_D_OPCODE: u32 = 0x28c0_0000;
    // ldx.h rd, rj, rk: opcode is bits 31..15.
    const LDX_H_MASK: u32 = 0xffff_8000;
    const LDX_H_OPCODE: u32 = 0x3804_0000;
    const LDX_W_MASK: u32 = 0xffff_8000;
    const LDX_W_OPCODE: u32 = 0x3808_0000;
    const LDX_D_MASK: u32 = 0xffff_8000;
    const LDX_D_OPCODE: u32 = 0x380c_0000;
    const LDX_WU_MASK: u32 = 0xffff_8000;
    const LDX_WU_OPCODE: u32 = 0x3828_0000;
    // ld.hu/ld.wu rd, rj, si12: opcode is bits 31..22.
    const LD_HU_MASK: u32 = 0xffc0_0000;
    const LD_HU_OPCODE: u32 = 0x2a40_0000;
    const LD_WU_MASK: u32 = 0xffc0_0000;
    const LD_WU_OPCODE: u32 = 0x2a80_0000;
    // ldptr.w/ldptr.d rd, rj, si14: opcode is bits 31..24. The immediate does
    // not matter here because BADV already contains the effective address.
    const LDPTR_W_MASK: u32 = 0xff00_0000;
    const LDPTR_W_OPCODE: u32 = 0x2400_0000;
    const LDPTR_D_MASK: u32 = 0xff00_0000;
    const LDPTR_D_OPCODE: u32 = 0x2600_0000;
    if rd != 0 {
        // GeneralRegisters is repr(C) and follows the architectural r0..r31
        // order, so the decoded destination can be updated directly.
        let regs = &mut tf.regs as *mut _ as *mut usize;
        unsafe { core::ptr::write(regs.add(rd), value) };
    }
    tf.era += 4;
    true
}

fn handle_page_fault(tf: &TrapFrame, mut access_flags: MappingFlags, is_user: bool) {
    if is_user {
        access_flags |= MappingFlags::USER;
    }
    // For LoongArch instruction-fetch faults, ERA is the architectural fault
    // address. BADV is not guaranteed to be refreshed and can retain an
    // unrelated earlier data-fault address. Using stale BADV here made us kill
    // a valid rustc thread while its actual code page was demand-paged.
    let vaddr = if access_flags.contains(MappingFlags::EXECUTE) {
        va!(tf.era)
    } else {
        va!(badv::read().raw())
    };
    // 低地址 fault 打印完整寄存器帮助定位
    if is_user && vaddr.as_usize() < 0x10000 {
        axlog::debug!(
            "[pf-low] vaddr={:#x} era={:#x} access={:?}\n  ra={:#x} sp={:#x} tp={:#x}\n  a0={:#x} a1={:#x} a2={:#x} a3={:#x} a4={:#x} a5={:#x} a6={:#x} a7={:#x}",
            vaddr.as_usize(), tf.era, access_flags,
            tf.regs.ra, tf.regs.sp, tf.regs.tp,
            tf.regs.a0, tf.regs.a1, tf.regs.a2, tf.regs.a3, tf.regs.a4, tf.regs.a5, tf.regs.a6, tf.regs.a7
        );
    }
    if !handle_trap!(PAGE_FAULT, vaddr, access_flags, is_user) {
        panic!(
            "Unhandled {} Page Fault @ {:#x}, fault_vaddr={:#x} ({:?}):\n{:#x?}",
            if is_user { "PLV3" } else { "PLV0" },
            tf.era,
            vaddr,
            access_flags,
            tf,
        );
    }
}

#[unsafe(no_mangle)]
fn loongarch64_trap_handler(tf: &mut TrapFrame, from_user: bool) {
    let estat = estat::read();
    let trap = estat.cause();

    if matches!(trap, Trap::Exception(_)) {
        unmask_irqs(tf);
    }

    match trap {
        #[cfg(feature = "uspace")]
        Trap::Exception(Exception::Syscall) => {
            tf.era += 4;
            tf.regs.a0 = crate::trap::handle_syscall(tf, tf.regs.a7) as usize;
        }
        Trap::Exception(Exception::LoadPageFault)
        | Trap::Exception(Exception::PageNonReadableFault)
        | Trap::Exception(Exception::PagePrivilegeIllegal) => {
            handle_page_fault(tf, MappingFlags::READ, from_user)
        }
        Trap::Exception(Exception::StorePageFault)
        | Trap::Exception(Exception::PageModifyFault) => {
            handle_page_fault(tf, MappingFlags::WRITE, from_user)
        }
        Trap::Exception(Exception::FetchPageFault)
        | Trap::Exception(Exception::PageNonExecutableFault) => {
            handle_page_fault(tf, MappingFlags::EXECUTE, from_user);
        }
        #[cfg(platform_family = "loongarch64-ls2k1000")]
        Trap::Exception(Exception::MemoryAccessAddressError)
        | Trap::Exception(Exception::AddressNotAligned)
        | Trap::Exception(Exception::FetchInstructionAddressError) => {
            let badv = va!(badv::read().raw());
            if matches!(
                trap,
                Trap::Exception(Exception::MemoryAccessAddressError)
                    | Trap::Exception(Exception::AddressNotAligned)
            ) && emulate_ls2k1000_unaligned_access(tf, badv.as_usize())
            {
                // The emulation wrote the destination register and advanced
                // ERA to the instruction following the faulting access.
            } else {
                // Successful emulation is common on LA264 and must stay
                // silent. Log only an access that still needs implementation.
                crate::early_debug_marker(b'#');
                early_hex(tf.era);
                early_hex(badv.as_usize());
                if tf.era & 3 == 0 {
                    let insn = unsafe { core::ptr::read_volatile(tf.era as *const u32) };
                    early_hex(insn as usize);
                }
                if from_user {
                    axlog::warn!(
                        "[ADE] era={:#x} badv={:#x} ra={:#x} sp={:#x} (user) -> SIGSEGV",
                        tf.era, badv, tf.regs.ra, tf.regs.sp
                    );
                    handle_trap!(ADDRESS_ERROR, badv, VirtAddr::from(tf.era), from_user);
                } else {
                    panic!(
                        "Unhandled kernel address error: era={:#x}, badv={:#x}, ra={:#x}",
                        tf.era,
                        badv,
                        tf.regs.ra,
                    );
                }
            }
        }
        #[cfg(not(platform_family = "loongarch64-ls2k1000"))]
        Trap::Exception(Exception::MemoryAccessAddressError)
        | Trap::Exception(Exception::FetchInstructionAddressError) => {
            let badv = va!(badv::read().raw());
            if from_user {
                axlog::warn!(
                    "[ADE] era={:#x} badv={:#x} ra={:#x} sp={:#x} (user) -> SIGSEGV",
                    tf.era, badv, tf.regs.ra, tf.regs.sp
                );
                axlog::warn!(
                    "[ADE_GPR] tp={:#x} r21={:#x} fp={:#x}\n  a0={:#x} a1={:#x} a2={:#x} a3={:#x} a4={:#x} a5={:#x} a6={:#x} a7={:#x}\n  t0={:#x} t1={:#x} t2={:#x} t3={:#x} t4={:#x} t5={:#x} t6={:#x} t7={:#x} t8={:#x}\n  s0={:#x} s1={:#x} s2={:#x} s3={:#x} s4={:#x} s5={:#x} s6={:#x} s7={:#x} s8={:#x}",
                    tf.regs.tp,
                    tf.regs.u0,
                    tf.regs.fp,
                    tf.regs.a0,
                    tf.regs.a1,
                    tf.regs.a2,
                    tf.regs.a3,
                    tf.regs.a4,
                    tf.regs.a5,
                    tf.regs.a6,
                    tf.regs.a7,
                    tf.regs.t0,
                    tf.regs.t1,
                    tf.regs.t2,
                    tf.regs.t3,
                    tf.regs.t4,
                    tf.regs.t5,
                    tf.regs.t6,
                    tf.regs.t7,
                    tf.regs.t8,
                    tf.regs.s0,
                    tf.regs.s1,
                    tf.regs.s2,
                    tf.regs.s3,
                    tf.regs.s4,
                    tf.regs.s5,
                    tf.regs.s6,
                    tf.regs.s7,
                    tf.regs.s8,
                );
                handle_trap!(ADDRESS_ERROR, badv, VirtAddr::from(tf.era), from_user);
            } else {
                axlog::warn!(
                    "[ADE] era={:#x} badv={:#x} (kernel) -> return to ra={:#x}",
                    tf.era, badv, tf.regs.ra
                );
                tf.era = tf.regs.ra;
            }
        }
        Trap::Exception(Exception::Breakpoint) => handle_breakpoint(&mut tf.era),
        Trap::Interrupt(_) => {
            let irq_num: usize = estat.is().trailing_zeros() as usize;
            handle_trap!(IRQ, irq_num);
        }
        _ => {
            if from_user {
                axlog::warn!(
                    "[UNHANDLED_USER_TRAP] {:?} @ era={:#x} ra={:#x} -> kill process",
                    estat.cause(),
                    tf.era,
                    tf.regs.ra
                );
                handle_trap!(
                    ADDRESS_ERROR,
                    VirtAddr::from(tf.era),
                    VirtAddr::from(tf.era),
                    from_user
                );
                panic!(
                    "unreachable: ADDRESS_ERROR handler returned for {:?} @ {:#x}",
                    estat.cause(),
                    tf.era
                );
            } else {
                panic!(
                    "Unhandled trap {:?} @ {:#x}:\n{:#x?}",
                    estat.cause(),
                    tf.era,
                    tf
                );
            }
        }
    }
    crate::trap::post_trap_callback(tf, from_user);
    mask_irqs();
}

// Interrupt unmasking function for exception handling.
// NOTE: It must be invoked after the switch to kernel mode has finished
//
// If interrupts were enabled before the exception (`PIE` bit in `PRMD` is set),
// re-enable interrupts before handling the exception.
//
// On loongarch64, when an exception is triggered, records the old value of
// `IE` domain in `CSR.CRMD` in `PIE` domain in `PRMD`. When the `ERTN`
// instruction is executed to return from the exception handler, the hardware
// restores the value of the `PIE` domain to the `IE` domain of `CSR.CRMD`.
fn unmask_irqs(tf: &TrapFrame) {
    const PIE: usize = 1 << 2;
    if tf.prmd & PIE == PIE {
        super::enable_irqs();
    } else {
        debug!("Interrupts were disabled before exception");
    }
}

fn mask_irqs() {
    super::disable_irqs();
}
