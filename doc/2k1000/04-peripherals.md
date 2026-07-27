# 龙芯 2K1000LA — 外设地址

> 来源: Linux 主线 `loongson-2k1000.dtsi`

## 中断控制器 (LIOINTC)

2K1000 使用龙芯自研 **LIOINTC (Loongson I/O Interrupt Controller)**，不是 RISC-V 的 PLIC。

| 参数 | LIOINTC0 | LIOINTC1 |
|------|----------|----------|
| 兼容性 | `loongson,liointc-2.0` | `loongson,liointc-2.0` |
| 基地址 | **0x1FE0_1400** | **0x1FE0_1440** |
| ISR 寄存器 | 0x1FE0_1040 | 0x1FE0_1048 |
| CPU 中断线 | int0 (CPU IRQ 2) | int1 (CPU IRQ 3) |
| 中断源映射 | 所有外设中断 → int0 | GPIO 部分 → int1 |

**LIOINTC 寄存器布局**:

| 偏移 | 寄存器 | 说明 |
|------|--------|------|
| 0x00-0x3C | 主寄存器 | 中断使能/状态 |
| ISR0 (0x1FE01040) | 中断状态 0 | |
| ISR1 (0x1FE01140) | 中断状态 1 | |

## UART (NS16550A 兼容)

| 参数 | UART0 (调试串口) |
|------|-----------------|
| 兼容性 | `loongson,ls2k1000-uart`, `ns16550a` |
| 基地址 | **0x1FE2_0000** |
| 大小 | 0x10 |
| 时钟频率 | **125 MHz** |
| 波特率除数 | `125000000 / (16 × 115200) = 68` |
| 中断控制器 | LIOINTC0 |
| 中断号 | 0 |

> ⚠️ **与 QEMU virt 的 UART 地址不同**: QEMU 用 `0x1FE0_01E0`, 2K1000 用 `0x1FE2_0000`。但都是 NS16550A 兼容，驱动可复用。

### NS16550A 关键寄存器 (用于直接驱动)

| 偏移 | DLAB=0 | DLAB=1 | 说明 |
|------|--------|--------|------|
| 0x00 | RBR (读) / THR (写) | DLL | 数据 / 分频器低字节 |
| 0x01 | IER | DLM | 中断使能 / 分频器高字节 |
| 0x02 | IIR (读) / FCR (写) | — | 中断标识 / FIFO 控制 |
| 0x03 | LCR | — | 线路控制 (bit7=DLAB) |
| 0x05 | LSR | — | **线路状态** (bit5=THRE, bit0=DR) |

## 定时器

| 定时器 | 基地址 | 说明 |
|--------|--------|------|
| HPET | — | 高精度事件定时器 |
| CPU Timer | CSR | LA264 核内定时器 (TCFG/TVAL) |

> QEMU loongarch64 使用 `timer-frequency = 100_000_000` (100 MHz)，2K1000 的实际定时器频率需确认。

## 关键外设地址

| 外设 | 基地址 | 说明 |
|------|--------|------|
| **UART0** | **0x1FE2_0000** | 调试串口 |
| **LIOINTC0** | **0x1FE0_1400** | 主中断控制器 |
| **LIOINTC1** | **0x1FE0_1440** | 辅中断控制器 |
| Chip ID | 0x1FE0_0000 | 芯片标识 |
| GPIO | 0x1FE0_0500 | 64 路 GPIO |
| 时钟控制器 | 0x1FE0_0480 | LS2K CLK |
| 引脚复用 | 0x1FE0_0420 | Pinctrl |
| RTC | 0x1FE2_7800 | 实时时钟 |
| DMA | 0x1FE0_0C00 | 5 通道 APB DMA |
| NAND | 0x1FE2_6000 | NAND Flash 控制器 |
| MMC (SD) | 0x1FE2_C000 | SD/MMC 控制器 |
| SPI0 | 0x1FFF_0220 | SPI 控制器 |
| I2C2 | 0x1FE2_1000 | I2C 总线 2 |
| I2C3 | 0x1FE2_1800 | I2C 总线 3 |
| **HPET** | **0x1FE2_4000** | 高精度定时器 (125 MHz) |
| **PMC (电源)** | **0x1FE2_7000** | 电源管理 (关机/重启) |

