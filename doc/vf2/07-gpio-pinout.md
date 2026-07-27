# VisionFive 2 — GPIO 引脚与复用功能

## 40-Pin GPIO Header 引脚图

| Pin # | 功能              | Pin # | 功能              |
|-------|-------------------|-------|-------------------|
| 1     | 3.3V Power        | 2     | 5V Power          |
| 3     | GPIO58 (I2C SDA)  | 4     | 5V Power          |
| 5     | GPIO57 (I2C SCL)  | 6     | GND               |
| 7     | GPIO55            | 8     | GPIO5 (UART TX)   |
| 9     | GND               | 10    | GPIO6 (UART RX)   |
| 11    | GPIO42            | 12    | GPIO38            |
| 13    | GPIO43            | 14    | GND               |
| 15    | GPIO47            | 16    | GPIO54            |
| 17    | 3.3V Power        | 18    | GPIO51            |
| 19    | GPIO52 (SPI MOSI) | 20    | GND               |
| 21    | GPIO53 (SPI MISO) | 22    | GPIO50            |
| 23    | GPIO48 (SPI SCLK) | 24    | GPIO49 (SPI CE0)  |
| 25    | GND               | 26    | GPIO56            |
| 27    | GPIO45            | 28    | GPIO40            |
| 29    | GPIO37            | 30    | GND               |
| 31    | GPIO39            | 32    | GPIO46 (PWM0)     |
| 33    | GPIO59 (PWM1)     | 34    | GND               |
| 35    | GPIO63            | 36    | GPIO36            |
| 37    | GPIO60            | 38    | GPIO61            |
| 39    | GND               | 40    | GPIO44            |

**电气特性:**
- 每引脚最大电流: **32 mA**
- 全部引脚总计: **< 100 mA**
- I/O 电压: 3.3V

## 外设功能映射

### UART
| 功能 | GPIO | 说明 |
|------|------|------|
| UART0 TX | GPIO5 | Pin 8 |
| UART0 RX | GPIO6 | Pin 10 |

### I2C
| 总线 | SCL | SDA | 说明 |
|------|-----|-----|------|
| I2C0 | GPIO57 (Pin 5) | GPIO58 (Pin 3) | 默认 I2C |
| I2C2 | GPIO3 (CLK) | GPIO2 (DATA) | |
| I2C5 | GPIO19 (CLK) | GPIO20 (DATA) | |
| I2C6 | GPIO16 (CLK) | GPIO17 (DATA) | |

### SPI
| 功能 | GPIO | Pin # |
|------|------|-------|
| SPI0 MOSI | GPIO52 | Pin 19 |
| SPI0 MISO | GPIO53 | Pin 21 |
| SPI0 SCLK | GPIO48 | Pin 23 |
| SPI0 CE0 | GPIO49 | Pin 24 |

### PWM
| 通道 | GPIO | Pin # |
|------|------|-------|
| PWM0 | GPIO46 | Pin 32 |
| PWM1 | GPIO59 | Pin 33 |

### TDM (音频)
| 功能 | GPIO | Pin # |
|------|------|-------|
| TX | GPIO44 | Pin 40 |
| RX | GPIO61 | Pin 38 |
| SYNC | GPIO63 | Pin 35 |
| PCMCLK | GPIO38 | Pin 12 |

### 其他功能
| 功能 | GPIO | 说明 |
|------|------|------|
| 系统重启 | GPIO35 | Active high |
| CAN | 可用 | 40-pin 上可用 |

## 引脚复用

所有 GPIO 可配置为:
- SDIO
- 音频 (TDM)
- SPI
- I2C
- UART
- PWM

具体复用配置见 TRM "IOMUX CFG" 章节。

## 参考

- VisionFive 2 Datasheet: https://doc.rvspace.org/VisionFive2/Datasheet/index.html
- GPIO 开发指南: RVspace 文档门户
- 40-Pin GPIO Header 用户指南: StarFive 官方文档
