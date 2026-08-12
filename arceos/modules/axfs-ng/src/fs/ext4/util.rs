use core::time::Duration;

use axfs_ng_vfs::{NodeType, VfsError};
use lwext4_rust::{Ext4Error, InodeType, SystemHal};

use super::Ext4Disk;

/// Supplies ext4 with the kernel realtime clock so writes receive Linux-like
/// modification timestamps. Cargo relies on these timestamps for freshness
/// checks; leaving the filesystem on `DummyHal` makes every new artifact keep
/// an old timestamp and forces `cargo xtask` to rebuild its prebuilt binary.
pub struct Ext4Hal;

impl SystemHal for Ext4Hal {
    fn now() -> Option<Duration> {
        Some(axhal::time::wall_time())
    }
}

pub type LwExt4Filesystem = lwext4_rust::Ext4Filesystem<Ext4Hal, Ext4Disk>;

pub fn into_vfs_err(err: Ext4Error) -> VfsError {
    VfsError::try_from(err.code).unwrap_or(VfsError::EIO)
}

pub fn into_vfs_type(ty: InodeType) -> NodeType {
    match ty {
        InodeType::RegularFile => NodeType::RegularFile,
        InodeType::Directory => NodeType::Directory,
        InodeType::CharacterDevice => NodeType::CharacterDevice,
        InodeType::BlockDevice => NodeType::BlockDevice,
        InodeType::Fifo => NodeType::Fifo,
        InodeType::Socket => NodeType::Socket,
        InodeType::Symlink => NodeType::Symlink,
        InodeType::Unknown => NodeType::Unknown,
    }
}
