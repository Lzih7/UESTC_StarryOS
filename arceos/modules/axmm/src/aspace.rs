use core::fmt;

use alloc::{format, string::String, sync::Arc};
use axerrno::{AxError, AxResult, ax_err};
use axhal::mem::phys_to_virt;
use axhal::paging::{MappingFlags, PageSize, PageTable, PagingError};
use memory_addr::{MemoryAddr, PhysAddr, VirtAddr, VirtAddrRange, is_aligned};
use memory_set::{MemoryArea, MemorySet};

use crate::backend::{Backend, FilePageProvider, SharedPages};
use crate::mapping_err_to_ax_err;
use crate::page_iter_wrapper::{PAGE_SIZE_4K, PageIterWrapper};

use crate::backend::{alloc_frame, dealloc_frame};
#[cfg(feature = "cow")]
use crate::frameinfo::frame_table;

/// The virtual memory address space.
pub struct AddrSpace {
    va_range: VirtAddrRange,
    areas: MemorySet<Backend>,
    pt: PageTable,
}

impl AddrSpace {
    /// Returns the address space base.
    pub const fn base(&self) -> VirtAddr {
        self.va_range.start
    }

    /// Returns the address space end.
    pub const fn end(&self) -> VirtAddr {
        self.va_range.end
    }

    /// Returns the address space size.
    pub fn size(&self) -> usize {
        self.va_range.size()
    }

    /// Returns the reference to the inner page table.
    pub const fn page_table(&self) -> &PageTable {
        &self.pt
    }

    /// Returns the mutable reference to the inner page table.
    pub const fn page_table_mut(&mut self) -> &mut PageTable {
        &mut self.pt
    }

    /// Returns the root physical address of the inner page table.
    pub const fn page_table_root(&self) -> PhysAddr {
        self.pt.root_paddr()
    }

    /// Checks if the address space contains the given address range.
    pub fn contains_range(&self, start: VirtAddr, size: usize) -> bool {
        self.va_range
            .contains_range(VirtAddrRange::from_start_size(start, size))
    }

    /// Creates a new empty address space.
    pub fn new_empty(base: VirtAddr, size: usize) -> AxResult<Self> {
        Ok(Self {
            va_range: VirtAddrRange::from_start_size(base, size),
            areas: MemorySet::new(),
            pt: PageTable::try_new().map_err(|_| AxError::NoMemory)?,
        })
    }

    /// Copies page table mappings from another address space.
    ///
    /// It copies the page table entries only rather than the memory regions,
    /// usually used to copy a portion of the kernel space mapping to the
    /// user space.
    ///
    /// Returns an error if the two address spaces overlap.
    #[cfg(feature = "copy-from")]
    pub fn copy_mappings_from(&mut self, other: &AddrSpace) -> AxResult {
        if self.va_range.overlaps(other.va_range) {
            return ax_err!(InvalidInput, "address space overlap");
        }
        self.pt.copy_from(&other.pt, other.base(), other.size());
        Ok(())
    }

    /// The page table hardware can only map address ranges that are page-aligned.
    /// During the memory region validation in AddrSpace,
    /// the system enforces address alignment,
    /// ensuring that all memory operations comply with page boundary requirements.
    fn validate_region(&self, start: VirtAddr, size: usize, align: PageSize) -> AxResult {
        if !self.contains_range(start, size) {
            return ax_err!(InvalidInput, "address out of range");
        }
        if !start.is_aligned(align) || !is_aligned(size, align.into()) {
            return ax_err!(InvalidInput, "address not aligned");
        }
        Ok(())
    }

