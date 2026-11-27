//! Memory mapping backends.

use core::ops::Deref;

use ::alloc::{sync::Arc, vec::Vec};
use axhal::paging::{MappingFlags, PageSize, PageTable};
use memory_addr::{PhysAddr, VirtAddr};
use memory_set::MappingBackend;

mod alloc;
mod filecache;
mod linear;
mod shared;

#[allow(unused_imports)]
pub(crate) use alloc::{alloc_frame, dealloc_frame};

/// Allocate a single physical frame.
///
/// Public wrapper around the crate-internal `alloc_frame`, exposed so that
/// out-of-crate page-cache providers (e.g. starry's file page cache) can
/// allocate the frames they own. If `zeroed` is true the frame is zero-filled.
pub fn alloc_phys_frame(zeroed: bool, align: PageSize) -> Option<PhysAddr> {
    alloc_frame(zeroed, align)
}

/// Releases the caller's ownership reference to a frame.
///
/// # Safety
///
/// The frame must have been allocated by `alloc_phys_frame` with the same
/// page size. The caller must hold an ownership reference and ensure that
/// releasing it cannot leave any live translation or access to a freed frame.
pub unsafe fn release_phys_frame(frame: PhysAddr, align: PageSize) {
    dealloc_frame(frame, align);
}

pub struct SharedPages {
    pub phys_pages: Vec<PhysAddr>,
    pub align: PageSize,
}

impl Deref for SharedPages {
    type Target = [PhysAddr];

    fn deref(&self) -> &Self::Target {
        &self.phys_pages
    }
}

impl Drop for SharedPages {
    fn drop(&mut self) {
        for frame in &self.phys_pages {
            alloc::dealloc_frame(*frame, self.align);
        }
    }
}

/// Callback to fill a newly allocated page with data (e.g., from a file).
///
/// Called during page fault handling for `Alloc`-backed mappings that have
/// a file backing. The callback receives the faulting virtual address and a
/// mutable slice representing the page content to fill.
pub type PageFiller = Arc<dyn Fn(VirtAddr, &mut [u8]) + Send + Sync>;

/// Provider of file-backed pages for the [`Backend::FileCache`] backend.
///
/// `get_page` returns the physical frame that holds the file page containing
/// the given *byte offset* within the backing file, populating it (reading from
/// the file) on first access. The byte offset need not be page-aligned; the
/// provider rounds it down.
///
/// Frames are owned and cached by the provider. The `FileCache` backend maps
/// them **read-only** into user address spaces and never frees them — so a
/// provider may keep frames resident for the lifetime of the cache (matching
/// Linux's clean-page page-cache residency). Because mappings are read-only,
/// these pages are never copy-on-write'd; providers must only be used for
/// read-only segments.
pub trait FilePageProvider: Send + Sync {
    /// Returns the physical frame for the file page containing `file_offset`.
    fn get_page(&self, file_offset: u64, align: PageSize) -> Option<PhysAddr>;
}

/// A unified enum type for different memory mapping backends.
///
/// Currently, two backends are implemented:
///
/// - **Linear**: used for linear mappings. The target physical frames are
///   contiguous and their addresses should be known when creating the mapping.
/// - **Allocation**: used in general, or for lazy mappings. The target physical
///   frames are obtained from the global allocator.
#[derive(Clone)]
pub enum Backend {
    /// Linear mapping backend.
    ///
    /// The offset between the virtual address and the physical address is
    /// constant, which is specified by `pa_va_offset`. For example, the virtual
    /// address `vaddr` is mapped to the physical address `vaddr - pa_va_offset`.
    Linear {
        /// `vaddr - paddr`.
        pa_va_offset: usize,
        /// Alignment parameters for the starting address and memory range.
        align: PageSize,
    },
    /// Allocation mapping backend.
    ///
    /// If `populate` is `true`, all physical frames are allocated when the
    /// mapping is created, and no page faults are triggered during the memory
    /// access. Otherwise, the physical frames are allocated on demand (by
    /// handling page faults).
    Alloc {
        /// Whether to populate the physical frames when creating the mapping.
        populate: bool,
        /// Alignment parameters for the starting address and memory range.
        align: PageSize,
        /// Optional callback to fill newly allocated pages with data
        /// (e.g., from a file). If `None`, pages are zero-filled.
        page_filler: Option<PageFiller>,
    },
    Shared {
        pages: Arc<SharedPages>,
    },
    /// File-backed read-only page-cache mapping.
    ///
    /// Physical frames are supplied on demand by `provider` (a file page cache)
    /// and mapped read-only. Multiple address spaces (e.g. many `rustc` execs
    /// of the same binary) that share the same provider map the *same* physical
    /// frames — no per-process copy, no eager whole-file read. Pages are
    /// populated lazily on first fault and kept cached by the provider.
    ///
    /// `start` is the area's starting virtual address and `file_offset` is the
    /// byte offset within the file that corresponds to `start`; together they
    /// let the page-fault handler turn a faulting vaddr into a file offset.
    FileCache {
        provider: Arc<dyn FilePageProvider>,
        start: VirtAddr,
        file_offset: usize,
        align: PageSize,
        debug_name: Option<Arc<str>>,
    },
    /// File-backed writable shared page-cache mapping.
    ///
    /// Pages come from the same provider as `FileCache`, but are mapped with the
    /// area's original writable permissions so all mappers observe the same
    /// underlying cache frame. This is the proper backend for
    /// `MAP_SHARED|PROT_WRITE` file mappings.
    FileCacheShared {
        provider: Arc<dyn FilePageProvider>,
        start: VirtAddr,
        file_offset: usize,
        align: PageSize,
        debug_name: Option<Arc<str>>,
    },
}

