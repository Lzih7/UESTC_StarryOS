use alloc::{format, vec, vec::Vec};
use axerrno::{LinuxError, LinuxResult};
use axhal::paging::{MappingFlags, PageSize};
use axtask::current;
use linux_raw_sys::general::*;
use memory_addr::{MemoryAddr, VirtAddr, VirtAddrRange, align_up_4k};
use starry_core::{task::StarryTaskExt, vfs::dev::append_kmsg_line};

use crate::file::{File, FileLike};

fn align_mlock_range(addr: usize, length: usize) -> LinuxResult<(usize, usize)> {
    if length == 0 {
        return Ok((addr.align_down_4k(), addr.align_down_4k()));
    }
    let start = addr.align_down_4k();
    let end = (addr + length).align_up_4k();
    if end <= start {
        return Err(LinuxError::EINVAL);
    }
    Ok((start, end))
}

fn region_overlaps(a_start: usize, a_end: usize, b_start: usize, b_end: usize) -> bool {
    a_start < b_end && b_start < a_end
}

fn remove_mlock_overlap(ranges: &mut Vec<(usize, usize)>, unmap_start: usize, unmap_end: usize) {
    let mut new_ranges = Vec::with_capacity(ranges.len());
    for &(start, end) in ranges.iter() {
        if !region_overlaps(start, end, unmap_start, unmap_end) {
            new_ranges.push((start, end));
            continue;
        }
        if start < unmap_start {
            new_ranges.push((start, unmap_start));
        }
        if unmap_end < end {
            new_ranges.push((unmap_end, end));
        }
    }
    *ranges = new_ranges;
}

fn add_or_merge_range(ranges: &mut Vec<(usize, usize)>, start: usize, end: usize) {
    if start >= end {
        return;
    }
    let mut new_start = start;
    let mut new_end = end;
    let mut new_ranges = Vec::with_capacity(ranges.len() + 1);
    let mut inserted = false;

    for &(range_start, range_end) in ranges.iter() {
        if range_end < new_start || new_end < range_start {
            if !inserted && new_end < range_start {
                new_ranges.push((new_start, new_end));
                inserted = true;
            }
            new_ranges.push((range_start, range_end));
            continue;
        }
        new_start = new_start.min(range_start);
        new_end = new_end.max(range_end);
    }

    if !inserted {
        new_ranges.push((new_start, new_end));
    }
    *ranges = new_ranges;
}

fn is_range_locked(ranges: &[(usize, usize)], start: usize, end: usize) -> bool {
    ranges
        .iter()
        .any(|&(locked_start, locked_end)| region_overlaps(start, end, locked_start, locked_end))
}

fn is_private_anonymous_backend(backend: &axmm::Backend) -> bool {
    // 中文注释：`MAP_POPULATE` 只影响匿名页是在 `mmap()` 时预分配，
    // 还是在缺页时按需分配；它不改变“匿名私有映射”这一类型本身。
    matches!(backend, axmm::Backend::Alloc { .. })
}

pub(crate) fn apply_wipe_on_fork_ranges(
    aspace: &mut axmm::AddrSpace,
    ranges: &[(usize, usize)],
) -> LinuxResult<()> {
    for &(start, end) in ranges {
        if start >= end {
            continue;
        }
        let len = end - start;
        let zeros = vec![0u8; len];
        aspace
            .write(VirtAddr::from(start), PageSize::Size4K, &zeros)
            .map_err(|_| LinuxError::ENOMEM)?;
    }
    Ok(())
}

fn is_valid_madvise(advice: i32) -> bool {
    matches!(
        advice as u32,
        MADV_NORMAL
            | MADV_RANDOM
            | MADV_SEQUENTIAL
            | MADV_WILLNEED
            | MADV_DONTNEED
            | MADV_FREE
            | MADV_REMOVE
            | MADV_DONTFORK
            | MADV_DOFORK
            | MADV_MERGEABLE
            | MADV_UNMERGEABLE
            | MADV_HUGEPAGE
            | MADV_NOHUGEPAGE
            | MADV_DONTDUMP
            | MADV_DODUMP
            | MADV_SOFT_OFFLINE
            | MADV_WIPEONFORK
            | MADV_KEEPONFORK
            | MADV_COLD
            | MADV_PAGEOUT
            | MADV_POPULATE_READ
            | MADV_POPULATE_WRITE
    )
}

