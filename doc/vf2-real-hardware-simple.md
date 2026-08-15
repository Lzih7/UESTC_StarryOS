# VisionFive 2 真机启动简明指南

这份文档只讲一条最短路径：

1. 编译 `VisionFive 2` 用的 RISC-V 内核
2. 把内核和 rootfs 写到 SD 卡
3. 接好串口，插卡上电，在 U-Boot 里启动
4. 看到 shell，说明真机启动成功

适用对象：
- 开发板：`StarFive VisionFive 2`
- 架构：`riscv64`
- 本仓库真实板平台：`riscv64-starfive-vf2`

## 1. 准备

先确认这几样东西已经有了：

- 一张可写的 SD 卡
- VF2 开发板和串口
- Docker 环境可用
- 项目根目录下有现场压缩盘。
- 下面这个名字是**当前仓库里的一个示例**：

```text
alpine-linux-riscv64-ext4fs.img.xz
```

如果你现场拿到的压缩盘名字不是这个，而是别的文件名，也没关系。
这时不要硬改文档里的命令，直接去改 [`gen3_img.sh`](../gen3_img.sh) 里对应的源文件名，让脚本指向你手头那份压缩盘。

解压现场 rootfs：

```bash
./gen3_img.sh
```

`gen3_img.sh` 会把它解压成：

```text
arceos/alpine-linux-riscv64-ext4fs.img
```

## 2. 编译 VF2 内核

在项目根目录执行：

```bash
make docker
```

进入容器后编译：

```bash
make rv_vf2_build LOG=warn
```

这一步对应的 Makefile 目标是 [`Makefile:rv_vf2_build`](../Makefile#L99-L102)，会做这些事：

- 使用 `PLATFORM=riscv64-starfive-vf2`
- 打开 `driver-jh7110-sd`
- 生成 VF2 真机内核
- 顺手把产物复制到根目录和 `tftpboot/`

主要产物：

- `kernel-rv-vf2`
- `code_riscv64-starfive-vf2.bin`
- `tftpboot/starryos.bin`

如果你这次走的是 SD 卡启动，最常用的是：

- `kernel-rv-vf2`

## 3. 烧写 SD 卡

仓库里已经有一键脚本：

```bash
./rv_vf2_2_sdcard.sh
```

这个脚本会自动完成：

1. 识别外置 SD 卡
2. 把整张卡重新分区
3. 建一个 FAT32 启动分区
4. 把 `kernel-rv-vf2` 复制到启动分区
5. 把 `arceos/alpine-linux-riscv64-ext4fs.img` 写到 rootfs 分区
6. 最后弹出 SD 卡

脚本位置是 [`rv_vf2_2_sdcard.sh`](../rv_vf2_2_sdcard.sh)。

它默认会使用：

- 启动分区卷标：`VF2BOOT`
- rootfs 卷标：`ROOTFS`
- 启动分区大小：`512M`

烧写前一定确认目标盘是外置 SD 卡，不是宿主机系统盘。

## 4. 串口连接并上电启动

先在 macOS 上把串口终端准备好，再给板子上电。

### 4.1 macOS 下用 `picocom` 连接串口

如果本机还没有 `picocom`，先安装：

```bash
brew install picocom
```

如果连 `brew` 都没有，可以先安装 Homebrew，再执行上面的命令：

```bash
/bin/bash -c "$(curl -fsSL https://raw.githubusercontent.com/Homebrew/install/HEAD/install.sh)"
```

串口线插上以后，先从 `/dev` 下面找设备名。
这里用 `tty` 设备举例：

```bash
ls /dev/tty.*
```

常见名字一般像这样：

```text
/dev/tty.usbserial-0001
/dev/tty.usbmodem1101
```

如果你不确定哪个是新插入的串口设备，可以按下面这个最稳妥的办法确认：

1. 先不插串口线，执行一次 `ls /dev/tty.*`
2. 插上串口线，再执行一次 `ls /dev/tty.*`
3. 新多出来的那个，一般就是这次要用的串口设备名

拿到设备名后，用 `picocom` 连接：

```bash
picocom -b 115200 /dev/tty.wchusbserial14310
```

这里的 `/dev/tty.usbserial-0001` 只是示例，实际要换成你机器上看到的那个名字。

如果你想退出 `picocom`，按：

```text
Ctrl-A, Ctrl-X
```

### 4.2 插卡上电启动

把 SD 卡插到 VF2，串口已经连好后，再给开发板上电。

如果停在 U-Boot 倒计时，就按回车进入命令行，然后执行：

```text
fatload mmc 1:1 0x40200000 kernel-rv-vf2
go 0x40200000
```

这里的 `0x40200000` 不是随便写的，它是当前 VF2 平台约定的内核装载地址。

- 在 [`arceos/configs/platforms/riscv64-starfive-vf2.toml`](../arceos/configs/platforms/riscv64-starfive-vf2.toml) 里：
  - DDR 起始地址是 `0x40000000`
  - `kernel-base-paddr` 被配置成 `0x40200000`
- 在 [`arceos/modules/axhal/src/platform/riscv64_starfive_vf2/boot.rs`](../arceos/modules/axhal/src/platform/riscv64_starfive_vf2/boot.rs) 里也明确写了：
  - `The kernel is loaded at 0x4020_0000 by OpenSBI.`

可以把它理解成：

- `fatload ... 0x40200000 ...`：先把内核文件读到这块内存里
- `go 0x40200000`：再从这个地址直接跳过去执行

之所以不是 `0x40000000`，而是往后偏了 `2MB`，是为了给前面的启动阶段留出空间，避免和 OpenSBI、U-Boot、DTB 以及启动时的临时数据区撞在一起。

如果你放的是另一个名字，也可以先 `fatls mmc 1:1` 看一下分区里的文件。

正常情况下会看到类似输出：

```text
reading kernel-rv-vf2 ...
## Starting application at 0x40200000 ...
```

## 5. 启动成功的标志

内核起来后，`RUN_TYPE=3` 会走 [`src/3.sh`](../src/3.sh)。

看到类似下面的提示，说明已经进到真机 shell：

```text
==== VF2 shell ready (arch=riscv64, bb=/musl/busybox) ====
/ #
```

这时就可以在板子上继续做手工验证了。

## 6. 最常见的三个问题

1. 找不到 rootfs 镜像

先执行：

```bash
./gen3_img.sh
```

确认下面这个文件存在：

```text
arceos/alpine-linux-riscv64-ext4fs.img
```

2. 烧卡脚本找不到目标盘

先在 macOS 上确认：

```bash
diskutil list external physical
```

只保留目标 SD 卡，避免同时插多张外置盘。

3. U-Boot 提示文件找不到

先在 U-Boot 里看启动分区内容：

```text
fatls mmc 1:1
```

确认 `kernel-rv-vf2` 已经在 FAT 分区里，再执行 `fatload`。

## 7. 一条最短命令链

如果你只想记最短流程，记下面这组就够了：

```bash
./gen3_img.sh
make docker
# 容器内
make rv_vf2_build LOG=warn
```

回到宿主机：

```bash
./rv_vf2_2_sdcard.sh
```

板子上电后在 U-Boot：

```text
fatload mmc 1:1 0x40200000 kernel-rv-vf2
go 0x40200000
```
