use alloc::vec;
use core::{
    mem::{self, offset_of},
    ptr,
    slice,
};

use super::InodeRef;

use crate::{
    Ext4Result, InodeType, SystemHal, WritebackGuard, error::Context, ffi::*, util::get_block_size,
};

fn take<'a>(buf: &mut &'a [u8], cnt: usize) -> &'a [u8] {
    let (first, rem) = buf.split_at(cnt.min(buf.len()));
    *buf = rem;
    first
}
fn take_mut<'a>(buf: &mut &'a mut [u8], cnt: usize) -> &'a mut [u8] {
    // use mem::take to circumvent lifetime issues
    let pos = cnt.min(buf.len());
    let (first, rem) = mem::take(buf).split_at_mut(pos);
    *buf = rem;
    first
}

impl<Hal: SystemHal> InodeRef<Hal> {
    fn get_inode_fblock_read(&mut self, block: u32) -> Ext4Result<u64> {
        unsafe {
            let mut fblock = 0u64;
            ext4_fs_get_inode_dblk_idx(self.inner.as_mut(), block, &mut fblock, false)
                .context("ext4_fs_get_inode_dblk_idx")?;
            Ok(fblock)
        }
    }
    fn get_inode_fblock_write(&mut self, block: u32) -> Ext4Result<u64> {
        unsafe {
            let mut fblock = 0u64;
            ext4_fs_get_inode_dblk_idx(self.inner.as_mut(), block, &mut fblock, true)
                .context("ext4_fs_get_inode_dblk_idx")?;
            Ok(fblock)
        }
    }
    fn init_inode_fblock(&mut self, block: u32) -> Ext4Result<u64> {
        unsafe {
            let mut fblock = 0u64;
            ext4_fs_init_inode_dblk_idx(self.inner.as_mut(), block, &mut fblock)
                .context("ext4_fs_init_inode_dblk_idx")?;
            Ok(fblock)
        }
    }
    fn append_inode_fblock(&mut self) -> Ext4Result<u64> {
        unsafe {
            let mut fblock = 0u64;
            let mut iblock = 0u32;
            ext4_fs_append_inode_dblk(self.inner.as_mut(), &mut fblock, &mut iblock)
                .context("ext4_fs_append_inode_dblk")?;
            Ok(fblock)
        }
    }
    fn read_bytes(&mut self, offset: u64, buf: &mut [u8]) -> Ext4Result<()> {
        unsafe {
            let bdev = (*self.inner.fs).bdev;
            ext4_block_readbytes(bdev, offset, buf.as_mut_ptr() as _, buf.len() as _)
                .context("ext4_block_readbytes")
        }
    }
    fn write_block_buffered(
        &mut self,
        fblock: u64,
        block_off: usize,
        src: &[u8],
        zero_fill_before_write: bool,
    ) -> Ext4Result<()> {
        unsafe {
            let bdev = (*self.inner.fs).bdev;
            let mut block = ext4_block {
                lb_id: 0,
                buf: ptr::null_mut(),
                data: ptr::null_mut(),
            };
            ext4_block_get(bdev, &mut block, fblock).context("ext4_block_get")?;
            let block_size = get_block_size(self.superblock()) as usize;
            if block_off > block_size || src.len() > block_size.saturating_sub(block_off) {
                return (EINVAL as i32).context("write_block_buffered overflow");
            }
            let dst = slice::from_raw_parts_mut(block.data, block_size);
            if zero_fill_before_write {
                dst.fill(0);
            }
            dst[block_off..block_off + src.len()].copy_from_slice(src);
            if !block.buf.is_null() {
                (*block.buf).flags |= (1 << bcache_state_bits_BC_UPTODATE)
                    | (1 << bcache_state_bits_BC_DIRTY);
            }
            ext4_block_set(bdev, &mut block).context("ext4_block_set")
        }
    }

    fn read_block_buffered(
        &mut self,
        fblock: u64,
        block_off: usize,
        dst_buf: &mut [u8],
    ) -> Ext4Result<()> {
        unsafe {
            let bdev = (*self.inner.fs).bdev;
            let mut block = ext4_block {
                lb_id: 0,
                buf: ptr::null_mut(),
                data: ptr::null_mut(),
            };
            ext4_block_get(bdev, &mut block, fblock).context("ext4_block_get")?;
            let block_size = get_block_size(self.superblock()) as usize;
            if block_off > block_size || dst_buf.len() > block_size.saturating_sub(block_off) {
                return (EINVAL as i32).context("read_block_buffered overflow");
            }
            let src = slice::from_raw_parts(block.data, block_size);
            dst_buf.copy_from_slice(&src[block_off..block_off + dst_buf.len()]);
            ext4_block_set(bdev, &mut block).context("ext4_block_set")
        }
    }

