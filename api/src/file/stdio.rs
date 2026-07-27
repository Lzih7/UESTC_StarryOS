use core::any::Any;

use alloc::sync::Arc;
use axerrno::{AxResult, LinuxError, LinuxResult};
use axio::{BufReader, PollState, prelude::*};
use axsync::Mutex;
use core::sync::atomic::AtomicU32;
use linux_raw_sys::general::S_IFCHR;

use super::Kstat;

// termios c_iflag 里和 CR/NL 输入处理相关的位（与 Linux 一致）。
const IGNCR: u32 = 0x0000_0080;
const ICRNL: u32 = 0x0000_0100;
const INLCR: u32 = 0x0000_0040;

/// 当前 console 的 termios 输入标志位，由 `sys_ioctl(TCSETS)` 同步写入。
/// 默认带 `ICRNL`，匹配 Linux console 的 cooked 初值：用户敲 Enter(\r) 会被转成 \n。
/// vim 等全屏程序进 raw 模式后会清掉这些标志，此时按键字节必须原样透传，
/// 否则 Enter / 方向键 / Ctrl-M 等的解析会被破坏。
pub static CONSOLE_INPUT_FLAGS: AtomicU32 = AtomicU32::new(ICRNL);

/// 按 `CONSOLE_INPUT_FLAGS` 对刚从 console 读入的一段原始字节做 termios 输入处理。
/// 返回处理后的有效字节数（开启 `IGNCR` 丢字节时可能小于入参长度）。
fn apply_termios_input(buf: &mut [u8]) -> usize {
    let iflag = CONSOLE_INPUT_FLAGS.load(core::sync::atomic::Ordering::Relaxed);
    if iflag & (ICRNL | INLCR | IGNCR) == 0 {
        return buf.len();
    }
    let mut w = 0;
    for i in 0..buf.len() {
        let c = buf[i];
        match c {
            b'\r' if iflag & IGNCR != 0 => continue,
            b'\r' if iflag & ICRNL != 0 => {
                buf[w] = b'\n';
                w += 1;
            }
            b'\n' if iflag & INLCR != 0 => {
                buf[w] = b'\r';
                w += 1;
            }
            _ => {
                buf[w] = c;
                w += 1;
            }
        }
    }
    w
}

struct StdinRaw;

impl Read for StdinRaw {
    // Non-blocking read, returns number of bytes read.
    fn read(&mut self, buf: &mut [u8]) -> AxResult<usize> {
        let mut read_len = 0;
        while read_len < buf.len() {
            let len = axhal::console::read_bytes(&mut buf[read_len..]);
            if len == 0 {
                break;
            }
            read_len += apply_termios_input(&mut buf[read_len..read_len + len]);
        }
        Ok(read_len)
    }
}

struct StdoutRaw;

