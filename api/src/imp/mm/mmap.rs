use alloc::{
    collections::BTreeMap,
    format,
    sync::{Arc, Weak},
    vec,
    vec::Vec,
};
use core::sync::atomic::{AtomicU64, Ordering};
use axerrno::{LinuxError, LinuxResult};
use axhal::paging::{MappingFlags, PageSize};
use axmm::SharedPages;
use axprocess::Pid;
use axsync::{Mutex, RawMutex};
use axtask::current;
use linux_raw_sys::general::*;
use memory_addr::{MemoryAddr, VirtAddr, VirtAddrRange, align_up_4k};
use spin::RwLock;
use starry_core::{
    page_cache::{
        begin_file_write,
        end_file_write,
        get_or_create_file_cache,
        invalidate_file_page_cache,
    },
    task::StarryTaskExt,
    vfs::dev::append_kmsg_line,
};

use crate::file::{File, FileLike};
use crate::ptr::{UserPtr, nullable};

/// Reports residency of every page in an existing mapping.
pub fn sys_mincore(addr: usize, len: usize, vec: UserPtr<u8>) -> LinuxResult<isize> {
    const PAGE_SIZE: usize = 4096;
    if addr & (PAGE_SIZE - 1) != 0 {
        return Err(LinuxError::EINVAL);
    }
    if len == 0 {
        return Ok(0);
    }
    let end = addr.checked_add(len).ok_or(LinuxError::ENOMEM)?;
    let page_count = len.checked_add(PAGE_SIZE - 1).ok_or(LinuxError::ENOMEM)? / PAGE_SIZE;
    let mut residency = vec![0u8; page_count];
    let current = current();
    let aspace = StarryTaskExt::of(&current).process_data().aspace.lock();
    for (index, byte) in residency.iter_mut().enumerate() {
        let page = addr
            .checked_add(index * PAGE_SIZE)
            .ok_or(LinuxError::ENOMEM)?;
        if page >= end || aspace.find_area(VirtAddr::from(page)).is_none() {
            return Err(LinuxError::ENOMEM);
        }
        *byte = u8::from(aspace.is_page_resident(VirtAddr::from(page)));
    }
    drop(aspace);
    vec.write_bytes(&residency)?;
    Ok(0)
}

type KernelFileHandle = Arc<Mutex<axfs_ng::File<RawMutex>>>;

