# RV VF2 真实平台移植代码审查

本文不是使用手册，而是对 `riscv64-starfive-vf2` 真机移植代码的回溯审查，回答一个更具体的问题：

`VisionFive 2` 真机移植到底做了哪些工作，哪些是架构级改动，哪些是代码级落点，哪些又只是后续为了“真机可用”补上的配套。

## 审查范围

本次主要回看下面几组关键变更：

- VF2 平台初始移植，首次引入 `axhal` 平台目录与平台配置。
- 首次加入 `rv_vf2_build` 构建目标。
- 把真机构建产物与上板产物链路补齐。
- 修正 VF2 SMP hart 映射，并补一条真机最小启动脚本路线。
- 加入 SD 卡/TFTP 真机部署与调试配套。
- 修复 VF2 上最关键的真机可靠性问题，主要是 SD/MMC 初始化和串口输出。

审查结论先说在前面：`VF2` 的移植本质上不是“把 QEMU virt 换个名字”，而是把内核从 `riscv64-qemu-virt` 的地址布局和设备假设里拆出来，重新对接到 `JH7110 + OpenSBI + U-Boot + SD rootfs` 这条真实硬件启动链上。

## 1. 平台接入层：把 VF2 变成一个独立平台族

第一步不是驱动，而是让编译系统和 `axhal` 真正认识这个平台。

- `arceos/modules/axhal/src/platform/mod.rs` 为 `platform_family = "riscv64-starfive-vf2"` 新增分支。
- `arceos/configs/platforms/riscv64-starfive-vf2.toml` 新建平台配置。
- 顶层 `Makefile` 新增 `rv_vf2_build` / `rv_vf2` 目标，后续又演进成现在的真机构建入口。

这一步的意义是把“真机差异”收敛成一组可选择的平台配置，而不是把 VF2 特判散落到通用代码里。

## 2. 启动与地址空间：从 QEMU 的 `0x8000_0000` 迁到 VF2 的 `0x4000_0000`

这是 VF2 移植里最核心的架构差异。

当前 `arceos/configs/platforms/riscv64-starfive-vf2.toml` 已明确：

- 物理内存基址：`0x4000_0000`
- 内核加载物理地址：`0x4020_0000`
- 内核高半虚拟地址：`0xffff_ffc0_4020_0000`
- 定时器频率：`4_000_000`

对应的启动代码在 `arceos/modules/axhal/src/platform/riscv64_starfive_vf2/boot.rs`。

这里做的不是简单改常量，而是重写了早期页表建立逻辑：

- `BOOT_PT_SV39[1]` 映射 `0x4000_0000..0x8000_0000`
- `BOOT_PT_SV39[0x101]` 映射其高半区线性映射

也就是说，VF2 不是沿用 QEMU virt 常见的“DDR 从 2 GiB 起步”的假设，而是显式修正了：

- 物理 1 GiB block 索引从 `2` 变成 `1`
- 高地址线性映射索引从 `0x102` 变成 `0x101`

如果这一步不改，内核一打开 MMU 就会把真实 DDR 映射错位，后续所有地址转换都会错。

另外，`_start` 明确采用 OpenSBI 约定：

- `a0 = hartid`
- `a1 = dtb`

说明 VF2 的移植路线并没有绕开固件重做 M 模式，而是建立在 `OpenSBI -> S-mode kernel` 的现实启动链上。这是一个非常重要的工程选择：尽量复用已有固件能力，避免把移植问题升级成“重写板级固件”问题。

## 3. CPU 拓扑与 SMP：修正 JH7110 的 hart 编号模型

VF2 的 CPU 拓扑和 QEMU riscv virt 不同，真正踩坑的点在于 `hart 0`。

当前 `arceos/modules/axhal/src/platform/riscv64_starfive_vf2/mod.rs` 里有两处关键逻辑：

- 注释明确说明 JH7110 有 5 个 hart，其中 `hart 0` 是 `S7 monitor`
- `hartid_to_cpu_id()` 用 `hartid.saturating_sub(1)` 把 `hart 1..4` 映射为逻辑 CPU `0..3`

后续又修了 `mp.rs` 的二级核启动逻辑：

- `start_secondary_cpu(cpu_id, stack_top)` 不再把逻辑 CPU 直接当作物理 hart
- 改成 `let hartid = cpu_id + 1`

这说明移植过程中已经从“能编过”进化到“理解了板子的真实核拓扑”。如果不做这个修正，SMP 启核会错误地尝试碰 `hart 0`，在 VF2 上这是错误目标。

