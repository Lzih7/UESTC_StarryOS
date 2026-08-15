//! DesignWare MMC (dw_mmc) SD card driver for JH7110 / VisionFive 2.
//!
//! Uses PIO (FIFO) mode — no IDMAC DMA required for initial bring-up.
//! Based on Synopsys DWC_mobile_storage databook and Linux dw_mmc driver.
//!
//! MMC1 (sdio1@0x16020000) is connected to the TF card slot on VF2.

use axdriver_base::{BaseDriverOps, DevError, DevResult, DeviceType};
use axdriver_block::BlockDriverOps;
use core::ptr::{read_volatile, write_volatile};

// ============================================================================
// Register offsets (SDMMC_*)
// ============================================================================

const SDMMC_CTRL: usize = 0x000;
const SDMMC_PWREN: usize = 0x004;
const SDMMC_CLKDIV: usize = 0x008;
const SDMMC_CLKENA: usize = 0x010;
const SDMMC_TMOUT: usize = 0x014;
const SDMMC_CTYPE: usize = 0x018;
const SDMMC_BLKSIZ: usize = 0x01C;
const SDMMC_BYTCNT: usize = 0x020;
const SDMMC_INTMASK: usize = 0x024;
const SDMMC_CMDARG: usize = 0x028;
const SDMMC_CMD: usize = 0x02C;
const SDMMC_RESP0: usize = 0x030;
const SDMMC_RESP1: usize = 0x034;
const SDMMC_RESP2: usize = 0x038;
const SDMMC_RESP3: usize = 0x03C;
const SDMMC_RINTSTS: usize = 0x044;
const SDMMC_STATUS: usize = 0x048;
const SDMMC_FIFOTH: usize = 0x04C;
const SDMMC_BMOD: usize = 0x080;
const SDMMC_DATA: usize = 0x200; // FIFO data (IP >= 2.40a)

// ============================================================================
// Bit definitions
// ============================================================================

// CTRL
const CTRL_RESET: u32 = 1 << 0;
const CTRL_FIFO_RESET: u32 = 1 << 1;
const CTRL_DMA_RESET: u32 = 1 << 2;
const CTRL_INT_ENABLE: u32 = 1 << 4;

// CMD
const CMD_START: u32 = 1 << 31;
const CMD_UPD_CLK: u32 = 1 << 21;
const CMD_INIT: u32 = 1 << 15;
const CMD_DAT_WR: u32 = 1 << 10;
const CMD_DAT_EXP: u32 = 1 << 9;
const CMD_RESP_CRC: u32 = 1 << 8;
const CMD_RESP_LONG: u32 = 1 << 7;
const CMD_RESP_EXP: u32 = 1 << 6;
const CMD_SEND_STOP: u32 = 1 << 12;

const fn cmd_idx(n: u32) -> u32 { n & 0x3f }

// RINTSTS
const INT_CMD_DONE: u32 = 1 << 2;
const INT_DATA_OVER: u32 = 1 << 3;
const INT_TXDR: u32 = 1 << 4;
const INT_RXDR: u32 = 1 << 5;
const INT_RCRC: u32 = 1 << 6;
const INT_DCRC: u32 = 1 << 7;
const INT_RTO: u32 = 1 << 8;
const INT_DTO: u32 = 1 << 9;
const INT_ERR: u32 = INT_RCRC | INT_DCRC | INT_RTO | INT_DTO | (1 << 1) | (1 << 10);

// STATUS
const STATUS_DATA_BUSY: u32 = 1 << 9;
const STATUS_FIFO_EMPTY: u32 = 1 << 5;
const STATUS_FIFO_FULL: u32 = 1 << 6;

// CTYPE
const CTYPE_1BIT: u32 = 0;
const CTYPE_4BIT: u32 = 1;

/// SDMMC_GET_FCNT: extract FIFO count from STATUS[29:17]
fn get_fcnt(status: u32) -> u32 {
    (status >> 17) & 0x1fff
}