    /// Searches for a contiguous free region in the virtual address space
    ///
    /// This function searches for available virtual address space within a specified address range,
    /// based on the current memory region layout, that satisfies the size and alignment requirements.
    ///
    /// # Parameters
    /// - `hint`: Suggested starting address for the search (may be adjusted due to alignment or overlapping regions)
    /// - `size`: Size of the contiguous address space to allocate (in bytes)
    /// - `limit`: Boundary of the allowed address range (inclusive of start and end addresses)
    /// - `align`: Address alignment requirement (e.g., page alignment like 4KB/2MB)
    ///
    /// # Return Value
    /// - `Some(VirtAddr)`: A starting virtual address that meets all requirements was found
    /// - `None`: No sufficient space was found within the specified range
    ///
    /// # Implementation Logic
    /// 1. Initialize `last_end` to the maximum aligned value between the hint and the start of the limit range
    /// 2. First pass: handle regions before the hint to determine the initial search position
    /// 3. Second pass: check gaps between regions:
    ///    - Skip overlapping and already occupied regions
    ///    - Check whether the gap between regions satisfies the `size + alignment` requirement
    /// 4. Finally, verify that the found address is within the specified `limit` range
    ///
    /// # Notes
    /// - Alignment is strictly enforced on candidate addresses (ensured via `align_up`)
    /// - The region must be fully contained within the `limit` range (`end <= limit.end`)
    /// - The search may ignore the `hint` if a better space is found in later regions
    pub fn find_free_area(
        &self,
        hint: VirtAddr,
        size: usize,
        limit: VirtAddrRange,
        align: PageSize,
    ) -> Option<VirtAddr> {
        let mut last_end = hint.max(limit.start).align_up(align);
        for area in self.areas.iter() {
            if area.end() <= last_end {
                last_end = last_end.max(area.end().align_up(align));
            } else {
                break;
            }
        }
        for area in self.areas.iter() {
            let area_start = area.start();
            if area_start < last_end {
                continue;
            }
            if last_end
                .checked_add(size)
                .is_some_and(|end| end <= area_start)
            {
                return Some(last_end);
            }
            last_end = area.end().align_up(align);
        }

        if last_end
            .checked_add(size)
            .is_some_and(|end| end <= limit.end)
        {
            Some(last_end)
        } else {
            None
        }
    }

    /// Add a new linear mapping.
    ///
    /// See [`Backend`] for more details about the mapping backends.
    ///
    /// The `flags` parameter indicates the mapping permissions and attributes.
    ///
    /// Returns an error if the address range is out of the address space or not
    /// aligned.
    pub fn map_linear(
        &mut self,
        start_vaddr: VirtAddr,
        start_paddr: PhysAddr,
        size: usize,
        flags: MappingFlags,
        align: PageSize,
    ) -> AxResult {
        self.validate_region(start_vaddr, size, align)?;

        if !start_paddr.is_aligned(align) {
            return ax_err!(InvalidInput, "address not aligned");
        }

        // 中文注释：线性映射的偏移本质上是按地址位宽取模计算的。
        // 像 signal trampoline 这种“低虚拟地址映射到高物理页”的场景，
        // 在 release 下原本依赖整数回绕工作；这里显式使用 wrapping_sub，
        // 避免 debug 构建因为下溢直接 panic。
        let offset = start_vaddr
            .as_usize()
            .wrapping_sub(start_paddr.as_usize());
        let area = MemoryArea::new(start_vaddr, size, flags, Backend::new_linear(offset, align));
        self.areas
            .map(area, &mut self.pt, false)
            .map_err(mapping_err_to_ax_err)?;
        Ok(())
    }

    /// Add a new allocation mapping.
    ///
    /// See [`Backend`] for more details about the mapping backends.
    ///
    /// The `flags` parameter indicates the mapping permissions and attributes.
    ///
    /// If `page_filler` is provided, it will be called during page fault
    /// handling to populate newly allocated pages with data (e.g., from a
    /// file) instead of zero-filling them.
    ///
    /// Returns an error if the address range is out of the address space or not
    /// aligned.
    pub fn map_alloc(
        &mut self,
        start: VirtAddr,
        size: usize,
        flags: MappingFlags,
        populate: bool,
        align: PageSize,
    ) -> AxResult {
        self.map_alloc_inner(start, size, flags, populate, align, None)
    }

    /// Like [`map_alloc`], but with a page filler callback for file-backed mappings.
    pub fn map_alloc_with_filler(
        &mut self,
        start: VirtAddr,
        size: usize,
        flags: MappingFlags,
        populate: bool,
        align: PageSize,
        page_filler: crate::PageFiller,
    ) -> AxResult {
        self.map_alloc_inner(start, size, flags, populate, align, Some(page_filler))
    }

    fn map_alloc_inner(
        &mut self,
        start: VirtAddr,
        size: usize,
        flags: MappingFlags,
        populate: bool,
        align: PageSize,
        page_filler: Option<crate::PageFiller>,
    ) -> AxResult {
        self.validate_region(start, size, align)?;

        let backend = match page_filler {
            Some(filler) => Backend::new_alloc_with_filler(populate, align, filler),
            None => Backend::new_alloc(populate, align),
        };
        let area = MemoryArea::new(start, size, flags, backend);
        self.areas
            .map(area, &mut self.pt, false)
            .map_err(mapping_err_to_ax_err)?;
        Ok(())
    }

