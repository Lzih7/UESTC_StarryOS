use alloc::collections::btree_map::BTreeMap;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use alloc::sync::Arc;
use axerrno::{LinuxError, LinuxResult};
use axhal::time::wall_time;
use axmm::SharedPages;
use axprocess::Pid;
use axsync::Mutex;
use axtask::current;

use lazy_static::lazy_static;
use linux_raw_sys::ctypes::c_ushort;
use linux_raw_sys::general::*;
use memory_addr::{PAGE_SIZE_4K, VirtAddr, VirtAddrRange};
use page_table_entry::MappingFlags;
use page_table_multiarch::PageSize;
use starry_core::task::StarryTaskExt;
use starry_core::vfs::{
    append_proc_sysvipc_shm_snapshot_line, proc_shmctl_shmall, proc_shmctl_shmmax,
    proc_shmctl_shmmni, remove_proc_sysvipc_shm_snapshot_shmid, update_proc_sysvipc_shm_snapshot,
};

use crate::imp::ipc::{BiBTreeMap, IPCID_ALLOCATOR};
use crate::ptr::{UserPtr, nullable};

bitflags::bitflags! {
    /// flags for sys_shmat
    #[derive(Debug)]
    struct ShmAtFlags: u32 {
        /* attach read-only else read-write */
        const SHM_RDONLY = 0o10000;
        /* round attach address to SHMLBA */
        const SHM_RND = 0o20000;
        /* take-over region on attach */
        const SHM_REMAP = 0o40000;
    }
}

#[cfg(target_arch = "loongarch64")]
const SHM_ATTACH_ALIGN: usize = 0x1_0000;
#[cfg(not(target_arch = "loongarch64"))]
const SHM_ATTACH_ALIGN: usize = PAGE_SIZE_4K;

fn shmat_round_align(addr: usize) -> usize {
    #[cfg(target_arch = "loongarch64")]
    {
        // 中文注释：当前 loongarch64 用户态里 glibc 与 musl 对 `SHMLBA`
        // 的取值并不一致：glibc 走 64K，musl 走 4K。
        // 这里按传入地址的低位形态做最小兼容判断，避免把两边都绑死到同一个粒度。
        if addr & (SHM_ATTACH_ALIGN - 1) == SHM_ATTACH_ALIGN - 1 {
            SHM_ATTACH_ALIGN
        } else {
            PAGE_SIZE_4K
        }
    }
    #[cfg(not(target_arch = "loongarch64"))]
    {
        let _ = addr;
        SHM_ATTACH_ALIGN
    }
}

/// flags for sys_shmget, sys_msgget, sys_semget
pub const IPC_PRIVATE: i32 = 0;
pub const IPC_RMID: u32 = 0;
pub const IPC_SET: u32 = 1;
pub const IPC_STAT: u32 = 2;
pub const IPC_INFO: u32 = 3;
const IPC_CREAT_FLAG: usize = 0o1000;
const IPC_EXCL_FLAG: usize = 0o2000;
const SHM_HUGETLB_FLAG: usize = 0o4000;
pub const SHM_LOCK: u32 = 11;
pub const SHM_UNLOCK: u32 = 12;
pub const SHM_STAT: u32 = 13;
pub const SHM_INFO: u32 = 14;
pub const SHM_STAT_ANY: u32 = 15;

const SHM_PERM_MASK: __kernel_mode_t = 0o777;
const SHM_LOCKED: __kernel_mode_t = 0o2000;
const SHM_CTL_SHMMIN: __kernel_ulong_t = 1;
const SHM_CTL_SHMMNI: __kernel_ulong_t = 4096;
const SHM_CTL_SHMSEG: __kernel_ulong_t = SHM_CTL_SHMMNI;
const SHM_CTL_SHMMAX: __kernel_ulong_t = 1 << 30;
const SHM_CTL_SHMALL: __kernel_ulong_t = 1 << 20;

