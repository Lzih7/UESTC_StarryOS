use alloc::{vec, vec::Vec};
use axerrno::{LinuxError, LinuxResult};
use core::{mem::size_of, slice};
use linux_raw_sys::{
    general::{__kernel_timespec, iovec},
    net::{MSG_ERRQUEUE, MSG_OOB, mmsghdr, msghdr, sockaddr, socklen_t},
};

use crate::{
    file::{FileLike, Socket, UnixSocket},
    ptr::{UserConstPtr, UserPtr, nullable},
    socket::{SocketAddrExt, UnixAddr},
};

fn write_user_value<T>(ptr: UserPtr<T>, value: &T) -> LinuxResult<()> {
    let bytes = unsafe { slice::from_raw_parts((value as *const T).cast::<u8>(), size_of::<T>()) };
    // 中文注释：`loongarch64` 这类架构下，内核不能假设用户地址可直接写；
    // 这里统一走 `UserPtr::write_bytes()`，避免在 PLV0 下直接写用户指针触发页故障。
    ptr.write_bytes(bytes)
}

fn user_ptr_at<T>(base: UserPtr<T>, index: usize) -> UserPtr<T> {
    UserPtr::from(base.address().as_usize() + index * size_of::<T>())
}

fn validate_recv_flags(flags: u32) -> LinuxResult<()> {
    if flags & MSG_OOB != 0 {
        return Err(LinuxError::EINVAL);
    }
    if flags & MSG_ERRQUEUE != 0 {
        return Err(LinuxError::EAGAIN);
    }
    Ok(())
}

fn validate_send_flags(flags: u32) -> LinuxResult<()> {
    if flags & MSG_OOB != 0 {
        return Err(LinuxError::EOPNOTSUPP);
    }
    Ok(())
}

fn read_recvfrom_addrlen(addr: UserPtr<sockaddr>, addrlen: UserPtr<socklen_t>) -> LinuxResult<()> {
    if addr.is_null() {
        return Ok(());
    }
    let Some(addrlen) = nullable!(addrlen.get_as_mut())? else {
        return Err(LinuxError::EFAULT);
    };
    // 中文注释：LTP 会把 `socklen_t` 预先写成 `-1` 来校验参数检查是否在真正收包前生效。
    // 这里按有符号长度看待，负值直接拒绝，避免被当成一个超大的无符号长度继续执行。
    if (*addrlen as i32) < 0 {
        return Err(LinuxError::EINVAL);
    }
    Ok(())
}

fn validate_sendto_addrlen(addr: UserConstPtr<sockaddr>, addrlen: u32) -> LinuxResult<()> {
    if !addr.is_null() && (addrlen as i32) < 0 {
        return Err(LinuxError::EINVAL);
    }
    Ok(())
}

fn validate_iovcnt(iovcnt: usize) -> LinuxResult<()> {
    if iovcnt > 1024 {
        return Err(LinuxError::EINVAL);
    }
    Ok(())
}

fn total_iov_len<T>(iovs: &[T], mut len_of: impl FnMut(&T) -> usize) -> LinuxResult<usize> {
    let mut total_len = 0u64;
    for iov in iovs {
        let len = len_of(iov);
        if len > isize::MAX as usize {
            return Err(LinuxError::EINVAL);
        }
        total_len = total_len
            .checked_add(len as u64)
            .ok_or(LinuxError::EINVAL)?;
        if total_len > isize::MAX as u64 {
            return Err(LinuxError::EINVAL);
        }
    }
    Ok(total_len as usize)
}

fn gather_iovecs(iov: UserConstPtr<iovec>, iovcnt: usize) -> LinuxResult<Vec<u8>> {
    validate_iovcnt(iovcnt)?;
    if iovcnt == 0 {
        return Ok(Vec::new());
    }

    let iovs = iov.get_as_slice(iovcnt)?;
    let total_len = total_iov_len(iovs, |iov| iov.iov_len as usize)?;
    let mut data = Vec::with_capacity(total_len);
    for iov in iovs {
        if iov.iov_len == 0 {
            continue;
        }
        let buf = UserConstPtr::<u8>::from(iov.iov_base as usize).get_as_slice(iov.iov_len as _)?;
        data.extend_from_slice(buf);
    }
    Ok(data)
}

fn scatter_iovecs(iov: UserPtr<iovec>, iovcnt: usize, data: &[u8]) -> LinuxResult<usize> {
    validate_iovcnt(iovcnt)?;
    if iovcnt == 0 || data.is_empty() {
        return Ok(0);
    }

    let iovs = iov.get_as_mut_slice(iovcnt)?;
    total_iov_len(iovs, |iov| iov.iov_len as usize)?;

    let mut copied = 0usize;
    for iov in iovs {
        if copied >= data.len() {
            break;
        }
        if iov.iov_len == 0 {
            continue;
        }
        let len = (iov.iov_len as usize).min(data.len() - copied);
        UserPtr::<u8>::from(iov.iov_base as usize).write_bytes(&data[copied..copied + len])?;
        copied += len;
    }
    Ok(copied)
}

