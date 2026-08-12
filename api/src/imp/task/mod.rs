use axtask::yield_now;

mod clone;
mod ctl;
mod execve;
mod exit;
mod job;
mod schedule;
mod thread;
mod wait;

pub use self::clone::*;
pub use self::ctl::*;
pub use self::execve::*;
pub use self::exit::*;
pub use self::job::*;
pub use self::schedule::*;
pub use self::thread::*;
pub use self::wait::*;

const DEBUG_PROCESS_LAUNCH_PACING: bool = true;
const DEBUG_PROCESS_LAUNCH_PACE_YIELDS: usize = 16;

#[inline]
pub(super) fn maybe_pace_process_launch() {
    #[cfg(target_arch = "loongarch64")]
    {
        if !DEBUG_PROCESS_LAUNCH_PACING {
            return;
        }
        for _ in 0..DEBUG_PROCESS_LAUNCH_PACE_YIELDS {
            yield_now();
        }
    }
    #[cfg(not(target_arch = "loongarch64"))]
    {
        // RV: no pacing — keep original fork/exec throughput.
        let _ = DEBUG_PROCESS_LAUNCH_PACING;
        let _ = DEBUG_PROCESS_LAUNCH_PACE_YIELDS;
    }
}