## 定时器 (HPET)

| 参数 | 值 |
|------|-----|
| 兼容性 | `loongson,ls2k-hpet` |
| 基地址 | **0x1FE2_4000** |
| 寄存器范围 | 0x15F |
| 时钟频率 | **125 MHz** |
| 中断控制器 | LIOINTC0 |
| 中断号 | 21 (IRQ_TYPE_LEVEL_LOW) |
| 比较器数量 | 3 (1 个支持 periodic, 3 个支持 oneshot) |
| 主计数器 | 32-bit |

## CPU 定时器 (CSR Timer) — 编程更简单

LoongArch LA264 核内有一个常量频率定时器，通过 CSR 访问，**不需要查 MMIO 地址**：

| 参数 | 值 |
|------|-----|
| 频率 | **100 MHz** (常量, 10ns/tick) |
| TCFG CSR | `0x41` |
| TVAL (oneshot) | 到达 0 后停止在 **-1** |
| 初始化值对齐 | **必须是 4 的倍数** |
| 最大间隔 | 48-bit (`(1UL<<48)-1` 个 tick) |
| 中断清除 | 写 `CSR_TINTCLR_TI` 到 `LOONGARCH_CSR_TINTCLR` |

> **推荐**: 第一阶段用 CSR 定时器 (TCFG/TVAL)，QEMU loongarch64 的 `time.rs` 就是基于此实现，代码几乎可直接复用。

## PMC 关机/重启

| 参数 | 值 |
|------|-----|
| 基地址 | **0x1FE2_7000** |
| 兼容性 | `loongson,ls2k1000-pmc`, `syscon` |

### syscon-poweroff (关机)

| 参数 | 值 |
|------|-----|
| 偏移 | **0x14** |
| 写入值 | **0x3C00** |

### syscon-reboot (重启)

| 参数 | 值 |
|------|-----|
| 偏移 | **0x30** |
| 掩码 | 0x1 |
| 写入值 | 0x1 |

### misc.rs 实现：

```rust
const PMC_BASE: PhysAddr = pa!(0x1FE2_7000);

pub fn terminate() -> ! {
    let pmc = phys_to_virt(PMC_BASE).as_usize() as *mut u32;
    unsafe { pmc.add(0x14 / 4).write_volatile(0x3C00) };
    loop { crate::arch::halt(); }
}
```

## PCI 设备 (在 PCI 总线后面)

| 设备 | PCI 地址 | 说明 |
|------|---------|------|
| **GMAC0** | 3,0 | 千兆以太网 0 |
| **GMAC1** | 3,1 | 千兆以太网 1 |
| **EHCI0** | 4,1 | USB 2.0 Host |
| **OHCI0** | 4,2 | USB 1.1 Host |
| HDA | 7,0 | 高清音频 |
| **SATA** | 8,0 | SATA 2.0 |
| PCIe×6 | 9,0 ~ e,0 | 6 个 PCIe 端口 |

> 注意: GMAC 在 PCI 总线后面，不是直接 MMIO。这意味着网络驱动需要 PCI 枚举。

## QEMU virt vs 2K1000 地址对照

| 外设 | QEMU loongarch64 virt | 2K1000 真实板 |
|------|----------------------|---------------|
| UART | 0x1FE0_01E0 | **0x1FE2_0000** |
| 中断控制器 | QEMU 模拟 | **LIOINTC @ 0x1FE0_1400** |
| RTC | 0x100D_0100 (goldfish) | **0x1FE2_7800** (硬件 RTC) |
| PCI ECAM | 0x2000_0000 | 0x1A00_0000 |
| 定时器 | 100 MHz | 100 MHz |