fn sendmsg_impl(fd: i32, msg: &msghdr, flags: u32) -> LinuxResult<usize> {
    validate_send_flags(flags)?;
    if msg.msg_namelen < 0 {
        return Err(LinuxError::EINVAL);
    }

    let bytes = gather_iovecs(
        UserConstPtr::from(msg.msg_iov as *const iovec),
        msg.msg_iovlen,
    )?;

    // 中文注释：当前先补齐 `sendmsg()` 的常见 socket 数据路径，
    // 只处理 iovec + 可选目的地址，控制消息继续忽略，足够覆盖 iperf/netperf。
    if let Ok(unix_sock) = UnixSocket::from_fd(fd) {
        return if msg.msg_name.is_null() || msg.msg_namelen == 0 {
            unix_sock.send(&bytes)
        } else {
            let unix_addr = UnixAddr::read_from_user(
                UserConstPtr::from(msg.msg_name as *const sockaddr),
                msg.msg_namelen as u32,
            )?;
            unix_sock.sendto(&bytes, unix_addr)
        };
    }

    let socket = Socket::from_fd(fd)?;
    if msg.msg_name.is_null() || msg.msg_namelen == 0 {
        socket.send(&bytes)
    } else {
        let addr = core::net::SocketAddr::read_from_user(
            UserConstPtr::from(msg.msg_name as *const sockaddr),
            msg.msg_namelen as u32,
        )?;
        socket.sendto(&bytes, addr)
    }
}

fn recvmsg_impl(fd: i32, msg: &msghdr, flags: u32) -> LinuxResult<(usize, msghdr)> {
    validate_recv_flags(flags)?;
    if msg.msg_namelen < 0 {
        return Err(LinuxError::EINVAL);
    }

    let mut out_msg = *msg;
    validate_iovcnt(msg.msg_iovlen)?;
    let iovs =
        UserPtr::<iovec>::from(msg.msg_iov as *mut iovec).get_as_mut_slice(msg.msg_iovlen)?;
    let total_len = total_iov_len(iovs, |iov| iov.iov_len as usize)?;
    let mut data = vec![0u8; total_len];

    // 中文注释：`recvmsg()` 先按散列表总长度收进临时缓冲，再回填各个 iovec，
    // 这样既能保持实现简单，也能兼容 UDP 一次报文/多段缓存的常见用法。
    let recv = if let Ok(unix_sock) = UnixSocket::from_fd(fd) {
        let (recv, remote_addr) = unix_sock.recvfrom(&mut data)?;
        if !msg.msg_name.is_null() {
            match remote_addr {
                Some(remote_addr) => {
                    let len = remote_addr.write_to_user_limited(
                        UserPtr::from(msg.msg_name as *mut sockaddr),
                        msg.msg_namelen as socklen_t,
                    )?;
                    out_msg.msg_namelen = len as _;
                }
                None => {
                    out_msg.msg_namelen = 0;
                }
            }
        }
        recv
    } else {
        let (recv, remote_addr) = Socket::from_fd(fd)?.recvfrom(&mut data)?;
        if !msg.msg_name.is_null() {
            match remote_addr {
                Some(remote_addr) => {
                    let len = remote_addr.write_to_user_limited(
                        UserPtr::from(msg.msg_name as *mut sockaddr),
                        msg.msg_namelen as socklen_t,
                    )?;
                    out_msg.msg_namelen = len as _;
                }
                None => {
                    out_msg.msg_namelen = 0;
                }
            }
        }
        recv
    };

    let copied = scatter_iovecs(
        UserPtr::<iovec>::from(msg.msg_iov as *mut iovec),
        msg.msg_iovlen,
        &data[..recv],
    )?;
    debug_assert_eq!(copied, recv);
    out_msg.msg_controllen = 0;
    out_msg.msg_flags = 0;
    Ok((recv, out_msg))
}

pub fn sys_sendto(
    fd: i32,
    buf: UserConstPtr<u8>,
    len: usize,
    flags: u32,
    addr: UserConstPtr<sockaddr>,
    addrlen: u32,
) -> LinuxResult<isize> {
    validate_send_flags(flags)?;
    validate_sendto_addrlen(addr, addrlen)?;
    let bytes = buf.get_as_slice(len)?;

    // Try UnixSocket first
    if let Ok(unix_sock) = UnixSocket::from_fd(fd) {
        if addr.is_null() || addrlen == 0 {
            // Send to connected peer (if connected)
            let sent = unix_sock.send(bytes)?;
            return Ok(sent as isize);
        } else {
            // Send to specific address
            let unix_addr = UnixAddr::read_from_user(addr, addrlen)?;
            let sent = unix_sock.sendto(bytes, unix_addr)?;
            return Ok(sent as isize);
        }
    }

    // Fall back to Socket (Tcp/Udp)
    let socket = Socket::from_fd(fd)?;
    let sent = match socket.as_ref() {
        Socket::Tcp(_) => {
            if addr.is_null() || addrlen == 0 {
                socket.send(bytes)?
            } else {
                // 中文注释：已连接 TCP 的 `sendto()` 会忽略用户传入的目标地址，
                // 不能像 UDP 一样先去解析 `sockaddr`，否则会把本该成功的调用
                // 提前变成 `EAFNOSUPPORT/EFAULT`。
                socket.sendto(bytes, core::net::SocketAddr::from(([0, 0, 0, 0], 0)))?
            }
        }
        Socket::Udp(_) => {
            if addr.is_null() || addrlen == 0 {
                socket.send(bytes)?
            } else {
                let addr = core::net::SocketAddr::read_from_user(addr, addrlen)?;
                socket.sendto(bytes, addr)?
            }
        }
    };

    Ok(sent as isize)
}