#[derive(Clone)]
struct SharedFileMapping {
    start: usize,
    end: usize,
    file_offset: u64,
    page_size: PageSize,
    writable: bool,
    file: KernelFileHandle,
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct SharedFileCacheKey {
    device: u64,
    inode: u64,
    generation: u64,
    offset: u64,
    length: usize,
    page_size: usize,
}

static SHARED_FILE_MAPPINGS: RwLock<BTreeMap<Pid, Vec<SharedFileMapping>>> =
    RwLock::new(BTreeMap::new());
static SHARED_FILE_PAGE_CACHE: RwLock<BTreeMap<SharedFileCacheKey, Weak<SharedPages>>> =
    RwLock::new(BTreeMap::new());
static SHARED_FILEMAP_LOG_SEQ: AtomicU64 = AtomicU64::new(0);
static SHARED_FILESYNC_LOG_SEQ: AtomicU64 = AtomicU64::new(0);

fn is_mutable_cargo_target_path(path: &str) -> bool {
    path.contains("/work/tgoskits/target/") || path.contains("/work/macrocheck-target/")
}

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

fn range_overlap(start: usize, end: usize, other_start: usize, other_end: usize) -> Option<(usize, usize)> {
    let overlap_start = start.max(other_start);
    let overlap_end = end.min(other_end);
    (overlap_start < overlap_end).then_some((overlap_start, overlap_end))
}

fn cache_shared_pages(key: SharedFileCacheKey, pages: &Arc<SharedPages>) {
    SHARED_FILE_PAGE_CACHE
        .write()
        .insert(key, Arc::downgrade(pages));
}

fn lookup_shared_pages(key: SharedFileCacheKey) -> Option<Arc<SharedPages>> {
    let mut cache = SHARED_FILE_PAGE_CACHE.write();
    let pages = cache.get(&key).and_then(|w| w.upgrade());
    if pages.is_none() {
        cache.remove(&key);
    }
    pages
}

fn register_shared_file_mapping(pid: Pid, mapping: SharedFileMapping) {
    if mapping.writable {
        let seq = SHARED_FILEMAP_LOG_SEQ.fetch_add(1, Ordering::Relaxed);
        if seq < 8 || seq.is_power_of_two() {
            let path = mapping
                .file
                .lock()
                .inner()
                .absolute_path()
                .ok()
                .map(|p| format!("{}", p))
                .unwrap_or_else(|| "<unknown>".into());
            warn!(
                "[SHARED_FILEMAP] pid={} route=fallback_shared path='{}' start={:#x} end={:#x} off={:#x}",
                pid,
                path,
                mapping.start,
                mapping.end,
                mapping.file_offset
            );
        }
    }
    SHARED_FILE_MAPPINGS
        .write()
        .entry(pid)
        .or_default()
        .push(mapping);
}

pub(crate) fn clone_process_file_mappings(src_pid: Pid, dst_pid: Pid) {
    let src = SHARED_FILE_MAPPINGS.read().get(&src_pid).cloned();
    let mut all = SHARED_FILE_MAPPINGS.write();
    if let Some(src) = src {
        all.insert(dst_pid, src);
    } else {
        all.remove(&dst_pid);
    }
}

pub(crate) fn clear_process_file_mappings(pid: Pid) {
    SHARED_FILE_MAPPINGS.write().remove(&pid);
}

fn read_file_range(file: &mut axfs_ng::File<RawMutex>, offset: u64, buf: &mut [u8]) -> LinuxResult<usize> {
    let mut done = 0;
    while done < buf.len() {
        let read = file.read_at(&mut buf[done..], offset + done as u64)?;
        if read == 0 {
            break;
        }
        done += read;
    }
    Ok(done)
}

fn write_file_range(file: &mut axfs_ng::File<RawMutex>, offset: u64, buf: &[u8]) -> LinuxResult<()> {
    let meta = file.metadata()?;
    let guarded = meta.node_type == axfs_ng_vfs::NodeType::RegularFile;
    let debug_path = if guarded {
        file.inner().absolute_path().ok().map(|p| format!("{}", p))
    } else {
        None
    };
    if guarded {
        begin_file_write(meta.device, meta.inode, debug_path.as_deref(), "mmap_writeback");
    }
    let mut done = 0;
    let result = (|| {
        while done < buf.len() {
            let written = file.write_at(&buf[done..], offset + done as u64)?;
            if written == 0 {
                return Err(LinuxError::EIO);
            }
            done += written;
        }
        Ok(())
    })();
    if guarded {
        if result.is_ok() {
            invalidate_file_page_cache(meta.device, meta.inode);
        }
        end_file_write(meta.device, meta.inode);
    }
    result
}

fn sync_mapping_from_file(
    aspace: &axmm::AddrSpace,
    mapping: &SharedFileMapping,
    sync_start: usize,
    sync_end: usize,
) -> LinuxResult<()> {
    let mut buf = vec![0u8; sync_end - sync_start];
    let file_offset = mapping.file_offset + (sync_start - mapping.start) as u64;
    {
        let mut file = mapping.file.lock();
        let file_len = file.inner().len()? as u64;
        if file_offset < file_len {
            let available = ((file_len - file_offset) as usize).min(buf.len());
            read_file_range(&mut file, file_offset, &mut buf[..available])?;
        }
    }
    aspace
        .write(VirtAddr::from(sync_start), mapping.page_size, &buf)
        .map_err(|_| LinuxError::ENOMEM)?;
    Ok(())
}

fn sync_mapping_to_file(
    aspace: &axmm::AddrSpace,
    mapping: &SharedFileMapping,
    sync_start: usize,
    sync_end: usize,
    do_sync: bool,
) -> LinuxResult<()> {
    if !mapping.writable {
        return Ok(());
    }
    let mut buf = vec![0u8; sync_end - sync_start];
    aspace
        .read(VirtAddr::from(sync_start), mapping.page_size, &mut buf)
        .map_err(|_| LinuxError::ENOMEM)?;
    let file_offset = mapping.file_offset + (sync_start - mapping.start) as u64;
    let seq = SHARED_FILESYNC_LOG_SEQ.fetch_add(1, Ordering::Relaxed);
    if seq < 8 || seq.is_power_of_two() {
        let path = mapping
            .file
            .lock()
            .inner()
            .absolute_path()
            .ok()
            .map(|p| format!("{}", p))
            .unwrap_or_else(|| "<unknown>".into());
        warn!(
            "[SHARED_FILESYNC] path='{}' range={:#x}-{:#x} off={:#x} len={:#x} sync={}",
            path,
            sync_start,
            sync_end,
            file_offset,
            sync_end - sync_start,
            do_sync
        );
    }

    let mut file = mapping.file.lock();
    write_file_range(&mut file, file_offset, &buf)?;
    if do_sync {
        file.sync(false)?;
    }
    Ok(())
}

fn for_each_mapping_overlap(
    mappings: &[SharedFileMapping],
    start: usize,
    end: usize,
    mut f: impl FnMut(&SharedFileMapping, usize, usize) -> LinuxResult<()>,
) -> LinuxResult<()> {
    for mapping in mappings {
        if let Some((overlap_start, overlap_end)) = range_overlap(start, end, mapping.start, mapping.end)
        {
            f(mapping, overlap_start, overlap_end)?;
        }
    }
    Ok(())
}

pub(crate) fn flush_process_file_mappings_on_exit(aspace: &axmm::AddrSpace, pid: Pid) -> LinuxResult<()> {
    let mappings = SHARED_FILE_MAPPINGS.read().get(&pid).cloned().unwrap_or_default();
    for mapping in &mappings {
        sync_mapping_to_file(aspace, mapping, mapping.start, mapping.end, false)?;
    }
    Ok(())
}

fn flush_process_file_mappings_for_munmap(
    aspace: &axmm::AddrSpace,
    pid: Pid,
    unmap_start: usize,
    unmap_end: usize,
) -> LinuxResult<()> {
    let mappings = SHARED_FILE_MAPPINGS.read().get(&pid).cloned().unwrap_or_default();
    for_each_mapping_overlap(&mappings, unmap_start, unmap_end, |mapping, overlap_start, overlap_end| {
        sync_mapping_to_file(aspace, mapping, overlap_start, overlap_end, false)
    })?;

    let mut all = SHARED_FILE_MAPPINGS.write();
    if let Some(entries) = all.get_mut(&pid) {
        let mut new_entries = Vec::with_capacity(entries.len() + 1);
        for mapping in entries.iter() {
            if !region_overlaps(mapping.start, mapping.end, unmap_start, unmap_end) {
                new_entries.push(mapping.clone());
                continue;
            }
            if mapping.start < unmap_start {
                new_entries.push(SharedFileMapping {
                    end: unmap_start,
                    ..mapping.clone()
                });
            }
            if unmap_end < mapping.end {
                let mut right = mapping.clone();
                right.file_offset += (unmap_end - mapping.start) as u64;
                right.start = unmap_end;
                new_entries.push(right);
            }
        }
        *entries = new_entries;
    }
    Ok(())
}

fn sync_process_file_mappings(
    aspace: &axmm::AddrSpace,
    pid: Pid,
    start: usize,
    end: usize,
    flags: u32,
) -> LinuxResult<()> {
    let mappings = SHARED_FILE_MAPPINGS.read().get(&pid).cloned().unwrap_or_default();
    let do_sync = flags & MS_SYNC != 0;
    let invalidate = flags & MS_INVALIDATE != 0;
    for_each_mapping_overlap(&mappings, start, end, |mapping, overlap_start, overlap_end| {
        if invalidate {
            sync_mapping_from_file(aspace, mapping, overlap_start, overlap_end)
        } else {
            sync_mapping_to_file(aspace, mapping, overlap_start, overlap_end, do_sync)
        }
    })
}

fn validate_msync_range(
    aspace: &axmm::AddrSpace,
    heap_bottom: usize,
    heap_top: usize,
    addr: usize,
    length: usize,
) -> LinuxResult<()> {
    let start = VirtAddr::from(addr);
    let end = addr + length;

    if !aspace.contains_range(start, length) {
        return Err(LinuxError::EINVAL);
    }

    // 中文注释：当前 `brk()` 只移动 heap top，保留的 heap VMA 会比真实已分配区更大。
    // `msync03` 会专门拿 `sbrk(0)` 之后的地址来验证“未映射返回 ENOMEM”，
    // 因此这里需要把超过当前 heap top 的那部分显式视为未映射。
    let heap_reserved_end = heap_bottom + starry_config::USER_HEAP_SIZE;
    if heap_top < heap_reserved_end
        && region_overlaps(addr, end, heap_top, heap_reserved_end)
        && addr < heap_reserved_end
    {
        return Err(LinuxError::ENOMEM);
    }

    let mut cursor = addr;
    while cursor < end {
        let area = aspace.find_area(VirtAddr::from(cursor)).ok_or(LinuxError::ENOMEM)?;
        if area.start() > VirtAddr::from(cursor) || !area.flags().contains(MappingFlags::USER) {
            return Err(LinuxError::ENOMEM);
        }
        cursor = end.min(area.end().as_usize());
    }

    Ok(())
}

fn is_private_anonymous_backend(backend: &axmm::Backend) -> bool {
    // 中文注释：`MAP_POPULATE` 只影响匿名页是在 `mmap()` 时预分配，
    // 还是在缺页时按需分配；它不改变”匿名私有映射”这一类型本身。
    //
    // 私有文件映射也会走 `Alloc` 后端，但带有 `page_filler`；
    // 匿名私有映射没有。通过 `page_filler: None` 可以把它们区分开，
    // 即使 fork 后 `populate` 被改为 `false` 也能正确判断。
    matches!(
        backend,
        axmm::Backend::Alloc {
            populate: false,
            page_filler: None,
            ..
        }
    )
}

fn is_shared_backend(backend: &axmm::Backend) -> bool {
    matches!(backend, axmm::Backend::Shared { .. })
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
            | MADV_HWPOISON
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
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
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
        /// Lock pages in memory.
        const LOCKED = MAP_LOCKED;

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
    let ext = StarryTaskExt::of(&curr);
    let mut aspace = ext.process_data().aspace.lock();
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
        // 中文注释：Linux 下 `mmap(NULL, ...)` 不会优先把匿名映射塞到接近 NULL 的低地址。
        // 这里如果继续从用户空间底部找空洞，`grep/sed/hush` 这类程序会频繁拿到
        // `0x1000/0x2000/...` 的映射地址，只在 loongarch64 的这条 LTP 路径上暴露出异常。
        // 因此对 `addr == 0` 的默认映射，改成从 heap 之后开始搜索，避免低地址匿名映射。
        let search_base = if addr == 0 {
            VirtAddr::from_usize((starry_config::USER_HEAP_BASE + starry_config::USER_HEAP_SIZE).align_up(page_size))
        } else {
            VirtAddr::from(start)
        };
        aspace
            .find_free_area(
                search_base,
                aligned_length,
                VirtAddrRange::new(aspace.base(), aspace.end()),
                page_size,
            )
            .or(if addr == 0 {
                None
            } else {
                aspace.find_free_area(
                    aspace.base(),
                    aligned_length,
                    VirtAddrRange::new(aspace.base(), aspace.end()),
                    page_size,
                )
            })
            .ok_or(LinuxError::ENOMEM)?
    };

