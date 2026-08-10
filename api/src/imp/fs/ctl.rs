use core::{
    ffi::{c_char, c_int, c_void},
    mem::offset_of,
    sync::atomic::Ordering,
    time::Duration,
};

use alloc::{
    ffi::CString,
    sync::Arc,
};
use axerrno::{LinuxError, LinuxResult};
use axfs_ng::FS_CONTEXT;
use axfs_ng_vfs::{DeviceId, Metadata, MetadataUpdate, NodePermission, NodeType, path::Path};
use axhal::time::wall_time;
use chrono::{Datelike, Timelike};
use linux_raw_sys::{
    general::{
        AT_EMPTY_PATH, AT_FDCWD, AT_REMOVEDIR, POSIX_FADV_DONTNEED, POSIX_FADV_NOREUSE,
        POSIX_FADV_NORMAL, POSIX_FADV_RANDOM, POSIX_FADV_SEQUENTIAL, POSIX_FADV_WILLNEED,
        UTIME_NOW, UTIME_OMIT, linux_dirent64, termios, timespec,
    },
    ioctl::{FIONREAD, TCGETS, TCSETS, TCSETSF, TCSETSW, TIOCINQ, TIOCGPGRP, TIOCGWINSZ, TIOCSPGRP, TIOCSWINSZ},
    ioctl::{BLKGETSIZE, BLKGETSIZE64, BLKRAGET, BLKRASET, BLKROGET, BLKROSET},
    loop_device::{LOOP_CLR_FD, LOOP_GET_STATUS, LOOP_SET_FD, LOOP_SET_STATUS},
};
use starry_core::page_cache::invalidate_file_page_cache;
use starry_core::{
    task::{StarryTaskExt, current, current_umask},
    vfs::dev,
};

use crate::{
    file::{
        Directory, DevTty, FileLike, Stdin, Stdout, UnixSocket, cast_file_like_to_device,
        get_file_like, register_special_file_rdev, resolve_at, with_fs,
    },
    imp::fs::mount::is_mount_readonly,
    ptr::{UserConstPtr, UserPtr, nullable},
    sys_geteuid, sys_getegid,
    time::TimeValueLike,
};

#[repr(C)]
#[allow(non_camel_case_types, dead_code)]
struct rtc_time {
    tm_sec: c_int,
    tm_min: c_int,
    tm_hour: c_int,
    tm_mday: c_int,
    tm_mon: c_int,
    tm_year: c_int,
    tm_wday: c_int,
    tm_yday: c_int,
    tm_isdst: c_int,
}

const TTY_NCCS: usize = 19;
const VINTR: usize = 0;
const VQUIT: usize = 1;
const VERASE: usize = 2;
const VKILL: usize = 3;
const VEOF: usize = 4;
const VTIME: usize = 5;
const VMIN: usize = 6;
const VSTART: usize = 8;
const VSTOP: usize = 9;
const VSUSP: usize = 10;
const VREPRINT: usize = 12;
const VDISCARD: usize = 13;
const VWERASE: usize = 14;
const VLNEXT: usize = 15;

const BRKINT: u32 = 0x0000_0002;
const ICRNL: u32 = 0x0000_0100;
const IXON: u32 = 0x0000_0400;
const IMAXBEL: u32 = 0x0000_2000;
const OPOST: u32 = 0x0000_0001;
const ONLCR: u32 = 0x0000_0004;
const CS8: u32 = 0x0000_0030;
const CREAD: u32 = 0x0000_0080;
const ISIG: u32 = 0x0000_0001;
const ICANON: u32 = 0x0000_0002;
const ECHO: u32 = 0x0000_0008;
const ECHOE: u32 = 0x0000_0010;
const ECHOK: u32 = 0x0000_0020;
const ECHOCTL: u32 = 0x0000_0200;
const ECHOKE: u32 = 0x0000_0800;
const IEXTEN: u32 = 0x0000_8000;
const B38400: u32 = 15;

#[repr(C)]
#[derive(Clone, Copy)]
struct tty_winsize {
    ws_row: u16,
    ws_col: u16,
    ws_xpixel: u16,
    ws_ypixel: u16,
}

#[derive(Clone, Copy)]
struct ConsoleTtyState {
    termios: termios,
    winsize: tty_winsize,
}

const fn default_tty_cc() -> [u8; TTY_NCCS] {
    let mut cc = [0; TTY_NCCS];
    cc[VINTR] = 3;
    cc[VQUIT] = 28;
    cc[VERASE] = 127;
    cc[VKILL] = 21;
    cc[VEOF] = 4;
    cc[VTIME] = 0;
    cc[VMIN] = 1;
    cc[VSTART] = 17;
    cc[VSTOP] = 19;
    cc[VSUSP] = 26;
    cc[VREPRINT] = 18;
    cc[VDISCARD] = 15;
    cc[VWERASE] = 23;
    cc[VLNEXT] = 22;
    cc
}

impl ConsoleTtyState {
    const fn new() -> Self {
        Self {
            // 中文注释：这里给一个接近 Linux 默认 console 的“温和初值”，
            // 让 `tcgetattr()`/`tcsetattr()` 能正常围绕它做 raw 模式切换。
            termios: termios {
                c_iflag: BRKINT | ICRNL | IXON | IMAXBEL,
                c_oflag: OPOST | ONLCR,
                c_cflag: B38400 | CS8 | CREAD,
                c_lflag: ISIG | ICANON | ECHO | ECHOE | ECHOK | ECHOCTL | ECHOKE | IEXTEN,
                c_line: 0,
                c_cc: default_tty_cc(),
            },
            // 中文注释：先给固定窗口大小，至少让 `vim`/`less` 这类全屏程序
            // 能拿到一个合理的 rows/cols，不至于直接把界面算坏。
            winsize: tty_winsize {
                ws_row: 24,
                ws_col: 80,
                ws_xpixel: 0,
                ws_ypixel: 0,
            },
        }
    }
}

