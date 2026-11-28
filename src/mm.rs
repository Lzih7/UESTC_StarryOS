use alloc::string::String;
use axhal::{
    arch::TrapFrame,
    mem::VirtAddr,
    paging::MappingFlags,
    trap::{ADDRESS_ERROR, PAGE_FAULT, register_trap_handler},
};
use axsignal::{SignalInfo, Signo};
use axtask::current;
use core::sync::atomic::{AtomicU64, Ordering};
use linux_raw_sys::general::{RLIMIT_STACK, SI_KERNEL};
use starry_api::signal::{force_exit_current, send_signal_process};
use starry_core::{mm::is_accessing_user_memory, task::StarryTaskExt};

/// SIGSEGV 死循环检测：记录上次页错误的 (tid, vaddr)，相同则 SIGKILL
static LAST_SEGV_TID: AtomicU64 = AtomicU64::new(0);
static LAST_SEGV_VADDR: AtomicU64 = AtomicU64::new(0);

fn handle_user_page_fault(
    ext: &StarryTaskExt,
    vaddr: VirtAddr,
    access_flags: MappingFlags,
) -> bool {
    if (starry_config::USER_STACK_TOP - starry_config::USER_STACK_SIZE
        ..starry_config::USER_STACK_TOP)
        .contains(&vaddr.as_usize())
    {
        // Stack extension, check rlimit
        let rlim = &ext.process_data().rlim.read()[RLIMIT_STACK];
        let size = starry_config::USER_STACK_TOP - vaddr.as_usize();
        if size as u64 > rlim.current {
            return false;
        }
    }
    ext.process_data()
        .aspace
        .lock()
        .handle_page_fault(vaddr, access_flags)
}

#[register_trap_handler(PAGE_FAULT)]
fn handle_page_fault(vaddr: VirtAddr, access_flags: MappingFlags, is_user: bool) -> bool {
    debug!(
        "Page fault at {:#x}, access_flags: {:#x?}",
        vaddr, access_flags
    );
    // 中文注释：COW 开启后，内核在 syscall 流程里写用户地址时可能会碰到
    // 被 COW 标为只读的页。这时 `is_accessing_user_memory()` 不一定被设置，
    // 但仍然需要走 COW 处理，否则直接 panic。
    // 这里只在访问的是内核地址且确实不在用户内存访问上下文时才拒绝。
    if !is_user
        && !is_accessing_user_memory()
        && (vaddr < VirtAddr::from(starry_config::USER_SPACE_BASE)
            || vaddr >= VirtAddr::from(
                starry_config::USER_SPACE_BASE + starry_config::USER_SPACE_SIZE,
            ))
    {
        return false;
    }

    let curr = current();
    let ext = StarryTaskExt::of(&curr);

    if !handle_user_page_fault(ext, vaddr, access_flags) {
        let tid = curr.id().as_u64();
        let pid = ext.thread.process().pid();
        warn!("[PF_FAIL] pid={} tid={} vaddr={:#x} flags={:?}", pid, tid, vaddr.as_usize(), access_flags);
        // 无法处理的页错误 → 直接杀进程，避免无限重试。
        // 不能在 user 态发 SIGSEGV——进程可能已经在信号处理中，传回去也是死循环。
        force_exit_current(Signo::SIGSEGV);
    }

    // 必须返回 true，否则 trap handler 会 panic
    true
}

/// LA64 Address Error handler: 用户态 ADE（如 proc-macro / lld 数据损坏）
/// → 杀进程，不 panic。等效 Linux SIGBUS。
#[register_trap_handler(ADDRESS_ERROR)]
fn handle_address_error(badv: VirtAddr, era: VirtAddr, _from_user: bool) -> bool {
    let curr = current();
    let ext = StarryTaskExt::of(&curr);
    let tid = curr.id().as_u64();
    let pid = ext.thread.process().pid();
    let exe = ext.process_data().exe_path.read().clone();
    let (era_area, badv_area) = {
        let aspace = ext.process_data().aspace.lock();
        (
            aspace
                .describe_vaddr(era)
                .unwrap_or_else(|| String::from("<none/unmapped>")),
            aspace
                .describe_vaddr(badv)
                .unwrap_or_else(|| String::from("<none/unmapped>")),
        )
    };
    warn!(
        "[ADE→SIGSEGV] pid={} tid={} exe={} era={:#x} ({}) badv={:#x} ({})",
        pid,
        tid,
        exe,
        era.as_usize(),
        era_area,
        badv.as_usize(),
        badv_area
    );
    force_exit_current(Signo::SIGSEGV);
}

pub fn log_unhandled_user_exception(
    tf: &TrapFrame,
    raw_scause: usize,
    stval: VirtAddr,
    from_user: bool,
) {
    if !from_user {
        return;
    }
    let curr = current();
    let ext = StarryTaskExt::of(&curr);
    let tid = curr.id().as_u64();
    let pid = ext.thread.process().pid();
    let trap_pc = tf.ip();
    let pc = VirtAddr::from(trap_pc);
    let exe = ext.process_data().exe_path.read().clone();
    let aspace = ext.process_data().aspace.lock();
    let pc_area = aspace
        .describe_vaddr(pc)
        .unwrap_or_else(|| String::from("<none>"));
    let stval_area = if stval != pc
        && (starry_config::USER_SPACE_BASE
            ..starry_config::USER_SPACE_BASE + starry_config::USER_SPACE_SIZE)
            .contains(&stval.as_usize())
    {
        aspace.describe_vaddr(stval)
    } else {
        None
    };
    warn!(
        "[UNHANDLED_USER_TRAP] pid={} tid={} scause={:#x} pc={:#x} stval={:#x} exe={} pc_area={}",
        pid,
        tid,
        raw_scause,
        trap_pc,
        stval.as_usize(),
        exe,
        pc_area
    );
    if let Some(stval_area) = stval_area {
        warn!("[UNHANDLED_USER_TRAP] stval_area={}", stval_area);
    }
}
