# 龙芯 2K1000LA — 平台移植参考

> 参照 VF2 的移植方法，为 2K1000 星云板新增 loongarch64 实板平台

## 当前 loongarch64 平台

| 平台 | platform_family | 启动方式 |
|------|-----------------|----------|
| QEMU loongarch64 virt | `loongarch64-qemu-virt` | 直接启动 (QEMU 模拟) |
| **2K1000 星云板 (目标)** | `loongarch64-ls2k1000` | **PMON → Rust OS** |

## 与 VF2 移植的关键差异

| 差异项 | VF2 (RISC-V) | 2K1000 (LoongArch) |
|--------|-------------|---------------------|
| SBI 支持 | ✅ SBI v0.3 可用 | ❌ **无 SBI** |
| 控制台 | SBI console (第一阶段) | **NS16550A 直驱** (必须) |
| 定时器 | SBI timer | **CSR 定时器直驱** |
| 关机 | SBI shutdown | **PMC syscon-poweroff** |
| 中断 | PLIC | **LIOINTC** |
| UART 类型 | DW APB (非 NS16550) | **NS16550A** (已有驱动) |
| 内存布局 | 连续 (0x4000_0000 起) | **碎片化** (3 个 bank) |
| 页表 | Sv39 | **LA64 页表 + DMW 窗口** |
| 已有 ns16550a 依赖 | ❌ (不需要, 用 SBI) | ✅ (loongarch64 已用) |

## 需要修改的文件

### 1. 平台配置 (新建)

```
arceos/configs/platforms/loongarch64-ls2k1000.toml
```

关键改动:
```toml
arch = "loongarch64"
platform = "loongarch64-ls2k1000"

[plat]
family = "loongarch64-ls2k1000"
phys-memory-base = 0x0020_0000    # 碎片化, 选第一个 bank
kernel-base-paddr = 0x0020_0000   # PMON 加载地址

[devices]
uart-paddr = 0x1FE2_0000          # ← 与 QEMU 不同!
ged-paddr = 0  # 无 GED, 用 PMC 关机
rtc-paddr = 0  # 无 goldfish RTC
```

### 2. 平台代码 (新建)

```
arceos/modules/axhal/src/platform/loongarch64_ls2k1000/
├── mod.rs        # 平台入口
├── boot.rs       # DMW 窗口配置 (需修改映射范围)
├── console.rs    # NS16550A (地址改为 0x1FE2_0000)
├── irq.rs        # LIOINTC 直驱
├── mem.rs        # 碎片化内存
├── misc.rs       # PMC 关机
├── time.rs       # CSR 定时器
└── mp.rs         # 核间启动
```

### 3. console.rs: QEMU → 2K1000

差异只有一个常量:
```rust
// QEMU:
const UART_BASE: PhysAddr = pa!(axconfig::devices::UART_PADDR); // 0x1FE0_01E0
// 2K1000:
const UART_BASE: PhysAddr = pa!(axconfig::devices::UART_PADDR); // 0x1FE2_0000
```

### 4. boot.rs: QEMU → 2K1000

DMW 窗口需要适配 2K1000 的物理地址:
```asm
# QEMU: DMW0 映射 0x8000_0000 (QEMU 内存基址)
# 2K1000: DMW0 映射 0x0020_0000 (2K1000 DDR 起始)
```

页表需要映射 2K1000 的物理地址区域 (0x0000_0000 ~ 0x1FE2_0000 外设 + 0x0020_0000 DDR)。

### 5. misc.rs: QEMU → 2K1000

```rust
// QEMU: 写 GED 寄存器触发关机
const HALT_ADDR: *mut u8 = phys_to_virt(pa!(axconfig::devices::GED_PADDR)).as_mut_ptr();

// 2K1000: 写 PMC 寄存器触发关机
const PMC_POWEROFF: *mut u32 = phys_to_virt(pa!(0x1FE2_7000)).as_mut_ptr();
// 或使用 syscon-poweroff compatible
```

## 移植策略

### 第一阶段: 串口输出

- 配置 PMON 加载内核
- NS16550A 直驱 (地址 0x1FE2_0000)
- DMW 窗口 + 页表适配
- 能输出 "Hello from 2K1000" 到串口

### 第二阶段: 定时器 + 中断

- CSR 定时器 (HPET 或 CPU timer)
- LIOINTC 初始化
- 外设中断支持

### 第三阶段: 块设备 + 网络

- PCI 枚举 → GMAC/SATA/SD
- 根文件系统挂载
- 进 shell

## 构建命令

```bash
docker run --rm --platform linux/amd64 \
  -v $(pwd):/code -w /code --privileged \
  zhouzhouyi/os-contest:20260510 \
  bash -c 'export PATH=/code/bin:$PATH && \
    make ARCH=loongarch64 PLATFORM=loongarch64-ls2k1000 build'
```
