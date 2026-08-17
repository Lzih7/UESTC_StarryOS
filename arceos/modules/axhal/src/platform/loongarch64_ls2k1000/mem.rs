//! Memory regions for Loongson 2K1000LA.

use crate::mem::{MemRegion, MemRegionFlags};

// The low DDR is split by a 16 MiB hole:
//   Bank0: 0x0020_0000..0x0700_0000 (configured as the primary region)
//   hole:  0x0700_0000..0x0800_0000
//   Bank1: 0x0800_0000..0x0f00_0000
//   Bank2: 0x9000_0000..0xc000_0000
// U-Boot uses 0x9800_0000 as its kernel download buffer, which also confirms
// that Bank2 is ordinary writable DDR. It does not overlap the PCI/MMIO
// windows ending at 0x8000_0000.
const BANK1_BASE: usize = 0x0800_0000;
const BANK1_SIZE: usize = 0x0700_0000;
const BANK2_BASE: usize = 0x9000_0000;
const BANK2_SIZE: usize = 0x3000_0000;

/// Returns platform-specific memory regions.
pub(crate) fn platform_regions() -> impl Iterator<Item = MemRegion> {
    let bank1 = core::iter::once(MemRegion {
        paddr: pa!(BANK1_BASE),
        size: BANK1_SIZE,
        flags: MemRegionFlags::FREE | MemRegionFlags::READ | MemRegionFlags::WRITE,
        name: "free memory bank1",
    });
    let bank2 = core::iter::once(MemRegion {
        paddr: pa!(BANK2_BASE),
        size: BANK2_SIZE,
        flags: MemRegionFlags::FREE | MemRegionFlags::READ | MemRegionFlags::WRITE,
        name: "free memory bank2",
    });
    crate::mem::default_free_regions()
        .chain(bank1)
        .chain(bank2)
        .chain(crate::mem::default_mmio_regions())
}
