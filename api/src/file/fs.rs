use alloc::{collections::BTreeMap, format, string::String, sync::Arc};
use core::{any::Any, ffi::c_int, sync::atomic::AtomicBool};

use axerrno::{LinuxError, LinuxResult};
use axfs_ng::fs::ext4::Inode as Ext4Inode;
use axfs_ng::{FS_CONTEXT, FsContext};
use axfs_ng_vfs::{DeviceId, Location, Metadata, NodeType};
use axio::{PollState, Read, Seek, SeekFrom};
use axsync::{Mutex, MutexGuard, RawMutex};
use linux_raw_sys::general::{AT_EMPTY_PATH, AT_FDCWD, AT_SYMLINK_NOFOLLOW};
use spin::RwLock;
use starry_core::page_cache::{begin_file_write, end_file_write, invalidate_file_page_cache};

use super::{FileLike, Kstat, get_file_like};

static SPECIAL_RDEV_TABLE: RwLock<BTreeMap<(u64, u64), DeviceId>> = RwLock::new(BTreeMap::new());
const EXT4_BULK_ARCHIVE_CHUNK: usize = 8 * 1024 * 1024;

fn is_debug_build_io_path(path: &str) -> bool {
    let in_debug_build = path.contains("/work/tgoskits/target/debug/build/")
        || path.contains("/work/macrocheck-target/debug/build/");
    in_debug_build
        && (path.ends_with(".o")
            || path.ends_with(".a")
            || path.contains("/build_script_build")
            || path.ends_with("/build-script-build"))
}

fn preferred_bulk_write_chunk(path: &str, offset: u64, len: usize) -> Option<usize> {
    let expected_end = offset.saturating_add(len as u64);
    ((path.ends_with(".rlib") || path.ends_with(".a"))
        && expected_end >= EXT4_BULK_ARCHIVE_CHUNK as u64)
        .then_some(EXT4_BULK_ARCHIVE_CHUNK)
}

pub fn register_special_file_rdev(metadata: &Metadata, rdev: DeviceId) {
    SPECIAL_RDEV_TABLE
        .write()
        .insert((metadata.device, metadata.inode), rdev);
}

fn lookup_special_file_rdev(metadata: &Metadata) -> Option<DeviceId> {
    SPECIAL_RDEV_TABLE
        .read()
        .get(&(metadata.device, metadata.inode))
        .copied()
}

pub fn with_fs<R>(
    dirfd: c_int,
    f: impl FnOnce(&mut FsContext<RawMutex>) -> LinuxResult<R>,
) -> LinuxResult<R> {
    let mut fs = FS_CONTEXT.lock();
    if dirfd == AT_FDCWD {
        f(&mut fs)
    } else {
        let dir = Directory::from_fd(dirfd)?.inner.clone();
        f(&mut fs.with_current_dir(dir)?)
    }
}

pub enum ResolveAtResult {
    File(Location<RawMutex>),
    Other(Arc<dyn FileLike>),
}
impl ResolveAtResult {
    pub fn into_file(self) -> Option<Location<RawMutex>> {
        match self {
            Self::File(file) => Some(file),
            Self::Other(_) => None,
        }
    }

    pub fn stat(&self) -> LinuxResult<Kstat> {
        match self {
            Self::File(file) => file.metadata().map(|it| metadata_to_kstat(&it)),
            Self::Other(file_like) => file_like.stat(),
        }
    }
}