// ============================================================================
// Driver state
// ============================================================================

pub struct DwMmcSd {
    base: usize,
    block_size: u32,
    num_blocks: u64,
    rca: u32, // Relative Card Address
}

pub struct Vf2SdRootfsBlock {
    inner: DwMmcSd,
    start_block: u64,
    num_blocks: u64,
}

impl DwMmcSd {
    /// Create a new driver instance for the MMC controller at the given MMIO base.
    /// Call `init()` to initialize the controller and SD card.
    pub unsafe fn new(base: usize) -> Self {
        Self {
            base,
            block_size: 512,
            num_blocks: 0,
            rca: 0,
        }
    }

    // ---------- Register access ----------

    #[inline]
    unsafe fn read(&self, offset: usize) -> u32 {
        read_volatile((self.base + offset) as *const u32)
    }

    #[inline]
    unsafe fn write(&self, offset: usize, val: u32) {
        write_volatile((self.base + offset) as *mut u32, val);
    }

    // ---------- Controller init ----------

    /// Reset the controller and configure for SD card operation.
    pub unsafe fn init(&mut self) -> DevResult {
        // 1. Reset controller (CTRL: reset all)
        self.write(SDMMC_CTRL, CTRL_RESET | CTRL_FIFO_RESET | CTRL_DMA_RESET);
        while self.read(SDMMC_CTRL) & (CTRL_RESET | CTRL_FIFO_RESET | CTRL_DMA_RESET) != 0 {
            core::hint::spin_loop();
        }

        // 2. Enable power to the card
        self.write(SDMMC_PWREN, 1);

        // 3. Enable internal clock, disable interrupts
        self.write(SDMMC_INTMASK, 0);
        self.write(SDMMC_CTRL, CTRL_INT_ENABLE);

        // 4. Set timeout (response + data)
        self.write(SDMMC_TMOUT, 0xffff_ffff);

        // 5. Set FIFO threshold (TX watermark=0, RX watermark=1)
        self.write(SDMMC_FIFOTH, (1 << 16) | (0 << 0));

        // 6. Disable clock first, then set divider
        self.write(SDMMC_CLKENA, 0);
        self.update_clock();

        // 7. Set clock divider for 400 kHz (identification mode)
        //    Controller clock is ~50 MHz from syscrg. /125 → 400 kHz.
        self.write(SDMMC_CLKDIV, 124);
        self.update_clock();

        // 8. Enable clock
        self.write(SDMMC_CLKENA, 1);
        self.update_clock();

        // 9. Set bus width to 1-bit initially
        self.write(SDMMC_CTYPE, CTYPE_1BIT);

        // 10. Wait for card to stabilize after power-up (~10ms)
        for _ in 0..100000 {
            core::hint::spin_loop();
        }

        Ok(())
    }

    /// Update clock: send CMD_UPD_CLK command and wait for completion.
    unsafe fn update_clock(&self) {
        self.write(SDMMC_CMD, CMD_START | CMD_UPD_CLK | CMD_INIT);
        for _ in 0..10000 {
            if self.read(SDMMC_CMD) & CMD_START == 0 {
                break;
            }
            core::hint::spin_loop();
        }
    }

    #[inline]
    unsafe fn log_regs(&self, stage: &str) {
        info!(
            "dw_mmc {}: CTRL={:#x} PWREN={:#x} CLKDIV={:#x} CLKENA={:#x} CTYPE={:#x} STATUS={:#x} RINTSTS={:#x}",
            stage,
            self.read(SDMMC_CTRL),
            self.read(SDMMC_PWREN),
            self.read(SDMMC_CLKDIV),
            self.read(SDMMC_CLKENA),
            self.read(SDMMC_CTYPE),
            self.read(SDMMC_STATUS),
            self.read(SDMMC_RINTSTS),
        );
    }

    // ---------- Card initialization ----------