#[repr(C)]
#[derive(Clone, Copy)]
struct ShmInfo {
    shmmax: __kernel_ulong_t,
    shmmin: __kernel_ulong_t,
    shmmni: __kernel_ulong_t,
    shmseg: __kernel_ulong_t,
    shmall: __kernel_ulong_t,
    unused1: __kernel_ulong_t,
    unused2: __kernel_ulong_t,
    unused3: __kernel_ulong_t,
    unused4: __kernel_ulong_t,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct ShmStatusInfo {
    used_ids: i32,
    shm_tot: __kernel_ulong_t,
    shm_rss: __kernel_ulong_t,
    shm_swp: __kernel_ulong_t,
    swap_attempts: __kernel_ulong_t,
    swap_successes: __kernel_ulong_t,
}

/// Data structure used to pass permission information to IPC operations.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct IpcPerm {
    pub key: __kernel_key_t,
    pub uid: __kernel_uid32_t,
    pub gid: __kernel_gid32_t,
    pub cuid: __kernel_uid32_t,
    pub cgid: __kernel_gid32_t,
    pub mode: __kernel_mode_t,
    // 中文注释：Linux 通用 `ipc64_perm` 在 `mode` 后还保留了补齐字段，
    // `IPC_STAT` 必须按这个布局回填，否则用户态读取 `shm_nattch` 等成员时偏移会错。
    pad1: [u8; 4 - core::mem::size_of::<__kernel_mode_t>()],
    pub seq: c_ushort,
    pad2: c_ushort,
    unused0: __kernel_ulong_t,
    unused1: __kernel_ulong_t,
}

/// Data structure describing a shared memory segment.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct ShmidDs {
    pub shm_perm: IpcPerm,          /* operation permission struct */
    pub shm_segsz: __kernel_size_t, /* size of segment in bytes */
    pub shm_atime: __kernel_time_t, /* time of last shmat() */
    pub shm_dtime: __kernel_time_t, /* time of last shmdt() */
    pub shm_ctime: __kernel_time_t, /* time of last change by shmctl() */
    pub shm_cpid: __kernel_pid_t,   /* pid of creator */
    pub shm_lpid: __kernel_pid_t,   /* pid of last shmop */
    pub shm_nattch: __kernel_ulong_t, /* number of current attaches */
    unused4: __kernel_ulong_t,
    unused5: __kernel_ulong_t,
}

impl ShmidDs {
    pub fn new(
        key: i32,
        size: usize,
        mode: __kernel_mode_t,
        pid: __kernel_pid_t,
        uid: __kernel_uid32_t,
        gid: __kernel_gid32_t,
    ) -> Self {
        Self {
            shm_perm: IpcPerm {
                key,
                uid,
                gid,
                cuid: uid,
                cgid: gid,
                mode,
                seq: 0,
                pad1: [0; 4 - core::mem::size_of::<__kernel_mode_t>()],
                pad2: 0,
                unused0: 0,
                unused1: 0,
            },
            shm_segsz: size as __kernel_size_t,
            shm_atime: 0,
            shm_dtime: 0,
            shm_ctime: current_time_seconds(),
            shm_cpid: pid,
            shm_lpid: 0,
            shm_nattch: 0,
            unused4: 0,
            unused5: 0,
        }
    }
}

fn current_time_seconds() -> __kernel_time_t {
    wall_time().as_secs() as __kernel_time_t
}

fn shm_perm_mode_from_flags(shmflg: usize) -> __kernel_mode_t {
    (shmflg as __kernel_mode_t) & SHM_PERM_MASK
}

fn shm_mapping_flags_from_mode(mode: __kernel_mode_t) -> MappingFlags {
    let mut mapping_flags = MappingFlags::from_name("USER").unwrap();
    if mode & 0o400 != 0 {
        mapping_flags.insert(MappingFlags::READ);
    }
    if mode & 0o200 != 0 {
        mapping_flags.insert(MappingFlags::WRITE);
    }
    if mode & 0o100 != 0 {
        mapping_flags.insert(MappingFlags::EXECUTE);
    }
    mapping_flags
}

fn check_shm_access(shmid_ds: &ShmidDs, requested_mode: __kernel_mode_t) -> LinuxResult<()> {
    if requested_mode == 0 {
        return Ok(());
    }

    let curr = current();
    let proc_data = StarryTaskExt::of(&curr).process_data();
    let euid = proc_data.euid.load(core::sync::atomic::Ordering::Relaxed);
    if euid == 0 {
        return Ok(());
    }

    let egid = proc_data.egid.load(core::sync::atomic::Ordering::Relaxed);
    let supplementary_gids = proc_data.supplementary_gids.read();
    let shm_perm = shmid_ds.shm_perm;
    let granted_bits = if euid == shm_perm.uid || euid == shm_perm.cuid {
        (shm_perm.mode >> 6) & 0o7
    } else if egid == shm_perm.gid
        || egid == shm_perm.cgid
        || supplementary_gids.contains(&shm_perm.gid)
        || supplementary_gids.contains(&shm_perm.cgid)
    {
        (shm_perm.mode >> 3) & 0o7
    } else {
        shm_perm.mode & 0o7
    };
    let requested_bits = (requested_mode >> 6) & 0o7;

    if requested_bits & granted_bits == requested_bits {
        Ok(())
    } else {
        Err(LinuxError::EACCES)
    }
}

