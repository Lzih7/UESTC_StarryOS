//! Multi-processor support for VisionFive 2 (JH7110).
//!
//! Uses SBI HSM extension to start secondary harts.
//! JH7110 has 4× U74 cores (hart 0-3).

use crate::mem::{PhysAddr, virt_to_phys};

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
