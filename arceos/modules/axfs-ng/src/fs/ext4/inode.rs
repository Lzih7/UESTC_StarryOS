use core::any::Any;

use alloc::{borrow::ToOwned, format, string::String, sync::Arc};
use axfs_ng_vfs::{
    DeviceId, DirEntry, DirEntrySink, DirNode, DirNodeOps, FileNode, FileNodeOps, FilesystemOps,
    Metadata, MetadataUpdate, NodeOps, NodePermission, NodeType, Reference, VfsError, VfsResult,
    WeakDirEntry,
};
use lock_api::RawMutex;
use lwext4_rust::{FileAttr, InodeType};

use super::{
    Ext4Filesystem,
    util::{LwExt4Filesystem, into_vfs_err, into_vfs_type},
};

const DEFAULT_WRITE_LOCK_CHUNK: usize = 512 * 1024;

pub struct Inode<M> {
    fs: Arc<Ext4Filesystem<M>>,
    ino: u32,
    this: Option<WeakDirEntry<M>>,
}
impl<M: RawMutex + Send + Sync + 'static> Inode<M> {
    pub(crate) fn new(
        fs: Arc<Ext4Filesystem<M>>,
        ino: u32,
        this: Option<WeakDirEntry<M>>,
    ) -> Arc<Self> {
        Arc::new(Self { fs, ino, this })
    }

    fn create_entry(
        &self,
        entry: &lwext4_rust::DirEntry,
        name: impl Into<String>,
        fs: &mut LwExt4Filesystem,
    ) -> DirEntry<M> {
        let reference = Reference::new(
            self.this.as_ref().and_then(WeakDirEntry::upgrade),
            name.into(),
        );
        let mut node_type = entry.inode_type();
        if node_type == InodeType::Unknown {
            let mut attr = lwext4_rust::FileAttr::default();
            if fs.get_attr(entry.ino(), &mut attr).is_ok() {
                node_type = attr.node_type;
            }
        }
        if node_type == InodeType::Directory {
            DirEntry::new_dir(
                |this| DirNode::new(Inode::new(self.fs.clone(), entry.ino(), Some(this))),
                reference,
            )
        } else {
            DirEntry::new_file(
                FileNode::new(Inode::new(self.fs.clone(), entry.ino(), None)),
                into_vfs_type(node_type),
                reference,
            )
        }
    }

    fn lookup_locked(&self, fs: &mut LwExt4Filesystem, name: &str) -> VfsResult<DirEntry<M>> {
        match fs.lookup(self.ino, name) {
            Ok(mut result) => {
                let entry = result.entry();
                Ok(self.create_entry(&entry, name, fs))
            }
            Err(e) => Err(into_vfs_err(e))
        }
    }

    fn log_lock_slow(&self, op: &str, wait_ns: u64, hold_ns: u64, detail: &str) {
        let wait_ms = wait_ns as f64 / 1_000_000.0;
        let hold_ms = hold_ns as f64 / 1_000_000.0;
        if wait_ms >= 300.0 || hold_ms >= 300.0 {
            axlog::warn!(
                "[EXT4_LOCK_SLOW] op={} ino={} wait_ms={:.3} hold_ms={:.3} {}",
                op,
                self.ino,
                wait_ms,
                hold_ms,
                detail,
            );
        }
    }

    fn write_at_with_chunk_size(&self, buf: &[u8], offset: u64, chunk_size: usize) -> VfsResult<usize> {
        let len = buf.len();
        if len == 0 {
            return Ok(0);
        }

        let chunk_size = chunk_size.max(1);
        let mut written = 0usize;
        let mut total_wait_ns = 0u64;
        let mut total_hold_ns = 0u64;
        let mut max_hold_ns = 0u64;
        let mut chunks = 0usize;

        while written < len {
            let end = (written + chunk_size).min(len);
            let wait_start = axhal::time::wall_time_nanos();
            let mut fs = self.fs.lock();
            let locked_at = axhal::time::wall_time_nanos();
            let chunk_result = fs
                .write_at(self.ino, &buf[written..end], offset + written as u64)
                .map_err(into_vfs_err);
            let done_at = axhal::time::wall_time_nanos();
            let wait_ns = locked_at - wait_start;
            let hold_ns = done_at - locked_at;
            total_wait_ns += wait_ns;
            total_hold_ns += hold_ns;
            max_hold_ns = max_hold_ns.max(hold_ns);
            chunks += 1;

            match chunk_result {
                Ok(0) => break,
                Ok(n) => written += n,
                Err(err) => {
                    self.log_lock_slow(
                        "write_at",
                        total_wait_ns,
                        max_hold_ns,
                        &format!(
                            "offset={:#x} len={} chunk_size={} chunks={} written={} total_hold_ms={:.3} partial_err=true",
                            offset,
                            len,
                            chunk_size,
                            chunks,
                            written,
                            total_hold_ns as f64 / 1_000_000.0
                        ),
                    );
                    return Err(err);
                }
            }
        }

        self.log_lock_slow(
            "write_at",
            total_wait_ns,
            max_hold_ns,
            &format!(
                "offset={:#x} len={} chunk_size={} chunks={} total_hold_ms={:.3}",
                offset,
                len,
                chunk_size,
                chunks,
                total_hold_ns as f64 / 1_000_000.0
            ),
        );
        Ok(written)
    }

    pub fn write_at_bulk(&self, buf: &[u8], offset: u64, chunk_size: usize) -> VfsResult<usize> {
        self.write_at_with_chunk_size(buf, offset, chunk_size)
    }
}