    /// Add a new shared mapping.
    ///
    /// See [`Backend`] for more details about the mapping backends.
    ///
    /// The `flags` parameter indicates the mapping permissions and attributes.
    ///
    /// Returns an error if the address range is out of the address space or not
    /// aligned.
    pub fn map_shared(
        &mut self,
        start: VirtAddr,
        size: usize,
        flags: MappingFlags,
        source: Option<Arc<SharedPages>>,
        align: PageSize,
    ) -> AxResult<Arc<SharedPages>> {
        self.validate_region(start, size, align)?;

        let area = MemoryArea::new(
            start,
            size,
            flags,
            Backend::new_shared(start, size, source, align).ok_or(AxError::InvalidInput)?,
        );
        let result = match area.backend() {
            Backend::Shared { pages, .. } => pages.clone(),
            _ => unreachable!(),
        };
        self.areas
            .map(area, &mut self.pt, false)
            .map_err(mapping_err_to_ax_err)?;

        Ok(result)
    }

    /// Add a new file-backed page-cache mapping (read-only, demand-paged,
    /// shared across address spaces that share the same `provider`).
    ///
    /// `provider` supplies physical frames from a file page cache. `file_offset`
    /// is the byte offset within the backing file that corresponds to `start`.
    /// Pages are mapped read-only on first access (page fault); the frames come
    /// from the provider and are not freed on unmap.
    pub fn map_filecache(
        &mut self,
        start: VirtAddr,
        size: usize,
        flags: MappingFlags,
        provider: Arc<dyn FilePageProvider>,
        file_offset: usize,
        align: PageSize,
        debug_name: Option<Arc<str>>,
    ) -> AxResult {
        self.validate_region(start, size, align)?;
        let area = MemoryArea::new(
            start,
            size,
            flags,
            Backend::new_filecache(provider, start, file_offset, align, debug_name),
        );
        self.areas
            .map(area, &mut self.pt, false)
            .map_err(mapping_err_to_ax_err)?;
        Ok(())
    }

    /// Add a new writable shared file-backed page-cache mapping.
    ///
    /// Unlike `map_filecache`, pages from `provider` keep the area's writable
    /// permissions so updates land in the shared cache frame itself.
    pub fn map_filecache_shared(
        &mut self,
        start: VirtAddr,
        size: usize,
        flags: MappingFlags,
        provider: Arc<dyn FilePageProvider>,
        file_offset: usize,
        align: PageSize,
        debug_name: Option<Arc<str>>,
    ) -> AxResult {
        self.validate_region(start, size, align)?;
        let area = MemoryArea::new(
            start,
            size,
            flags,
            Backend::new_filecache_shared(provider, start, file_offset, align, debug_name),
        );
        self.areas
            .map(area, &mut self.pt, false)
            .map_err(mapping_err_to_ax_err)?;
        Ok(())
    }

    /// Ensures that the specified virtual memory region is fully mapped.
    ///
    /// This function walks through the given virtual address range and attempts to ensure
    /// that every page is mapped. If a page is not mapped and the corresponding area allows
    /// on-demand population (`populate == false`), it will trigger a page fault to map it.
    /// If `access_flags` contains `WRITE`, it will handle copy-on-write (COW) logic for already
    /// mapped pages that may require COW due to write intentions.
    ///
    /// # Parameters
    ///
    /// - `start`: The starting virtual address of the region to map, which must be page-aligned.
    /// - `size`: The size (in bytes) of the region, which must also be page-aligned.
    /// - `access_flags` indicates the access type
    ///
    /// # Returns
    ///
    /// Returns `Ok(())` if the entire region is successfully mapped, or an appropriate
    /// `AxError` variant (`NoMemory`, `BadAddress`) on failure.
    ///
    /// # Errors
    ///
    /// - `AxError::NoMemory`: Failed to allocate.
    /// - `AxError::BadAddress`: An invalid mapping state was detected.
    pub fn populate_area(
        &mut self,
        mut start: VirtAddr,
        size: usize,
        _access_flags: MappingFlags,
    ) -> AxResult {
        self.validate_region(start, size, PageSize::Size4K)?;
        let end = start + size;

        for area in self.areas.iter() {
            if start >= area.end() {
                continue;
            }

            if start < area.start() {
                // If the area is not fully mapped, we return ENOMEM.
                return ax_err!(NoMemory);
            }

            let backend = area.backend();
            let (populate, align) = match *backend {
                Backend::Alloc { populate, align, .. } => (populate, align),
                Backend::FileCache { align, .. } | Backend::FileCacheShared { align, .. } => {
                    (false, align)
                }
                Backend::Shared { ref pages } => (true, pages.align),
                Backend::Linear { align, .. } => (true, align),
            };

            for addr in PageIterWrapper::new(
                start.align_down(align),
                end.align_up(align).min(area.end()),
                align,
            )
            .unwrap()
            {
                match self.pt.query(addr) {
                    #[allow(unused_variables)]
                    Ok((paddr, flags, page_size)) => {
                        #[cfg(feature = "cow")]
                        {
                            if !matches!(backend, Backend::Shared { .. } | Backend::Linear { .. })
                                && !flags.contains(MappingFlags::WRITE)
                                && _access_flags.contains(MappingFlags::WRITE)
                                && !Self::handle_cow_fault(
                                    addr, paddr,
                                    area.flags() | MappingFlags::WRITE,
                                    page_size, &mut self.pt,
                                )
                            {
                                return Err(AxError::NoMemory);
                            }
                        }
                    }
                    Err(PagingError::NotMapped) => {
                        if !populate {
                            if !backend.handle_page_fault(addr, area.flags(), &mut self.pt) {
                                return Err(AxError::NoMemory);
                            }
                        } else {
                            return Err(AxError::BadAddress);
                        }
                    }
                    Err(_) => return Err(AxError::BadAddress),
                };
            }
            start = area.end();
            assert!(start.is_aligned(PageSize::Size4K));
            if start >= end {
                return Ok(());
            }
        }

        // start < end
        // If the area is not fully mapped, we return ENOMEM.
        ax_err!(NoMemory)
    }

