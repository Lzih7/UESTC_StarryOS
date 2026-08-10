use core::hint::spin_loop;
use core::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering, fence};

use axconfig::SMP;
use loongArch64::ipi::{csr_mail_send, ipi_clear, ipi_enable, ipi_read_status, send_ipi_single};

use crate::mem::{PAGE_SIZE_4K, VirtAddr, phys_to_virt};
use crate::time::monotonic_time_nanos;

const ACTION_BOOT_CPU: u32 = 1;
const ACTION_TLB_SHOOTDOWN: u32 = 1 << 1;
const TLB_OP_PAGE: usize = 1;
const TLB_OP_RANGE: usize = 2;
const TLB_OP_FULL: usize = 3;
const RESEND_SPINS: usize = 1 << 18;
const RANGE_FULL_FLUSH_THRESHOLD_PAGES: usize = 32;
const LA_SHOOTDOWN_SLOW_NS: u64 = 500_000_000;
const LA_SHOOTDOWN_STALL_NS: u64 = 3_000_000_000;
const LA_SHOOTDOWN_LOG_INTERVAL_NS: u64 = 2_000_000_000;
/// LA TLB shootdown 最大等待时间，与 RV 保持一致。
/// 超时后强制放弃，避免某个 CPU 关中断导致全系统死锁。
const LA_SHOOTDOWN_MAX_WAIT_NS: u64 = 50_000_000;
/// 10ms 后重发一次 IPI（非阻塞）
const LA_SHOOTDOWN_FALLBACK_NS: u64 = 10_000_000;
// Diagnostic switch for LA-only bisection. Keep it disabled by default because
// forcing a global flush on every shootdown changes workload behavior enough to
// hide or create unrelated regressions (for example cagent timing).
const DIAG_FORCE_FULL_TLB_SHOOTDOWN: bool = true;

pub static mut SMP_BOOT_STACK_TOP: usize = 0;

// TLB shootdown serialization "lock"：0 = 空闲，否则 = 持有者 CPU id + 1。
// 用 CPU id 而非 bool，防止卡死的 CPU 误释放其他 CPU 持有的锁。
static TLB_IPI_LOCK: AtomicUsize = AtomicUsize::new(0);
static TLB_IPI_ACK_MASK: AtomicUsize = AtomicUsize::new(0);
static TLB_IPI_HANDLER_INIT: AtomicBool = AtomicBool::new(false);
static TLB_SHOOTDOWN_OP: AtomicUsize = AtomicUsize::new(TLB_OP_FULL);
static TLB_SHOOTDOWN_START: AtomicUsize = AtomicUsize::new(0);
static TLB_SHOOTDOWN_SIZE: AtomicUsize = AtomicUsize::new(0);
static LA_SHOOTDOWN_ACTIVE: AtomicBool = AtomicBool::new(false);
static LA_SHOOTDOWN_NEXT_SEQ: AtomicU64 = AtomicU64::new(0);
static LA_SHOOTDOWN_SEQ: AtomicU64 = AtomicU64::new(0);
static LA_SHOOTDOWN_OVERLAP_COUNT: AtomicU64 = AtomicU64::new(0);
static LA_SHOOTDOWN_START_NS: AtomicU64 = AtomicU64::new(0);
static LA_SHOOTDOWN_LAST_REPORT_NS: AtomicU64 = AtomicU64::new(0);
static LA_SHOOTDOWN_CPU: AtomicUsize = AtomicUsize::new(0);
static LA_SHOOTDOWN_KIND: AtomicUsize = AtomicUsize::new(TLB_OP_FULL);
static LA_SHOOTDOWN_ADDR: AtomicUsize = AtomicUsize::new(0);
static LA_SHOOTDOWN_SIZE: AtomicUsize = AtomicUsize::new(0);

fn all_cpu_mask() -> usize {
    if SMP >= usize::BITS as usize {
        usize::MAX
    } else {
        (1usize << SMP) - 1
    }
}

#[inline]
fn shootdown_kind_name(kind: usize) -> &'static str {
    match kind {
        TLB_OP_PAGE => "page",
        TLB_OP_RANGE => "range",
        TLB_OP_FULL => "full",
        _ => "unknown",
    }
}

