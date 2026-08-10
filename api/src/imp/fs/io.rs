use core::ffi::{c_char, c_int};

use alloc::{sync::Arc, vec};
use axerrno::{LinuxError, LinuxResult};
use axfs_ng::{FS_CONTEXT, FileFlags, OpenOptions};
use axfs_ng_vfs::{MetadataUpdate, NodeType};
use axhal::time::wall_time;
use axio::{Seek, SeekFrom};
use linux_raw_sys::general::{__kernel_off_t, iovec, SEEK_DATA, SEEK_HOLE};
use starry_core::page_cache::{begin_file_write, end_file_write, invalidate_file_page_cache};

use crate::{
    file::{Directory, File, FileLike, Pipe, Socket, UnixSocket, get_file_like},
    ptr::{UserConstPtr, UserPtr, nullable},
};

fn copy_user_bytes_to_kernel(buf: UserConstPtr<u8>, len: usize) -> LinuxResult<alloc::vec::Vec<u8>> {
    if len == 0 {
        return Ok(vec![]);
    }
    let user_buf = buf.get_as_slice(len)?;

    let mut kernel_buf = vec![0; len];
    kernel_buf.copy_from_slice(user_buf);
    Ok(kernel_buf)
}

fn write_user_buf(buf: UserPtr<u8>, data: &[u8]) -> LinuxResult<()> {
    if !data.is_empty() {
        buf.write_bytes(data)?;
    }
    Ok(())
}

fn get_read_file_like(fd: c_int) -> LinuxResult<Arc<dyn FileLike>> {
    let f = get_file_like(fd)?;
    if f.clone().into_any().is::<Directory>() {
        // 中文注释：Linux 对目录执行 read/readv 应返回 `EISDIR`，不能误报成 `EBADF`。
        return Err(LinuxError::EISDIR);
    }
    Ok(f)
}

fn resize_file(file: &axfs_ng_vfs::FileNode<axsync::RawMutex>, len: u64) -> LinuxResult<()> {
    let cur = file.len()?;
    if len <= cur {
        return Ok(file.set_len(len)?);
    }

    // 中文注释：当前 ext4 后端只实现了截短，未实现”直接把文件扩到更大长度”。
    // 这里改成从 EOF 连续 append 零块扩容，避免 `write_at(offset > EOF)`
    // 内部再次走到未实现的 `set_len(offset)` 分支。
    let mut remain = len - cur;
    let zeros = [0u8; 4096];
    while remain > 0 {
        let chunk = remain.min(zeros.len() as u64) as usize;
        file.append(&zeros[..chunk])?;
        remain -= chunk as u64;
    }
    Ok(())
}

fn write_file_with_offset(file: &File, offset: u64, buf: &[u8], update_pos: bool) -> LinuxResult<usize> {
    let end = offset
        .checked_add(buf.len() as u64)
        .ok_or(LinuxError::EINVAL)?;
    let need_extend = {
        let inner = file.inner();
        end > inner.access(FileFlags::WRITE)?.len()?
    };

    // 中文注释：先把文件长度补到目标末尾，再做覆盖写入。
    // 这样 `splice(pipe -> file)` 就不会在真实写数据时顺手触发 ext4 的扩容路径，
    // 尽量避开 loongarch64 上目前容易把 extent 元数据写坏的分支。
    if need_extend {
        file.set_len_with_cache(end)?;
    }

    let written = file.write_at_with_cache(buf, offset)?;
    if update_pos {
        file.inner().seek(SeekFrom::Start(offset + written as u64))?;
    }
    Ok(written)
}

/// Read data from the file indicated by `fd`.
///
/// Return the read size if success.
pub fn sys_read(fd: i32, buf: UserPtr<u8>, len: usize) -> LinuxResult<isize> {
    debug!("sys_read <= fd: {}, buf: {:?}, len: {}", fd, buf.address(), len);
    if len == 0 {
        return Ok(0);
    }

    // 中文注释：loongarch64/aarch64 这类架构下，内核不能把用户虚拟地址
    // 直接当成普通 `&mut [u8]` 去写；先读到内核临时缓冲，再统一回写用户态。
    let mut kernel_buf = vec![0; len];
    let read = get_read_file_like(fd)?.read(&mut kernel_buf)?;
    write_user_buf(buf, &kernel_buf[..read])?;
    Ok(read as _)
}