    fn zero_fill_range(&mut self, start: u64, end: u64) -> Ext4Result<()> {
        if end <= start {
            return Ok(());
        }

        unsafe {
            let block_size = get_block_size(self.superblock()) as u64;
            let bdev = (*self.inner.fs).bdev;
            let _guard = WritebackGuard::new(bdev);
            let mut ifile_blocks = self.size().div_ceil(block_size) as u32;
            let zero_block = vec![0u8; block_size as usize];
            let mut cur = start;

            while cur < end {
                let block = (cur / block_size) as u32;
                let block_off = (cur % block_size) as usize;
                let chunk_len = ((end - cur).min(block_size - block_off as u64)) as usize;

                let (fblock, newly_allocated) = match self.get_inode_fblock_write(block)? {
                    0 if block < ifile_blocks => (self.init_inode_fblock(block)?, true),
                    0 => {
                        debug_assert_eq!(block, ifile_blocks);
                        let fblock = self.append_inode_fblock()?;
                        ifile_blocks = ifile_blocks.saturating_add(1);
                        (fblock, true)
                    }
                    fblock => (fblock, false),
                };

                self.write_block_buffered(
                    fblock,
                    block_off,
                    &zero_block[..chunk_len],
                    newly_allocated,
                )?;
                cur += chunk_len as u64;
            }

            ext4_inode_set_size(self.inner.inode, end);
            self.mark_dirty();
        }

        self.update_mtime();
        self.update_ctime();
        Ok(())
    }

    pub fn read_at(&mut self, mut buf: &mut [u8], pos: u64) -> Ext4Result<usize> {
        unsafe {
            let file_size = self.size();
            let block_size = get_block_size(self.superblock());
            let bdev = (*self.inner.fs).bdev;

            if pos >= file_size || buf.is_empty() {
                return Ok(0);
            }
            let to_be_read = buf.len().min((file_size - pos) as usize);
            buf = &mut buf[..to_be_read];

            let inode = self.raw_inode();

            // symlink inline data：短 symlink (< 60B) 目标直接存在 ext4_inode.i_blocks 里，
            // 不需要走块 I/O。如果继续执行下面的块读逻辑，i_blocks 里的字符串会被误当
            // 成块号解析，读到垃圾数据覆盖 buf，导致 read_link() 返回空/乱码。
            // 等价效果就是「ext4 symlink 在 execve 时 i_block 被清空」。
            if self.inode_type() == InodeType::Symlink && file_size < size_of::<[u32; 15]>() as u64
            {
                let content = (inode as *const _ as *const u8).add(offset_of!(ext4_inode, blocks));
                buf.copy_from_slice(slice::from_raw_parts(content.add(pos as usize), to_be_read));
                return Ok(to_be_read);
            }

            let mut block_start = (pos / block_size as u64) as u32;
            // This is inclusive!
            let block_end = ((pos + buf.len() as u64).min(file_size) / block_size as u64) as u32;

            let offset = pos % block_size as u64;
            if offset > 0 {
                let buf = take_mut(&mut buf, block_size as usize - offset as usize);
                let fblock = self.get_inode_fblock_read(block_start)?;
                if fblock != 0 {
                    self.read_block_buffered(fblock, offset as usize, buf)?;
                } else {
                    buf.fill(0);
                }
                block_start += 1;
            }

            let guard = WritebackGuard::new(bdev);
            for block in block_start..block_end {
                let fblock = self.get_inode_fblock_read(block)?;
                if fblock == 0 {
                    take_mut(&mut buf, block_size as usize).fill(0);
                    continue;
                }
                let dst = take_mut(&mut buf, block_size as usize);
                self.read_block_buffered(fblock, 0, dst)?;
            }

            drop(guard);

            assert!(buf.len() < block_size as usize);
            if !buf.is_empty() {
                let fblock = self.get_inode_fblock_read(block_end)?;
                if fblock != 0 {
                    self.read_block_buffered(fblock, 0, buf)?;
                } else {
                    buf.fill(0);
                }
            }

            Ok(to_be_read)
        }
    }