static CONSOLE_TTY_STATE: axsync::Mutex<ConsoleTtyState> =
    axsync::Mutex::new(ConsoleTtyState::new());

/// The ioctl() system call manipulates the underlying device parameters
/// of special files.
///
/// # Arguments
/// * `fd` - The file descriptor
/// * `op` - The request code. It is of type unsigned long in glibc and BSD,
///   and of type int in musl and other UNIX systems.
/// * `argp` - The argument to the request. It is a pointer to a memory location
pub fn sys_ioctl(fd: i32, op: usize, argp: UserPtr<c_void>) -> LinuxResult<isize> {
    let f = get_file_like(fd)?;

    if let Ok(pipe) = f.clone().into_any().downcast::<crate::file::Pipe>() {
        let op = op as u32;
        // pipe 只支持少数通用 ioctl，其余（含终端类 TCGETS/TIOCGWINSZ 等）
        // 一律返回 ENOTTY，让 isatty()/ls 等正确判断"不是终端"。
        match op {
            _ if op == FIONREAD || op == TIOCINQ => {
                *argp.cast::<i32>().get_as_mut()? = pipe.available_read_len() as i32;
                return Ok(0);
            }
            // FIONBIO: cargo/rustc 在 spawn 子进程时会用这个设 pipe 为非阻塞，
            // 虽类型字节是 'T'，但不能当终端 ioctl 挡掉。
            0x5421 /* FIONBIO */ => {
                return Ok(0);
            }
            _ => return Err(LinuxError::ENOTTY),
        }
    }

    if f.clone().into_any().is::<Stdin>() || f.clone().into_any().is::<Stdout>() || f.clone().into_any().is::<DevTty>() {
        let op = op as u32;
        match op {
            _ if op == TCGETS => {
                *argp.cast::<termios>().get_as_mut()? = CONSOLE_TTY_STATE.lock().termios;
                return Ok(0);
            }
            _ if matches!(op, TCSETS | TCSETSW | TCSETSF) => {
                // 中文注释：这里不实现真正的 line discipline，只保存用户态设置，
                // 这样 `vim` 可以先 `TCGETS`，再基于返回值切 raw 模式，再恢复。
                let t = *argp.cast::<termios>().get_as_mut()?;
                // 把输入标志位同步给 StdinRaw，让 raw 模式下按键字节能原样透传，
                // cooked 模式下仍按 ICRNL 把 Enter(\r) 转成 \n。
                crate::file::CONSOLE_INPUT_FLAGS.store(t.c_iflag, Ordering::Relaxed);
                CONSOLE_TTY_STATE.lock().termios = t;
                return Ok(0);
            }
            _ if op == TIOCGWINSZ => {
                *argp.cast::<tty_winsize>().get_as_mut()? = CONSOLE_TTY_STATE.lock().winsize;
                return Ok(0);
            }
            _ if op == TIOCSWINSZ => {
                CONSOLE_TTY_STATE.lock().winsize = *argp.cast::<tty_winsize>().get_as_mut()?;
                return Ok(0);
            }
            _ if op == FIONREAD || op == TIOCINQ => {
                // 中文注释：当前 console 输入没有单独的内核态队列长度接口，
                // 先返回 0，让依赖该 ioctl 的用户态走保守分支。
                *argp.cast::<i32>().get_as_mut()? = 0;
                return Ok(0);
            }
            _ if matches!(op, TIOCGPGRP | TIOCSPGRP) => {
                // 中文注释：当前标准输入输出只是直接连到控制台读写，并没有真正的
                // tty 前台进程组状态。这里如果假装 ioctl 成功但又不回填 pgrp，
                // shell 会误判“自己不在前台”，随后不断给自己的进程组发送 SIGTTIN。
                // 返回 ENOTTY 后，用户态会退化到“无 job control”的兼容分支。
                return Err(LinuxError::ENOTTY);
            }
            _ => return Ok(0),
        }
    }

    let device = cast_file_like_to_device(f).ok_or(LinuxError::ENOTTY)?;
    let ops = device.inner().as_any();

    if ops.downcast_ref::<dev::Rtc>().is_some() {
        let wall = chrono::DateTime::from_timestamp_nanos(axhal::time::wall_time_nanos() as _);
        *argp.cast::<rtc_time>().get_as_mut()? = rtc_time {
            tm_sec: wall.second() as _,
            tm_min: wall.minute() as _,
            tm_hour: wall.hour() as _,
            tm_mday: wall.day() as _,
            tm_mon: wall.month0() as _,
            tm_year: (wall.year() - 1900) as _,
            tm_wday: 0,
            tm_yday: 0,
            tm_isdst: 0,
        };
    } else if let Some(device) = ops.downcast_ref::<dev::LoopDevice>() {
        match op as u32 {
            LOOP_SET_FD => {
                let fd = argp.address().as_usize() as i32;
                if fd < 0 {
                    return Err(LinuxError::EBADF);
                }
                let f = get_file_like(fd)?;
                let Ok(file) = f.into_any().downcast::<crate::file::File>() else {
                    return Err(LinuxError::EINVAL);
                };
                let mut guard = device.file.lock();
                if guard.is_some() {
                    return Err(LinuxError::EBUSY);
                }
                *guard = Some(file.clone_inner());
            }
            LOOP_CLR_FD => {
                let mut guard = device.file.lock();
                if guard.is_none() {
                    return Err(LinuxError::ENXIO);
                }
                *guard = None;
            }
            LOOP_GET_STATUS => {
                device.get_info(argp.cast().get_as_mut()?)?;
            }
            LOOP_SET_STATUS => {
                device.set_info(argp.cast().get_as_mut()?)?;
            }
            // TODO: the following should apply to any block devices
            BLKGETSIZE | BLKGETSIZE64 => {
                let file = device.clone_file()?;
                let sectors = file.lock().inner().len()? / 512;
                if op as u32 == BLKGETSIZE {
                    *argp.cast::<u32>().get_as_mut()? = sectors as u32;
                } else {
                    *argp.cast::<u64>().get_as_mut()? = sectors * 512;
                }
            }
            BLKROGET => {
                *argp.cast::<u32>().get_as_mut()? = device.ro.load(Ordering::Relaxed) as u32;
            }
            BLKROSET => {
                let ro = *argp.cast::<u32>().get_as_mut()?;
                if ro != 0 && ro != 1 {
                    return Err(LinuxError::EINVAL);
                }
                device.ro.store(ro != 0, Ordering::Relaxed);
            }
            BLKRAGET => {
                *argp.cast::<u64>().get_as_mut()? = device.ra.load(Ordering::Relaxed) as u64;
            }
            BLKRASET => {
                device
                    .ra
                    .store(argp.address().as_usize() as _, Ordering::Relaxed);
            }
            _ => {
                warn!("unknown ioctl for loop device: {op}");
                return Err(LinuxError::ENOTTY);
            }
        }
    }

    Ok(0)
}