impl<M: RawMutex + Send + Sync + 'static> NodeOps<M> for Inode<M> {
    fn inode(&self) -> u64 {
        self.ino as _
    }

    fn metadata(&self) -> VfsResult<Metadata> {
        let mut attr = FileAttr::default();
        self.fs
            .lock()
            .get_attr(self.ino, &mut attr)
            .map_err(into_vfs_err)?;
        Ok(Metadata {
            inode: self.ino as _,
            device: attr.device,
            nlink: attr.nlink,
            mode: NodePermission::from_bits_truncate(attr.mode as u16),
            node_type: into_vfs_type(attr.node_type),
            uid: attr.uid,
            gid: attr.gid,
            size: attr.size,
            block_size: attr.block_size,
            blocks: attr.blocks,
            rdev: DeviceId::default(),
            atime: attr.atime,
            mtime: attr.mtime,
            ctime: attr.ctime,
        })
    }

    fn update_metadata(&self, update: MetadataUpdate) -> VfsResult<()> {
        let mut fs = self.fs.lock();
        fs.with_inode_ref(self.ino, |inode| {
            if let Some(mode) = update.mode {
                inode.set_mode((inode.mode() & !0xfff) | (mode.bits() as u32));
            }
            if let Some((uid, gid)) = update.owner {
                inode.set_owner(uid as _, gid as _);
            }
            if let Some(atime) = update.atime {
                inode.set_atime(&atime);
            }
            if let Some(mtime) = update.mtime {
                inode.set_mtime(&mtime);
            }
            Ok(())
        })
        .map_err(into_vfs_err)?;
        Ok(())
    }

    fn len(&self) -> VfsResult<u64> {
        self.fs
            .lock()
            .with_inode_ref(self.ino, |inode| Ok(inode.size()))
            .map_err(into_vfs_err)
    }

    fn filesystem(&self) -> &dyn FilesystemOps<M> {
        &*self.fs
    }

    fn sync(&self, _data_only: bool) -> VfsResult<()> {
        // ext4 cache 是 fs 级的，刷一次即把整个 rootfs 的脏数据落盘。
        axlog::debug!("[ext4 sync] ino={}", self.ino);
        let t0 = axhal::time::wall_time_nanos();
        let result = self.fs.sync();
        let elapsed = (axhal::time::wall_time_nanos() - t0) as f64 / 1_000_000_000.0;
        axlog::debug!("[ext4 sync done] ino={} elapsed={:.3}s", self.ino, elapsed);
        result
    }

    fn into_any(self: Arc<Self>) -> Arc<dyn Any + Send + Sync> {
        self
    }
}

