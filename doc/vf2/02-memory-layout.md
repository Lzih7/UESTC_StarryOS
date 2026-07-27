# VisionFive 2 (JH7110) — 内存布局

> **移植关键**: JH7110 的 DDR 从 **0x4000_0000** 开始，而 QEMU virt 平台从 **0x8000_0000** 开始。这是移植中最核心的差异。

## 物理内存布局

```
0x0000_0000 ────────────────────────────
              BootROM / 片上外设
0x4000_0000 ────────────────────────────
              DDR 内存起始
              (内核加载于此)
              ...
0x????_???? ────────────────────────────
              DDR 内存结束
              (取决于板卡: 2G/4G/8G)
```

## QEMU virt vs VF2 对比

| 地址范围 | QEMU virt | VisionFive 2 (JH7110) |
|----------|-----------|----------------------|
| DDR 起始 | 0x8000_0000 | **0x4000_0000** |
| 内核加载地址 | 0x8020_0000 | **0x4020_0000** |
| 内核物理基址 | 0x8020_0000 | 0x4020_0000 |
| 物理内存基址 | 0x8000_0000 | **0x4000_0000** |
| 典型内存大小 | 1G (可配) | 2G/4G/8G (硬件固定) |

## 当前 OS 的虚拟地址空间

```
虚拟地址 (高地址)                        物理地址
0xffff_ffc0_0000_0000 ──────────       ───
              内核地址空间                     
0xffff_ffc0_8020_0000 ──────────  →   0x8020_0000 (QEMU)
                                       0x4020_0000 (VF2)  ← 需要修改
              内核代码/数据
0xffff_ffc0_c000_0000 ──────────  →   0xc000_0000
```

`phys-virt-offset` = `0xffff_ffc0_0000_0000`

物理地址加上此偏移即得到虚拟地址。

## 启动页表 (boot.rs) 需要修改

当前 QEMU virt 的启动页表:

```rust
unsafe fn init_boot_page_table() {
    // [0]:   0x0000_0000 → 0x4000_0000 (1G block, 外设)
    BOOT_PT_SV39[0] = (0x0 << 10) | 0xef;
    // [2]:   0x8000_0000 → 0xc000_0000 (1G block, DDR)  ← QEMU virt
    BOOT_PT_SV39[2] = (0x80000 << 10) | 0xef;
    // [0x100]: 高地址映射 0xffff_ffc0_0000_0000 → 开始
    BOOT_PT_SV39[0x100] = (0x0 << 10) | 0xef;
    // [0x102]: 高地址映射 0xffff_ffc0_8000_0000 → 开始
    BOOT_PT_SV39[0x102] = (0x80000 << 10) | 0xef;
}
```

VisionFive 2 需要改为:

```rust
unsafe fn init_boot_page_table() {
    // [0]:   0x0000_0000 → 0x4000_0000 (1G block, 外设 + BootROM)
    BOOT_PT_SV39[0] = (0x0 << 10) | 0xef;
    // [1]:   0x4000_0000 → 0x8000_0000 (1G block, DDR)  ← 改为 [1]
    BOOT_PT_SV39[1] = (0x40000 << 10) | 0xef;
    // [0x100]: 高地址映射 0xffff_ffc0_0000_0000 → 开始
    BOOT_PT_SV39[0x100] = (0x0 << 10) | 0xef;
    // [0x101]: 高地址映射 0xffff_ffc0_4000_0000 → 开始  ← 对应物理 0x4000_0000
    BOOT_PT_SV39[0x101] = (0x40000 << 10) | 0xef;
}
```

**注释**: Sv39 页表中每个 entry 覆盖 1G 地址空间，PTE index N 覆盖虚拟地址 `N * 0x4000_0000`。物理地址 `0x4000_0000` 对应的 index = `0x4000_0000 >> 30` = 1。

## JH7110 TRM 内存映射待查项

| 地址区域 | 内容 | TRM 章节 |
|----------|------|----------|
| 0x0000_0000 | BootROM (32KB) | 2.4.1 |
| 0x????_???? | 片上 SRAM (256KB) | 2.4.1 |
| 0x????_???? | UART0 寄存器 | 2.8 (SYSCON) |
| 0x????_???? | PLIC 寄存器 | 中断章节 |
| 0x????_???? | CLINT 寄存器 | 中断章节 |
| 0x4000_0000 | DDR 起始 | 2.4.1 |

> 具体地址需查阅 JH7110 TRM V2 PDF: https://doc-en.rvspace.org/JH7110/PDF/JH7110_TRM_StarFive_Preliminary_V2.pdf

## .axconfig.toml 关键参数

```toml
[plat]
# VisionFive 2 的核心平台参数
phys-memory-base = 0x4000_0000     # ← 最关键改动
phys-memory-size = 0x1_0000_0000   # 4GB (根据实际板卡)
phys-virt-offset = 0xffff_ffc0_0000_0000  # 可以保持不变
kernel-base-paddr = 0x4020_0000    # ← 改为 DDR 起始 + 2MB
kernel-base-vaddr = 0xffff_ffc0_4020_0000  # ← 对应调整
```
