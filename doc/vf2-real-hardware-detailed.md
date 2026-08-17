# VisionFive 2 真机启动与调试详细指南

本文档介绍两种在 VisionFive 2 板上调试内核的方式，以及 2026 现场盘的 rootfs 准备。

- **方式一**：完整烧录 SD 卡（内核 + rootfs 一次性写入）
- **方式二**：TFTP 下载内核（SD 卡常驻板子，每次只下载新内核）

两种方式都用 2026 现场赛盘 `alpine-linux-riscv64-ext4fs.img` 作为 rootfs（由 `RUN_TYPE=3` 自动选择），目标是把内核启动到 shell。

---

## 前置条件

### 1. 解压 2026 现场盘

```bash
./gen3_img.sh
```

产物：`arceos/alpine-linux-riscv64-ext4fs.img`（详见 [gen3_img.sh](../gen3_img.sh)）。

### 2. 编译 VF2 内核

```bash
make docker
# 容器内：
make rv_vf2_build LOG=info
```

产物：
- `kernel-rv-vf2` — 用于方式一（烧 SD 卡 FAT 分区）
- `tftpboot/starryos.bin` — 用于方式二（TFTP 下载）

### 3. 内核启动脚本

VF2 真机使用 [src/3.sh](../src/3.sh)，Makefile 通过 `RUN_TYPE=3` 自动内嵌。脚本特点：
- 不预热工具链（与 QEMU 测试不同）
- 兼容 Debian/glibc 测试盘和 Alpine/musl 盘两种 rootfs
- 探测 busybox 位置（兼容 `/musl/busybox`、`/glibc/busybox`、`/bin/busybox`）
- 架构检测（rv / la）
- 配置 PATH / LD_LIBRARY_PATH
- 直接进入 `/bin/sh` 交互 shell，`exit` 后自动重新拉起

---

## 方式一：完整烧录 SD 卡

**适用场景**：首次部署、rootfs 需要更新、没有网络或网络调试不便时。

### 步骤

```bash
# 1. 编译内核 + 准备 rootfs
make rv_vf2_build LOG=info

# 2. 一键烧录 SD 卡（自动分区、写内核、写 rootfs）
./rv_vf2_2_sdcard.sh
```

### 插卡前：识别 SD 卡盘符（**重要！避免烧错盘**）

烧录脚本只对**外置物理盘**操作，但执行前你必须亲自确认盘符正确，**绝对不能烧到内置系统盘**。

#### 1. 列出所有外置物理盘

```bash
diskutil list external physical
```

输出示例：
```
/dev/disk2 (external, physical):
   #:                       TYPE NAME                    SIZE       IDENTIFIER
   0:     FDisk_partition_scheme                        *15.9 GB    disk2
   1:                 DOS_FAT32 VF2BOOT                 512.0 MB   disk2s1
   2:               Windows_NTFS                         15.4 GB    disk2s2
```

- `external, physical` = 外置物理盘（U盘 / SD 卡）
- `/dev/disk2` 是整盘设备号
- 注意第一行 `(external, physical)`，没这个标识的不要碰

#### 2. 列出所有盘（含内置）做对比

```bash
diskutil list
```

只关注 `external, physical` 段，内置盘（`internal`）一概不碰：
- `/dev/disk0` — Mac 内置 SSD（系统盘，**绝对不能动**）
- `/dev/disk1` — Mac 内置 SSD 第二分区（**绝对不能动**）
- `/dev/disk2` — SD 卡（外置，这是我们要烧的）

#### 3. 看 SD 卡详细信息

```bash
diskutil info /dev/disk2
```

输出关键行：
```
 Device / Media Name:      SD Card Reader
 Disk Size:                15.9 GB
 Removable Media:          Yes
 Protocol:                 USB
 Internal:                 No      ← 必须是 No
```

`Internal: No` 表示是外置盘，可以烧。**如果看到 `Internal: Yes`，立即停止！**

#### 4. 看挂载情况

```bash
mount | grep disk2
# 或
df -h | grep disk2
```

烧录前会自动卸载这些挂载点。

### 烧录脚本行为

[rv_vf2_2_sdcard.sh](../rv_vf2_2_sdcard.sh) 会自动：
1. 在 Docker 中执行 `make rv_vf2_build LOG=info`
2. 探测 SD 卡设备（按卷标 VF2BOOT 匹配，或唯一外置盘）
3. **安全检查**：如果检测到 `Internal: Yes`，会警告并让你 Ctrl-C 中止
4. 提示确认（必须输入 `yes`）：
   ```
   即将重分区整张 SD 卡并覆盖其中数据: /dev/disk2
   以上所有数据将被永久清除
   确认写入? 输入 yes 继续:
   ```
5. 把整张卡分成两个分区：
   - `p1`：FAT32（512MB，卷标 VF2BOOT）— 放内核
   - `p2`：rootfs 分区，直接写入 `arceos/alpine-rust.img`
6. 把 `kernel-rv-vf2` 复制到 p1
7. 卸载并弹出 SD 卡

### 烧录前自查清单

执行 `./rv_vf2_2_sdcard.sh` 前确认：

- [ ] `diskutil list external physical` 能看到 SD 卡
- [ ] SD 卡设备是 `/dev/diskN`（N 通常是 2、3、4…）
- [ ] `diskutil info /dev/diskN` 显示 `Internal: No`
- [ ] **没有**多张外置盘同时插着（脚本会拒绝多盘情况）
- [ ] SD 卡里的数据已备份（烧录会全盘擦除）

### 插卡上电启动

SD 卡插到 VF2，上电后进 U-Boot 命令行（在 autoboot 倒计时按回车）：

