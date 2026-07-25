# VisionFive 2 — 移植参考资源

## JH7110 硬件文档 (必读)

| 文档 | 链接 | 用途 |
|------|------|------|
| **JH7110 TRM V2** (PDF) | https://doc-en.rvspace.org/JH7110/PDF/JH7110_TRM_StarFive_Preliminary_V2.pdf | 外设寄存器地址、内存映射 |
| **JH7110 Datasheet** (PDF) | https://doc-en.rvspace.org/JH7110/PDF/JH7110_Datasheet.pdf | 芯片规格概述 |
| **TRM 在线版** | https://doc-en.rvspace.org/JH7110/TRM/JH7110_TRM/programming_examples.html | 可搜索的在线版本 |

## 启动与固件

| 资源 | 链接 | 用途 |
|------|------|------|
| OpenSBI (StarFive) | https://github.com/starfive-tech/opensbi | SBI 实现 |
| U-Boot (StarFive) | https://github.com/starfive-tech/u-boot | 引导加载器，包含 VF2 板级代码 |
| U-Boot 文档 | https://docs.u-boot.org/en/latest/board/starfive/visionfive2.html | 启动流程详解 |

## Rust OS 项目参考

| 资源 | 链接 | 用途 |
|------|------|------|
| ArceOS (上游) | https://github.com/arceos-org/arceos | 本项目基于的 OS 框架 |
| ArceOS 平台开发指南 | https://arceos.org/ | 如何添加新平台 |
| rustsbi | https://github.com/rustsbi/rustsbi | Rust 实现的 SBI (备选方案) |

## VF2 社区资源

| 资源 | 链接 |
|------|------|
| RVspace 论坛 | https://forum.rvspace.org/ |
| JH7110 TRM 讨论 | https://forum.rvspace.org/t/starfive-jh7110-technical-reference-manual/2116 |
| 板卡版本差异讨论 | https://www.rvspace.org/t/rev-1-2a-vs-rev-1-3b/2075 |
| 52Pi Wiki | https://wiki.52pi.com/index.php?title=ER-0044 |
| Ubuntu RISC-V Wiki | https://wiki.ubuntu.com/RISC-V/StarFive%20VisionFive%202 |
| 产品官方页 | https://www.starfivetech.com/en/index.php?s=hardware&c=show&id=14 |

## RISC-V 规范

| 规格 | 说明 |
|------|------|
| RISC-V SBI v0.3+ | SBI 调用接口 |
| RISC-V Sv39 | 页表格式 (3级, 39-bit 虚拟地址) |
| RISC-V PLIC | 中断控制器规范 |
| RISC-V Sstc | S-mode Timer Compare 扩展 |

## 当前项目关键路径

```
项目根目录/
├── .axconfig.toml           ← 平台配置文件 (需要新增 VF2 配置)
├── src/main.rs              ← OS 主入口
├── src/entry.rs             ← 用户态任务启动
├── arceos/modules/axhal/src/platform/
│   ├── mod.rs               ← 平台注册 (添加 VF2 分支)
│   └── riscv64_qemu_virt/   ← 参照此目录创建 VF2 版本
│       ├── boot.rs          ← 汇编 _start + 页表 (需修改: DDR 0x4000_0000)
│       ├── mod.rs           ← rust_entry() + platform_init()
│       ├── console.rs       ← SBI console (无需修改)
│       ├── irq.rs           ← TODO: PLIC (需填地址)
│       ├── mem.rs           ← 内存区域配置
│       ├── misc.rs          ← SBI shutdown (无需修改)
│       ├── time.rs          ← SBI timer (无需修改)
│       └── mp.rs            ← 多核 (后期)
└── Makefile                 ← 构建脚本 (已有 riscv64 支持)
```
