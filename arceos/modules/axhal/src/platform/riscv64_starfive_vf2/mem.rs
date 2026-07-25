//! Memory regions for VisionFive 2 (JH7110).
//!
//! Uses the same logic as QEMU virt: free memory regions are
//! derived from the platform config.

use crate::mem::MemRegion;

/// Returns platform-specific memory regions.
pub(crate) fn platform_regions() -> impl Iterator<Item = MemRegion> {
    crate::mem::default_free_regions().chain(crate::mem::default_mmio_regions())
}