/**
 * This struct is used to maintain the shmem in kernel.
 */
struct ShmInner {
    pub shmid: i32,
    pub page_num: usize,
    pub va_range: BTreeMap<Pid, VirtAddrRange>, // In each process, this shm is mapped into different virt addr range
    pub phys_pages: Option<Arc<SharedPages>>,   // shm page num -> physical page
    pub rmid: bool,                             // whether remove on last detach, see shm_ctl
    pub mapping_flags: MappingFlags,
    pub shmid_ds: ShmidDs, // c type struct, used in shm_ctl
}

impl ShmInner {
    fn new(
        key: i32,
        shmid: i32,
        size: usize,
        mapping_flags: MappingFlags,
        mode: __kernel_mode_t,
        pid: Pid,
        uid: u32,
        gid: u32,
    ) -> Self {
        ShmInner {
            shmid,
            page_num: memory_addr::align_up_4k(size) / PAGE_SIZE_4K,
            va_range: BTreeMap::new(),
            phys_pages: None,
            rmid: false,
            mapping_flags,
            shmid_ds: ShmidDs::new(
                key,
                size,
                mode,
                pid as __kernel_pid_t,
                uid,
                gid,
            ),
        }
    }

    pub fn try_update(
        &mut self,
        size: usize,
        requested_mode: __kernel_mode_t,
        pid: Pid,
    ) -> LinuxResult<isize> {
        if size > self.shmid_ds.shm_segsz as usize {
            return Err(LinuxError::EINVAL);
        }
        check_shm_access(&self.shmid_ds, requested_mode)?;
        self.shmid_ds.shm_lpid = pid as i32;
        Ok(self.shmid as isize)
    }

    pub fn map_to_phys(&mut self, phys_pages: Arc<SharedPages>) {
        self.phys_pages = Some(phys_pages);
    }

    pub fn attach_count(&self) -> usize {
        self.va_range.len()
    }

    fn get_addr_range(&self, pid: Pid) -> Option<VirtAddrRange> {
        self.va_range.get(&pid).cloned()
    }

    // called by sys_shmat
    fn attach_process(&mut self, pid: Pid, va_range: VirtAddrRange) {
        assert!(self.get_addr_range(pid).is_none());
        self.va_range.insert(pid, va_range);
        self.shmid_ds.shm_nattch += 1;
        self.shmid_ds.shm_lpid = pid as __kernel_pid_t;
        self.shmid_ds.shm_atime = current_time_seconds();
    }

    // called by sys_shmdt
    fn detach_process(&mut self, pid: Pid) {
        assert!(self.get_addr_range(pid).is_some());
        self.va_range.remove(&pid);
        self.shmid_ds.shm_nattch -= 1;
        self.shmid_ds.shm_lpid = pid as __kernel_pid_t;
        self.shmid_ds.shm_dtime = current_time_seconds();
    }
}

/**
 * This struct is used to manage the relationship between the shmem and processes.
 * note: this struct do not modify the struct ShmInner, but only manage the mapping.
 */
struct ShmManager {
    key_shmid: BiBTreeMap<i32, i32>,                  // key <-> shm_id
    shmid_inner: BTreeMap<i32, Arc<Mutex<ShmInner>>>, // shm_id -> shm_inner
    pid_shmid_vaddr: BTreeMap<Pid, BiBTreeMap<i32, VirtAddr>>, // in specific process, shm_id <-> shm_start_addr
}

impl ShmManager {
    const fn new() -> Self {
        ShmManager {
            key_shmid: BiBTreeMap::new(),
            shmid_inner: BTreeMap::new(),
            pid_shmid_vaddr: BTreeMap::new(),
        }
    }

    // used by sys_shmget
    fn get_shmid_by_key(&self, key: i32) -> Option<i32> {
        self.key_shmid.get_by_key(&key).cloned()
    }

    fn get_shmid_by_index(&self, idx: usize) -> Option<i32> {
        self.shmid_inner.keys().nth(idx).copied()
    }

    // the only way to find shm_inner -- the data structure to maintain shm
    fn get_inner_by_shmid(&self, shmid: i32) -> Option<Arc<Mutex<ShmInner>>> {
        self.shmid_inner.get(&shmid).cloned()
    }

