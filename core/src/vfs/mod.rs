//! Virtual filesystems

use core::fmt::Write;
use core::sync::atomic::{AtomicU64, Ordering};

use alloc::{borrow::ToOwned, collections::BTreeMap, format, string::String, vec::Vec};
/// Special devices
pub mod dev;
mod etc;
mod proc;
mod simple;
mod tmp;

use axerrno::{LinuxError, LinuxResult};
use axfs_ng::FS_CONTEXT;
use axfs_ng_vfs::{Filesystem, Location, NodePermission};
use axsync::RawMutex;
use spin::RwLock;

pub use proc::{
    append_proc_sysvipc_shm_snapshot_line, proc_shmctl_shmall, proc_shmctl_shmmax,
    proc_shmctl_shmmni, remove_proc_sysvipc_shm_snapshot_shmid, update_proc_sysvipc_shm_snapshot,
};
pub use simple::{Device, DeviceOps, new_bindfs};
pub use tmp::{MemoryFs, reclaim_all_tmpfs};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MountPropagation {
    Private,
    Shared,
    Slave,
    Unbindable,
}

#[derive(Clone)]
pub struct ProcMountRecord {
    pub source: String,
    pub target: String,
    pub fs_type: String,
    pub options: String,
    pub propagation: MountPropagation,
    pub peer_group: Option<u64>,
    pub mount_root: Option<Location<RawMutex>>,
}

struct ProcMountTable {
    // 中文注释：这里不用 `Vec::remove()` 直接挪动元素，而是保留稳定槽位。
    // 这样 target/peer_group 索引里只需要记住槽位号，不会因为一次 `umount`
    // 触发整张表后半段下标全部失效。
    records: Vec<Option<ProcMountRecord>>,
    // 中文注释：同一路径上可能会叠多层 mount，所以 value 仍然是一个按插入顺序
    // 递增的槽位列表；“最新记录”直接取最后一个即可。
    target_index: BTreeMap<String, Vec<usize>>,
    peer_group_index: BTreeMap<u64, Vec<usize>>,
    peer_group_target_index: BTreeMap<u64, BTreeMap<String, Vec<usize>>>,
    // 中文注释：`/proc/mounts` 是高频读取热点，这里缓存快照并在挂载表变更后
    // 标记 dirty，避免无变更时每次读取都全表重拼字符串。
    proc_mounts_cache: String,
    proc_mounts_dirty: bool,
    // 中文注释：records 里可能累积大量 None 墓碑（umount 后遗留），
    // 遍历全表效率会越来越差。这里单独维护一份活跃槽位列表，
    // `proc_mounts_snapshot` 只看活跃记录，不扫墓碑。
    active_slots: Vec<usize>,
}

impl ProcMountTable {
    const fn new() -> Self {
        Self {
            records: Vec::new(),
            target_index: BTreeMap::new(),
            peer_group_index: BTreeMap::new(),
            peer_group_target_index: BTreeMap::new(),
            proc_mounts_cache: String::new(),
            proc_mounts_dirty: true,
            active_slots: Vec::new(),
        }
    }

    fn latest_slot_for_target(&self, target: &str) -> Option<usize> {
        self.target_index.get(target)?.last().copied()
    }

    fn get(&self, index: usize) -> Option<&ProcMountRecord> {
        self.records.get(index)?.as_ref()
    }

    fn get_mut(&mut self, index: usize) -> Option<&mut ProcMountRecord> {
        self.records.get_mut(index)?.as_mut()
    }

    fn mark_proc_mounts_dirty(&mut self) {
        self.proc_mounts_dirty = true;
    }

    fn push(&mut self, record: ProcMountRecord) {
        let index = self.records.len();
        self.target_index
            .entry(record.target.clone())
            .or_default()
            .push(index);
        if record.propagation == MountPropagation::Shared
            && let Some(peer_group) = record.peer_group
        {
            self.attach_peer_group_index(peer_group, record.target.as_str(), index);
        }
        self.records.push(Some(record));
        self.active_slots.push(index);
        self.mark_proc_mounts_dirty();
    }

    fn remove_index_entry(entries: &mut Vec<usize>, index: usize) -> bool {
        if let Some(pos) = entries.iter().rposition(|&it| it == index) {
            entries.remove(pos);
            return true;
        }
        false
    }

    fn detach_target_index(&mut self, target: &str, index: usize) {
        let mut remove_key = false;
        if let Some(entries) = self.target_index.get_mut(target) {
            Self::remove_index_entry(entries, index);
            remove_key = entries.is_empty();
        }
        if remove_key {
            self.target_index.remove(target);
        }
    }