fn begin_tlb_shootdown(op: usize, start: usize, size: usize) -> (u64, u64, usize) {
    let seq = LA_SHOOTDOWN_NEXT_SEQ.fetch_add(1, Ordering::SeqCst) + 1;
    let start_ns = monotonic_time_nanos();
    let cpu = crate::cpu::this_cpu_id();
    let overlap = LA_SHOOTDOWN_ACTIVE.load(Ordering::Acquire);
    let prev_seq = LA_SHOOTDOWN_SEQ.load(Ordering::Relaxed);
    let prev_cpu = LA_SHOOTDOWN_CPU.load(Ordering::Relaxed);
    LA_SHOOTDOWN_SEQ.store(seq, Ordering::Relaxed);
    LA_SHOOTDOWN_CPU.store(cpu, Ordering::Relaxed);
    LA_SHOOTDOWN_KIND.store(op, Ordering::Relaxed);
    LA_SHOOTDOWN_ADDR.store(start, Ordering::Relaxed);
    LA_SHOOTDOWN_SIZE.store(size, Ordering::Relaxed);
    LA_SHOOTDOWN_START_NS.store(start_ns, Ordering::Release);
    LA_SHOOTDOWN_LAST_REPORT_NS.store(start_ns, Ordering::Release);
    LA_SHOOTDOWN_ACTIVE.store(true, Ordering::Release);
    if overlap {
        let overlap_count = LA_SHOOTDOWN_OVERLAP_COUNT.fetch_add(1, Ordering::Relaxed) + 1;
        axlog::warn!(
            "[LA_SHOOTDOWN_OVERLAP] count={} new_seq={} cpu={} kind={} addr={:#x} size={:#x} prev_seq={} prev_cpu={}",
            overlap_count,
            seq,
            cpu,
            shootdown_kind_name(op),
            start,
            size,
            prev_seq,
            prev_cpu
        );
    }
    (seq, start_ns, cpu)
}

fn finish_tlb_shootdown(seq: u64, start_ns: u64, cpu: usize, op: usize, start: usize, size: usize) {
    let elapsed_ns = monotonic_time_nanos().saturating_sub(start_ns);
    if elapsed_ns >= LA_SHOOTDOWN_SLOW_NS {
        axlog::warn!(
            "[LA_SHOOTDOWN_DONE] seq={} cpu={} kind={} addr={:#x} size={:#x} elapsed={}ms",
            seq,
            cpu,
            shootdown_kind_name(op),
            start,
            size,
            elapsed_ns / 1_000_000
        );
    }
    LA_SHOOTDOWN_ACTIVE.store(false, Ordering::Release);
}

pub fn maybe_report_stalled_shootdown() {
    if !LA_SHOOTDOWN_ACTIVE.load(Ordering::Acquire) {
        return;
    }
    let now_ns = monotonic_time_nanos();
    let start_ns = LA_SHOOTDOWN_START_NS.load(Ordering::Acquire);
    let elapsed_ns = now_ns.saturating_sub(start_ns);
    if elapsed_ns < LA_SHOOTDOWN_STALL_NS {
        return;
    }
    let last_report_ns = LA_SHOOTDOWN_LAST_REPORT_NS.load(Ordering::Acquire);
    if now_ns.saturating_sub(last_report_ns) < LA_SHOOTDOWN_LOG_INTERVAL_NS {
        return;
    }
    if LA_SHOOTDOWN_LAST_REPORT_NS
        .compare_exchange(last_report_ns, now_ns, Ordering::AcqRel, Ordering::Relaxed)
        .is_ok()
    {
        axlog::warn!(
            "[LA_SHOOTDOWN_STALL] seq={} owner_cpu={} observer_cpu={} kind={} addr={:#x} size={:#x} elapsed={}ms ack_mask={:#x} smp={:#x}",
            LA_SHOOTDOWN_SEQ.load(Ordering::Relaxed),
            LA_SHOOTDOWN_CPU.load(Ordering::Relaxed),
            crate::cpu::this_cpu_id(),
            shootdown_kind_name(LA_SHOOTDOWN_KIND.load(Ordering::Relaxed)),
            LA_SHOOTDOWN_ADDR.load(Ordering::Relaxed),
            LA_SHOOTDOWN_SIZE.load(Ordering::Relaxed),
            elapsed_ns / 1_000_000,
            TLB_IPI_ACK_MASK.load(Ordering::Relaxed),
            all_cpu_mask(),
        );
    }
}

