use crate::page_iter_wrapper::{PAGE_SIZE_4K, PageIterWrapper};
use axalloc::{UsageKind, global_allocator};
use axhal::mem::{phys_to_virt, virt_to_phys};
use axhal::paging::{MappingFlags, PageSize, PageTable};
use memory_addr::{PhysAddr, VirtAddr};

#[cfg(feature = "cow")]
use crate::frameinfo::frame_table;

use super::Backend;

/// Allocates a physical frame, with an option to zero it out.
///
/// This function allocates physical memory with the specified alignment and
/// returns the corresponding physical address. If allocation fails, it returns `None`.
///
/// # Parameters
/// - `zeroed`: If `true`, the allocated memory will be zero-initialized.
/// - `align`: Alignment requirement for the allocated memory, must be a multiple of 4KiB.
///
/// # Returns
/// - `Some(PhysAddr)`: The physical address if the allocation is successful.
/// - `None`: Returned if the memory allocation fails.
///
/// # Notes
/// - This function uses the global memory allocator to allocate memory, with the size
///   determined by the `align` parameter (in page units).
/// - If `zeroed` is `true`, the function uses `unsafe` operations to zero out the memory.
/// - The allocated memory must be accessed via its physical address, which requires
///   conversion using `virt_to_phys`.
pub(crate) fn alloc_frame(zeroed: bool, align: PageSize) -> Option<PhysAddr> {
    let page_size: usize = align.into();
    let num_pages = page_size / PAGE_SIZE_4K;
    let vaddr = VirtAddr::from(
        global_allocator()
            .alloc_pages(num_pages, page_size, UsageKind::UserMem)
            .ok()?,
    );
    if zeroed {
        unsafe { core::ptr::write_bytes(vaddr.as_mut_ptr(), 0, page_size) };
    }
    let paddr = virt_to_phys(vaddr);

    #[cfg(feature = "cow")]
    frame_table().inc_ref(paddr);

    Some(paddr)
}

/// Frees a physical frame of memory with the specified alignment.
///
/// This function converts the given physical address to a virtual address,
/// and then frees the corresponding memory pages using the global memory allocator.
/// The size of the memory to be freed is determined by the `align` parameter,
/// which must be a multiple of 4KiB.
///
/// If `cow` feature is enabled, this function decreases the reference count associated with the frame.
/// When the reference count reaches 1, it actually frees the frame memory.
///
/// # Parameters
/// - `frame`: The physical address of the memory to be freed.
/// - `align`: The alignment requirement for the memory, must be a multiple of 4KiB.
///
/// # Notes
/// - This function assumes that the provided `frame` was allocated using `alloc_frame`,
///   otherwise undefined behavior may occur.
/// - If the deallocation fails, the function will call `panic!`. Details about
///   the failure can be obtained from the global memory allocator's error messages.
pub(crate) fn dealloc_frame(frame: PhysAddr, align: PageSize) {
    #[cfg(feature = "cow")]
    if frame_table().dec_ref(frame) > 1 {
        return;
    }

    let vaddr = phys_to_virt(frame);
    let page_size: usize = align.into();
    #[cfg(target_arch = "loongarch64")]
    unsafe {
        core::ptr::write_bytes(vaddr.as_mut_ptr(), 0, page_size);
    }
    let num_pages = page_size / PAGE_SIZE_4K;
    global_allocator().dealloc_pages(vaddr.as_usize(), num_pages, UsageKind::UserMem);
}

impl Backend {
    /// Creates a new allocation mapping backend.
    pub const fn new_alloc(populate: bool, align: PageSize) -> Self {
        Self::Alloc { populate, align, page_filler: None }
    }

    /// Creates a new allocation mapping backend with a page filler callback.
    ///
    /// The `page_filler` is called during page fault handling to populate
    /// newly allocated pages with data (e.g., from a file) instead of
    /// zero-filling them.
    pub fn new_alloc_with_filler(
        populate: bool,
        align: PageSize,
        page_filler: super::PageFiller,
    ) -> Self {
        Self::Alloc { populate, align, page_filler: Some(page_filler) }
    }

