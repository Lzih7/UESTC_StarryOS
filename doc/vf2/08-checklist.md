# VisionFive 2 — 移植检查清单

## 第一阶段: 最小启动

- [x] 获取 JH7110 TRM，查找并填入以下地址:
  - [x] DDR 起始地址 → **0x4000_0000**
  - [x] UART0 基地址 → **0x1000_0000** (DW APB UART, 非 NS16550!)
  - [x] PLIC 基地址 → **0x0c00_0000**, 大小 0x400_0000
  - [x] CLINT 基地址 → **0x0200_0000**, 大小 0x1_0000
- [ ] 创建 `.axconfig-vf2.toml` 平台配置文件:
  - [ ] `phys-memory-base = 0x4000_0000`
  - [ ] `kernel-base-paddr = 0x4020_0000`
  - [ ] 更新 `kernel-base-vaddr` → `0xffff_ffc0_4020_0000`
  - [ ] 设置 `rtc-paddr = 0` (无 goldfish-rtc)
  - [ ] 设置 `timer-frequency = 4_000_000`
  - [ ] 设置 `virtio-mmio-regions = []`
- [ ] 创建 `arceos/modules/axhal/src/platform/riscv64_starfive_vf2/` 目录
- [ ] 修改 `boot.rs`: 页表 `[1] = (0x40000 << 10) | 0xef`，高地址 `[0x101]`
- [ ] 修改 `mod.rs` (平台入口) — 可从 QEMU virt 直接复制，入口逻辑相同
- [ ] 在 `arceos/modules/axhal/src/platform/mod.rs` 注册新平台
- [ ] 实现 `mem.rs` (内存区域)
- [ ] 编译通过: `make ARCH=riscv64 PLATFORM=riscv64-starfive-vf2 build`
- [ ] 在 VF2 U-Boot 中通过 `tftp` 或 `fatload` 加载内核
- [ ] 内核启动并能通过 SBI console 输出 Hello World

## 第二阶段: 设备驱动

- [ ] PLIC 初始化: 基地址 0x0c00_0000, 136 中断源, claim/complete @ S-mode context 0
- [ ] PLIC 中断使能: UART0=32, MMC0=74, GMAC0=5/6/7
- [ ] UART 直驱 (备选): 需要 DW APB UART 驱动, **不是 NS16550**
- [ ] PCIe 初始化: pcie0 config @ 0x9_4000_0000, APB @ 0x2b00_0000
- [ ] 接入存储设备: MMC0 @ 0x1601_0000 (SD/eMMC)
- [ ] `timer-frequency = 4_000_000` → `NANOS_PER_TICK` 正确计算

## 第三阶段: 完整功能

- [ ] 多核 SMP (hart 1-3)
- [ ] 以太网驱动: GMAC0 @ 0x1603_0000, GMAC1 @ 0x1604_0000
- [ ] 文件系统挂载
- [ ] 运行测试用例 (LTP/lmbench)

---

## 已知待确认事项

| 事项 | 状态 | 说明 |
|------|------|------|
| JH7110 UART 类型 | ✅ 已确认 | **DW APB UART** (snps,dw-apb-uart), 非 NS16550 |
| JH7110 UART0 地址 | ✅ 已确认 | 0x1000_0000, IRQ 32 |
| JH7110 PLIC 地址 | ✅ 已确认 | 0x0c00_0000, 136 源, SiFive PLIC v1 |
| JH7110 CLINT 地址 | ✅ 已确认 | 0x0200_0000, 5 harts |
| RDTIME 频率 | ✅ 已确认 | 4 MHz (timer-frequency = 4_000_000) |
| UART 时钟 | ⚠️ 动态 | 由 syscrg PLL 提供，运行时确定。SBI 已配好 |
| 内核加载方式 | ⚠️ 待定 | tftp (开发) vs 替换 FIT payload (生产) |
| 板卡版本 | ⚠️ 待定 | v1.2A 还是 v1.3B？影响 GMAC1 PHY |

## 关键发现: UART 类型差异

移植中最大的"坑"可能是 UART 类型:
- QEMU virt: **NS16550A** (8250 兼容)
- JH7110: **Synopsys DesignWare APB UART**

两者寄存器布局完全不一样。好消息是第一阶段用 SBI console 完全不需要 UART 驱动。

如果第二阶段要直驱 UART，可以参考 Rust 生态:
- `jh71xx-pac` 已有完整 UART 寄存器定义: https://docs.rs/jh71xx-pac/latest/jh71xx_pac/uart0/index.html
