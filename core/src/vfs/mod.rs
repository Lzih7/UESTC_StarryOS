//! Virtual filesystems

/// Special devices
pub mod dev;
mod etc;
mod proc;
mod simple;
mod tmp;

use axerrno::LinuxResult;
use axfs_ng::FS_CONTEXT;
use axfs_ng_vfs::{Filesystem, NodePermission};
use axsync::RawMutex;

pub use simple::{Device, DeviceOps};
pub use proc::{
    append_proc_sysvipc_shm_snapshot_line, proc_shmctl_shmall, proc_shmctl_shmmax,
    proc_shmctl_shmmni, remove_proc_sysvipc_shm_snapshot_shmid, update_proc_sysvipc_shm_snapshot,
};
pub use tmp::MemoryFs;

fn mount_at(path: &str, mount_fs: Filesystem<RawMutex>) -> LinuxResult<()> {
    let fs = FS_CONTEXT.lock();
    fs.create_dir(path, NodePermission::from_bits_truncate(0o755))?;
    fs.resolve(path)?.mount(&mount_fs)?;
    info!("Mounted {} at {}", mount_fs.name(), path);
    Ok(())
}

/// Mount all filesystems
pub fn mount_all() -> LinuxResult<()> {
    mount_at("/dev", dev::new_devfs()?)?;
    mount_at("/tmp", tmp::MemoryFs::new())?;
    mount_at("/proc", proc::new_procfs())?;
    mount_at("/etc", tmp::MemoryFs::new())?;
    etc::init_etc()?;
    Ok(())
}
