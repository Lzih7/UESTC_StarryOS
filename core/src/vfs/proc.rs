use core::{iter, str, sync::atomic::Ordering};

use alloc::{
    borrow::Cow,
    boxed::Box,
    format,
    string::{String, ToString},
    sync::{Arc, Weak},
    vec::Vec,
};
use core::any::Any;
use axfs_ng_vfs::{
    DeviceId, Filesystem, FilesystemOps, FileNodeOps, Metadata, MetadataUpdate,
    NodeOps, NodePermission, NodeType, VfsError, VfsResult,
};
use axprocess::{Process, Thread};
use axsync::RawMutex;
use axtask::current;
use lock_api::RawMutex as RawMutexTrait;
use spin::RwLock;

use crate::{
    task::{
        ProcessData, core_pattern, get_thread, processes, set_core_pattern, StarryTaskExt,
        TaskStat, ThreadData,
    },
    vfs::simple::{
        DirMaker, DirMapping, NodeOpsMux, RwFile, SimpleDir, SimpleDirOps, SimpleFile,
        SimpleFileOperation, SimpleFs,
    },
};

/// A minimal file node that acts as a symlink: `read_at` returns the target path.
struct SimpleSymlink {
    target: String,
}
impl<M: RawMutexTrait + Send + Sync + 'static> FileNodeOps<M> for SimpleSymlink {
    fn read_at(&self, buf: &mut [u8], offset: u64) -> VfsResult<usize> {
        let data = self.target.as_bytes();
        if offset as usize >= data.len() { return Ok(0); }
        let len = (data.len() - offset as usize).min(buf.len());
        buf[..len].copy_from_slice(&data[offset as usize..][..len]);
        Ok(len)
    }
    fn write_at(&self, _buf: &[u8], _offset: u64) -> VfsResult<usize> { Err(VfsError::EINVAL) }
    fn append(&self, _buf: &[u8]) -> VfsResult<(usize, u64)> { Err(VfsError::EINVAL) }
    fn set_len(&self, _len: u64) -> VfsResult<()> { Err(VfsError::EINVAL) }
    fn set_symlink(&self, _target: &str) -> VfsResult<()> { Err(VfsError::EINVAL) }
}
impl<M: RawMutexTrait + Send + Sync + 'static> NodeOps<M> for SimpleSymlink {
    fn inode(&self) -> u64 { 0 }
    fn metadata(&self) -> VfsResult<Metadata> {
        Ok(Metadata {
            inode: 0, device: 0, nlink: 1,
            mode: NodePermission::from_bits_truncate(0o777),
            node_type: NodeType::Symlink,
            uid: 0, gid: 0, size: self.target.len() as u64,
            blocks: 0, block_size: 4096, rdev: DeviceId(0),
            atime: core::time::Duration::ZERO, mtime: core::time::Duration::ZERO, ctime: core::time::Duration::ZERO,
        })
    }
    fn update_metadata(&self, _update: MetadataUpdate) -> VfsResult<()> { Ok(()) }
    fn sync(&self, _data_only: bool) -> VfsResult<()> { Ok(()) }
    fn filesystem(&self) -> &dyn FilesystemOps<M> { unimplemented!() }
    fn into_any(self: Arc<Self>) -> Arc<dyn Any + Send + Sync> { self }
}

const _DUMMY_MEMINFO: &str = "MemTotal:       32536204 kB
MemFree:         5506524 kB
MemAvailable:   18768344 kB
Buffers:            3264 kB
Cached:         14454588 kB
SwapCached:            0 kB
Active:         18229700 kB
Inactive:        6540624 kB
Active(anon):   11380224 kB
Inactive(anon):        0 kB
Active(file):    6849476 kB
Inactive(file):  6540624 kB
Unevictable:      930088 kB
Mlocked:            1136 kB
SwapTotal:       4194300 kB
SwapFree:        4194300 kB
Zswap:                 0 kB
Zswapped:              0 kB
Dirty:             47952 kB
Writeback:             0 kB
AnonPages:      10992512 kB
Mapped:          1361184 kB
Shmem:           1068056 kB
KReclaimable:     341440 kB
Slab:             628996 kB
SReclaimable:     341440 kB
SUnreclaim:       287556 kB
KernelStack:       28704 kB
PageTables:        85308 kB
SecPageTables:      2084 kB
NFS_Unstable:          0 kB
Bounce:                0 kB
WritebackTmp:          0 kB
CommitLimit:    20462400 kB
Committed_AS:   45105316 kB
VmallocTotal:   34359738367 kB
VmallocUsed:      205924 kB
VmallocChunk:          0 kB
Percpu:            23840 kB
HardwareCorrupted:     0 kB
AnonHugePages:   1417216 kB
ShmemHugePages:        0 kB
ShmemPmdMapped:        0 kB
FileHugePages:    477184 kB
FilePmdMapped:    288768 kB
CmaTotal:              0 kB
CmaFree:               0 kB
Unaccepted:            0 kB
HugePages_Total:       0
HugePages_Free:        0
HugePages_Rsvd:        0
HugePages_Surp:        0
Hugepagesize:       2048 kB
Hugetlb:               0 kB
DirectMap4k:     1739900 kB
DirectMap2M:    31492096 kB
DirectMap1G:     1048576 kB
";