pub fn resolve_at(dirfd: c_int, path: Option<&str>, flags: u32) -> LinuxResult<ResolveAtResult> {
    match path {
        Some("") | None => {
            if flags & AT_EMPTY_PATH == 0 {
                return Err(LinuxError::ENOENT);
            }
            let file_like = get_file_like(dirfd)?;
            let f = file_like.clone().into_any();
            Ok(if let Some(file) = f.downcast_ref::<File>() {
                ResolveAtResult::File(file.inner().inner().clone())
            } else if let Some(dir) = f.downcast_ref::<Directory>() {
                ResolveAtResult::File(dir.inner().clone())
            } else {
                ResolveAtResult::Other(file_like)
            })
        }
        Some(path) => {
            // Check for pathname too long before resolving dirfd
            const PATH_MAX: usize = 4096;
            if path.len() > PATH_MAX {
                return Err(LinuxError::ENAMETOOLONG);
            }
            // Absolute paths should ignore dirfd
            if path.starts_with('/') {
                let fs = FS_CONTEXT.lock();
                if flags & AT_SYMLINK_NOFOLLOW != 0 {
                    fs.resolve_no_follow(path)
                } else {
                    fs.resolve(path)
                }
                .map(ResolveAtResult::File)
            } else {
                with_fs(dirfd, |fs| {
                    if flags & AT_SYMLINK_NOFOLLOW != 0 {
                        fs.resolve_no_follow(path)
                    } else {
                        fs.resolve(path)
                    }
                    .map(ResolveAtResult::File)
                })
            }
        }
    }
}

pub fn metadata_to_kstat(metadata: &Metadata) -> Kstat {
    let ty = metadata.node_type as u8;
    let perm = metadata.mode.bits() as u32;
    let mode = ((ty as u32) << 12) | perm;
    let rdev = if metadata.rdev == DeviceId::default()
        && matches!(
            metadata.node_type,
            NodeType::CharacterDevice | NodeType::BlockDevice
        )
    {
        lookup_special_file_rdev(metadata).unwrap_or_default()
    } else {
        metadata.rdev
    };
    Kstat {
        dev: metadata.device,
        ino: metadata.inode,
        mode,
        nlink: metadata.nlink as _,
        uid: metadata.uid,
        gid: metadata.gid,
        size: metadata.size,
        blksize: metadata.block_size as _,
        blocks: metadata.blocks,
        rdev,
        atime: metadata.atime,
        mtime: metadata.mtime,
        ctime: metadata.ctime,
    }
}

/// File wrapper for `axfs::fops::File`.
pub struct File {
    inner: Arc<Mutex<axfs_ng::File<RawMutex>>>,
    path_only: bool,
    write_guard: Option<FileWriteGuard>,
}

struct FileWriteGuard {
    device: u64,
    inode: u64,
    debug_path: Option<Arc<str>>,
}

impl FileWriteGuard {
    fn new(device: u64, inode: u64, debug_path: Option<Arc<str>>) -> Self {
        begin_file_write(device, inode);
        Self {
            device,
            inode,
            debug_path,
        }
    }
}

impl Drop for FileWriteGuard {
    fn drop(&mut self) {
        // #region debug-point A:build-output-close
        if let Some(path) = self.debug_path.as_deref() {
            if is_debug_build_io_path(path) {
                warn!(
                    "[BUILD_IO_CLOSE] path={} dev={} ino={}",
                    path, self.device, self.inode
                );
            }
        }
        // #endregion debug-point A:build-output-close
        end_file_write(self.device, self.inode);
    }
}

impl File {
    pub fn new(inner: axfs_ng::File<RawMutex>, path_only: bool) -> Self {
        let write_guard = if !path_only && inner.writable() {
            inner
                .inner()
                .metadata()
                .ok()
                .filter(|meta| meta.node_type == NodeType::RegularFile)
                .map(|meta| {
                    let debug_path = inner
                        .inner()
                        .absolute_path()
                        .ok()
                        .map(|path| Arc::<str>::from(format!("{}", path)));
                    FileWriteGuard::new(meta.device, meta.inode, debug_path)
                })
        } else {
            None
        };
        Self {
            inner: Arc::new(Mutex::new(inner)),
            path_only,
            write_guard,
        }
    }

    /// Get the inner node of the file.
    pub fn inner(&self) -> MutexGuard<axfs_ng::File<RawMutex>> {
        self.inner.lock()
    }

    pub fn clone_inner(&self) -> Arc<Mutex<axfs_ng::File<RawMutex>>> {
        self.inner.clone()
    }