impl<M: RawMutex + Send + Sync + 'static> FileNodeOps<M> for Inode<M> {
    fn read_at(&self, buf: &mut [u8], offset: u64) -> VfsResult<usize> {
        self.fs
            .lock()
            .read_at(self.ino, buf, offset)
            .map_err(into_vfs_err)
    }

    fn write_at(&self, buf: &[u8], offset: u64) -> VfsResult<usize> {
        // Keep each ext4 global-lock hold bounded so one multi-megabyte output
        // file does not serialize all cargo jobs for several seconds.
        self.write_at_with_chunk_size(buf, offset, DEFAULT_WRITE_LOCK_CHUNK)
    }

    fn append(&self, buf: &[u8]) -> VfsResult<(usize, u64)> {
        let mut fs = self.fs.lock();
        let length = fs
            .with_inode_ref(self.ino, |inode| Ok(inode.size()))
            .map_err(into_vfs_err)?;
        let written = fs.write_at(self.ino, buf, length).map_err(into_vfs_err)?;
        Ok((written, length + written as u64))
    }

    fn set_len(&self, len: u64) -> VfsResult<()> {
        let wait_start = axhal::time::wall_time_nanos();
        let mut fs = self.fs.lock();
        let locked_at = axhal::time::wall_time_nanos();
        let result = fs.set_len(self.ino, len).map_err(into_vfs_err);
        let done_at = axhal::time::wall_time_nanos();
        self.log_lock_slow(
            "set_len",
            locked_at - wait_start,
            done_at - locked_at,
            &format!("len={}", len),
        );
        result
    }

    fn set_symlink(&self, target: &str) -> VfsResult<()> {
        self.fs
            .lock()
            .set_symlink(self.ino, target.as_bytes())
            .map_err(into_vfs_err)
    }
}
impl<M: RawMutex + Send + Sync + 'static> DirNodeOps<M> for Inode<M> {
    fn read_dir(&self, offset: u64, sink: &mut dyn DirEntrySink) -> VfsResult<usize> {
        let mut fs = self.fs.lock();
        let mut reader = fs.read_dir(self.ino, offset).map_err(into_vfs_err)?;
        let mut count = 0;
        const MAX_DIR_ENTRIES: usize = 100000;
        while let Some(entry) = reader.current() {
            let raw_name = entry.name();
            let name = match core::str::from_utf8(raw_name) {
                Ok(s) => s.to_owned(),
                Err(_) => {
                    log::warn!("ext4 read_dir: non-UTF8 name ino={} len={}", entry.ino(), raw_name.len());
                    reader.step().map_err(into_vfs_err)?;
                    continue;
                }
            };
            let ino = entry.ino() as u64;
            let node_type = into_vfs_type(entry.inode_type());
            reader.step().map_err(into_vfs_err)?;
            if !sink.accept(&name, ino, node_type, reader.offset()) {
                break;
            }
            count += 1;
            if count >= MAX_DIR_ENTRIES {
                log::warn!("ext4 read_dir: exceeded {} entries, breaking to avoid infinite loop", MAX_DIR_ENTRIES);
                break;
            }
        }
        Ok(count)
    }

    fn lookup(&self, name: &str) -> VfsResult<DirEntry<M>> {
        let mut fs = self.fs.lock();
        self.lookup_locked(&mut fs, name)
    }

    fn create(
        &self,
        name: &str,
        node_type: NodeType,
        permission: NodePermission,
    ) -> VfsResult<DirEntry<M>> {
        let inode_type = match node_type {
            NodeType::Fifo => InodeType::Fifo,
            NodeType::CharacterDevice => InodeType::CharacterDevice,
            NodeType::Directory => InodeType::Directory,
            NodeType::BlockDevice => InodeType::BlockDevice,
            NodeType::RegularFile => InodeType::RegularFile,
            NodeType::Symlink => InodeType::Symlink,
            NodeType::Socket => InodeType::Socket,
            NodeType::Unknown => {
                return Err(VfsError::EINVAL);
            }
        };
        let wait_start = axhal::time::wall_time_nanos();
        let mut fs = self.fs.lock();
        let locked_at = axhal::time::wall_time_nanos();
        let ino = fs
            .create(self.ino, name, inode_type, permission.bits() as _)
            .map_err(into_vfs_err)?;
        let done_at = axhal::time::wall_time_nanos();
        self.log_lock_slow(
            "create",
            locked_at - wait_start,
            done_at - locked_at,
            &format!("name={} type={:?}", name, node_type),
        );
        let reference = Reference::new(
            self.this.as_ref().and_then(WeakDirEntry::upgrade),
            name.to_owned(),
        );
        Ok(if node_type == NodeType::Directory {
            DirEntry::new_dir(
                |this| DirNode::new(Inode::new(self.fs.clone(), ino, Some(this))),
                reference,
            )
        } else {
            DirEntry::new_file(
                FileNode::new(Inode::new(self.fs.clone(), ino, None)),
                node_type,
                reference,
            )
        })
    }

    fn link(&self, name: &str, node: &DirEntry<M>) -> VfsResult<DirEntry<M>> {
        let mut fs = self.fs.lock();
        fs.link(self.ino, name, node.inode() as _)
            .map_err(into_vfs_err)?;
        self.lookup_locked(&mut fs, name)
    }

    fn unlink(&self, name: &str) -> VfsResult<()> {
        let wait_start = axhal::time::wall_time_nanos();
        let mut fs = self.fs.lock();
        let locked_at = axhal::time::wall_time_nanos();
        let result = fs.unlink(self.ino, name).map_err(into_vfs_err);
        let done_at = axhal::time::wall_time_nanos();
        self.log_lock_slow(
            "unlink",
            locked_at - wait_start,
            done_at - locked_at,
            &format!("name={}", name),
        );
        result
    }

    fn rename(&self, src_name: &str, dst_dir: &DirNode<M>, dst_name: &str) -> VfsResult<()> {
        let dst_dir: Arc<Self> = dst_dir.downcast().map_err(|_| VfsError::EINVAL)?;
        let wait_start = axhal::time::wall_time_nanos();
        let mut fs = self.fs.lock();
        let locked_at = axhal::time::wall_time_nanos();
        let result = fs
            .rename(self.ino, src_name, dst_dir.ino, dst_name)
            .map_err(into_vfs_err);
        let done_at = axhal::time::wall_time_nanos();
        self.log_lock_slow(
            "rename",
            locked_at - wait_start,
            done_at - locked_at,
            &format!("src={} dst_ino={} dst={}", src_name, dst_dir.ino, dst_name),
        );
        result
    }
}
