use loongArch64::register::{
    ecfg::{self, LineBasedInterrupt},
    estat, ticlr,
};

/// The maximum number of IRQs.
pub const MAX_IRQ_COUNT: usize = 13;

/// The timer IRQ number.
pub const TIMER_IRQ_NUM: usize = estat::Interrupt::Timer as usize;
/// The inter-processor interrupt IRQ number.
pub const IPI_IRQ_NUM: usize = estat::Interrupt::IPI as usize;

/// Enables or disables the given IRQ.
pub fn set_enable(irq_num: usize, enabled: bool) {
    let old_value = ecfg::read().lie();
    let bit = match irq_num {
        TIMER_IRQ_NUM => Some(LineBasedInterrupt::TIMER),
        IPI_IRQ_NUM => Some(LineBasedInterrupt::IPI),
        _ => None,
    };
    if let Some(bit) = bit {
        let new_value = match enabled {
            true => old_value | bit,
            false => old_value & !bit,
        };
        ecfg::set_lie(new_value);
    }
}

/// Registers an IRQ handler for the given IRQ.
pub fn register_handler(irq_num: usize, handler: crate::irq::IrqHandler) -> bool {
    crate::irq::register_handler_common(irq_num, handler)
}

/// Dispatches the IRQ.
///
/// This function is called by the common interrupt handler. It looks
/// up in the IRQ handler table and calls the corresponding handler. If
/// necessary, it also acknowledges the interrupt controller after handling.
pub fn dispatch_irq(irq_num: usize) {
    if irq_num == TIMER_IRQ_NUM {
        crate::mp::maybe_report_stalled_shootdown();
        ticlr::clear_timer_interrupt();
    }
    crate::irq::dispatch_irq_common(irq_num)
}