const SHM_SYSCTL_SHMMAX_DEFAULT: usize = 1 << 30;
const SHM_SYSCTL_SHMMNI_DEFAULT: usize = 4096;
const SHM_SYSCTL_SHMALL_DEFAULT: usize = 1 << 20;
const SYSVIPC_SHM_HEADER: &str =
    "       key      shmid perms      size  cpid  lpid nattch   uid   gid  cuid  cgid      atime      dtime      ctime       rss      swap\n";

static SYSVIPC_SHM_SNAPSHOT: RwLock<Vec<u8>> = RwLock::new(Vec::new());
static SHM_SYSCTL_SHMMAX: RwLock<usize> = RwLock::new(SHM_SYSCTL_SHMMAX_DEFAULT);
static SHM_SYSCTL_SHMMNI: RwLock<usize> = RwLock::new(SHM_SYSCTL_SHMMNI_DEFAULT);
static SHM_SYSCTL_SHMALL: RwLock<usize> = RwLock::new(SHM_SYSCTL_SHMALL_DEFAULT);

/// `/proc/sys/fs/pipe-max-size` 默认值，与 Linux PIPE_DEF_BUFFERS(16) × PAGE_SIZE 一致。
const PIPE_MAX_SIZE_DEFAULT: usize = 65536;
static PIPE_MAX_SIZE: RwLock<usize> = RwLock::new(PIPE_MAX_SIZE_DEFAULT);

/// `/proc/sys/kernel/domainname` 默认值。
static DOMAINNAME: RwLock<Vec<u8>> = RwLock::new(Vec::new());

fn proc_sysvipc_shm_snapshot() -> Vec<u8> {
    let snapshot = SYSVIPC_SHM_SNAPSHOT.read();
    if snapshot.is_empty() {
        SYSVIPC_SHM_HEADER.as_bytes().to_vec()
    } else {
        snapshot.clone()
    }
}

/// Update `/proc/sysvipc/shm` snapshot content.
pub fn update_proc_sysvipc_shm_snapshot(content: Vec<u8>) {
    *SYSVIPC_SHM_SNAPSHOT.write() = if content.is_empty() {
        SYSVIPC_SHM_HEADER.as_bytes().to_vec()
    } else {
        content
    };
}

/// Append one `/proc/sysvipc/shm` record line to the cached snapshot.
pub fn append_proc_sysvipc_shm_snapshot_line(line: &[u8]) {
    let mut snapshot = SYSVIPC_SHM_SNAPSHOT.write();
    if snapshot.is_empty() {
        snapshot.extend_from_slice(SYSVIPC_SHM_HEADER.as_bytes());
    }
    snapshot.extend_from_slice(line);
}

/// Remove one `/proc/sysvipc/shm` record from the cached snapshot by shmid.
pub fn remove_proc_sysvipc_shm_snapshot_shmid(shmid: i32) {
    let mut snapshot = SYSVIPC_SHM_SNAPSHOT.write();
    if snapshot.is_empty() {
        snapshot.extend_from_slice(SYSVIPC_SHM_HEADER.as_bytes());
        return;
    }

    let mut next = Vec::with_capacity(snapshot.len());
    let Ok(text) = str::from_utf8(&snapshot) else {
        next.extend_from_slice(SYSVIPC_SHM_HEADER.as_bytes());
        *snapshot = next;
        return;
    };

    for (idx, line) in text.lines().enumerate() {
        if idx == 0 {
            next.extend_from_slice(line.as_bytes());
            next.push(b'\n');
            continue;
        }

        let remove = line
            .split_whitespace()
            .nth(1)
            .and_then(|value| value.parse::<i32>().ok())
            == Some(shmid);
        if !remove {
            next.extend_from_slice(line.as_bytes());
            next.push(b'\n');
        }
    }
    *snapshot = next;
}