    fn attach_target_index(&mut self, target: &str, index: usize) {
        self.target_index
            .entry(target.into())
            .or_default()
            .push(index);
    }

    fn detach_peer_group_index(&mut self, peer_group: u64, index: usize) {
        let mut remove_key = false;
        if let Some(entries) = self.peer_group_index.get_mut(&peer_group) {
            Self::remove_index_entry(entries, index);
            remove_key = entries.is_empty();
        }
        if remove_key {
            self.peer_group_index.remove(&peer_group);
        }
    }

    fn attach_peer_group_index(&mut self, peer_group: u64, target: &str, index: usize) {
        self.peer_group_index
            .entry(peer_group)
            .or_default()
            .push(index);
        self.attach_peer_group_target_index(peer_group, target, index);
    }

    fn attach_peer_group_target_index(&mut self, peer_group: u64, target: &str, index: usize) {
        self.peer_group_target_index
            .entry(peer_group)
            .or_default()
            .entry(target.into())
            .or_default()
            .push(index);
    }

    fn detach_peer_group_target_index(&mut self, peer_group: u64, target: &str, index: usize) {
        let mut remove_target = false;
        let mut remove_group = false;
        if let Some(targets) = self.peer_group_target_index.get_mut(&peer_group) {
            if let Some(entries) = targets.get_mut(target) {
                Self::remove_index_entry(entries, index);
                remove_target = entries.is_empty();
            }
            if remove_target {
                targets.remove(target);
            }
            remove_group = targets.is_empty();
        }
        if remove_group {
            self.peer_group_target_index.remove(&peer_group);
        }
    }

    fn peer_group_of(record: &ProcMountRecord) -> Option<u64> {
        (record.propagation == MountPropagation::Shared)
            .then_some(record.peer_group)
            .flatten()
    }

    fn remove_latest(&mut self, target: &str) {
        let Some(index) = self.latest_slot_for_target(target) else {
            return;
        };
        let Some(record) = self.records[index].take() else {
            return;
        };
        self.detach_target_index(target, index);
        if let Some(peer_group) = Self::peer_group_of(&record) {
            self.detach_peer_group_index(peer_group, index);
            self.detach_peer_group_target_index(peer_group, target, index);
        }
        // 中文注释：从活跃槽位列表中移除此记录的下标，避免快照遍历时扫到墓碑。
        if let Some(pos) = self.active_slots.iter().position(|&s| s == index) {
            self.active_slots.remove(pos);
        }
        self.mark_proc_mounts_dirty();
    }

    fn update_latest_options(&mut self, target: &str, options: &str) {
        let Some(index) = self.latest_slot_for_target(target) else {
            return;
        };
        let old_shared_group = self.get(index).and_then(Self::peer_group_of);
        let new_propagation = propagation_from_options(options);
        let new_peer_group = if new_propagation == MountPropagation::Shared {
            self.get(index)
                .and_then(|record| record.peer_group)
                .or_else(|| Some(next_peer_group()))
        } else {
            None
        };
        let Some(record) = self.get_mut(index) else {
            return;
        };
        record.options = options.into();
        record.propagation = new_propagation;
        record.peer_group = new_peer_group;
        let new_shared_group = self.get(index).and_then(Self::peer_group_of);
        if old_shared_group != new_shared_group {
            if let Some(peer_group) = old_shared_group {
                self.detach_peer_group_index(peer_group, index);
                self.detach_peer_group_target_index(peer_group, target, index);
            }
            if let Some(peer_group) = new_shared_group {
                self.attach_peer_group_index(peer_group, target, index);
            }
        }
        self.mark_proc_mounts_dirty();
    }