    pub(crate) fn map_alloc(
        start: VirtAddr,
        size: usize,
        flags: MappingFlags,
        pt: &mut PageTable,
        populate: bool,
        align: PageSize,
    ) -> bool {
        debug!(
            "map_alloc: [{:#x}, {:#x}) {:?} (populate={})",
            start,
            start + size,
            flags,
            populate
        );
        if populate {
            // allocate all possible physical frames for populated mapping.
            if let Some(iter) = PageIterWrapper::new(start, start + size, align) {
                for addr in iter {
                    if let Some(frame) = alloc_frame(true, align) {
                        if let Ok(tlb) = pt.map(addr, frame, align, flags) {
                            tlb.ignore(); // TLB flush on map is unnecessary, as there are no outdated mappings.
                        } else {
                            return false;
                        }
                    }
                }
            }
        } else {
            // create mapping entries on demand later in `handle_page_fault_alloc`.
        }
        true
    }

    pub(crate) fn unmap_alloc(
        start: VirtAddr,
        size: usize,
        pt: &mut PageTable,
        _populate: bool,
        align: PageSize,
    ) -> bool {
        debug!("unmap_alloc: [{:#x}, {:#x})", start, start + size);
        #[cfg(target_arch = "loongarch64")]
        let mut freed_frames: alloc::vec::Vec<(PhysAddr, PageSize)> = alloc::vec::Vec::new();
        if let Some(iter) = PageIterWrapper::new(start, start + size, align) {
            for addr in iter {
                if let Ok((frame, _page_size, tlb)) = pt.unmap(addr) {
                    // Deallocate the physical frame if there is a mapping in the
                    // page table.
                    #[cfg(target_arch = "riscv64")]
                    {
                        tlb.flush();
                        dealloc_frame(frame, align);
                    }
                    #[cfg(target_arch = "loongarch64")]
                    {
                        tlb.ignore();
                        freed_frames.push((frame, align));
                    }
                } else {
                    // Deallocation is needn't if the page is not mapped.
                }
            }
        }
        #[cfg(target_arch = "loongarch64")]
        {
            axhal::arch::shootdown_tlb_range(start, size);
            for (frame, page_align) in freed_frames {
                dealloc_frame(frame, page_align);
            }
        }
        true
    }

    pub(crate) fn handle_page_fault_alloc(
        vaddr: VirtAddr,
        mut orig_flags: MappingFlags,
        pt: &mut PageTable,
        _populate: bool,
        align: PageSize,
        page_filler: Option<&super::PageFiller>,
    ) -> bool {
        // RISC-V 要求可写必可读
        if orig_flags.contains(MappingFlags::WRITE) {
            orig_flags |= MappingFlags::READ;
        }
        {
            let va = vaddr.as_usize();
            // PTE 已存在→补上权限并刷 TLB。RISC-V 要求可写必可读
            if let Ok((_paddr, _ps, _tlb)) = pt.query(vaddr) {
                let mut flags = orig_flags;
                if flags.contains(MappingFlags::WRITE) {
                    flags |= MappingFlags::READ;
                }
                trace!("[ALLOC_PTE_EXISTS] vaddr={:#x} flags={:?}", vaddr, flags);
                if let Ok((_, tlb)) = pt.protect(vaddr, flags) {
                    tlb.flush();
                }
                return true;
            }
            trace!("[ALLOC_NEW_PAGE] vaddr={:#x} flags={:?}", vaddr, orig_flags);
            // 文件映射：先分配不置零的页，由 page_filler 填入文件数据；
            // 匿名映射：直接分配零页。
            let zeroed = page_filler.is_none();
            let frame = alloc_frame(zeroed, align);
            if frame.is_none() {
                if va > 0x40000000 { warn!("[ALLOC_FAIL_FRAME] vaddr={:#x}", vaddr); }
                return false;
            }
            let frame = frame.unwrap();
            // 如果有 page_filler，从文件读数据填充页面
            if let Some(filler) = page_filler {
                let page_size: usize = align.into();
                let vaddr_page = phys_to_virt(frame);
                let buf = unsafe {
                    core::slice::from_raw_parts_mut(vaddr_page.as_mut_ptr(), page_size)
                };
                filler(vaddr, buf);
                trace!("[ALLOC_FILL_FILE] vaddr={:#x} paddr={:#x} size={:#x}", vaddr, frame, page_size);
            } else {
                trace!("[ALLOC_ZERO_PAGE] vaddr={:#x} paddr={:#x}", vaddr, frame);
            }
            if pt.map(vaddr, frame, align, orig_flags).map(|tlb| tlb.flush()).is_err() {
                if va > 0x40000000 { warn!("[ALLOC_FAIL_MAP] vaddr={:#x}", vaddr); }
                return false;
            }
            trace!("[ALLOC_MAP_OK] vaddr={:#x} paddr={:#x}", vaddr, frame);
            true
        }
    }
}