fn readv_impl(
    iov: UserPtr<iovec>,
    iovcnt: usize,
    mut f: impl FnMut(&mut [u8]) -> LinuxResult<usize>,
) -> LinuxResult<isize> {
    if iovcnt == 0 {
        return Ok(0);
    } else if iovcnt > 1024 {
        return Err(LinuxError::EINVAL);
    }

    let iovs = iov.get_as_mut_slice(iovcnt)?;
    let mut total_len = 0u64;
    for iov in iovs.iter() {
        // 中文注释：`readv()` 需要先拒绝 `iov_len` 为负数重解释后的超大值，
        // 否则像 `(size_t)-1` 会被错误地当成“空段”并返回成功。
        if iov.iov_len > isize::MAX as u64 {
            return Err(LinuxError::EINVAL);
        }
        total_len = total_len
            .checked_add(iov.iov_len)
            .ok_or(LinuxError::EINVAL)?;
        if total_len > isize::MAX as u64 {
            return Err(LinuxError::EINVAL);
        }
    }

    let mut ret = 0;
    for iov in iovs {
        if iov.iov_len == 0 {
            continue;
        }
        let user_buf = UserPtr::<u8>::from(iov.iov_base as usize);
        let mut kernel_buf = vec![0; iov.iov_len as usize];
        let read = f(&mut kernel_buf)?;
        write_user_buf(user_buf, &kernel_buf[..read])?;
        ret += read;

        if read < kernel_buf.len() {
            break;
        }
    }

    Ok(ret as isize)
}

fn writev_impl(
    iov: UserConstPtr<iovec>,
    iovcnt: usize,
    mut f: impl FnMut(&[u8]) -> LinuxResult<usize>,
) -> LinuxResult<isize> {
    if iovcnt == 0 {
        return Ok(0);
    } else if iovcnt > 1024 {
        return Err(LinuxError::EINVAL);
    }

    let iovs = iov.get_as_slice(iovcnt)?;

    let mut ret = 0;
    for iov in iovs {
        if iov.iov_len == 0 {
            continue;
        }
        let buf = UserConstPtr::<u8>::from(iov.iov_base as usize);
        let kernel_buf = copy_user_bytes_to_kernel(buf, iov.iov_len as usize)?;
        let write = f(&kernel_buf)?;
        ret += write;

        if write < kernel_buf.len() {
            break;
        }
    }

    Ok(ret as isize)
}

pub fn sys_readv(fd: i32, iov: UserPtr<iovec>, iovcnt: usize) -> LinuxResult<isize> {
    debug!("sys_readv <= fd: {}, iovcnt: {}", fd, iovcnt);
    let f = get_read_file_like(fd)?;
    readv_impl(iov, iovcnt, |buf| f.read(buf))
}

/// Write data to the file indicated by `fd`.
///
/// Return the written size if success.
pub fn sys_write(fd: i32, buf: UserConstPtr<u8>, len: usize) -> LinuxResult<isize> {
    if len == 0 {
        return Ok(0);
    }
    let kernel_buf = copy_user_bytes_to_kernel(buf, len)?;
    if len >= 4096 {
        trace!("[WRITE] fd={} len={}", fd, len);
    }
    debug!(
        "sys_write <= fd: {}, buf: {:p}, len: {}",
        fd,
        buf.address().as_usize() as *const u8,
        kernel_buf.len()
    );
    use linux_raw_sys::general::{RLIMIT_FSIZE, RLIM_INFINITY, SI_KERNEL};
    use starry_core::task::{current, StarryTaskExt};
    let curr = current();
    let fsize_limit = StarryTaskExt::of(&curr)
        .process_data()
        .rlim
        .read()[RLIMIT_FSIZE]
        .current;

    if fsize_limit != RLIM_INFINITY as u64 {
        if let Ok(file) = crate::file::File::from_fd(fd) {
            // 中文注释：这里必须读取 fd 当前记录的真实偏移，
            // 不能用 seek(Current(0))，否则超过 EOF 的合法偏移会被错误裁回文件大小。
            let current_pos = file.inner().position();
              if current_pos + kernel_buf.len() as u64 > fsize_limit {
                use axsignal::{SignalInfo, Signo};
                let proc = StarryTaskExt::of(&curr).process_data();
                let sig_info = SignalInfo::new(Signo::SIGXFSZ, SI_KERNEL as i32);
                proc.signal.send_signal(sig_info);
                return Err(LinuxError::EFBIG);
            }
        }
    }

      let result = get_file_like(fd)?.write(&kernel_buf);
    if result.is_err() {
        trace!("[WRITE_FAIL] fd={} len={} err={:?}", fd, len, result);
    }
    Ok(result? as _)
}