    /// Send a command and return the response.
    unsafe fn send_cmd(&self, cmd: u32, arg: u32, flags: u32) -> DevResult<[u32; 4]> {
        self.write(SDMMC_RINTSTS, 0xffff_ffff);
        self.write(SDMMC_CMDARG, arg);

        // Start bit sometimes takes a moment; check CMD line is free
        for _ in 0..1000 {
            if self.read(SDMMC_STATUS) & (1 << 0) == 0 {
                break;
            }
            core::hint::spin_loop();
        }

        self.write(SDMMC_CMD, CMD_START | flags | cmd_idx(cmd));

        // Wait for completion with timeout
        for _ in 0..100_000 {
            let rint = self.read(SDMMC_RINTSTS);
            if rint & INT_ERR != 0 {
                warn!(
                    "dw_mmc cmd{} failed: arg={:#x} flags={:#x} rint={:#x} status={:#x}",
                    cmd,
                    arg,
                    flags,
                    rint,
                    self.read(SDMMC_STATUS),
                );
                self.write(SDMMC_RINTSTS, rint & INT_ERR);
                return Err(DevError::Io);
            }
            if rint & INT_CMD_DONE != 0 {
                self.write(SDMMC_RINTSTS, INT_CMD_DONE);
                let resp = [
                    self.read(SDMMC_RESP0),
                    self.read(SDMMC_RESP1),
                    self.read(SDMMC_RESP2),
                    self.read(SDMMC_RESP3),
                ];
                info!(
                    "dw_mmc cmd{} ok: arg={:#x} resp0={:#x} resp1={:#x} resp2={:#x} resp3={:#x}",
                    cmd, arg, resp[0], resp[1], resp[2], resp[3]
                );
                return Ok(resp);
            }
            core::hint::spin_loop();
        }
        warn!(
            "dw_mmc cmd{} timeout: arg={:#x} flags={:#x} status={:#x} rint={:#x}",
            cmd,
            arg,
            flags,
            self.read(SDMMC_STATUS),
            self.read(SDMMC_RINTSTS),
        );
        Err(DevError::Io) // timeout
    }