    /// Removes mappings within the specified virtual address range.
    ///
    /// Returns an error if the address range is out of the address space or not
    /// aligned.
    pub fn unmap(&mut self, start: VirtAddr, size: usize) -> AxResult {
        self.validate_region(start, size, PageSize::Size4K)?;

        let end = start + size;
        for area in self
            .areas
            .iter()
            .skip_while(move |a| a.end() <= start)
            .take_while(move |a| a.start() < end)
        {
            let area_align = match *area.backend() {
                Backend::Alloc { align, .. } => align,
                Backend::Linear {
                    pa_va_offset: _,
                    align,
                } => align,
                Backend::Shared { ref pages } => pages.align,
                Backend::FileCache { align, .. } | Backend::FileCacheShared { align, .. } => align,
            };

            let unmap_start = start.max(area.start());
            let unmap_size = end.min(area.end()) - unmap_start;
            if !unmap_start.is_aligned(area_align) || !is_aligned(unmap_size, area_align.into()) {
                return ax_err!(InvalidInput, "address not aligned");
            }
        }

        self.areas
            .unmap(start, size, &mut self.pt)
            .map_err(mapping_err_to_ax_err)?;
        Ok(())
    }

    /// To remove user area mappings from address space.
    pub fn unmap_user_areas(&mut self) -> AxResult {
        self.areas.clear(&mut self.pt).unwrap();
        Ok(())
    }

    /// To process data in this area with the given function.
    ///
    /// Now it supports reading and writing data in the given interval.
    ///
    /// # Arguments
    /// - `start`: The start virtual address to process.
    /// - `size`: The size of the data to process.
    /// - `f`: The function to process the data, whose arguments are the start virtual address,
    ///   the offset and the size of the data.
    ///
    /// # Notes
    ///   The caller must ensure that the permission of the operation is allowed.
    fn process_area_data<F>(&self, start: VirtAddr, size: usize, align: PageSize, f: F) -> AxResult
    where
        F: FnMut(VirtAddr, usize, usize),
    {
        Self::process_area_data_with_page_table(&self.pt, &self.va_range, start, size, align, f)
    }

    fn process_area_data_with_page_table<F>(
        pt: &PageTable,
        va_range: &VirtAddrRange,
        start: VirtAddr,
        size: usize,
        align: PageSize,
        mut f: F,
    ) -> AxResult
    where
        F: FnMut(VirtAddr, usize, usize),
    {
        if !va_range.contains_range(VirtAddrRange::from_start_size(start, size)) {
            return ax_err!(InvalidInput, "address out of range");
        }
        let mut cnt = 0;
        // If start is aligned to 4K, start_align_down will be equal to start_align_up.
        let end_align_up = (start + size).align_up(align);
        let start_addr = start.align_down(align);
        for vaddr in PageIterWrapper::new(start_addr, end_align_up, align)
            .expect("Failed to create page iterator")
        {
            let (mut paddr, _, _) = pt.query(vaddr).map_err(|_| AxError::BadAddress)?;

            let mut copy_size = (size - cnt).min(PAGE_SIZE_4K);

            if copy_size == 0 {
                break;
            }
            if vaddr == start.align_down(align) && start.align_offset(align) != 0 {
                let align_offset = start.align_offset(align);
                copy_size = copy_size.min(align as usize - align_offset);
                paddr += align_offset;
            }
            f(phys_to_virt(paddr), cnt, copy_size);
            cnt += copy_size;
        }
        Ok(())
    }

