use core::{iter, sync::atomic::Ordering};

use alloc::{
    borrow::Cow,
    boxed::Box,
    format,
    string::ToString,
    sync::{Arc, Weak},
};
use axfs_ng_vfs::{Filesystem, VfsError, VfsResult};
use axprocess::{Process, Thread};
use axsync::RawMutex;
use axtask::current;

use crate::{
    task::{StarryTaskExt, TaskStat, ThreadData, core_pattern, get_thread, processes, set_core_pattern},
    vfs::simple::{
        DirMaker, DirMapping, NodeOpsMux, RwFile, SimpleDir, SimpleDirOps, SimpleFile,
        SimpleFileOperation, SimpleFs,
    },
};

const DUMMY_MEMINFO: &str = "MemTotal:       32536204 kB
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

const SHM_SYSCTL_SHMMAX: &str = "1073741824\n";
const SHM_SYSCTL_SHMMNI: &str = "4096\n";
const SHM_SYSCTL_SHMALL: &str = "1048576\n";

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
                .map(|it| it.tid().to_string().into()),
        )
    }

    fn lookup_child(&self, name: &str) -> VfsResult<NodeOpsMux<RawMutex>> {
        let process = self.process.upgrade().ok_or(VfsError::ENOENT)?;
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
            ["stat", "status", "oom_score_adj", "task", "maps", "mounts", "coredump_filter"]
                .into_iter()
                .map(Cow::Borrowed),
        )
    }

    fn lookup_child(&self, name: &str) -> VfsResult<NodeOpsMux<RawMutex>> {
        let fs = self.fs.clone();
        let thread = self.thread.upgrade().ok_or(VfsError::ENOENT)?;
        Ok(match name {
            "stat" => SimpleFile::new(fs, move || {
                Ok(format!("{}", TaskStat::from_thread(&thread)?).into_bytes())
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
            "mounts" => SimpleFile::new(fs, move || {
                Ok("proc /proc proc rw,nosuid,nodev,noexec,relatime 0 0\n")
            })
            .into(),
            "coredump_filter" => SimpleFile::new(
                fs,
                RwFile::new(move |req| {
                    let Some(proc_data) = thread.process().data::<crate::task::ProcessData>() else {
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
            let tid = name.parse::<u32>().map_err(|_| VfsError::ENOENT)?;
            match get_thread(tid) {
                Ok(thread) => thread,
                Err(_) if tid == 1 => {
                    // 中文注释：当前实现里用户态可见的第一个进程不一定真的占用 PID 1。
                    // 为了兼容 `/proc/1/...` 这一类 Linux 约定入口，这里把它映射到
                    // 当前最早的活跃用户进程的主线程上。
                    let process = processes()
                        .into_iter()
                        .filter(|proc| !proc.is_zombie())
                        .min_by_key(|proc| proc.pid())
                        .ok_or(VfsError::ENOENT)?;
                    process.threads().into_iter().next().ok_or(VfsError::ENOENT)?
                }
                Err(_) => return Err(VfsError::ENOENT),
            }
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
    root.add("meminfo", SimpleFile::new(fs.clone(), || Ok(DUMMY_MEMINFO)));
    root.add(
        "meminfo2",
        SimpleFile::new(fs.clone(), || {
            let allocator = axalloc::global_allocator();
            Ok(format!("{:?}\n", allocator.usage_stats()))
        }),
    );

    root.add("sys", {
        let mut sys = DirMapping::new();

        sys.add("kernel", {
            let mut kernel = DirMapping::new();

            kernel.add("pid_max", SimpleFile::new(fs.clone(), || Ok("32768\n")));
            // 中文注释：`shmctl(IPC_INFO)` 相关用例会把返回结果和 `/proc/sys/kernel/shm*`
            // 对齐校验，这里提供与 SysV shm 实现一致的最小 sysctl 视图。
            kernel.add("shmmax", SimpleFile::new(fs.clone(), || Ok(SHM_SYSCTL_SHMMAX)));
            kernel.add("shmmni", SimpleFile::new(fs.clone(), || Ok(SHM_SYSCTL_SHMMNI)));
            kernel.add("shmall", SimpleFile::new(fs.clone(), || Ok(SHM_SYSCTL_SHMALL)));
            kernel.add(
                "core_pattern",
                SimpleFile::new(
                    fs.clone(),
                    RwFile::new(|req| match req {
                        SimpleFileOperation::Read => Ok(Some(format!("{}\n", core_pattern()).into_bytes())),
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

            SimpleDir::new_maker(fs.clone(), Arc::new(kernel))
        });

        SimpleDir::new_maker(fs.clone(), Arc::new(sys))
    });

    let proc_dir = ProcFsHandler(fs.clone());
    SimpleDir::new_maker(fs, Arc::new(proc_dir.chain(root)))
}