    fn move_subtree(&mut self, old_target: &str, new_target: &str) {
        if let Some(&index) = self
            .target_index
            .get(old_target)
            .filter(|entries| entries.len() == 1 && !self.has_descendant_targets(old_target))
            .and_then(|entries| entries.first())
        {
            let shared_group = self.get(index).and_then(Self::peer_group_of);
            self.detach_target_index(old_target, index);
            if let Some(peer_group) = shared_group {
                self.detach_peer_group_target_index(peer_group, old_target, index);
            }
            if let Some(record) = self.get_mut(index) {
                record.target = new_target.to_owned();
            }
            self.attach_target_index(new_target, index);
            if let Some(peer_group) = shared_group {
                self.attach_peer_group_target_index(peer_group, new_target, index);
            }
            self.mark_proc_mounts_dirty();
            return;
        }
        let mut updates = Vec::new();
        for (index, old_path) in self.subtree_slots(old_target) {
            let new_path = if old_path == old_target {
                Some(new_target.to_owned())
            } else {
                old_path
                    .strip_prefix(old_target)
                    .map(|suffix| format!("{new_target}/{suffix}"))
            };
            if let Some(new_path) = new_path {
                updates.push((index, old_path, new_path));
            }
        }
        if updates.is_empty() {
            return;
        }
        for (index, old_path, new_path) in updates {
            let shared_group = self.get(index).and_then(Self::peer_group_of);
            self.detach_target_index(old_path.as_str(), index);
            if let Some(peer_group) = shared_group {
                self.detach_peer_group_target_index(peer_group, old_path.as_str(), index);
            }
            if let Some(record) = self.get_mut(index) {
                record.target = new_path.clone();
            }
            self.attach_target_index(new_path.as_str(), index);
            if let Some(peer_group) = shared_group {
                self.attach_peer_group_target_index(peer_group, new_path.as_str(), index);
            }
        }
        self.mark_proc_mounts_dirty();
    }

    fn has_descendant_targets(&self, root_target: &str) -> bool {
        if root_target == "/" {
            return self
                .records
                .iter()
                .filter(|record| record.is_some())
                .count()
                > 1;
        }
        let root_prefix = if root_target.ends_with('/') {
            root_target.to_owned()
        } else {
            format!("{root_target}/")
        };
        let mut iter = self.target_index.range(root_target.to_owned()..);
        while let Some((target, _)) = iter.next() {
            if target == root_target {
                continue;
            }
            return target.starts_with(&root_prefix);
        }
        false
    }

    fn subtree_slots(&self, root_target: &str) -> Vec<(usize, String)> {
        if root_target == "/" {
            return self
                .records
                .iter()
                .enumerate()
                .filter_map(|(index, record)| Some((index, record.as_ref()?.target.clone())))
                .collect();
        }
        let root_prefix = if root_target.ends_with('/') {
            root_target.to_owned()
        } else {
            format!("{root_target}/")
        };
        let mut slots = Vec::new();
        for (target, indices) in self.target_index.range(root_target.to_owned()..) {
            if target != root_target && !target.starts_with(&root_prefix) {
                break;
            }
            slots.extend(indices.iter().copied().map(|index| (index, target.clone())));
        }
        slots
    }

    fn subtree_records(&self, root_target: &str) -> Vec<ProcMountRecord> {
        let mut records = Vec::new();
        for (slot, _) in self.subtree_slots(root_target) {
            if let Some(record) = self.get(slot) {
                records.push(record.clone());
            }
        }
        records.sort_by_key(|record| record.target.len());
        records
    }

    fn covering_record(&self, path: &str) -> Option<ProcMountRecord> {
        let mut current = Some(path);
        while let Some(candidate) = current {
            if let Some(index) = self.latest_slot_for_target(candidate) {
                return self.get(index).cloned();
            }
            current = match candidate.rsplit_once('/') {
                Some(("", _)) | None => {
                    if candidate == "/" {
                        None
                    } else {
                        Some("/")
                    }
                }
                Some((parent, _)) if parent.is_empty() => Some("/"),
                Some((parent, _)) => Some(parent),
            };
        }
        None
    }

    fn peer_records(&self, peer_group: u64) -> Vec<ProcMountRecord> {
        self.peer_group_index
            .get(&peer_group)
            .into_iter()
            .flat_map(|slots| slots.iter())
            .filter_map(|&slot| self.get(slot).cloned())
            .collect()
    }

    fn latest_peer_targets(&self, peer_group: u64) -> Vec<String> {
        let Some(targets) = self.peer_group_target_index.get(&peer_group) else {
            return Vec::new();
        };
        let mut results = Vec::with_capacity(targets.len());
        // 中文注释：这里直接从 `peer_group + target` 二级索引命中每个 target 的
        // 最新槽位，避免 shared umount / propagate 每次都反复扫整组历史记录。
        for (target, slots) in targets {
            if slots.last().is_some() {
                results.push(target.clone());
            }
        }
        results
    }

    fn latest_peer_targets_by_source(&self, peer_group: u64, source: &str) -> Vec<String> {
        let Some(targets) = self.peer_group_target_index.get(&peer_group) else {
            return Vec::new();
        };
        let mut results = Vec::new();
        for (target, slots) in targets {
            let Some(&slot) = slots.last() else {
                continue;
            };
            let Some(record) = self.get(slot) else {
                continue;
            };
            if record.source == source {
                results.push(target.clone());
            }
        }
        results
    }

