# 板卡适配分析

## 1. 目的

本文基于当前仓库的实际支持情况，结合公开资料，对以下两块板子做适配分析：

- `StarFive VisionFive 2`
- `广东龙芯 2K1000 星云板`

分析重点不是“参数罗列”，而是下面这几个和落地直接相关的问题：

- 这块板子的真实 SoC / 架构是什么
- 它常见的启动链是什么
- 根文件系统通常放在哪里
- 和当前仓库的差距主要在哪
- 哪块板子更适合作为第一块真实板子来适配

## 2. 当前仓库的真实基础

先明确当前代码的基础状态。

仓库当前已经具备：

- `riscv64` 架构支持
- `loongarch64` 架构支持
- `BOOT_MODE=shell`，可直接跳过测试进入 shell
- 精简根盘生成脚本，可生成 `extra_rv.img` 和 `extra_la.img`

但仓库当前现成的平台只有：

- [riscv64-qemu-virt.toml](file:///Users/liubin/work/uestc/oscomp/T202510003996120-1441/arceos/configs/platforms/riscv64-qemu-virt.toml)
- [loongarch64-qemu-virt.toml](file:///Users/liubin/work/uestc/oscomp/T202510003996120-1441/arceos/configs/platforms/loongarch64-qemu-virt.toml)

也就是说：

- 架构层面已经有 `RV` 和 `LA`
- 但板级平台层面目前仍然只有 `QEMU virt`

因此，不管选哪块真实板子，真正要补的核心都是：

- 新的平台配置
- 新的板级启动代码
- 新的串口/中断/时钟初始化
- 新的块设备路径

## 3. VisionFive 2 分析

### 3.1 基本判断

这块板子是更适合优先尝试的一块。

原因不是因为它“更简单”，而是因为它和当前仓库的 `riscv64` 方向更接近，公开资料也更完整。

### 3.2 关键纠偏

你给的信息里写的是：

- `CPU: SiFive FU740 SoC`

但 `VisionFive 2` 的公开资料指向的是：

- `StarFive JH7110`
- `4+1 64-bit RISC-V SoC`

这点要先纠正，否则后面如果按 `FU740` 去找 DTB、U-Boot、OpenSBI 或串口地址，方向会直接错掉。

### 3.3 启动链特征

根据公开资料，`VisionFive 2` 的主流启动链特征比较明确：

- 需要前级 `OpenSBI`
- `U-Boot` 运行在 `S-mode`
- 常见启动介质包括：
  - `SPI flash`
  - `SD card`
  - `eMMC`
- 板子有明确的 boot mode 选择

这意味着对当前仓库来说，它更接近我们已经熟悉的 `RISC-V + OpenSBI + DTB + S-mode kernel` 这条链。

### 3.4 对当前仓库最重要的意义

对于本项目，`VisionFive 2` 的价值主要体现在下面几点：

- 它是 `riscv64`
- 启动链和 `QEMU virt` 同属 `OpenSBI` 语义世界
- 设备树资料公开度高
- `U-Boot` / `OpenSBI` / `Linux DTS` 都能找到现成资料

这会直接降低以下几项工作的不确定性：

- 内核入口怎么接
- `hartid` / `dtb` 传参怎么对
- `DTB` 怎么准备
- 串口和时钟的参考实现从哪里抄

### 3.5 仍然必须补的东西

即使这样，它也不是“换个平台名就能跑”。

至少还要补：

- `riscv64-visionfive2.toml`
- `axhal` 下的 `riscv64_visionfive2/`
- 串口初始化
- 中断控制器初始化
- 定时器初始化
- 真实块设备驱动路径

最关键的一点是：

- 当前 `qemu-virt` 用的是 `virtio-mmio` 根盘
- `VisionFive 2` 真实世界里更可能走 `SD/eMMC`

所以根盘这一层不能沿用现在的 `virtio-blk` 假设。

### 3.6 对根盘方案的影响

如果只是为了“开机进 shell”，对 `VisionFive 2` 最现实的目标应该是：

1. 先保留厂商常规启动链
2. 用厂商推荐方式把内核和 DTB 拉起来
3. 把 `extra_rv.img` 对应的内容放进实际 rootfs 分区
4. 让内核把这块真实 `SD/eMMC` 盘当根盘挂载

这里建议你把“自己的磁盘”理解成：

- 不是额外挂第二块盘
- 而是直接把你自己的 `rootfs` 放到开发板实际启动用的那块盘里

### 3.7 适配难点

`VisionFive 2` 最大的难点不是启动链，而是下面两层：

- 板级驱动适配
- 根盘驱动适配

如果只要求“看到 shell”，优先级建议是：

1. 串口
2. `main()` 入口日志
3. 定时器
4. 块设备
5. ext4 根盘
6. `BOOT_MODE=shell`

### 3.8 结论

如果你真要从这两块板子里选一块先做，我更建议先做 `VisionFive 2`。

它的优势是：

- 和当前仓库的 `riscv64` 方向天然一致
- 启动链更接近现有认知
- 公开资料更系统
- `DTB` / `OpenSBI` / `U-Boot` 生态更成熟

## 4. 龙芯 2K1000 星云板分析

### 4.1 先分清“2K1000”和“2K1000LA”

这块板子最容易踩坑的不是驱动，而是资料本身。

公开资料里“`2K1000`”和“`2K1000LA`”经常被混在一起，导致启动链和架构判断很容易错。

大致上要分成两类：

- 早期很多 `2K1000` 教程是 `MIPS/GS264 + PMON`
- 你给出的板子信息是 `2K1000LA / LoongArch`

这两者不能直接混用。

对当前项目来说，真正重要的是：

- 如果你的板子确实是 `2K1000LA / LA264`
- 那它才和当前仓库的 `loongarch64` 方向一致

### 4.2 为什么这块板子的资料容易误导

很多网上能搜到的“龙芯 2K1000 开发板”资料，确实能看到：

- `PMON`
- `boot.cfg`
- `ttyS0,115200`
- `root=/dev/sda1`
- `tftp load kernel + rootfs`

但其中不少教程同时又是：

- `MIPS`
- `GS264`
- `gcc-4.4-gnu`
- `CROSS_COMPILE=mipsel-linux-`

这说明它们更偏向早期 `2K1000` 路线，而不是今天你给的 `2K1000LA / LoongArch`。

因此，对这块板子的正确态度应该是：

- `PMON` 这个启动器思路可以参考
- 但旧 `MIPS` BSP 不能直接拿来当 `2K1000LA` 的板级实现

### 4.3 对当前仓库的有利点

这块板子也不是完全不利。

从当前仓库视角看，它的有利点在于：

- 仓库已经有 `loongarch64` 架构支持
- 工具链目标里已经包含 `loongarch64-unknown-none`
- `extra_la.img` 已经能生成最小根盘

另外，公开资料还能看到两条对我们有帮助的信息：

- Linux 主线已有 `loongson-2k1000.dtsi`
- 社区里也能找到 `2K1000LA` 方向的 `PMON` 仓库

这至少说明：

- `2K1000LA / LoongArch` 这条线不是完全封闭的黑盒
- 设备树和引导程序并非完全没有公开参考

### 4.4 对当前仓库的不利点

这块板子真正麻烦的地方，在于它和当前 `loongarch64-qemu-virt` 的差距可能更大。

主要体现在：

- 当前仓库的 `loongarch64` 现成平台仍然是 `QEMU virt`
- 真实板子的启动器可能不是 `U-Boot + DTB` 主路线，而是 `PMON`
- 根盘路径可能更偏向：
  - `SATA`
  - `USB`
  - `sda1`
  - `boot.cfg`
- 板级初始化和地址布局大概率与 `qemu-virt` 完全不同

这意味着一旦你走这块板子，适配工作会更像：

- 新做一套 `loongarch64` 实板 BSP

而不是：

- 在现有 `qemu-virt` 基础上平滑迁移

### 4.5 “自己的磁盘” 在这块板子上更像什么

从现有公开资料看，龙芯 `2K1000` 这类板子很常见的一条路径是：

- 启动器先读 `/boot/boot.cfg`
- 再按里面的配置去加载：
  - `kernel`
  - `initrd`
  - 或者直接指定 `root=/dev/sda1`

这意味着对你当前项目来说，更现实的落地方式可能是：

1. 保留开发板已有 bootloader 逻辑
2. 准备一个最小 rootfs 分区
3. 把 `extra_la.img` 的内容同步进这个分区
4. 修改启动项让内核从这块盘启动
5. 用 `BOOT_MODE=shell` 保证进系统后不跑测试

也就是说，这里“自己的磁盘”更像：

- 启动器已经能识别的一块真实磁盘分区

而不是：

- 像 QEMU 一样随手塞一个原始镜像文件进去

### 4.6 这块板子的核心风险

相比 `VisionFive 2`，`2K1000LA` 这条线的风险更集中在下面三点：

- 板子真实启动链可能强依赖 `PMON`
- 新老 `2K1000` 资料混杂，容易误用 `MIPS` 文档
- 根盘和设备树资料的板级差异可能更大

### 4.7 结论

如果你只是想尽快把真实板子拉到“进 shell”的最小目标，这块板子不是不能做，但更容易在前期被资料混淆拖慢。

只有在下面这个前提成立时，我才建议优先考虑它：

- 你手里已经有这块板子的成套厂商 BSP、PMON/boot 文档、DTB 和烧录资料

否则，单靠公开资料硬推，会比 `VisionFive 2` 更费时间。

## 5. 两块板子横向比较

### 5.1 适配方向对比

`VisionFive 2`：

- 对应当前仓库的 `riscv64`
- 启动链更接近 `OpenSBI + U-Boot + DTB`
- 公共资料更完整

`2K1000LA 星云板`：

- 对应当前仓库的 `loongarch64`
- 更可能遇到 `PMON` 体系
- 板级资料更容易混入旧 `2K1000/MIPS` 内容

### 5.2 和当前仓库的距离

`VisionFive 2` 距离当前仓库更近，主要因为：

- 当前仓库的 `riscv64` 线更成熟
- `OpenSBI` 语义更连续

`2K1000LA` 距离当前仓库更远，主要因为：

- 当前只有 `loongarch64-qemu-virt`
- 真实板子的启动器和存储路径更可能完全换一套

### 5.3 根盘工作量

两块板子都不能直接复用现在的 `virtio-blk` 根盘逻辑。

但相对来说：

- `VisionFive 2` 更可能走标准 `SD/eMMC + DTB + U-Boot`
- `2K1000LA` 更可能受制于板厂既有启动器和磁盘组织方式

### 5.4 推荐顺序

如果你的目标是“尽快有一块板能进入 shell”，推荐顺序是：

1. `VisionFive 2`
2. `2K1000LA 星云板`

## 6. 我对你当前场景的建议

如果你不是为了论文或比赛展示必须“两块板都上”，而只是想真正把一个实板先打通，我建议：

- 第一块先做 `VisionFive 2`
- 把目标严格收敛到：
  - 串口有日志
  - 能进入 `main()`
  - 能挂 rootfs
  - 能进 shell

等这条链打通后，再回头做 `2K1000LA`。

原因很简单：

- 先打一块“资料更清楚、启动链更统一”的板子，能把你当前的 `shell + 最小 rootfs` 方案尽快闭环
- 之后做 `2K1000LA` 时，你已经知道项目里哪些层是通用的，哪些层一定要重做

## 7. 如果现在就开始动手，优先准备什么

### 7.1 对 VisionFive 2

优先准备：

- 正确板型版本号
- 当前板子是 `SD` 启动还是 `eMMC` 启动
- 可用的串口接法
- 当前可用的 `U-Boot` / `OpenSBI`
- 对应板子版本的 `DTB`

### 7.2 对 2K1000LA 星云板

优先准备：

- 确认 CPU 真实型号是不是 `LS2K1000LA`
- 确认当前启动器到底是 `PMON` 还是别的
- 确认 rootfs 实际在 `SATA/USB/eMMC` 哪一类介质上
- 拿到板厂 BSP、DTB、烧录说明
- 确认现有资料是 `LoongArch` 还是旧 `MIPS`

## 8. 参考资料

下面这些资料是本次分析直接参考过的入口，后续做板级适配时也建议优先从这里继续往下钻：

- VisionFive 2 官方 U-Boot 文档：
  - <https://docs.u-boot.org/en/v2025.10/board/starfive/visionfive2.html>
- StarFive VisionFive2 SDK 仓库：
  - <https://github.com/starfive-tech/VisionFive2>
- VisionFive 2 启动模式说明：
  - <https://www.manualslib.com/manual/3003066/Starfive-Visionfive-2.html?page=41>
- Linux 主线 `loongson-2k1000.dtsi`：
  - <https://raw.githubusercontent.com/torvalds/linux/master/arch/loongarch/boot/dts/loongson-2k1000.dtsi>
- `2K1000LA` 社区 PMON 仓库：
  - <https://github.com/loongson-community/pmon-ls2k1000la>
- 2K1000 板卡启动与 rootfs 恢复示例：
  - <https://developer.aliyun.com/article/1171071>
- 2K1000 PMON 编译示例：
  - <https://www.cnblogs.com/liyue3/p/15740164.html>

## 9. 最后的判断

一句话总结：

- `VisionFive 2` 更适合作为第一块落地板
- `2K1000LA 星云板` 不是不能做，但更依赖厂商现成资料，前期更容易踩“型号混淆”和“启动链不统一”的坑

如果你下一步要我继续，我建议直接在这个判断基础上再写两份更细的文档：

- `VisionFive 2 适配任务拆解`
- `2K1000LA 星云板适配任务拆解`

这样你后面真正动手时，任务会更清楚。
