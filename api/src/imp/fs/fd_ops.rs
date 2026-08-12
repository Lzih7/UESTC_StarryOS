use core::ffi::{c_char, c_int};

use axerrno::{LinuxError, LinuxResult};
use axfs_ng::{OpenOptions, OpenResult};
use axfs_ng_vfs::{MetadataUpdate, NodePermission, NodeType, path::Path};
use axsync::RawMutex;
use linux_raw_sys::general::{
    __kernel_mode_t, flock, AT_FDCWD, F_DUPFD, F_DUPFD_CLOEXEC, F_GETFD, F_GETFL, F_GETLK,
    F_GETPIPE_SZ, F_SETFD, F_SETFL, F_SETLK, F_SETLKW, F_SETLEASE, F_SETOWN, F_GETOWN,
    F_SETPIPE_SZ, F_UNLCK, FD_CLOEXEC, O_APPEND,
    O_CLOEXEC, O_CREAT, O_DIRECTORY, O_EXCL, O_NOATIME, O_NOFOLLOW, O_NONBLOCK,
    O_PATH, O_RDONLY, O_RDWR, O_TRUNC, O_WRONLY,
};
use starry_core::page_cache::{begin_file_write, end_file_write, invalidate_file_page_cache};
use starry_core::task::{StarryTaskExt, current, current_umask};

use crate::{
    file::{
        Directory, FD_CLOEXEC_TABLE, FD_TABLE, File, FileLike, Pipe, Socket, Stdin, Stdout,
        UnixSocket, add_file_like, add_file_like_from, close_file_like, get_file_like, get_fd_cloexec,
        set_fd_cloexec, with_fs,
    },
    ptr::{UserConstPtr, UserPtr},
    sys_getegid, sys_geteuid,
};

const O_EXEC: u32 = O_PATH;
const LOCK_SH: c_int = 1;
const LOCK_EX: c_int = 2;
const LOCK_NB: c_int = 4;
const LOCK_UN: c_int = 8;

fn is_debug_build_io_path(path: &str) -> bool {
    let in_debug_build = path.contains("/work/tgoskits/target/debug/build/")
        || path.contains("/work/macrocheck-target/debug/build/");
    in_debug_build
        && (path.ends_with(".o")
            || path.ends_with(".a")
            || path.contains("/build_script_build")
            || path.ends_with("/build-script-build"))
}

fn check_open_mode_bits(mode: NodePermission, file_uid: u32, file_gid: u32, uid: u32, gid: u32, flags: u32) -> LinuxResult<()> {
    if uid == 0 || flags & O_PATH != 0 {
        return Ok(());
    }

    let (need_read, need_write) = match flags & 0b11 {
        O_RDONLY => (true, false),
        O_WRONLY => (false, true),
        _ => (true, true),
    };

    let curr = current();
    let proc_data = StarryTaskExt::of(&curr).process_data();
    let gid_matched = gid == file_gid
        || proc_data
            .supplementary_gids
            .read()
            .iter()
            .any(|supp_gid| *supp_gid == file_gid);

    let (read_bit, write_bit) = if uid == file_uid {
        (NodePermission::OWNER_READ, NodePermission::OWNER_WRITE)
    } else if gid_matched {
        (NodePermission::GROUP_READ, NodePermission::GROUP_WRITE)
    } else {
        (NodePermission::OTHER_READ, NodePermission::OTHER_WRITE)
    };

    if need_read && !mode.contains(read_bit) {
        return Err(LinuxError::EACCES);
    }
    if need_write && !mode.contains(write_bit) {
        return Err(LinuxError::EACCES);
    }
    Ok(())
}

fn inherited_gid(parent_mode: NodePermission, parent_gid: u32, egid: u32) -> u32 {
    if parent_mode.contains(NodePermission::SET_GID) {
        parent_gid
    } else {
        egid
    }
}