换句话说，VF2 的 SMP 适配并不是套 `riscv64-qemu-virt` 的通用 HSM 模板，而是做了真实 JH7110 核编号语义的矫正。

## 4. 中断、时钟与控制台：尽量复用 SBI，而不是重写一套板级驱动

VF2 这一支的策略很清楚：优先复用 OpenSBI 已经提供好的 S-mode 服务。

### 4.1 定时器

`arceos/modules/axhal/src/platform/riscv64_starfive_vf2/time.rs`：

- 直接使用 RISC-V `time` CSR
- `set_oneshot_timer()` 通过 `sbi_rt::set_timer()` 设置下一次时钟中断
- 频率来自平台配置的 `4 MHz`

这意味着移植工作不是写 JH7110 私有 timer driver，而是把内核定时框架对接到 SBI timer 扩展。

### 4.2 中断

`arceos/modules/axhal/src/platform/riscv64_starfive_vf2/irq.rs`：

- 当前真机路径主要打通 `S_TIMER`
- 打开 `sie::set_ssoft()/set_stimer()/set_sext()`
- `S_EXT` 还保留在框架里，但 PLIC claim/complete 并未真正接上

这说明 VF2 现阶段的“可用”定义是：

- 定时器中断可用
- 外部中断框架占位
- 复杂外设中断仍未板级化

这是一个很典型、也很合理的 bring-up 分层：先打通 boot + timer + console + block，后续再扩完整外设。

### 4.3 控制台

`arceos/modules/axhal/src/platform/riscv64_starfive_vf2/console.rs` 的演进很能说明问题。

初版思路是：

- 依赖 OpenSBI 已经初始化好的串口
- 优先走 SBI console 接口

但后续修复里又增加了降级策略：

- `console_write_byte` 失败时退回 legacy SBI
- `console_write` / `console_read` 失败时也退回 legacy 路径

这说明真实板上并不是“理论上有 SBI console 就万事大吉”，而是已经遇到过新旧 SBI console 行为不一致、输出不稳定的问题，所以补了兼容回退。这是很典型的真机修补，而不是文档层面的移植说明。

## 5. 存储路径：VF2 真正可用的关键在 MMC/SD，而不是 VirtIO

从当前平台配置就能看出来，VF2 真机并不走 QEMU 那套 VirtIO：

- `virtio-mmio-regions = []`
- 真正重要的 MMIO 是 `MMC0/MMC1`

当前 `Makefile` 的 `rv_vf2_build` 会显式打开：

- `PLATFORM=riscv64-starfive-vf2`
- `FEATURES="$(FEATURES),driver-jh7110-sd"`
- `SMP=1`
- `MEM=2G`

也就是说，真机构建不是沿用通用块设备探测，而是明确要求带上 JH7110 SD 驱动。

对应代码在 `arceos/modules/axdriver/src/drivers.rs`：

- `Jh7110SdDriver` 只在 `riscv64-starfive-vf2` 上启用
- 固定探测 `MMC1_BASE = 0x1602_0000`
- 成功初始化后，把整卡封装为 `Vf2SdRootfsBlock`
- 再把分区 2 暴露为 rootfs block device

这一步很重要，因为它意味着真机 rootfs 路径已经从“板外手工加载镜像”推进到了“内核自己识别 SD 控制器并挂根分区”。

## 6. VF2 真机可靠性修复：真正解决的是 SD 卡初始化细节

这次后续修复是 VF2 真实平台移植里非常关键的一步，因为它开始处理“QEMU 能过、真机会挂”的那类细节。

当前 `arceos/modules/axdriver/src/dw_mmc/mod.rs` 里，至少能看到三类明显的真机修正。

### 6.1 只在 ACMD6 成功后切 4-bit 总线

现在的逻辑是：

- 先发 `CMD55`
- 再发 `ACMD6`
- 两条命令都成功时才把控制器切到 `CTYPE_4BIT`
- 否则保持 `CTYPE_1BIT`

这不是“优化”，而是在防止控制器和卡的总线宽度状态不一致。这个问题在真机上会直接表现为后续数据传输异常。

### 6.2 把传输时钟从理论 25 MHz 降到约 6.25 MHz

代码里明确写了：

- 老固件留下的 JH7110 MMC sampling phase 状态不总是可靠
- 在这个状态下 25 MHz 会在首个 `CMD17` 附近产生 CRC 错误
- 所以通过 `CLKDIV = 4` 退回到更保守的速率

这类补丁只会出现在真机 bring-up，不会来自“抄一份文档配置”。

### 6.3 驱动流程本身也围绕 VF2 真机问题做过修正

当前驱动代码还能看到另外两处带中文注释的经验性修正：