pub fn sys_chdir(path: UserConstPtr<c_char>) -> LinuxResult<isize> {
    let path = path.get_as_str()?;
    debug!("sys_chdir <= path: {}", path);

    let mut fs = FS_CONTEXT.lock();
    let entry = fs.resolve(path)?;

    let metadata = entry.metadata()?;
    check_chdir_perm(
        metadata.node_type,
        metadata.uid,
        metadata.gid,
        metadata.mode.bits(),
    )?;
    fs.set_current_dir(entry)?;
    Ok(0)
}

pub fn sys_fchdir(dirfd: i32) -> LinuxResult<isize> {
    debug!("sys_fchdir <= dirfd: {}", dirfd);

    let dir = Directory::from_fd(dirfd)?;
    let stat = dir.stat()?;
    check_chdir_perm(
        NodeType::Directory,
        stat.uid,
        stat.gid,
        stat.mode as u16,
    )?;

    let entry = with_fs(dirfd, |fs| Ok(fs.current_dir().clone()))?;
    FS_CONTEXT.lock().set_current_dir(entry)?;
    Ok(0)
}

fn check_chdir_perm(node_type: NodeType, uid: u32, gid: u32, mode_bits: u16) -> LinuxResult<()> {
    if node_type != NodeType::Directory {
        return Err(LinuxError::ENOTDIR);
    }

    let euid = sys_geteuid()? as u32;
    if euid == 0 {
        return Ok(());
    }

    let egid = sys_getegid()? as u32;
    let check_bits = if euid == uid {
        NodePermission::OWNER_EXEC.bits()
    } else if egid == gid {
        NodePermission::GROUP_EXEC.bits()
    } else {
        NodePermission::OTHER_EXEC.bits()
    };

    // 中文注释：进入目录需要搜索权限，也就是对应身份下的执行位。
    if (mode_bits & check_bits) == 0 {
        return Err(LinuxError::EACCES);
    }
    Ok(())
}

#[cfg(target_arch = "x86_64")]
pub fn sys_mkdir(path: UserConstPtr<c_char>, mode: u32) -> LinuxResult<isize> {
    sys_mkdirat(AT_FDCWD, path, mode)
}

pub fn sys_mkdirat(dirfd: i32, path: UserConstPtr<c_char>, mode: u32) -> LinuxResult<isize> {
    const ST_RDONLY: u32 = 1;

    let mode = mode & !current_umask();

    let path = path.get_as_str()?;
    let mode = NodePermission::from_bits(mode as u16).ok_or(LinuxError::EINVAL)?;
    let owner = (sys_geteuid()? as u32, sys_getegid()? as u32);

    with_fs(dirfd, |fs| {
        let (parent, name) = fs.resolve_nonexistent(Path::new(path))?;
        let fs_stat = parent.filesystem().stat()?;
        if (fs_stat.mount_flags & ST_RDONLY != 0) || is_mount_readonly(&parent) {
            return Err(LinuxError::EROFS);
        }

        // 中文注释：`resolve_nonexistent()` 只负责把路径拆成父目录和末段名称，
        // 并不会真的检查末段名字是否已经存在。这里显式补一次 lookup，
        // 否则对 ext4 上已存在目录再次 mkdir 时，会错误落到 create 路径，
        // 最终把重复目录项写进目录枚举结果里。
        match parent.lookup_no_follow(name) {
            Ok(_) => return Err(LinuxError::EEXIST),
            Err(LinuxError::ENOENT) => {}
            Err(err) => return Err(err),
        }

        let dir = parent.create(name, NodeType::Directory, mode)?;
        // 中文注释：新建目录的 owner 需要记成当前进程的 euid/egid，
        // 否则非 root 降权后创建的目录会错误地仍属 root，后续 chmod/chown 会被 EPERM 卡住。
        dir.update_metadata(MetadataUpdate {
            // 中文注释：有些底层文件系统在 create 阶段只保留 0o777 普通权限位，
            // 这里补一次 mode 回写，确保 sticky/setgid 这类特殊位不会被吃掉。
            mode: Some(mode),
            owner: Some(owner),
            ..Default::default()
        })?;
        Ok(0)
    })
}

