# 比赛最简构建与运行

所有命令都在项目根目录执行。每次执行 `make` 前先清理：

```bash
rm -rf target
```

## 解压比赛镜像

把官方压缩镜像放到项目根目录，然后按比赛阶段执行：

```bash
# 初赛：生成 arceos/sdcard-rv.img 和 arceos/sdcard-la.img
./gen1_img.sh

# 决赛线上：生成 arceos/sdcard-rv-pub.img 和 arceos/sdcard-la-pub.img
./gen2_img.sh

# 决赛现场：生成两种架构的 alpine-linux-*-ext4fs.img
./gen3_img.sh
```

默认情况下，如果目标 `.img` 已存在，脚本会跳过。需要重新解压并强制覆盖时加 `FORCE=1`：

```bash
FORCE=1 ./gen1_img.sh
FORCE=1 ./gen2_img.sh
FORCE=1 ./gen3_img.sh
```

`FORCE=1` 会覆盖已有目标镜像，使用前确认旧镜像不需要保留。

解压后确认镜像存在：

```bash
ls -lh arceos/*.img
```

### 把镜像内容解到目录

先通过上面的脚本得到 `.img` 文件，再执行：

```bash
./scripts/decode_img.sh arceos/alpine-linux-riscv64-ext4fs.img
```

内容会复制到：

```text
img_decode/alpine-linux-riscv64-ext4fs/
```

其他镜像同样把路径作为参数传入，例如：

```bash
./scripts/decode_img.sh arceos/sdcard-rv-pub.img
```

如果对应的 `img_decode/<镜像名>/` 已存在，脚本会先删除旧目录。该脚本依赖 Docker，并可能要求输入 `sudo` 密码。

## QEMU

```bash
# 初赛
rm -rf target; make rv RUN_TYPE=1
rm -rf target; make la RUN_TYPE=1

# 决赛线上
rm -rf target; make rv RUN_TYPE=2
rm -rf target; make la RUN_TYPE=2

# 决赛现场 QEMU
rm -rf target; make rv RUN_TYPE=3
rm -rf target; make la RUN_TYPE=3
```

QEMU 主要产物：

- RV：`kernel-rv`
- LA：`kernel-la`

## 真机串口

插入串口线后从 `/dev` 查找设备：

```bash
ls /dev/cu.* /dev/tty.*
```

常见名称是 `/dev/cu.usbserial-*`、`/dev/cu.wchusbserial*` 或 `/dev/tty.wchusbserial*`。不确定时，拔掉串口线执行一次，插回后再执行一次，新出现的就是串口设备。

启动串口（把设备名替换成实际结果）：

```bash
picocom -b 115200 --flow n /dev/cu.usbserial-XXXX
```

退出 `picocom`：先按 `Ctrl+A`，再按 `Ctrl+X`。

## 现场赛 RV 真机（VisionFive 2）

编译：

```bash
rm -rf target; make rv_vf2
```

产物：

- SD 卡：`kernel-rv-vf2`
- 原始内核：`code_riscv64-starfive-vf2.bin`
- TFTP：`tftpboot/starryos.bin`

### SD 卡启动

```bash
./rv_vf2_2_sdcard.sh
```

该脚本会重写 SD 卡，执行前必须确认目标是外置 SD 卡。插卡上电，在 U-Boot 执行：

```text
fatload mmc 1:1 0x40200000 kernel-rv-vf2
go 0x40200000
```

手工启动成功后，在 U-Boot 固化为 SD 卡开机自动启动：

```text
setenv bootcmd 'fatload mmc 1:1 0x40200000 kernel-rv-vf2; go 0x40200000'
saveenv
reset
```

以后更新内核时，重新运行 `./rv_vf2_2_sdcard.sh`，再把 SD 卡插回开发板即可。

### 网络启动

开发机启动 TFTP：

```bash
./scripts/tftp.sh start
```

开发板 U-Boot 执行：

```text
tftpboot 0x40200000 starryos.bin
go 0x40200000
```

也可以固化为开机自动 TFTP 启动：

```text
setenv bootcmd 'tftpboot 0x40200000 starryos.bin; go 0x40200000'
saveenv
reset
```

SD 卡仍需保留现场 rootfs，网络只下载新内核。

## 现场赛 LA 真机（2K1000LA）

编译：

```bash
rm -rf target; make la_2k
```

产物：

