//! Trap handling.

use kspin::SpinNoIrq;
use linkme::distributed_slice as def_trap_handler;
use memory_addr::VirtAddr;
use page_table_entry::MappingFlags;

pub use linkme::distributed_slice as register_trap_handler;

use crate::arch::TrapFrame;

/// A slice of IRQ handler functions.
#[def_trap_handler]
pub static IRQ: [fn(usize) -> bool];

/// A slice of page fault handler functions.
#[def_trap_handler]
pub static PAGE_FAULT: [fn(VirtAddr, MappingFlags, bool) -> bool];

/// A slice of address error handler functions (LA64 ADE, equivalent to SIGBUS).
#[def_trap_handler]
pub static ADDRESS_ERROR: [fn(VirtAddr, VirtAddr, bool) -> bool];

/// Callback invoked right before panicking on an unhandled trap.
///
/// Parameters are `(trap_frame, raw_scause, stval, from_user)`.
pub type UnhandledExceptionHandler = fn(&TrapFrame, usize, VirtAddr, bool);

static UNHANDLED_EXCEPTION_HANDLER: SpinNoIrq<Option<UnhandledExceptionHandler>> =
    SpinNoIrq::new(None);

/// A slice of syscall handler functions.
#[cfg(feature = "uspace")]
#[def_trap_handler]
pub static SYSCALL: [fn(&mut TrapFrame, usize) -> isize];

/// A slice of callbacks to be invoked after a trap.
#[linkme::distributed_slice]
pub static POST_TRAP: [fn(&mut TrapFrame, bool)];

#[allow(unused_macros)]
macro_rules! handle_trap {
    ($trap:ident, $($args:tt)*) => {{
        let mut iter = $crate::trap::$trap.iter();
        if let Some(func) = iter.next() {
            if iter.next().is_some() {
                warn!("Multiple handlers for trap {} are not currently supported", stringify!($trap));
            }
            func($($args)*)
        } else {
            warn!("No registered handler for trap {}", stringify!($trap));
            false
        }
    }}
}

#[unsafe(no_mangle)]
pub(crate) fn post_trap_callback(tf: &mut TrapFrame, from_user: bool) {
    for cb in crate::trap::POST_TRAP.iter() {
        cb(tf, from_user);
    }
}

pub fn set_unhandled_exception_handler(handler: UnhandledExceptionHandler) {
    *UNHANDLED_EXCEPTION_HANDLER.lock() = Some(handler);
}

#[unsafe(no_mangle)]
pub(crate) fn unhandled_exception_callback(
    tf: &TrapFrame,
    raw_scause: usize,
    stval: VirtAddr,
    from_user: bool,
) {
    if let Some(handler) = *UNHANDLED_EXCEPTION_HANDLER.lock() {
        handler(tf, raw_scause, stval, from_user);
    }
}

/// Call the external syscall handler.
#[cfg(feature = "uspace")]
pub(crate) fn handle_syscall(tf: &mut TrapFrame, syscall_num: usize) -> isize {
    SYSCALL[0](tf, syscall_num)
}