pub fn sys_writev(fd: i32, iov: UserConstPtr<iovec>, iovcnt: usize) -> LinuxResult<isize> {
    debug!("sys_writev <= fd: {}, iovcnt: {}", fd, iovcnt);
    use linux_raw_sys::general::{RLIMIT_FSIZE, RLIM_INFINITY, SI_KERNEL};
    use starry_core::task::{current, StarryTaskExt};
    let curr = current();
    let fsize_limit = StarryTaskExt::of(&curr)
        .process_data()
        .rlim
        .read()[RLIMIT_FSIZE]
        .current;

    if fsize_limit != RLIM_INFINITY as u64 {
        if let Ok(file) = crate::file::File::from_fd(fd) {
            let total_len = if iovcnt == 0 {
                0usize
            } else if iovcnt > 1024 {
                return Err(LinuxError::EINVAL);
            } else {
                let iovs = iov.get_as_slice(iovcnt)?;
                iovs.iter().map(|iov| iov.iov_len as usize).sum::<usize>()
            };
            // 中文注释：writev 也要基于当前 fd 的真实偏移做限制检查，
            // 否则 lseek 到 EOF 之后的位置会被误判成仍在文件尾。
            let current_pos = file.inner().position();
            if current_pos + total_len as u64 > fsize_limit {
                use axsignal::{SignalInfo, Signo};
                let proc = StarryTaskExt::of(&curr).process_data();
                let sig_info = SignalInfo::new(Signo::SIGXFSZ, SI_KERNEL as i32);
                proc.signal.send_signal(sig_info);
                return Err(LinuxError::EFBIG);
            }
        }
    }

    let f = get_file_like(fd)?;
    writev_impl(iov, iovcnt, |buf| f.write(buf))
}

fn seek_data_or_hole(
    file: &mut axfs_ng::File<axsync::RawMutex>,
    offset: u64,
    seek_hole: bool,
) -> LinuxResult<u64> {
    const SCAN_CHUNK: usize = 4096;

    let metadata = file.metadata()?;
    let size = metadata.size;
    let block_size = metadata.block_size.max(1);
    if offset >= size {
        return Err(LinuxError::ENXIO);
    }

    let block_has_data = |file: &mut axfs_ng::File<axsync::RawMutex>, block_start: u64| -> LinuxResult<bool> {
        let mut buf = [0u8; SCAN_CHUNK];
        let block_end = (block_start + block_size).min(size);
        let mut pos = block_start;
        while pos < block_end {
            let len = (block_end - pos).min(SCAN_CHUNK as u64) as usize;
            let read = file.read_at(&mut buf[..len], pos)?;
            if read == 0 {
                break;
            }
            if buf[..read].iter().any(|byte| *byte != 0) {
                return Ok(true);
            }
            pos += read as u64;
        }
        Ok(false)
    };

    let mut block_start = (offset / block_size) * block_size;
    let current_block_has_data = block_has_data(file, block_start)?;

    // 中文注释：SEEK_DATA/SEEK_HOLE 按“块是否含数据”来判断，
    // 而不是按单个字节是否为 0。这样更接近 Linux 稀疏文件语义。
    if seek_hole {
        if !current_block_has_data {
            return Ok(offset);
        }
    } else if current_block_has_data {
        return Ok(offset);
    }

    block_start = block_start.saturating_add(block_size);
    while block_start < size {
        let has_data = block_has_data(file, block_start)?;
        if seek_hole {
            if !has_data {
                return Ok(block_start);
            }
        } else if has_data {
            return Ok(block_start);
        }
        block_start = block_start.saturating_add(block_size);
    }

    if seek_hole {
        Ok(size)
    } else {
        Err(LinuxError::ENXIO)
    }
}

pub fn sys_lseek(fd: c_int, offset: __kernel_off_t, whence: c_int) -> LinuxResult<isize> {
    debug!("sys_lseek <= {} {} {}", fd, offset, whence);
    let file = File::from_fd(fd)?;
    let mut inner = file.inner();

    // 中文注释：FIFO 在 VFS 里也是“文件节点”，但按 Linux 语义对 FIFO/pipe 做 lseek
    // 必须返回 ESPIPE，不能像普通文件一样允许 seek。
    if inner.inner().node_type() == NodeType::Fifo {
        return Err(LinuxError::ESPIPE);
    }

    let off = match whence as u32 {
        0 => inner.seek(SeekFrom::Start(offset as _))?,
        1 => inner.seek(SeekFrom::Current(offset as _))?,
        2 => inner.seek(SeekFrom::End(offset as _))?,
        SEEK_DATA => {
            if offset < 0 {
                return Err(LinuxError::ENXIO);
            }
            let new_pos = seek_data_or_hole(&mut inner, offset as u64, false)?;
            inner.seek(SeekFrom::Start(new_pos))?
        }
        SEEK_HOLE => {
            if offset < 0 {
                return Err(LinuxError::ENXIO);
            }
            let new_pos = seek_data_or_hole(&mut inner, offset as u64, true)?;
            inner.seek(SeekFrom::Start(new_pos))?
        }
        _ => return Err(LinuxError::EINVAL),
    };
    Ok(off as _)
}