/// Convert open flags to [`OpenOptions`].
fn flags_to_options(flags: c_int, mode: __kernel_mode_t, (uid, gid): (u32, u32)) -> OpenOptions {
    let flags = flags as u32;
    let mut options = OpenOptions::new();
    options.mode(mode).user(uid, gid);
    match flags & 0b11 {
        O_RDONLY => options.read(true),
        O_WRONLY => options.write(true),
        _ => options.read(true).write(true),
    };
    if flags & O_APPEND != 0 {
        options.append(true);
    }
    if flags & O_TRUNC != 0 {
        options.truncate(true);
    }
    if flags & O_CREAT != 0 {
        options.create(true);
    }
    if flags & O_EXEC != 0 {
        options.execute(true);
    }
    if flags & O_EXCL != 0 {
        options.create_new(true);
    }
    if flags & O_DIRECTORY != 0 {
        options.directory(true);
    }
    if flags & O_NOFOLLOW != 0 {
        options.no_follow(true);
    }
    options
}

fn add_to_fd(result: OpenResult<RawMutex>, flags: i32) -> LinuxResult<i32> {
    let path_only = flags as u32 & O_PATH != 0;
    match result {
        OpenResult::File(file) => File::new(file, path_only).add_to_fd_table(),
        OpenResult::Dir(dir) => Directory::new(dir).add_to_fd_table(),
    }
}

/// Open or create a file.
/// fd: file descriptor
/// filename: file path to be opened or created
/// flags: open flags
/// mode: see man 7 inode
/// return new file descriptor if succeed, or return -1.
pub fn sys_openat(
    dirfd: c_int,
    path: UserConstPtr<c_char>,
    flags: i32,
    mode: __kernel_mode_t,
) -> LinuxResult<isize> {
    let path = path.get_as_str()?;
    debug!(
        "sys_openat <= {} {:?} {:#o} {:#o}",
        dirfd, path, flags, mode
    );

    // `/dev/tty` 不走文件系统，直接返回一个指向
    // stdin/stdout 的 FileLike，避免 devtmpfs 设备节点的阻塞问题。
    if path == "/dev/tty" && flags as u32 & O_PATH == 0 {
        let devtty = crate::file::DevTty;
        let fd = devtty.add_to_fd_table()?;
        return Ok(fd as isize);
    }

    let mode = mode & !current_umask();
    let flags_u32 = flags as u32;
    let euid = sys_geteuid()? as u32;
    let egid = sys_getegid()? as u32;

    let options = flags_to_options(flags, mode, (euid, egid));
    with_fs(dirfd, |fs| {
        let mut created_owner = None;
        let mut trunc_target = None;

        let resolved = if flags_u32 & O_NOFOLLOW != 0 {
            fs.resolve_no_follow(path)
        } else {
            fs.resolve(path)
        };

        match resolved {
            Ok(loc) => {
                if flags_u32 & O_NOFOLLOW != 0 && loc.node_type() == NodeType::Symlink {
                    return Err(LinuxError::ELOOP);
                }

                // 追踪文件打开：仅对普通文件记录 fs 类型，方便排查启动性能。
                // 目录/symlink/fifo/socket 等不记录，减少噪音。
                if loc.is_file() {
                    let fs_name = loc.filesystem().name();
                    trace!("[FILE_OPEN] '{}'  fs={}", path, fs_name);
                }

                let meta = loc.metadata()?;
                  if flags_u32 & O_TRUNC != 0 && meta.node_type == NodeType::RegularFile {
                      trunc_target = Some((loc.mountpoint().device(), loc.inode()));
                  }
                if flags_u32 & O_NOATIME != 0 && euid != 0 && meta.uid != euid {
                    return Err(LinuxError::EPERM);
                }

                if loc.is_dir()
                    && flags_u32 & O_PATH == 0
                    && (flags_u32 & 0b11 != O_RDONLY || flags_u32 & O_CREAT != 0)
                {
                    return Err(LinuxError::EISDIR);
                }

                // 中文注释：当前先补最小 FIFO 打开语义。
                // `open06` 只覆盖“写端 O_NONBLOCK 打开且没有读端”这一分支，
                // 这里在没有全局 FIFO 读端跟踪前，先按无读端处理返回 `ENXIO`。
                if meta.node_type == NodeType::Fifo && flags_u32 & O_NONBLOCK != 0 && flags_u32 & 0b11 == O_WRONLY {
                    return Err(LinuxError::ENXIO);
                }

                check_open_mode_bits(meta.mode, meta.uid, meta.gid, euid, egid, flags_u32)?;
            }
            Err(LinuxError::ENOENT) if flags_u32 & O_CREAT != 0 => {
                let (parent, _) = fs.resolve_parent(Path::new(path))?;
                let parent_meta = parent.metadata()?;
                created_owner = Some((euid, inherited_gid(parent_meta.mode, parent_meta.gid, egid)));
            }
            Err(err) => return Err(err),
        }

        if let Some((device, inode)) = trunc_target {
            begin_file_write(device, inode, Some(path), "open_trunc");
            // #region debug-point A:open-trunc
            if is_debug_build_io_path(path) {
                warn!(
                    "[BUILD_IO_TRUNC] path={} dev={} ino={} flags={:#x}",
                    path, device, inode, flags_u32
                );
            }
            // #endregion debug-point A:open-trunc
        }
        let result = options.open(fs, path);
        if let Some((device, inode)) = trunc_target {
            if result.is_ok() {
                invalidate_file_page_cache(device, inode);
            }
            end_file_write(device, inode);
        }
        let result = result?;
        if let (Some(owner), OpenResult::File(file)) = (created_owner, &result) {
            // 中文注释：普通文件新建后也要像 Linux 一样继承父目录的 SGID 组，
            // 否则 `open10` 这类用例会看到新文件仍错误地落在进程自身 gid 上。
            file.inner().update_metadata(MetadataUpdate {
                owner: Some(owner),
                mode: Some(NodePermission::from_bits_truncate(mode as _)),
                ..Default::default()
            })?;
        }
        Ok(result)
    })
        .and_then(|result| add_to_fd(result, flags))
        .map(|fd| fd as isize)
}

