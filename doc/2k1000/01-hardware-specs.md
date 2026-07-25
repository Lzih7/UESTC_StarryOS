# 龙芯 2K1000LA 星云板 — 硬件规格

> 来源: [龙芯官方 2K1000LA 产品页](https://www.loongson.cn/product/show?id=8), [Linux 主线 DTS](https://git.kernel.org/pub/scm/linux/kernel/git/torvalds/linux.git/tree/arch/loongarch/boot/dts/loongson-2k1000.dtsi)

## SoC: 龙芯 2K1000LA

| 参数 | 规格 |
|------|------|
| CPU 核心 | **2× LA264** (LoongArch 龙架构, 64-bit) |
| CPU 频率 | **1 GHz** (工业版 800 MHz) |
| 制程 | 40 nm |
| 功耗 | 1~5W (支持 DVFS 动态调频) |
| FPU | 128-bit 向量单元, 峰值 8 GFLOPS |
| L1 Cache (每核) | 32 KB I-cache + 32 KB D-cache |
| L2 Cache | **1 MB** 共享 |
| 内存控制器 | 64-bit DDR3-1066 |
| GPU | 集成, 最高 500 MHz, 支持 OpenVG |
| VPU | H.264/MPEG-4/MPEG-2/MPEG-1/JPEG 硬件解码 |

## 星云板规格

### 内存与存储

| 组件 | 规格 |
|------|------|
| DDR3 RAM | 1 GB (部分 2 GB) |
| SPI NOR Flash | 128 MB (存放 PMON) |
| NAND Flash | 512 MB / 1 GB |
| SD 卡槽 | MicroSD (SDIO, 兼容 SD 2.0/MMC) |

### 连接能力

| 接口 | 详情 |
|------|------|
| 以太网 | **2× 千兆 RJ45** (RGMII, 通过 GMAC) |
| USB | 2× USB 2.0 Type-A + 1× OTG |
| PCIe | **PCIe 2.0 ×1** (RC 模式, 共 2 路, 最高 4 Lane) |
| SATA | SATA 2.0 (3 Gbps) |
| HDMI | HDMI 1.4 (通过 DVO 转换) |

### 低速外设

| 接口 | 数量 | 说明 |
|------|------|------|
| UART | 12 路 | 含调试串口 (ttyS0) |
| I2C | 2 路 | ≤400 Kbps |
| SPI | 1 路 | 主模式, 4 片选 |
| CAN | 2 路 | CAN 2.0, ≤1 Mbps |
| PWM | 4 路 | 32-bit 计数器 |
| GPIO | 64 路 | 多功能复用 |

### 供电与物理参数

| 参数 | 值 |
|------|-----|
| 供电 | 9~36V DC 宽压 (或 12V/2A) |
| 尺寸 | 标准开发板尺寸 |
| 工作温度 | 0~70°C (工业版 -40~85°C) |

## CPU 拓扑

- **2× LA264 应用核心** (LoongArch64) — 同构双核
- 不支持超线程，不支持异构 (与 JH7110 的 4+1+1 不同)

## 启动模式

| 启动介质 | 说明 |
|----------|------|
| SPI Flash | 默认 (存放 PMON) |
| SD 卡 | SDIO |
| NAND Flash | 板载 NAND |
| 网络 | tftp (通过 PMON) |
| USB | U 盘启动 |

## 与 VisionFive 2 的关键对比

| 项目 | VisionFive 2 (JH7110) | 2K1000LA 星云板 |
|------|----------------------|-----------------|
| 架构 | RISC-V (RV64GC) | **LoongArch64** |
| 核心数 | 4×U74 + S7 + E24 | **2×LA264** |
| 频率 | 1.5 GHz | **1 GHz** |
| 内存类型 | LPDDR4 | **DDR3** |
| 启动固件 | OpenSBI + U-Boot | **PMON** |
| UART 类型 | DW APB UART | **NS16550A** |
| 中断控制器 | SiFive PLIC | **Loongson LIOINTC** |
| SBI 支持 | ✅ OpenSBI | ❌ (无标准 SBI) |