pub fn sys_truncate(path: UserConstPtr<c_char>, length: __kernel_off_t) -> LinuxResult<isize> {
    let path = path.get_as_str()?;
    debug!("sys_truncate <= {:?} {}", path, length);
    if length < 0 {
        return Err(LinuxError::EINVAL);
    }
    let binding = FS_CONTEXT.lock();
    let file = OpenOptions::new()
        .write(true)
        .open(&binding, path)?
        .into_file()?;
    let meta = file.metadata()?;
    let guarded = meta.node_type == NodeType::RegularFile;
    if guarded {
        begin_file_write(meta.device, meta.inode, Some(path), "truncate");
    }
    let result = resize_file(file.access(FileFlags::WRITE)?, length as _);
    if guarded {
        if result.is_ok() {
            invalidate_file_page_cache(meta.device, meta.inode);
        }
        end_file_write(meta.device, meta.inode);
    }
    result?;
    Ok(0)
}

pub fn sys_ftruncate(fd: c_int, length: __kernel_off_t) -> LinuxResult<isize> {
    debug!("sys_ftruncate <= {} {}", fd, length);
    let f = File::from_fd(fd)?;
    f.set_len_with_cache(length as _)?;
    Ok(0)
}

pub fn sys_fallocate(
    fd: c_int,
    mode: u32,
    offset: __kernel_off_t,
    len: __kernel_off_t,
) -> LinuxResult<isize> {
    debug!(
        "sys_fallocate <= fd: {}, mode: {}, offset: {}, len: {}",
        fd, mode, offset, len
    );
    if mode != 0 {
        return Err(LinuxError::EINVAL);
    }
    if offset < 0 || len < 0 {
        return Err(LinuxError::EINVAL);
    }
    let f = File::from_fd(fd)?;
    let cur_len = f.inner().access(FileFlags::WRITE)?.len()?;
    let target_len = offset as u64 + len as u64;
    if target_len <= cur_len {
        return Ok(0);
    }
    // 中文注释：对当前后端，把 fallocate(mode=0) 退化为扩展文件长度。
    // 对支持 sparse file 的实现，这可以避免把大文件预分配变成真实零写。
    // 对不支持 sparse 的实现，set_len 仍会自行落到后端的实际扩容逻辑。
    let _ = offset;
    f.set_len_with_cache(target_len)?;
    Ok(0)
}

pub fn sys_fsync(fd: c_int) -> LinuxResult<isize> {
    debug!("sys_fsync <= {}", fd);
    let f = File::from_fd(fd)?;
    f.inner().sync(false)?;
    Ok(0)
}

pub fn sys_fdatasync(fd: c_int) -> LinuxResult<isize> {
    debug!("sys_fdatasync <= {}", fd);
    let f = File::from_fd(fd)?;
    f.inner().sync(true)?;
    Ok(0)
}

pub fn sys_pread64(
    fd: c_int,
    buf: UserPtr<u8>,
    len: usize,
    offset: __kernel_off_t,
) -> LinuxResult<isize> {
    let f = File::from_fd(fd)?;
    if offset < 0 {
        return Err(LinuxError::EINVAL);
    }
    if len == 0 {
        return Ok(0);
    }

    let mut kernel_buf = vec![0; len];
    let read = f.inner().read_at(&mut kernel_buf, offset as _)?;
    write_user_buf(buf, &kernel_buf[..read])?;
    Ok(read as _)
}

pub fn sys_pwrite64(
    fd: i32,
    buf: UserConstPtr<u8>,
    len: usize,
    offset: __kernel_off_t,
) -> LinuxResult<isize> {
    if offset < 0 {
        return Err(LinuxError::EINVAL);
    }
    if len == 0 {
        return Ok(0);
    }
    let kernel_buf = copy_user_bytes_to_kernel(buf, len)?;
    let f = File::from_fd(fd)?;
    let write = {
        let is_append = f.inner().is_append();
        if is_append {
            // 中文注释：Linux 上带 `O_APPEND` 的 `pwrite()` 会忽略传入 offset，
            // 直接追加到 EOF，但不会修改当前 fd 偏移。
            f.append_with_cache(&kernel_buf)?.0
        } else {
            f.write_at_with_cache(&kernel_buf, offset as _)?
        }
    };
    Ok(write as _)
}

