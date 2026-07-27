# VisionFive 2 (JH7110) — 外设地址

> 地址来源: Linux mainline `arch/riscv/boot/dts/starfive/jh7110.dtsi`
> 所有地址已确认，不再有 "待查" 项。

## 中断控制器

### PLIC (Platform-Level Interrupt Controller)

| 属性 | 值 |
|------|-----|
| 兼容性 | `starfive,jh7110-plic`, `sifive,plic-1.0.0` |
| 基地址 | **0x0c00_0000** |
| 大小 | **0x0400_0000** (64 MiB) |
| 中断源数 | 136 (`riscv,ndev = <136>`) |
| `#interrupt-cells` | 1 (单 cell 表示中断号) |
| S-mode 外部中断 | CPU intc 中断 9 |

**PLIC 寄存器布局** (SiFive PLIC v1):

| 偏移 | 寄存器 | 说明 |
|------|--------|------|
| 0x000000 | 中断优先级 1..136 | 每源 4 字节 |
| 0x001000 | 中断使能 (per-context) | context 0 从 0x002000 开始 |
| 0x200000 | 阈值 + Claim/Complete | 每 context 0x1000 |
| context 0 | (S-mode, hart 0) | 阈值@0x200000, claim@0x200004 |
| context 1 | (S-mode, hart 1) | 阈值@0x201000, claim@0x201004 |

### CLINT (Core Local Interruptor)

| 属性 | 值 |
|------|-----|
| 兼容性 | `starfive,jh7110-clint`, `sifive,clint0` |
| 基地址 | **0x0200_0000** |
| 大小 | **0x0001_0000** (64 KiB) |
| 支持 hart 数 | 5 (hart 0-4) |

> CLINT 提供 M-mode timer/software 中断。S-mode 下通过 SBI timer 使用，无需直接访问。

## UART (DesignWare APB UART)

> **⚠️ 重要**: JH7110 使用 **Synopsys DesignWare APB UART** (`snps,dw-apb-uart`)，**不是** NS16550！寄存器布局完全不同。

### UART 实例

| 实例 | 基地址 | PLIC 中断号 | 说明 |
|------|--------|-------------|------|
| **uart0** | **0x1000_0000** | 32 | **默认控制台** |
| uart1 | 0x1001_0000 | 33 | |
| uart2 | 0x1002_0000 | 34 | |
| uart3 | 0x1200_0000 | 45 | |
| uart4 | 0x1201_0000 | 46 | |
| uart5 | 0x1202_0000 | 47 | |
| 时钟 | baudclk → `&syscrg JH7110_SYSCLK_UARTx_CORE` | | PLL 分频，非固定值 |

### DW APB UART 关键寄存器

| 偏移 | DLAB=0 | DLAB=1 | 说明 |
|------|--------|--------|------|
| 0x00 | RBR (读) / THR (写) | DLL | 接收/发送数据，或分频器低字节 |
| 0x04 | IER | DLM | 中断使能，或分频器高字节 |
| 0x08 | IIR (读) / FCR (写) | — | 中断标识 / FIFO 控制 |
| 0x0C | LCR | — | 线路控制 (bit7=DLAB 开关) |
| 0x10 | MCR | — | Modem 控制 |
| 0x14 | LSR | — | **线路状态** (bit5=THRE, bit0=DR) |
| 0x18 | MSR | — | Modem 状态 |
| 0x1C | SCR | — | 暂存寄存器 |

### DW APB UART 初始化序列

```rust
// 1. 设置波特率 (DLAB=1)
let lcr = read_reg(UART_BASE + 0x0C);
write_reg(UART_BASE + 0x0C, lcr | (1 << 7));  // DLAB=1
write_reg(UART_BASE + 0x00, divisor & 0xFF);   // DLL
write_reg(UART_BASE + 0x04, divisor >> 8);      // DLM
write_reg(UART_BASE + 0x0C, lcr & !(1 << 7));   // DLAB=0

// 2. 设置数据格式: 8N1
write_reg(UART_BASE + 0x0C, 0x03);  // 8 bit, 1 stop, no parity

// 3. 使能 FIFO
write_reg(UART_BASE + 0x08, 0x01);  // FCR[0]=1

// 4. 发送字节 (轮询 LSR[5]=THRE)
while (read_reg(UART_BASE + 0x14) & (1 << 5)) == 0 {}
write_reg(UART_BASE + 0x00, byte);

// 5. 接收字节 (轮询 LSR[0]=DR)
while (read_reg(UART_BASE + 0x14) & 1) == 0 {}
let byte = read_reg(UART_BASE + 0x00);
```