- 原始内核：`kernel-la-2k`
- TFTP 原始内核：`tftpboot/kernel-la-2k.bin`
- TFTP U-Boot 镜像：`tftpboot/kernel-la-2k.uImage`

### 下载 rootfs 到 SSD

先生成 TFTP 写盘文件：

```bash
./gen3_img.sh
./la_2k1000_2_ssd.sh
./scripts/tftp.sh start
```

产物：

- `tftpboot/write-la-2k1000-rootfs.scr`
- `tftpboot/rootfs-parts/`

下面操作会覆盖 SSD 的目标分区。先在 U-Boot 执行 `scsi reset; scsi part 0`，确认设备和分区正确，再执行：

```text
setenv ipaddr 192.168.100.20; setenv serverip 192.168.100.10; ping 192.168.100.10
tftpboot 0x9000000097000000 write-la-2k1000-rootfs.scr; source 0x9000000097000000
```

rootfs 只需写入一次，后续更新内核不需要重复写盘。

### 网络启动

开发机启动 TFTP：

```bash
./scripts/tftp.sh start
```

开发板 U-Boot 执行：

```text
scsi reset
tftpboot ${loadaddr} kernel-la-2k.uImage
iminfo ${loadaddr}
bootm ${loadaddr}
```

单行命令：

```text
scsi reset; tftpboot ${loadaddr} kernel-la-2k.uImage; iminfo ${loadaddr}; bootm ${loadaddr}
```

手工启动成功后，在 U-Boot 固化为开机自动 TFTP 启动：

```text
setenv bootcmd 'scsi reset; tftpboot ${loadaddr} kernel-la-2k.uImage; iminfo ${loadaddr}; bootm ${loadaddr}'
saveenv
reset
```

LA 当前只支持把 rootfs 写入 SSD；kernel 仍从 TFTP 下载，尚不支持把 kernel 写入 SSD 后完全离线启动。因此自动启动时，开发机网络和 TFTP 服务必须可用。

如需恢复 U-Boot 默认启动配置：

```text
env default -a
saveenv
```

板载 SSD/rootfs 只需准备一次；以后修改代码只需重新编译并通过 TFTP 下载内核。

## 现场镜像

- RV QEMU/真机 rootfs：`arceos/alpine-linux-riscv64-ext4fs.img`
- LA QEMU/真机 rootfs：`arceos/alpine-linux-loongarch64-ext4fs.img`
- TFTP 根目录：`tftpboot/`

镜像不存在时先执行：

```bash
./gen3_img.sh
```

## `local.sh` 本地快速运行 QEMU

`local.sh` 会在 Docker 中构建内核，然后使用本机 QEMU 运行。默认是 RV、决赛线上模式：

```bash
./local.sh
```

选择架构和比赛阶段：

```bash
# RV
ARCH=riscv64 RUN_TYPE=1 ./local.sh    # 初赛
ARCH=riscv64 RUN_TYPE=2 ./local.sh    # 决赛线上
ARCH=riscv64 RUN_TYPE=3 ./local.sh    # 决赛现场 QEMU

# LA
ARCH=loongarch64 RUN_TYPE=1 ./local.sh
ARCH=loongarch64 RUN_TYPE=2 ./local.sh
ARCH=loongarch64 RUN_TYPE=3 ./local.sh
```

`RUN_TYPE` 的含义和默认配置：

| RUN_TYPE | 用途 | RV | LA | 镜像 |
|---|---|---|---|---|
| `1` | 初赛 | 1 核、1G | 1 核、1G | `sdcard-{rv,la}.img` |
| `2` | 决赛线上 | 8 核、16G | 12 核、36G | `sdcard-{rv,la}-pub.img` |
| `3` | 决赛现场 | 1 核、1G | 1 核、1G | `alpine-linux-*-ext4fs.img` |

只构建或只运行：

```bash
ARCH=riscv64 RUN_TYPE=2 ./local.sh
ARCH=riscv64 RUN_TYPE=3 ./local.sh

ARCH=loongarch64 RUN_TYPE=2 ./local.sh
ARCH=loongarch64 RUN_TYPE=3 ./local.sh
```

保存运行日志：

```bash
ARCH=riscv64 RUN_TYPE=2 ./local.sh | tee rv.log
ARCH=loongarch64 RUN_TYPE=2 ./local.sh | tee la.log
```
