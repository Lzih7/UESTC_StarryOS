use axtask::yield_now;
#[cfg(target_arch = "loongarch64")]
use axsync::Mutex;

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

// LA 的 fork/COW 与 exec 都会发布或替换用户页表，并触发全核 TLB
// shootdown。两条路径共用一个门闩，避免一个 CPU 正在克隆旧地址空间时，
// 另一个 CPU 同时发布新地址空间并回收旧页表。RV 不编译此门闩。
#[cfg(target_arch = "loongarch64")]
static LA_PROCESS_IMAGE_GATE: Mutex<()> = Mutex::new(());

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