    // used by sys_shmdt
    fn get_shmid_by_vaddr(&self, pid: Pid, vaddr: VirtAddr) -> Option<i32> {
        self.pid_shmid_vaddr
            .get(&pid)
            .and_then(|map| map.get_by_value(&vaddr))
            .cloned()
    }

    fn get_shmids_by_pid(&self, pid: Pid) -> Option<Vec<i32>> {
        let map = self.pid_shmid_vaddr.get(&pid)?;
        let mut res = Vec::new();
        for key in map.forward.keys() {
            res.push(*key);
        }
        Some(res)
    }

    // used by garbage collection
    #[allow(dead_code)]
    fn find_vaddr_by_shmid(&self, pid: Pid, shmid: i32) -> Option<VirtAddr> {
        self.pid_shmid_vaddr
            .get(&pid)
            .and_then(|map| map.get_by_key(&shmid))
            .cloned()
    }

    // used by sys_shmget
    pub fn insert_key_shmid(&mut self, key: i32, shmid: i32) {
        self.key_shmid.insert(key, shmid);
    }

    // used by sys_shmat
    pub fn insert_shmid_inner(&mut self, shmid: i32, shm_inner: Arc<Mutex<ShmInner>>) {
        self.shmid_inner.insert(shmid, shm_inner);
    }

    // used by sys_shmat, aiming at garbage collection when called sys_shmdt
    pub fn insert_shmid_vaddr(&mut self, pid: Pid, shmid: i32, vaddr: VirtAddr) {
        // maintain the map 'shmid_vaddr'
        self.pid_shmid_vaddr
            .entry(pid)
            .or_insert_with(BiBTreeMap::new)
            .insert(shmid, vaddr);
    }

    /*
     * Garbage collection for shared memory:
     * 1. when the process call sys_shmdt, delete everything related to shmaddr,
     *   including map 'shmid_vaddr';
     * 2. when the last process detach the shared memory and this shared memory
     *   was specified with IPC_RMID, delete everything related to this shared memory,
     *   including all the 3 maps;
     * 3. when a process exit, delete everything related to this process, including 2
     *   maps: 'shmid_vaddr' and 'shmid_inner';
     *
     *
     * The attach between the process and the shared memory occurs in sys_shmat,
     *  and the detach occurs in sys_shmdt, or when the process exits.
     */

    /*
     * Note: all the below delete functions only delete the mapping between the shm_id and the shm_inner,
     *   but the shm_inner is not deleted or modifyed!
     */

    // called by shmdt
    pub fn remove_shmaddr(&mut self, pid: Pid, shmaddr: VirtAddr) {
        let mut empty: bool = false;
        if let Some(map) = self.pid_shmid_vaddr.get_mut(&pid) {
            map.remove_by_value(&shmaddr);
            empty = map.forward.is_empty();
        }
        if empty {
            self.pid_shmid_vaddr.remove(&pid);
        }
    }

    // called when a process exit
    pub fn remove_pid(&mut self, pid: Pid) {
        self.pid_shmid_vaddr.remove(&pid);
    }

    pub fn remove_shmid(&mut self, shmid: i32) {
        self.key_shmid.remove_by_value(&shmid);
        self.shmid_inner.remove(&shmid);
        // for map in self.pid_shmid_vaddr.values() {
        // assert!(map.get_by_key(&shmid).is_none());
        // }
    }

    fn max_index(&self) -> isize {
        self.shmid_inner
            .len()
            .checked_sub(1)
            .map(|idx| idx as isize)
            .unwrap_or(0)
    }

    fn build_shm_status_info(&self) -> ShmStatusInfo {
        let mut info = ShmStatusInfo {
            used_ids: self.shmid_inner.len() as i32,
            shm_tot: 0,
            shm_rss: 0,
            shm_swp: 0,
            swap_attempts: 0,
            swap_successes: 0,
        };

        for shm_inner in self.shmid_inner.values() {
            let shm_inner = shm_inner.lock();
            info.shm_tot += shm_inner.page_num as __kernel_ulong_t;
            if shm_inner.phys_pages.is_some() {
                info.shm_rss += shm_inner.page_num as __kernel_ulong_t;
            }
        }

        info
    }

    fn segment_count(&self) -> usize {
        self.shmid_inner.len()
    }

    fn total_pages(&self) -> usize {
        self.shmid_inner
            .values()
            .map(|shm_inner| shm_inner.lock().page_num)
            .sum()
    }