```
StarFive # fatload mmc 1:1 0x40200000 kernel-rv-vf2
reading kernel-rv-vf2 ...
## Starting application at 0x40200000 ...
```

- `fatload mmc 1:1` 表示从 mmc 控制器 1 的分区 1（FAT32）读取
- 加载地址 `0x40200000` 是 VF2 内核入口（[Makefile:rv_vf2_build](../Makefile) 中 `PLATFORM=riscv64-starfive-vf2`）

启动成功后看到：
```
==== VF2 shell ready (arch=riscv64, bb=/musl/busybox) ====
/ #
```

---

## 方式二：TFTP 下载内核

**适用场景**：反复改内核调试，SD 卡上的 rootfs 不变。

### 优点

- 不用每次 `dd` 整张 SD 卡（避免 SD 卡寿命损耗）
- SD 卡一直插在板上，省去插拔操作
- 内核编译完直接 TFTP 推，迭代快

### 前置条件

1. **网络已通**：Mac ↔ VF2 直连配置好，参考 [doc/vf2/11-network-tftp-guide.md](vf2/11-network-tftp-guide.md)
   - Mac 端 IP `192.168.100.10`，VF2 IP `192.168.100.20`
   - Mac 防火墙已关
   - U-Boot `ping 192.168.100.10` 通

2. **SD 卡已烧好 rootfs**（先用方式一烧一次），SD 卡常驻板上

### 步骤

#### 1. 启动 TFTP 服务器（Mac 端）

```bash
./scripts/tftp.sh start
```

详细用法见 [scripts/tftp.sh](../scripts/tftp.sh)：
- `start` — 后台启动 TFTP 服务器（UDP 69）
- `stop` — 停止
- `status` — 查看状态
- `log` — 实时日志
- `test` — 自测（创建 `test.txt` 并本机下载验证）

TFTP 根目录是项目下的 `tftpboot/`，编译内核时 [Makefile:rv_vf2_build](../Makefile) 会自动把 `starryos.bin` 复制进去。

验证内核已就位：
```bash
ls -lh tftpboot/starryos.bin
```

#### 2. VF2 端下载并启动内核

在 U-Boot 命令行：

```
StarFive # tftpboot 0x40200000 starryos.bin
Using ethernet@16030000 device
TFTP from server 192.168.100.10; our IP address is 192.168.100.20
Filename 'starryos.bin'.
Load address: 0x40200000
Loading: ########### ...
done

StarFive # go 0x40200000
## Starting application at 0x40200000 ...
```

看到 `done` 表示下载完成，再执行 `go 0x40200000` 启动内核。

### 常见错误

| 错误 | 原因 | 解决 |
|---|---|---|
| `ARP Retry count exceeded` | Mac 没响应 ARP | 检查 Mac IP/防火墙，参考网络指南 |
| `T T T T T ...` (超时) | TFTP 服务器没起或网络丢包 | `./scripts/tftp.sh status` 检查服务器 |
| `File not found` | `tftpboot/starryos.bin` 不存在 | 重新跑 `make rv_vf2_build` |

### 让 VF2 上电自动 TFTP 启动（可选）

```
StarFive # setenv bootcmd 'tftpboot 0x40200000 starryos.bin; go 0x40200000'
StarFive # saveenv
```

之后每次上电自动 TFTP 下载启动，调试时按任意键可打断进 U-Boot。

恢复默认：
```
StarFive # env default -a
StarFive # saveenv
```

---

## 两种方式对比

| | 方式一：烧 SD 卡 | 方式二：TFTP 下载 |
|---|---|---|
| 适合 | 首次部署 / 改 rootfs | 反复改内核调试 |
| 每次迭代耗时 | 长（dd 整盘） | 短（只下载内核 ~1.5MB） |
| 需要 SD 卡插拔 | 是 | 否 |
| 需要 Mac ↔ VF2 网络 | 否 | 是 |
| 需要 TFTP 服务器 | 否 | 是 |
| 改 rootfs 时仍需用 | — | 是（重新跑一次方式一） |

**推荐工作流**：
1. 首次用方式一烧好 SD 卡（带 rootfs）
2. 之后改内核用方式二（TFTP 下载），迭代快
3. 改 rootfs 时再用方式一

---

## 启动后验证

进入 shell 后，检查基本功能：

```sh
# 看架构
uname -m
# 期望: riscv64

# 看 busybox
busybox | head -1
# 期望: BusyBox v1.x ...

# 看文件系统
ls /
# 期望: bin/ etc/ glibc/ lib/ musl/ root/ tmp/ ...

# 看 rootfs 是 2026 现场盘
ls /etc/
cat /etc/os-release 2>/dev/null || cat /etc/alpine-release 2>/dev/null
```

---

## 相关文件

| 文件 | 说明 |
|---|---|
| [rv_vf2_2_sdcard.sh](../rv_vf2_2_sdcard.sh) | 方式一：一键烧录 SD 卡 |
| [scripts/tftp.sh](../scripts/tftp.sh) | 方式二：TFTP 服务器管理 |
| [scripts/tftp_server.py](../scripts/tftp_server.py) | TFTP 服务器实现 |
| [gen3_img.sh](../gen3_img.sh) | 解压 2026 现场盘（Alpine Linux rootfs） |
| [src/3.sh](../src/3.sh) | VF2 内核启动脚本（`RUN_TYPE=3`） |
| [Makefile](../Makefile) | `rv_vf2_build` / `rv_vf2` 目标 |
| [doc/vf2/11-network-tftp-guide.md](vf2/11-network-tftp-guide.md) | 网络配置详细指南 |
