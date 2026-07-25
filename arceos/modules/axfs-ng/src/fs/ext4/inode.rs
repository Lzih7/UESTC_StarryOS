use core::any::Any;

use alloc::{borrow::ToOwned, string::String, sync::Arc};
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
        let len = buf.len();
        // 记录大块写入（>16KB），用于排查 ext4 写入卡顿
        if len > 16384 {
            axlog::debug!("[ext4 write] ino={} offset={} len={}", self.ino, offset, len);
        }
        let t0 = axhal::time::wall_time_nanos();
        let result = self.fs
            .lock()
            .write_at(self.ino, buf, offset)
            .map_err(into_vfs_err);
        let elapsed = (axhal::time::wall_time_nanos() - t0) as f64 / 1_000_000_000.0;
        if elapsed > 0.5 || len > 1048576 {
            axlog::debug!("[ext4 write done] ino={} len={} elapsed={:.3}s", self.ino, len, elapsed);
        }
        result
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
        self.fs.lock().set_len(self.ino, len).map_err(into_vfs_err)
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
            let name = core::str::from_utf8(entry.name())
                .map_err(|_| VfsError::EINVAL)?
                .to_owned();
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
        let mut fs = self.fs.lock();
        let ino = fs
            .create(self.ino, name, inode_type, permission.bits() as _)
            .map_err(into_vfs_err)?;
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
        self.fs.lock().unlink(self.ino, name).map_err(into_vfs_err)
    }

    fn rename(&self, src_name: &str, dst_dir: &DirNode<M>, dst_name: &str) -> VfsResult<()> {
        let dst_dir: Arc<Self> = dst_dir.downcast().map_err(|_| VfsError::EINVAL)?;
        self.fs
            .lock()
            .rename(self.ino, src_name, dst_dir.ino, dst_name)
            .map_err(into_vfs_err)
    }
}