    /// Initialize the SD card. Returns Ok(()) on success.
    pub unsafe fn init_card(&mut self) -> DevResult {
        self.log_regs("before-init-card");

        // CMD0: GO_IDLE_STATE — reset the card
        self.send_cmd(0, 0, 0).ok();

        // CMD8: SEND_IF_COND — check voltage (2.7-3.6V, check pattern 0xAA)
        // arg = 0x1AA = 0b1_1010_1010
        let v = self.send_cmd(8, 0x1aa, CMD_RESP_EXP | CMD_RESP_CRC);
        if v.is_err() {
            // V1 card or no card — try ACMD41 with no voltage
            info!("SD: CMD8 failed, trying V1 init...");
        }

        // ACMD41: SD_SEND_OP_COND — wait for card to leave idle state
        // Send ACMD41 preceded by CMD55 (APP_CMD) with RCA=0
        for _ in 0..1000 {
            // CMD55: APP_CMD
            self.send_cmd(55, 0, CMD_RESP_EXP | CMD_RESP_CRC).ok();
            // 中文注释：ACMD41 返回的是 R3，没有 CRC 位。
            // 之前错误地带了 CMD_RESP_CRC，会在真机上稳定打出 rint=0x42。
            self.send_cmd(41, 0x40ff_8000, CMD_RESP_EXP).ok();
            // Read OCR from response
            let ocr = self.read(SDMMC_RESP0);
            if ocr & (1 << 31) != 0 {
                info!("SD: card power-up done, OCR={:#x}", ocr);
                break; // Card is ready (power up bit set)
            }
            // Delay ~1ms between retries
            for _ in 0..100000 {
                core::hint::spin_loop();
            }
        }

        // CMD2: ALL_SEND_CID — get card ID
        let _cid = self.send_cmd(2, 0, CMD_RESP_EXP | CMD_RESP_CRC | CMD_RESP_LONG)?;

        // CMD3: SEND_RELATIVE_ADDR — get RCA (relative card address)
        let resp = self.send_cmd(3, 0, CMD_RESP_EXP | CMD_RESP_CRC)?;
        self.rca = resp[0] & 0xffff_0000;

        // 中文注释：SEND_CSD 应该在卡还处于 standby 状态时发送。
        // 之前先 CMD7 选卡再发 CMD9，VF2 真机上会直接超时。
        let csd = self.send_cmd(9, self.rca, CMD_RESP_EXP | CMD_RESP_CRC | CMD_RESP_LONG)?;
        // CSD register is in resp[1..3]. For high-capacity SD (CSD v2.0):
        // C_SIZE = (resp[1] >> 8) & 0x3FFFFF; capacity = (C_SIZE + 1) * 512 * 1024
        let c_size = ((csd[2] & 0x3F) << 16) | ((csd[1] >> 16) & 0xFFFF);
        self.num_blocks = ((c_size as u64) + 1) * 1024 * 2; // in 512-byte blocks

        // CMD7: SELECT_CARD — put card in transfer state
        self.send_cmd(7, self.rca, CMD_RESP_EXP | CMD_RESP_CRC)?;

        // ACMD6: SET_BUS_WIDTH — switch to 4-bit mode.  Do not change the
        // controller width unless the card accepted both commands; otherwise
        // the controller and card would use different data-bus widths.
        let four_bit = self
            .send_cmd(55, self.rca, CMD_RESP_EXP | CMD_RESP_CRC)
            .and_then(|_| self.send_cmd(6, 2, CMD_RESP_EXP | CMD_RESP_CRC))
            .is_ok();
        self.write(
            SDMMC_CTYPE,
            if four_bit { CTYPE_4BIT } else { CTYPE_1BIT },
        );
        if !four_bit {
            warn!("SD: ACMD6 failed, keeping the card in 1-bit mode");
        }

        // CMD16: SET_BLOCKLEN = 512
        self.send_cmd(16, 512, CMD_RESP_EXP | CMD_RESP_CRC)?;
        self.block_size = 512;

        // Use a conservative transfer clock.  Older VF2 firmware leaves the
        // JH7110 MMC sampling phase in a different state, on which 25 MHz can
        // produce response CRC errors on the first CMD17.  With a 50 MHz
        // source, divider 4 gives about 6.25 MHz.
        self.write(SDMMC_CLKENA, 0);
        self.update_clock();
        self.write(SDMMC_CLKDIV, 4);
        self.write(SDMMC_CLKENA, 1);
        self.update_clock();

        self.log_regs("after-init-card");
        info!(
            "SD card initialized: RCA={:08x}, {}-bit, ~6.25MHz",
            self.rca,
            if four_bit { 4 } else { 1 },
        );
        Ok(())
    }

    // ---------- Data transfer (PIO) ----------

