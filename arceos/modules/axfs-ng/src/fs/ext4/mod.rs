mod fs;
mod inode;
mod util;

pub use fs::*;
pub use inode::*;

use axdriver::AxBlockDevice;
use axdriver::prelude::*;
use lwext4_rust::{BlockDevice, EXT4_DEV_BSIZE, Ext4Error, Ext4Result, ffi::EIO};

pub(crate) struct Ext4Disk(AxBlockDevice);
impl BlockDevice for Ext4Disk {
    fn read_blocks(&mut self, block_id: u64, buf: &mut [u8]) -> Ext4Result<usize> {
        // 必须用栈上 512B 中间缓冲：buf 可能来自用户页（page fault 路径），
        // 用户地址不在内核线性映射区，直接传给 virtio-blk DMA 会导致 virt_to_phys panic。
        // 栈缓冲始终在内核空间，DMA 安全后再 copy 到目标。
        let mut block_buf = [0u8; EXT4_DEV_BSIZE];
        for (i, block) in buf.chunks_mut(EXT4_DEV_BSIZE).enumerate() {
            self.0
                .read_block(block_id + i as u64, &mut block_buf)
                .map_err(|_| Ext4Error::new(EIO as _, None))?;
            block.copy_from_slice(&block_buf);
        }
        Ok(buf.len())
    }

    fn write_blocks(&mut self, block_id: u64, buf: &[u8]) -> Ext4Result<usize> {
        let mut block_buf = [0u8; EXT4_DEV_BSIZE];
        for (i, block) in buf.chunks(EXT4_DEV_BSIZE).enumerate() {
            block_buf.copy_from_slice(block);
            self.0
                .write_block(block_id + i as u64, &block_buf)
                .map_err(|_| Ext4Error::new(EIO as _, None))?;
        }
        Ok(buf.len())
    }

    fn num_blocks(&self) -> Ext4Result<u64> {
        Ok(self.0.num_blocks())
    }
}
