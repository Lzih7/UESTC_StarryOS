//! File-backed page cache.
//!
//! A page-granular cache of file data keyed by `(device, inode, generation)` →
//! `page_index → physical frame`. Frames are populated lazily on first access
//! (reading one page via the FS `read_at`) and kept resident for the lifetime of
//! the cache (no eviction — the bench machine has 16 GiB). The cache implements
//! [`axmm::FilePageProvider`], so ELF exec maps read-only segments through the
//! `Backend::FileCache` backend: many processes exec'ing the same binary share
//! the same physical text/rodata pages, with no per-exec whole-file read or copy.
//!
//! This replaces the old `CACHED_ELF` (parsed-ELF cache), `TEXT_PAGE_CACHE`
//! (bespoke shared-text), and the eager whole-file read in `load_user_app`.

use alloc::{
    collections::{btree_map::Entry, BTreeMap},
    sync::Arc,
    vec,
    vec::Vec,
};
use axerrno::LinuxResult;
use axfs_ng::{File, FileFlags, FS_CONTEXT};
use axhal::mem::phys_to_virt;
use axhal::paging::PageSize;
use axsync::Mutex;
use axtask::yield_now;
use memory_addr::{PhysAddr, VirtAddr, PAGE_SIZE_4K};
use spin::lock_api::RwLock;

use axmm::FilePageProvider;

/// Read-ahead cluster size (pages). On a cache miss we also populate the next
/// `READAHEAD_PAGES` sequential pages, amortizing per-page fault trap cost for
/// the (sequential) text/rodata access pattern.
const READAHEAD_PAGES: u64 = 32;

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
    /// page index → physical frame (cache-owned, never freed in v1).
    pages: Mutex<BTreeMap<u64, PhysAddr>>,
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
    fn populate(&self, page_idx: u64, align: PageSize) -> Option<PhysAddr> {
        // Fast path: already cached — brief lock.
        {
            let pages = self.pages.lock();
            if let Some(&frame) = pages.get(&page_idx) {
                return Some(frame);
            }
        }

        // Allocate and read the page OUTSIDE `pages.lock()`.
        let frame = axmm::alloc_phys_frame(false, align)?;
        let page_size: usize = align.into();
        let vaddr: VirtAddr = phys_to_virt(frame);
        let buf = unsafe { core::slice::from_raw_parts_mut(vaddr.as_mut_ptr(), page_size) };
        for b in buf.iter_mut() { *b = 0; }
        (self.read_page)(page_idx, buf);

        // Insert; re-check for a concurrent winner.
        let mut pages = self.pages.lock();
        if let Some(&existing) = pages.get(&page_idx) {
            // Another thread beat us — use its frame, leak ours.
            return Some(existing);
        }
        pages.insert(page_idx, frame);
        Some(frame)
    }

    /// Populate every page of the file. Reads in 128-page (512KB) chunks to
    /// minimise ext4 calls so lwext4 bcache batches blocks efficiently.
    pub fn prefetch(&self) {
        let page_size = PAGE_SIZE_4K as u64;
        let npages = self.size.div_ceil(page_size);
        let mut idx: u64 = 0;
        while idx < npages {
            let batch = (npages - idx).min(128) as usize;
            let mut frames: Vec<PhysAddr> = Vec::with_capacity(batch);
            for _ in 0..batch {
                if let Some(f) = axmm::alloc_phys_frame(false, PageSize::Size4K) {
                    let va = phys_to_virt(f);
                    unsafe { core::ptr::write_bytes(va.as_mut_ptr(), 0, page_size as usize); }
                    frames.push(f);
                } else { break; }
            }
            let n = frames.len();
            if n == 0 { break; }
            let mut buf = vec![0u8; n * page_size as usize];
            (self.read_page)(idx, &mut buf);
            let mut pages = self.pages.lock();
            for (i, &f) in frames.iter().enumerate() {
                let page_idx = idx + i as u64;
                if let Entry::Vacant(entry) = pages.entry(page_idx) {
                    let va = phys_to_virt(f);
                    let pg =
                        unsafe { core::slice::from_raw_parts_mut(va.as_mut_ptr(), page_size as usize) };
                    let off = i * page_size as usize;
                    pg.copy_from_slice(&buf[off..off + page_size as usize]);
                    entry.insert(f);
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
            let frame = match self.populate(page_idx, PageSize::Size4K) {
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

        let frame = self.populate(page_idx, align)?;

        // Read-ahead: warm the next few sequential pages so subsequent faults
        // hit the cache. Bounded by EOF.
        let npages = self.size.div_ceil(page_size as u64);
        for k in 1..=READAHEAD_PAGES {
            let idx = page_idx.saturating_add(k);
            if idx >= npages {
                break;
            }
            let _ = self.populate(idx, align);
        }
        Some(frame)
    }
}

/// Global registry: file identity → its page cache.
static FILE_PAGE_CACHE: RwLock<BTreeMap<(u64, u64, u64), Arc<FilePageCache>>> =
    RwLock::new(BTreeMap::new());
static ACTIVE_FILE_WRITES: RwLock<BTreeMap<(u64, u64), usize>> =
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
    if writes.get(&(file_id.0, file_id.1)).copied().unwrap_or(0) > 0 {
        return None;
    }
    Some(get_or_create_file_cache_inner(
        debug_path, file_id, size, read_page,
    ))
}

pub fn begin_file_write(device: u64, inode: u64) {
    {
        let mut writes = ACTIVE_FILE_WRITES.write();
        let writers = writes.entry((device, inode)).or_insert(0);
        *writers += 1;
    }
}

pub fn end_file_write(device: u64, inode: u64) {
    {
        let mut writes = ACTIVE_FILE_WRITES.write();
        if let Some(writers) = writes.get_mut(&(device, inode)) {
            *writers = writers.saturating_sub(1);
            let rem = *writers;
            if rem == 0 {
                writes.remove(&(device, inode));
            }
        }
    }
}

fn active_file_writers(device: u64, inode: u64) -> usize {
    ACTIVE_FILE_WRITES
        .read()
        .get(&(device, inode))
        .copied()
        .unwrap_or(0)
}

fn wait_for_quiescent_file(device: u64, inode: u64) {
    while active_file_writers(device, inode) > 0 {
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
        wait_for_quiescent_file(file_id.0, file_id.1);
    }
}

/// Drops all registry entries. Live `Backend::FileCache` mappings keep their
/// `Arc<FilePageCache>` (and frames) alive until unmapped; frames are never
/// reclaimed in v1 regardless.
pub fn clear_file_page_cache() {
    FILE_PAGE_CACHE.write().clear();
}
