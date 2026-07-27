# 龙芯 2K1000LA — 移植检查清单

## 第一阶段: 串口输出

- [x] 获取 2K1000 DTS，提取关键地址:
  - [x] UART0 基地址 → **0x1FE2_0000** (NS16550A, 125 MHz)
  - [x] LIOINTC0 基地址 → **0x1FE0_1400**
  - [x] LIOINTC1 基地址 → **0x1FE0_1440**
  - [x] DDR 起始地址 → **0x0020_0000** (碎片化)
  - [x] PMC 地址 → **0x1FE2_7000** (syscon-poweroff)
- [ ] 创建 `arceos/configs/platforms/loongarch64-ls2k1000.toml`
- [ ] 创建 `arceos/modules/axhal/src/platform/loongarch64_ls2k1000/` 目录
- [ ] 修改 `boot.rs`: DMW 窗口映射 0x0020_0000 (不是 QEMU 的 0x8000_0000)
- [ ] 修改 `console.rs`: UART 地址 → 0x1FE2_0000 (仅改常量)
- [ ] 修改 `misc.rs`: GED → PMC 关机 (0x1FE2_7000)
- [ ] 在 `arceos/modules/axhal/src/platform/mod.rs` 注册新平台
- [ ] 编译通过: `make ARCH=loongarch64 PLATFORM=loongarch64-ls2k1000 build`
- [ ] 用 PMON 加载内核: `PMON> load (usb0,0)/code_loongarch64-ls2k1000.bin && g`
- [ ] 串口 (115200 8N1) 看到启动日志

## 第二阶段: 定时器 + 中断

- [ ] LIOINTC 初始化: 使能 UART0 中断 (LIOINTC0, IRQ 0)
- [ ] HPET 或 CPU Timer 直驱
- [ ] 实现 LIOINTC 中断分发 (ISR0/ISR1 寄存器)

## 第三阶段: 块设备 + shell

- [ ] PCI 枚举 (0x1A00_0000), 发现设备
- [ ] SD/MMC 驱动 (0x1FE2_C000) 或 SATA 驱动
- [ ] 根文件系统挂载
- [ ] 进入 shell

---

## 与 VF2 移植的难度对比

| 项目 | VF2 | 2K1000 |
|------|-----|--------|
| 第一阶段难度 | 低 (SBI 透明) | **中等** (需直驱 NS16550A) |
| 现有驱动复用 | SBI 全家桶 | NS16550A 已有依赖 |
| 最大风险 | 内存布局差异 | **无 SBI + PMON 传参未知** |
| UART 驱动 | 未实现 (DW APB) | **已有 (ns16550a crate)** |
| 中断控制器 | PLIC (未实现) | LIOINTC (需新开发) |

## 已知待确认事项 — 全部已确认 ✅

| 事项 | 状态 | 说明 |
|------|------|------|
| UART0 地址 | ✅ | 0x1FE2_0000, NS16550A, 125 MHz |
| LIOINTC 地址 | ✅ | 0x1FE0_1400 + 0x1FE0_1440 |
| DDR 起始 | ✅ | 0x0020_0000 (碎片化 3 bank, 启动日志确认实际大小) |
| PMON 内核传参 | ✅ | **a0=fw_arg0 (0 for non-EFI), a1=FDT 指针** |
| PMON 内核加载命令 | ✅ | `load -r -o <addr> <file>` → `flush -di` → `g -e <addr>` |
| HPET 基址 | ✅ | **0x1FE2_4000, 125 MHz** |
| CSR 定时器 | ✅ | **TCFG(0x41)/TVAL, 100 MHz** — 推荐用此, QEMU 已有代码 |
| PMC 关机 | ✅ | **0x14, 写 0x3C00** |
| PMC 重启 | ✅ | **0x30, 写 0x1** |
| NS16550A 时钟 | ✅ | 125 MHz
