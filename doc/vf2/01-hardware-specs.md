# StarFive VisionFive 2 — 硬件规格

## 实物图

> 来源: StarFive VisionFive 2 Quick Start Manual, Table 2-1

![VisionFive 2 正面](images/board-top.jpg)

### 正面元件 (#1–#12)

| 编号     | 元件                  | 说明                                   |
| ------ | ------------------- | ------------------------------------ |
| **1**  | **StarFive JH7110** | RISC-V 四核 CPU, RV64GC, 最高 1.5GHz     |
| **2**  | PoE Header          | 以太网供电接口 (需外接 PoE HAT)                |
| **3**  | **Boot Mode Pins**  | 启动模式 DIP 开关 (QSPI/SD/eMMC/UART)      |
| **4**  | 40-Pin GPIO Header  | GPIO, I2C, SPI, UART, PWM, CAN       |
| **5**  | LPDDR4 SDRAM        | 2GB / 4GB / 8GB (取决于配置)              |
| **6**  | Reset Button        | 复位按钮                                 |
| **7**  | **EEPROM**          | 存储板卡版本 (v1.2A/v1.3B), U-Boot 读取选 DTB |
| **8**  | USB-C Port          | 供电 (5-20V DC) + USB 2.0 数据           |
| **9**  | 2-Lane MIPI CSI     | 摄像头输入, 最高 1080p\@30fps               |
| **10** | **PMIC**            | 电源管理芯片 (AXP15060)                    |
| **11** | 2-Pin Fan Header    | 散热风扇接口                               |
| **12** | **GMAC0 PHY**       | 千兆网 PHY0 (YT8531 RGMII)              |

![VisionFive 2 底面](images/board-bottom.jpg)

### 底面/侧面元件 (#13–#25)

| 编号     | 元件                          | 说明                                             |
| ------ | --------------------------- | ---------------------------------------------- |
| **13** | **GMAC1 PHY**               | v1.3B: YT8531 (千兆) / v1.2A: YT8512 (百兆)        |
| **14** | 2 × Ethernet Ports          | 双千兆 RJ45 网口                                    |
| **15** | HDMI 2.0 Port               | 最高 4K\@30fps 或 2K\@60fps                       |
| **16** | 3.5 mm Audio Jack           | 4-pole 立体声音频口                                  |
| **17** | 2 × USB 3.0 Port            | USB 3.0 Type-A (上层)                            |
| **18** | 2 × USB 3.0 Port            | USB 3.0 Type-A (下层)                            |
| **19** | 4-Lane MIPI DSI             | 显示输出, 最高 2K\@30fps                             |
| **20** | **USB 3.0 Host Controller** | VIA VL805 PCIe-to-USB 3.0 桥片                   |
| **21** | 2-Lane MIPI DSI             | 显示输出, 最高 1080p\@30fps                          |
| **22** | **eMMC Socket**             | eMMC 模块插座                                      |
| **23** | **TF Card Slot**            | MicroSD 卡槽, 可启动                                |
| **24** | **QSPI Flash**              | 16MB NOR Flash (U-Boot SPL + OpenSBI + U-Boot) |
| **25** | **M.2 M-Key**               | NVMe SSD (PCIe 2.0 x1)                         |

### 对移植重要的元件

| 编号      | 元件          | 为什么重要                        |
| ------- | ----------- | ---------------------------- |
| #1      | JH7110      | 目标 SoC, DDR\@0x4000\_0000    |
| #3      | Boot Mode   | 切换到 SD 卡启动模式                 |
| #7      | EEPROM      | U-Boot 读取版本选择对应 DTB          |
| #12/#13 | GMAC0/1 PHY | v1.3B 双千兆 vs v1.2A 一百兆一千兆    |
| #20     | VL805       | USB 3.0 通过 PCIe, 与 NVMe 共享带宽 |
| #23     | TF Card     | 存放内核和 rootfs                 |
| #24     | QSPI Flash  | U-Boot/OpenSBI 存放位置 (第一阶段不动) |
| #25     | M.2         | NVMe SSD, 后续可作根盘             |

### 40-Pin GPIO 引脚图

![40-Pin 引脚图](images/40pin.svg)

## SoC: StarFive JH7110

| 参数                 | 规格                                                                        |
| ------------------ | ------------------------------------------------------------------------- |
| 制程                 | TSMC 28nm                                                                 |
| CPU 核心             | 4× SiFive U74 (RV64GC) + 1× S7 监控核心 (RV64IMAC) + 1× E24 协处理器 (RV32IMAFCB) |
| CPU 频率             | 最高 **1.5 GHz** (JH7110)；JH7110S: 1.25 GHz                                 |
| L1 Cache (每 U74 核) | 32 KB I-cache + 32 KB D-cache                                             |
| L2 Cache           | **2 MB** 共享                                                               |
| S7 Monitor Core    | 16 KB L1 I-cache, 8 KB DTIM                                               |
| E24 Co-processor   | 16 KB I-cache, 32 KB TIM A / 32 KB TIM B                                  |
| 内存控制器              | 32-bit LPDDR4/DDR4/LPDDR3/DDR3，最高 **2800 Mbps**                           |
| 片上 SRAM            | 256 KB                                                                    |
| BootROM            | 32 KB                                                                     |