fn read_shm_sysctl(value: &RwLock<usize>) -> Vec<u8> {
    format!("{}\n", *value.read()).into_bytes()
}

fn write_shm_sysctl(value: &RwLock<usize>, data: &[u8]) -> VfsResult<()> {
    let text = str::from_utf8(data)
        .map_err(|_| VfsError::EINVAL)?
        .trim_end();
    if text.is_empty() {
        // 中文注释：很多用户态工具会用 `O_TRUNC`/`fopen("w")` 先把 proc 节点清空再回写，
        // 对 sysctl 伪文件这里应忽略这次空写，不能把“打开写入”直接变成 `EINVAL`。
        return Ok(());
    }
    let parsed = text.parse::<usize>().map_err(|_| VfsError::EINVAL)?;
    *value.write() = parsed;
    Ok(())
}

/// Return current `/proc/sys/kernel/shmmax` value.
pub fn proc_shmctl_shmmax() -> usize {
    *SHM_SYSCTL_SHMMAX.read()
}

/// Return current `/proc/sys/kernel/shmmni` value.
pub fn proc_shmctl_shmmni() -> usize {
    *SHM_SYSCTL_SHMMNI.read()
}

/// Return current `/proc/sys/kernel/shmall` value.
pub fn proc_shmctl_shmall() -> usize {
    *SHM_SYSCTL_SHMALL.read()
}

pub fn new_procfs() -> Filesystem<RawMutex> {
    SimpleFs::new_with("proc".into(), 0x9fa0, builder)
}

struct ProcessTaskDir {
    fs: Arc<SimpleFs>,
    process: Weak<Process>,
}
impl SimpleDirOps<RawMutex> for ProcessTaskDir {
    fn child_names<'a>(&'a self) -> Box<dyn Iterator<Item = Cow<'a, str>> + 'a> {
        let Some(process) = self.process.upgrade() else {
            return Box::new(iter::empty());
        };
        Box::new(
            process
                .threads()
                .into_iter()
                .map(|it| it.tid().to_string().into())
                .chain([Cow::Borrowed("exe")]),
        )
    }

    fn lookup_child(&self, name: &str) -> VfsResult<NodeOpsMux<RawMutex>> {
        let process = self.process.upgrade().ok_or(VfsError::ENOENT)?;

        if name == "exe" {
            let exe_path = process
                .data::<crate::task::ProcessData>()
                .ok_or(VfsError::ENOENT)?
                .exe_path.read().clone();
            return Ok(NodeOpsMux::File(Arc::new(SimpleSymlink { target: exe_path })));
        }

        let tid = name.parse::<u32>().map_err(|_| VfsError::ENOENT)?;
        let thread = get_thread(tid).map_err(|_| VfsError::ENOENT)?;
        if thread.process().pid() != process.pid() {
            return Err(VfsError::ENOENT);
        }

        Ok(NodeOpsMux::Dir(SimpleDir::new_maker(
            self.fs.clone(),
            Arc::new(ThreadDir {
                fs: self.fs.clone(),
                thread: Arc::downgrade(&thread),
            }),
        )))
    }

    fn is_cacheable(&self) -> bool {
        false
    }
}