    pub fn is_path_only(&self) -> bool {
        self.path_only
    }

    fn preferred_ext4_write_chunk(
        inner: &axfs_ng::File<RawMutex>,
        offset: u64,
        len: usize,
    ) -> Option<(String, usize)> {
        let path = inner.inner().absolute_path().ok()?;
        let path = format!("{}", path);
        preferred_bulk_write_chunk(&path, offset, len).map(|chunk_size| (path, chunk_size))
    }

    fn try_ext4_bulk_write(
        inner: &mut axfs_ng::File<RawMutex>,
        path: &str,
        buf: &[u8],
        offset: u64,
        chunk_size: usize,
        update_pos: bool,
    ) -> Option<LinuxResult<usize>> {
        warn!(
            "[BUILD_IO_BULK] path={} off={} len={} chunk_size={}",
            path,
            offset,
            buf.len(),
            chunk_size,
        );
        let inode = inner
            .inner()
            .entry()
            .downcast::<Ext4Inode<RawMutex>>()
            .ok()?;
        let written = match inode.write_at_bulk(buf, offset, chunk_size) {
            Ok(written) => written,
            Err(err) => return Some(Err(err.into())),
        };
        if update_pos {
            if let Err(err) = inner.seek(SeekFrom::Start(offset + written as u64)) {
                return Some(Err(err.into()));
            }
        }
        Some(Ok(written))
    }

    fn with_regular_file_write<T>(
        &self,
        op: &str,
        offset: u64,
        len: usize,
        f: impl FnOnce(&mut axfs_ng::File<RawMutex>) -> LinuxResult<T>,
    ) -> LinuxResult<T> {
        let mut inner = self.inner();
        if !inner.writable() {
            return Err(LinuxError::EBADF);
        }

        let meta = inner.inner().metadata()?;
        let guarded = meta.node_type == NodeType::RegularFile;
        let needs_scope_guard = guarded && self.write_guard.is_none();
        let debug_path = if guarded {
            inner.inner()
                .absolute_path()
                .ok()
                .map(|path| format!("{}", path))
        } else {
            None
        };
        let size_before = if guarded { Some(meta.size) } else { None };
        if needs_scope_guard {
            begin_file_write(meta.device, meta.inode);
        }

        let result = f(&mut inner);
        let size_after = if guarded {
            inner.inner().metadata().ok().map(|m| m.size)
        } else {
            None
        };

        if guarded {
            if result.is_ok() {
                invalidate_file_page_cache(meta.device, meta.inode);
            }
            // #region debug-point A:build-output-write
            if let Some(path) = debug_path.as_deref() {
                if is_debug_build_io_path(path) {
                    let expected_end = offset.saturating_add(len as u64);
                    let observed_end = size_after.unwrap_or(0);
                    let should_log = op == "set_len"
                        || result.is_err()
                        || observed_end < expected_end
                        || size_before.unwrap_or(0) > observed_end;
                    if should_log {
                        warn!(
                            "[BUILD_IO_TRACE] op={} path={} off={} len={} size_before={:?} size_after={:?} expected_end={} result={:?}",
                            op,
                            path,
                            offset,
                            len,
                            size_before,
                            size_after,
                            expected_end,
                            result.as_ref().map(|_| "ok"),
                        );
                    }
                }
            }
            // #endregion debug-point A:build-output-write
            if needs_scope_guard {
                end_file_write(meta.device, meta.inode);
            }
        }

        result
    }

    pub fn write_with_cache(&self, buf: &[u8]) -> LinuxResult<usize> {
        let offset = {
            let inner = self.inner();
            inner.position()
        };
        self.with_regular_file_write("write", offset, buf.len(), |inner| {
            if !inner.is_append() {
                if let Some((path, chunk_size)) =
                    Self::preferred_ext4_write_chunk(inner, offset, buf.len())
                {
                    if let Some(result) =
                        Self::try_ext4_bulk_write(inner, &path, buf, offset, chunk_size, true)
                    {
                        return result;
                    }
                }
            }
            inner.write(buf).map_err(Into::into)
        })
    }

