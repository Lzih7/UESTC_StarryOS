//! Polling AHCI block driver for the Loongson 2K1000LA on-chip SATA port.
//!
//! The real board exposes a platform AHCI controller at 0x400e_0000, not a
//! PCI-enumerated device.  Bring-up deliberately uses one command slot and a
//! coherent bounce buffer.  Every hardware wait has a deadline so a missing or
//! wedged disk fails probing instead of hanging the kernel.

use core::{hint::spin_loop, ptr};

use axalloc::{UsageKind, global_allocator};
use axdriver_base::{BaseDriverOps, DevError, DevResult, DeviceType};
use axdriver_block::BlockDriverOps;
use axhal::{
    mem::virt_to_phys,
    time::monotonic_time_nanos,
};

const HBA_PADDR: usize = 0x400e_0000;
const HBA_GHC: usize = 0x04;
const HBA_PI: usize = 0x0c;
const HBA_PORTS: usize = 0x100;
const PORT_STRIDE: usize = 0x80;

const PX_CLB: usize = 0x00;
const PX_CLBU: usize = 0x04;
const PX_FB: usize = 0x08;
const PX_FBU: usize = 0x0c;
const PX_IS: usize = 0x10;
const PX_IE: usize = 0x14;
const PX_CMD: usize = 0x18;
const PX_TFD: usize = 0x20;
const PX_SIG: usize = 0x24;
const PX_SSTS: usize = 0x28;
const PX_SERR: usize = 0x30;
const PX_CI: usize = 0x38;

const CMD_ST: u32 = 1 << 0;
const CMD_FRE: u32 = 1 << 4;
const CMD_FR: u32 = 1 << 14;
const CMD_CR: u32 = 1 << 15;
const GHC_AE: u32 = 1 << 31;
const TFD_BSY: u32 = 1 << 7;
const TFD_DRQ: u32 = 1 << 3;
const IS_TFES: u32 = 1 << 30;

const ATA_IDENTIFY: u8 = 0xec;
const ATA_READ_DMA_EXT: u8 = 0x25;
const ATA_WRITE_DMA_EXT: u8 = 0x35;
const ATA_FLUSH_CACHE_EXT: u8 = 0xea;

const SECTOR_SIZE: usize = 512;
const MAX_TRANSFER: usize = 64 * 1024;
const MAX_SECTORS: usize = MAX_TRANSFER / SECTOR_SIZE;
const DMA_SIZE: usize = 0x12_000;
const CL_OFFSET: usize = 0x0000;
const FIS_OFFSET: usize = 0x0400;
const CT_OFFSET: usize = 0x1000;
const DATA_OFFSET: usize = 0x2000;
const WAIT_NS: u64 = 5_000_000_000;
const LA_UNCACHED_DMW: usize = 0x8000_0000_0000_0000;

fn marker_hex32(value: u32) {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    axhal::early_debug_marker(b'[');
    for shift in (0..8).rev() {
        axhal::early_debug_marker(HEX[((value >> (shift * 4)) & 0xf) as usize]);
    }
    axhal::early_debug_marker(b']');
}

pub struct Ls2k1000AhciRootfs {
    mmio: usize,
    port: usize,
    // The allocator owns the cached linear alias. AHCI structures are accessed
    // through DMW0 (uncached) while the controller receives the physical address.
    _dma_alloc_vaddr: usize,
    dma_cpu: usize,
    dma_bus: u64,
    disk_blocks: u64,
    start_block: u64,
    blocks: u64,
}

// Access is serialized by the block layer. The DMA allocation remains owned by
// the device for its entire lifetime and only slot zero is ever submitted.
unsafe impl Send for Ls2k1000AhciRootfs {}
unsafe impl Sync for Ls2k1000AhciRootfs {}