    fn build_proc_sysvipc_shm_snapshot(&self) -> Vec<u8> {
        let mut text = String::from(
            "       key      shmid perms      size  cpid  lpid nattch   uid   gid  cuid  cgid      atime      dtime      ctime       rss      swap\n",
        );

        for (&shmid, shm_inner) in &self.shmid_inner {
            let shm_inner = shm_inner.lock();
            let rss = if shm_inner.phys_pages.is_some() {
                shm_inner.page_num * PAGE_SIZE_4K
            } else {
                0
            };
            text.push_str(&format!(
                "{:10} {:10} {:5o} {:9} {:5} {:5} {:6} {:5} {:5} {:5} {:5} {:10} {:10} {:10} {:9} {:9}\n",
                shm_inner.shmid_ds.shm_perm.key,
                shmid,
                shm_inner.shmid_ds.shm_perm.mode & SHM_PERM_MASK,
                shm_inner.shmid_ds.shm_segsz,
                shm_inner.shmid_ds.shm_cpid,
                shm_inner.shmid_ds.shm_lpid,
                shm_inner.shmid_ds.shm_nattch,
                shm_inner.shmid_ds.shm_perm.uid,
                shm_inner.shmid_ds.shm_perm.gid,
                shm_inner.shmid_ds.shm_perm.cuid,
                shm_inner.shmid_ds.shm_perm.cgid,
                shm_inner.shmid_ds.shm_atime,
                shm_inner.shmid_ds.shm_dtime,
                shm_inner.shmid_ds.shm_ctime,
                rss,
                0,
            ));
        }

        text.into_bytes()
    }
}

fn build_proc_sysvipc_shm_line(shm_inner: &ShmInner) -> Vec<u8> {
    let rss = if shm_inner.phys_pages.is_some() {
        shm_inner.page_num * PAGE_SIZE_4K
    } else {
        0
    };
    format!(
        "{:10} {:10} {:5o} {:9} {:5} {:5} {:6} {:5} {:5} {:5} {:5} {:10} {:10} {:10} {:9} {:9}\n",
        shm_inner.shmid_ds.shm_perm.key,
        shm_inner.shmid,
        shm_inner.shmid_ds.shm_perm.mode & SHM_PERM_MASK,
        shm_inner.shmid_ds.shm_segsz,
        shm_inner.shmid_ds.shm_cpid,
        shm_inner.shmid_ds.shm_lpid,
        shm_inner.shmid_ds.shm_nattch,
        shm_inner.shmid_ds.shm_perm.uid,
        shm_inner.shmid_ds.shm_perm.gid,
        shm_inner.shmid_ds.shm_perm.cuid,
        shm_inner.shmid_ds.shm_perm.cgid,
        shm_inner.shmid_ds.shm_atime,
        shm_inner.shmid_ds.shm_dtime,
        shm_inner.shmid_ds.shm_ctime,
        rss,
        0,
    )
    .into_bytes()
}

lazy_static! {
    static ref SHM_MANAGER: Mutex<ShmManager> = Mutex::new(ShmManager::new());
}

fn refresh_proc_sysvipc_shm_snapshot() {
    let snapshot = SHM_MANAGER.lock().build_proc_sysvipc_shm_snapshot();
    update_proc_sysvipc_shm_snapshot(snapshot);
}

// called when a process exit, detach all the shmem related
pub fn clear_proc_shm(pid: Pid) {
    let mut shm_manager = SHM_MANAGER.lock();
    if let Some(shmids) = shm_manager.get_shmids_by_pid(pid) {
        for shmid in shmids {
            let shm_inner = shm_manager.get_inner_by_shmid(shmid).unwrap();
            let mut shm_inner = shm_inner.lock();
            shm_inner.detach_process(pid);

            if shm_inner.rmid && shm_inner.attach_count() == 0 {
                shm_manager.remove_shmid(shmid);
            }
        }
    }
    shm_manager.remove_pid(pid);
    drop(shm_manager);
    refresh_proc_sysvipc_shm_snapshot();
}

pub fn inherit_proc_shm(parent_pid: Pid, child_pid: Pid) {
    let mut shm_manager = SHM_MANAGER.lock();
    let Some(parent_map) = shm_manager.pid_shmid_vaddr.get(&parent_pid).cloned() else {
        return;
    };

    for (shmid, shmaddr) in parent_map.forward {
        let Some(shm_inner) = shm_manager.get_inner_by_shmid(shmid) else {
            continue;
        };
        let mut shm_inner = shm_inner.lock();
        let Some(va_range) = shm_inner.get_addr_range(parent_pid) else {
            continue;
        };
        shm_manager.insert_shmid_vaddr(child_pid, shmid, shmaddr);
        shm_inner.attach_process(child_pid, va_range);
    }

    drop(shm_manager);
    refresh_proc_sysvipc_shm_snapshot();
}

