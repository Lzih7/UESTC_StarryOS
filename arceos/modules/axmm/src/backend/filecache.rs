//! File-backed read-only page-cache mapping backend.
//!
//! See [`super::Backend::FileCache`] and the `FilePageProvider` trait. This
//! backend supplies physical frames on demand from an external file page cache
//! and maps them read-only into user address spaces, so that many processes
//! exec'ing the same binary share the same physical text/rodata pages without
//! per-exec whole-file reads or copies.

use alloc::sync::Arc;
use axhal::paging::{MappingFlags, PageSize, PageTable};
use memory_addr::{PhysAddr, VirtAddr};

use crate::page_iter_wrapper::PageIterWrapper;
#[cfg(feature = "cow")]
use crate::frameinfo::frame_table;

use super::{Backend, FilePageProvider};

impl Backend {
    /// Creates a new file-backed page-cache mapping backend.
    ///
    /// `start` is the area's starting virtual address; `file_offset` is the
    /// byte offset within the backing file that corresponds to `start`.
    pub fn new_filecache(
        provider: Arc<dyn FilePageProvider>,
        start: VirtAddr,
        file_offset: usize,
        align: PageSize,
        debug_name: Option<Arc<str>>,
    ) -> Self {
        Self::FileCache {
            provider,
            start,
            file_offset,
            align,
            debug_name,
        }
    }

    /// Creates a new writable shared file-backed page-cache mapping backend.
    pub fn new_filecache_shared(
        provider: Arc<dyn FilePageProvider>,
        start: VirtAddr,
        file_offset: usize,
        align: PageSize,
        debug_name: Option<Arc<str>>,
    ) -> Self {
        Self::FileCacheShared {
            provider,
            start,
            file_offset,
            align,
            debug_name,
        }
    }

    /// Unmaps a `FileCache` range: removes page-table entries but does **not**
    /// free the physical frames — they are owned by the page cache (provider)
    /// and remain resident for sharing/reuse.
    pub(crate) fn unmap_filecache(
        start: VirtAddr,
        size: usize,
        pt: &mut PageTable,
        align: PageSize,
        drop_mapping_ref: bool,
    ) -> bool {
        if let Some(iter) = PageIterWrapper::new(start, start + size, align) {
            for addr in iter {
                if let Ok((frame, _page_size, tlb)) = pt.unmap(addr) {
                    tlb.flush();
                    // Release this mapping's reference (taken on fault). The
                    // cache-owned frame keeps refcount >= 1 and stays resident;
                    // a COW private copy drops to 0 and is leaked in v1 (text
                    // COW is rare). dec_ref returns the old count.
                    #[cfg(feature = "cow")]
                    if drop_mapping_ref {
                        let _ = frame_table().dec_ref(frame);
                    }
                }
            }
        }
        #[cfg(target_arch = "loongarch64")]
        axhal::arch::shootdown_tlb_range(start, size);
        true
    }

    /// `mprotect` on a (lazily populated) `FileCache` region: only re-protect
    /// pages that are currently mapped; skip holes — they will pick up the
    /// area's flags when faulted in later. Returns true (best-effort).
    pub(crate) fn protect_filecache(
        start: VirtAddr,
        size: usize,
        new_flags: MappingFlags,
        pt: &mut PageTable,
        align: PageSize,
    ) -> bool {
        let page_size: usize = align.into();
        let mut cur = start.as_usize();
        let end = start.as_usize() + size;
        while cur < end {
            let va = VirtAddr::from(cur);
            if pt.query(va).is_ok() {
                if let Ok((_, tlb)) = pt.protect(va, new_flags) {
                    tlb.flush();
                    axhal::arch::sync_lazy_user_mapping(new_flags);
                }
            }
            cur += page_size;
        }
        #[cfg(target_arch = "loongarch64")]
        axhal::arch::shootdown_tlb_range(start, size);
        true
    }

