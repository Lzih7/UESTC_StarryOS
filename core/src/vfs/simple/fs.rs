use core::{any::Any, time::Duration};

use alloc::{borrow::ToOwned, string::String, sync::Arc, vec, vec::Vec};
use axfs_ng_vfs::{
    DeviceId, DirEntry, DirEntrySink, DirNode, DirNodeOps, FileNode, FileNodeOps, Filesystem,
    FilesystemOps, Location, Metadata, MetadataUpdate, NodeOps, NodePermission, NodeType,
    Reference, StatFs, VfsError, VfsResult, WeakDirEntry, path::MAX_NAME_LEN,
};
use lock_api::{Mutex, RawMutex};
use slab::Slab;

use crate::vfs::simple::DirMaker;

pub fn dummy_stat_fs(fs_type: u32) -> StatFs {
    StatFs {
        fs_type,
        block_size: 512,
        blocks: 100,
        blocks_free: 100,
        blocks_available: 100,

        file_count: 0,
        free_file_count: 0,

        name_length: MAX_NAME_LEN as _,
        fragment_size: 0,
        mount_flags: 0,
    }
}

pub struct SimpleFs<M = axsync::RawMutex> {
    name: String,
    fs_type: u32,
    inodes: Mutex<M, Slab<()>>,
    root: Mutex<M, Option<DirEntry<M>>>,
}
impl<M: RawMutex + Send + Sync + 'static> SimpleFs<M> {
    pub fn new_with(
        name: String,
        fs_type: u32,
        root: impl FnOnce(Arc<Self>) -> DirMaker<M>,
    ) -> Filesystem<M> {
        let fs = Arc::new(Self {
            name,
            fs_type,
            inodes: Mutex::default(),
            root: Mutex::default(),
        });
        let root = root(fs.clone());
        fs.set_root(DirEntry::new_dir(
            |this| DirNode::new(root(this)),
            Reference::root(),
        ));
        Filesystem::new(fs)
    }

    pub fn set_root(&self, root: DirEntry<M>) {
        *self.root.lock() = Some(root);
    }
}
impl<M: RawMutex> SimpleFs<M> {
    pub fn alloc_inode(&self) -> u64 {
        self.inodes.lock().insert(()) as u64 + 1
    }
    pub fn release_inode(&self, ino: u64) {
        self.inodes.lock().remove(ino as usize - 1);
    }
}

impl<M: RawMutex + Send + Sync> FilesystemOps<M> for SimpleFs<M> {
    fn name(&self) -> &str {
        &self.name
    }

    fn root_dir(&self) -> DirEntry<M> {
        self.root.lock().clone().unwrap()
    }

    fn stat(&self) -> VfsResult<StatFs> {
        Ok(dummy_stat_fs(self.fs_type))
    }
}

pub struct BindFs<M: RawMutex> {
    root: Mutex<M, Option<DirEntry<M>>>,
    source: Location<M>,
}

impl<M: RawMutex + Send + Sync + 'static> BindFs<M> {
    fn new(source: Location<M>) -> Filesystem<M> {
        let fs = Arc::new(Self {
            root: Mutex::default(),
            source: source.clone(),
        });
        let root = wrap_bind_location(fs.clone(), source, Reference::root());
        *fs.root.lock() = Some(root);
        Filesystem::new(fs)
    }
}

impl<M: RawMutex + Send + Sync + 'static> FilesystemOps<M> for BindFs<M> {
    fn name(&self) -> &str {
        "bind"
    }

    fn root_dir(&self) -> DirEntry<M> {
        self.root.lock().clone().unwrap()
    }

    fn stat(&self) -> VfsResult<StatFs> {
        self.source.filesystem().stat()
    }
}

/// 创建一个转发到现有目录树的 bind 视图文件系统。
pub fn new_bindfs<M: RawMutex + Send + Sync + 'static>(source: Location<M>) -> Filesystem<M> {
    // 中文注释：bind mount 需要保留源目录树的实时视图，不能像普通 mount 一样
    // 重新造一个空文件系统，所以这里包装出一个“转发”文件系统。
    BindFs::new(source)
}

fn wrap_bind_location<M: RawMutex + Send + Sync + 'static>(
    fs: Arc<BindFs<M>>,
    source: Location<M>,
    reference: Reference<M>,
) -> DirEntry<M> {
    if source.is_dir() {
        DirEntry::new_dir(
            |this| DirNode::new(BindDir::new(fs.clone(), source.clone(), this)),
            reference,
        )
    } else {
        let node_type = source.node_type();
        DirEntry::new_file(
            FileNode::new(BindFile::new(fs, source)),
            node_type,
            reference,
        )
    }
}

