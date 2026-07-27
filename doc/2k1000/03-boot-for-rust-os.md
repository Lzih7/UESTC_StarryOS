# 龙芯 2K1000LA — 启动流程 (Rust OS 视角)

## 启动链 (2K1000 特有)

```
┌─────────────────────────────────────────────────────────┐
│                    硬件上电                               │
│                  (Power-On Reset)                        │
└──────────────────────┬──────────────────────────────────┘
                       ▼
┌─────────────────────────────────────────────────────────┐
│ 1. PMON (SPI Flash 中的固件)                             │
│    - 龙芯自研 bootloader (非 U-Boot, 非 OpenSBI)         │
│    - 初始化 CPU、DDR、串口                                │
│    - 编译 DTS → DTB，加载到内存                           │
│    - 通过寄存器传递 DTB 地址                               │
│    - 跳转到内核入口                                       │
└──────────────────────┬──────────────────────────────────┘
                       ▼
┌─────────────────────────────────────────────────────────┐
│ 2. Rust OS (内核)                                        │
│    - a0 = 内核参数 (或 DTB 指针)                           │
│    - 接管 CPU，初始化页表                                  │
│    - DMW 窗口可能已被 PMON 配置                            │
└─────────────────────────────────────────────────────────┘
```

## 与 VisionFive 2 启动链对比

| 阶段 | VisionFive 2 | 2K1000 |
|------|-------------|--------|
| 固件 | OpenSBI (M-mode) → U-Boot (S-mode) | **PMON** (单一引导器) |
| SBI 接口 | ✅ SBI v0.3 (console, timer, shutdown) | ❌ **无标准 SBI** |
| 内核传参 | a0=hartid, a1=DTB (SBI 规范) | **PMON 自定义传参** (需确认) |
| DTB 提供 | U-Boot/OpenSBI 传递 | PMON 编译内置 |
| 特权级 | S-mode | 直接最高特权级 (类似 M-mode) |

> **⚠️ 最大差异**: 2K1000 **没有 SBI**！这意味着 Rust OS 不能依赖 `sbi_rt` 做 console/timer/shutdown，必须直接驱动 NS16550A UART 和硬件定时器。

## PMON 基础操作

### 进入 PMON 命令行

上电后在串口看到 PMON 输出时，按 **`c` 键**进入交互模式:

```
PMON>
```

### 常用 PMON 命令

```bash
# 查看环境变量
PMON> env

# 从 U 盘加载内核
PMON> load (usb0,0)/boot/vmlinuz

# 加载 initrd
PMON> initrd (usb0,0)/boot/initrd.img

# 启动 (指定串口参数)
PMON> g console=ttyS0,115200 rdinit=/sbin/init

# 从网络启动
PMON> ifaddr rtl0 192.168.1.100
PMON> load tftp://192.168.1.1/vmlinuz
```

## LoongArch 内核启动传参规范

> 来源: Linux 主线 `arch/loongarch/kernel/head.S`, commit `628c3bb40e9a`

PMON 向内核跳转时通过 CPU 寄存器传递参数：

| 寄存器 | 变量 | 含义 |
|--------|------|------|
| `a0` | `fw_arg0` | **EFI boot flag** (non-UEFI PMON 传 0) |
| `a1` | `fw_arg1` | **FDT (设备树) 指针** |
| `a2` | `fw_arg2` | 固件参数 (PMON 通常传 0) |
| `a3` | `fw_arg3` | 固件参数 (PMON 通常传 0) |

内核入口 `_start()` 应:
```rust
// a0 = fw_arg0 (PMON: 0)
// a1 = fdt_ptr (设备树物理地址)
// a2/a3 = 0
```

### PMON 中加载 Rust OS

```bash
# 从 U 盘加载裸二进制到 DDR 起始地址
PMON> load -r -o 0x00200000 /dev/fs/fat@usb0/code_loongarch64-ls2k1000.bin

# 刷新缓存并跳转执行
PMON> flush -di
PMON> g -e 0x00200000

# 从网络加载
PMON> ifconfig syn0 192.168.1.100
PMON> load -r -o 0x00200000 tftp://192.168.1.30/code_loongarch64-ls2k1000.bin
PMON> flush -di
PMON> g -e 0x00200000
```

> `-r` = raw binary (不解析 ELF), `-o <addr>` = 加载到内存地址, `flush -di` = 刷 I/D-cache

## 串口连接

| 参数 | 值 |
|------|-----|
| 接口 | 板载 UART 排针 (3.3V TTL) |
| 波特率 | **115200**, 8N1 |
| 默认设备 | ttyS0 |
| 控制器 | **NS16550A** @ 0x1FE20000, 时钟 125 MHz |

### 接线

```
USB TTL (3.3V)          2K1000 UART 排针
─────────────           ──────────────
GND  ────────────→      GND
RX   ────────────→      TX
TX   ────────────→      RX
                        ⚠️ VCC 不接
```

## 对当前 Rust OS 的影响

**因为 2K1000 没有 SBI，当前依赖 `sbi_rt` 的所有模块都需要改写**：

| 模块 | QEMU virt (当前) | 2K1000 (需要改) |
|------|-----------------|----------------|
| console.rs | `sbi_rt::console_write_byte()` | **NS16550A 直驱** (drivers/ns16550a) |
| time.rs | `sbi_rt::set_timer()` | **HPET 或 CSR 定时器直驱** |
| misc.rs | `sbi_rt::system_reset()` | **PMC syscon-poweroff** |
| irq.rs | 简单转发 | **LIOINTC 直驱** |
| boot.rs | SBI 传参 | **PMON 传参** (待确认传参规范) |
| mp.rs | `sbi_rt::hart_start()` | **需要不同的核间启动机制** |

> 好消息: LoongArch64 下已经有 NS16550A 依赖 (`ns16550a = "0.5.0"` 在 `axhal/Cargo.toml` 中)，用于 QEMU loongarch64 平台。