impl Ls2k1000AhciRootfs {
    pub fn probe() -> DevResult<Self> {
        axhal::early_debug_marker(b'n');
        let mmio = LA_UNCACHED_DMW | HBA_PADDR;
        let pages = DMA_SIZE / 4096;
        let dma_alloc_vaddr = global_allocator()
            .alloc_pages(pages, 4096, UsageKind::Dma)
            .map_err(|_| DevError::NoMemory)?;
        let dma_paddr = virt_to_phys(dma_alloc_vaddr.into()).as_usize();
        let dma_cpu = LA_UNCACHED_DMW | dma_paddr;
        unsafe { ptr::write_bytes(dma_cpu as *mut u8, 0, DMA_SIZE) };
        axhal::early_debug_marker(b'o');

        let mut dev = Self {
            mmio,
            port: 0,
            _dma_alloc_vaddr: dma_alloc_vaddr,
            dma_cpu,
            dma_bus: dma_paddr as u64,
            disk_blocks: 0,
            start_block: 0,
            blocks: 0,
        };
        dev.init_controller()?;
        axhal::early_debug_marker(b'p');
        dev.disk_blocks = dev.identify()?;
        axhal::early_debug_marker(b'q');
        if dev.disk_blocks == 0 {
            return Err(DevError::Io);
        }

        let mut mbr = [0u8; SECTOR_SIZE];
        dev.transfer_read(0, &mut mbr)?;
        axhal::early_debug_marker(b'r');
        let (start, blocks) = parse_linux_partition(&mbr, dev.disk_blocks)?;
        axhal::early_debug_marker(b's');
        dev.start_block = start;
        dev.blocks = blocks;
        axhal::early_debug_marker(b'h');
        warn!(
            "[LS2K_AHCI] ready: port={} sig={:#x} disk_blocks={} rootfs_start={} rootfs_blocks={}",
            dev.port,
            dev.port_read(PX_SIG),
            dev.disk_blocks,
            dev.start_block,
            dev.blocks,
        );
        axhal::early_debug_marker(b'i');
        Ok(dev)
    }

    fn init_controller(&mut self) -> DevResult {
        axhal::early_debug_marker(b'A');
        // Preserve the vendor firmware's SoC SATA/PHY initialization. A generic
        // GHC.HR reset clears PI on LS2K1000 and requires undocumented platform
        // reinitialization before the port becomes visible again. U-Boot's
        // `scsi reset` performs that platform sequence before bootm.
        self.write(HBA_GHC, self.read(HBA_GHC) | GHC_AE);
        axhal::early_debug_marker(b'B');
        let pi = self.read(HBA_PI);
        axhal::early_debug_marker(b'C');
        marker_hex32(pi);
        let mut selected = None;
        for port in 0..32 {
            if pi & (1 << port) == 0 {
                continue;
            }
            self.port = port;
            let ssts = self.port_read(PX_SSTS);
            marker_hex32(ssts);
            marker_hex32(self.port_read(PX_SIG));
            if ssts & 0xf == 3 && (ssts >> 8) & 0xf == 1 {
                selected = Some(port);
                break;
            }
        }
        self.port = selected.ok_or(DevError::Io)?;
        axhal::early_debug_marker(b'D');
        self.stop_port()?;
        axhal::early_debug_marker(b'E');

        let cl = self.dma_bus(CL_OFFSET);
        let fis = self.dma_bus(FIS_OFFSET);
        self.port_write(PX_CLB, cl as u32);
        self.port_write(PX_CLBU, (cl >> 32) as u32);
        self.port_write(PX_FB, fis as u32);
        self.port_write(PX_FBU, (fis >> 32) as u32);
        self.port_write(PX_IE, 0); // polling bring-up
        self.port_write(PX_IS, u32::MAX);
        self.port_write(PX_SERR, u32::MAX);
        axhal::early_debug_marker(b'F');
        self.start_port()?;
        axhal::early_debug_marker(b'G');
        Ok(())
    }

    fn identify(&mut self) -> DevResult<u64> {
        self.issue(ATA_IDENTIFY, 0, 1, false)?;
        let data = self.data();
        let word = |n: usize| u16::from_le_bytes([data[n * 2], data[n * 2 + 1]]) as u64;
        let lba48 = word(100) | (word(101) << 16) | (word(102) << 32) | (word(103) << 48);
        let lba28 = word(60) | (word(61) << 16);
        Ok(if lba48 != 0 { lba48 } else { lba28 })
    }

    fn transfer_read(&mut self, block: u64, buf: &mut [u8]) -> DevResult {
        if buf.is_empty() || buf.len() % SECTOR_SIZE != 0 {
            return Err(DevError::InvalidParam);
        }
        let total = buf.len() / SECTOR_SIZE;
        if block.checked_add(total as u64).is_none_or(|end| end > self.disk_blocks) {
            return Err(DevError::InvalidParam);
        }
        let mut done = 0;
        while done < total {
            let sectors = (total - done).min(MAX_SECTORS);
            let bytes = sectors * SECTOR_SIZE;
            self.issue(ATA_READ_DMA_EXT, block + done as u64, sectors as u16, false)?;
            buf[done * SECTOR_SIZE..done * SECTOR_SIZE + bytes]
                .copy_from_slice(&self.data()[..bytes]);
            done += sectors;
        }
        Ok(())
    }

