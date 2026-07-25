# VisionFive 2 — Rust OS 移植总览

## 当前状态

Starry Mix OS 基于 [ArceOS](https://github.com/arceos-org/arceos)，当前已支持的 RISC-V 平台：

| 平台 | platform_family | 启动方式 |
|------|-----------------|----------|
| QEMU virt (riscv64) | `riscv64-qemu-virt` | OpenSBI (fw_dynamic) → kernel @ 0x8020_0000 |
| LoongArch QEMU virt | `loongarch64-qemu-virt` | 直接启动 |

## 移植目标

将 Rust OS 移植到真实的 **StarFive VisionFive 2 (JH7110)** 开发板上运行。

### 移植路线

VisionFive 2 的标准启动链是：

```
BootROM → U-Boot SPL → OpenSBI (M-mode) → Rust OS (S-mode)
```

由于 OpenSBI 已经提供了 SBI 调用接口（console、timer、shutdown 等），而我们的 OS 目前正是通过 SBI 使用这些功能，因此**移植的核心工作是调整平台配置（内存布局、地址空间），而非重写驱动**。

## 与 QEMU virt 的关键差异

| 配置项 | QEMU virt (当前) | VisionFive 2 (目标) |
|--------|-------------------|----------------------|
| DDR 起始地址 | 0x8000_0000 | **0x4000_0000** |
| 内核加载地址 | 0x8020_0000 | **0x4020_0000** (或由 OpenSBI 决定) |
| 物理内存大小 | 0x4000_0000 (1G) | **最多 8G** (取决于板卡型号) |
| UART | SBI 控制台 | SBI 控制台 (底层 NS16550 @ ?) |
| 定时器 | SBI timer (SSTC) | SBI timer (SSTC) |
| PLIC | QEMU PLIC | **JH7110 PLIC** (地址不同) |
| CLINT | QEMU CLINT | **JH7110 CLINT** (或 SBI timer 替代) |
| 设备发现 | QEMU 生成 DTB | **真实硬件 DTB** (来自 U-Boot/OpenSBI) |
| RTC | goldfish-rtc @ 0x101000 | **无 goldfish-rtc** (使用板载 RTC 或 SBI) |
| VirtIO | MMIO @ 0x1000_xxxx | **PCIe 或 MMIO** (地址不同) |

## 需要修改的文件

### 1. 平台配置 (新建)

参照 `arceos/modules/axhal/src/platform/riscv64_qemu_virt/` 创建:

```
arceos/modules/axhal/src/platform/riscv64_starfive_vf2/
├── mod.rs        # 平台入口，rust_entry()
├── boot.rs       # 汇编启动，初始化 MMU
├── console.rs    # 控制台 (SBI 或 NS16550)
├── irq.rs        # 中断控制器 (PLIC)
├── mem.rs        # 内存区域
├── misc.rs       # 关机等杂项
├── time.rs       # 定时器
└── mp.rs         # 多核启动 (可选)
```

### 2. 平台注册

修改 `arceos/modules/axhal/src/platform/mod.rs`，添加:

```rust
} else if #[cfg(all(target_arch = "riscv64", platform_family = "riscv64-starfive-vf2"))] {
    mod riscv64_starfive_vf2;
    pub use self::riscv64_starfive_vf2::*;
```

### 3. 配置文件

创建 `.axconfig.toml` 或平台的 defconfig，关键差异:

```toml
arch = "riscv64"
platform = "riscv64-starfive-vf2"
smp = 4

[devices]
# JH7110 的 MMIO 区域 (需根据 TRM 确认)
mmio-regions = [
    # UART, PLIC, CLINT, PCIe, etc.
]

[plat]
family = "riscv64-starfive-vf2"
kernel-base-paddr = 0x4020_0000     # VF2 DDR 起始 0x4000_0000 + 2MB 偏移
phys-memory-base = 0x4000_0000      # JH7110 DDR 起始地址
phys-memory-size = 0x2000_0000      # 假设 4G (根据实际板卡调整)
phys-virt-offset = 0xffff_ffc0_0000_0000
```

### 4. 启动页表

修改 `boot.rs` 中的 `init_boot_page_table()`:

```rust
unsafe fn init_boot_page_table() {
    // VF2 DDR 从 0x4000_0000 开始，不是 0x8000_0000
    // 0x0000_0000..0x4000_0000, VRWX_GAD, 1G block
    BOOT_PT_SV39[0] = (0x0 << 10) | 0xef;
    // 0x4000_0000..0x8000_0000, VRWX_GAD, 1G block  ← 改动
    BOOT_PT_SV39[1] = (0x40000 << 10) | 0xef;        // 原来是 [2] = 0x80000
    // 内核高地址映射也要相应调整...
}
```

## JH7110 关键硬件地址 (待确认)

移植需要用到的 JH7110 外设地址，需要从 TRM 中查找:

| 外设 | QEMU virt 地址 | JH7110 地址 | 状态 |
|------|---------------|-------------|------|
| UART0 | N/A (SBI) | ? | **待查 TRM** |
| PLIC | N/A (SBI) | ? | **待查 TRM** |
| CLINT | N/A (SBI) | ? | **待查 TRM** |
| PCIe ECAM | 0x3000_0000 | ? | **待查 TRM** |

> **注意**: 如果继续使用 SBI 提供的服务（console、timer），UART/CLINT 地址不是必须的。只有需要直接驱动硬件时才需要。

## 移植策略

### 第一阶段: 最小启动 (推荐先做这个)
- 依赖 OpenSBI 的 SBI 服务 (console, timer, shutdown)
- 只修改内存布局 (DDR 从 0x4000_0000 开始)
- 能启动到 shell，通过 SBI console 交互
- 暂不支持 VirtIO/文件系统

### 第二阶段: 设备直驱
- 根据 JH7110 TRM 查询 PLIC 地址，支持外部中断
- UART 直驱 (NS16550 兼容)
- PCIe 初始化，挂载 NVMe/存储

### 第三阶段: 完整功能
- 多核 SMP 启动
- 网络 (千兆以太网)
- 文件系统 (NVMe/eMMC/SD)

## 构建与部署

```bash
# 构建 VF2 内核
make A=riscv64 PLATFORM=riscv64-starfive-vf2 build

# 产物: code_riscv64-starfive-vf2.bin
# 通过 tftp 或 SD 卡部署到 VF2，由 U-Boot 加载
```

在 U-Boot 中加载:
```
tftp 0x40200000 code_riscv64-starfive-vf2.bin
bootelf 0x40200000
# 或
go 0x40200000
```