pub fn sys_mknodat(
    dirfd: i32,
    path: UserConstPtr<c_char>,
    mode: u32,
    dev: u32,
) -> LinuxResult<isize> {
    use linux_raw_sys::general::{S_IFIFO, S_IFCHR, S_IFBLK, S_IFREG, S_IFDIR};
    
    let path_str = path.get_as_str()?;
    let file_type = mode & 0o170000;
    let perm = (mode & !current_umask() & 0o7777) as u16;
    
    let node_type = match file_type {
        S_IFIFO => NodeType::Fifo,
        S_IFREG | 0 => NodeType::RegularFile,
        S_IFCHR => NodeType::CharacterDevice,
        S_IFBLK => NodeType::BlockDevice,
        S_IFDIR => return Err(LinuxError::EINVAL),
        _ => return Err(LinuxError::EINVAL),
    };
    
    let permission = NodePermission::from_bits(perm).ok_or(LinuxError::EINVAL)?;
    
    with_fs(dirfd, |fs| {
        // 中文注释：mknodat 需要和 openat/mkdirat 一样遵循 dirfd + 路径解析语义，
        // 不能直接把 path 当作 current_dir 下的单层名字。
        let (dir, name) = fs.resolve_nonexistent(Path::new(path_str))?;
        let entry = dir.create(name, node_type, permission)?;
        entry.update_metadata(MetadataUpdate {
            owner: Some((sys_geteuid()? as u32, sys_getegid()? as u32)),
            ..Default::default()
        })?;
        if matches!(node_type, NodeType::CharacterDevice | NodeType::BlockDevice) {
            // 中文注释：当前通用 VFS 的 `create + update_metadata` 还不能直接写入 rdev，
            // 这里先把 mknod 传入的设备号按 inode 记录下来，供 stat/statx 回填。
            register_special_file_rdev(&entry.metadata()?, DeviceId(dev as u64));
        }
        Ok(0)
    })
}

// Directory buffer for getdents64 syscall
struct DirBuffer<'a> {
    buf: &'a mut [u8],
    offset: usize,
}

impl<'a> DirBuffer<'a> {
    fn new(buf: &'a mut [u8]) -> Self {
        Self { buf, offset: 0 }
    }

    fn remaining_space(&self) -> usize {
        self.buf.len().saturating_sub(self.offset)
    }

    fn write_entry(&mut self, d_ino: u64, d_off: i64, d_type: NodeType, name: &[u8]) -> bool {
        const NAME_OFFSET: usize = offset_of!(linux_dirent64, d_name);

        let len = NAME_OFFSET + name.len() + 1;
        // alignment
        let len = len.next_multiple_of(align_of::<linux_dirent64>());
        if self.remaining_space() < len {
            return false;
        }

        unsafe {
            let entry_ptr = self.buf.as_mut_ptr().add(self.offset);
            entry_ptr.cast::<linux_dirent64>().write(linux_dirent64 {
                d_ino,
                d_off,
                d_reclen: len as _,
                d_type: d_type as _,
                d_name: Default::default(),
            });

            let name_ptr = entry_ptr.add(NAME_OFFSET);
            name_ptr.copy_from_nonoverlapping(name.as_ptr(), name.len());
            name_ptr.add(name.len()).write(0);
        }

        self.offset += len;
        true
    }
}

pub fn sys_getdents64(fd: i32, buf: UserPtr<u8>, len: usize) -> LinuxResult<isize> {
    let buf = buf.get_as_mut_slice(len)?;
    debug!(
        "sys_getdents64 <= fd: {}, buf: {:p}, len: {}",
        fd,
        buf.as_ptr(),
        buf.len()
    );

    let mut buffer = DirBuffer::new(buf);

    let dir = Directory::from_fd(fd)?;

    if dir.removed.load(Ordering::Acquire) {
        return Err(LinuxError::ENOENT);
    }

    let mut dir_offset = dir.offset.lock();

    if *dir_offset == 0 {
        let entry = dir.inner().entry();
        if let Some(parent_dir) = entry.parent() {
            let parent_node = parent_dir.as_dir().map_err(|_| LinuxError::ENOTDIR)?;
            if parent_node.lookup(entry.name()).is_err() {
                dir.removed.store(true, Ordering::Release);
                return Err(LinuxError::ENOENT);
            }
        }
    }

    let mut has_remaining = false;

    dir.inner()
        .read_dir(*dir_offset, &mut |name: &str, ino, node_type, offset| {
            has_remaining = true;
            if !buffer.write_entry(ino, offset as _, node_type, name.as_bytes()) {
                return false;
            }
            *dir_offset = offset;
            true
        })?;

    if has_remaining && buffer.offset == 0 {
        return Err(LinuxError::EINVAL);
    }

    Ok(buffer.offset as _)
}

/// create a link from new_path to old_path
/// old_path: old file path
/// new_path: new file path
/// flags: link flags
/// return value: return 0 when success, else return -1.
pub fn sys_linkat(
    old_dirfd: c_int,
    old_path: UserConstPtr<c_char>,
    new_dirfd: c_int,
    new_path: UserConstPtr<c_char>,
    flags: u32,
) -> LinuxResult<isize> {
    const ST_RDONLY: u32 = 1;
    
    let old_path = nullable!(old_path.get_as_str())?;
    let new_path = new_path.get_as_str()?;
    debug!(
        "sys_linkat <= old_dirfd: {}, old_path: {:?}, new_dirfd: {}, new_path: {}, flags: {}",
        old_dirfd, old_path, new_dirfd, new_path, flags
    );

    if new_path.is_empty() {
        return Err(LinuxError::ENOENT);
    }

    if flags != 0 {
        warn!("Unsupported flags: {flags}");
    }

    let old = resolve_at(old_dirfd, old_path, flags)?
        .into_file()
        .ok_or(LinuxError::EBADF)?;
    if old.is_dir() {
        return Err(LinuxError::EPERM);
    }
    
    let (new_dir, new_name) = with_fs(new_dirfd, |fs| fs.resolve_nonexistent(new_path.into()))?;

    match new_dir.lookup_no_follow(new_name) {
        Ok(_) => return Err(LinuxError::EEXIST),
        Err(LinuxError::ENOENT) => {}
        Err(err) => return Err(err),
    }

    if !Arc::ptr_eq(&old.mountpoint(), &new_dir.mountpoint()) {
        return Err(LinuxError::EXDEV);
    }
    
    let new_fs_stat = new_dir.filesystem().stat()?;
    if new_fs_stat.mount_flags & ST_RDONLY != 0 {
        return Err(LinuxError::EROFS);
    }
    
    if crate::imp::fs::mount::is_mount_readonly(&new_dir) {
        return Err(LinuxError::EROFS);
    }

    let euid = crate::sys_geteuid()? as u32;
    let new_dir_meta = new_dir.metadata()?;
    if euid != 0 {
        let mode = new_dir_meta.mode;
        let uid = new_dir_meta.uid;
        let gid = new_dir_meta.gid;
        let egid = crate::sys_getegid()? as u32;
        use axfs_ng_vfs::NodePermission;
        let write_ok = (uid == euid && mode.contains(NodePermission::OWNER_WRITE))
            || (gid == egid && mode.contains(NodePermission::GROUP_WRITE))
            || mode.contains(NodePermission::OTHER_WRITE);
        let exec_ok = (uid == euid && mode.contains(NodePermission::OWNER_EXEC))
            || (gid == egid && mode.contains(NodePermission::GROUP_EXEC))
            || mode.contains(NodePermission::OTHER_EXEC);
        if !write_ok || !exec_ok {
            return Err(LinuxError::EACCES);
        }
    }

    new_dir.link(new_name, &old)?;
    Ok(0)
}