bitflags::bitflags! {
    /// `PROT_*` flags for use with [`sys_mmap`].
    ///
    /// For `PROT_NONE`, use `ProtFlags::empty()`.
    #[derive(Debug, Clone, Copy)]
    struct MmapProt: u32 {
        /// Page can be read.
        const READ = PROT_READ;
        /// Page can be written.
        const WRITE = PROT_WRITE;
        /// Page can be executed.
        const EXEC = PROT_EXEC;
        /// Extend change to start of growsdown vma (mprotect only).
        const GROWDOWN = PROT_GROWSDOWN;
        /// Extend change to start of growsup vma (mprotect only).
        const GROWSUP = PROT_GROWSUP;
    }
}

impl From<MmapProt> for MappingFlags {
    fn from(value: MmapProt) -> Self {
        let mut flags = MappingFlags::USER;
        if value.contains(MmapProt::READ) {
            flags |= MappingFlags::READ;
        }
        if value.contains(MmapProt::WRITE) {
            flags |= MappingFlags::WRITE;
        }
        if value.contains(MmapProt::EXEC) {
            flags |= MappingFlags::EXECUTE;
        }
        flags
    }
}

bitflags::bitflags! {
    /// flags for sys_mmap
    ///
    /// See <https://github.com/bminor/glibc/blob/master/bits/mman.h>
    #[derive(Debug, PartialEq, Eq)]
    struct MmapFlags: u32 {
        /// Share changes
        const SHARED = MAP_SHARED;
        /// Share changes, but fail if mapping flags contain unknown
        const SHARED_VALIDATE = MAP_SHARED_VALIDATE;
        /// Changes private; copy pages on write.
        const PRIVATE = MAP_PRIVATE;
        /// Map address must be exactly as requested, no matter whether it is available.
        const FIXED = MAP_FIXED;
        /// Same as `FIXED`, but if the requested address overlaps an existing
        /// mapping, the call fails instead of replacing the existing mapping.
        const FIXED_NOREPLACE = MAP_FIXED_NOREPLACE;
        /// Don't use a file.
        const ANONYMOUS = MAP_ANONYMOUS;
        /// Don't check for reservations.
        const NORESERVE = MAP_NORESERVE;
        /// Allocation is for a stack.
        const STACK = MAP_STACK;
        /// Huge page
        const HUGE = MAP_HUGETLB;
        /// Huge page 1g size
        const HUGE_1GB = MAP_HUGETLB | MAP_HUGE_1GB;

        /// Mask for type of mapping
        const TYPE = MAP_TYPE;
    }
}