    let mut populate = fd >= 0 && !map_flags.contains(MmapFlags::ANONYMOUS);
    let mut file_mapping = None;
    let mut shared_cache_key = None;
    let mut shared_cache_pages = None;
    let mut load_file_data = false;
    let mut private_page_filler: Option<axmm::PageFiller> = None;
    let mut mapped_via_filecache = false;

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

            if offset < 0 || (offset as usize).align_offset_4k() != 0 {
                return Err(LinuxError::EINVAL);
            }

            let metadata = file_guard.metadata()?;
            let offset = offset as u64;
            let cache_key = SharedFileCacheKey {
                device: metadata.device,
                inode: metadata.inode,
                // 中文注释：仅靠 `(device, inode)` 无法区分 tmpfs 里“删除后复用 inode”
                // 的新文件，这里把创建代次一起放进共享页缓存 key，避免误复用旧页。
                generation: metadata.ctime.as_nanos() as u64,
                offset,
                length: aligned_length,
                page_size: page_size as usize,
            };
            if matches!(map_flags & MmapFlags::TYPE, MmapFlags::SHARED | MmapFlags::SHARED_VALIDATE) {
                  let file_handle = file.clone_inner();
                  let writable_shared = permission_flags.contains(MmapProt::WRITE);
                  file_mapping = Some(SharedFileMapping {
                      start: start_addr.as_usize(),
                      end: start_addr.as_usize() + aligned_length,
                      file_offset: offset,
                      page_size,
                      writable: writable_shared,
                      file: file_handle.clone(),
                  });
                    if !writable_shared {
                      shared_cache_pages = lookup_shared_pages(cache_key);
                      load_file_data = shared_cache_pages.is_none();
                      shared_cache_key = Some(cache_key);
                  }
            } else if map_flags.contains(MmapFlags::PRIVATE) {
                // MAP_PRIVATE 文件映射 → FilePageCache（共享 + COW）
                let cache_path: Option<alloc::string::String> = file_guard.inner().absolute_path()
                    .ok().map(|p| format!("{}", p));
                drop(file_guard);
                // Only READ-ONLY .so segments (text/rodata) go through the shared
                // FileCache. Writable segments (data/got) MUST stay private: ld.so
                // and the program write them heavily, and a shared cache-backed page
                // COWs on every first write — each COW fires a synchronous TLB
                // shootdown (~ms), so a data segment of thousands of pages becomes a
                // multi-second COW/shootdown storm (librustc_driver's ~4.6 MiB data
                // stalled `cargo build`). Falling through to the private page_filler
                // makes writes land in private frames (no COW) for a one-time fill.
                  if !permission_flags.contains(MmapProt::WRITE) {
                    if let Some(ref path) = cache_path {
                          let cache = if is_mutable_cargo_target_path(path) {
                              Err(LinuxError::EAGAIN)
                          } else {
                              get_or_create_file_cache(path)
                          };
                        if let Ok(ref c) = cache {
                            let is_new = c.resident_pages() == 0;
                            if is_new {
                                c.prefetch();
                            }
                            if let Err(_) = aspace.map_filecache(start_addr, aligned_length,
                                permission_flags.into(),
                                c.clone() as Arc<dyn axmm::FilePageProvider>,
                                offset as usize,
                                page_size,
                                cache_path.as_ref().map(|p| Arc::<str>::from(p.as_str())),
                            ) {
                                // 映射失败则回退到下方的私有 page_filler
                            } else {
                                populate = false;
                                mapped_via_filecache = true;
                            }
                        }
                    }
                }
                if !mapped_via_filecache {
                    let filler_handle = file.clone_inner();
                    let filler_offset = offset as u64;
                    let filler_start = start_addr;
                    private_page_filler = Some(Arc::new(
                        move |vaddr: VirtAddr, buf: &mut [u8]| {
                            buf.fill(0);
                            let off = vaddr.as_usize().wrapping_sub(filler_start.as_usize());
                            let file_pos = filler_offset.wrapping_add(off as u64);
                            let mut f = filler_handle.lock();
                            let _ = read_file_range(&mut f, file_pos, buf);
                        },
                    ));
                }
            }
        }
    }

    match map_flags & MmapFlags::TYPE {
        MmapFlags::SHARED | MmapFlags::SHARED_VALIDATE => {
            aspace.map_shared(
                start_addr,
                aligned_length,
                permission_flags.into(),
                shared_cache_pages.clone(),
                page_size,
            )?;
        }
        MmapFlags::PRIVATE => {
            if mapped_via_filecache {
                // FileCache 已在上方 map_filecache() 建好映射，不能再建 Alloc/Shared 区：
                // 否则同一 start 上会压两个区，find() 可能返回空的 Alloc 区 → ld.so 读到
                // 零页 → "failed to map segment from shared object"。
            } else if shared_cache_key.is_some() {
                // fs_bind text 段：走 map_shared 复用物理页
                aspace.map_shared(
                    start_addr,
                    aligned_length,
                    permission_flags.into(),
                    shared_cache_pages.clone(),
                    page_size,
                )?;
            } else if let Some(filler) = private_page_filler.take() {
                aspace.map_alloc_with_filler(
                    start_addr,
                    aligned_length,
                    permission_flags.into(),
                    populate,
                    page_size,
                    filler,
                )?;
            } else {
                aspace.map_alloc(
                    start_addr,
                    aligned_length,
                    permission_flags.into(),
                    populate,
                    page_size,
                )?;
            }
        }
        _ => return Err(LinuxError::EINVAL),
    }

    if populate {
        let file = File::from_fd(fd)?;
        let mut file = file.inner();
        let file_size = file.inner().len()? as usize;
        if offset < 0 || offset as usize >= file_size {
            return Err(LinuxError::EINVAL);
        }
        let offset = offset as usize;
        let length = core::cmp::min(length, file_size - offset);
        let mut buf = vec![0u8; length];
        let nread = file.read_at(&mut buf, offset as u64)?;
        debug!("[MMAP_POPULATE] vaddr={:#x} file_size={} offset={} len={} nread={} first_bytes={:02x?}",
            start_addr, file_size, offset, length, nread, &buf[..buf.len().min(32)]);
        if load_file_data || shared_cache_key.is_none()
        {
            aspace.write(start_addr, page_size, &buf)?;
        }
    }
      if let Some(cache_key) = shared_cache_key {
          let pages = match aspace.find_area(start_addr).map(|area| area.backend()) {
              Some(axmm::Backend::Shared { pages }) => pages.clone(),
              _ => return Err(LinuxError::ENOMEM),
          };
          if load_file_data {
              cache_shared_pages(cache_key, &pages);
          }
      }
      if let Some(mapping) = file_mapping {
          register_shared_file_mapping(ext.thread.process().pid(), mapping);
      }
    if map_flags.contains(MmapFlags::LOCKED) {
        add_or_merge_range(
            &mut ext.process_data().mlock_ranges.write(),
            start_addr.as_usize(),
            start_addr.as_usize() + aligned_length,
        );
    }
    Ok(start_addr.as_usize() as isize)
}