pub fn sys_link(
    old_path: UserConstPtr<c_char>,
    new_path: UserConstPtr<c_char>,
) -> LinuxResult<isize> {
    sys_linkat(AT_FDCWD, old_path, AT_FDCWD, new_path, 0)
}

fn gid_matches(file_gid: u32) -> bool {
    let curr = current();
    let proc_data = StarryTaskExt::of(&curr).process_data();
    let egid = proc_data.egid.load(Ordering::Relaxed);
    egid == file_gid
        || proc_data
            .supplementary_gids
            .read()
            .iter()
            .any(|gid| *gid == file_gid)
}

fn check_dir_write_search_perm(meta: &Metadata) -> LinuxResult<()> {
    let euid = sys_geteuid()? as u32;
    if euid == 0 {
        return Ok(());
    }

    let (write_bit, exec_bit) = if euid == meta.uid {
        (NodePermission::OWNER_WRITE, NodePermission::OWNER_EXEC)
    } else if gid_matches(meta.gid) {
        (NodePermission::GROUP_WRITE, NodePermission::GROUP_EXEC)
    } else {
        (NodePermission::OTHER_WRITE, NodePermission::OTHER_EXEC)
    };

    // 中文注释：删除目录项需要父目录同时具备写权限和搜索权限。
    if !meta.mode.contains(write_bit) || !meta.mode.contains(exec_bit) {
        return Err(LinuxError::EACCES);
    }
    Ok(())
}

fn check_sticky_delete_perm(parent_meta: &Metadata, target_meta: &Metadata) -> LinuxResult<()> {
    let euid = sys_geteuid()? as u32;
    if euid == 0
        || !parent_meta.mode.contains(NodePermission::STICKY)
        || euid == parent_meta.uid
        || euid == target_meta.uid
    {
        return Ok(());
    }
    Err(LinuxError::EPERM)
}

fn is_dot_path(path: &str) -> bool {
    let trimmed = path.trim_end_matches('/');
    trimmed == "." || trimmed.ends_with("/.")
}

/// remove link of specific file (can be used to delete file)
/// dir_fd: the directory of link to be removed
/// path: the name of link to be removed
/// flags: can be 0 or AT_REMOVEDIR
/// return 0 when success, else return -1
pub fn sys_unlinkat(dirfd: i32, path: UserConstPtr<c_char>, flags: usize) -> LinuxResult<isize> {
    let path = path.get_as_str()?;

    debug!(
        "sys_unlinkat <= dirfd: {}, path: {:?}, flags: {}",
        dirfd, path, flags
    );

    if flags != 0 && flags != AT_REMOVEDIR as usize {
        return Err(LinuxError::EINVAL);
    }
    if path.is_empty() {
        return Err(LinuxError::ENOENT);
    }
    let remove_dir = flags == AT_REMOVEDIR as usize;
    if remove_dir && is_dot_path(path) {
        return Err(LinuxError::EINVAL);
    }

    if !remove_dir && UnixSocket::unlink_path(path) {
        return Ok(0);
    }

    let result = with_fs(dirfd, |fs| {
        let entry = fs.resolve_no_follow(Path::new(path))?;

        if remove_dir {
            if !entry.is_dir() {
                return Err(LinuxError::ENOTDIR);
            }
        } else if entry.is_dir() {
            return Err(LinuxError::EISDIR);
        }

        let parent = entry.parent().ok_or(if remove_dir {
            LinuxError::EBUSY
        } else {
            LinuxError::EISDIR
        })?;

        // 中文注释：被挂载占用的目录作为 mount point 时，rmdir 应返回 `EBUSY`。
        if remove_dir && !Arc::ptr_eq(entry.mountpoint(), parent.mountpoint()) {
            return Err(LinuxError::EBUSY);
        }

        let fs_stat = parent.filesystem().stat()?;
        if (fs_stat.mount_flags & 1 != 0) || is_mount_readonly(&parent) {
            return Err(LinuxError::EROFS);
        }

        let parent_meta = parent.metadata()?;
        check_dir_write_search_perm(&parent_meta)?;
        let entry_meta = entry.metadata()?;
        check_sticky_delete_perm(&parent_meta, &entry_meta)?;

        parent.unlink(entry.name(), remove_dir)?;
        if !remove_dir && entry_meta.node_type == NodeType::RegularFile {
            invalidate_file_page_cache(entry_meta.device, entry_meta.inode);
        }
        Ok(0)
    });
    result
}

#[cfg(target_arch = "x86_64")]
pub fn sys_rmdir(path: UserConstPtr<c_char>) -> LinuxResult<isize> {
    sys_unlinkat(AT_FDCWD, path, AT_REMOVEDIR as _)
}