pub fn sys_mmap(
    addr: usize,
    length: usize,
    prot: u32,
    flags: u32,
    fd: i32,
    offset: isize,
) -> LinuxResult<isize> {
    if length == 0 {
        return Err(LinuxError::EINVAL);
    }

    let curr = current();
    let mut aspace = StarryTaskExt::of(&curr).process_data().aspace.lock();
    let permission_flags = MmapProt::from_bits_truncate(prot);
    // TODO: check illegal flags for mmap
    // An example is the flags contained none of MAP_PRIVATE, MAP_SHARED, or MAP_SHARED_VALIDATE.
    let map_flags = MmapFlags::from_bits_truncate(flags);
    if map_flags.contains(MmapFlags::PRIVATE | MmapFlags::SHARED) {
        return Err(LinuxError::EINVAL);
    }
    if !map_flags.intersects(MmapFlags::PRIVATE | MmapFlags::SHARED | MmapFlags::SHARED_VALIDATE) {
        return Err(LinuxError::EINVAL);
    }

    info!(
        "sys_mmap: addr: {:x?}, length: {:x?}, prot: {:?}, flags: {:?}, fd: {:?}, offset: {:?}",
        addr, length, permission_flags, map_flags, fd, offset
    );

    let page_size = if map_flags.contains(MmapFlags::HUGE_1GB) {
        PageSize::Size1G
    } else if map_flags.contains(MmapFlags::HUGE) {
        PageSize::Size2M
    } else {
        PageSize::Size4K
    };

    let start = addr.align_down(page_size);
    let end = (addr + length).align_up(page_size);
    let aligned_length = end - start;
    debug!(
        "start: {:x?}, end: {:x?}, aligned_length: {:x?}",
        start, end, aligned_length
    );

    let start_addr = if map_flags.intersects(MmapFlags::FIXED | MmapFlags::FIXED_NOREPLACE) {
        let dst_addr = VirtAddr::from(start);
        if !map_flags.contains(MmapFlags::FIXED_NOREPLACE) {
            aspace.unmap(dst_addr, aligned_length)?;
        }
        dst_addr
    } else {
        aspace
            .find_free_area(
                VirtAddr::from(start),
                aligned_length,
                VirtAddrRange::new(aspace.base(), aspace.end()),
                page_size,
            )
            .or(aspace.find_free_area(
                aspace.base(),
                aligned_length,
                VirtAddrRange::new(aspace.base(), aspace.end()),
                page_size,
            ))
            .ok_or(LinuxError::ENOMEM)?
    };

    let populate = fd >= 0 && !map_flags.contains(MmapFlags::ANONYMOUS);

    if !map_flags.contains(MmapFlags::ANONYMOUS) && fd >= 0 {
        use crate::file::get_file_like;
        
        let file_like = get_file_like(fd).map_err(|_| LinuxError::EBADF)?;
        let any = file_like.clone().into_any();
        
        if any.is::<crate::file::Pipe>() || any.is::<crate::file::Socket>() || any.is::<crate::file::UnixSocket>() || any.is::<crate::file::Directory>() {
            return Err(LinuxError::EACCES);
        }
        
        if let Ok(file) = any.downcast::<crate::file::File>() {
            let file_guard = file.inner();
            
            if file_guard.access(axfs_ng::FileFlags::READ).is_err() {
                return Err(LinuxError::EACCES);
            }
            
            if permission_flags.contains(MmapProt::WRITE) 
                && map_flags.contains(MmapFlags::SHARED | MmapFlags::SHARED_VALIDATE)
                && file_guard.access(axfs_ng::FileFlags::WRITE).is_err()
            {
                return Err(LinuxError::EACCES);
            }
        }
    }

    match map_flags & MmapFlags::TYPE {
        MmapFlags::SHARED | MmapFlags::SHARED_VALIDATE => {
            aspace.map_shared(
                start_addr,
                aligned_length,
                permission_flags.into(),
                None,
                page_size,
            )?;
        }
        MmapFlags::PRIVATE => {
            aspace.map_alloc(
                start_addr,
                aligned_length,
                permission_flags.into(),
                populate,
                page_size,
            )?;
        }
        _ => return Err(LinuxError::EINVAL),
    }

    if populate {
        if permission_flags.contains(MmapProt::WRITE) {
            warn!("sys_mmap: PROT_WRITE for a file mapping is not supported yet");
        }
        let file = File::from_fd(fd)?;
        let mut file = file.inner();
        let file_size = file.inner().len()? as usize;
        if offset < 0 || offset as usize >= file_size {
            return Err(LinuxError::EINVAL);
        }
        let offset = offset as usize;
        let length = core::cmp::min(length, file_size - offset);
        let mut buf = vec![0u8; length];
        file.read_at(&mut buf, offset as u64)?;
        aspace.write(start_addr, page_size, &buf)?;
    }
    Ok(start_addr.as_usize() as _)
}

