use crate::mem::{PhysAddr, virt_to_phys};
use axconfig::SMP;
use core::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

const RV_WATCHDOG_INTERVAL_NS: u64 = 120_000_000_000;
static RV_CPU_HEARTBEAT: [AtomicU64; SMP] = [const { AtomicU64::new(0) }; SMP];
static RV_CPU_LAST_PC: [AtomicUsize; SMP] = [const { AtomicUsize::new(0) }; SMP];
static RV_CPU_PC_STREAK: [AtomicU64; SMP] = [const { AtomicU64::new(0) }; SMP];
static RV_CPU_FROM_USER: [AtomicUsize; SMP] = [const { AtomicUsize::new(0) }; SMP];
static RV_WATCHDOG_LAST_NS: AtomicU64 = AtomicU64::new(0);

/// Temporary RV deadlock diagnostic. Uses timer-side atomics only.
pub fn record_timer_sample(pc: usize, from_user: bool) {
    let cpu = crate::cpu::this_cpu_id();
    let old_pc = RV_CPU_LAST_PC[cpu].swap(pc, Ordering::Relaxed);
    let old_user = RV_CPU_FROM_USER[cpu].swap(from_user as usize, Ordering::Relaxed) != 0;
    if old_pc == pc && old_user == from_user {
        RV_CPU_PC_STREAK[cpu].fetch_add(1, Ordering::Relaxed);
    } else {
        RV_CPU_PC_STREAK[cpu].store(0, Ordering::Relaxed);
    }
    RV_CPU_HEARTBEAT[cpu].fetch_add(1, Ordering::Relaxed);
    if cpu != 0 {
        return;
    }
    let now = crate::time::monotonic_time_nanos();
    let last = RV_WATCHDOG_LAST_NS.load(Ordering::Relaxed);
    if now.saturating_sub(last) < RV_WATCHDOG_INTERVAL_NS
        || RV_WATCHDOG_LAST_NS
            .compare_exchange(last, now, Ordering::Relaxed, Ordering::Relaxed)
            .is_err()
    {
        return;
    }
    for id in 0..SMP {
        axlog::warn!(
            "[RV_CPU_STATE] cpu={} hb={} pc={:#x} same_pc_ticks={} mode={}",
            id,
            RV_CPU_HEARTBEAT[id].load(Ordering::Relaxed),
            RV_CPU_LAST_PC[id].load(Ordering::Relaxed),
            RV_CPU_PC_STREAK[id].load(Ordering::Relaxed),
            if RV_CPU_FROM_USER[id].load(Ordering::Relaxed) != 0 { "user" } else { "kernel" },
        );
    }
}

/// Starts the given secondary CPU with its boot stack.
pub fn start_secondary_cpu(hartid: usize, stack_top: PhysAddr) {
    unsafe extern "C" {
        fn _start_secondary();
    }
    if sbi_rt::probe_extension(sbi_rt::Hsm).is_unavailable() {
        warn!("HSM SBI extension is not supported for current SEE.");
        return;
    }
    let entry = virt_to_phys(va!(_start_secondary as usize));
    sbi_rt::hart_start(hartid, entry.as_usize(), stack_top.as_usize());
}