pub fn sys_unlink(path: UserConstPtr<c_char>) -> LinuxResult<isize> {
    sys_unlinkat(AT_FDCWD, path, 0)
}

pub fn sys_getcwd(buf: UserPtr<u8>, size: isize) -> LinuxResult<isize> {
    let size: usize = size.try_into().map_err(|_| LinuxError::EFAULT)?;
    if size == 0 {
        return Err(LinuxError::ERANGE);
    }
    if buf.is_null() {
        return Err(LinuxError::ERANGE);
    }
    
    let buf = buf.get_as_mut_slice(size)?;

    let cwd = FS_CONTEXT.lock().current_dir().absolute_path()?;
    debug!("sys_getcwd => cwd: {}", cwd);

    let cwd = CString::new(cwd.as_str()).map_err(|_| LinuxError::EINVAL)?;
    let cwd = cwd.as_bytes_with_nul();

    if cwd.len() <= buf.len() {
        buf[..cwd.len()].copy_from_slice(cwd);
        // 中文注释：`getcwd(2)` 的系统调用返回值是写入用户缓冲区的字节数，
        // 不是用户缓冲区地址。glibc 会据此再做自己的封装转换。
        Ok(cwd.len() as _)
    } else {
        Err(LinuxError::ERANGE)
    }
}

#[cfg(target_arch = "x86_64")]
pub fn sys_symlink(
    target: UserConstPtr<c_char>,
    linkpath: UserConstPtr<c_char>,
) -> LinuxResult<isize> {
    sys_symlinkat(target, AT_FDCWD, linkpath)
}

pub fn sys_symlinkat(
    target: UserConstPtr<c_char>,
    new_dirfd: i32,
    linkpath: UserConstPtr<c_char>,
) -> LinuxResult<isize> {
    let target = target.get_as_str()?;
    let linkpath = linkpath.get_as_str()?;

    with_fs(new_dirfd, |fs| {
        fs.symlink(target, linkpath)?;
        Ok(0)
    })
}

#[cfg(target_arch = "x86_64")]
pub fn sys_readlink(
    path: UserConstPtr<c_char>,
    buf: UserPtr<u8>,
    size: usize,
) -> LinuxResult<isize> {
    sys_readlinkat(AT_FDCWD, path, buf, size)
}

pub fn sys_readlinkat(
    dirfd: i32,
    path: UserConstPtr<c_char>,
    buf: UserPtr<u8>,
    size: usize,
) -> LinuxResult<isize> {
    if size == 0 {
        // 中文注释：Linux 规定 `readlinkat()` 在 `bufsiz == 0` 时直接返回 `EINVAL`，
        // 不能像“空读”那样成功返回 0；`readlinkat02` 会专门检查这一点。
        return Err(LinuxError::EINVAL);
    }
    let path = path.get_as_str()?;
    let buf = buf.get_as_mut_slice(size)?;

    with_fs(dirfd, |fs| {
        let entry = fs.resolve_no_follow(path)?;
        let link = entry.read_link()?;
        let read = size.min(link.len());
        buf[..read].copy_from_slice(&link.as_bytes()[..read]);
        Ok(read as isize)
    })
}

#[cfg(target_arch = "x86_64")]
pub fn sys_chown(path: UserConstPtr<c_char>, uid: u32, gid: u32) -> LinuxResult<isize> {
    sys_fchownat(AT_FDCWD, path, uid, gid, 0)
}
#[cfg(target_arch = "x86_64")]
pub fn sys_lchown(path: UserConstPtr<c_char>, uid: u32, gid: u32) -> LinuxResult<isize> {
    use linux_raw_sys::general::AT_SYMLINK_NOFOLLOW;
    sys_fchownat(AT_FDCWD, path, uid, gid, AT_SYMLINK_NOFOLLOW)
}

pub fn sys_fchown(fd: i32, uid: u32, gid: u32) -> LinuxResult<isize> {
    sys_fchownat(fd, 0.into(), uid, gid, AT_EMPTY_PATH)
}

pub fn sys_fchownat(
    dirfd: i32,
    path: UserConstPtr<c_char>,
    uid: u32,
    gid: u32,
    flags: u32,
) -> LinuxResult<isize> {
    const ST_RDONLY: u32 = 1;
    
    let path = nullable!(path.get_as_str())?;
    let euid = sys_geteuid()? as u32;
    let egid = sys_getegid()? as u32;
    let no_change_uid = u32::MAX;
    let no_change_gid = u32::MAX;
    
    let file = resolve_at(dirfd, path, flags)?;
    let file_stat = file.stat()?;
    
    debug!("sys_fchownat <= euid={}, egid={}, uid={}, gid={}, file_uid={}, file_gid={}",
        euid, egid, uid, gid, file_stat.uid, file_stat.gid);
    
    let loc = file.into_file().ok_or(LinuxError::EBADF)?;
    
    if uid != no_change_uid || gid != no_change_gid {
        let fs_stat = loc.filesystem().stat()?;
        let mount_flags = fs_stat.mount_flags;
        if (mount_flags & ST_RDONLY != 0) || is_mount_readonly(&loc) {
            return Err(LinuxError::EROFS);
        }
    }
    
    if euid != 0 {
        if euid != file_stat.uid {
            return Err(LinuxError::EPERM);
        }
        let uid_ok = uid == no_change_uid || uid == euid;
        let gid_ok = gid == no_change_gid || gid == egid;
        if !uid_ok || !gid_ok {
            return Err(LinuxError::EPERM);
        }
    }

    // 中文注释：chown/fchown 里传入 -1 表示该字段保持不变，
    // 不能把 0xffff_ffff 直接写进元数据。
    let new_uid = if uid == no_change_uid {
        file_stat.uid
    } else {
        uid
    };
    let new_gid = if gid == no_change_gid {
        file_stat.gid
    } else {
        gid
    };

    let ownership_changed = new_uid != file_stat.uid || new_gid != file_stat.gid;
    let ownership_requested = uid != no_change_uid || gid != no_change_gid;
    let mut metadata = MetadataUpdate {
        owner: Some((new_uid, new_gid)),
        ..Default::default()
    };

    // 中文注释：Linux 对 chown/fchown 的清位语义看的是“本次是否显式请求
    // 修改 uid/gid”，而不要求修改后的值真的和原值不同。
    // 例如 root 对同一文件执行 fchown(fd, 0, 0) 时，若文件可执行且带
    // SUID/SGID，仍然要按规则清位；fchown02 会检查这一点。
    if ownership_requested {
        let mut perm = NodePermission::from_bits_truncate(file_stat.mode as u16);
        perm.remove(NodePermission::SET_UID);
        if perm.contains(NodePermission::GROUP_EXEC) {
            perm.remove(NodePermission::SET_GID);
        }
        metadata.mode = Some(perm);
    } else if ownership_changed {
        metadata.mode = None;
    }
    
    loc.update_metadata(metadata)?;
    Ok(0)
}