pub fn sys_preadv(
    fd: c_int,
    iov: UserPtr<iovec>,
    iovcnt: usize,
    offset: __kernel_off_t,
) -> LinuxResult<isize> {
    sys_preadv2(fd, iov, iovcnt, offset, 0)
}

pub fn sys_pwritev(
    fd: c_int,
    iov: UserConstPtr<iovec>,
    iovcnt: usize,
    offset: __kernel_off_t,
) -> LinuxResult<isize> {
    sys_pwritev2(fd, iov, iovcnt, offset, 0)
}

pub fn sys_preadv2(
    fd: c_int,
    iov: UserPtr<iovec>,
    iovcnt: usize,
    mut offset: __kernel_off_t,
    _flags: u32,
) -> LinuxResult<isize> {
    debug!(
        "sys_preadv2 <= fd: {}, iovcnt: {}, offset: {}, flags: {}",
        fd, iovcnt, offset, _flags
    );
    let f = File::from_fd(fd)?;
    readv_impl(iov, iovcnt, |buf| {
        let read = f.inner().read_at(buf, offset as _)?;
        offset += read as __kernel_off_t;
        Ok(read)
    })
}

pub fn sys_pwritev2(
    fd: c_int,
    iov: UserConstPtr<iovec>,
    iovcnt: usize,
    mut offset: __kernel_off_t,
    _flags: u32,
) -> LinuxResult<isize> {
    debug!(
        "sys_pwritev2 <= fd: {}, iovcnt: {}, offset: {}, flags: {}",
        fd, iovcnt, offset, _flags
    );
    if offset < 0 {
        return Err(LinuxError::EINVAL);
    }
    let f = File::from_fd(fd)?;
    writev_impl(iov, iovcnt, |buf| {
        let is_append = f.inner().is_append();
        let write = if is_append {
            f.append_with_cache(buf)?.0
        } else {
            let write = f.write_at_with_cache(buf, offset as _)?;
            offset += write as __kernel_off_t;
            write
        };
        Ok(write)
    })
}

enum SendFile<'a> {
    Direct(Arc<dyn FileLike>),
    Offset(Arc<File>, &'a mut u64),
}

impl<'a> SendFile<'a> {
    fn read(&mut self, buf: &mut [u8]) -> LinuxResult<usize> {
        match self {
            SendFile::Direct(file) => file.read(buf),
            SendFile::Offset(file, offset) => {
                let bytes_read = file.inner().read_at(buf, **offset)?;
                **offset += bytes_read as u64;
                Ok(bytes_read)
            }
        }
    }

    fn write(&mut self, buf: &[u8]) -> LinuxResult<usize> {
        match self {
            SendFile::Direct(file) => file.write(buf),
            SendFile::Offset(file, offset) => {
                let bytes_written = file.write_at_with_cache(buf, **offset)?;
                **offset += bytes_written as u64;
                Ok(bytes_written)
            }
        }
    }
}

fn do_send(mut src: SendFile<'_>, mut dst: SendFile<'_>, len: usize) -> LinuxResult<usize> {
    let mut buf = vec![0; 0x4000];
    let mut total_written = 0;
    let mut remaining = len;

    while remaining > 0 {
        let to_read = buf.len().min(remaining);
        let bytes_read = src.read(&mut buf[..to_read])?;
        if bytes_read == 0 {
            break;
        }

        let bytes_written = dst.write(&buf[..bytes_read])?;
        if bytes_written < bytes_read {
            break;
        }

        total_written += bytes_written;
        remaining -= bytes_written;
    }

    Ok(total_written)
}

fn validate_splice_source(fd: c_int) -> LinuxResult {
    let file_like = get_file_like(fd)?;
    let any = file_like.clone().into_any();

    if let Ok(file) = any.downcast::<File>() {
        // 中文注释：O_PATH 只能当“路径句柄”用，不能参与真正的数据读写。
        if file.is_path_only() {
            return Err(LinuxError::EBADF);
        }
        let mut empty: [u8; 0] = [];
        return file_like.read(&mut empty).map(|_| ());
    }

    if file_like.clone().into_any().is::<Directory>() {
        return Err(LinuxError::EBADF);
    }

    if let Ok(sock) = file_like.clone().into_any().downcast::<UnixSocket>() {
        return if sock.poll()?.readable {
            Ok(())
        } else {
            Err(LinuxError::EINVAL)
        };
    }

    if let Ok(sock) = file_like.clone().into_any().downcast::<Socket>() {
        return if sock.poll()?.readable {
            Ok(())
        } else {
            Err(LinuxError::EINVAL)
        };
    }

    let mut empty: [u8; 0] = [];
    file_like.read(&mut empty).map(|_| ())
}