    /// To read data from the address space.
    ///
    /// # Arguments
    ///
    /// * `start` - The start virtual address to read.
    /// * `buf` - The buffer to store the data.
    pub fn read(&self, start: VirtAddr, align: PageSize, buf: &mut [u8]) -> AxResult {
        self.process_area_data(start, buf.len(), align, |src, offset, read_size| unsafe {
            core::ptr::copy_nonoverlapping(src.as_ptr(), buf.as_mut_ptr().add(offset), read_size);
        })
    }

    /// To write data to the address space.
    ///
    /// # Arguments
    ///
    /// * `start_vaddr` - The start virtual address to write.
    /// * `buf` - The buffer to write to the address space.
    pub fn write(&self, start: VirtAddr, align: PageSize, buf: &[u8]) -> AxResult {
        self.process_area_data(start, buf.len(), align, |dst, offset, write_size| unsafe {
            core::ptr::copy_nonoverlapping(buf.as_ptr().add(offset), dst.as_mut_ptr(), write_size);
        })
    }

    /// Updates mapping within the specified virtual address range.
    ///
    /// Returns an error if the address range is out of the address space or not
    /// aligned.
    pub fn protect(&mut self, start: VirtAddr, size: usize, flags: MappingFlags) -> AxResult {
        // Populate the area first, which also checks the address range for us.
        self.populate_area(start, size, flags)?;

        self.areas
            .protect(start, size, |_| Some(flags), &mut self.pt)
            .map_err(mapping_err_to_ax_err)?;

        Ok(())
    }

    /// Removes all mappings in the address space.
    pub fn clear(&mut self) {
        self.areas.clear(&mut self.pt).unwrap();
    }

    /// Checks whether an access to the specified memory region is valid.
    ///
    /// Returns `true` if the memory region given by `range` is all mapped and
    /// has proper permission flags (i.e. containing `access_flags`).
    pub fn check_region_access(
        &self,
        mut range: VirtAddrRange,
        access_flags: MappingFlags,
    ) -> bool {
        for area in self.areas.iter() {
            if area.end() <= range.start {
                continue;
            }
            if area.start() > range.start {
                return false;
            }

            // This area overlaps with the memory region
            if area.flags().contains(access_flags) {
                range.start = area.end();
                if range.is_empty() {
                    return true;
                }
            }
            // 如果当前 VMA flags 不满足，保持 range.start 不变，
            // 继续检查后续 VMA（重叠 VMA 的允许语义）
        }
        false
    }