    fn transfer_write(&mut self, block: u64, buf: &[u8]) -> DevResult {
        if buf.is_empty() || buf.len() % SECTOR_SIZE != 0 {
            return Err(DevError::InvalidParam);
        }
        let total = buf.len() / SECTOR_SIZE;
        if block.checked_add(total as u64).is_none_or(|end| end > self.disk_blocks) {
            return Err(DevError::InvalidParam);
        }
        let mut done = 0;
        while done < total {
            let sectors = (total - done).min(MAX_SECTORS);
            let bytes = sectors * SECTOR_SIZE;
            self.data_mut()[..bytes]
                .copy_from_slice(&buf[done * SECTOR_SIZE..done * SECTOR_SIZE + bytes]);
            self.issue(ATA_WRITE_DMA_EXT, block + done as u64, sectors as u16, true)?;
            done += sectors;
        }
        Ok(())
    }

    fn issue(&mut self, command: u8, lba: u64, sectors: u16, write: bool) -> DevResult {
        self.wait_until(|| self.port_read(PX_TFD) & (TFD_BSY | TFD_DRQ) == 0)?;
        unsafe {
            ptr::write_bytes(self.dma_ptr(CL_OFFSET), 0, 32);
            ptr::write_bytes(self.dma_ptr(CT_OFFSET), 0, 256);
        }

        let bytes = if command == ATA_FLUSH_CACHE_EXT {
            0
        } else if command == ATA_IDENTIFY {
            SECTOR_SIZE
        } else {
            sectors as usize * SECTOR_SIZE
        };
        let ctba = self.dma_bus(CT_OFFSET);
        let header = self.dma_ptr(CL_OFFSET);
        let mut flags = 5u16; // 20-byte Register H2D FIS
        if write {
            flags |= 1 << 6;
        }
        unsafe {
            write_u16(header, 0, flags);
            write_u16(header, 2, if bytes == 0 { 0 } else { 1 });
            write_u32(header, 8, ctba as u32);
            write_u32(header, 12, (ctba >> 32) as u32);

            let cfis = self.dma_ptr(CT_OFFSET);
            ptr::write_volatile(cfis.add(0), 0x27);
            ptr::write_volatile(cfis.add(1), 0x80);
            ptr::write_volatile(cfis.add(2), command);
            ptr::write_volatile(cfis.add(4), lba as u8);
            ptr::write_volatile(cfis.add(5), (lba >> 8) as u8);
            ptr::write_volatile(cfis.add(6), (lba >> 16) as u8);
            ptr::write_volatile(cfis.add(7), 1 << 6);
            ptr::write_volatile(cfis.add(8), (lba >> 24) as u8);
            ptr::write_volatile(cfis.add(9), (lba >> 32) as u8);
            ptr::write_volatile(cfis.add(10), (lba >> 40) as u8);
            ptr::write_volatile(cfis.add(12), sectors as u8);
            ptr::write_volatile(cfis.add(13), (sectors >> 8) as u8);

            if bytes != 0 {
                let prdt = self.dma_ptr(CT_OFFSET + 128);
                let data = self.dma_bus(DATA_OFFSET);
                write_u32(prdt, 0, data as u32);
                write_u32(prdt, 4, (data >> 32) as u32);
                write_u32(prdt, 12, (bytes as u32 - 1) | (1 << 31));
            }
        }

        self.port_write(PX_IS, u32::MAX);
        dma_barrier();
        self.port_write(PX_CI, 1);
        let result = self.wait_until(|| self.port_read(PX_CI) & 1 == 0);
        dma_barrier();
        let status = self.port_read(PX_IS);
        if result.is_err() || status & IS_TFES != 0 {
            warn!(
                "LS2K1000 AHCI command failed: cmd={:#x} lba={} sectors={} ci={:#x} is={:#x} tfd={:#x} serr={:#x}",
                command,
                lba,
                sectors,
                self.port_read(PX_CI),
                status,
                self.port_read(PX_TFD),
                self.port_read(PX_SERR),
            );
            self.port_write(PX_IS, status);
            return Err(DevError::Io);
        }
        self.port_write(PX_IS, status);
        Ok(())
    }

    fn flush_disk(&mut self) -> DevResult {
        self.issue(ATA_FLUSH_CACHE_EXT, 0, 0, false)
    }

    fn stop_port(&self) -> DevResult {
        let mut cmd = self.port_read(PX_CMD);
        cmd &= !CMD_ST;
        self.port_write(PX_CMD, cmd);
        self.wait_until(|| self.port_read(PX_CMD) & CMD_CR == 0)?;
        cmd = self.port_read(PX_CMD) & !CMD_FRE;
        self.port_write(PX_CMD, cmd);
        self.wait_until(|| self.port_read(PX_CMD) & CMD_FR == 0)
    }