#[cfg(target_arch = "x86_64")]
pub fn sys_chmod(path: UserConstPtr<c_char>, mode: u32) -> LinuxResult<isize> {
    sys_fchmodat(AT_FDCWD, path, mode, 0)
}

pub fn sys_fchmod(fd: i32, mode: u32) -> LinuxResult<isize> {
    sys_fchmodat(fd, 0.into(), mode, AT_EMPTY_PATH)
}

pub fn sys_fchmodat(
    dirfd: i32,
    path: UserConstPtr<c_char>,
    mode: u32,
    flags: u32,
) -> LinuxResult<isize> {
    const ST_RDONLY: u32 = 1;
    use starry_core::task::StarryTaskExt;
    
    let path = nullable!(path.get_as_str())?;
    let perm_bits = (mode as u16) & 0o7777;
    let file = resolve_at(dirfd, path, flags)?
        .into_file()
        .ok_or(LinuxError::EBADF)?;

    let fs_stat = file.filesystem().stat()?;
    let mount_flags = fs_stat.mount_flags;
    if (mount_flags & ST_RDONLY != 0) || is_mount_readonly(&file) {
        return Err(LinuxError::EROFS);
    }
    
    let metadata = file.metadata()?;
    let curr = starry_core::task::current();
    let proc_data = StarryTaskExt::of(&curr).process_data();
    let euid = proc_data.euid.load(core::sync::atomic::Ordering::Relaxed);
    let egid = proc_data.egid.load(core::sync::atomic::Ordering::Relaxed);
    
    if euid != 0 && euid != metadata.uid {
        return Err(LinuxError::EPERM);
    }
    
    let mut final_perm = perm_bits;
    let gid_matched = egid == metadata.gid
        || proc_data
            .supplementary_gids
            .read()
            .iter()
            .any(|gid| *gid == metadata.gid);
    if euid != 0 && (perm_bits & 0o2000) != 0 && !gid_matched {
        // 中文注释：Linux 对非特权进程只会在“文件 gid 不匹配”时清掉 SGID，
        // 这里的“匹配”既包括 egid，也包括补充组；不能把 0o4000 误伤掉。
        final_perm &= !0o2000;
    }
    
    file.update_metadata(MetadataUpdate {
        mode: Some(NodePermission::from_bits(final_perm).ok_or(LinuxError::EINVAL)?),
        ..Default::default()
    })?;
    Ok(0)
}

#[cfg(target_arch = "x86_64")]
#[allow(non_camel_case_types)]
pub struct utimbuf {
    actime: linux_raw_sys::general::__kernel_old_time_t,
    modtime: linux_raw_sys::general::__kernel_old_time_t,
}

fn update_times(
    dirfd: i32,
    path: UserConstPtr<c_char>,
    atime: Option<Duration>,
    mtime: Option<Duration>,
    flags: u32,
    use_current_time_permission: bool,
) -> LinuxResult<()> {
    const ST_RDONLY: u32 = 1;
    let path = nullable!(path.get_as_str())?;
    let file = resolve_at(dirfd, path, flags)?
        .into_file()
        .ok_or(LinuxError::EBADF)?;

    let fs_stat = file.filesystem().stat()?;
    if (fs_stat.mount_flags & ST_RDONLY != 0) || is_mount_readonly(&file) {
        return Err(LinuxError::EROFS);
    }

    let metadata = file.metadata()?;
    let curr = current();
    let proc_data = StarryTaskExt::of(&curr).process_data();
    let euid = proc_data.euid.load(Ordering::Relaxed);
    if euid != 0 && euid != metadata.uid {
        if use_current_time_permission {
            let egid = proc_data.egid.load(Ordering::Relaxed);
            let gid_matched = egid == metadata.gid
                || proc_data
                    .supplementary_gids
                    .read()
                    .iter()
                    .any(|gid| *gid == metadata.gid);
            let write_bit = if euid == metadata.uid {
                NodePermission::OWNER_WRITE.bits()
            } else if gid_matched {
                NodePermission::GROUP_WRITE.bits()
            } else {
                NodePermission::OTHER_WRITE.bits()
            };
            if (metadata.mode.bits() & write_bit) == 0 {
                return Err(LinuxError::EACCES);
            }
        } else {
            return Err(LinuxError::EPERM);
        }
    }

    file.update_metadata(MetadataUpdate {
        atime,
        mtime,
        ..Default::default()
    })?;
    Ok(())
}

#[cfg(target_arch = "x86_64")]
pub fn sys_utime(path: UserConstPtr<c_char>, times: UserConstPtr<utimbuf>) -> LinuxResult<isize> {
    if path.is_null() {
        return Err(LinuxError::EFAULT);
    }
    let times = nullable!(times.get_as_ref())?;
    let atime = times.map_or_else(wall_time, |it| Duration::from_secs(it.actime as _));
    let mtime = times.map_or_else(wall_time, |it| Duration::from_secs(it.modtime as _));
    update_times(AT_FDCWD, path, Some(atime), Some(mtime), 0, times.is_none())?;
    Ok(0)
}