    /// Read a single block (CMD17).
    unsafe fn read_block_pio(&self, block_idx: u32, buf: &mut [u8]) -> DevResult {
        if block_idx < 8 {
            info!(
                "dw_mmc read begin: block={} blksz={} status={:#x} rint={:#x}",
                block_idx,
                self.block_size,
                self.read(SDMMC_STATUS),
                self.read(SDMMC_RINTSTS),
            );
        }

        // CMD17: READ_SINGLE_BLOCK
        // Clear interrupts
        self.write(SDMMC_RINTSTS, 0xffff_ffff);
        // Set block size and byte count
        self.write(SDMMC_BLKSIZ, self.block_size);
        self.write(SDMMC_BYTCNT, self.block_size);

        // 中文注释：CMD17 是单块读，不应该携带 STOP 标志。
        // 之前带上 CMD_SEND_STOP 后，VF2 真机上读取 rootfs 前几个扇区时
        // 会在后续扇区稳定出现 rint=0x4100 且一个字节都收不到。
        let flags = CMD_RESP_EXP | CMD_RESP_CRC | CMD_DAT_EXP;
        self.write(SDMMC_CMDARG, block_idx);
        self.write(SDMMC_CMD, CMD_START | flags | cmd_idx(17));

        // Wait for data and read from FIFO
        let mut buf_idx = 0;
        loop {
            let rint = self.read(SDMMC_RINTSTS);
            if rint & INT_ERR != 0 {
                warn!(
                    "dw_mmc read failed: block={} rint={:#x} status={:#x} buf_idx={}",
                    block_idx,
                    rint,
                    self.read(SDMMC_STATUS),
                    buf_idx,
                );
                self.write(SDMMC_RINTSTS, rint & INT_ERR);
                return Err(DevError::Io);
            }
            // RX data ready or data transfer over
            if rint & (INT_RXDR | INT_DATA_OVER) != 0 {
                // Read available data from FIFO
                let status = self.read(SDMMC_STATUS);
                let count = get_fcnt(status);
                for _ in 0..count {
                    if buf_idx + 4 <= buf.len() {
                        let word = self.read(SDMMC_DATA);
                        buf[buf_idx] = word as u8;
                        buf[buf_idx + 1] = (word >> 8) as u8;
                        buf[buf_idx + 2] = (word >> 16) as u8;
                        buf[buf_idx + 3] = (word >> 24) as u8;
                        buf_idx += 4;
                    }
                }
                self.write(SDMMC_RINTSTS, INT_RXDR);
            }
            if rint & INT_DATA_OVER != 0 {
                self.write(SDMMC_RINTSTS, INT_DATA_OVER);
                break;
            }
            core::hint::spin_loop();
        }

        // Wait for command done
        let mut cmd_done_seen = false;
        loop {
            let rint = self.read(SDMMC_RINTSTS);
            if rint & INT_CMD_DONE != 0 {
                self.write(SDMMC_RINTSTS, INT_CMD_DONE);
                cmd_done_seen = true;
                break;
            }
            if rint & INT_ERR != 0 {
                warn!(
                    "dw_mmc read cmd-done wait failed: block={} rint={:#x} status={:#x} buf_idx={}",
                    block_idx,
                    rint,
                    self.read(SDMMC_STATUS),
                    buf_idx,
                );
                self.write(SDMMC_RINTSTS, rint & INT_ERR);
                return Err(DevError::Io);
            }
            core::hint::spin_loop();
        }

        if block_idx < 8 {
            info!(
                "dw_mmc read ok: block={} bytes={} cmd_done={} status={:#x}",
                block_idx,
                buf_idx,
                cmd_done_seen,
                self.read(SDMMC_STATUS),
            );
        }
        Ok(())
    }

