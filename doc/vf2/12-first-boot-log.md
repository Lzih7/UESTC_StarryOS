# VisionFive 2 — 首次上板记录

> 日期: 2026-07-08
> 状态: 裸板, 无 SD 卡, 仅串口连接

## 板卡信息

| 项目 | 来源 | 值 |
|------|------|-----|
| 型号 | EEPROM | `VF7110B1` (VisionFive 2 v1.3B) |
| PCB 版本 | EEPROM | `0xb2` |
| BOM 版本 | EEPROM | `A` |
| 内存 | U-Boot SPL | **8 GiB** LPDDR4 (`D008`) |
| eMMC | EEPROM | 无 (`E000`) |
| SPI Flash | U-Boot | gd25lq128, 16 MiB |
| MAC0 | EEPROM | `6c:cf:39:00:af:9a` |
| MAC1 | EEPROM | `6c:cf:39:00:af:9b` |

## 串口连接

- 设备: `/dev/tty.usbserial-1130`
- 波特率: **115200 8N1**
- 接线: Pin 6 (GND) + Pin 8 (UART0 TX) + Pin 10 (UART0 RX)
- 终端: `screen -L /dev/tty.usbserial-1130 115200` (macOS 自带版本较旧, 建议 picocom)

## 启动流程

```
上电
  │
  ▼
U-Boot SPL (SPI Flash → SRAM)
  │  检测: LPDDR4 8GB
  │  启动介质: SPI
  ▼
OpenSBI v1.2 (M-mode, SPI Flash → DDR 0x40000000)
  │  定时器: aclint-mtimer @ 4 MHz
  │  控制台: uart8250
  │  HARTs: 5 (S7 + 4× U74)
  │  跳转: 0x40200000 (S-mode)
  ▼
U-Boot 2021.10 (S-mode, DDR 0x40200000)
  │  CPU: rv64imacu_zba_zbb
  │  DRAM: 8 GiB
  │  SD 卡: 未插入 → distro boot 失败
  ▼
StarFive #   ← U-Boot 命令行
```

## 关键 Log 摘录

### U-Boot SPL

```
U-Boot SPL 2021.10 (Oct 10 2025 - 11:25:33 +0800)
LPDDR4: 8G version: g8ad50857.
Trying to boot from SPI
```

### OpenSBI

```
OpenSBI v1.2
Platform Name             : StarFive VisionFive V2
Platform HART Count       : 5
Platform Timer Device     : aclint-mtimer @ 4000000Hz
Platform Console Device   : uart8250
Firmware Base             : 0x40000000
Firmware Size             : 248 KB
Runtime SBI Version       : 1.0

Domain0 Name              : root
Domain0 Boot HART         : 1
Domain0 HARTs             : 0*,1*,2*,3*,4*
Domain0 Next Address      : 0x0000000040200000
Domain0 Next Arg1         : 0x0000000042200000
Domain0 Next Mode         : S-mode

Boot HART ID              : 1
Boot HART Base ISA        : rv64imafdcbx
Boot HART PMP Count       : 8
Boot HART MIDELEG         : 0x0000000000000222
Boot HART MEDELEG         : 0x000000000000b109
```

### EEPROM

```
StarFive EEPROM format v2
Vendor : StarFive Technology Co., Ltd.
Product full SN: VF7110B1-2318-D008E000-18003718
data version: 0x2
PCB revision: 0xb2
BOM revision: A
Ethernet MAC0 address: 6c:cf:39:00:af:9a
Ethernet MAC1 address: 6c:cf:39:00:af:9b
```

### U-Boot

```
U-Boot 2021.10 (Oct 10 2025 - 11:25:33 +0800), Build: jenkins-github_visionfive2_6.12-16
CPU:   rv64imacu_zba_zbb
Model: StarFive VisionFive V2
DRAM:  8 GiB
MMC:   sdio0@16010000: 0, sdio1@16020000: 1
SF: Detected gd25lq128 with page size 256 Bytes, erase size 4 KiB, total 16 MiB
*** Warning - bad CRC, using default environment

Net:   eth0: ethernet@16030000, eth1: ethernet@16040000

starfive_pcie pcie@2B000000: Port link up.
starfive_pcie pcie@2C000000: Port link down.

Card did not respond to voltage select! : -110
Tring booting distro ...
Device 0: unknown device
StarFive #
```

## 对移植的关键确认

| 检查项 | 预期值 | 实际值 | 状态 |
|--------|--------|--------|------|
| 内核加载地址 | 0x4020_0000 | OpenSBI 跳转 0x40200000 | ✅ |
| 定时器频率 | 4 MHz | `aclint-mtimer @ 4000000Hz` | ✅ |
| DTB 地址 | a1 传入 | `Domain0 Next Arg1: 0x42200000` | ✅ |
| 运行模式 | S-mode | `Domain0 Next Mode: S-mode` | ✅ |
| SBI 版本 | ≥0.3 | `SBI v1.0` | ✅ |
| 板卡版本 | v1.3B | `VF7110B1`, PCB `0xb2` | ✅ |
| 内存 | 需从 EEPROM 读 | 8 GiB (`D008`) | ⚠️ 配置改为 8G |

## HART 分配

```
物理核     OpenSBI HART   作用              对 OS 可用
──────     ────────────    ────              ────────
S7         0               监控核心           ❌ (M-mode)
U74-0      1               引导核 (Boot)      ✅ 主核
U74-1      2               应用核             ✅ (SMP 后期)
U74-2      3               应用核             ✅ (SMP 后期)
U74-3      4               应用核             ✅ (SMP 后期)
```

> ⚠️ **`_start()` 收到的 hartid 是 1，不是 0。** S7 核心 (hart 0) 由 OpenSBI 管理，不暴露给 S-mode。目前 `smp = 1` 只跑主核 hart 1，影响不大。

## 下一步操作

1. 准备一张 FAT32 格式的 SD 卡，放入 `code_riscv64-starfive-vf2.bin`
2. U-Boot 中加载: `fatload mmc 0:1 0x40200000 code_riscv64-starfive-vf2.bin`
3. 跳转执行: `go 0x40200000`
4. 串口观察内核启动日志