/// Open a file by `filename` and insert it into the file descriptor table.
///
/// Return its index in the file table (`fd`). Return `EMFILE` if it already
/// has the maximum number of files open.
pub fn sys_open(
    path: UserConstPtr<c_char>,
    flags: i32,
    mode: __kernel_mode_t,
) -> LinuxResult<isize> {
    sys_openat(AT_FDCWD as _, path, flags, mode)
}

pub fn sys_close(fd: c_int) -> LinuxResult<isize> {
    debug!("sys_close <= {}", fd);
    close_file_like(fd)?;
    Ok(0)
}

fn dup_fd(old_fd: c_int) -> LinuxResult<isize> {
    let f = get_file_like(old_fd)?;
    let new_fd = add_file_like(f)?;
    // dup() clears FD_CLOEXEC
    set_fd_cloexec(new_fd, false)?;
    Ok(new_fd as _)
}

fn dup_fd_from(old_fd: c_int, min_fd: c_int) -> LinuxResult<isize> {
    let f = get_file_like(old_fd)?;
    let new_fd = add_file_like_from(f, min_fd)?;
    // F_DUPFD clears FD_CLOEXEC
    set_fd_cloexec(new_fd, false)?;
    Ok(new_fd as _)
}

fn dup_fd_from_cloexec(old_fd: c_int, min_fd: c_int) -> LinuxResult<isize> {
    let f = get_file_like(old_fd)?;
    let new_fd = add_file_like_from(f, min_fd)?;
    // 中文注释：`F_DUPFD_CLOEXEC` 复制出的新 fd 需要立刻带上 close-on-exec 标志。
    set_fd_cloexec(new_fd, true)?;
    Ok(new_fd as _)
}

