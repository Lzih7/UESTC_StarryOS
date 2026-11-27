//! File-backed page cache.
//!
//! A page-granular cache of file data keyed by `(device, inode, generation)` →
//! `page_index → physical frame`. Frames are populated lazily on first access
//! (reading one page via the FS `read_at`). Under memory pressure, unused cache
//! objects can give back frames that have never been handed to a user mapping.
//! The cache implements
//! [`axmm::FilePageProvider`], so ELF exec maps read-only segments through the
//! `Backend::FileCache` backend: many processes exec'ing the same binary share
//! the same physical text/rodata pages, with no per-exec whole-file read or copy.
//!
//! This replaces the old `CACHED_ELF` (parsed-ELF cache), `TEXT_PAGE_CACHE`
//! (bespoke shared-text), and the eager whole-file read in `load_user_app`.

use alloc::{
    collections::{btree_map::Entry, BTreeMap},
    format,
    string::String,
    sync::Arc,
    vec,
    vec::Vec,
};
use axerrno::LinuxResult;
use axfs_ng::{File, FileFlags, FS_CONTEXT};
use axhal::mem::phys_to_virt;
use axhal::paging::PageSize;
use axhal::time::monotonic_time_nanos;
use axsync::Mutex;
use axtask::yield_now;
use memory_addr::{PhysAddr, VirtAddr, PAGE_SIZE_4K};
use spin::lock_api::RwLock;

use axmm::FilePageProvider;
use crate::task::{StarryTaskExt, current};

/// Read-ahead cluster size (pages). On a cache miss we also populate the next
/// `READAHEAD_PAGES` sequential pages, amortizing per-page fault trap cost for
/// the (sequential) text/rodata access pattern.
const READAHEAD_PAGES: u64 = 32;
const PAGE_CACHE_WAIT_LOG_NS: u64 = 2_000_000_000;
const MIN_FREE_PAGES: usize = 4 * 1024 * 1024 / PAGE_SIZE_4K;
const MAX_FREE_PAGES: usize = 64 * 1024 * 1024 / PAGE_SIZE_4K;

struct CachePage {
    frame: PhysAddr,
    align: PageSize,
    handed_to_mapping: bool,
}

impl CachePage {
    fn allocate(align: PageSize) -> Option<Self> {
        Some(Self {
            frame: axmm::alloc_phys_frame(true, align)?,
            align,
            handed_to_mapping: false,
        })
    }
}

impl Drop for CachePage {
    fn drop(&mut self) {
        if !self.handed_to_mapping {
            // Only the cache has owned this frame. No user translation can
            // refer to it, and active cache readers keep the provider alive.
            unsafe { axmm::release_phys_frame(self.frame, self.align) };
        }
    }
}

/// A per-file page cache: maps page index → owned physical frame.
pub struct FilePageCache {
    /// `(device, inode, generation)` — the cache identity.
    pub file_id: (u64, u64, u64),
    /// Human-readable path used for VMA diagnostics.
    debug_path: Arc<str>,
    /// File size in bytes.
    pub size: u64,
    /// Reads one page (page index → 4 KiB buffer) from the backing file. The
    /// buffer may be partially filled at EOF; callers zero it first.
    read_page: Arc<dyn Fn(u64, &mut [u8]) + Send + Sync>,
    /// page index → physical frame and whether it has left the cache.
    pages: Mutex<BTreeMap<u64, CachePage>>,
}

impl FilePageCache {
    fn new(
        debug_path: Arc<str>,
        file_id: (u64, u64, u64),
        size: u64,
        read_page: Arc<dyn Fn(u64, &mut [u8]) + Send + Sync>,
    ) -> Self {
        Self {
            file_id,
            debug_path,
            size,
            read_page,
            pages: Mutex::new(BTreeMap::new()),
        }
    }

    /// Ensure `page_idx` is resident; return its physical frame.
    ///
    /// Lock order: `pages.lock()` is only held during cache lookup and insert.
    /// The expensive `read_page` I/O is done **outside** the lock to avoid
    /// blocking other threads waiting on `pages.lock()` (e.g. invalidate's
    /// `resident_pages()`), and crucially to avoid the ABBA deadlock with
    /// `sync_mapping_to_file`:
    ///
    ///   populate:  read_page → file.lock() → pages.lock()
    ///   writeback: file.lock() → pages.lock()  (via invalidate)
    ///
    /// Both paths now acquire `file.lock()` before `pages.lock()`, consistent.
    fn populate(&self, page_idx: u64, align: PageSize, for_mapping: bool) -> Option<PhysAddr> {
        // Fast path: already cached — brief lock.
        {
            let mut pages = self.pages.lock();
            if let Some(page) = pages.get_mut(&page_idx) {
                page.handed_to_mapping |= for_mapping;
                return Some(page.frame);
            }
        }

        // Allocate and read the page OUTSIDE `pages.lock()`.
        let page = CachePage::allocate(align)?;
        let page_size: usize = align.into();
        let vaddr: VirtAddr = phys_to_virt(page.frame);
        let buf = unsafe { core::slice::from_raw_parts_mut(vaddr.as_mut_ptr(), page_size) };
        (self.read_page)(page_idx, buf);

        // Insert; re-check for a concurrent winner.
        let mut pages = self.pages.lock();
        let page = pages.entry(page_idx).or_insert(page);
        page.handed_to_mapping |= for_mapping;
        Some(page.frame)
    }