    /// Write a single block (CMD24).
    unsafe fn write_block_pio(&self, block_idx: u32, buf: &[u8]) -> DevResult {
        if buf.len() != self.block_size as usize {
            return Err(DevError::InvalidParam);
        }

        if block_idx < 8 {
            info!(
                "dw_mmc write begin: block={} blksz={} status={:#x} rint={:#x}",
                block_idx,
                self.block_size,
                self.read(SDMMC_STATUS),
                self.read(SDMMC_RINTSTS),
            );
        }

        self.write(SDMMC_RINTSTS, 0xffff_ffff);
        self.write(SDMMC_BLKSIZ, self.block_size);
        self.write(SDMMC_BYTCNT, self.block_size);

        // 中文注释：CMD24 是单块写，需要同时打开数据阶段和写方向标志。
        let flags = CMD_RESP_EXP | CMD_RESP_CRC | CMD_DAT_EXP | CMD_DAT_WR;
        self.write(SDMMC_CMDARG, block_idx);
        self.write(SDMMC_CMD, CMD_START | flags | cmd_idx(24));

        let mut buf_idx = 0;
        loop {
            let rint = self.read(SDMMC_RINTSTS);
            if rint & INT_ERR != 0 {
                warn!(
                    "dw_mmc write failed: block={} rint={:#x} status={:#x} buf_idx={}",
                    block_idx,
                    rint,
                    self.read(SDMMC_STATUS),
                    buf_idx,
                );
                self.write(SDMMC_RINTSTS, rint & INT_ERR);
                return Err(DevError::Io);
            }

            // 中文注释：TXDR 表示 FIFO 可以继续喂数据。
            // 这里按 FIFO not-full 逐字写入，避免假设固定 FIFO 深度。
            if (rint & INT_TXDR != 0) || (self.read(SDMMC_STATUS) & STATUS_FIFO_FULL == 0) {
                while buf_idx < buf.len() && (self.read(SDMMC_STATUS) & STATUS_FIFO_FULL == 0) {
                    let word = u32::from_le_bytes([
                        buf[buf_idx],
                        buf[buf_idx + 1],
                        buf[buf_idx + 2],
                        buf[buf_idx + 3],
                    ]);
                    self.write(SDMMC_DATA, word);
                    buf_idx += 4;
                }
                self.write(SDMMC_RINTSTS, INT_TXDR);
            }

            if rint & INT_DATA_OVER != 0 {
                self.write(SDMMC_RINTSTS, INT_DATA_OVER);
                break;
            }
            core::hint::spin_loop();
        }

        loop {
            let rint = self.read(SDMMC_RINTSTS);
            if rint & INT_CMD_DONE != 0 {
                self.write(SDMMC_RINTSTS, INT_CMD_DONE);
                break;
            }
            if rint & INT_ERR != 0 {
                warn!(
                    "dw_mmc write cmd-done wait failed: block={} rint={:#x} status={:#x} buf_idx={}",
                    block_idx,
                    rint,
                    self.read(SDMMC_STATUS),
                    buf_idx,
                );
                self.write(SDMMC_RINTSTS, rint & INT_ERR);
                return Err(DevError::Io);
            }
            core::hint::spin_loop();
        }

        while self.read(SDMMC_STATUS) & STATUS_DATA_BUSY != 0 {
            core::hint::spin_loop();
        }

        if block_idx < 8 {
            info!(
                "dw_mmc write ok: block={} bytes={} status={:#x}",
                block_idx,
                buf_idx,
                self.read(SDMMC_STATUS),
            );
        }
        Ok(())
    }
}

impl Vf2SdRootfsBlock {
    const MBR_SIGNATURE_OFFSET: usize = 510;
    const PARTITION_TABLE_OFFSET: usize = 446;
    const PARTITION_ENTRY_SIZE: usize = 16;
    const ROOTFS_PARTITION_INDEX: usize = 1;

    pub(crate) fn from_whole_disk(mut inner: DwMmcSd) -> DevResult<Self> {
        let mut mbr = [0u8; 512];
        inner.read_block(0, &mut mbr)?;

        // 中文注释：VF2 单卡方案固定约定：
        // p1 = FAT32 启动分区，给 U-Boot 读取内核；
        // p2 = ext4 rootfs，给内核挂载为根文件系统。
        // 这里不做通用分区框架，只解析 MBR 的第 2 个分区。
        if mbr[Self::MBR_SIGNATURE_OFFSET] != 0x55 || mbr[Self::MBR_SIGNATURE_OFFSET + 1] != 0xaa {
            warn!("VF2 SD: invalid MBR signature, expected single-card layout with p2 rootfs");
            return Err(DevError::InvalidParam);
        }

        let entry_base = Self::PARTITION_TABLE_OFFSET
            + Self::ROOTFS_PARTITION_INDEX * Self::PARTITION_ENTRY_SIZE;
        let part_type = mbr[entry_base + 4];
        let start_block = u32::from_le_bytes([
            mbr[entry_base + 8],
            mbr[entry_base + 9],
            mbr[entry_base + 10],
            mbr[entry_base + 11],
        ]) as u64;
        let num_blocks = u32::from_le_bytes([
            mbr[entry_base + 12],
            mbr[entry_base + 13],
            mbr[entry_base + 14],
            mbr[entry_base + 15],
        ]) as u64;

        if start_block == 0 || num_blocks == 0 {
            warn!("VF2 SD: partition 2 is missing, please create p2 ext4 rootfs from extra_rv.img");
            return Err(DevError::InvalidParam);
        }

        info!(
            "VF2 SD rootfs partition: type={:#x}, start_lba={}, sectors={}",
            part_type, start_block, num_blocks
        );

        Ok(Self {
            inner,
            start_block,
            num_blocks,
        })
    }
}

