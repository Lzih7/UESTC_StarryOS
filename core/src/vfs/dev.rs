use core::{
    any::Any,
    sync::atomic::{AtomicBool, AtomicU32, Ordering},
};

use alloc::{format, sync::Arc, vec::Vec};
use axerrno::{LinuxError, LinuxResult};
use axfs_ng::{File, FsContext};
use axfs_ng_vfs::{DeviceId, Filesystem, NodeType, VfsResult};
use axsync::{Mutex, RawMutex};
use linux_raw_sys::loop_device::loop_info;
use rand::{RngCore, SeedableRng, rngs::SmallRng};
use spin::RwLock;

use crate::vfs::simple::{Device, DeviceOps, DirMaker, DirMapping, SimpleDir, SimpleFs};

/// Registry for LoopDevice Arcs, indexed by device number.
static LOOP_DEVICES: RwLock<Vec<Arc<LoopDevice>>> = RwLock::new(Vec::new());
static KMSG_BUFFER: RwLock<Vec<u8>> = RwLock::new(Vec::new());

/// Register a LoopDevice for later lookup by number.
pub fn register_loopdevice(dev: Arc<LoopDevice>) {
    LOOP_DEVICES.write().push(dev);
}

/// Append one line to the in-memory `/dev/kmsg` buffer.
pub fn append_kmsg_line(line: &str) {
    let mut buffer = KMSG_BUFFER.write();
    buffer.extend_from_slice(line.as_bytes());
    if !line.ends_with('\n') {
        buffer.push(b'\n');
    }
}

/// Check if a loop device is read-only by its number.
pub fn is_loopdev_ro(number: u32) -> bool {
    LOOP_DEVICES
        .read()
        .iter()
        .find(|dev| dev.number == number)
        .map_or(false, |dev| dev.ro.load(Ordering::Relaxed))
}

/// The device ID for /dev/rtc0
const RTC0_DEVICE_ID: DeviceId = DeviceId::new(250, 0);

const RANDOM_SEED: &[u8; 32] = b"0123456789abcdef0123456789abcdef";

pub(crate) fn new_devfs() -> LinuxResult<Filesystem<RawMutex>> {
    let fs = SimpleFs::new_with("devdevtmpfs".into(), 0x01021994, builder);
    let mp = axfs_ng_vfs::Mountpoint::new_root(&fs);
    FsContext::new(mp.root_location())
        .resolve("/shm")?
        .mount(&super::tmp::MemoryFs::new())?;
    Ok(fs)
}

struct Null;
impl DeviceOps for Null {
    fn read_at(&self, _buf: &mut [u8], _offset: u64) -> VfsResult<usize> {
        Ok(0)
    }
    fn write_at(&self, buf: &[u8], _offset: u64) -> VfsResult<usize> {
        Ok(buf.len())
    }
    fn as_any(&self) -> &dyn Any {
        self
    }
}

struct Zero;
impl DeviceOps for Zero {
    fn read_at(&self, buf: &mut [u8], _offset: u64) -> VfsResult<usize> {
        buf.fill(0);
        Ok(buf.len())
    }
    fn write_at(&self, buf: &[u8], _offset: u64) -> VfsResult<usize> {
        // 中文注释：`/dev/zero` 的写语义和 `/dev/null` 一样，都会直接丢弃数据，
        // 但返回值必须是“已经消费了全部输入”，否则 splice09 会被误判成部分写入。
        Ok(buf.len())
    }
    fn as_any(&self) -> &dyn Any {
        self
    }
}

/// RTC device
pub struct Rtc;
impl DeviceOps for Rtc {
    fn read_at(&self, _buf: &mut [u8], _offset: u64) -> VfsResult<usize> {
        Ok(0)
    }
    fn write_at(&self, _buf: &[u8], _offset: u64) -> VfsResult<usize> {
        Ok(0)
    }
    fn as_any(&self) -> &dyn Any {
        self
    }
}

struct Random {
    rng: Mutex<SmallRng>,
}
impl Random {
    pub fn new() -> Self {
        Self {
            rng: Mutex::new(SmallRng::from_seed(*RANDOM_SEED)),
        }
    }
}
impl DeviceOps for Random {
    fn read_at(&self, buf: &mut [u8], _offset: u64) -> VfsResult<usize> {
        self.rng.lock().fill_bytes(buf);
        Ok(buf.len())
    }
    fn write_at(&self, buf: &[u8], _offset: u64) -> VfsResult<usize> {
        Ok(buf.len())
    }
    fn as_any(&self) -> &dyn Any {
        self
    }
}

struct Full;
impl DeviceOps for Full {
    fn read_at(&self, buf: &mut [u8], _offset: u64) -> VfsResult<usize> {
        buf.fill(0);
        Ok(buf.len())
    }
    fn write_at(&self, _buf: &[u8], _offset: u64) -> VfsResult<usize> {
        Err(LinuxError::ENOSPC)
    }
    fn as_any(&self) -> &dyn Any {
        self
    }
}