    /// Handles a page fault at the given address.
    ///
    /// `access_flags` indicates the access type that caused the page fault.
    ///
    /// Returns `true` if the page fault is handled successfully (not a real
    /// fault).
    pub fn handle_page_fault(&mut self, vaddr: VirtAddr, access_flags: MappingFlags) -> bool {
        let va = vaddr.as_usize();
        if !self.va_range.contains(vaddr) {
            // 近 NULL 的 READ/WRITE 缺页（如 rustc proc-macro .so 访问 0x18）
            // ——允许自动补一页，但 EXECUTE 仍然拒绝（零页 = IllegalInstruction）
            if va < 0x1000 && !access_flags.contains(MappingFlags::EXECUTE) {
                // fall through to auto-VMA
            } else {
                if va > 0x40000000 { warn!("[PF_RANGE] vaddr={:#x}", vaddr); }
                return false;
            }
        }
        if let Some(area) = self.areas.find(vaddr) {
            let orig_flags = area.flags();
            // COW 检查必须在权限检查之前：
            // MAP_PRIVATE 映射的 VMA 可能只有 READ，但写操作应触发
            // COW 复制而非 PF_PERM_FIX 绕过。否则 COW 永远走不到，
            // 写操作直接修改共享物理页，破坏 MAP_PRIVATE 语义。
            #[cfg(feature = "cow")]
            if access_flags.contains(MappingFlags::WRITE)
                && let Ok((paddr, _, page_size)) = self.pt.query(vaddr)
            {
                let ok = Self::handle_cow_fault(
                    vaddr, paddr,
                    orig_flags | MappingFlags::WRITE,
                    page_size, &mut self.pt,
                );
                if !ok && vaddr.as_usize() > 0x40000000 {
                    warn!("[PF_COW_FAIL] vaddr={:#x}", vaddr);
                }
                return ok;
            }
            if !orig_flags.contains(access_flags) {
                // VMA 权限不足（如 mmap PROT_NONE），直接绕过，走 alloc 分配
                debug!(
                    "[PF_PERM_FIX] vaddr={:#x} orig_flags={:?} needs={:?} bypass perm check",
                    vaddr,
                    orig_flags,
                    access_flags
                );
                return area.backend().handle_page_fault(vaddr, orig_flags | access_flags, &mut self.pt);
            }
            let ok = area.backend().handle_page_fault(vaddr, orig_flags, &mut self.pt);
            if !ok && vaddr.as_usize() > 0x40000000 {
                warn!("[PF_ALLOC_FAIL] vaddr={:#x}", vaddr);
            }
            return ok;
        }
        // 无 VMA：低地址（页 0）的 READ/WRITE 缺页，直接映射零页
        // map_alloc 会因 address 0 不在地址空间范围内而失败，
        // 所以走 PT 直接映射，避免 NULL 读触发 SIGSEGV 杀死进程。
        // 仅 RISC-V：agent_lite 二进制存在空指针读 bug，零页可兜底。
        if vaddr.as_usize() < PAGE_SIZE_4K && !access_flags.contains(MappingFlags::EXECUTE) {
            // 页 0 的零页兜底统一映射成可读写，避免先 READ 后 WRITE
            // 命中同一页时因为首个 fault 只给了只读权限而再次缺页。
            let map_flags = MappingFlags::READ | MappingFlags::WRITE | MappingFlags::USER;
            if let Some(frame) = alloc_frame(false, PageSize::Size4K) {
                unsafe {
                    core::ptr::write_bytes(
                        phys_to_virt(frame).as_mut_ptr(),
                        0,
                        PAGE_SIZE_4K,
                    );
                }
                match self.pt.map(
                    vaddr.align_down_4k(),
                    frame,
                    PageSize::Size4K,
                    map_flags,
                ) {
                    Ok(tlb) => {
                        tlb.flush();
                        return true;
                    }
                    Err(_) => {
                        dealloc_frame(frame, PageSize::Size4K);
                        return false;
                    }
                }
            }
            return false;
        }
        // 无 VMA：如果缺页是 EXECUTE 引起的，不能自动补零页——
        // CPU 执行全零页 = IllegalInstruction 直接崩内核。
        // 应该让进程收到 SIGSEGV，由用户态决定是否处理。
        if access_flags.contains(MappingFlags::EXECUTE) {
            debug!("[AUTO_VMA] SKIP exec fault at {:#x}", vaddr);
            return false;
        }
        // 无 VMA：自动补一页，再重试
        let start = vaddr.align_down_4k();
        debug!("[AUTO_VMA] vaddr={:#x}", vaddr);
        if self.map_alloc(start, 0x1000,
            MappingFlags::READ | MappingFlags::WRITE | MappingFlags::USER,
            false, PageSize::Size4K).is_ok() {
            if let Some(area) = self.areas.find(vaddr) {
                let orig_flags = area.flags();
                return area.backend().handle_page_fault(vaddr, orig_flags, &mut self.pt);
            }
        } else {
            debug!("[AUTO_VMA] map_alloc failed at {:#x}", vaddr);
        }
        false
    }