    fn latest_targets_by_source_and_propagation(
        &self,
        source: &str,
        propagation: MountPropagation,
    ) -> Vec<String> {
        let mut results = Vec::new();
        for &slot in &self.active_slots {
            let Some(record) = self.get(slot) else {
                continue;
            };
            if record.source == source && record.propagation == propagation {
                results.push(record.target.clone());
            }
        }
        results.sort();
        results.dedup();
        results
    }

    fn proc_mounts_snapshot(&mut self) -> String {
        if !self.proc_mounts_dirty {
            return self.proc_mounts_cache.clone();
        }
        self.proc_mounts_cache.clear();
        // 中文注释：只遍历活跃槽位，跳过 records 里的 None 墓碑。
        // fs_bind 系列测试会产生大量 mount/umount，records Vec 会累积上千条
        // 墓碑记录，遍历全表 O(N) 会越来越慢。active_slots 只含活跃记录（
        // 通常 20-50 条），让每次 /proc/mounts 读取保持 O(active)。
        for &slot in &self.active_slots {
            let Some(record) = self.records[slot].as_ref() else {
                continue;
            };
            let _ = writeln!(
                self.proc_mounts_cache,
                "{} {} {} {} 0 0",
                record.source, record.target, record.fs_type, record.options
            );
        }
        self.proc_mounts_dirty = false;
        self.proc_mounts_cache.clone()
    }
}

static PROC_MOUNTS: RwLock<ProcMountTable> = RwLock::new(ProcMountTable::new());
static PEER_GROUP_COUNTER: AtomicU64 = AtomicU64::new(1);

fn next_peer_group() -> u64 {
    PEER_GROUP_COUNTER.fetch_add(1, Ordering::Relaxed)
}

fn propagation_from_options(options: &str) -> MountPropagation {
    if options
        .split(',')
        .any(|item| item == "shared" || item == "rshared")
    {
        MountPropagation::Shared
    } else if options
        .split(',')
        .any(|item| item == "slave" || item == "rslave")
    {
        MountPropagation::Slave
    } else if options
        .split(',')
        .any(|item| item == "unbindable" || item == "runbindable")
    {
        MountPropagation::Unbindable
    } else {
        MountPropagation::Private
    }
}

fn push_mount_record(
    source: &str,
    target: &str,
    fs_type: &str,
    options: &str,
    peer_group: Option<u64>,
    mount_root: Option<Location<RawMutex>>,
) {
    let propagation = propagation_from_options(options);
    let peer_group = if propagation == MountPropagation::Shared {
        Some(peer_group.unwrap_or_else(next_peer_group))
    } else {
        None
    };
    PROC_MOUNTS.write().push(ProcMountRecord {
        source: source.into(),
        target: target.into(),
        fs_type: fs_type.into(),
        options: options.into(),
        propagation,
        peer_group,
        mount_root,
    });
}

/// 追加一条带真实 mount root 的挂载记录。
pub fn record_mount_root_with_peer_group_for_proc(
    source: &str,
    target: &str,
    fs_type: &str,
    options: &str,
    peer_group: Option<u64>,
    mount_root: Location<RawMutex>,
) {
    push_mount_record(
        source,
        target,
        fs_type,
        options,
        peer_group,
        Some(mount_root),
    );
}

/// 更新指定挂载点在 `/proc/mounts` 中展示的选项字符串。
pub fn update_mount_options_for_proc(target: &str, options: &str) {
    PROC_MOUNTS.write().update_latest_options(target, options);
}

/// 在 `mount --move` 成功后，同步重写 `/proc/mounts` 中对应子树的路径。
pub fn move_mounts_for_proc(old_target: &str, new_target: &str) {
    PROC_MOUNTS.write().move_subtree(old_target, new_target);
}

/// 返回某个挂载子树下的所有已记录挂载，按目标路径长度升序排列。
pub fn subtree_mounts_for_proc(root_target: &str) -> Vec<ProcMountRecord> {
    PROC_MOUNTS.read().subtree_records(root_target)
}

/// 返回与指定路径精确匹配的最新挂载记录。
pub fn latest_mount_for_proc(target: &str) -> Option<ProcMountRecord> {
    let records = PROC_MOUNTS.read();
    let index = records.latest_slot_for_target(target)?;
    records.get(index).cloned()
}

/// 判断指定路径当前是否存在挂载记录。
pub fn has_mount_for_proc(target: &str) -> bool {
    PROC_MOUNTS.read().latest_slot_for_target(target).is_some()
}