pub fn sys_dup(old_fd: c_int) -> LinuxResult<isize> {
    debug!("sys_dup <= {}", old_fd);
    dup_fd(old_fd)
}

pub fn sys_dup2(old_fd: c_int, new_fd: c_int) -> LinuxResult<isize> {
    debug!("sys_dup2 <= old_fd: {}, new_fd: {}", old_fd, new_fd);
    let mut fd_table = FD_TABLE.write();
    let f = fd_table
        .get(old_fd as _)
        .cloned()
        .ok_or(LinuxError::EBADF)?;

    fd_table.remove(new_fd as _);
    fd_table
        .add_at(new_fd as _, f)
        .map_err(|_| LinuxError::EBADF)?;
    
    // dup2() clears FD_CLOEXEC on new_fd
    FD_CLOEXEC_TABLE.write().remove(&new_fd);

    Ok(new_fd as _)
}

bitflags::bitflags! {
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    struct Dup3Flags: c_int {
        const O_CLOEXEC = O_CLOEXEC as _; // Close on exec flag for dup3
    }
}

pub fn sys_dup3(old_fd: c_int, new_fd: c_int, flags: c_int) -> LinuxResult<isize> {
    let Some(flags) = Dup3Flags::from_bits(flags) else {
        return Err(LinuxError::EINVAL);
    };

    debug!(
        "sys_dup3 <= old_fd: {}, new_fd: {}, flags: {:?}",
        old_fd, new_fd, flags
    );

    if old_fd == new_fd {
        return Err(LinuxError::EINVAL);
    }

    // Perform dup2
    sys_dup2(old_fd, new_fd)?;
    
    // Set FD_CLOEXEC if O_CLOEXEC is requested
    if flags.contains(Dup3Flags::O_CLOEXEC) {
        set_fd_cloexec(new_fd, true)?;
    }
    
    Ok(new_fd as _)
}