fn do_local_tlb_shootdown(op: usize, start: usize, size: usize) {
    if DIAG_FORCE_FULL_TLB_SHOOTDOWN && op != TLB_OP_FULL {
        crate::arch::flush_tlb(None);
        return;
    }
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

/// 返回 `true` 表示成功完成（锁获取 + ACK 收齐），
/// `false` 表示因锁超时跳过（调用方不应调用 finish_tlb_shootdown）。
fn dispatch_tlb_shootdown(op: usize, start: usize, size: usize) -> bool {
    if SMP <= 1 {
        do_local_tlb_shootdown(op, start, size);
        return true;
    }
    let self_cpu = crate::cpu::this_cpu_id();

    // 检查前一次 shootdown 是否卡死（ACTIVE 超过最大等待时间）。
    // 如果卡死，强制清除锁和状态，避免本 CPU 也被永久阻塞。
    if LA_SHOOTDOWN_ACTIVE.load(Ordering::Acquire) {
        let prev_start = LA_SHOOTDOWN_START_NS.load(Ordering::Acquire);
        let prev_elapsed = monotonic_time_nanos().saturating_sub(prev_start);
        if prev_elapsed >= LA_SHOOTDOWN_MAX_WAIT_NS {
            axlog::warn!(
                "[LA_SHOOTDOWN_FORCE_RESET] cpu={} detected stuck shootdown seq={} owner_cpu={} elapsed={}ms - forcing lock release",
                self_cpu,
                LA_SHOOTDOWN_SEQ.load(Ordering::Relaxed),
                LA_SHOOTDOWN_CPU.load(Ordering::Relaxed),
                prev_elapsed / 1_000_000
            );
            LA_SHOOTDOWN_ACTIVE.store(false, Ordering::Release);
            TLB_IPI_LOCK.store(0, Ordering::Release);
        }
    }

    // Callers can reach here while already holding an address-space lock with
    // IRQs disabled. If another CPU is waiting for our shootdown ACK, draining
    // the pending IPI inline avoids an AB-BA deadlock on the global shootdown
    // lock.
    let lock_holder = self_cpu + 1;
    let lock_start_ns = monotonic_time_nanos();
    while TLB_IPI_LOCK
        .compare_exchange(0, lock_holder, Ordering::Acquire, Ordering::Relaxed)
        .is_err()
    {
        if ipi_read_status() & ACTION_TLB_SHOOTDOWN != 0 {
            handle_tlb_ipi();
        }
        // 锁获取超时：锁持有者可能已卡死。做本地 flush 并返回，
        // 放弃本次远程 shootdown。stale TLB 条目由后续 page fault 兜底。
        let lock_waited = monotonic_time_nanos().saturating_sub(lock_start_ns);
        if lock_waited >= LA_SHOOTDOWN_MAX_WAIT_NS {
            axlog::warn!(
                "[LA_SHOOTDOWN_LOCK_TIMEOUT] cpu={} kind={} start={:#x} waited={}ms - skipping remote shootdown",
                self_cpu,
                shootdown_kind_name(op),
                start,
                lock_waited / 1_000_000
            );
            do_local_tlb_shootdown(op, start, size);
            return false; // 没有获取锁，不调用 finish
        }
        spin_loop();
    }

    let (seq, start_ns, cpu) = begin_tlb_shootdown(op, start, size);

    let target_mask = all_cpu_mask() & !(1usize << self_cpu);
    TLB_IPI_ACK_MASK.store(0, Ordering::SeqCst);
    TLB_SHOOTDOWN_OP.store(op, Ordering::SeqCst);
    TLB_SHOOTDOWN_START.store(start, Ordering::SeqCst);
    TLB_SHOOTDOWN_SIZE.store(size, Ordering::SeqCst);
    fence(Ordering::SeqCst);
    send_tlb_ipi_to_mask(target_mask);
    do_local_tlb_shootdown(op, start, size);
    let mut spins = 0usize;
    let wait_start_ns = monotonic_time_nanos();
    let mut fallback_resend_done = false;
    loop {
        let acked = TLB_IPI_ACK_MASK.load(Ordering::SeqCst);
        if acked == target_mask {
            break;
        }
        if ipi_read_status() & ACTION_TLB_SHOOTDOWN != 0 {
            handle_tlb_ipi();
        }
        let pending = target_mask & !acked;
        spins += 1;
        if spins >= RESEND_SPINS {
            if pending != 0 {
                send_tlb_ipi_to_mask(pending);
            }
            spins = 0;
        }
        let waited_ns = monotonic_time_nanos().saturating_sub(wait_start_ns);

        // 超过最大等待时间：强制放弃，避免因某个 CPU 关中断死锁导致全系统挂起。
        if waited_ns >= LA_SHOOTDOWN_MAX_WAIT_NS {
            axlog::warn!(
                "[LA_SHOOTDOWN_TIMEOUT] cpu={} kind={} start={:#x} size={:#x} pending_mask={:#x} waited={}ms - forcing release",
                self_cpu,
                shootdown_kind_name(op),
                start,
                size,
                pending,
                waited_ns / 1_000_000
            );
            break;
        }

        // 10ms 后重发一次 IPI（非阻塞）
        if !fallback_resend_done && waited_ns >= LA_SHOOTDOWN_FALLBACK_NS && pending != 0 {
            send_tlb_ipi_to_mask(pending);
            fallback_resend_done = true;
        }
        spin_loop();
    }

    // 只释放自己持有的锁，防止误清其他 CPU 的锁
    if TLB_IPI_LOCK.load(Ordering::Relaxed) == lock_holder {
        TLB_IPI_LOCK.store(0, Ordering::Release);
    }
    finish_tlb_shootdown(seq, start_ns, cpu, op, start, size);
    true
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