## GPU & 多媒体

| 组件      | 规格                                                  |
| ------- | --------------------------------------------------- |
| GPU     | **IMG BXE-4-32 MC1** (Imagination)，最高 **600 MHz**   |
| GPU API | OpenCL 3.0, OpenGL ES 3.2, Vulkan 1.2               |
| 视频解码    | H.264/H.265 最高 **4K\@60fps**，多流                     |
| 视频编码    | H.265 最高 **1080p\@30fps**，多流                        |
| JPEG    | 编解码器                                                |
| ISP     | StarFive 自研 ISP                                     |
| 音频 DSP  | Cadence Tensilica HiFi-4 (4× 32×32-bit MAC, 可选 FPU) |

## 开发板规格

### 内存与存储

| 组件       | 规格                                                  |
| -------- | --------------------------------------------------- |
| RAM      | 2 GB / **4 GB** / **8 GB** LPDDR4 SDRAM @ 2800 Mbps |
| 启动 Flash | QSPI NOR Flash (16 MB)                              |
| TF 卡槽    | 启动和系统存储                                             |
| eMMC 插座  | 支持 eMMC 模块                                          |
| M.2 连接器  | M-Key (PCIe 2.0 ×1 lane)，支持 NVMe SSD                |

### 连接能力

| 接口         | 详情                                            |
| ---------- | --------------------------------------------- |
| 以太网        | **2× 千兆 RJ45** (Motorcomm YT8531C PHY)        |
| USB Host   | **4× USB 3.0** Type-A (与 PCIe 2.0 ×1 lane 复用) |
| USB Device | 1× USB Device (与 USB-C 口共用)                   |
| USB-C      | 供电 + 数据 (USB 2.0 device mode)                 |

### 显示与摄像头

| 接口              | 规格                                           |
| --------------- | -------------------------------------------- |
| HDMI 2.0        | 最高 **4K\@30fps** 或 **2K\@60fps**             |
| 4-lane MIPI DSI | 最高 **2K\@30fps**                             |
| 2-lane MIPI DSI | 最高 **1080p\@30fps**                          |
| MIPI CSI        | 2-lane 摄像头输入，最高 **1080p\@30fps** (支持 IMX219) |

> ⚠️ 同一时间只能使用一个 MIPI DSI 端口进行显示。

### GPIO 与扩展

| 特性                 | 详情                                            |
| ------------------ | --------------------------------------------- |
| 40-pin GPIO Header | 28× GPIO, I2C, I2S, SPI, UART, PWM, CAN, DMIC |
| 最大 GPIO 电流         | 32 mA/引脚, 总计 < 100 mA                         |
| I/O 电压             | 3.3V 和 5V                                     |
| M.2                | M-Key (PCIe 2.0)                              |
| PoE Header         | 4-pin (需外接 PoE HAT)                           |
| 风扇 Header          | 2-pin                                         |
| 音频接口               | 3.5mm 4-pole 立体声                              |

### 供电

| 供电方式           | 规格                                                |
| -------------- | ------------------------------------------------- |
| USB-C PD       | 5V DC (最低 3A), 最高 30W; 支持 PD 2.0 (9V/12V/15V/20V) |
| GPIO 供电        | 5V DC 通过 GPIO Header (最低 3A)                      |
| PoE            | 通过可选 PoE HAT                                      |
| JH7110 功耗 (空闲) | \~120 mW (睡眠模式)                                   |
| JH7110 功耗 (满载) | \~4,100 mW (SBC); \~3,300 mW (路由/NAS 模式)          |

### 物理参数

| 参数   | 值                        |
| ---- | ------------------------ |
| 尺寸   | 100 × 74 mm              |
| 工作温度 | 0–50 °C (SoC >85 °C 时降频) |
| 认证   | RoHS, FCC, CE            |

## 核心拓扑: 4+1+1

1. **4× U74 应用核心** (RV64GC) — 主要的 Linux 处理器
2. **1× S7 监控核心** (RV64IMAC) — 系统管理/低功耗任务
3. **1× E24 协处理器** (RV32IMAFCB) — 轻量级实时任务

## 总线架构

- **Bus Matrix** with 128-bit AXI4 内存端口, 64-bit 系统/外设端口
- **2 MB L2 Cache** 所有 U74 核共享
- 独立的每核 L1 Cache (32 KB I + 32 KB D)
- 256 KB 片上 SRAM
- 32 KB BootROM

## 启动模式 (DIP 开关)

| 模式             | 说明           |
| -------------- | ------------ |
| QSPI NOR Flash | 1-bit SPI 启动 |
| SDIO 3.0       | TF 卡启动       |
| eMMC           | eMMC 模块启动    |
| UART           | 串行下载         |