impl MappingBackend for Backend {
    type Addr = VirtAddr;
    type Flags = MappingFlags;
    type PageTable = PageTable;
    fn map(&self, start: VirtAddr, size: usize, flags: MappingFlags, pt: &mut PageTable) -> bool {
        match *self {
            Self::Linear {
                pa_va_offset,
                align: _,
            } => Self::map_linear(start, size, flags, pt, pa_va_offset),
            Self::Alloc { populate, align, .. } => {
                Self::map_alloc(start, size, flags, pt, populate, align)
            }
            Self::Shared { ref pages } => Self::map_shared(start, pages, flags, pt),
            // FileCache: LAZY — map nothing at area-creation. Pages are
            // demand-mapped by `handle_page_fault_filecache` as the program
            // touches them. Eagerly mapping the whole region up front cost
            // ~0.3 ms/page (get_page + inc_ref + pt.map) regardless of cache
            // warmth, which dominated `rustc --version` (~20 s for the 286 MiB
            // librustc_driver) and `cargo --version` (~3 s for 43 MiB text).
            // Lazy means a `--version`-style run only builds PTEs for the pages
            // it actually executes.
            //
            // LAZY IS REQUIRED for fork correctness: an eager map would populate
            // the child from the page cache (unrelocated file data), and then
            // `try_clone`'s per-page loop (which copies the parent's *current*,
            // relocation-COW'd pages) would hit AlreadyMapped. Lazy leaves the
            // child's PTEs empty so try_clone can install the parent's current
            // pages (relocations preserved).
            Self::FileCache { .. } | Self::FileCacheShared { .. } => true,
        }
    }

    fn unmap(&self, start: VirtAddr, size: usize, pt: &mut PageTable) -> bool {
        match *self {
            Self::Linear {
                pa_va_offset,
                align: _,
            } => Self::unmap_linear(start, size, pt, pa_va_offset),
            Self::Alloc { populate, align, .. } => Self::unmap_alloc(start, size, pt, populate, align),
            Self::Shared { ref pages } => Self::unmap_shared(start, pages, pt),
            // FileCache: unmap PTEs only — frames are owned by the page cache,
            // never freed here.
            Self::FileCache { align, .. } => Self::unmap_filecache(start, size, pt, align, true),
            Self::FileCacheShared { align, .. } => {
                Self::unmap_filecache(start, size, pt, align, false)
            }
        }
    }

    fn protect(
        &self,
        start: Self::Addr,
        size: usize,
        new_flags: Self::Flags,
        page_table: &mut Self::PageTable,
    ) -> bool {
        match *self {
            // FileCache is lazily populated: protect only currently-mapped
            // pages and skip holes (avoid NotMapped errors on lazy pages).
            Self::FileCache { align, .. } | Self::FileCacheShared { align, .. } => {
                Self::protect_filecache(start, size, new_flags, page_table, align)
            }
            _ => {
                let res = page_table
                    .protect_region(start, size, new_flags, true)
                    .map(|tlb| tlb.ignore())
                    .is_ok();
                #[cfg(target_arch = "loongarch64")]
                if res {
                    axhal::arch::shootdown_tlb_range(start, size);
                }
                res
            }
        }
    }
}

impl Backend {
    pub(crate) fn handle_page_fault(
        &self,
        vaddr: VirtAddr,
        orig_flags: MappingFlags,
        page_table: &mut PageTable,
    ) -> bool {
        match *self {
            // Linear & shared mappings should not trigger page faults.
            Self::Linear { .. } | Self::Shared { .. } => {
                if vaddr.as_usize() > 0x40000000 {
                    warn!("[PF_BAD_BACKEND] vaddr={:#x} backend=Linear/Shared", vaddr);
                }
                false
            }
            Self::Alloc { populate, align, ref page_filler } => {
                Self::handle_page_fault_alloc(vaddr, orig_flags, page_table, populate, align, page_filler.as_ref())
            }
            Self::FileCache { ref provider, start, file_offset, align, debug_name: _ } => {
                Self::handle_page_fault_filecache(
                    vaddr,
                    orig_flags,
                    page_table,
                    provider,
                    start,
                    file_offset,
                    align,
                )
            }
            Self::FileCacheShared { ref provider, start, file_offset, align, debug_name: _ } => {
                Self::handle_page_fault_filecache_shared(
                    vaddr,
                    orig_flags,
                    page_table,
                    provider,
                    start,
                    file_offset,
                    align,
                )
            }
        }
    }

    pub fn debug_kind(&self) -> &'static str {
        match self {
            Self::Linear { .. } => "Linear",
            Self::Alloc { .. } => "Alloc",
            Self::Shared { .. } => "Shared",
            Self::FileCache { .. } => "FileCache",
            Self::FileCacheShared { .. } => "FileCacheShared",
        }
    }

    pub fn debug_name(&self) -> Option<&str> {
        match self {
            Self::FileCache { debug_name, .. } | Self::FileCacheShared { debug_name, .. } => {
                debug_name.as_deref()
            }
            _ => None,
        }
    }
}
