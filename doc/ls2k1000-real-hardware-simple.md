# 龙芯 2K1000LA 真机启动

本文只说明三件事：编译内核、通过网络烧写 rootfs、通过 TFTP 启动内核。

适用环境：

- 开发板：Loongson 2K1000LA（LoongArch64）
- U-Boot 网口：`ethernet@40050000`
- 开发机地址：`192.168.100.10`
- 开发板地址：`192.168.100.20`
- TFTP 根目录：项目的 `tftpboot/`
- rootfs：板载 SATA SSD 的第一个 Linux 分区

> 烧写 rootfs 会永久覆盖 SSD 的第一个分区。开始前必须核对硬盘型号、分区起点和容量。

## 1. 准备开发机

将开发机有线网口配置为：

```text
192.168.100.10/24
```

macOS 安装所需工具：

```bash
brew install u-boot-tools picocom
python3.11 -m pip install tftpy
```

启动 TFTP 服务：

```bash
# 在项目根目录执行
./scripts/tftp.sh start
./scripts/tftp.sh status
```

查看 TFTP 日志：

```bash
./scripts/tftp.sh log
```

## 2. 编译 2K1000LA 内核

在项目根目录进入 Docker：

```bash
make docker
```

在 Docker 中编译：

```bash
make la_2k_build LOG=warn
```

真机使用的文件会自动生成到：

```text
tftpboot/kernel-la-2k.uImage
```

可在开发机检查：

```bash
ls -lh tftpboot/kernel-la-2k.uImage
shasum -a 256 tftpboot/kernel-la-2k.uImage
```

每次修改内核后重新执行 `make la_2k_build LOG=warn`。TFTP 服务不需要重启。

## 3. 下载 rootfs

rootfs 必须是 LoongArch64 的裸 ext4 镜像，不能使用 RISC-V 镜像。

如果提供的是 `.img.xz` 网络地址：

```bash
# 在项目根目录执行
curl -L '<ROOTFS_URL>' -o /tmp/alpine-loongarch64-rootfs.img.xz
xz -dk /tmp/alpine-loongarch64-rootfs.img.xz
```

得到：

```text
/tmp/alpine-loongarch64-rootfs.img
```

检查镜像：

```bash
file /tmp/alpine-loongarch64-rootfs.img
shasum -a 256 /tmp/alpine-loongarch64-rootfs.img
```

`file` 应显示 `ext4 filesystem`。

如果仓库中已经存在默认镜像，可直接使用：

```text
arceos/alpine-linux-loongarch64-ext4fs.img
```

## 4. 生成 rootfs 的 TFTP 烧写文件

使用网络下载的镜像：

```bash
ROOTFS_SOURCE=/tmp/alpine-loongarch64-rootfs.img \
ROOTFS_SHA256='<可选的 SHA256>' \
./la_2k1000_2_ssd.sh
```

使用仓库中的默认镜像：

```bash
./la_2k1000_2_ssd.sh
```

脚本会在 `tftpboot/` 中生成：

```text
rootfs-parts/alpine-rootfs.part.*
write-la-2k1000-rootfs.scr
write-la-2k1000-rootfs.txt
```

默认目标分区参数是当前实测的 Kingchuxing 32GB SSD：

```text
sda1 start = 4194367 sectors = 0x40003f
sda1 size  = 58338929 sectors
```

如果开发板的分区不同，必须按 `scsi part 0` 的结果重新生成：

```bash
ROOTFS_START_LBA='<分区起始扇区>' \
ROOTFS_NUM_SECTORS='<分区扇区数量>' \
ROOTFS_SOURCE=/tmp/alpine-loongarch64-rootfs.img \
./la_2k1000_2_ssd.sh
```

## 5. 在 U-Boot 中烧写 rootfs

打开串口：

```bash
picocom -b 115200 --flow n /dev/tty.wchusbserial14310
```

进入 U-Boot 的 `=>` 提示符后配置网络：

```text
setenv ethact ethernet@40050000
setenv ethprime ethernet@40050000
setenv ipaddr 192.168.100.20
setenv serverip 192.168.100.10
setenv netmask 255.255.255.0
ping 192.168.100.10
```

重新扫描 SSD，并核对设备和分区：

```text
scsi reset; scsi device 0; scsi part 0
```

必须确认：

- `Device 0` 是准备覆盖的 SATA SSD。
- 分区 1 起点是 `4194367`，或与生成脚本时设置的值一致。
- 分区 1 容量是 `58338929`，或与生成脚本时设置的值一致。

确认后下载并执行写盘脚本：

```text
tftpboot 0x9000000097000000 write-la-2k1000-rootfs.scr
source 0x9000000097000000
```

脚本地址不能使用 `${loadaddr}`，因为写盘过程中 rootfs 分块会下载到 `${loadaddr}`。

完成后应显示 ext4 magic：

```text
53 ef
```

rootfs 只需要烧写一次；以后修改内核不需要重新烧 rootfs。

## 6. 通过 TFTP 启动 kernel

确认内核位于开发机：

```text
tftpboot/kernel-la-2k.uImage
```

U-Boot 中执行：

```text
scsi reset
tftpboot ${loadaddr} kernel-la-2k.uImage
iminfo ${loadaddr}
bootm ${loadaddr}
```

也可以写成一行：

```text
scsi reset; tftpboot ${loadaddr} kernel-la-2k.uImage; iminfo ${loadaddr}; bootm ${loadaddr}
```

`${loadaddr}` 是 U-Boot 的内存下载地址。查看实际值：

```text
printenv loadaddr
```

当前开发板通常是：

```text
0x9000000098000000
```

不要直接把 uImage 下载到 `0x00200000`。`bootm` 会校验镜像并把 kernel payload 搬到正确的加载地址。

## 7. 启动成功

成功时会看到：

```text
arch = loongarch64
platform = loongarch64-ls2k1000
smp = 1
```

随后进入 Bash：

```text
bash-5.0#
```

可以检查：

```bash
pwd
ls /
mount
df -h
```

## 8. 常见问题

### TFTP 找不到文件

```bash
./scripts/tftp.sh status
ls -lh tftpboot/kernel-la-2k.uImage
./scripts/tftp.sh log
```

确认 U-Boot 的 `serverip` 是开发机地址：

```text
printenv serverip ipaddr
```

### `scsi device 0 not available`

先重新扫描：

```text
scsi reset; scsi device 0; scsi part 0
```

### kernel 能启动但找不到 rootfs

确认启动 kernel 前执行过：

```text
scsi reset
```

并确认 rootfs 烧入的是分区 1，而不是整盘起始位置或 swap 分区。

### 只重新编译了 kernel

只需重新 TFTP 启动 kernel，不需要重新下载或烧写 rootfs：

```text
scsi reset; tftpboot ${loadaddr} kernel-la-2k.uImage; iminfo ${loadaddr}; bootm ${loadaddr}
```