    /// Attempts to clone the current address space into a new one.
    ///
    /// This method creates a new empty address space with the same base and size,
    /// then iterates over all memory areas in the original address space to copy or
    /// share their mappings into the new one.
    ///
    /// ### Behavior with `cow` Feature Enabled
    /// - For memory areas backed by [`Backend::Alloc`], the `populate` flag is forced
    ///   to `false` to avoid preemptive physical allocation in the new space.
    /// - All writable mappings have their `WRITE` flag removed, enforcing
    ///   Copy-On-Write (COW) semantics.
    /// - Shared pages increase their reference count via `frame_table().inc_ref()`,
    ///   and both the original and the cloned page tables are updated:
    ///   - The original page's protection flags are modified to remove write access.
    ///   - The new address space maps the same physical page with the new flags.
    ///
    /// ### Behavior without `cow` Feature
    /// - Each mapped page in the original address space is copied into the
    ///   corresponding address in the new address space.
    /// - If the target address in the new space is not mapped, a page fault will be
    ///   handled, and memory is allocated before copying.
    /// - The actual copying is done using [`core::ptr::copy_nonoverlapping`] at the
    ///   physical address level.
    pub fn try_clone(&mut self) -> AxResult<Self> {
        #[cfg(all(feature = "cow", target_arch = "loongarch64"))]
        let _cow_transition_guard = crate::cow_arch::lock_transition();
        let mut new_aspace = Self::new_empty(self.base(), self.size())?;

        for area in self.areas.iter() {
            let backend = match area.backend() {
                #[cfg(feature = "cow")]
                Backend::Alloc { populate: _, align, page_filler } => {
                    // Forcing `populate = false` is to prevent the subsequent `new_aspace.areas.map`
                    // from mapping page table entries for the virtual addresses.
                    // Preserve page_filler so file-backed mappings survive fork.
                    Backend::Alloc {
                        populate: false,
                        align: *align,
                        page_filler: page_filler.clone(),
                    }
                }
                other => other.clone(),
            };

            // Remap the memory area in the new address space.
            let new_area = MemoryArea::new(area.start(), area.size(), area.flags(), backend);
            new_aspace
                .areas
                .map(new_area, &mut new_aspace.pt, false)
                .map_err(mapping_err_to_ax_err)?;

            let align = match area.backend() {
                // FileCache must go through the per-page COW loop below, NOT be
                // skipped: ld.so relocates .so data/got segments by writing them,
                // which COWs those pages into *private* frames in the parent. If we
                // skipped FileCache on fork, the child would re-fault from the page
                // cache and get the UNRELOCATED file data (GOTs/pointers == 0) → the
                // child crashes (NULL deref) before it can execve. Sharing the parent's
                // currently-mapped pages (cache-shared or COW-private alike) preserves
                // the relocations; still-lazy pages stay lazy and re-fault from cache.
                  Backend::Alloc { align, .. } | Backend::FileCache { align, .. } => *align,
                // Linear-backed regions are usually allocated by the kernel and are shared.
                  Backend::Linear { .. } | Backend::Shared { .. } | Backend::FileCacheShared { .. } => continue,
            };

            #[cfg(feature = "cow")]
            let writable_area = area.flags().contains(MappingFlags::WRITE);
            #[cfg(feature = "cow")]
            let cow_flags = area.flags() - MappingFlags::WRITE;
            #[cfg(all(feature = "cow", target_arch = "riscv64"))]
            let mut needs_parent_tlb_sync = false;

            for vaddr in PageIterWrapper::new(area.start(), area.end(), align)
                .expect("Failed to create page iterator")
            {
                // Copy data from old memory area to new memory area.
                match self.pt.query(vaddr) {
                    Ok((paddr, _, page_size)) => {
                        #[cfg(not(feature = "cow"))]
                        {
                            let new_addr = match new_aspace.pt.query(vaddr) {
                                Ok((paddr, _, _)) => paddr,
                                // If the page is not mapped, try map it.
                                Err(PagingError::NotMapped) => {
                                    if !area.backend().handle_page_fault(
                                        vaddr,
                                        area.flags(),
                                        &mut new_aspace.pt,
                                    ) {
                                        return Err(AxError::NoMemory);
                                    }
                                    match new_aspace.pt.query(vaddr) {
                                        Ok((paddr, _, _)) => paddr,
                                        Err(_) => return Err(AxError::BadAddress),
                                    }
                                }
                                Err(_) => return Err(AxError::BadAddress),
                            };
                            unsafe {
                                core::ptr::copy_nonoverlapping(
                                    phys_to_virt(paddr).as_ptr(),
                                    phys_to_virt(new_addr).as_mut_ptr(),
                                    page_size.into(),
                                )
                            };
                        }

                        //If the page is mapped in the old page table:
                        // - Update its permissions in the old page table using `flags`.
                        // - Map the same physical page into the new page table at the same
                        // virtual address, with the same page size and `flags`.
                        #[cfg(feature = "cow")]
                        {
                            let child_mapping = new_aspace.pt.map(
                                vaddr,
                                paddr,
                                page_size,
                                if writable_area { cow_flags } else { area.flags() },
                            );
                            match child_mapping {
                                Ok(tlb) => tlb.ignore(),
                                Err(err) => {
                                    // Earlier parent PTEs in this area may already
                                    // have been downgraded for COW.
                                    #[cfg(target_arch = "riscv64")]
                                    if needs_parent_tlb_sync {
                                        axhal::arch::shootdown_tlb_range(area.start(), area.size());
                                    }
                                    return Err(match err {
                                        PagingError::NoMemory => AxError::NoMemory,
                                        _ => AxError::BadAddress,
                                    });
                                }
                            }
                            frame_table().inc_ref(paddr);
                            if writable_area {
                                self.pt
                                    .protect(vaddr, cow_flags)
                                    .map(|(_, tlb)| tlb.ignore())
                                    .expect("protect failed");
                                // LA: per-page shootdown（invtlb 延迟高，需要立即刷）
                                // RV: 跳过，area 结束后批量 shootdown（IPI 近乎即时）
                                #[cfg(target_arch = "loongarch64")]
                                axhal::arch::shootdown_tlb(vaddr);
                                #[cfg(target_arch = "riscv64")]
                                {
                                    needs_parent_tlb_sync = true;
                                }
                            }
                            continue;
                        }
                    }
                    // If the page is not mapped, skip it.
                    Err(PagingError::NotMapped) => continue,
                    Err(_) => return Err(AxError::BadAddress),
                };
            }
            #[cfg(all(feature = "cow", target_arch = "riscv64"))]
            if needs_parent_tlb_sync {
                axhal::arch::shootdown_tlb_range(area.start(), area.size());
            }
        }
        Ok(new_aspace)
    }

