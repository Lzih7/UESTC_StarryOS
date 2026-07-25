# VisionFive 2 从 SD 启动到 Shell 步骤

## 1. 目标

本文只讨论一个具体场景：

- 开发板：`StarFive VisionFive 2`
- 启动介质：`SD 卡`
- 系统目标：启动后不跑测试，直接进入 shell
- 根文件系统：使用你自己准备的最小 rootfs

本文的重点不是“移植完所有驱动”，而是尽快把下面这条最小链路打通：

- 开机
- 串口有日志
- 内核进入 `main()`
- 根文件系统挂载成功
- `init.sh` 跑通
- 进入 shell

## 2. 先回答：需要关心 U-Boot 吗

需要，但不用一上来就改 U-Boot 源码。

更准确地说，要分三层看：

### 2.1 必须关心的

你必须关心下面这些和启动直接相关的 U-Boot 行为：

- 它是不是能正常起来
- 它从哪里加载内核
- 它加载哪个 `DTB`
- 它从哪个分区找 rootfs
- 它现在的 bootcmd 是什么
- 它能不能识别你的 SD 卡

### 2.2 一开始不用自己改源码的

下面这些事情，第一阶段可以先不做：

- 自己重新编译 U-Boot
- 自己重新编译 OpenSBI
- 自己改 U-Boot 板级驱动

### 2.3 什么时候才需要动 U-Boot 源码

只有出现下面这些情况时，才建议你开始自己维护 U-Boot：

- 板子自带 U-Boot 太旧，根本带不起来你的镜像
- 它不能稳定识别 SD 卡
- 它不能正确加载你要用的 `DTB`
- 它的 bootcmd 太死，没法切换到你的启动流程
- 板子 SPI flash 里的启动链本身有问题

所以第一阶段的推荐策略是：

- **先把 U-Boot 当作“现成加载器”来用**
- **先不要把“移植 U-Boot”也并进当前任务**

## 3. 你买板后先要确认什么

买到 `VisionFive 2` 后，先不要急着编内核，先把板子本身的启动条件确认清楚。

### 3.1 确认板型版本

`VisionFive 2` 常见板型版本会影响你最终选用的 `DTB`。

优先确认：

- 板子版本号
- 当前固件版本
- 当前默认从哪里启动

官方 U-Boot 文档提到常见 `DTB` 选择会落在：

- `jh7110-starfive-visionfive-2-v1.2a.dtb`
- `jh7110-starfive-visionfive-2-v1.3b.dtb`

所以板型版本不能搞错。

### 3.2 准备串口

第一天最重要的事情不是 rootfs，而是串口。

你至少要准备：

- USB 转串口
- 串口终端工具
- 正确的串口线接法

目标是能看到：

- 上电后的早期启动日志
- OpenSBI 输出
- U-Boot 输出
- 未来内核自己的日志

如果串口不通，后面几乎每一步都会变成盲调。

### 3.3 确认启动模式切到 SD

官方资料里明确给了 `VisionFive 2` 的 boot mode 说明，支持：

- `QSPI Nor Flash`
- `SDIO3.0`
- `eMMC`
- `UART`

如果你决定从 `SD` 启动，就要把板子的启动模式切到官方文档对应的 `SDIO3.0 / SD-card` 档位。

这里只建议你做两件事：

- 按官方启动模式表拨码
- 上电后用串口确认它真的在走 `SD` 路径

不要只凭拨码外观判断。

## 4. 先选启动策略，不要混着做

对你这个项目，最现实的不是“所有东西都自己从零做”，而是先选一条启动策略。

### 4.1 策略 A：板子已有可用 SPI 固件，SD 只放内核和 rootfs

这是**最推荐**的方案。

意思是：

- 板子上的 `SPI flash` 里已经有可工作的 `OpenSBI + U-Boot`
- 你只让它从 `SD` 上继续读取：
  - 内核
  - `DTB`
  - rootfs

这条路线的优点是：

- 你不用第一天就自己维护 `OpenSBI/U-Boot`
- 你能更快把精力放到“内核进 shell”这件真正重要的事上

### 4.2 策略 B：整条链都从 SD 启动

这条路线也可以做，但第一阶段不推荐。

它意味着你要一起处理：

- `OpenSBI`
- `U-Boot SPL`
- `U-Boot proper`
- 内核
- `DTB`
- rootfs

这样变量太多，出了问题很难判断到底卡在哪一层。

### 4.3 当前建议