    /// Populate every page of the file. Reads in 128-page (512KB) chunks to
    /// minimise ext4 calls so lwext4 bcache batches blocks efficiently.
    pub fn prefetch(&self) {
        let page_size = PAGE_SIZE_4K as u64;
        let npages = self.size.div_ceil(page_size);
        let mut idx: u64 = 0;
        while idx < npages {
            let batch = (npages - idx).min(128) as usize;
            let mut frames = Vec::with_capacity(batch);
            for _ in 0..batch {
                if let Some(page) = CachePage::allocate(PageSize::Size4K) {
                    frames.push(page);
                } else { break; }
            }
            let n = frames.len();
            if n == 0 { break; }
            let mut buf = vec![0u8; n * page_size as usize];
            (self.read_page)(idx, &mut buf);
            let mut pages = self.pages.lock();
            for (i, page) in frames.into_iter().enumerate() {
                let page_idx = idx + i as u64;
                if let Entry::Vacant(entry) = pages.entry(page_idx) {
                    let va = phys_to_virt(page.frame);
                    let pg =
                        unsafe { core::slice::from_raw_parts_mut(va.as_mut_ptr(), page_size as usize) };
                    let off = i * page_size as usize;
                    pg.copy_from_slice(&buf[off..off + page_size as usize]);
                    entry.insert(page);
                }
            }
            idx += n as u64;
        }
    }

    /// Number of resident pages (for stats logging).
    pub fn resident_pages(&self) -> usize {
        self.pages.lock().len()
    }

    pub fn debug_path_arc(&self) -> Arc<str> {
        self.debug_path.clone()
    }

    /// Copies `buf.len()` bytes starting at byte `offset` from the file into
    /// `buf`, populating (and caching) the covering pages on demand. Used for
    /// reading ELF data segments and TLS initial images without a whole-file
    /// read. Bytes past EOF are left as-is (callers should pre-zero `buf`).
    pub fn read_bytes(&self, offset: u64, buf: &mut [u8]) {
        let page_size = PAGE_SIZE_4K as u64;
        let mut done: u64 = 0;
        while done < buf.len() as u64 {
            let cur = offset + done;
            let page_idx = cur / page_size;
            let page_off = (cur % page_size) as usize;
            let frame = match self.populate(page_idx, PageSize::Size4K, false) {
                Some(f) => f,
                None => break,
            };
            let vaddr = phys_to_virt(frame);
            let pg = unsafe { core::slice::from_raw_parts(vaddr.as_ptr(), page_size as usize) };
            let copy = (buf.len() as u64 - done).min(page_size - page_off as u64) as usize;
            buf[done as usize..done as usize + copy]
                .copy_from_slice(&pg[page_off..page_off + copy]);
            done += copy as u64;
        }
    }
}

impl FilePageProvider for FilePageCache {
    fn get_page(&self, file_offset: u64, align: PageSize) -> Option<PhysAddr> {
        let page_size: usize = align.into();
        let page_idx = file_offset / page_size as u64;

        let frame = self.populate(page_idx, align, true)?;

        // Read-ahead: warm the next few sequential pages so subsequent faults
        // hit the cache. Bounded by EOF.
        let npages = self.size.div_ceil(page_size as u64);
        for k in 1..=READAHEAD_PAGES {
            let idx = page_idx.saturating_add(k);
            if idx >= npages {
                break;
            }
            let _ = self.populate(idx, align, false);
        }
        Some(frame)
    }
}

/// Global registry: file identity → its page cache.
static FILE_PAGE_CACHE: RwLock<BTreeMap<(u64, u64, u64), Arc<FilePageCache>>> =
    RwLock::new(BTreeMap::new());

