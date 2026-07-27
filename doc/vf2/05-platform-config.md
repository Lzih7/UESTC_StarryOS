# VisionFive 2 — 平台配置参数

> 地址来源: Linux mainline `jh7110.dtsi`。所有值已确认。

## 当前 QEMU virt 配置 (.axconfig.toml)

```toml
arch = "riscv64"
platform = "riscv64-qemu-virt"
smp = 1
task-stack-size = 0x40000
ticks-per-sec = 100

[devices]
mmio-regions = [
    [0x0010_1000, 0x1000],       # RTC (goldfish)
    [0x0c00_0000, 0x21_0000],    # PLIC
    [0x1000_0000, 0x1000],       # UART0 (NS16550)
    [0x1000_1000, 0x8000],       # VirtIO MMIO
    [0x3000_0000, 0x1000_0000],  # PCIe ECAM
    [0x4000_0000, 0x4000_0000]   # PCIe MMIO window
]
pci-ecam-base = 0x3000_0000
rtc-paddr = 0x10_1000
timer-frequency = 10_000_000
virtio-mmio-regions = [[0x1000_1000, 0x1000], ...]  # 8 个

[plat]
family = "riscv64-qemu-virt"
kernel-base-paddr = 0x8020_0000
phys-memory-base = 0x8000_0000          # ← QEMU DDR 起始
phys-memory-size = 0x4000_0000          # 1 GB
phys-virt-offset = "0xffff_ffc0_0000_0000"
```

## VisionFive 2 目标配置 (已确认)

```toml
arch = "riscv64"
platform = "riscv64-starfive-vf2"
smp = 4                                 # JH7110 4× U74
task-stack-size = 0x40000
ticks-per-sec = 100

[devices]
mmio-regions = [
    [0x0200_0000, 0x1_0000],        # CLINT
    [0x0c00_0000, 0x400_0000],      # PLIC (136 源)
    [0x1000_0000, 0x1000],          # UART0 (DW APB)
    [0x1001_0000, 0x1000],          # UART1 (DW APB)
    [0x1002_0000, 0x1000],          # UART2 (DW APB)
    [0x1200_0000, 0x1000],          # UART3 (DW APB)
    [0x1201_0000, 0x1000],          # UART4 (DW APB)
    [0x1202_0000, 0x1000],          # UART5 (DW APB)
    [0x1302_0000, 0x1000],          # SYS CRG (时钟控制)
    [0x1601_0000, 0x1000],          # MMC0 (SD/eMMC)
    [0x1602_0000, 0x1000],          # MMC1 (SD/eMMC)
    [0x2b00_0000, 0x1000],          # PCIe0 APB
    [0x94000_0000, 0x1000_0000],    # PCIe0 Config (64-bit)
]
# 无 goldfish-rtc
rtc-paddr = 0
# 无 VirtIO MMIO
virtio-mmio-regions = []
# clock-frequency 由 PLL 运行时决定，SBI 已配好
timer-frequency = 4_000_000            # RISC-V time CSR 频率, 通常是 4 MHz

[plat]
family = "riscv64-starfive-vf2"
kernel-aspace-base = "0xffff_ffc0_0000_0000"
kernel-aspace-size = "0x0000_003f_ffff_f000"
kernel-base-paddr = 0x4020_0000        # DDR 起始 + 2MB
kernel-base-vaddr = "0xffff_ffc0_4020_0000"
phys-bus-offset = 0
phys-memory-base = 0x4000_0000         # ★ JH7110 DDR 起始
phys-memory-size = 0x1_0000_0000      # 4 GB (根据板卡调整)
phys-virt-offset = "0xffff_ffc0_0000_0000"
```

## 改动清单 (逐项对照)

| 参数 | QEMU virt | VisionFive 2 | 重要性 |
|------|-----------|---------------|--------|
| `platform` | `riscv64-qemu-virt` | `riscv64-starfive-vf2` | **必须** |
| `family` | `riscv64-qemu-virt` | `riscv64-starfive-vf2` | **必须** |
| `phys-memory-base` | 0x8000_0000 | **0x4000_0000** | **关键** |
| `kernel-base-paddr` | 0x8020_0000 | **0x4020_0000** | **关键** |
| `kernel-base-vaddr` | 0xffff_ffc0_8020_0000 | **0xffff_ffc0_4020_0000** | **关键** |
| `smp` | 1 | 4 | 可选 (后期) |
| `mmio-regions` | QEMU 虚拟地址 | JH7110 真实地址 | **需要** (真实外设地址完全不同) |
| `pci-ecam-base` | 0x3000_0000 | 0x9_4000_0000 (pcie0) | 需要 (使用 PCIe 时) |
| `rtc-paddr` | 0x10_1000 (goldfish) | **0** (无此设备) | **必须** |
| `timer-frequency` | 10_000_000 | **4_000_000** | **必须** (影响 time.rs) |
| `virtio-mmio-regions` | 8 个 | **[]** (无 VirtIO MMIO) | **必须** |

## 最重要的 5 个改动

1. **`phys-memory-base`**: `0x8000_0000` → **`0x4000_0000`**
2. **`kernel-base-paddr`**: `0x8020_0000` → **`0x4020_0000`**
3. **`rtc-paddr`**: `0x10_1000` → **`0`** (禁用 goldfish-rtc 初始化)
4. **`timer-frequency`**: `10_000_000` → **`4_000_000`** (影响 `ticks_to_nanos` 计算)
5. **`virtio-mmio-regions`**: 8 entries → **`[]`** (VF2 没有 VirtIO MMIO 设备)

## time.rs 中 `NANOS_PER_TICK` 的计算

```rust
// QEMU virt (当前):
const NANOS_PER_TICK: u64 = crate::time::NANOS_PER_SEC / 10_000_000; // 100 ns/tick

// VF2:
const NANOS_PER_TICK: u64 = crate::time::NANOS_PER_SEC / 4_000_000;  // 250 ns/tick
```

> 此值影响 `set_oneshot_timer()` 传入 SBI 的 deadline 参数。频率不对会导致定时器提前或延迟触发。