fn validate_splice_destination(fd: c_int) -> LinuxResult {
    let file_like = get_file_like(fd)?;
    let any = file_like.clone().into_any();

    if let Ok(file) = any.downcast::<File>() {
        // 中文注释：O_PATH 不能作为 splice() 的输出端。
        if file.is_path_only() {
            return Err(LinuxError::EBADF);
        }
        return file_like.write(&[]).map(|_| ());
    }

    if file_like.clone().into_any().is::<Directory>() {
        return Err(LinuxError::EBADF);
    }

    if let Ok(pipe) = file_like.clone().into_any().downcast::<Pipe>() {
        return if pipe.writable() {
            Ok(())
        } else {
            Err(LinuxError::EBADF)
        };
    }

    if file_like.clone().into_any().is::<UnixSocket>() || file_like.clone().into_any().is::<Socket>()
    {
        return Ok(());
    }

    file_like.write(&[]).map(|_| ())
}

fn get_copy_range_file(fd: c_int, need_write: bool) -> LinuxResult<Arc<File>> {
    let file_like = get_file_like(fd)?;
    let any = file_like.into_any();

    if any.is::<Directory>() {
        return Err(LinuxError::EISDIR);
    }

    let file = any.downcast::<File>().map_err(|_| LinuxError::EINVAL)?;
    if file.is_path_only() {
        return Err(LinuxError::EBADF);
    }

    {
        let inner = file.inner();
        if need_write {
            if !inner.writable() || inner.is_append() {
                return Err(LinuxError::EBADF);
            }
        } else if !inner.readable() {
            return Err(LinuxError::EBADF);
        }

        // 中文注释：最小实现只放行“普通文件 -> 普通文件”，其余 fd 类型先按
        // LTP 主要预期收敛到 `EISDIR` 或 `EINVAL`，避免把实现面扩到 pipe/socket/设备文件。
        if inner.inner().node_type() != NodeType::RegularFile {
            return Err(LinuxError::EINVAL);
        }
    }

    Ok(file)
}

fn copy_range_update_pos(file: &File, pos: u64) -> LinuxResult {
    file.inner().seek(SeekFrom::Start(pos))?;
    Ok(())
}

fn touch_copy_range_mtime(file: &File) -> LinuxResult {
    // 中文注释：Linux 在成功写入后会刷新目标文件的 `mtime`。
    // `copy_file_range03` 正是在校验这件事，这里只在真正写入了数据后补齐时间戳更新。
    file.inner().inner().update_metadata(MetadataUpdate {
        mtime: Some(wall_time()),
        ..Default::default()
    })?;
    Ok(())
}

pub fn sys_sendfile(
    out_fd: c_int,
    in_fd: c_int,
    offset: UserPtr<u64>,
    len: usize,
) -> LinuxResult<isize> {
    debug!(
        "sys_sendfile <= out_fd: {}, in_fd: {}, offset: {}, len: {}",
        out_fd,
        in_fd,
        !offset.is_null(),
        len
    );

    let offset = nullable!(offset.get_as_mut())?;
    let src = if let Some(offset) = offset {
        if *offset > u32::MAX as u64 {
            return Err(LinuxError::EINVAL);
        }
        SendFile::Offset(File::from_fd(in_fd)?, offset)
    } else {
        SendFile::Direct(get_file_like(in_fd)?)
    };

    let dst = SendFile::Direct(get_file_like(out_fd)?);

    do_send(src, dst, len).map(|n| n as _)
}