impl Write for StdoutRaw {
    fn write(&mut self, buf: &[u8]) -> AxResult<usize> {
        axhal::console::write_bytes(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> AxResult {
        Ok(())
    }
}

pub struct Stdin {
    inner: &'static Mutex<BufReader<StdinRaw>>,
}

impl Stdin {
    // Block until at least one byte is read.
    fn read_blocked(&self, buf: &mut [u8]) -> AxResult<usize> {
        let read_len = self.inner.lock().read(buf)?;
        if buf.is_empty() || read_len > 0 {
            return Ok(read_len);
        }
        // try again until we get something
        loop {
            let read_len = self.inner.lock().read(buf)?;
            if read_len > 0 {
                return Ok(read_len);
            }
            axtask::yield_now();
        }
    }
}

impl Read for Stdin {
    fn read(&mut self, buf: &mut [u8]) -> AxResult<usize> {
        self.read_blocked(buf)
    }
}

pub struct Stdout {
    inner: &'static Mutex<StdoutRaw>,
}

impl Write for Stdout {
    fn write(&mut self, buf: &[u8]) -> AxResult<usize> {
        self.inner.lock().write(buf)
    }

    fn flush(&mut self) -> AxResult {
        self.inner.lock().flush()
    }
}

/// Constructs a new handle to the standard input of the current process.
pub fn stdin() -> Stdin {
    static INSTANCE: Mutex<BufReader<StdinRaw>> = Mutex::new(BufReader::new(StdinRaw));
    Stdin { inner: &INSTANCE }
}

/// Constructs a new handle to the standard output of the current process.
pub fn stdout() -> Stdout {
    static INSTANCE: Mutex<StdoutRaw> = Mutex::new(StdoutRaw);
    Stdout { inner: &INSTANCE }
}

impl super::FileLike for Stdin {
    fn read(&self, buf: &mut [u8]) -> LinuxResult<usize> {
        Ok(self.read_blocked(buf)?)
    }

    fn write(&self, _buf: &[u8]) -> LinuxResult<usize> {
        Err(LinuxError::EPERM)
    }

    fn stat(&self) -> LinuxResult<Kstat> {
        Ok(Kstat {
            mode: S_IFCHR | 0o444u32, // r--r--r--
            ..Default::default()
        })
    }

    fn into_any(self: Arc<Self>) -> Arc<dyn Any + Send + Sync> {
        self
    }

    fn poll(&self) -> LinuxResult<PollState> {
        // 中文注释：先检查 BufReader 内部缓冲区是否有未消费数据。
        // 如果为空，尝试调用 fill_buf() 从 console 读取新数据到缓冲区。
        // QEMU 的 SBI console_read 在无数据时返回 0（不阻塞），
        // 所以 fill_buf 不会卡死。
        let mut inner = self.inner.lock();
        let has_data = if inner.buffer().len() > 0 {
            true
        } else {
            inner.fill_buf().is_ok_and(|b| !b.is_empty())
        };
        Ok(PollState {
            readable: has_data,
            writable: true,
        })
    }
}

impl super::FileLike for Stdout {
    fn read(&self, _buf: &mut [u8]) -> LinuxResult<usize> {
        Err(LinuxError::EPERM)
    }

    fn write(&self, buf: &[u8]) -> LinuxResult<usize> {
        Ok(self.inner.lock().write(buf)?)
    }

    fn stat(&self) -> LinuxResult<Kstat> {
        Ok(Kstat {
            mode: S_IFCHR | 0o220u32, // -w--w----
            ..Default::default()
        })
    }

    fn into_any(self: Arc<Self>) -> Arc<dyn Any + Send + Sync> {
        self
    }

    fn poll(&self) -> LinuxResult<PollState> {
        Ok(PollState {
            readable: true,
            writable: true,
        })
    }
}

/// `/dev/tty` – delegates to stdin/stdout so interactive prompts
/// (e.g. git credential) work without a separate device node.
pub struct DevTty;

impl super::FileLike for DevTty {
    fn read(&self, buf: &mut [u8]) -> LinuxResult<usize> {
        stdin().read(buf)
    }

    fn write(&self, buf: &[u8]) -> LinuxResult<usize> {
        stdout().write(buf)
    }

    fn stat(&self) -> LinuxResult<Kstat> {
        Ok(Kstat {
            mode: S_IFCHR | 0o620u32,
            ..Default::default()
        })
    }

    fn into_any(self: Arc<Self>) -> Arc<dyn Any + Send + Sync> {
        self
    }

    fn poll(&self) -> LinuxResult<PollState> {
        stdin().poll()
    }

    fn close(self: Arc<Self>) -> LinuxResult {
        use core::sync::atomic::Ordering;
        const ICRNL: u32 = 0x0000_0100;
        let flags = CONSOLE_INPUT_FLAGS.load(Ordering::Relaxed);
        if flags & ICRNL == 0 {
            CONSOLE_INPUT_FLAGS.store(flags | ICRNL, Ordering::Relaxed);
        }
        Ok(())
    }
}