struct BindDir<M: RawMutex> {
    fs: Arc<BindFs<M>>,
    source: Location<M>,
    this: WeakDirEntry<M>,
}

impl<M: RawMutex + Send + Sync + 'static> BindDir<M> {
    fn new(fs: Arc<BindFs<M>>, source: Location<M>, this: WeakDirEntry<M>) -> Arc<Self> {
        Arc::new(Self { fs, source, this })
    }

    fn lookup_source_child(&self, name: &str) -> VfsResult<Location<M>> {
        // 中文注释：bind 视图查子节点时，需要看到 source 侧“当前可见”的子 mount root。
        // 例如 `parent2/child2` bind 自 `parent1/child1` 后，后续若 source 侧出现
        // 新的 `parent1/child1/c` 挂载，`parent2/child2/c` 也应切到这个子挂载。
        // 这里使用 `lookup_no_follow()`，让 VFS 在查到子节点后继续执行
        // `resolve_mountpoint()`，命中 source 侧已经生效的 child mount。
        self.source.lookup_no_follow(name)
    }

    fn wrap_child(&self, name: &str, source: Location<M>) -> DirEntry<M> {
        wrap_bind_location(
            self.fs.clone(),
            source,
            Reference::new(self.this.upgrade(), name.to_owned()),
        )
    }
}

impl<M: RawMutex + Send + Sync + 'static> NodeOps<M> for BindDir<M> {
    fn inode(&self) -> u64 {
        self.source.inode()
    }

    fn metadata(&self) -> VfsResult<Metadata> {
        self.source.entry().metadata()
    }

    fn update_metadata(&self, update: MetadataUpdate) -> VfsResult<()> {
        self.source.update_metadata(update)
    }

    fn filesystem(&self) -> &dyn FilesystemOps<M> {
        self.fs.as_ref()
    }

    fn sync(&self, data_only: bool) -> VfsResult<()> {
        self.source.sync(data_only)
    }

    fn into_any(self: Arc<Self>) -> Arc<dyn Any + Send + Sync> {
        self
    }
}

impl<M: RawMutex + Send + Sync + 'static> DirNodeOps<M> for BindDir<M> {
    fn read_dir(&self, offset: u64, sink: &mut dyn DirEntrySink) -> VfsResult<usize> {
        let mut count = 0;
        let this_entry = self.this.upgrade().unwrap();
        let parent_meta = this_entry
            .parent()
            .map_or_else(|| this_entry.metadata(), |parent| parent.metadata())?;

        let dot_meta = this_entry.metadata()?;
        let mut entries: Vec<(String, u64, NodeType)> = vec![
            (".".to_owned(), dot_meta.inode, dot_meta.node_type),
            ("..".to_owned(), parent_meta.inode, parent_meta.node_type),
        ];
        self.source
            .read_dir(0, &mut |name: &str, ino, node_type, _off| {
                if name != "." && name != ".." {
                    entries.push((name.to_owned(), ino, node_type));
                }
                true
            })?;

        for (idx, (name, ino, node_type)) in entries.into_iter().enumerate().skip(offset as usize) {
            if !sink.accept(&name, ino, node_type, idx as u64 + 1) {
                break;
            }
            count += 1;
        }
        Ok(count)
    }

    fn lookup(&self, name: &str) -> VfsResult<DirEntry<M>> {
        let child = self.lookup_source_child(name)?;
        Ok(self.wrap_child(name, child))
    }

    fn create(
        &self,
        name: &str,
        node_type: NodeType,
        permission: NodePermission,
    ) -> VfsResult<DirEntry<M>> {
        let child = self.source.create(name, node_type, permission)?;
        Ok(self.wrap_child(name, child))
    }

    fn link(&self, name: &str, node: &DirEntry<M>) -> VfsResult<DirEntry<M>> {
        if let Ok(dir) = node.downcast::<BindDir<M>>() {
            let child = self.source.link(name, &dir.source)?;
            return Ok(self.wrap_child(name, child));
        }
        if let Ok(file) = node.downcast::<BindFile<M>>() {
            let child = self.source.link(name, &file.source)?;
            return Ok(self.wrap_child(name, child));
        }
        Err(VfsError::EXDEV)
    }

    fn unlink(&self, name: &str) -> VfsResult<()> {
        let child = self.lookup_source_child(name)?;
        self.source.unlink(name, child.is_dir())
    }

    fn rename(&self, src_name: &str, dst_dir: &DirNode<M>, dst_name: &str) -> VfsResult<()> {
        // 中文注释：从非 bind 视图 rename 到 bind 视图（或反之）会跨文件系统，
        // Linux 在这种情况下返回 `EXDEV`；`downcast` 失败时直接映射过去。
        let dst_dir = dst_dir
            .downcast::<BindDir<M>>()
            .map_err(|_| VfsError::EXDEV)?;
        self.source.rename(src_name, &dst_dir.source, dst_name)
    }
}