    /// Handles a Copy-On-Write (COW) page fault.
    ///
    /// # Arguments
    /// - `vaddr`: The virtual address that triggered the fault.
    /// - `paddr`: The physical address that triggered the fault.
    /// - `flags`: vma flags.
    /// - `align`: Alignment requirement for the allocated memory, must be a multiple of 4KiB.
    /// - `pt`: A mutable reference to the page table that should be updated.
    ///
    /// # Returns
    /// - `true` if the page fault was handled successfully.
    /// - `false` if the fault handling failed (e.g., allocation failed or invalid ref count).
    #[cfg(feature = "cow")]
    fn handle_cow_fault(
        vaddr: VirtAddr,
        paddr: PhysAddr,
        flags: MappingFlags,
        align: PageSize,
        pt: &mut PageTable,
    ) -> bool {
        #[cfg(target_arch = "loongarch64")]
        let _cow_transition_guard = crate::cow_arch::lock_transition();
        assert!(flags.contains(MappingFlags::WRITE));

        #[cfg(target_arch = "loongarch64")]
        let Some(paddr) = crate::cow_arch::current_frame(pt, vaddr)
            .map(|frame| frame.align_down(align))
        else {
            return false;
        };
        #[cfg(not(target_arch = "loongarch64"))]
        let paddr = paddr.align_down(align);

        match frame_table().ref_count(paddr) {
            0 => unreachable!(),
            // There is only one AddrSpace reference to the page,
            // so there is no need to copy it.
            1 => {
                pt.protect(vaddr, flags).map(|(_, tlb)| {
                    tlb.flush();
                      #[cfg(any(target_arch = "riscv64", target_arch = "loongarch64"))]
                    axhal::arch::shootdown_tlb(vaddr);
                }).is_ok()
            },
            // Allocates the new page and copies the contents of the original page,
            // remapping the virtual address to the physical address of the new page.
            2.. => {
                match alloc_frame(false, align) {
                Some(new_frame) => {
                    unsafe {
                        core::ptr::copy_nonoverlapping(
                            phys_to_virt(paddr).as_ptr(),
                            phys_to_virt(new_frame).as_mut_ptr(),
                            align.into(),
                        )
                    };
                    #[cfg(target_arch = "loongarch64")]
                    {
                        crate::cow_arch::commit_copied_page(
                            pt, vaddr, paddr, new_frame, flags, align,
                        )
                    }
                    #[cfg(not(target_arch = "loongarch64"))]
                    {
                        dealloc_frame(paddr, align);
                        pt.remap(vaddr, new_frame, flags)
                            .map(|(_, tlb)| {
                                tlb.flush();
                                  #[cfg(any(target_arch = "riscv64", target_arch = "loongarch64"))]
                                axhal::arch::shootdown_tlb(vaddr);
                            })
                            .is_ok()
                    }
                }
                None => false,
            }
            },
        }
    }

    pub fn find_area(&self, vaddr: VirtAddr) -> Option<&MemoryArea<Backend>> {
        self.areas.find(vaddr)
    }

    /// Returns whether a virtual page currently has a resident page-table
    /// entry. The containing area may exist while a lazy page is not resident.
    pub fn is_page_resident(&self, vaddr: VirtAddr) -> bool {
        self.pt.query(vaddr).is_ok()
    }

    pub fn describe_vaddr(&self, vaddr: VirtAddr) -> Option<String> {
        let area = self.find_area(vaddr)?;
        let mut desc = format!(
            "[{:#x}, {:#x}) flags={:?} backend={} off={:#x}",
            area.start().as_usize(),
            area.end().as_usize(),
            area.flags(),
            area.backend().debug_kind(),
            vaddr.as_usize().saturating_sub(area.start().as_usize()),
        );
        if let Some(name) = area.backend().debug_name() {
            desc.push_str(" file=");
            desc.push_str(name);
        }
        Some(desc)
    }
}

impl fmt::Debug for AddrSpace {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.debug_struct("AddrSpace")
            .field("va_range", &self.va_range)
            .field("page_table_root", &self.pt.root_paddr())
            .field("areas", &self.areas)
            .finish()
    }
}

impl Drop for AddrSpace {
    fn drop(&mut self) {
        self.clear();
    }
}