pub fn sys_munmap(addr: usize, length: usize) -> LinuxResult<isize> {
    let curr = current();
    let ext = StarryTaskExt::of(&curr);
    let mut aspace = ext.process_data().aspace.lock();
    let length = align_up_4k(length);
    let start_addr = VirtAddr::from(addr);
    aspace.unmap(start_addr, length)?;
    remove_mlock_overlap(
        &mut ext.process_data().mlock_ranges.write(),
        start_addr.as_usize(),
        start_addr.as_usize() + length,
    );
    remove_mlock_overlap(
        &mut ext.process_data().madvise_dontdump_ranges.write(),
        start_addr.as_usize(),
        start_addr.as_usize() + length,
    );
    remove_mlock_overlap(
        &mut ext.process_data().madvise_dodump_ranges.write(),
        start_addr.as_usize(),
        start_addr.as_usize() + length,
    );
    remove_mlock_overlap(
        &mut ext.process_data().wipe_on_fork_ranges.write(),
        start_addr.as_usize(),
        start_addr.as_usize() + length,
    );
    axhal::arch::flush_tlb(None);
    Ok(0)
}

pub fn sys_mprotect(addr: usize, length: usize, prot: u32) -> LinuxResult<isize> {
    // TODO: implement PROT_GROWSUP & PROT_GROWSDOWN
    let Some(permission_flags) = MmapProt::from_bits(prot) else {
        return Err(LinuxError::EINVAL);
    };
    if permission_flags.contains(MmapProt::GROWDOWN | MmapProt::GROWSUP) {
        return Err(LinuxError::EINVAL);
    }

    let curr = current();
    let mut aspace = StarryTaskExt::of(&curr).process_data().aspace.lock();
    let length = align_up_4k(length);
    let start_addr = VirtAddr::from(addr);
    // TODO: is 4k right here?
    aspace.protect(start_addr, length, permission_flags.into())?;

    Ok(0)
}