建议你第一阶段优先选：

- **策略 A：保留板子现有可用固件，只把 SD 当成系统内容盘**

这样最符合你现在的目标：

- 尽快进 shell
- 先不把问题扩展到 bootloader 维护

## 5. SD 卡上最终需要有什么

如果目标是从 SD 卡把你当前 OS 拉起来，SD 卡上通常至少需要两类内容：

- 启动相关文件
- rootfs

### 5.1 启动相关文件

这部分通常包括：

- 内核镜像
- 对应板型版本的 `DTB`
- 如果你走完整 `SD` 启动链，还会包括：
  - `U-Boot SPL`
  - `u-boot.itb`

### 5.2 根文件系统

对你当前项目来说，最实用的根文件系统来源不是完整比赛盘，而是：

- `extra_rv.img`

你现在已经有最小 rootfs 生成链路：

```bash
make extra_imgs
```

它会生成：

- `extra_rv.img`

这份镜像的设计目标就是：

- 保证系统能完成最小初始化
- 保证能进入 shell

而不是：

- 一上来就跑完整测试

## 6. 你该怎么使用 `extra_rv.img`

这里有一个很重要的理解：

- 在 `QEMU` 里，`extra_rv.img` 可以被直接当整块盘挂进去
- 在真实 `VisionFive 2` 上，更推荐把它当作 **rootfs 内容来源**

也就是说，第一阶段不要执着于：

- “直接把 `extra_rv.img` 原样塞给板子”

而是更建议这样做：

1. 先在宿主机生成 `extra_rv.img`
2. 挂载这份镜像
3. 把里面的文件同步到 SD 卡的 `rootfs` 分区

这样做的好处是：

- 更符合真实板子的分区启动习惯
- 后续维护 rootfs 更方便
- 更容易和 U-Boot 的加载路径配合

## 7. SD 卡分区怎么规划

第一阶段建议走最朴素的两分区方案：

- `boot`
- `rootfs`

### 7.1 boot 分区

建议用于放：

- 内核镜像
- `DTB`
- 如果需要，也放启动脚本或 `extlinux.conf`

是否用 `FAT32` 还是 `ext4`，取决于你手里的 U-Boot 习惯配置。

如果板子当前固件已经习惯从 FAT 分区读内核，就优先沿用这个习惯，不要一开始自己改启动逻辑。

### 7.2 rootfs 分区

建议用：

- `ext4`

这个分区里放的就是你从 `extra_rv.img` 同步出来的最小 rootfs 内容。

## 8. 第一天先不要做的事

下面这些事都不是第一天必须做的：

- 自己重编 `OpenSBI`
- 自己重编 `U-Boot`
- 一口气把 HDMI / USB / 网卡全点亮
- 试图同时解决第二块盘挂载
- 试图直接跑完整测试集

第一天应该只盯住这件事：

- **串口下能进入 shell**

## 9. 你当前仓库还需要补什么

这是最关键的一部分。

就算 SD 卡和 U-Boot 都准备好了，**当前仓库也不能直接上 `VisionFive 2`**，因为现在只有：

- `riscv64-qemu-virt`

所以你还必须补以下内容。

### 9.1 新的平台配置

建议新增：

```text
arceos/configs/platforms/riscv64-visionfive2.toml
```

至少要填对：

- 内存基址和大小
- 内核加载地址
- 串口地址
- 中断控制器地址
- 定时器频率
- 块设备相关地址或总线信息

### 9.2 新的板级目录

建议新增：

```text
arceos/modules/axhal/src/platform/riscv64_visionfive2/
```

至少要有：

- `boot.rs`
- `mod.rs`
- `console.rs`
- `mem.rs`
- `irq.rs`
- `time.rs`

### 9.3 根盘驱动路径

这是移植里最容易被低估的一层。

当前仓库在 `QEMU virt` 下走的是：

- `virtio-mmio` 块设备

但在 `VisionFive 2` 上，你大概率要走的是：

- `SD/MMC`
- 或 `eMMC`

所以你要补的是：

- 真实板子的块设备发现和初始化
- 让内核能把这块盘当作根盘挂起来

如果这一步没过，后面的：

- `mount_all()`
- `/musl/busybox`
- `init.sh`
- `/bin/sh`

都会失败。

## 10. `BOOT_MODE=shell` 这件事在板子上怎么生效

你当前仓库已经支持：

- `BOOT_MODE=shell`

它的意义是：

- 启动后不跑测试
- 只做最小初始化
- 直接进入 shell