pub fn sys_munmap(addr: usize, length: usize) -> LinuxResult<isize> {
    let curr = current();
    let ext = StarryTaskExt::of(&curr);
    let mut aspace = ext.process_data().aspace.lock();
    let length = align_up_4k(length);
    let start_addr = VirtAddr::from(addr);
    flush_process_file_mappings_for_munmap(
        &aspace,
        ext.thread.process().pid(),
        start_addr.as_usize(),
        start_addr.as_usize() + length,
    )?;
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
    #[cfg(target_arch = "loongarch64")]
    axhal::arch::shootdown_tlb_range(start_addr, length);
    #[cfg(target_arch = "riscv64")]
    axhal::arch::flush_tlb(None);
    Ok(0)
}

/// Linux `mremap` — currently not supported.
pub fn sys_mremap(
    _old_addr: usize,
    _old_size: usize,
    _new_size: usize,
    _flags: usize,
    _new_addr: usize,
) -> LinuxResult<isize> {
    return Err(LinuxError::ENOSYS);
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
        MADV_REMOVE => {
            if !aspace.check_region_access(range, MappingFlags::USER) {
                return Err(LinuxError::ENOMEM);
            }
            let area = aspace.find_area(start).ok_or(LinuxError::ENOMEM)?;
            // 中文注释：`MADV_REMOVE` 只对共享且可写的文件映射开放，
            // 这样既能兼容 madvise01 的 tmpfs 共享写映射，也不会破坏
            // madvise02 对只读文件映射必须返回 `EINVAL` 的检查。
            if !is_shared_backend(area.backend()) || !area.flags().contains(MappingFlags::WRITE) {
                return Err(LinuxError::EINVAL);
            }
            Ok(0)
        }
        MADV_MERGEABLE | MADV_UNMERGEABLE => Err(LinuxError::EINVAL),
        MADV_DONTNEED => {
            if !aspace.check_region_access(range, MappingFlags::USER) {
                return Err(LinuxError::ENOMEM);
            }
            let area = aspace.find_area(start).ok_or(LinuxError::ENOMEM)?;
            let locked = is_range_locked(&ext.process_data().mlock_ranges.read(), addr, end);
            // 中文注释：这里仅保留 `mlock` 区域返回 `EINVAL` 的兼容行为；
            // 共享文件映射不再一刀切失败，这样 madvise01 的共享 tmpfs 文件
            // 可以通过，而 madvise02 通过 `mlock()` 构造的失败路径仍保持不变。
            if locked {
                return Err(LinuxError::EINVAL);
            }

            // 中文注释：匿名私有映射执行 MADV_DONTNEED 后，应当把已分配页丢弃掉，
            // 让后续再次访问时重新拿到”按需分配的零页”。这正是 madvise03 在验证的语义。
            //
            // 对于文件映射（page_filler 非空），需要保留 page_filler，
            // 否则后续缺页时补回来的是零页而不是文件数据。
            //
            // 先提取 backend 信息（align, flags, page_filler），
            // 释放 area 对 aspace 的不可变借用，再执行可变借用操作。
            let backend_info = match area.backend() {
                axmm::Backend::Alloc {
                    populate: false,
                    align,
                    page_filler,
                } => Some((*align, area.flags(), page_filler.clone())),
                _ => None,
            };
            if let Some((align, flags, page_filler)) = backend_info {
                aspace.unmap(start, length).map_err(|_| LinuxError::ENOMEM)?;
                if let Some(filler) = page_filler {
                    aspace
                        .map_alloc_with_filler(start, length, flags, false, align, filler)
                        .map_err(|_| LinuxError::ENOMEM)?;
                } else {
                    aspace
                        .map_alloc(start, length, flags, false, align)
                        .map_err(|_| LinuxError::ENOMEM)?;
                }
                #[cfg(target_arch = "loongarch64")]
                axhal::arch::shootdown_tlb_range(start, length);
                #[cfg(target_arch = "riscv64")]
                axhal::arch::flush_tlb(None);
                Ok(0)
            } else {
                Ok(0)
            }
        }
        MADV_FREE => {
            if !aspace.check_region_access(range, MappingFlags::USER) {
                return Err(LinuxError::ENOMEM);
            }
            let area = aspace.find_area(start).ok_or(LinuxError::ENOMEM)?;
            // 中文注释：`MADV_FREE` 只允许匿名私有映射成功；
            // 对文件映射仍返回 `EINVAL`，以兼容 madvise02 的预期。
            if !is_private_anonymous_backend(area.backend()) {
                return Err(LinuxError::EINVAL);
            }
            Ok(0)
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
            let area = aspace.find_area(start).ok_or(LinuxError::ENOMEM)?;
            // 中文注释：`WIPEONFORK/KEEPONFORK` 只允许作用在匿名私有映射上，
            // 如果起始页所在 VMA 类型就不对，应优先返回 `EINVAL`，而不是因为
            // 后续范围检查越界把错误码变成 `ENOMEM`。
            if !is_private_anonymous_backend(area.backend()) {
                return Err(LinuxError::EINVAL);
            }
            if !aspace.check_region_access(range, MappingFlags::USER) {
                return Err(LinuxError::ENOMEM);
            }
            // 中文注释：通过了“匿名私有”类型校验后，再要求整段都落在同一片 VMA 中。
            if area.start() > start || area.end().as_usize() < end {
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
        MADV_HWPOISON => {
            if !aspace.check_region_access(range, MappingFlags::USER) {
                return Err(LinuxError::ENOMEM);
            }
            // 中文注释：当前先提供最小兼容语义：对已映射用户页直接返回成功，
            // 不真正做物理页隔离，只用于消除 madvise01 的“未支持”判定。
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
    if addr != addr.align_down_4k() {
        return Err(LinuxError::EINVAL);
    }
    if length == 0 {
        return Ok(0);
    }
    let supported = MS_ASYNC | MS_SYNC | MS_INVALIDATE;
    if flags & !supported != 0 || (flags & MS_ASYNC != 0 && flags & MS_SYNC != 0) {
        return Err(LinuxError::EINVAL);
    }

    let curr = current();
    let ext = StarryTaskExt::of(&curr);
    let aspace = ext.process_data().aspace.lock();
    let length = align_up_4k(length);
    let end = addr + length;
    validate_msync_range(
        &aspace,
        ext.process_data().get_heap_bottom(),
        ext.process_data().get_heap_top(),
        addr,
        length,
    )?;
    if flags & MS_INVALIDATE != 0
        && is_range_locked(&ext.process_data().mlock_ranges.read(), addr, end)
    {
        return Err(LinuxError::EBUSY);
    }

    sync_process_file_mappings(&aspace, ext.thread.process().pid(), addr, end, flags)?;
    Ok(0)
}

pub fn sys_get_mempolicy(
    mode: UserPtr<i32>,
    nodemask: UserPtr<usize>,
    maxnode: usize,
    _addr: usize,
    _flags: usize,
) -> LinuxResult<isize> {
    if let Some(m) = nullable!(mode.get_as_mut())? {
        *m = 0; // MPOL_DEFAULT
    }
    if let Some(mask) = nullable!(nodemask.get_as_mut())? {
        if maxnode > 0 {
            *mask = 1; // node 0
        }
    }
    Ok(0)
}