/// Reclaims unused file cache frames below the free-page reserve.
/// Returns the number of physical pages actually returned to the allocator.
pub fn reclaim_file_cache_under_pressure() -> usize {
    let allocator = axalloc::global_allocator();
    let available = allocator.available_pages();
    if available >= MAX_FREE_PAGES {
        return 0;
    }
    let total = available.saturating_add(allocator.used_pages());
    let reserve = (total / 100).clamp(MIN_FREE_PAGES, MAX_FREE_PAGES);
    if available >= reserve {
        return 0;
    }

    // Allow one reclaimer at a time, without making clone wait on the registry.
    let Some(mut registry) = FILE_PAGE_CACHE.try_write() else {
        return 0;
    };
    let mut remaining = reserve.saturating_sub(allocator.available_pages());
    let mut reclaimed = 0;
    for provider in registry.values_mut() {
        if remaining == 0 {
            break;
        }
        // Under the registry lock, exclusive ownership rules out user VMAs,
        // prefetch and read_bytes, which can access frames without pages.lock().
        if let Some(provider) = Arc::get_mut(provider) {
            provider.pages.get_mut().retain(|_, page| {
                if remaining == 0 || page.handed_to_mapping {
                    return true;
                }
                let size: usize = page.align.into();
                let pages = size / PAGE_SIZE_4K;
                reclaimed += pages;
                remaining = remaining.saturating_sub(pages);
                false
            });
        }
    }
    drop(registry);
    if reclaimed > 0 {
        axlog::debug!(
            "file page cache reclaimed {reclaimed} pages (free before={available}, reserve={reserve})"
        );
    }
    reclaimed
}
struct ActiveFileWriteOwner {
    op: &'static str,
    path: Option<Arc<str>>,
    count: usize,
}

struct ActiveFileWriteState {
    total: usize,
    last_path: Option<Arc<str>>,
    owners: BTreeMap<(u32, u64), ActiveFileWriteOwner>,
}

static ACTIVE_FILE_WRITES: RwLock<BTreeMap<(u64, u64), ActiveFileWriteState>> =
    RwLock::new(BTreeMap::new());

fn get_or_create_file_cache_inner(
    debug_path: Arc<str>,
    file_id: (u64, u64, u64),
    size: u64,
    read_page: Arc<dyn Fn(u64, &mut [u8]) + Send + Sync>,
) -> Arc<FilePageCache> {
    if let Some(c) = FILE_PAGE_CACHE.read().get(&file_id).cloned() {
        return c;
    }
    let mut w = FILE_PAGE_CACHE.write();
    if let Some(c) = w.get(&file_id) {
        return c.clone();
    }
    let cache = Arc::new(FilePageCache::new(debug_path, file_id, size, read_page));
    w.insert(file_id, cache.clone());
    cache
}

fn try_get_or_create_file_cache_while_quiescent(
    debug_path: Arc<str>,
    file_id: (u64, u64, u64),
    size: u64,
    read_page: Arc<dyn Fn(u64, &mut [u8]) + Send + Sync>,
) -> Option<Arc<FilePageCache>> {
    let writes = ACTIVE_FILE_WRITES.read();
    if writes
        .get(&(file_id.0, file_id.1))
        .map(|state| state.total)
        .unwrap_or(0)
        > 0
    {
        return None;
    }
    Some(get_or_create_file_cache_inner(
        debug_path, file_id, size, read_page,
    ))
}

pub fn begin_file_write(device: u64, inode: u64, path: Option<&str>, op: &'static str) {
    let curr = current();
    let tid = curr.id().as_u64();
    let pid = StarryTaskExt::of(&curr).thread.process().pid();
    {
        let mut writes = ACTIVE_FILE_WRITES.write();
        let state = writes.entry((device, inode)).or_insert_with(|| ActiveFileWriteState {
            total: 0,
            last_path: None,
            owners: BTreeMap::new(),
        });
        state.total += 1;
        if let Some(path) = path {
            state.last_path = Some(Arc::from(path));
        }
        let owner = state
            .owners
            .entry((pid, tid))
            .or_insert_with(|| ActiveFileWriteOwner {
                op,
                path: path.map(Arc::from),
                count: 0,
            });
        owner.op = op;
        if owner.path.is_none() {
            owner.path = path.map(Arc::from);
        }
        owner.count += 1;
    }
}

pub fn end_file_write(device: u64, inode: u64) {
    let curr = current();
    let tid = curr.id().as_u64();
    let pid = StarryTaskExt::of(&curr).thread.process().pid();
    {
        let mut writes = ACTIVE_FILE_WRITES.write();
        if let Some(state) = writes.get_mut(&(device, inode)) {
            state.total = state.total.saturating_sub(1);
            if let Some(owner) = state.owners.get_mut(&(pid, tid)) {
                owner.count = owner.count.saturating_sub(1);
                if owner.count == 0 {
                    state.owners.remove(&(pid, tid));
                }
            }
            if state.total == 0 {
                writes.remove(&(device, inode));
            }
        }
    }
}

fn active_file_writers(device: u64, inode: u64) -> usize {
    ACTIVE_FILE_WRITES
        .read()
        .get(&(device, inode))
        .map(|state| state.total)
        .unwrap_or(0)
}