pub fn sys_shmget(key: i32, size: usize, shmflg: usize) -> LinuxResult<isize> {
    if shmflg & SHM_HUGETLB_FLAG != 0 {
        // 中文注释：当前内核没有 hugetlb shm 支持，直接按 Linux 的
        // “功能不存在/不支持”语义返回 `EINVAL`，避免误创建普通段。
        return Err(LinuxError::EINVAL);
    }

    if size < SHM_CTL_SHMMIN as usize || size > proc_shmctl_shmmax() {
        return Err(LinuxError::EINVAL);
    }

    let page_num = memory_addr::align_up_4k(size) / PAGE_SIZE_4K;
    if page_num == 0 {
        return Err(LinuxError::EINVAL);
    }

    let mode = shm_perm_mode_from_flags(shmflg);
    let mapping_flags = shm_mapping_flags_from_mode(mode);

    let curr = current();
    let ext = StarryTaskExt::of(&curr);
    let cur_pid = ext.thread.process().pid();
    let proc_data = ext.process_data();
    let euid = proc_data.euid.load(core::sync::atomic::Ordering::Relaxed);
    let egid = proc_data.egid.load(core::sync::atomic::Ordering::Relaxed);
    let mut shm_manager = SHM_MANAGER.lock();

    if key != IPC_PRIVATE {
        // This process has already created a shared memory segment with the same key
        if let Some(shmid) = shm_manager.get_shmid_by_key(key) {
            if shmflg & IPC_CREAT_FLAG != 0 && shmflg & IPC_EXCL_FLAG != 0 {
                return Err(LinuxError::EEXIST);
            }
            let shm_inner = shm_manager
                .get_inner_by_shmid(shmid)
                .ok_or(LinuxError::EINVAL)?;
            let mut shm_inner = shm_inner.lock();
            return shm_inner.try_update(size, mode, cur_pid);
        }
        if shmflg & IPC_CREAT_FLAG == 0 {
            return Err(LinuxError::ENOENT);
        }
    }

    // 中文注释：新建共享内存段时要同时检查段数量上限和总页数上限，
    // 否则 `shmget03` 这类 ENOSPC 用例会误创建成功，后续 cleanup 会非常慢。
    if shm_manager.segment_count() >= proc_shmctl_shmmni()
        || shm_manager
            .total_pages()
            .checked_add(page_num)
            .ok_or(LinuxError::ENOSPC)?
            > proc_shmctl_shmall()
    {
        return Err(LinuxError::ENOSPC);
    }

    // Create a new shm_inner
    let mut shmid_allocator = IPCID_ALLOCATOR.lock();
    let shmid = shmid_allocator.alloc();
    let shm_inner = Arc::new(Mutex::new(ShmInner::new(
        key,
        shmid,
        size,
        mapping_flags,
        mode,
        cur_pid,
        euid,
        egid,
    )));
    let snapshot_line = build_proc_sysvipc_shm_line(&shm_inner.lock());
    shm_manager.insert_key_shmid(key, shmid);
    shm_manager.insert_shmid_inner(shmid, shm_inner);
    drop(shm_manager);
    // 中文注释：`shmget03` 会连续创建上千个段，创建时只追加一行快照，
    // 避免每次都全量重建 `/proc/sysvipc/shm` 导致 setup 阶段近似 O(n^2)。
    append_proc_sysvipc_shm_snapshot_line(&snapshot_line);

    Ok(shmid as isize)
}