// ============================================================================
// AxBlockDevice integration (BaseDriverOps)
// ============================================================================

impl BaseDriverOps for DwMmcSd {
    fn device_name(&self) -> &str {
        "dw-mmc-sd"
    }

    fn device_type(&self) -> DeviceType {
        DeviceType::Block
    }
}

impl BaseDriverOps for Vf2SdRootfsBlock {
    fn device_name(&self) -> &str {
        "dw-mmc-sd-p2"
    }

    fn device_type(&self) -> DeviceType {
        DeviceType::Block
    }
}

// ============================================================================
// BlockDriverOps implementation
// ============================================================================

impl BlockDriverOps for DwMmcSd {
    fn num_blocks(&self) -> u64 {
        self.num_blocks
    }

    fn block_size(&self) -> usize {
        self.block_size as usize
    }

    fn read_block(&mut self, block_id: u64, buf: &mut [u8]) -> DevResult {
        let bs = self.block_size as usize;
        let nblocks = buf.len() / bs;
        for i in 0..nblocks {
            unsafe {
                self.read_block_pio((block_id as u32) + i as u32, &mut buf[i * bs..(i + 1) * bs])?;
            }
        }
        Ok(())
    }

    fn write_block(&mut self, _block_id: u64, _buf: &[u8]) -> DevResult {
        let bs = self.block_size as usize;
        if _buf.len() % bs != 0 {
            return Err(DevError::InvalidParam);
        }
        let nblocks = _buf.len() / bs;
        for i in 0..nblocks {
            unsafe {
                self.write_block_pio(
                    _block_id as u32 + i as u32,
                    &_buf[i * bs..(i + 1) * bs],
                )?;
            }
        }
        Ok(())
    }

    fn flush(&mut self) -> DevResult {
        Ok(())
    }
}

impl BlockDriverOps for Vf2SdRootfsBlock {
    fn num_blocks(&self) -> u64 {
        self.num_blocks
    }

    fn block_size(&self) -> usize {
        self.inner.block_size()
    }

    fn read_block(&mut self, block_id: u64, buf: &mut [u8]) -> DevResult {
        let last = block_id
            .checked_add((buf.len() / self.block_size()) as u64)
            .ok_or(DevError::InvalidParam)?;
        if last > self.num_blocks {
            warn!(
                "VF2 SD rootfs read overflow: block_id={}, req_blocks={}, part_blocks={}",
                block_id,
                buf.len() / self.block_size(),
                self.num_blocks,
            );
            return Err(DevError::InvalidParam);
        }
        self.inner.read_block(self.start_block + block_id, buf)
    }

    fn write_block(&mut self, block_id: u64, buf: &[u8]) -> DevResult {
        let last = block_id
            .checked_add((buf.len() / self.block_size()) as u64)
            .ok_or(DevError::InvalidParam)?;
        if last > self.num_blocks {
            warn!(
                "VF2 SD rootfs write overflow: block_id={}, req_blocks={}, part_blocks={}",
                block_id,
                buf.len() / self.block_size(),
                self.num_blocks,
            );
            return Err(DevError::InvalidParam);
        }
        self.inner.write_block(self.start_block + block_id, buf)
    }

    fn flush(&mut self) -> DevResult {
        Ok(())
    }
}