struct BindFile<M: RawMutex> {
    fs: Arc<BindFs<M>>,
    source: Location<M>,
}

impl<M: RawMutex + Send + Sync + 'static> BindFile<M> {
    fn new(fs: Arc<BindFs<M>>, source: Location<M>) -> Arc<Self> {
        Arc::new(Self { fs, source })
    }
}

impl<M: RawMutex + Send + Sync + 'static> NodeOps<M> for BindFile<M> {
    fn inode(&self) -> u64 {
        self.source.inode()
    }

    fn metadata(&self) -> VfsResult<Metadata> {
        self.source.entry().metadata()
    }

    fn update_metadata(&self, update: MetadataUpdate) -> VfsResult<()> {
        self.source.update_metadata(update)
    }

    fn filesystem(&self) -> &dyn FilesystemOps<M> {
        self.fs.as_ref()
    }

    fn sync(&self, data_only: bool) -> VfsResult<()> {
        self.source.sync(data_only)
    }

    fn into_any(self: Arc<Self>) -> Arc<dyn Any + Send + Sync> {
        self
    }
}

impl<M: RawMutex + Send + Sync + 'static> FileNodeOps<M> for BindFile<M> {
    fn read_at(&self, buf: &mut [u8], offset: u64) -> VfsResult<usize> {
        self.source.entry().as_file()?.read_at(buf, offset)
    }

    fn write_at(&self, buf: &[u8], offset: u64) -> VfsResult<usize> {
        self.source.entry().as_file()?.write_at(buf, offset)
    }

    fn append(&self, buf: &[u8]) -> VfsResult<(usize, u64)> {
        self.source.entry().as_file()?.append(buf)
    }

    fn set_len(&self, len: u64) -> VfsResult<()> {
        self.source.entry().as_file()?.set_len(len)
    }

    fn set_symlink(&self, target: &str) -> VfsResult<()> {
        self.source.entry().as_file()?.set_symlink(target)
    }
}

pub struct SimpleFsNode<M: RawMutex> {
    fs: Arc<SimpleFs<M>>,
    ino: u64,
    pub(crate) metadata: Mutex<M, Metadata>,
}
impl<M: RawMutex + Send + Sync + 'static> SimpleFsNode<M> {
    pub fn new(fs: Arc<SimpleFs<M>>, node_type: NodeType, mode: NodePermission) -> Self {
        let ino = fs.alloc_inode();
        let metadata = Metadata {
            device: 0,
            inode: ino,
            nlink: 1,
            mode,
            node_type,
            uid: 0,
            gid: 0,
            size: 0,
            // 中文注释：simple fs 也要给出非 0 的 st_blksize，
            // 否则依赖块大小探测的用户态程序会误判文件系统能力。
            block_size: 4096,
            blocks: 0,
            rdev: DeviceId::default(),
            atime: Duration::default(),
            mtime: Duration::default(),
            ctime: Duration::default(),
        };
        Self {
            fs,
            ino,
            metadata: Mutex::new(metadata),
        }
    }
}

impl<M: RawMutex> Drop for SimpleFsNode<M> {
    fn drop(&mut self) {
        self.fs.release_inode(self.ino);
    }
}

impl<M: RawMutex + Send + Sync + 'static> NodeOps<M> for SimpleFsNode<M> {
    fn inode(&self) -> u64 {
        self.ino
    }

    fn metadata(&self) -> VfsResult<Metadata> {
        let mut metadata = self.metadata.lock().clone();
        metadata.size = self.len()?;
        Ok(metadata)
    }

    fn len(&self) -> VfsResult<u64> {
        Ok(0)
    }

    fn update_metadata(&self, update: MetadataUpdate) -> VfsResult<()> {
        let mut metadata = self.metadata.lock();
        if let Some(mode) = update.mode {
            metadata.mode = mode;
        }
        if let Some((uid, gid)) = update.owner {
            metadata.uid = uid;
            metadata.gid = gid;
        }
        if let Some(atime) = update.atime {
            metadata.atime = atime;
        }
        if let Some(mtime) = update.mtime {
            metadata.mtime = mtime;
        }
        Ok(())
    }

    fn filesystem(&self) -> &dyn FilesystemOps<M> {
        self.fs.as_ref()
    }

    fn sync(&self, _data_only: bool) -> VfsResult<()> {
        Ok(())
    }

    fn into_any(self: Arc<Self>) -> Arc<dyn Any + Send + Sync> {
        self
    }
}