    /// Page-fault handler for `FileCache`: resolve the faulting vaddr to a file
    /// offset, obtain (populate) the cached frame from the provider, and map it
    /// read-only.
    pub(crate) fn handle_page_fault_filecache_common(
        vaddr: VirtAddr,
        orig_flags: MappingFlags,
        pt: &mut PageTable,
        provider: &Arc<dyn FilePageProvider>,
        start: VirtAddr,
        file_offset: usize,
        align: PageSize,
        shared_writable: bool,
    ) -> bool {
        let mut flags = orig_flags;
        if !shared_writable && flags.contains(MappingFlags::WRITE) {
            flags -= MappingFlags::WRITE;
            flags |= MappingFlags::READ;
        } else if shared_writable && flags.contains(MappingFlags::WRITE) {
            flags |= MappingFlags::READ;
        }

        // Already mapped (e.g. concurrent fault on the same vaddr)? Just
        // re-assert permissions and return.
        if pt.query(vaddr).is_ok() {
            if let Ok((_, tlb)) = pt.protect(vaddr, flags) {
                tlb.flush();
                axhal::arch::sync_lazy_user_mapping(flags);
            }
            return true;
        }

        let page_size: usize = align.into();
        // Faulting vaddr -> byte offset within the backing file.
        let va_off = vaddr.as_usize().saturating_sub(start.as_usize());
        let foff = (va_off.wrapping_add(file_offset)) as u64;
        // The provider keys pages by page index; round down to a page boundary.
        let foff_page = foff - (foff % page_size as u64);

        let frame: PhysAddr = match provider.get_page(foff_page, align) {
            Some(f) => f,
            None => {
                warn!("[PF_NONE] get_page returned None vaddr={:#x} foff={}", vaddr, foff_page);
                return false;
            }
        };

        // Take a per-mapping reference so that a write to this (nominally
        // read-only) page triggers copy-on-write rather than writing the shared
        // cache frame in place. ld.so text relocations / mprotect can reach
        // here; without this the cache frame would be corrupted across all
        // mappings. The cache retains its own ownership refcount (from
        // allocation), so refcount stays >= 2 while mapped => COW copies.
        #[cfg(feature = "cow")]
        if !shared_writable {
            frame_table().inc_ref(frame);
        }

        match pt.map(vaddr, frame, align, flags) {
            Ok(tlb) => {
                // Fresh map: the fault proves the PTE was absent, so there is no
                // stale TLB entry to invalidate — ignore (matching the Alloc
                // backend). Calling flush() here would issue a global TLB
                // shootdown per fault, which is catastrophic for large binaries
                // (e.g. cargo's 26 MiB text) under SMP.
                if axhal::arch::lazy_user_mapping_requires_tlb_flush(flags) {
                    tlb.flush();
                } else {
                    tlb.ignore();
                }
                axhal::arch::sync_lazy_user_mapping(flags);
                true
            }
            Err(_) => {
                // Lost a race with another fault on the same vaddr: protect
                // the existing mapping instead.
                if let Ok((_, tlb)) = pt.protect(vaddr, flags) {
                    tlb.flush();
                    axhal::arch::sync_lazy_user_mapping(flags);
                    true
                } else {
                    false
                }
            }
        }
    }

    /// Page-fault handler for read-only `FileCache`.
    pub(crate) fn handle_page_fault_filecache(
        vaddr: VirtAddr,
        orig_flags: MappingFlags,
        pt: &mut PageTable,
        provider: &Arc<dyn FilePageProvider>,
        start: VirtAddr,
        file_offset: usize,
        align: PageSize,
    ) -> bool {
        Backend::handle_page_fault_filecache_common(
            vaddr,
            orig_flags,
            pt,
            provider,
            start,
            file_offset,
            align,
            false,
        )
    }

    /// Page-fault handler for writable shared `FileCacheShared`.
    pub(crate) fn handle_page_fault_filecache_shared(
        vaddr: VirtAddr,
        orig_flags: MappingFlags,
        pt: &mut PageTable,
        provider: &Arc<dyn FilePageProvider>,
        start: VirtAddr,
        file_offset: usize,
        align: PageSize,
    ) -> bool {
        Backend::handle_page_fault_filecache_common(
            vaddr,
            orig_flags,
            pt,
            provider,
            start,
            file_offset,
            align,
            true,
        )
    }
}