/// The /proc/[pid] directory
struct ThreadDir {
    fs: Arc<SimpleFs>,
    thread: Weak<Thread>,
}
impl SimpleDirOps<RawMutex> for ThreadDir {
    fn child_names<'a>(&'a self) -> Box<dyn Iterator<Item = Cow<'a, str>> + 'a> {
        Box::new(
            [
                "stat",
                "status",
                "oom_score_adj",
                "task",
                "maps",
                "mounts",
                "coredump_filter",
                "exe",
            ]
            .into_iter()
            .map(Cow::Borrowed),
        )
    }

    fn lookup_child(&self, name: &str) -> VfsResult<NodeOpsMux<RawMutex>> {
        let fs = self.fs.clone();
        let thread = self.thread.upgrade().ok_or(VfsError::ENOENT)?;
        Ok(match name {
            "exe" => {
                // 中文注释：`ProcessData`（含 exe_path）挂在 **进程** 上，不是线程。
                // 之前误用 `thread.data::<ProcessData>()`，而线程上只有 `ThreadData`，
                // downcast 永远失败 → /proc/self/exe 与 /proc/<pid>/exe 一直返回 ENOENT，
                // 导致 cargo/rustc 的 `current_exe()` 报 "no /proc/self/exe available"。
                let proc_data = thread
                    .process()
                    .data::<crate::task::ProcessData>()
                    .ok_or(VfsError::ENOENT)?;
                let exe_path = proc_data.exe_path.read().clone();
                // Create a symlink-like file: its content is the target path
                let sym = Arc::new(SimpleSymlink { target: exe_path });
                NodeOpsMux::File(sym)
            }
            "stat" => SimpleFile::new(fs, move || {
                match TaskStat::from_thread(&thread) {
                    Ok(stat) => Ok(format!("{}", stat).into_bytes()),
                    Err(err) => Err(err.into()),
                }
            })
            .into(),
            "status" => SimpleFile::new(fs, move || {
                Ok(format!(
                    "Tgid: {}\nPid: {}\nUid: 0 0 0 0\nGid: 0 0 0 0",
                    thread.process().pid(),
                    thread.tid()
                ))
            })
            .into(),
            "oom_score_adj" => SimpleFile::new(
                fs,
                RwFile::new(move |req| {
                    let Some(thr_data) = thread.data::<ThreadData>() else {
                        return Err(VfsError::EBADF);
                    };
                    match req {
                        SimpleFileOperation::Read => Ok(Some(
                            thr_data
                                .oom_score_adj
                                .load(Ordering::SeqCst)
                                .to_string()
                                .into_bytes(),
                        )),
                        SimpleFileOperation::Write(data) => {
                            if !data.is_empty() {
                                let value = str::from_utf8(data)
                                    .ok()
                                    .and_then(|it| it.parse::<i32>().ok())
                                    .ok_or(VfsError::EINVAL)?;
                                thr_data.oom_score_adj.store(value, Ordering::SeqCst);
                            }
                            Ok(None)
                        }
                    }
                }),
            )
            .into(),
            "task" => SimpleDir::new_maker(
                fs.clone(),
                Arc::new(ProcessTaskDir {
                    fs,
                    process: Arc::downgrade(thread.process()),
                }),
            )
            .into(),
            "maps" => SimpleFile::new(fs, move || {
                Ok("7f000000-7f001000 r--p 00000000 00:00 0          [vdso]\n\
                    7f001000-7f003000 r-xp 00001000 00:00 0          [vdso]\n\
                    7f003000-7f005000 r--p 00003000 00:00 0          [vdso]\n\
                    7f005000-7f007000 rw-p 00005000 00:00 0          [vdso]\n")
            })
            .into(),
            "mounts" => SimpleFile::new(fs, move || Ok(crate::vfs::proc_mounts_snapshot())).into(),
            "coredump_filter" => SimpleFile::new(
                fs,
                RwFile::new(move |req| {
                    let Some(proc_data) = thread.process().data::<crate::task::ProcessData>()
                    else {
                        return Err(VfsError::EBADF);
                    };
                    match req {
                        SimpleFileOperation::Read => Ok(Some(
                            format!("{:x}\n", proc_data.coredump_filter.load(Ordering::SeqCst))
                                .into_bytes(),
                        )),
                        SimpleFileOperation::Write(data) => {
                            if !data.is_empty() {
                                let value = str::from_utf8(data)
                                    .ok()
                                    .map(str::trim)
                                    .and_then(|it| u32::from_str_radix(it, 16).ok())
                                    .ok_or(VfsError::EINVAL)?;
                                proc_data.coredump_filter.store(value, Ordering::SeqCst);
                            }
                            Ok(None)
                        }
                    }
                }),
            )
            .into(),
            _ => return Err(VfsError::ENOENT),
        })
    }

    fn is_cacheable(&self) -> bool {
        false
    }
}

