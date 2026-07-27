//! Miscellaneous platform operations for VisionFive 2 (JH7110).

/// Shutdown the whole system via SBI.
pub fn terminate() -> ! {
    info!("Shutting down...");
    sbi_rt::system_reset(sbi_rt::Shutdown, sbi_rt::NoReason);
    warn!("It should shutdown!");
    loop {
        crate::arch::halt();
    }
}
