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

- `src/`：内核入口与启动脚本，包含 `main.rs` 及 `1.sh`/`2.sh`/`3.sh` 等核心运行逻辑。
- `api/`：系统调用与 POSIX 兼容接口实现。
- `core/`：内核核心资源管理逻辑，如任务、内存、VFS 相关抽象。
- `config/`：平台与架构相关配置。
- `arceos/`：ArceOS 基座及其模块代码。
- `auto-test/`：测试脚本、评测辅助工具、日志与比赛文档。
- `vendor/`：本地 vendored 的第三方依赖与补丁副本。

## 快速开始

### 依赖准备

- 安装 Docker。
- 将对应阶段的压缩包放到项目根目录（或 `arceos/`），执行解压脚本生成磁盘镜像：

| 脚本 | RUN_TYPE | 源压缩包（放到对应位置） | 产物（`arceos/` 下） |
|------|----------|-------------------------|---------------------|
| `./gen1_img.sh` | 1 初赛 | 项目根目录 `sdcard-{rv,la}.img.xz` | `sdcard-{rv,la}.img` |
| `./gen2_img.sh` | 2 决赛线上 | 项目根目录 `sdcard-{rv,la}-pub.img.gz` | `sdcard-{rv,la}-pub.img` |
| `./gen3_img.sh` | 3 决赛现场 | 项目根目录 `alpine-linux-{riscv64,loongarch64}-ext4fs.img.xz` | `alpine-linux-{riscv64,loongarch64}-ext4fs.img` |

```bash
# 示例：准备初赛镜像
./gen1_img.sh

# 强制重新解压
FORCE=1 ./gen2_img.sh
```

> 镜像压缩包需从 GitHub Release 或百度网盘自行获取，项目不提供自动下载。

### 常用命令

```bash
# 构建
make rv_build
make la_build

# 运行
make rv
make la

# 运行指定 LTP case
make rv RUN_TYPE=1 CASES="accept01 bind05"
make la RUN_TYPE=1 CASES="access01 clock_getres01"

# 运行 other 测试集
make rv RUN_TYPE=1 CASES="other"
make la RUN_TYPE=1 CASES="other"

# 进入 Docker 环境
make docker
```

### 交互式启动（RUN_TYPE=4）

默认启动模式为 `RUN_TYPE=4`。在交互终端运行，或者先用 `make docker` 进入容器。选择一个架构启动。

```bash
make rv
make la
```

内核挂载文件系统后，在 tmpfs 的 `/tmp/starry-bin` 建立 BusyBox 命令链接，再进入交互式 shell。该目录与系统命令目录均在 `PATH` 中。看到 `starry#` 后可直接输入 `ls /`、`pwd` 或 `cat` 等命令，输入 `exit` 会关闭 QEMU。两个架构默认各用 1 核、1 GiB，可以通过 `RV_SMP`、`RV_MEM` 或 `LA_SMP`、`LA_MEM` 覆盖。手动试用时可加 `SNAPSHOT=y`，磁盘写入会留在临时快照里。

镜像缺少 `/bin/sh` 时，交互启动会创建指向 BusyBox 的符号链接，供带 `#!/bin/sh` 的脚本使用。例如在 `/musl` 中可以手动运行 `ENOUGH=50000 ./lmbench_testcode.sh`。

其他模式由 `RUN_TYPE=1`（初赛）、`RUN_TYPE=2`（决赛线上）和 `RUN_TYPE=3`（决赛现场）选择。

### 磁盘镜像

启动盘根据 `RUN_TYPE` 自动选择，无需手动指定：

| RUN_TYPE | riscv64 | loongarch64 |
|----------|---------|-------------|
| 1（初赛） | `arceos/sdcard-rv.img` | `arceos/sdcard-la.img` |
| 2（决赛线上） | `arceos/sdcard-rv-pub.img` | `arceos/sdcard-la-pub.img` |
| 3（决赛现场） | `arceos/alpine-linux-riscv64-ext4fs.img` | `arceos/alpine-linux-loongarch64-ext4fs.img` |
| 4（默认，交互式 shell） | `arceos/sdcard-rv.img` | `arceos/sdcard-la.img` |

如需覆盖，可通过 `DISK_IMG` 指定（相对于 `arceos/` 目录或绝对路径）：

```bash
make rv DISK_IMG=sdcard-rv-pub.img
```

### Docker 开发流程

日常开发在 Docker 中完成构建与测试，推荐清理后重跑保证可复现：

**初赛模式**（`RUN_TYPE=1`，SMP=1 MEM=1G，轻量快速）：

```bash
# 全量测试
make -C arceos clean; make clean && make rv RUN_TYPE=1 LOG=warn SNAPSHOT=y | tee rv.log
make -C arceos clean; make clean && make la RUN_TYPE=1 LOG=warn SNAPSHOT=y | tee la.log

# 仅 other 测试集（跳过 LTP）
make -C arceos clean; make clean && make rv RUN_TYPE=1 CASES="other" LOG=warn SNAPSHOT=y | tee rv.log
make -C arceos clean; make clean && make la RUN_TYPE=1 CASES="other" LOG=warn SNAPSHOT=y | tee la.log
```

**决赛模式**（`RUN_TYPE=2`，SMP=8/12 MEM=16G/36G）：

```bash
# 全量测试
make -C arceos clean; make clean && make rv RUN_TYPE=2 LOG=warn SNAPSHOT=y | tee rv.log
make -C arceos clean; make clean && make la RUN_TYPE=2 LOG=warn SNAPSHOT=y | tee la.log
```

> `SNAPSHOT=y` 确保 QEMU 写操作不穿透到镜像文件，保持测试盘干净。

### QEMU 版本说明

- **RISC-V**：支持 QEMU 9.x / 11.x。
- **LoongArch**：QEMU 11.x 存在兼容性问题（串口无输出），建议使用 QEMU 9.2.x。本地调试推荐用 [`local.sh`](local.sh)（仅支持 RV）。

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

- 所有测试均通过 `src/1.sh` 分发。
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