    pub fn write_at(&mut self, mut buf: &[u8], pos: u64) -> Ext4Result<usize> {
        unsafe {
            let mut file_size = self.size();
            let block_size = get_block_size(self.superblock());
            let bdev = (*self.inner.fs).bdev;

            if pos > file_size {
                // Keep regular-file growth dense and explicit. Sparse growth
                // was leaving holes that later tail writes could not extend
                // correctly under cargo's linker pattern.
                self.zero_fill_range(file_size, pos)?;
                file_size = self.size();
            }
            if buf.is_empty() {
                return Ok(0);
            }
            let to_be_written = buf.len();
            let block_size = block_size as usize;
            let mut ifile_blocks = file_size.div_ceil(block_size as u64) as u32;
            let _guard = WritebackGuard::new(bdev);

            let mut get_fblock = |this: &mut Self, block: u32| -> Ext4Result<(u64, bool)> {
                let fblock = this.get_inode_fblock_write(block)?;
                if fblock != 0 {
                    Ok((fblock, false))
                } else if block < ifile_blocks {
                    this.init_inode_fblock(block).map(|fblock| (fblock, true))
                } else {
                    let fblock = this.append_inode_fblock()?;
                    ifile_blocks = ifile_blocks.saturating_add(1);
                    Ok((fblock, true))
                }
            };

            let mut cur_pos = pos;
            if !buf.is_empty() && cur_pos % block_size as u64 != 0 {
                let block = (cur_pos / block_size as u64) as u32;
                let block_off = (cur_pos % block_size as u64) as usize;
                let chunk = take(&mut buf, block_size - block_off);
                let (fblock, newly_allocated) = get_fblock(self, block)?;
                let needs_zero_fill = newly_allocated && (block_off != 0 || chunk.len() < block_size);
                self.write_block_buffered(fblock, block_off, chunk, needs_zero_fill)?;
                cur_pos += chunk.len() as u64;
            }

            if buf.len() >= block_size {
                let full_blocks = buf.len() / block_size;
                let start_block = (cur_pos / block_size as u64) as u32;
                let full_bytes = full_blocks * block_size;
                let full_buf = &buf[..full_bytes];

                for rel in 0..full_blocks {
                    let block = start_block + rel as u32;
                    let (fblock, _) = get_fblock(self, block)?;
                    let block_off = rel * block_size;
                    self.write_block_buffered(
                        fblock,
                        0,
                        &full_buf[block_off..block_off + block_size],
                        false,
                    )?;
                }
                let _ = take(&mut buf, full_bytes);
                cur_pos += full_bytes as u64;
            }

            if !buf.is_empty() {
                let block = (cur_pos / block_size as u64) as u32;
                let chunk = take(&mut buf, block_size);
                let (fblock, newly_allocated) = get_fblock(self, block)?;
                let needs_zero_fill = newly_allocated && chunk.len() < block_size;
                self.write_block_buffered(fblock, 0, chunk, needs_zero_fill)?;
            }

            let end = pos + to_be_written as u64;
            if end > file_size {
                ext4_inode_set_size(self.inner.inode, end);
                self.mark_dirty();
            }
            self.update_mtime();
            self.update_ctime();

            Ok(to_be_written)
        }
    }

    fn truncate(&mut self, size: u64) -> Ext4Result<()> {
        unsafe {
            let bdev = (*self.inner.fs).bdev;
            let _guard = WritebackGuard::new(bdev);
            ext4_fs_truncate_inode(self.inner.as_mut(), size).context("ext4_fs_truncate_inode")?;
        }
        self.update_mtime();
        self.update_ctime();
        Ok(())
    }

    pub fn set_symlink(&mut self, target: &[u8]) -> Ext4Result<()> {
        let block_size = get_block_size(self.superblock());
        if target.len() > block_size as usize {
            // ENAMETOOLONG
            return 36.context("symlink too long");
        }

        unsafe {
            if target.len() < size_of::<u32>() * EXT4_INODE_BLOCKS as usize {
                let ptr = (self.inner.inode as *mut u8).add(offset_of!(ext4_inode, blocks));
                slice::from_raw_parts_mut(ptr, target.len()).copy_from_slice(target);
                ext4_inode_clear_flag(self.inner.inode, EXT4_INODE_FLAG_EXTENTS);
            } else {
                ext4_fs_inode_blocks_init(self.inner.fs, self.inner.as_mut());
                let mut fblock: u64 = 0;
                let mut sblock: u32 = 0;
                ext4_fs_append_inode_dblk(self.inner.as_mut(), &mut fblock, &mut sblock)
                    .context("ext4_fs_append_inode_dblk")?;

                let off = fblock * block_size as u64;
                ext4_block_writebytes(
                    (*self.inner.fs).bdev,
                    off,
                    target.as_ptr() as _,
                    target.len() as _,
                )
                .context("ext4_block_writebytes")?;
            }
            ext4_inode_set_size(self.inner.inode, target.len() as u64);
        }

        Ok(())
    }

    pub fn set_len(&mut self, len: u64) -> Ext4Result<()> {
        let cur_len = self.size();
        if len < cur_len {
            self.truncate(len)?;
        } else if len > cur_len {
            self.zero_fill_range(cur_len, len)?;
        }
        Ok(())
    }
}
