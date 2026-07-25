# UESTC Starry OS

> 详细文档见`初赛设计文档.pdf`

UESTC Starry OS 是一个基于 `ArceOS` 与 `starry-next` 演进而来的 Rust 宏内核项目，面向 2025 年全国大学生计算机系统能力大赛内核赛道进行适配与优化，当前重点支持 `riscv64` 和 `loongarch64` 两条架构线。

项目在 `ArceOS` 组件化运行基座之上，补齐并增强了面向 POSIX 语义的进程/线程、虚拟内存、文件系统、信号、网络与系统调用实现，并通过 LTP、busybox、lua、libctest、iperf、netperf、iozone、lmbench、cyclictest 等测试集持续验证功能与性能。

## 项目来源

- 上游仓库：
  - `starry-next`：`https://github.com/arceos-org/starry-next`
  - `ArceOS`：`https://github.com/arceos-org/arceos`
- 参考实现：
  - 2025 年操作系统大赛内核赛道 `starry-mix` 作品
- 当前仓库在上述项目基础上进行了面向比赛场景的大量改造、裁剪与性能优化。

## 目录说明

- `src/`：内核入口与启动脚本，包含 `main.rs`、`init.sh` 等核心运行逻辑。
- `api/`：系统调用与 POSIX 兼容接口实现。
- `core/`：内核核心资源管理逻辑，如任务、内存、VFS 相关抽象。
- `config/`：平台与架构相关配置。
- `arceos/`：ArceOS 基座及其模块代码。
- `auto-test/`：测试脚本、评测辅助工具、日志与比赛文档。
- `vendor/`：本地 vendored 的第三方依赖与补丁副本。

## 快速开始

### 依赖准备

- 安装 Docker。
- 首次运行前准备测试镜像：

```bash
make get_img
```

### 常用命令

```bash
# 构建
make rv_build
make la_build

# 运行
make rv
make la

# 运行指定 LTP case
make rv CASES="accept01 bind05"
make la CASES="access01 clock_getres01"

# 运行 other 测试集
make rv CASES="other"
make la CASES="other"

# 进入 Docker 环境
make docker
```

### 直接进入交互 Shell

默认情况下 `make rv` / `make la` 会启动后自动跑测试集。传入 `BOOT_MODE=shell` 可跳过测试，启动后直接进入交互 shell，便于手动调试与功能验证：

```bash
make rv BOOT_MODE=shell    # riscv64 直接进入 shell
make la BOOT_MODE=shell    # loongarch64 直接进入 shell

# 如需观察内核日志，可追加 LOG=info / LOG=debug
make rv BOOT_MODE=shell LOG=info
```

### 使用自定义扩展盘

默认启动盘是 `sdcard-rv.img` / `sdcard-la.img`（通过 `make get_img` 获取）。若想用自己定制的镜像作为**唯一启动盘**，传入 `EXTRA_DISK=<镜像路径>` 即可，此时不再额外挂载默认测试盘，避免多块盘下根盘选择被扰乱：

```bash
# 1) 生成扩展盘（输出 extra_rv.img / extra_la.img 到仓库根目录）
make extra_imgs

# 2) 用自定义扩展盘启动（直接进入 shell）
make rv BOOT_MODE=shell EXTRA_DISK=extra_rv.img
make la BOOT_MODE=shell EXTRA_DISK=extra_la.img

# 也可使用任意绝对/相对路径的镜像
make rv BOOT_MODE=shell EXTRA_DISK=/path/to/your.img
```

> 说明：`EXTRA_DISK` 作为命令行变量会自动透传给子 make，无需额外配置。当 `EXTRA_DISK` 为空时回退到默认测试盘。

### 真实开发板构建

项目当前支持两块真实开发板，均需在 Docker 中构建。

```bash
# 进入 Docker 环境
make docker

# ==================== VisionFive 2 (RISC-V, JH7110) ====================
make rv_vf2           # 产物: kernel-rv-vf2
# 上板: SD 卡 boot 分区放入内核, U-Boot 中执行:
#   fatload mmc 0:1 0x40200000 code_riscv64-starfive-vf2.bin
#   go 0x40200000

# ==================== 龙芯 2K1000LA 星云板 (LoongArch) ====================
make la_2k            # 产物: kernel-la-2k
# 上板: U 盘放入内核, PMON 中执行:
#   load -r -o 0x00200000 /dev/fs/fat@usb0/code_loongarch64-ls2k1000.bin
#   flush -di
#   g -e 0x00200000
#
# 设置自动启动 (PMON 中执行一次):
#   set al1 "load -r -o 0x00200000 /dev/fs/fat@usb0/code_loongarch64-ls2k1000.bin; flush -di; g -e 0x00200000"
```

## 测试说明

- 所有测试均通过 `src/init.sh` 分发。
- `CASES="..."` 用于选择指定 LTP case；`CASES="other"` 用于运行非 LTP 测试集。
- 当前仓库主要围绕以下测试集进行适配与优化：
  - LTP
  - busybox
  - lua
  - libctest
  - iozone
  - iperf
  - netperf
  - lmbench
  - cyclictest

## 开源协议

- 本仓库主体代码延续上游 `ArceOS/starry-next` 的协议方式，保持与原项目一致：
  - `GPL-3.0-or-later`
  - `Apache-2.0`
  - `MulanPSL-2.0`
- 上述协议来源可见：
  - `arceos/Cargo.toml`
  - `arceos/LICENSE.GPLv3`
  - `arceos/LICENSE.Apache2`
  - `arceos/LICENSE.MulanPSL2`
- 仓库中的第三方依赖与 vendored 组件仍分别遵循其各自声明的许可证，使用、修改与分发时需同时满足对应条款。