pub fn sys_copy_file_range(
    fd_in: c_int,
    off_in: UserPtr<__kernel_off_t>,
    fd_out: c_int,
    off_out: UserPtr<__kernel_off_t>,
    len: usize,
    flags: u32,
) -> LinuxResult<isize> {
    debug!(
        "sys_copy_file_range <= fd_in: {}, off_in: {}, fd_out: {}, off_out: {}, len: {}, flags: {}",
        fd_in,
        !off_in.is_null(),
        fd_out,
        !off_out.is_null(),
        len,
        flags
    );

    if flags != 0 {
        return Err(LinuxError::EINVAL);
    }
    if len == 0 {
        return Ok(0);
    }
    if len as u64 > i64::MAX as u64 {
        return Err(LinuxError::EOVERFLOW);
    }

    let src = get_copy_range_file(fd_in, false)?;
    let dst = get_copy_range_file(fd_out, true)?;

    let mut src_meta = {
        let inner = src.inner();
        inner.inner().metadata()?
    };
    let dst_meta = {
        let inner = dst.inner();
        inner.inner().metadata()?
    };

    // 中文注释：第一阶段先明确声明“不支持跨文件系统复制”，这样
    // `copy_file_range01/02` 里的 cross-fs 分支会按 LTP 预期直接跳过。
    if src_meta.device != dst_meta.device {
        return Err(LinuxError::EXDEV);
    }

    let off_in = nullable!(off_in.get_as_mut())?;
    let off_out = nullable!(off_out.get_as_mut())?;

    let mut src_pos = match off_in.as_ref() {
        Some(pos) => {
            if **pos < 0 {
                return Err(LinuxError::EINVAL);
            }
            **pos as u64
        }
        None => src.inner().position(),
    };
    let mut dst_pos = match off_out.as_ref() {
        Some(pos) => {
            if **pos < 0 {
                return Err(LinuxError::EINVAL);
            }
            **pos as u64
        }
        None => dst.inner().position(),
    };

    if src_meta.inode == dst_meta.inode {
        let end_in = src_pos
            .checked_add(len as u64)
            .ok_or(LinuxError::EINVAL)?;
        let end_out = dst_pos
            .checked_add(len as u64)
            .ok_or(LinuxError::EINVAL)?;
        if src_pos < end_out && dst_pos < end_in {
            return Err(LinuxError::EINVAL);
        }
    }

    let mut buf = vec![0u8; 0x4000.min(len)];
    let mut total = 0usize;
    let mut remaining = len;

    while remaining > 0 {
        src_meta = {
            let inner = src.inner();
            inner.inner().metadata()?
        };
        if src_pos >= src_meta.size {
            break;
        }

        let to_read = buf.len().min(remaining);
        let read = {
            let mut inner = src.inner();
            inner.read_at(&mut buf[..to_read], src_pos)?
        };
        if read == 0 {
            break;
        }

        {
            let written = write_file_with_offset(dst.as_ref(), dst_pos, &buf[..read], false)?;
            src_pos += written as u64;
            dst_pos += written as u64;
            total += written;
            remaining -= written;
            if written < read {
                break;
            }
        }
    }

    if let Some(pos) = off_in {
        *pos = src_pos as __kernel_off_t;
    } else {
        copy_range_update_pos(&src, src_pos)?;
    }
    if let Some(pos) = off_out {
        *pos = dst_pos as __kernel_off_t;
    } else {
        copy_range_update_pos(&dst, dst_pos)?;
    }
    if total > 0 {
        touch_copy_range_mtime(&dst)?;
    }

    Ok(total as isize)
}