但要注意：

- 这不是上板后在 U-Boot 命令行里临时敲个变量就完事
- 你现在这套实现是**构建时把 `BOOT_MODE=shell` 编进系统**

所以真正上板时要保证：

- 你烧录到板子上的内核，是按 `BOOT_MODE=shell` 构建的版本

## 11. 买板后建议按这个顺序做

### 第一步：只验证板子原生启动链是活的

目标：

- 上电
- 串口可见
- 能进入 U-Boot
- U-Boot 能识别 SD 卡

这一步不要碰你自己的内核。

### 第二步：确认 U-Boot 能手工读到 SD 上的文件

目标：

- 从 U-Boot 里能看到 `boot` 分区
- 能看到你放进去的内核和 `DTB`

如果这一步失败，优先查：

- SD 卡分区
- 文件系统格式
- U-Boot 支持的分区格式

### 第三步：先把内核和 DTB 单独拉起来

目标：

- 先不要求 rootfs 成功
- 只要求内核能开始打印日志

这一步的验收标准是：

- 你能在串口里看到内核自己的第一批日志

### 第四步：解决 rootfs 挂载

目标：

- `mount_all()` 成功

这一步最容易卡在：

- SD/MMC 驱动
- 分区识别
- ext4 根盘

### 第五步：让 `init.sh` 跑到 shell

目标：

- 串口里看到：

```text
#### BOOT_MODE=shell: skip all tests and enter interactive shell ####
```

一旦看到这行，说明真正的最小闭环已经打通了。

## 12. 在 U-Boot 层你要盯哪些信息

这是“需要关心 U-Boot”最实用的版本。

你在 U-Boot 里重点盯下面这些：

- 当前从哪个设备启动
- `fdtfile` 是什么
- `bootcmd` 是什么
- `bootargs` 里有没有正确的串口参数
- rootfs 最终指向哪里

如果你已经能进 U-Boot 命令行，通常建议先检查：

- 存储设备枚举
- 分区列表
- 环境变量
- 手工加载内核和 `DTB`

第一阶段你要的不是“永久自动化”，而是：

- **先手工把系统带起来一次**

只要手工启动能进 shell，后面再去固化 bootcmd 就简单得多。

## 13. 推荐的第一阶段验收标准

如果下面这些都满足，就说明你已经把第一阶段做成了：

- 板子能从 SD 路径启动
- 串口可见 `OpenSBI / U-Boot / 内核` 日志
- 内核能进入项目 `main()`
- 根文件系统挂载成功
- 能看到 shell 模式标志日志
- 可以在 shell 里执行：

```sh
ls /
ls /bin
mount
cat /etc/passwd
echo hello >/tmp/test
cat /tmp/test
```

## 14. 你现在最应该关心的 4 件事

如果把事情收敛到最少，当前你最该盯的其实只有这 4 件：

1. 串口是否通
2. `DTB` 是否对板型版本匹配
3. U-Boot 是否能从 SD 读到内核和 rootfs
4. 内核是否已经补出 `VisionFive 2` 平台支持

## 15. 最后的建议

对 `VisionFive 2 + SD 启动` 这个场景，我建议你这样理解：

- `U-Boot` 一定要关心
- 但第一阶段只把它当作加载器
- 真正的大头工作仍然在你当前仓库这边：
  - `VisionFive 2` 平台适配
  - SD 根盘驱动
  - `BOOT_MODE=shell` 闭环

如果你下一步继续，我建议直接再写一份更细的文档：

- `VisionFive 2 适配任务拆解`

里面我可以继续细化成：

- 哪些文件要新增
- 哪些地址要从 `DTB` 抄
- 第一批日志应该打在哪里
- `SD rootfs` 这层要先改哪些模块

## 16. 参考资料

- VisionFive 2 官方 U-Boot 文档：
  - <https://docs.u-boot.org/en/v2025.10/board/starfive/visionfive2.html>
- VisionFive 2 boot mode 说明：
  - <https://www.manualslib.com/manual/3003066/Starfive-Visionfive-2.html?page=41>
- 当前仓库的板卡分析：
  - [板卡适配分析.md](file:///Users/liubin/work/uestc/oscomp/T202510003996120-1441/板卡适配分析.md)
- 当前仓库的通用 RV 上板步骤：
  - [RV开发板上板步骤.md](file:///Users/liubin/work/uestc/oscomp/T202510003996120-1441/RV开发板上板步骤.md)