### QEMU vs VF2 UART 对比

| 属性 | QEMU virt | VisionFive 2 |
|------|-----------|--------------|
| 控制器 | NS16550A | **DW APB UART** |
| 基地址 | 0x1000_0000 | 0x1000_0000 (巧合相同) |
| 寄存器布局 | NS16550 16C550 | 完全不同的偏移 |
| 波特率除数 | `时钟 / (16 × 波特率)` | `时钟 / (16 × 波特率)` (相同公式) |
| SBI console | ✅ 透明可用 | ✅ 透明可用 |

## 存储控制器

| 实例 | 基地址 | PLIC 中断号 | 类型 |
|------|--------|-------------|------|
| **mmc0** | **0x1601_0000** | 74 | SD/MMC |
| **mmc1** | **0x1602_0000** | 75 | SD/MMC |
| qspi | 0x1301_0000 | — | QSPI NOR Flash |

> MMC 控制器兼容性: `starfive,jh7110-mmc`，基于 Synopsys DesignWare MMC。

## 以太网 (GMAC)

| 实例 | 基地址 | PLIC 中断号 | PHY |
|------|--------|-------------|-----|
| **gmac0** | **0x1603_0000** | 7, 6, 5 (macirq, wake, lpi) | YT8531 (RGMII) |
| **gmac1** | **0x1604_0000** | 78, 77, 76 | YT8531 (v1.3B) / YT8512 (v1.2A) |

> GMAC 兼容性: `starfive,jh7110-dwmac`, `snps,dwmac-5.20`

## PCIe 控制器

| 实例 | Config 基地址 | APB 基地址 |
|------|--------------|------------|
| **pcie0** | **0x9_4000_0000** | **0x2b00_0000** |
| **pcie1** | **0x9_c000_0000** | **0x2c00_0000** |

## 时钟与复位控制器

| 控制器 | 基地址 | 域 |
|--------|--------|-----|
| syscrg | 0x1302_0000 | 系统 (CPU, 总线, 大部分外设) |
| aoncrg | 0x1700_0000 | 常开 (GMAC0, RTC, WDT) |
| stgcrg | 0x1023_0000 | 待机 (USB, PCIe, 安全模块) |

## GPIO / 引脚复用

| 控制器 | 基地址 | 功能 |
|--------|--------|------|
| sysgpio | 0x1304_0000 | 系统域引脚控制 |
| aongpio | 0x1702_0000 | 常开域引脚控制 |

## Rust 生态: jh71xx-pac

JH7110 已有现成的 Rust PAC (Peripheral Access Crate):

| 资源 | 链接 |
|------|------|
| **jh71xx-pac** | https://crates.io/crates/jh71xx-pac |
| **jh71xx-hal** | https://crates.io/crates/jh71xx-hal |
| API 文档 | https://docs.rs/jh71xx-pac/latest/jh71xx_pac/ |
| 源码 | https://codeberg.org/weathered-steel/jh71xx-pac |

```rust
// 直接使用 PAC 寄存器定义
use jh71xx_pac::Peripherals;
let dp = Peripherals::take().unwrap();
dp.uart0.uart_thr.write(|w| w.0(0x48)); // 发送 'H'
```

> 如果移植中需要直接访问外设寄存器，优先使用 `jh71xx-pac`，而非手写地址常量。

## 移植策略建议

### 第一阶段 (最小启动): SBI 服务就够
- Console → SBI `console_write_byte()`
- Timer → SBI `set_timer()`
- 关机 → SBI `system_reset()`
- **不需要任何硬编码地址**

### 第二阶段 (外设中断): 需要 PLIC 地址
- PLIC @ 0x0c00_0000
- UART0 中断号 32
- 实现 PLIC claim/complete 流程

### 第三阶段 (直驱/性能): 需要 UART/MMC 地址
- DW APB UART 需要独立驱动 (不同于 NS16550!)
- MMC 需要 DW MMC 驱动

## SBI 仍然可用

即使知道所有硬件地址，**SBI 服务在真实硬件上仍然可用**。JH7110 上的 OpenSBI 已正确配置 UART/CLINT/PLIC。选择 SBI 还是直驱取决于需求:

| 场景 | 推荐方式 |
|------|---------|
| 早期调试日志 | SBI console (最省事) |
| 高性能串口输出 | DW APB UART 直驱 |
| 系统时钟/定时器 | SBI timer |
| 外部中断 (NVMe, 网卡) | PLIC 直驱 |
| 关机/重启 | SBI system_reset |