- `CMD9` 必须在 `CMD7` 选卡前发，否则 VF2 真机会超时
- `CMD17` 单块读不应带 `STOP` 标志，否则会在后续扇区稳定失败

这说明 VF2 的 SD 路线已经不是“平台目录存在”，而是已经被真实 rootfs 启动链反复打磨过。

## 7. 运行时与启动脚本：把“能启动”推进到“能进入真机 shell”

VF2 的移植并不止于 `axhal`。

历史上曾引入一条专用最小启动脚本路径 `vf2_2k1000.sh`，核心目标是：

- 不走完整评测脚本
- 不做复杂预热
- 直接进交互 shell

这条路线后来被当前的 `RUN_TYPE=3` 最小 shell 路径吸收，但它反映了一个重要事实：

真机移植不仅要考虑“内核入口”，还要考虑“用户态最小可用环境”。

当前 `src/main.rs` 的对应策略是：

- 非 `1.sh` 路线补齐基础终端环境变量
- 优先探测真实 rootfs 上的 `busybox`
- `3.sh` 路线直接用最小 shell 进入用户态

这部分虽然不完全是 VF2 专属代码，但它直接服务于 VF2/2K1000 这类真机 bring-up 场景。

## 8. 部署链路：从“编译出 bin”到“真能上板”

VF2 相关历史提交里，另一个很重要的工作是把“产物”和“上板动作”打通。

### 8.1 构建产物

当前 `Makefile` 会在 `rv_vf2_build` 后生成：

- `kernel-rv-vf2`
- `code_riscv64-starfive-vf2.bin`
- `tftpboot/starryos.bin`

这三类产物分别服务于：

- SD FAT 分区启动
- 手工 U-Boot 加载
- TFTP 网络加载

### 8.2 SD 卡写盘脚本

`rv_vf2_2_sdcard.sh` 做的不是简单 `dd`，而是一条完整的 macOS 真机部署路径：

- 识别外置 SD 卡
- 重分区为 `p1 FAT32 + p2 rootfs`
- `p1` 写入 `kernel-rv-vf2`
- `p2` 直接写入 ext4 rootfs 镜像
- 自动 eject

这类脚本不属于“内核功能”，但属于真实平台移植的一部分，因为它把工程流程从“你自己想办法把镜像放上去”收敛成了仓库内可复用动作。

### 8.3 TFTP 调试链

后续还补了 VF2 的 TFTP/网络调试资料和脚本。这说明项目已经把 VF2 从“只能线下烧 SD 卡”推进到“支持板上网络调试”的阶段。

## 9. 当前实现的边界

从当前代码看，VF2 移植已经完成了最关键的最小闭环：

- OpenSBI 进入内核
- 正确的 DDR/MMU 映射
- 正确的 hart 映射
- 可用的时钟/控制台
- 可用的 SD 根文件系统路径
- 可用的真机构建与部署工具

但它仍然明显保留了边界：

- `PLIC` 还没有完成真实 claim/complete 路径
- 没有打通 VF2 GMAC 网络驱动
- 没有把 PCIe/NVMe 外设栈接完整
- 依然强依赖 OpenSBI 提供的控制台和时钟服务

因此，`VF2` 当前更准确的定位是：

> 已完成“真实硬件最小可用 bring-up”，并围绕 SD rootfs 和串口 shell 做了真机级修复；还没有扩展成一个完整的 JH7110 BSP。

## 10. 审查结论

如果把这次 VF2 真实平台移植拆成工作项，它实际完成了下面这些事情：

1. 新建独立平台族与平台配置，而不是复用 QEMU virt。
2. 按 VF2 的真实 DDR 布局重写早期 Sv39 启动映射。
3. 接上 OpenSBI 传入的 hart/DTB 启动约定。
4. 依据 JH7110 实际 CPU 拓扑修正 hart 到逻辑 CPU 的映射。
5. 复用 SBI 打通控制台与时钟，并补上真机兼容回退。
6. 以 `MMC1 + JH7110 SD` 为核心，建立真实 rootfs 启动路径。
7. 针对 SD 卡初始化时序、总线宽度、时钟等真机问题做定向修复。
8. 增加真机构建目标、TFTP 产物、SD 写卡脚本和调试工具链。
9. 把用户态启动流程收敛到适合真机 bring-up 的最小 shell 路线。

所以，这次 VF2 移植不是“文档式适配”，而是已经深入到了：

- 架构启动
- 地址空间
- CPU 拓扑
- 控制台/定时器接口
- 存储驱动细节
- 构建与上板流程

这些都属于真实平台移植里最硬的部分。