pub fn sys_shmat(shmid: i32, addr: usize, shmflg: u32) -> LinuxResult<isize> {
    let shm_inner = {
        let shm_manager = SHM_MANAGER.lock();
        shm_manager.get_inner_by_shmid(shmid).ok_or(LinuxError::EINVAL)?
    };
    let mut shm_inner = shm_inner.lock();
    let mut mapping_flags = shm_inner.mapping_flags;
    let shm_flg = ShmAtFlags::from_bits_truncate(shmflg);

    if shm_flg.contains(ShmAtFlags::SHM_RDONLY) {
        mapping_flags.remove(MappingFlags::WRITE);
    }
    let requested_mode = if shm_flg.contains(ShmAtFlags::SHM_RDONLY) {
        0o400
    } else {
        0o600
    };
    check_shm_access(&shm_inner.shmid_ds, requested_mode)?;

    let curr = current();
    let ext = StarryTaskExt::of(&curr);
    let pid = ext.thread.process().pid();
    let process_data = ext.process_data();
    let mut aspace = process_data.aspace.lock();

    let length = shm_inner.page_num * PAGE_SIZE_4K;

    // alloc the virtual address range
    assert!(shm_inner.get_addr_range(pid).is_none());
    let start_addr = if addr == 0 {
        aspace
            .find_free_area(
                aspace.base(),
                length,
                VirtAddrRange::new(aspace.base(), aspace.end()),
                PageSize::Size4K,
            )
            .ok_or(LinuxError::ENOMEM)?
    } else {
        if !shm_flg.contains(ShmAtFlags::SHM_RND) && addr % PAGE_SIZE_4K != 0 {
            return Err(LinuxError::EINVAL);
        }

        // 中文注释：`shmat(addr != NULL)` 需要优先尝试用户指定的地址；
        // 只有 `SHM_RND` 时才允许向下按 `SHMLBA` 粒度对齐。
        let requested = if shm_flg.contains(ShmAtFlags::SHM_RND) {
            let align = shmat_round_align(addr);
            addr / align * align
        } else {
            addr
        };
        let start_addr = VirtAddr::from(requested);
        if aspace
            .find_free_area(
                start_addr,
                length,
                VirtAddrRange::new(aspace.base(), aspace.end()),
                PageSize::Size4K,
            )
            != Some(start_addr)
        {
            return Err(LinuxError::EINVAL);
        }
        start_addr
    };
    let end_addr = VirtAddr::from(start_addr.as_usize() + length);
    let va_range = VirtAddrRange::new(start_addr, end_addr);

    let mut shm_manager = SHM_MANAGER.lock();
    shm_manager.insert_shmid_vaddr(pid, shm_inner.shmid, start_addr);
    info!(
        "Process {} alloc shm virt addr start: {:#x}, size: {}, mapping_flags: {:#x?}",
        pid,
        start_addr.as_usize(),
        length,
        mapping_flags
    );

    // map the virtual address range to the physical address
    if let Some(phys_pages) = shm_inner.phys_pages.clone() {
        // Another proccess has attached the shared memory
        aspace.map_shared(
            start_addr,
            length,
            mapping_flags,
            Some(phys_pages),
            PageSize::Size4K,
        )?;
    } else {
        // This is the first process to attach the shared memory
        let result = aspace.map_shared(start_addr, length, mapping_flags, None, PageSize::Size4K);

        match result {
            Ok(pages) => {
                info!(
                    "proc {} map shm addr: {:#x}, size: {}",
                    pid,
                    start_addr.as_usize(),
                    length
                );
                shm_inner.map_to_phys(pages);
            }
            Err(e) => {
                error!(
                    "proc {} map shm addr: {:#x}, size: {}, error: {:?}",
                    pid,
                    start_addr.as_usize(),
                    length,
                    e
                );
                return Err(LinuxError::ENOMEM);
            }
        }
    }

    shm_inner.attach_process(pid, va_range);
    drop(shm_manager);
    drop(shm_inner);
    refresh_proc_sysvipc_shm_snapshot();
    Ok(start_addr.as_usize() as isize)
}