pub fn sys_splice(
    fd_in: c_int,
    off_in: UserPtr<u64>,
    fd_out: c_int,
    off_out: UserPtr<u64>,
    len: usize,
    _flags: u32,
) -> LinuxResult<isize> {
    debug!(
        "sys_splice <= fd_in: {}, off_in: {}, fd_out: {}, off_out: {}, len: {}, flags: {}",
        fd_in,
        !off_in.is_null(),
        fd_out,
        !off_out.is_null(),
        len,
        _flags
    );

    if !(Pipe::from_fd(fd_in).is_ok() || Pipe::from_fd(fd_out).is_ok()) {
        return Err(LinuxError::EINVAL);
    }

    if let Ok(file) = File::from_fd(fd_out) {
        if file.inner().is_append() {
            // 中文注释：Linux 不允许把 splice() 的目标端设为 O_APPEND 文件，
            // 否则像 splice03 这样的负例会被错误地当成普通写入成功。
            return Err(LinuxError::EINVAL);
        }
    }

    let mut off_in = nullable!(off_in.get_as_mut())?;
    let mut off_out = nullable!(off_out.get_as_mut())?;

    let has_in_off = off_in.is_some();
    let has_out_off = off_out.is_some();
    let src_is_pipe = !has_in_off && Pipe::from_fd(fd_in).is_ok();
    let dst_is_pipe = !has_out_off && Pipe::from_fd(fd_out).is_ok();

    if src_is_pipe && !Pipe::from_fd(fd_in)?.readable() {
        return Err(LinuxError::EBADF);
    }

    if dst_is_pipe && !Pipe::from_fd(fd_out)?.writable() {
        return Err(LinuxError::EBADF);
    }

    // 中文注释：splice07 会故意构造“空 pipe + 非法目标端”的组合。
    // 如果这里不先检查目标端是否合法，后续就会先阻塞在 pipe 读上，导致测试挂住。
    if src_is_pipe && !dst_is_pipe && !has_out_off {
        validate_splice_destination(fd_out)?;
    }

    // 中文注释：同理，像 O_PATH file -> pipe 这种组合也应立即失败，
    // 不能真的去读这个源 fd。
    if dst_is_pipe && !src_is_pipe && !has_in_off {
        validate_splice_source(fd_in)?;
    }

    // Case 1: File offset -> Pipe (non-blocking pipe write)
    if has_in_off && !has_out_off && Pipe::from_fd(fd_out).is_ok() {
        let dst = Pipe::from_fd(fd_out).unwrap();
        if !dst.writable() {
            return Err(LinuxError::EBADF);
        }
        let file = File::from_fd(fd_in)?;
        let in_off = off_in.as_mut().unwrap();
        let buf_size = 0x4000.min(len);
        let mut buf = vec![0u8; buf_size];
        let read = file.inner().read_at(&mut buf, **in_off)?;
        if read == 0 {
            return Ok(0);
        }
        let written = dst.write_available(&buf[..read]);
        **in_off += written as u64;
        return Ok(written as isize);
    }

    // Case 2: Pipe -> File offset (read from pipe, write to file)
    if src_is_pipe && has_out_off {
        let src = Pipe::from_fd(fd_in).unwrap();
        if !src.readable() {
            return Err(LinuxError::EBADF);
        }
        let out_off = off_out.as_mut().unwrap();
        let buf_size = 0x4000.min(len);
        let mut buf = vec![0u8; buf_size];
        let read = src.read(&mut buf)?;
        let file = File::from_fd(fd_out)?;
        let written = write_file_with_offset(&file, **out_off, &buf[..read], false)?;
        **out_off += written as u64;
        return Ok(written as isize);
    }

    // Case 3: File (no offset) -> Pipe (non-blocking pipe write)
    if !has_in_off && !has_out_off && !src_is_pipe && dst_is_pipe {
        let dst = Pipe::from_fd(fd_out).unwrap();
        if !dst.writable() {
            return Err(LinuxError::EBADF);
        }
        let src = get_file_like(fd_in)?;
        let buf_size = 0x4000.min(len);
        let mut buf = vec![0u8; buf_size];
        let read = src.read(&mut buf)?;
        if read == 0 {
            return Ok(0);
        }
        let written = dst.write_available(&buf[..read]);
        return Ok(written as isize);
    }

    // Case 4: Pipe -> File (use file current position)
    if src_is_pipe && !has_out_off {
        let src = Pipe::from_fd(fd_in).unwrap();
        if !src.readable() {
            return Err(LinuxError::EBADF);
        }
        if let Ok(file) = File::from_fd(fd_out) {
            let buf_size = 0x4000.min(len);
            let mut buf = vec![0u8; buf_size];
            let read = src.read(&mut buf)?;
            if read == 0 {
                return Ok(0);
            }
            #[cfg(target_arch = "riscv64")]
            {
                // 中文注释：`riscv64` 上顺序 `write()` 路径性能明显更好，
                // 先恢复原来的当前位置写入方式，避免 `splice02` 长时间卡在 pipe 写阶段。
                let written = file.write(&buf[..read])?;
                return Ok(written as isize);
            }
            #[cfg(not(target_arch = "riscv64"))]
            {
            let offset = file.inner().position();
            let written = write_file_with_offset(&file, offset, &buf[..read], true)?;
            return Ok(written as isize);
            }
        }
    }

    // Fallback: use do_send for other cases
    let src = if let Some(off_in) = off_in.as_deref_mut() {
        SendFile::Offset(File::from_fd(fd_in)?, off_in)
    } else {
        if src_is_pipe {
            let src = Pipe::from_fd(fd_in)?;
            if !src.readable() {
                return Err(LinuxError::EBADF);
            }
        }
        SendFile::Direct(get_file_like(fd_in)?)
    };

    let dst = if let Some(off_out) = off_out.as_deref_mut() {
        SendFile::Offset(File::from_fd(fd_out)?, off_out)
    } else {
        if dst_is_pipe {
            let dst = Pipe::from_fd(fd_out)?;
            if !dst.writable() {
                return Err(LinuxError::EBADF);
            }
        }
        SendFile::Direct(get_file_like(fd_out)?)
    };

    do_send(src, dst, len).map(|n| n as _)
}