struct Kmsg;
impl DeviceOps for Kmsg {
    fn read_at(&self, buf: &mut [u8], offset: u64) -> VfsResult<usize> {
        let buffer = KMSG_BUFFER.read();
        let start = offset as usize;
        if start >= buffer.len() {
            return Ok(0);
        }
        let data = &buffer[start..];
        let read = data.len().min(buf.len());
        buf[..read].copy_from_slice(&data[..read]);
        Ok(read)
    }

    fn write_at(&self, buf: &[u8], _offset: u64) -> VfsResult<usize> {
        let mut buffer = KMSG_BUFFER.write();
        buffer.extend_from_slice(buf);
        Ok(buf.len())
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

/// /dev/loopX devices
pub struct LoopDevice {
    number: u32,
    dev_id: DeviceId,
    /// Underlying file for the loop device, if any.
    pub file: Mutex<Option<Arc<Mutex<File<RawMutex>>>>>,
    /// Read-only flag for the loop device.
    pub ro: AtomicBool,
    /// Read-ahead size for the loop device, in bytes.
    pub ra: AtomicU32,
}
impl LoopDevice {
    fn new(number: u32, dev_id: DeviceId) -> Self {
        Self {
            number,
            dev_id,
            file: Mutex::new(None),
            ro: AtomicBool::new(false),
            ra: AtomicU32::new(512),
        }
    }

    /// Get information about the loop device.
    pub fn get_info(&self, dest: &mut loop_info) -> LinuxResult<()> {
        if self.file.lock().is_none() {
            return Err(LinuxError::ENXIO);
        }
        dest.lo_number = self.number as _;
        dest.lo_rdevice = self.dev_id.0 as _;
        Ok(())
    }

    /// Set information for the loop device.
    pub fn set_info(&self, _src: &loop_info) -> LinuxResult<()> {
        Ok(())
    }

    /// Clone the underlying file of the loop device.
    pub fn clone_file(&self) -> VfsResult<Arc<Mutex<File<RawMutex>>>> {
        let file = self.file.lock().clone();
        file.ok_or(LinuxError::ENXIO)
    }
}
impl DeviceOps for LoopDevice {
    fn read_at(&self, buf: &mut [u8], offset: u64) -> VfsResult<usize> {
        let file = self.file.lock().clone();
        file.ok_or(LinuxError::EPERM)?.lock().read_at(buf, offset)
    }
    fn write_at(&self, buf: &[u8], offset: u64) -> VfsResult<usize> {
        if self.ro.load(Ordering::Relaxed) {
            return Err(LinuxError::EROFS);
        }
        let file = self.file.lock().clone();
        file.ok_or(LinuxError::EPERM)?.lock().write_at(buf, offset)
    }
    fn as_any(&self) -> &dyn Any {
        self
    }
}

fn builder(fs: Arc<SimpleFs>) -> DirMaker {
    let mut root = DirMapping::new();
    root.add(
        "null",
        Device::new(
            fs.clone(),
            NodeType::CharacterDevice,
            DeviceId::new(1, 3),
            Null,
        ),
    );
    root.add(
        "zero",
        Device::new(
            fs.clone(),
            NodeType::CharacterDevice,
            DeviceId::new(1, 5),
            Zero,
        ),
    );
    root.add(
        "full",
        Device::new(
            fs.clone(),
            NodeType::CharacterDevice,
            DeviceId::new(1, 7),
            Full,
        ),
    );
    root.add(
        "random",
        Device::new(
            fs.clone(),
            NodeType::CharacterDevice,
            DeviceId::new(1, 8),
            Random::new(),
        ),
    );
    root.add(
        "urandom",
        Device::new(
            fs.clone(),
            NodeType::CharacterDevice,
            DeviceId::new(1, 9),
            Random::new(),
        ),
    );
    root.add(
        "rtc0",
        Device::new(fs.clone(), NodeType::CharacterDevice, RTC0_DEVICE_ID, Rtc),
    );
    root.add(
        "kmsg",
        Device::new(
            fs.clone(),
            NodeType::CharacterDevice,
            DeviceId::new(1, 11),
            Kmsg,
        ),
    );

    // This is mounted to a tmpfs in `new_procfs`
    root.add(
        "shm",
        SimpleDir::new_maker(fs.clone(), Arc::new(DirMapping::new())),
    );

    for i in 0..16 {
        let dev_id = DeviceId::new(7, 0);
        let loop_dev = Arc::new(LoopDevice::new(i, dev_id));
        register_loopdevice(loop_dev.clone());
        root.add(
            format!("loop{i}"),
            Device::new_with_arc(
                fs.clone(),
                NodeType::BlockDevice,
                dev_id,
                loop_dev,
            ),
        );
    }

    SimpleDir::new_maker(fs, Arc::new(root))
}