pub fn sys_shmctl(shmid: i32, cmd: u32, buf: UserPtr<ShmidDs>) -> LinuxResult<isize> {
    if cmd == IPC_INFO {
        // 中文注释：`IPC_INFO` 回填的是 `struct shminfo`，不是 `shmid_ds`。
        *buf.cast::<ShmInfo>().get_as_mut()? = ShmInfo {
            shmmax: SHM_CTL_SHMMAX,
            shmmin: SHM_CTL_SHMMIN,
            shmmni: SHM_CTL_SHMMNI,
            shmseg: SHM_CTL_SHMSEG,
            shmall: SHM_CTL_SHMALL,
            unused1: 0,
            unused2: 0,
            unused3: 0,
            unused4: 0,
        };
        return Ok(0);
    }

    if cmd == SHM_INFO {
        let shm_manager = SHM_MANAGER.lock();
        *buf.cast::<ShmStatusInfo>().get_as_mut()? = shm_manager.build_shm_status_info();
        return Ok(shm_manager.max_index());
    }

    if cmd == SHM_STAT || cmd == SHM_STAT_ANY {
        if shmid < 0 {
            return Err(LinuxError::EINVAL);
        }
        let shm_manager = SHM_MANAGER.lock();
        let real_shmid = shm_manager
            .get_shmid_by_index(shmid as usize)
            .ok_or(LinuxError::EINVAL)?;
        let shm_inner = shm_manager
            .get_inner_by_shmid(real_shmid)
            .ok_or(LinuxError::EINVAL)?;
        drop(shm_manager);

        if let Some(shmid_ds) = nullable!(buf.get_as_mut())? {
            *shmid_ds = shm_inner.lock().shmid_ds;
        }
        return Ok(real_shmid as isize);
    }

    let shm_inner = {
        let shm_manager = SHM_MANAGER.lock();
        shm_manager
            .get_inner_by_shmid(shmid)
            .ok_or(LinuxError::EINVAL)?
    };
    let mut shm_inner = Some(shm_inner.lock());
    let mut changed = false;

    match cmd {
        IPC_SET => {
            let new_ds = *buf.get_as_mut()?;
            let shm_inner = shm_inner.as_mut().unwrap();
            shm_inner.shmid_ds.shm_perm.uid = new_ds.shm_perm.uid;
            shm_inner.shmid_ds.shm_perm.gid = new_ds.shm_perm.gid;
            // 中文注释：`IPC_SET` 只能改低 9 位权限，像 `SHM_LOCKED` 这样的状态位要保留。
            shm_inner.shmid_ds.shm_perm.mode =
                (shm_inner.shmid_ds.shm_perm.mode & !SHM_PERM_MASK)
                    | (new_ds.shm_perm.mode & SHM_PERM_MASK);
            shm_inner.shmid_ds.shm_ctime = current_time_seconds();
            changed = true;
            Ok(0)
        }
        IPC_STAT => {
            if let Some(shmid_ds) = nullable!(buf.get_as_mut())? {
                *shmid_ds = shm_inner.as_ref().unwrap().shmid_ds;
            }
            Ok(0)
        }
        IPC_RMID => {
            let remove_now = shm_inner.as_ref().unwrap().attach_count() == 0;
            shm_inner.as_mut().unwrap().shmid_ds.shm_ctime = current_time_seconds();
            if remove_now {
                drop(shm_inner.take());
                let mut shm_manager = SHM_MANAGER.lock();
                shm_manager.remove_shmid(shmid);
                remove_proc_sysvipc_shm_snapshot_shmid(shmid);
                changed = false;
            } else {
                shm_inner.as_mut().unwrap().rmid = true;
                changed = true;
            }
            Ok(0)
        }
        SHM_LOCK => {
            let shm_inner = shm_inner.as_mut().unwrap();
            shm_inner.shmid_ds.shm_perm.mode |= SHM_LOCKED;
            shm_inner.shmid_ds.shm_ctime = current_time_seconds();
            changed = true;
            Ok(0)
        }
        SHM_UNLOCK => {
            let shm_inner = shm_inner.as_mut().unwrap();
            shm_inner.shmid_ds.shm_perm.mode &= !SHM_LOCKED;
            shm_inner.shmid_ds.shm_ctime = current_time_seconds();
            changed = true;
            Ok(0)
        }
        _ => Err(LinuxError::EINVAL),
    }?;

    if let Some(shm_inner) = shm_inner {
        drop(shm_inner);
    }
    if changed {
        refresh_proc_sysvipc_shm_snapshot();
    }
    Ok(0)
}

pub fn sys_shmdt(shmaddr: usize) -> LinuxResult<isize> {
    let shmaddr = VirtAddr::from(shmaddr);

    let curr = current();
    let ext = StarryTaskExt::of(&curr);

    let pid = ext.thread.process().pid();
    let shmid = {
        let shm_manager = SHM_MANAGER.lock();
        shm_manager
            .get_shmid_by_vaddr(pid, shmaddr)
            .ok_or(LinuxError::EINVAL)?
    };

    let shm_inner = {
        let shm_manager = SHM_MANAGER.lock();
        shm_manager
            .get_inner_by_shmid(shmid)
            .ok_or(LinuxError::EINVAL)?
    };
    let mut shm_inner = shm_inner.lock();
    let va_range = shm_inner.get_addr_range(pid).ok_or(LinuxError::EINVAL)?;

    let mut aspace = ext.process_data().aspace.lock();
    aspace.unmap(va_range.start, va_range.size())?;
    axhal::arch::flush_tlb(None);

    let mut shm_manager = SHM_MANAGER.lock();
    shm_manager.remove_shmaddr(pid, shmaddr);
    shm_inner.detach_process(pid);

    if shm_inner.rmid && shm_inner.attach_count() == 0 {
        shm_manager.remove_shmid(shmid);
    }
    drop(shm_inner);
    drop(shm_manager);
    refresh_proc_sysvipc_shm_snapshot();

    Ok(0)
}