pub fn sys_recvfrom(
    fd: i32,
    buf: UserPtr<u8>,
    len: usize,
    flags: u32,
    addr: UserPtr<sockaddr>,
    addrlen: UserPtr<socklen_t>,
) -> LinuxResult<isize> {
    validate_recv_flags(flags)?;
    read_recvfrom_addrlen(addr, addrlen)?;
    let mut kernel_buf = vec![0; len];

    // Try UnixSocket first
    if let Ok(unix_sock) = UnixSocket::from_fd(fd) {
        let (recv, remote_addr) = unix_sock.recvfrom(&mut kernel_buf)?;
        if recv > 0 {
            buf.write_bytes(&kernel_buf[..recv])?;
        }

        if let Some(remote_addr) = remote_addr
            && !addr.is_null()
        {
            if let Some(addrlen) = nullable!(addrlen.get_as_mut())? {
                let input_len = *addrlen;
                let len = remote_addr.write_to_user_limited(addr, input_len)?;
                write_user_value(UserPtr::from(addrlen as *mut socklen_t), &len)?;
            }
        }

        return Ok(recv as isize);
    }

    // Fall back to Socket (Tcp/Udp)
    let socket = Socket::from_fd(fd)?;
    let (recv, remote_addr) = socket.recvfrom(&mut kernel_buf)?;
    if recv > 0 {
        buf.write_bytes(&kernel_buf[..recv])?;
    }

    if let Some(remote_addr) = remote_addr
        && !addr.is_null()
    {
        if let Some(addrlen) = nullable!(addrlen.get_as_mut())? {
            let input_len = *addrlen;
            let len = remote_addr.write_to_user_limited(addr, input_len)?;
            write_user_value(UserPtr::from(addrlen as *mut socklen_t), &len)?;
        }
    }

    Ok(recv as isize)
}

pub fn sys_sendmsg(fd: i32, msg: UserConstPtr<msghdr>, flags: u32) -> LinuxResult<isize> {
    let msg = msg.get_as_ref()?;
    let sent = sendmsg_impl(fd, msg, flags)?;
    Ok(sent as isize)
}

pub fn sys_recvmsg(fd: i32, msg: UserPtr<msghdr>, flags: u32) -> LinuxResult<isize> {
    let input_msg = *msg.get_as_mut()?;
    let (recv, output_msg) = recvmsg_impl(fd, &input_msg, flags)?;
    write_user_value(msg, &output_msg)?;
    Ok(recv as isize)
}

pub fn sys_sendmmsg(
    fd: i32,
    msgvec: UserPtr<mmsghdr>,
    vlen: u32,
    flags: u32,
) -> LinuxResult<isize> {
    let vlen = vlen as usize;
    validate_iovcnt(vlen)?;
    let mut sent_msgs = 0usize;

    // 中文注释：`sendmmsg()` 先按 Linux 语义逐条发送；
    // 一旦前面已经成功发出部分报文，后续报错时返回已完成条数而不是整体失败。
    for idx in 0..vlen {
        let msg_ptr = user_ptr_at(msgvec, idx);
        let mut msg = *msg_ptr.get_as_mut()?;
        match sendmsg_impl(fd, &msg.msg_hdr, flags) {
            Ok(sent) => {
                msg.msg_len = sent as u32;
                write_user_value(msg_ptr, &msg)?;
                sent_msgs += 1;
            }
            Err(_err) if sent_msgs > 0 => return Ok(sent_msgs as isize),
            Err(err) => return Err(err),
        }
    }
    Ok(sent_msgs as isize)
}

pub fn sys_recvmmsg(
    fd: i32,
    msgvec: UserPtr<mmsghdr>,
    vlen: u32,
    flags: u32,
    timeout: UserPtr<__kernel_timespec>,
) -> LinuxResult<isize> {
    let _ = timeout;
    let vlen = vlen as usize;
    validate_iovcnt(vlen)?;
    let mut recv_msgs = 0usize;

    for idx in 0..vlen {
        let msg_ptr = user_ptr_at(msgvec, idx);
        let mut msg = *msg_ptr.get_as_mut()?;
        match recvmsg_impl(fd, &msg.msg_hdr, flags) {
            Ok((recv, output_hdr)) => {
                msg.msg_hdr = output_hdr;
                msg.msg_len = recv as u32;
                write_user_value(msg_ptr, &msg)?;
                recv_msgs += 1;
            }
            Err(_err) if recv_msgs > 0 => return Ok(recv_msgs as isize),
            Err(err) => return Err(err),
        }
    }
    Ok(recv_msgs as isize)
}
