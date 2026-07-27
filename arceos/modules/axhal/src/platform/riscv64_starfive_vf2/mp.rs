//! Multi-processor support for VisionFive 2 (JH7110).
//!
//! Uses SBI HSM extension to start secondary harts.
//! JH7110 has 4× U74 cores (hart 0-3).

use crate::mem::{PhysAddr, virt_to_phys};

/// Starts the given secondary CPU with its boot stack.
///
/// The caller passes logical CPU IDs (0..SMP). We convert to physical HART IDs:
/// VF2 has HART 0 = S7 monitor (unusable), HART 1-4 = U74 cores.
/// Logical CPU 0 = HART 1 (boot), CPU 1 = HART 2, CPU 2 = HART 3, CPU 3 = HART 4.
pub fn start_secondary_cpu(cpu_id: usize, stack_top: PhysAddr) {
    let hartid = cpu_id + 1; // skip HART 0 (S7 monitor)
    unsafe extern "C" {
        fn _start_secondary();
    }
    if sbi_rt::probe_extension(sbi_rt::Hsm).is_unavailable() {
        warn!("HSM SBI extension is not supported for current SEE.");
        return;
    }
    let entry = virt_to_phys(va!(_start_secondary as usize));
    info!("VF2 SMP: starting hart {} (logical CPU {})", hartid, cpu_id);
    sbi_rt::hart_start(hartid, entry.as_usize(), stack_top.as_usize());
}