    fn start_port(&self) -> DevResult {
        self.wait_until(|| self.port_read(PX_CMD) & (CMD_CR | CMD_FR) == 0)?;
        self.port_write(PX_CMD, self.port_read(PX_CMD) | CMD_FRE | CMD_ST);
        Ok(())
    }

    fn wait_until(&self, mut condition: impl FnMut() -> bool) -> DevResult {
        let deadline = monotonic_time_nanos().saturating_add(WAIT_NS);
        while !condition() {
            if monotonic_time_nanos() >= deadline {
                return Err(DevError::Io);
            }
            spin_loop();
        }
        Ok(())
    }

    fn data(&self) -> &[u8] {
        unsafe { core::slice::from_raw_parts(self.dma_ptr(DATA_OFFSET), MAX_TRANSFER) }
    }

    fn data_mut(&mut self) -> &mut [u8] {
        unsafe { core::slice::from_raw_parts_mut(self.dma_ptr(DATA_OFFSET), MAX_TRANSFER) }
    }

    fn dma_ptr(&self, offset: usize) -> *mut u8 {
        (self.dma_cpu + offset) as *mut u8
    }

    fn dma_bus(&self, offset: usize) -> u64 {
        self.dma_bus + offset as u64
    }

    fn port_reg(&self, offset: usize) -> usize {
        HBA_PORTS + self.port * PORT_STRIDE + offset
    }

    fn read(&self, offset: usize) -> u32 {
        unsafe { ptr::read_volatile((self.mmio + offset) as *const u32) }
    }

    fn write(&self, offset: usize, value: u32) {
        unsafe { ptr::write_volatile((self.mmio + offset) as *mut u32, value) }
    }

    fn port_read(&self, offset: usize) -> u32 {
        self.read(self.port_reg(offset))
    }

    fn port_write(&self, offset: usize, value: u32) {
        self.write(self.port_reg(offset), value)
    }
}

impl BaseDriverOps for Ls2k1000AhciRootfs {
    fn device_name(&self) -> &str {
        "ls2k1000-ahci-sda1"
    }

    fn device_type(&self) -> DeviceType {
        DeviceType::Block
    }
}

impl BlockDriverOps for Ls2k1000AhciRootfs {
    fn num_blocks(&self) -> u64 {
        self.blocks
    }

    fn block_size(&self) -> usize {
        SECTOR_SIZE
    }

    fn read_block(&mut self, block_id: u64, buf: &mut [u8]) -> DevResult {
        self.partition_bounds(block_id, buf.len())?;
        self.transfer_read(self.start_block + block_id, buf)?;
        Ok(())
    }

    fn write_block(&mut self, block_id: u64, buf: &[u8]) -> DevResult {
        self.partition_bounds(block_id, buf.len())?;
        self.transfer_write(self.start_block + block_id, buf)?;
        Ok(())
    }

    fn flush(&mut self) -> DevResult {
        self.flush_disk()?;
        Ok(())
    }
}

impl Ls2k1000AhciRootfs {
    fn partition_bounds(&self, block: u64, len: usize) -> DevResult {
        if len == 0 || len % SECTOR_SIZE != 0 {
            return Err(DevError::InvalidParam);
        }
        let count = (len / SECTOR_SIZE) as u64;
        if block.checked_add(count).is_none_or(|end| end > self.blocks) {
            return Err(DevError::InvalidParam);
        }
        Ok(())
    }
}

fn parse_linux_partition(mbr: &[u8; SECTOR_SIZE], disk_blocks: u64) -> DevResult<(u64, u64)> {
    if mbr[510] != 0x55 || mbr[511] != 0xaa {
        return Err(DevError::BadState);
    }
    for index in 0..4 {
        let entry = 446 + index * 16;
        let kind = mbr[entry + 4];
        let start = u32::from_le_bytes(mbr[entry + 8..entry + 12].try_into().unwrap()) as u64;
        let blocks = u32::from_le_bytes(mbr[entry + 12..entry + 16].try_into().unwrap()) as u64;
        if kind == 0x83 && blocks != 0 && start.checked_add(blocks).is_some_and(|end| end <= disk_blocks) {
            return Ok((start, blocks));
        }
    }
    Err(DevError::BadState)
}

unsafe fn write_u16(base: *mut u8, offset: usize, value: u16) {
    unsafe { ptr::write_volatile(base.add(offset).cast::<u16>(), value.to_le()) }
}

unsafe fn write_u32(base: *mut u8, offset: usize, value: u32) {
    unsafe { ptr::write_volatile(base.add(offset).cast::<u32>(), value.to_le()) }
}

#[inline]
fn dma_barrier() {
    unsafe {
        core::arch::asm!("dbar 0", options(nostack, preserves_flags));
    }
}