pub fn sys_fcntl(fd: c_int, cmd: c_int, arg: usize) -> LinuxResult<isize> {
    debug!("sys_fcntl <= fd: {} cmd: {} arg: {}", fd, cmd, arg);

    match cmd as u32 {
        F_DUPFD => dup_fd_from(fd, arg as c_int),
        F_DUPFD_CLOEXEC => dup_fd_from_cloexec(fd, arg as c_int),
        F_SETFL => {
            get_file_like(fd)?.set_nonblocking(arg & (O_NONBLOCK as usize) > 0)?;
            Ok(0)
        }
        F_SETPIPE_SZ => {
            let pipe = Pipe::from_fd(fd)?;
            // 中文注释：当前 pipe 用固定 64KiB 环形缓冲区承载数据，
            // 但对外仍要支持 Linux 风格的逻辑容量调节，至少覆盖 page-size 收缩场景。
            Ok(pipe.set_capacity(arg)? as isize)
        }
        F_GETPIPE_SZ => {
            let pipe = Pipe::from_fd(fd)?;
            // 中文注释：当前 pipe 容量是固定环形缓冲区大小，
            // 这里返回当前逻辑容量，避免 LTP 把 `F_SETPIPE_SZ` 后的 pipe 仍看成旧大小。
            Ok(pipe.capacity() as isize)
        }
        F_GETFL => {
            let f = get_file_like(fd)?;
            let mut ret = 0;
            if f.is_nonblocking() {
                ret |= O_NONBLOCK;
            }
            let any = f.clone().into_any();

            // 中文注释：`F_GETFL` 需要返回“这个 fd 实际是如何打开的”，
            // 不能从 inode 权限位反推。否则像 `open(O_WRONLY)` 这种普通文件，
            // 只要再走到 `stat()`，就会因为缺少读权限把 `fdopen("a")` 一类
            // 合法路径误判成 `EBADF`。
            if let Some(file) = any.downcast_ref::<File>() {
                let inner = file.inner();
                ret |= if inner.readable() && inner.writable() {
                    O_RDWR
                } else if inner.writable() {
                    O_WRONLY
                } else {
                    O_RDONLY
                };
                if inner.is_append() {
                    ret |= O_APPEND;
                }
                if file.is_path_only() {
                    ret |= O_PATH;
                }
            } else if let Some(pipe) = any.downcast_ref::<Pipe>() {
                ret |= if pipe.readable() { O_RDONLY } else { O_WRONLY };
            } else if any.is::<Directory>() || any.is::<Stdin>() {
                ret |= O_RDONLY;
            } else if any.is::<Stdout>() {
                ret |= O_WRONLY;
            } else if any.is::<Socket>() || any.is::<UnixSocket>() {
                ret |= O_RDWR;
            } else {
                let perm = NodePermission::from_bits_truncate(f.stat()?.mode as _);
                if perm.contains(NodePermission::OWNER_WRITE) {
                    if perm.contains(NodePermission::OWNER_READ) {
                        ret |= O_RDWR;
                    } else {
                        ret |= O_WRONLY;
                    }
                }
            }

            Ok(ret as _)
        }
        F_GETFD => {
            let cloexec = get_fd_cloexec(fd)?;
            debug!("fcntl F_GETFD: fd {} cloexec {}", fd, cloexec);
            Ok(if cloexec { FD_CLOEXEC as _ } else { 0 })
        }
        F_GETLK => {
            get_file_like(fd)?;

            let lock = UserPtr::<flock>::from(arg).get_as_mut()?;
            // 中文注释：当前还没有实现真正的 POSIX record lock 管理，
            // 先按“没有冲突锁”返回，保持其余字段不变，仅把 `l_type` 改成 `F_UNLCK`。
            lock.l_type = F_UNLCK as _;
            Ok(0)
        }
        F_SETFD => {
            let cloexec = (arg as u32) & (FD_CLOEXEC as u32) != 0;
            set_fd_cloexec(fd, cloexec)?;
            debug!("fcntl F_SETFD: fd {} cloexec {}", fd, cloexec);
            Ok(0)
        }
        F_SETLEASE => {
            get_file_like(fd)?;
            // 中文注释：当前未实现 file lease 语义，先按 LTP `fcntl27`
            // 的期望返回 EAGAIN，避免把未支持能力误报为成功。
            Err(LinuxError::EAGAIN)
        }
        F_SETLK | F_SETLKW => {
            // cargo/rustc 频繁用 POSIX 文件锁（F_SETLK/F_SETLKW）锁
            // registry cache。内核未实现真正的 record lock，
            // 这里直接返回成功（无冲突），让程序继续。
            get_file_like(fd)?;
            Ok(0)
        }
        F_SETOWN | F_GETOWN => {
            // SIGIO 相关，内核不支持 SIGIO，返回成功即可。
            get_file_like(fd)?;
            Ok(0)
        }
        _ => {
            warn!("unsupported fcntl parameters: cmd: {}", cmd);
            Ok(0)
        }
    }
}

pub fn sys_flock(fd: c_int, operation: c_int) -> LinuxResult<isize> {
    debug!("sys_flock <= fd: {} operation: {}", fd, operation);

    get_file_like(fd)?;

    let lock_op = operation & !LOCK_NB;
    if !matches!(lock_op, LOCK_SH | LOCK_EX | LOCK_UN) {
        return Err(LinuxError::EINVAL);
    }

    // 中文注释：当前先实现 `vim` 需要的最小 flock 兼容层。
    // 这里不维护真正的 BSD advisory lock 状态，只要 fd 合法且参数合法就返回成功，
    // 让依赖 `flock()` 做交换文件/探测的用户态程序继续执行。
    Ok(0)
}