/// 返回与指定路径精确匹配的最新挂载记录的 mount root。
pub fn latest_mount_root_for_proc(target: &str) -> Option<Location<RawMutex>> {
    let records = PROC_MOUNTS.read();
    let index = records.latest_slot_for_target(target)?;
    records.get(index)?.mount_root.clone()
}

/// 返回覆盖某个路径的最深挂载记录。
pub fn covering_mount_for_proc(path: &str) -> Option<ProcMountRecord> {
    PROC_MOUNTS.read().covering_record(path)
}

/// 返回某个 shared peer group 中的全部挂载记录。
pub fn peer_mounts_for_proc(peer_group: u64) -> Vec<ProcMountRecord> {
    PROC_MOUNTS.read().peer_records(peer_group)
}

/// 返回某个 shared peer group 中全部挂载点的目标路径。
pub fn peer_targets_for_proc(peer_group: u64) -> Vec<String> {
    PROC_MOUNTS.read().latest_peer_targets(peer_group)
}

/// 返回某个 shared peer group 中、且 source 匹配的目标路径。
pub fn peer_targets_by_source_for_proc(peer_group: u64, source: &str) -> Vec<String> {
    PROC_MOUNTS
        .read()
        .latest_peer_targets_by_source(peer_group, source)
}

/// 返回所有 `source` 匹配且传播属性为 slave 的最新挂载目标。
pub fn slave_targets_by_source_for_proc(source: &str) -> Vec<String> {
    PROC_MOUNTS
        .read()
        .latest_targets_by_source_and_propagation(source, MountPropagation::Slave)
}

/// 返回所有 `source` 匹配且传播属性为 private 的最新挂载目标。
pub fn private_targets_by_source_for_proc(source: &str) -> Vec<String> {
    PROC_MOUNTS
        .read()
        .latest_targets_by_source_and_propagation(source, MountPropagation::Private)
}

/// 为当前挂载分配一个新的 shared peer group。
pub fn allocate_peer_group_for_proc() -> u64 {
    next_peer_group()
}

/// 按照后进先出的顺序移除一个挂载点在 `/proc/mounts` 中的最新记录。
pub fn remove_mount_for_proc(target: &str) {
    PROC_MOUNTS.write().remove_latest(target);
}

/// 生成当前 `/proc/mounts` 的文本快照。
/// 优先走读锁（缓存干净时只需 clone），只在缓存脏时才拿写锁重建。
pub fn proc_mounts_snapshot() -> String {
    // 快速路径：缓存有效时只用读锁
    {
        let table = PROC_MOUNTS.read();
        if !table.proc_mounts_dirty {
            return table.proc_mounts_cache.clone();
        }
    }
    // 慢速路径：缓存脏，需写锁重建
    PROC_MOUNTS.write().proc_mounts_snapshot()
}

fn mount_at(path: &str, mount_fs: Filesystem<RawMutex>) -> LinuxResult<()> {
    let fs = FS_CONTEXT.lock();
    // 中文注释：启动阶段会反复确保 `/dev`、`/tmp`、`/proc`、`/etc`
    // 这些挂载点目录存在。目录已存在时不应报错退出，只需要继续执行
    // 后面的 mount；真正的“去重”已经在 create_dir() 里处理掉了。
    match fs.create_dir(path, NodePermission::from_bits_truncate(0o755)) {
        Ok(_) => {}
        Err(LinuxError::EEXIST) => {}
        Err(err) => return Err(err),
    }
    fs.resolve(path)?.mount(&mount_fs)?;
    info!("Mounted {} at {}", mount_fs.name(), path);
    Ok(())
}

/// Mount all filesystems
pub fn mount_all() -> LinuxResult<()> {
    mount_at("/dev", dev::new_devfs()?)?;
    push_mount_record("devtmpfs", "/dev", "devtmpfs", "rw,nosuid", None, None);
    mount_at("/tmp", tmp::MemoryFs::new())?;
    push_mount_record("tmpfs", "/tmp", "tmpfs", "rw,nosuid,nodev", None, None);
    mount_at("/proc", proc::new_procfs())?;
    push_mount_record(
        "proc",
        "/proc",
        "proc",
        "rw,nosuid,nodev,noexec,relatime",
        None,
        None,
    );
    mount_at("/etc", tmp::MemoryFs::new())?;
    push_mount_record("tmpfs", "/etc", "tmpfs", "rw,nosuid,nodev", None, None);
    etc::init_etc()?;
    Ok(())
}