    pub fn write_at_with_cache(&self, buf: &[u8], offset: u64) -> LinuxResult<usize> {
        self.with_regular_file_write("write_at", offset, buf.len(), |inner| {
            if let Some((path, chunk_size)) =
                Self::preferred_ext4_write_chunk(inner, offset, buf.len())
            {
                if let Some(result) =
                    Self::try_ext4_bulk_write(inner, &path, buf, offset, chunk_size, false)
                {
                    return result;
                }
            }
            inner.write_at(buf, offset).map_err(Into::into)
        })
    }

    pub fn append_with_cache(&self, buf: &[u8]) -> LinuxResult<(usize, u64)> {
        let offset = {
            let inner = self.inner();
            inner.position()
        };
        self.with_regular_file_write("append", offset, buf.len(), |inner| {
            inner.access(axfs_ng::FileFlags::WRITE)?.append(buf).map_err(Into::into)
        })
    }

    pub fn set_len_with_cache(&self, size: u64) -> LinuxResult<()> {
        self.with_regular_file_write("set_len", 0, 0, |inner| {
            inner.set_len(size).map_err(Into::into)
        })
    }
}

impl FileLike for File {
    fn read(&self, buf: &mut [u8]) -> LinuxResult<usize> {
        let mut inner = self.inner();
        if !inner.readable() {
            return Err(LinuxError::EBADF);
        }
        Ok(inner.read(buf)?)
    }

    fn write(&self, buf: &[u8]) -> LinuxResult<usize> {
        self.write_with_cache(buf)
    }

    fn stat(&self) -> LinuxResult<Kstat> {
        Ok(metadata_to_kstat(&self.inner().metadata()?))
    }

    fn into_any(self: Arc<Self>) -> Arc<dyn Any + Send + Sync> {
        self
    }

    fn poll(&self) -> LinuxResult<PollState> {
        Ok(PollState {
            readable: true,
            writable: true,
        })
    }

    fn from_fd(fd: c_int) -> LinuxResult<Arc<Self>>
    where
        Self: Sized + 'static,
    {
        let any = get_file_like(fd)?.into_any();

        any.downcast::<Self>().map_err(|any| {
            if any.is::<Directory>() {
                LinuxError::EISDIR
            } else {
                LinuxError::ESPIPE
            }
        })
    }
}

/// Directory wrapper for `axfs::fops::Directory`.
pub struct Directory {
    inner: Location<RawMutex>,
    pub offset: Mutex<u64>,
    pub removed: AtomicBool,
}

impl Directory {
    pub fn new(inner: Location<RawMutex>) -> Self {
        Self {
            inner,
            offset: Mutex::new(0),
            removed: AtomicBool::new(false),
        }
    }

    /// Get the inner node of the directory.
    pub fn inner(&self) -> &Location<RawMutex> {
        &self.inner
    }
}

impl FileLike for Directory {
    fn read(&self, _buf: &mut [u8]) -> LinuxResult<usize> {
        Err(LinuxError::EBADF)
    }

    fn write(&self, _buf: &[u8]) -> LinuxResult<usize> {
        Err(LinuxError::EBADF)
    }

    fn stat(&self) -> LinuxResult<Kstat> {
        Ok(metadata_to_kstat(&self.inner.metadata()?))
    }

    fn into_any(self: Arc<Self>) -> Arc<dyn Any + Send + Sync> {
        self
    }

    fn poll(&self) -> LinuxResult<PollState> {
        Ok(PollState {
            readable: true,
            writable: false,
        })
    }

    fn from_fd(fd: c_int) -> LinuxResult<Arc<Self>> {
        get_file_like(fd)?
            .into_any()
            .downcast::<Self>()
            .map_err(|_| LinuxError::ENOTDIR)
    }
}
