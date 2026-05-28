use core::sync::atomic::{AtomicBool, Ordering};

use alloc::{format, string::String, vec};
use axerrno::{LinuxError, LinuxResult};
use axfs_ng::{FS_CONTEXT, FileFlags, OpenOptions};
use axhal::{
    arch::TrapFrame,
    paging::PageSize,
    trap::{POST_TRAP, register_trap_handler},
};
use axprocess::{Process, ProcessGroup, Thread};
use axsignal::{SignalInfo, SignalOSAction, SignalSet};
use axtask::current;
use starry_core::{
    mm::access_user_memory,
    task::{ProcessData, StarryTaskExt, ThreadData, core_pattern},
};

use crate::do_exit;

fn format_core_dump_path(pattern: &str, pid: u32) -> String {
    pattern.replace("%p", &format!("{pid}"))
}

fn write_core_dump() -> LinuxResult<()> {
    let curr = current();
    let ext = StarryTaskExt::of(&curr);
    let process = ext.thread.process();
    let Some(proc_data) = process.data::<ProcessData>() else {
        return Err(LinuxError::EINVAL);
    };

    let path = format_core_dump_path(&core_pattern(), process.pid());
    let file = OpenOptions::new()
        .create(true)
        .truncate(true)
        .write(true)
        .open(&FS_CONTEXT.lock(), path.as_str())?
        .into_file()?;
    let file = file.access(FileFlags::WRITE)?;
    let dump_ranges = proc_data.madvise_dodump_ranges.read().clone();
    let aspace = proc_data.aspace.lock();
    let mut offset = 0u64;

    for (start, end) in dump_ranges {
        if start >= end {
            continue;
        }
        let mut buf = vec![0u8; end - start];
        aspace
            .read(memory_addr::VirtAddr::from(start), PageSize::Size4K, &mut buf)
            .map_err(|_| LinuxError::ENOMEM)?;
        offset += file.write_at(&buf, offset)? as u64;
    }

    Ok(())
}

pub fn check_signals(tf: &mut TrapFrame, restore_blocked: Option<SignalSet>) -> bool {
    let Some((sig, os_action)) = access_user_memory(|| {
        StarryTaskExt::of(&current())
            .thread_data()
            .signal
            .check_signals(tf, restore_blocked)
    }) else {
        return false;
    };

    let signo = sig.signo();
    match os_action {
        SignalOSAction::Terminate => {
            do_exit(128 + signo as i32, true);
        }
        SignalOSAction::CoreDump => {
            if let Err(err) = write_core_dump() {
                warn!("write core dump failed: {:?}", err);
            }
            do_exit(128 + signo as i32, true);
        }
        SignalOSAction::Stop => {
            // TODO: implement stop
            do_exit(1, true);
        }
        SignalOSAction::Continue => {
            // TODO: implement continue
        }
        SignalOSAction::Handler => {
            // do nothing
        }
    }
    true
}

pub fn have_signals() -> bool {
    !StarryTaskExt::of(&current())
        .thread_data()
        .signal
        .pending()
        .is_empty()
}

pub static BLOCK_NEXT_SIGNAL_CHECK: AtomicBool = AtomicBool::new(false);

#[register_trap_handler(POST_TRAP)]
fn post_trap_callback(tf: &mut TrapFrame, from_user: bool) {
    if !from_user {
        return;
    }
    if BLOCK_NEXT_SIGNAL_CHECK.swap(false, Ordering::SeqCst) {
        return;
    }

    check_signals(tf, None);
}

pub fn send_signal_thread(thr: &Thread, sig: SignalInfo) -> LinuxResult<()> {
    info!("Send signal {:?} to thread {}", sig.signo(), thr.tid());
    let Some(thr) = thr.data::<ThreadData>() else {
        return Err(LinuxError::EPERM);
    };
    thr.signal.send_signal(sig);
    Ok(())
}

pub fn send_signal_process(proc: &Process, sig: SignalInfo) -> LinuxResult<()> {
    info!("Send signal {:?} to process {}", sig.signo(), proc.pid());
    let Some(proc) = proc.data::<ProcessData>() else {
        return Err(LinuxError::EPERM);
    };
    proc.signal.send_signal(sig);
    Ok(())
}

pub fn send_signal_process_group(pg: &ProcessGroup, sig: SignalInfo) -> LinuxResult<()> {
    info!(
        "Send signal {:?} to process group {}",
        sig.signo(),
        pg.pgid()
    );
    for proc in pg.processes() {
        send_signal_process(&proc, sig.clone())?;
    }
    Ok(())
}