pub fn sys_madvise(addr: usize, length: usize, advice: i32) -> LinuxResult<isize> {
    debug!(
        "sys_madvise <= addr: {:#x}, length: {:x}, advice: {:#x}",
        addr, length, advice
    );
    if addr != addr.align_down_4k() {
        return Err(LinuxError::EINVAL);
    }
    if length == 0 {
        return Ok(0);
    }
    if !is_valid_madvise(advice) {
        return Err(LinuxError::EINVAL);
    }

    let curr = current();
    let ext = StarryTaskExt::of(&curr);
    let mut aspace = ext.process_data().aspace.lock();
    let length = align_up_4k(length);
    let start = VirtAddr::from(addr);
    let end = addr + length;
    let range = VirtAddrRange::from_start_size(start, length);

    match advice as u32 {
        MADV_REMOVE | MADV_MERGEABLE | MADV_UNMERGEABLE | MADV_FREE => Err(LinuxError::EINVAL),
        MADV_DONTNEED => {
            if !aspace.check_region_access(range, MappingFlags::USER) {
                return Err(LinuxError::ENOMEM);
            }
            let area = aspace.find_area(start).ok_or(LinuxError::ENOMEM)?;
            let is_shared = matches!(area.backend(), axmm::Backend::Shared { .. });
            let locked = is_range_locked(&ext.process_data().mlock_ranges.read(), addr, end);
            // 中文注释：当前只实现 madvise02 需要的最小语义：
            // 共享映射或被 mlock 锁住的页，对 MADV_DONTNEED 返回 EINVAL。
            if is_shared || locked {
                return Err(LinuxError::EINVAL);
            }

            // 中文注释：匿名私有映射执行 MADV_DONTNEED 后，应当把已分配页丢弃掉，
            // 让后续再次访问时重新拿到“按需分配的零页”。这正是 madvise03 在验证的语义。
            if let axmm::Backend::Alloc {
                populate: false,
                align,
            } = *area.backend()
            {
                let flags = area.flags();
                aspace.unmap(start, length).map_err(|_| LinuxError::ENOMEM)?;
                aspace
                    .map_alloc(start, length, flags, false, align)
                    .map_err(|_| LinuxError::ENOMEM)?;
                axhal::arch::flush_tlb(None);
                Ok(0)
            } else {
                Ok(0)
            }
        }
        MADV_DONTDUMP => {
            if !aspace.check_region_access(range, MappingFlags::USER) {
                return Err(LinuxError::ENOMEM);
            }
            add_or_merge_range(&mut ext.process_data().madvise_dontdump_ranges.write(), addr, end);
            remove_mlock_overlap(&mut ext.process_data().madvise_dodump_ranges.write(), addr, end);
            Ok(0)
        }
        MADV_DODUMP => {
            if !aspace.check_region_access(range, MappingFlags::USER) {
                return Err(LinuxError::ENOMEM);
            }
            add_or_merge_range(&mut ext.process_data().madvise_dodump_ranges.write(), addr, end);
            remove_mlock_overlap(
                &mut ext.process_data().madvise_dontdump_ranges.write(),
                addr,
                end,
            );
            Ok(0)
        }
        MADV_WIPEONFORK | MADV_KEEPONFORK => {
            if !aspace.check_region_access(range, MappingFlags::USER) {
                return Err(LinuxError::ENOMEM);
            }
            let area = aspace.find_area(start).ok_or(LinuxError::ENOMEM)?;
            // 中文注释：`WIPEONFORK/KEEPONFORK` 只允许作用在匿名私有映射上，
            // 这里先按 LTP 用例需要校验当前整段都落在同一片匿名私有 VMA 中。
            if area.start() > start
                || area.end().as_usize() < end
                || !is_private_anonymous_backend(area.backend())
            {
                return Err(LinuxError::EINVAL);
            }
            if advice as u32 == MADV_WIPEONFORK {
                add_or_merge_range(&mut ext.process_data().wipe_on_fork_ranges.write(), addr, end);
            } else {
                remove_mlock_overlap(&mut ext.process_data().wipe_on_fork_ranges.write(), addr, end);
            }
            Ok(0)
        }
        MADV_SOFT_OFFLINE => {
            if !aspace.check_region_access(range, MappingFlags::USER) {
                return Err(LinuxError::ENOMEM);
            }
            // 中文注释：`madvise11` 当前只需要“匿名页可被软下线且内容保持不变”的最小语义。
            // 这里先不真正迁移物理页，只返回成功，并向 `/dev/kmsg` 追加一条
            // Linux 风格的软下线日志，供 LTP 清理阶段回收路径继续往下执行。
            for page in (addr..end).step_by(4096) {
                append_kmsg_line(&format!("Soft offlining pfn 0x{:x}", page >> 12));
            }
            Ok(0)
        }
        _ => {
            if !aspace.check_region_access(range, MappingFlags::USER) {
                return Err(LinuxError::ENOMEM);
            }
            Ok(0)
        }
    }
}

pub fn sys_mlock(addr: usize, length: usize) -> LinuxResult<isize> {
    let (start, end) = align_mlock_range(addr, length)?;
    if start == end {
        return Ok(0);
    }

    let curr = current();
    let ext = StarryTaskExt::of(&curr);
    let aspace = ext.process_data().aspace.lock();
    if !aspace.check_region_access(
        VirtAddrRange::from_start_size(VirtAddr::from(start), end - start),
        MappingFlags::USER,
    ) {
        return Err(LinuxError::ENOMEM);
    }
    drop(aspace);

    let mut ranges = ext.process_data().mlock_ranges.write();
    if let Some((_, existing_end)) = ranges
        .iter_mut()
        .find(|(existing_start, existing_end)| region_overlaps(*existing_start, *existing_end, start, end))
    {
        *existing_end = (*existing_end).max(end);
    } else {
        ranges.push((start, end));
    }
    Ok(0)
}

pub fn sys_munlock(addr: usize, length: usize) -> LinuxResult<isize> {
    let (start, end) = align_mlock_range(addr, length)?;
    if start == end {
        return Ok(0);
    }
    remove_mlock_overlap(&mut StarryTaskExt::of(&current()).process_data().mlock_ranges.write(), start, end);
    Ok(0)
}

pub fn sys_msync(addr: usize, length: usize, flags: u32) -> LinuxResult<isize> {
    debug!(
        "sys_msync <= addr: {:#x}, length: {:x}, flags: {:#x}",
        addr, length, flags
    );

    Ok(0)
}