/// Handles /proc/[pid] & /proc/self
struct ProcFsHandler(Arc<SimpleFs>);
impl SimpleDirOps<RawMutex> for ProcFsHandler {
    fn child_names<'a>(&'a self) -> Box<dyn Iterator<Item = Cow<'a, str>> + 'a> {
        Box::new(
            processes()
                .into_iter()
                .map(|it| it.pid().to_string().into())
                .chain([Cow::Borrowed("self")]),
        )
    }

    fn lookup_child(&self, name: &str) -> VfsResult<NodeOpsMux<RawMutex>> {
        let thread = if name == "self" {
            StarryTaskExt::of(&current()).thread.clone()
        } else {
            let pid = name.parse::<u32>().map_err(|_| VfsError::ENOENT)?;
            let process = match crate::task::get_process(pid) {
                Ok(process) => process,
                Err(_) => return Err(VfsError::ENOENT),
            };
            // 中文注释：`/proc/[pid]` 语义上是“进程目录”，不能再按线程号直接查。
            // 这里优先选择线程组 leader（tid == pid），找不到时再回退到任意活跃线程。
            let thread = process
                .threads()
                .into_iter()
                .find(|thread| thread.tid() == process.pid())
                .or_else(|| process.threads().into_iter().next())
                .ok_or(VfsError::ENOENT)?;
            thread
        };
        let node = NodeOpsMux::Dir(SimpleDir::new_maker(
            self.0.clone(),
            Arc::new(ThreadDir {
                fs: self.0.clone(),
                thread: Arc::downgrade(&thread),
            }),
        ));
        Ok(node)
    }

    fn is_cacheable(&self) -> bool {
        false
    }
}

