# VisionFive 2 — 启动流程 (Rust OS 视角)

## 完整启动链

```
┌─────────────────────────────────────────────────────────┐
│                    硬件上电                               │
│                  (Power-On Reset)                        │
└──────────────────────┬──────────────────────────────────┘
                       ▼
┌─────────────────────────────────────────────────────────┐
│ 1. BootROM (掩膜 ROM, 32KB)                              │
│    - 读取 DIP 开关 MSEL[1:0] 选择启动设备                 │
│    - 从 QSPI/SD/eMMC/UART 加载 U-Boot SPL               │
│    - 执行于 M-mode                                        │
└──────────────────────┬──────────────────────────────────┘
                       ▼
┌─────────────────────────────────────────────────────────┐
│ 2. U-Boot SPL (Secondary Program Loader)                 │
│    - 加载到片上 SRAM (256KB)                              │
│    - 初始化 DDR 控制器、时钟                               │
│    - 从 EEPROM 读取板卡版本 (v1.2A/v1.3B)                 │
│    - 加载 FIT 镜像 (u-boot.itb) 到 DDR                    │
│    - 执行于 M-mode                                        │
└──────────────────────┬──────────────────────────────────┘
                       ▼
┌─────────────────────────────────────────────────────────┐
│ 3. OpenSBI (fw_dynamic.bin)                              │
│    - 运行于 M-mode，提供 SBI 接口                          │
│    - 切换到 S-mode                                        │
│    - 通过 a1 寄存器传递设备树 (DTB) 指针                    │
│    - 跳转到下一级 (Rust OS)                                │
└──────────────────────┬──────────────────────────────────┘
                       ▼
┌─────────────────────────────────────────────────────────┐
│ 4. Rust OS (_start @ 0x4020_0000)                        │
│    - a0 = hartid (当前 CPU ID)                            │
│    - a1 = DTB 指针 (由 OpenSBI 传递)                       │
│    - 执行于 S-mode                                         │
│    - boot.rs: 初始化页表、MMU → rust_entry() → rust_main()│
└─────────────────────────────────────────────────────────┘
```

## 与 QEMU 启动的对比

| 阶段 | QEMU virt | VisionFive 2 |
|------|-----------|--------------|
| 固件 | QEMU 内置 OpenSBI (`-bios fw_dynamic.bin`) | U-Boot SPL 加载 OpenSBI |
| 内核加载地址 | 0x8020_0000 | 0x4020_0000 |
| DTB 来源 | QEMU 生成 | 真实硬件 DTB，由 U-Boot SPL 根据板卡版本选择 |
| CPU 数量 | 可配置 (`-smp N`) | 固定 4 核 U74 |
| 设备 | QEMU 模拟 VirtIO | 真实硬件 (PCIe, NVMe, GMAC 等) |

## 启动方式选择

有两种方式加载 Rust OS:

### 方式 A: U-Boot 加载 (推荐开发阶段)

```bash
# 在 U-Boot 命令行中:
# 从 TFTP 加载
tftp 0x40200000 code_riscv64-starfive-vf2.bin
bootelf 0x40200000

# 或从 SD 卡加载
fatload mmc 0:1 0x40200000 code_riscv64-starfive-vf2.bin
go 0x40200000
```

### 方式 B: 直接替换 U-Boot Proper (生产阶段)

将 Rust OS 作为 FIT 镜像中的 payload，替换 U-Boot Proper:

```
FIT Image (u-boot.itb):
├── OpenSBI (fw_dynamic.bin)     # M-mode
├── Rust OS (kernel.bin)         # S-mode ← 替换 U-Boot Proper
└── DTB (jh7110-*.dtb)
```

这样 OpenSBI 启动后直接跳转到 Rust OS，跳过 U-Boot。

## OpenSBI 传递给 Rust OS 的信息

从 `boot.rs` 中 `_start` 函数可以看到:

```rust
unsafe extern "C" fn _start() -> ! {
    // PC = 0x4020_0000
    // a0 = hartid       ← 当前硬件线程 ID，0 为主核
    // a1 = dtb          ← 设备树在内存中的物理地址
    ...
}
```

### hartid 用于:
- 识别主核 (hartid == 0)：初始化平台、启动内核
- 识别从核 (hartid > 0)：等待主核唤醒

### DTB 用于:
- 解析硬件配置 (内存大小、外设地址、中断路由)
- 替代硬编码的 `.axconfig.toml` 中的地址

## 当前 QEMU 启动入口 vs VF2 启动入口差异

当前 `boot.rs` 中:

```rust
// QEMU virt 版本的页表映射:
BOOT_PT_SV39[0] = (0x0 << 10) | 0xef;        // 0x0000_0000  → (外设)
BOOT_PT_SV39[2] = (0x80000 << 10) | 0xef;     // 0x8000_0000  → (DDR)
BOOT_PT_SV39[0x100] = (0x0 << 10) | 0xef;     // 高地址映射
BOOT_PT_SV39[0x102] = (0x80000 << 10) | 0xef; // 高地址映射
```

**VF2 需要**:
```rust
BOOT_PT_SV39[0] = (0x0 << 10) | 0xef;        // 0x0000_0000  → (外设 + BootROM + SRAM)
BOOT_PT_SV39[1] = (0x40000 << 10) | 0xef;     // 0x4000_0000  → (DDR) ← 关键改动
BOOT_PT_SV39[0x100] = (0x0 << 10) | 0xef;     // 高地址映射
BOOT_PT_SV39[0x101] = (0x40000 << 10) | 0xef; // 高地址映射 ← 对应物理 0x4000_0000
```

**为什么**: Sv39 PTE index = 物理地址 >> 30。0x8000_0000 >> 30 = 2，而 0x4000_0000 >> 30 = 1。

## 需要的 CSR 访问

在 S-mode 下，Rust OS 使用以下 RISC-V CSR:

| CSR | 用途 | 说明 |
|-----|------|------|
| `sie` | 中断使能 | 设置 STIE/SEIE/SSIE |
| `sstatus` | 状态寄存器 | SPP/SUM 位 |
| `stvec` | 中断向量 | 设置 trap 处理函数 |
| `scause` | 中断原因 | 判断中断类型 |
| `stval` | 中断附加信息 | |
| `satp` | 页表基址 | Sv39 模式 |
| `time` | 时间计数器 | RDTIME 指令 |
| `stimecmp` | 定时器比较 | SBI 或 SSTC 扩展 |

## 多核启动 (SMP)

VF2 的 JH7110 有 4 个 U74 核心 (hart 0-3) + S7 监控核心 + E24 协处理器。

Rust OS 只需管理 U74 核心 (RV64GC)。S7 和 E24 保持由 OpenSBI 管理。

```rust
// 从核启动流程 (参考 mp.rs)
// hart 0: 主核，初始化后唤醒 hart 1-3
// hart 1-3: 等待在 OpenSBI，由 SBI HSM 调用唤醒
```

但当前项目 `smp = 1`，多核支持在后续阶段处理。