fn active_file_writers_debug(device: u64, inode: u64, fallback_path: &str) -> Option<(usize, Arc<str>, String)> {
    let writes = ACTIVE_FILE_WRITES.read();
    let state = writes.get(&(device, inode))?;
    let path = state
        .last_path
        .clone()
        .unwrap_or_else(|| Arc::from(fallback_path));
    let mut holders = String::new();
    for ((pid, tid), owner) in state.owners.iter().take(6) {
        if !holders.is_empty() {
            holders.push_str(" | ");
        }
        let owner_path = owner.path.as_deref().unwrap_or(path.as_ref());
        holders.push_str(&format!(
            "pid={} tid={} op={} count={} path={}",
            pid, tid, owner.op, owner.count, owner_path
        ));
    }
    Some((state.total, path, holders))
}

fn wait_for_quiescent_file(path: &str, device: u64, inode: u64) {
    let mut last_log_ns = 0;
    while active_file_writers(device, inode) > 0 {
        let now_ns = monotonic_time_nanos();
        if last_log_ns == 0 || now_ns.saturating_sub(last_log_ns) >= PAGE_CACHE_WAIT_LOG_NS {
            if let Some((total, tracked_path, holders)) = active_file_writers_debug(device, inode, path) {
                axlog::ax_println!(
                    "[PAGE_CACHE_WAIT] path={} dev={} ino={} active_writers={} holders={}",
                    tracked_path,
                    device,
                    inode,
                    total,
                    holders
                );
            }
            last_log_ns = now_ns;
        }
        yield_now();
    }
}

/// Invalidate (remove) all file page cache entries for `(device, inode)`.
///
/// Lock order: `FILE_PAGE_CACHE.write()` is held only while collecting and
/// removing entries from the registry, so this never holds the global write
/// lock and per-FilePageCache `pages.lock()` simultaneously — avoiding the
/// ABBA deadlock with `populate()`.
pub fn invalidate_file_page_cache(device: u64, inode: u64) -> usize {
    // Phase 1: collect and remove under the global write lock.
    let removed: Vec<Arc<FilePageCache>> = {
        let mut cache = FILE_PAGE_CACHE.write();
        let keys: Vec<_> = cache
            .keys()
            .filter(|(dev, ino, _)| *dev == device && *ino == inode)
            .copied()
            .collect();
        keys.iter().filter_map(|key| cache.remove(key)).collect()
    };
    let count = removed.len();
    if count == 0 {
        return 0;
    }
    count
}

/// Returns the page cache for `path`, creating it on first use.
///
/// Resolves the path under `FS_CONTEXT`, captures `(device, inode, ctime)` and a
/// page-read callback (holding the resolved `Location`), then registers/reuses
/// the per-file cache. Safe to call concurrently; the second caller reuses the
/// first's cache.
pub fn get_or_create_file_cache(path: &str) -> LinuxResult<Arc<FilePageCache>> {
    let debug_path: Arc<str> = Arc::from(path);
    loop {
        let (file_id, size, read_page, active_writers) = {
            let fs = FS_CONTEXT.lock();
            let loc = fs.resolve(path)?;
            let meta = loc.metadata().map_err(|_| axerrno::LinuxError::ENOENT)?;
            let device = loc.mountpoint().device();
            let inode = loc.inode();
            let generation = meta.ctime.as_nanos() as u64;
            let size = meta.size;
            let active_writers = active_file_writers(device, inode);

            // Capture the resolved location in a page-read closure. A fresh `File`
            // is constructed per read (cheap: it only wraps the `Location`); the
            // ext4 fs lock is taken internally by `read_at`, not `FS_CONTEXT`.
            let read_page: Arc<dyn Fn(u64, &mut [u8]) + Send + Sync> = {
                let location = loc;
                Arc::new(move |page_idx, buf| {
                    let mut f = File::new(location.clone(), FileFlags::READ);
                    let off = page_idx * (PAGE_SIZE_4K as u64);
                    match f.read_at(buf, off) {
                        Ok(n) if n < buf.len() => {
                            buf[n..].fill(0);
                        }
                        Err(e) => {
                            axlog::warn!("[PG_ERR] read failed off={} len={} err={:?}", off, buf.len(), e);
                        }
                        _ => {}
                    }
                })
            };
            ((device, inode, generation), size, read_page, active_writers)
        };
        if active_writers == 0 {
            if let Some(cache) =
                try_get_or_create_file_cache_while_quiescent(
                    debug_path.clone(),
                    file_id,
                    size,
                    read_page,
                )
            {
                return Ok(cache);
            }
        }
        wait_for_quiescent_file(path, file_id.0, file_id.1);
    }
}

/// Drops registry ownership. Active users keep their providers alive.
pub fn clear_file_page_cache() {
    let removed = core::mem::take(&mut *FILE_PAGE_CACHE.write());
    drop(removed);
}
