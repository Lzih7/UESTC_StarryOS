# 龙芯 2K1000LA — 参考资源

## 硬件文档

| 文档 | 链接 | 用途 |
|------|------|------|
| 龙芯 2K1000LA 产品页 | https://www.loongson.cn/product/show?id=8 | 芯片规格 |
| 用户手册 V1.0 (PDF) | http://telecom.mirrors.ustc.edu.cn/loongson/docs/2K1000/龙芯2K1000LA处理器用户手册_V1.0.pdf | 寄存器地址、编程指南 |
| CNX Software 评测 | https://www.cnx-software.com/2024/05/07/loongson-2k1000la-dual-core-loongarch-processor-industrial-sbc-iot-gateway/ | 实物照片、评测 |

## 软件资源

| 资源 | 链接 | 用途 |
|------|------|------|
| PMON 源码 | http://cgit.loongnix.org/cgit/pmon-loongson3/ | 引导加载器 |
| Linux 主线 DTS | `arch/loongarch/boot/dts/loongson-2k1000.dtsi` | 外设地址、中断映射 |
| Linux 主线 ref DTS | `arch/loongarch/boot/dts/loongson-2k1000-ref.dts` | 内存布局、板级配置 |
| Kernel commit (2K1000) | `30a5532a3206` (LoongArch: dts for 2K1000) | 参考板设备树 |
| 2K1000LA PMON 学习 | https://blog.csdn.net/m0_71897505/article/details/129523765 | PMON 编译与使用 |
| 2K1000LA 基础教程 | https://blog.csdn.net/sundm75/article/details/138208463 | 上手指南 |

## Rust OS 相关

| 资源 | 链接 | 用途 |
|------|------|------|
| ArceOS loongarch64 平台 | `arceos/modules/axhal/src/platform/loongarch64_qemu_virt/` | 现有平台代码模板 |
| loongArch64 crate | https://crates.io/crates/loongArch64 | LA64 寄存器定义 |
| ns16550a crate | https://crates.io/crates/ns16550a | UART 驱动 (已有依赖) |

## 社区

| 资源 | 链接 |
|------|------|
| 龙芯开源社区 | https://bbs.loongarch.org/ |
| 龙芯派开发资料 | https://bbs.loongarch.org/d/138-la |

## 当前项目关键路径 (loongarch64 相关)

```
arceos/configs/platforms/
├── loongarch64-qemu-virt.toml     ← 参照此文件创建 2K1000 配置
└── loongarch64-ls2k1000.toml      ← 新建

arceos/modules/axhal/src/platform/
├── loongarch64_qemu_virt/         ← 参照此目录结构
│   ├── boot.rs    ← DMW 窗口配置
│   ├── console.rs ← NS16550A (仅需改地址)
│   ├── irq.rs     ← CSR 中断 (需改为 LIOINTC)
│   ├── mem.rs     ← 内存区域
│   ├── misc.rs    ← GED 关机 (需改为 PMC)
│   ├── time.rs    ← CSR 定时器
│   ├── mod.rs     ← 入口
│   └── mp.rs      ← 多核
└── loongarch64_ls2k1000/          ← 新建
```
