use core::hint::spin_loop;
use core::sync::atomic::{AtomicBool, AtomicUsize, Ordering, fence};

use axconfig::SMP;
use loongArch64::ipi::{csr_mail_send, ipi_clear, ipi_enable, ipi_read_status, send_ipi_single};

use crate::mem::{PAGE_SIZE_4K, VirtAddr, phys_to_virt};

const ACTION_BOOT_CPU: u32 = 1;
const ACTION_TLB_SHOOTDOWN: u32 = 1 << 1;
const TLB_OP_PAGE: usize = 1;
const TLB_OP_RANGE: usize = 2;
const TLB_OP_FULL: usize = 3;
const RESEND_SPINS: usize = 1 << 18;
const RANGE_FULL_FLUSH_THRESHOLD_PAGES: usize = 32;

pub static mut SMP_BOOT_STACK_TOP: usize = 0;

static TLB_IPI_LOCK: AtomicBool = AtomicBool::new(false);
static TLB_IPI_ACK_MASK: AtomicUsize = AtomicUsize::new(0);
static TLB_IPI_HANDLER_INIT: AtomicBool = AtomicBool::new(false);
static TLB_SHOOTDOWN_OP: AtomicUsize = AtomicUsize::new(TLB_OP_FULL);
static TLB_SHOOTDOWN_START: AtomicUsize = AtomicUsize::new(0);
static TLB_SHOOTDOWN_SIZE: AtomicUsize = AtomicUsize::new(0);

fn all_cpu_mask() -> usize {
    if SMP >= usize::BITS as usize {
        usize::MAX
    } else {
        (1usize << SMP) - 1
    }
}

fn do_local_tlb_shootdown(op: usize, start: usize, size: usize) {
    match op {
        TLB_OP_PAGE => crate::arch::flush_tlb(Some(VirtAddr::from(start))),
        TLB_OP_RANGE => {
            if size <= PAGE_SIZE_4K {
                crate::arch::flush_tlb(Some(VirtAddr::from(start)));
                return;
            }
            let aligned_start = start & !(PAGE_SIZE_4K - 1);
            let aligned_end =
                start.saturating_add(size).saturating_add(PAGE_SIZE_4K - 1) & !(PAGE_SIZE_4K - 1);
            let pages = (aligned_end.saturating_sub(aligned_start)) / PAGE_SIZE_4K;
            if pages > RANGE_FULL_FLUSH_THRESHOLD_PAGES {
                crate::arch::flush_tlb(None);
                return;
            }
            let mut addr = aligned_start;
            while addr < aligned_end {
                crate::arch::flush_tlb(Some(VirtAddr::from(addr)));
                addr = addr.saturating_add(PAGE_SIZE_4K);
            }
        }
        _ => crate::arch::flush_tlb(None),
    }
}

fn send_tlb_ipi_to_mask(mask: usize) {
    for cpu_id in 0..SMP {
        if (mask & (1usize << cpu_id)) != 0 {
            send_ipi_single(cpu_id, ACTION_TLB_SHOOTDOWN);
        }
    }
}

fn handle_tlb_ipi() {
    let status = ipi_read_status();
    if status & ACTION_TLB_SHOOTDOWN == 0 {
        return;
    }
    ipi_clear(ACTION_TLB_SHOOTDOWN);
    let op = TLB_SHOOTDOWN_OP.load(Ordering::SeqCst);
    let start = TLB_SHOOTDOWN_START.load(Ordering::SeqCst);
    let size = TLB_SHOOTDOWN_SIZE.load(Ordering::SeqCst);
    do_local_tlb_shootdown(op, start, size);
    TLB_IPI_ACK_MASK.fetch_or(1usize << crate::cpu::this_cpu_id(), Ordering::SeqCst);
}

pub fn init_tlb_shootdown_ipi() {
    // Boot IPIs may leave bit0 latched in IPI_STATUS on secondaries after wakeup.
    // Clear both boot and shootdown bits before enabling the handler.
    ipi_clear(ACTION_BOOT_CPU | ACTION_TLB_SHOOTDOWN);
    ipi_enable(ACTION_TLB_SHOOTDOWN);
    crate::irq::set_enable(super::irq::IPI_IRQ_NUM, true);
    if TLB_IPI_HANDLER_INIT
        .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
        .is_ok()
    {
        assert!(
            crate::irq::register_handler(super::irq::IPI_IRQ_NUM, handle_tlb_ipi),
            "register LA TLB shootdown IPI handler failed"
        );
    }
}

fn dispatch_tlb_shootdown(op: usize, start: usize, size: usize) {
    if SMP <= 1 {
        do_local_tlb_shootdown(op, start, size);
        return;
    }

    while TLB_IPI_LOCK
        .compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
        .is_err()
    {
        spin_loop();
    }

    let self_cpu = crate::cpu::this_cpu_id();
    let target_mask = all_cpu_mask() & !(1usize << self_cpu);
    TLB_IPI_ACK_MASK.store(0, Ordering::SeqCst);
    TLB_SHOOTDOWN_OP.store(op, Ordering::SeqCst);
    TLB_SHOOTDOWN_START.store(start, Ordering::SeqCst);
    TLB_SHOOTDOWN_SIZE.store(size, Ordering::SeqCst);
    fence(Ordering::SeqCst);
    send_tlb_ipi_to_mask(target_mask);
    do_local_tlb_shootdown(op, start, size);
    let mut spins = 0usize;
    while TLB_IPI_ACK_MASK.load(Ordering::SeqCst) != target_mask {
        spins += 1;
        if spins >= RESEND_SPINS {
            let pending_mask = target_mask & !TLB_IPI_ACK_MASK.load(Ordering::SeqCst);
            if pending_mask != 0 {
                send_tlb_ipi_to_mask(pending_mask);
            }
            spins = 0;
        }
        spin_loop();
    }

    TLB_IPI_LOCK.store(false, Ordering::Release);
}

pub fn shootdown_tlb_page(vaddr: VirtAddr) {
    dispatch_tlb_shootdown(TLB_OP_PAGE, vaddr.as_usize(), PAGE_SIZE_4K);
}

pub fn shootdown_tlb_range(start: VirtAddr, size: usize) {
    if size == 0 {
        return;
    }
    let op = if size <= PAGE_SIZE_4K { TLB_OP_PAGE } else { TLB_OP_RANGE };
    dispatch_tlb_shootdown(op, start.as_usize(), size);
}

/// Starts the given secondary CPU with its boot stack.
pub fn start_secondary_cpu(cpu_id: usize, stack_top: crate::mem::PhysAddr) {
    unsafe extern "C" {
        fn _start_secondary();
    }
    let stack_top_virt_addr = phys_to_virt(stack_top).as_usize();
    unsafe {
        SMP_BOOT_STACK_TOP = stack_top_virt_addr;
    }
    csr_mail_send(_start_secondary as usize as _, cpu_id, 0);
    send_ipi_single(cpu_id, ACTION_BOOT_CPU);
}