fn builder(fs: Arc<SimpleFs>) -> DirMaker {
    let mut root = DirMapping::new();
    root.add(
        "mounts",
        SimpleFile::new(fs.clone(), || {
            Ok("proc /proc proc rw,nosuid,nodev,noexec,relatime 0 0\n")
        }),
    );
    root.add(
        "modules",
        SimpleFile::new(fs.clone(), || Ok("hwpoison_inject 0 0 - Live 0x0\n")),
    );
    root.add(
        "meminfo",
        SimpleFile::new(fs.clone(), || {
            let allocator = axalloc::global_allocator();
            let used_kb = allocator.used_bytes() / 1024;
            let available_kb = allocator.available_bytes() / 1024;
            let total_kb = used_kb.saturating_add(available_kb);
            Ok(format!(
                "MemTotal:       {total_kb:>8} kB\n\
                 MemFree:        {available_kb:>8} kB\n\
                 MemAvailable:   {available_kb:>8} kB\n\
                 Buffers:               0 kB\n\
                 Cached:                0 kB\n\
                 SwapCached:            0 kB\n\
                 Active:                0 kB\n\
                 Inactive:              0 kB\n\
                 Shmem:                 0 kB\n\
                 Slab:                  0 kB\n\
                 KernelStack:           0 kB\n\
                 PageTables:            0 kB\n\
                 SwapTotal:             0 kB\n\
                 SwapFree:              0 kB\n"
            ))
        }),
    );
    // /proc/uptime — 返回真实的 wall time（秒）和 idle time（0）。
    // BuildStorm 用它做编译计时（T0/T1 = cut -d' ' -f1 /proc/uptime）。
    root.add(
        "uptime",
        SimpleFile::new(fs.clone(), || {
            let secs = axhal::time::wall_time_nanos() as f64 / 1_000_000_000.0;
            Ok(format!("{:.2} 0.00\n", secs))
        }),
    );
    root.add(
        "meminfo2",
        SimpleFile::new(fs.clone(), || {
            let allocator = axalloc::global_allocator();
            Ok(format!("{:?}\n", allocator.usage_stats()))
        }),
    );
    root.add("sysvipc", {
        let mut sysvipc = DirMapping::new();
        sysvipc.add(
            "shm",
            SimpleFile::new(fs.clone(), || Ok(proc_sysvipc_shm_snapshot())),
        );
        SimpleDir::new_maker(fs.clone(), Arc::new(sysvipc))
    });

    root.add("sys", {
        let mut sys = DirMapping::new();

        sys.add("kernel", {
            let mut kernel = DirMapping::new();

            kernel.add("pid_max", SimpleFile::new(fs.clone(), || Ok("32768\n")));
            // 中文注释：LTP 会读写 `/proc/sys/kernel/shm*` 来动态调整 SysV shm 限额，
            // 这里需要提供可写的 sysctl 视图，不能只返回只读常量字符串。
            kernel.add(
                "shmmax",
                SimpleFile::new(
                    fs.clone(),
                    RwFile::new(|req| match req {
                        SimpleFileOperation::Read => Ok(Some(read_shm_sysctl(&SHM_SYSCTL_SHMMAX))),
                        SimpleFileOperation::Write(data) => {
                            write_shm_sysctl(&SHM_SYSCTL_SHMMAX, data)?;
                            Ok(None)
                        }
                    }),
                ),
            );
            kernel.add(
                "shmmni",
                SimpleFile::new(
                    fs.clone(),
                    RwFile::new(|req| match req {
                        SimpleFileOperation::Read => Ok(Some(read_shm_sysctl(&SHM_SYSCTL_SHMMNI))),
                        SimpleFileOperation::Write(data) => {
                            write_shm_sysctl(&SHM_SYSCTL_SHMMNI, data)?;
                            Ok(None)
                        }
                    }),
                ),
            );
            kernel.add(
                "shmall",
                SimpleFile::new(
                    fs.clone(),
                    RwFile::new(|req| match req {
                        SimpleFileOperation::Read => Ok(Some(read_shm_sysctl(&SHM_SYSCTL_SHMALL))),
                        SimpleFileOperation::Write(data) => {
                            write_shm_sysctl(&SHM_SYSCTL_SHMALL, data)?;
                            Ok(None)
                        }
                    }),
                ),
            );
            kernel.add(
                "core_pattern",
                SimpleFile::new(
                    fs.clone(),
                    RwFile::new(|req| match req {
                        SimpleFileOperation::Read => {
                            Ok(Some(format!("{}\n", core_pattern()).into_bytes()))
                        }
                        SimpleFileOperation::Write(data) => {
                            let value = str::from_utf8(data)
                                .ok()
                                .map(str::trim_end)
                                .ok_or(VfsError::EINVAL)?;
                            set_core_pattern(value);
                            Ok(None)
                        }
                    }),
                ),
            );
            // 中文注释：LTP splice06 会通过 splice() 读写 /proc/sys/kernel/domainname，
            // 需要一个可读写的字符串 sysctl 伪文件。
            kernel.add(
                "domainname",
                SimpleFile::new(
                    fs.clone(),
                    RwFile::new(|req| match req {
                        SimpleFileOperation::Read => {
                            let val = DOMAINNAME.read();
                            if val.is_empty() {
                                Ok(Some("(none)\n".into()))
                            } else {
                                Ok(Some(val.clone()))
                            }
                        }
                        SimpleFileOperation::Write(data) => {
                            *DOMAINNAME.write() = data.to_vec();
                            Ok(None)
                        }
                    }),
                ),
            );

            SimpleDir::new_maker(fs.clone(), Arc::new(kernel))
        });

        // 中文注释：LTP splice06 需要 /proc/sys/fs/pipe-max-size 来测试 splice 读写
        // proc 文件的能力。提供一个可读写的整数 sysctl 节点。
        sys.add("fs", {
            let mut fs_dir = DirMapping::new();
            fs_dir.add(
                "pipe-max-size",
                SimpleFile::new(
                    fs.clone(),
                    RwFile::new(|req| match req {
                        SimpleFileOperation::Read => {
                            Ok(Some(format!("{}\n", *PIPE_MAX_SIZE.read()).into_bytes()))
                        }
                        SimpleFileOperation::Write(data) => {
                            let text = str::from_utf8(data)
                                .map_err(|_| VfsError::EINVAL)?
                                .trim_end();
                            if text.is_empty() {
                                return Ok(None);
                            }
                            let parsed = text.parse::<usize>().map_err(|_| VfsError::EINVAL)?;
                            if parsed > 0 {
                                *PIPE_MAX_SIZE.write() = parsed;
                            }
                            Ok(None)
                        }
                    }),
                ),
            );
            SimpleDir::new_maker(fs.clone(), Arc::new(fs_dir))
        });

        // /proc/sys/vm/drop_caches — 释放可回收内存（init 脚本调用）
        sys.add("vm", {
            let mut vm_dir = DirMapping::new();
            vm_dir.add(
                "drop_caches",
                SimpleFile::new(
                    fs.clone(),
                    RwFile::new(|req| match req {
                        SimpleFileOperation::Write(data) => {
                            if data.first().map_or(false, |&b| b == b'1' || b == b'2' || b == b'3') {
                                crate::vfs::reclaim_all_tmpfs();
                                crate::page_cache::clear_file_page_cache();
                            }
                            Ok(None)
                        }
                        SimpleFileOperation::Read => Ok(Some(b"0\n".to_vec())),
                    }),
                ),
            );
            SimpleDir::new_maker(fs.clone(), Arc::new(vm_dir))
        });

        SimpleDir::new_maker(fs.clone(), Arc::new(sys))
    });

    let proc_dir = ProcFsHandler(fs.clone());
    SimpleDir::new_maker(fs, Arc::new(proc_dir.chain(root)))
}