#[cfg(target_arch = "x86_64")]
pub fn sys_utimes(
    path: UserConstPtr<c_char>,
    times: UserConstPtr<linux_raw_sys::general::timeval>,
) -> LinuxResult<isize> {
    if path.is_null() {
        return Err(LinuxError::EFAULT);
    }
    let times = nullable!(times.get_as_slice(2))?;
    let atime = times.map_or_else(wall_time, |it| it[0].to_time_value());
    let mtime = times.map_or_else(wall_time, |it| it[1].to_time_value());
    update_times(AT_FDCWD, path, Some(atime), Some(mtime), 0, times.is_none())?;
    Ok(0)
}

pub fn sys_utimensat(
    dirfd: i32,
    path: UserConstPtr<c_char>,
    times: UserConstPtr<timespec>,
    flags: u32,
) -> LinuxResult<isize> {
    // 中文注释：musl 的 `futimens(fd, ...)` 会复用 `utimensat(fd, NULL, ...)`
    // 这条内核入口。对真实文件 fd 来说，NULL path 应当退化成“直接作用于 fd
    // 本体”，而不是一上来就报 `EFAULT`。
    let effective_flags = if path.is_null() && dirfd != AT_FDCWD {
        flags | AT_EMPTY_PATH
    } else {
        flags
    };
    if path.is_null() && effective_flags & AT_EMPTY_PATH == 0 {
        return Err(LinuxError::EFAULT);
    }
    fn utime_to_duration(time: &timespec) -> Option<LinuxResult<Duration>> {
        match time.tv_nsec {
            val if val == UTIME_OMIT as _ => None,
            val if val == UTIME_NOW as _ => Some(Ok(wall_time())),
            _ => Some(time.try_into_time_value()),
        }
    }
    let times = nullable!(times.get_as_slice(2))?;
    let (atime, mtime) = match times {
        Some([atime, mtime]) => (
            utime_to_duration(atime).transpose()?,
            utime_to_duration(mtime).transpose()?,
        ),
        None => (Some(wall_time()), Some(wall_time())),
        _ => unreachable!(),
    };
    if atime.is_none() && mtime.is_none() {
        return Ok(0);
    }
    let use_current_time_permission = times.is_none()
        || matches!(times, Some([atime, mtime]) if atime.tv_nsec == UTIME_NOW as _ && mtime.tv_nsec == UTIME_NOW as _);
    update_times(
        dirfd,
        path,
        atime,
        mtime,
        effective_flags,
        use_current_time_permission,
    )?;
    Ok(0)
}

#[cfg(target_arch = "x86_64")]
pub fn sys_rename(
    old_path: UserConstPtr<c_char>,
    new_path: UserConstPtr<c_char>,
) -> LinuxResult<isize> {
    sys_renameat(AT_FDCWD, old_path, AT_FDCWD, new_path)
}

pub fn sys_renameat(
    old_dirfd: i32,
    old_path: UserConstPtr<c_char>,
    new_dirfd: i32,
    new_path: UserConstPtr<c_char>,
) -> LinuxResult<isize> {
    sys_renameat2(old_dirfd, old_path, new_dirfd, new_path, 0)
}
pub fn sys_renameat2(
    old_dirfd: i32,
    old_path: UserConstPtr<c_char>,
    new_dirfd: i32,
    new_path: UserConstPtr<c_char>,
    _flags: u32,
) -> LinuxResult<isize> {
    let old_path = old_path.get_as_str()?;
    let new_path = new_path.get_as_str()?;

    let result = (|| -> LinuxResult<isize> {
        let src_meta = with_fs(old_dirfd, |fs| {
        let entry = fs.resolve_no_follow(Path::new(old_path))?;
        entry.metadata().map_err(Into::into)
    })?;
        let dst_meta = with_fs(new_dirfd, |fs| match fs.resolve_no_follow(Path::new(new_path)) {
        Ok(entry) => entry.metadata().map(Some).map_err(Into::into),
        Err(LinuxError::ENOENT) => Ok(None),
        Err(err) => Err(err),
    })?;

        let (old_dir, old_name) = with_fs(old_dirfd, |fs| fs.resolve_parent(Path::new(old_path)))?;
        let (new_dir, new_name) = with_fs(new_dirfd, |fs| fs.resolve_nonexistent(new_path.into()))?;

        old_dir.rename(&old_name, &new_dir, new_name)?;
        if src_meta.node_type == NodeType::RegularFile {
            invalidate_file_page_cache(src_meta.device, src_meta.inode);
        }
        if let Some(meta) = dst_meta.as_ref().filter(|m| m.node_type == NodeType::RegularFile) {
            invalidate_file_page_cache(meta.device, meta.inode);
        }
        Ok(0)
    })();
    result
}

pub fn sys_sync() -> LinuxResult<isize> {
    axfs_ng::sync_all();
    Ok(0)
}
pub fn sys_syncfs(_fd: i32) -> LinuxResult<isize> {
    info!("Dummy sys_syncfs called");
    Ok(0)
}

pub fn sys_fadvise64(fd: i32, _offset: i64, _len: i64, advise: i32) -> LinuxResult<isize> {
    // Validate fd is open
    let f = get_file_like(fd)?;
    // fadvise only works on regular files, not pipes/sockets
    let any = f.into_any();
    if any.is::<crate::file::Pipe>() {
        return Err(LinuxError::ESPIPE);
    }
    match advise as u32 {
        POSIX_FADV_NORMAL
        | POSIX_FADV_RANDOM
        | POSIX_FADV_SEQUENTIAL
        | POSIX_FADV_WILLNEED
        | POSIX_FADV_DONTNEED
        | POSIX_FADV_NOREUSE => {
            Ok(0)
        }
        _ => Err(LinuxError::EINVAL),
    }
}
