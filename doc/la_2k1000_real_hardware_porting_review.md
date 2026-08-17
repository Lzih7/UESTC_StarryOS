# LA 2K1000 真实平台移植代码审查

本文回看 `loongarch64-ls2k1000` 真机移植相关提交，重点不是“怎么用”，而是回答：

`2K1000LA` 真机移植到底做了哪些工作，哪些改动已经深入到架构和运行时层，哪些只是部署配套，哪些边界还保留着。

## 审查范围

重点审查了下面几组关键变更：

- 2K1000 平台初版，引入平台配置、`axhal` 平台目录和配套文档。
- 首次加入 `la_2k_build` 真机构建目标。
- 2K1000 真机支持正式落地，补齐平台、驱动、运行时和部署工具链。

如果说 `VF2` 的移植策略偏向“复用 OpenSBI/SBI 能力，补齐真实存储路径”，那么 `2K1000` 的移植明显更重，因为它需要处理的是真实 LoongArch 板级行为：

- PMON 启动方式
- DMW 直映窗口
- 离散 DDR bank
- uncached/cached 访问差异
- 板载 AHCI SATA 根盘
- 老 U-Boot/PMON 对镜像格式和写盘方式的约束

所以，`2K1000` 这次不是只加一个平台目录，而是连共享层都做了真机导向的修正。

## 1. 平台接入层：把 2K1000 从 `loongarch64-qemu-virt` 里拆出来

移植的第一步是建立独立的平台身份：

- `arceos/configs/platforms/loongarch64-ls2k1000.toml`
- `arceos/modules/axhal/src/platform/loongarch64_ls2k1000/`
- 顶层 `Makefile` 的 `la_2k_build`

这一步的意义不只是“能编”，而是明确区分两套完全不同的启动/设备模型：

- `loongarch64-qemu-virt`：基于虚拟平台假设
- `loongarch64-ls2k1000`：基于 PMON + 真实 SoC 外设 + 板载 SATA 的假设

后续很多通用层分支，例如 `axhal::IS_LS2K1000`、`axruntime` 的 loopback-only 路径、PCI 枚举跳过等，都是建立在这个平台身份之上的。

## 2. 启动与地址空间：从 PMON 入口和 DMW 窗口重新定义早期执行环境

`2K1000` 最核心的架构工作在 `arceos/modules/axhal/src/platform/loongarch64_ls2k1000/boot.rs`。

### 2.1 启动协议不是 SBI，而是 PMON

代码明确假设：

- PMON 把内核装载到 `0x0020_0000`
- `a1` 里传入 FDT 指针

这与 RISC-V/OpenSBI 路线完全不同，因此 `boot.rs` 必须自己完成 LoongArch 的最早期 CPU/地址空间准备，而不能借助 SBI。

### 2.2 DMW 窗口是 bring-up 的第一层基础设施

启动汇编在 `_start` 一上来就配置两条 DMW：

- `0x8000_xxxx_xxxx_xxxx`：uncached
- `0x9000_xxxx_xxxx_xxxx`：cached

这不是细枝末节，而是 LoongArch 真机 bring-up 的基础：

- 设备寄存器必须优先走 uncached 窗口
- 普通 RAM 才适合 cached 窗口

如果这一层没分清，串口轮询、AHCI MMIO、定时器、PMC 电源控制都会出问题。

### 2.3 早期页表和 QEMU 完全不是一回事

当前平台配置 `loongarch64-ls2k1000.toml` 里：

- `phys-memory-base = 0x0020_0000`
- `kernel-base-paddr = 0x0020_0000`
- `kernel-base-vaddr = 0x9000_0000_0020_0000`

`boot.rs` 的页表建立逻辑也围绕这个事实展开：

- 建 `BOOT_PT_L0 -> BOOT_PT_L1`
- 用 `BOOT_PT_L1[0]` 覆盖低地址 1 GiB
- 这个 1 GiB 既包含低地址 DDR，也包含大量 MMIO

和 QEMU loongarch64-virt 最大的不同是：

- 真实 DDR 并不从 `0x8000_0000` 开始
- 低地址空间内本身就混着 RAM、hole、MMIO

所以这次移植不是“把 QEMU 常量改小”，而是把早期地址空间假设整体换掉了。

### 2.4 启动阶段加了真实硬件标记点

`boot.rs` 在串口上直接写出 `A/B/C/D/E` 标记：

- DMW ready
- boot stack ready
- boot page table ready
- MMU enabled
- jumping to rust_entry

这属于典型的真机 bring-up 手法，说明移植过程中已经遇到过“日志系统还没起来、只能靠最底层串口字节定位卡点”的场景。

## 3. 内存系统：围绕离散 DDR bank 和严格对齐行为做了平台化修正

`2K1000` 最不像 QEMU 的地方之一，就是内存布局。

### 3.1 平台配置只把连续的 Bank0 当作基础物理内存

`loongarch64-ls2k1000.toml` 当前明确写了：

- `phys-memory-base = 0x0020_0000`
- `phys-memory-size = 0x06E0_0000`

注释里还明确说明：

- `Bank0` 连续
- `Bank1` 前面有 `16 MiB hole`
- 在分配器能自然处理多 bank 之前，默认 free region 只放 `Bank0`

这说明移植者没有把多个 bank 粗暴拼成一个连续区域，而是承认真实物理内存存在洞，并据此约束默认内存模型。

### 3.2 `mem.rs` 把 Bank1/Bank2 作为额外 free region 追加

`arceos/modules/axhal/src/platform/loongarch64_ls2k1000/mem.rs` 又进一步做了平台补充：

- `BANK1_BASE = 0x0800_0000`
- `BANK1_SIZE = 0x0700_0000`
- `BANK2_BASE = 0x9000_0000`
- `BANK2_SIZE = 0x3000_0000`

然后把：

- `default_free_regions()`
- `bank1`
- `bank2`
- `default_mmio_regions()`

串起来交给上层。

这说明真实板上的多 bank 内存已经被正式纳入分配体系，而不是只拿一段低地址 RAM 勉强启动。

### 3.3 构建系统也针对 2K1000 的内存模型做了特殊处理

`arceos/scripts/make/config.mk` 新增了平台特判：

- `loongarch64-qemu-virt` 继续沿用“减掉 256 MiB lowmem”的老规则
- `loongarch64-ls2k1000` 直接固定 `PHYS_MEM_BYTES := 0x06e00000`

这一步很重要，因为它把“真机内存模型”提升到了构建配置层，而不是只寄希望于运行时兜底。

### 3.4 对齐问题不是理论问题，而是真机会直接触发 ALE

这次移植一个很深的改动在 `arceos/modules/axhal/src/arch/loongarch64/trap.rs`。

这次正式落地的真机支持为 `loongarch64-ls2k1000` 新增了：

- `emulate_ls2k1000_unaligned_access()`
- 对 `MemoryAccessAddressError` / `AddressNotAligned` 的平台专用分支

它会解码 fault 指令，软件模拟：

- `ld.h/ld.w/ld.d`
- `ldx.*`
- `ldptr.*`
- `st.h/st.w/st.d`
- `stx.*`
- `stptr.*`

也就是说，移植过程中已经确认：

- LA264 真机会对未对齐标量访问抛异常
- QEMU 可能默许这些访问
- 所以必须在 trap 层显式补软件模拟

这已经不是“板级驱动”范围，而是 CPU 异常语义层面的真实平台适配。

### 3.5 编译链也配合做了严格对齐

除了 trap 兜底，还做了两层编译期收缩：

- `arceos/scripts/make/cargo.mk`：为 `loongarch64-ls2k1000` 加 `-C target-feature=-ual`
- `scripts/ls2k-toolchain/loongarch64-linux-musl-cc`：额外带 `-mstrict-align`

这说明移植不是只在运行时补锅，而是同时从代码生成层面降低未对齐访问概率。

## 4. 控制台、定时器、中断与电源：全部按真机外设语义重接

### 4.1 串口：必须使用 uncached DMW 别名

`arceos/modules/axhal/src/platform/loongarch64_ls2k1000/console.rs` 是这次移植里非常有代表性的真机修正。

它没有用通用 `phys_to_virt()` 去访问 UART，而是明确拼出：

- `UNCACHED_DMW | UART_BASE`

原因代码里已经写得很清楚：

- cached DMW1 适合普通 RAM
- 用它去轮询 UART LSR 可能读到陈旧状态
- 会导致串口输出卡死

另外它还加了：

- `TX_POLL_LIMIT`
- 超时后直接写 THR 的 best-effort fallback
- `tx_timeout_count()` 统计

这说明真机串口问题不是“打印错几个字”那么简单，而是可能直接阻塞整个内核 bring-up。

### 4.2 定时器：直接走 LoongArch CSR timer，而不是 SBI

`time.rs` 做了几件关键事情：

- 使用 `Time::read()` 读当前 tick
- 假定频率 `100 MHz`
- `set_oneshot_timer()` 通过 `TCFG` 设置一次性定时器
- 为满足硬件要求，把 `init_val` 对齐到 4 ticks

这属于 LoongArch 真机路径下对 CPU 私有 timer 的直接对接。

### 4.3 中断：当前只把 CPU timer 作为可用中断打通

`irq.rs` 当前的策略很保守：

- `MAX_IRQ_COUNT = 64`
- 实际启用的只有 `estat::Interrupt::Timer`
- 外部中断控制器 `LIOINTC` 仍未真正路由完成

这说明 2K1000 当前完成的是“可启动、可调度、可跑用户态”的最小中断集，而不是完整 SoC 中断体系。

### 4.4 关机：实现了真机 PMC 电源控制

`misc.rs` 没有走 QEMU GED，也没有走 SBI reset，而是直接写：

- `PMC_BASE = 0x1FE2_7000`
- offset `0x14`
- value `0x3C00`

这表示真实板的 poweroff 路径已经被打通，属于典型的“真机专属板级寄存器控制”。

## 5. 存储路径：2K1000 不是 PCI 枚举块设备，而是板载 AHCI 根盘

这是这次 2K1000 移植最重的一块工程工作。

### 5.1 构建特性层引入了 `driver-ls2k1000-ahci`

相关改动包括：

- `arceos/api/axfeat/Cargo.toml`
- `arceos/modules/axdriver/Cargo.toml`
- `arceos/modules/axdriver/build.rs`

这说明 2K1000 的根盘支持不是临时硬编码，而是被纳入了正式 feature 系统。

### 5.2 驱动注册层新增了平台专用全局探测

`arceos/modules/axdriver/src/drivers.rs` 现在有：

- `Ls2k1000AhciDriver`
- 仅当 `axconfig::PLATFORM == "loongarch64-ls2k1000"` 时探测
- 探测成功后封装成 block device

这一步很关键，因为它把 2K1000 的根盘从“总线枚举设备”变成了“平台自带设备”。

### 5.3 还专门禁止了对 2K1000 做通用 ECAM 总线枚举

`arceos/modules/axdriver/src/bus/pci.rs` 明确写了：

- `loongarch64-ls2k1000` 直接 `return`

原因也写在注释里：

- 2K1000 固件暴露的 PCI 配置窗口不是标准 ECAM
- 按 128 个 ECAM bus 去扫会把真机扫挂

这一步非常说明问题：移植者不是不知道 PCI 框架，而是已经确认“这块板不能按 generic PCI root complex 模型去用”，所以主动绕开。

### 5.4 `ls2k1000_ahci.rs` 实际上实现了一套可用的根盘驱动

`arceos/modules/axdriver/src/ls2k1000_ahci.rs` 做的工作很多：

- 控制器固定地址：`0x400e_0000`
- 使用 polling bring-up，而不是中断
- 只用一个 command slot，降低复杂度
- DMA 走专门分配的 bounce buffer
- 通过 uncached DMW 访问控制器和 DMA 缓冲
- 每个硬件等待都带 deadline，避免卡死

更关键的是，它没有对控制器做标准 AHCI 全局复位，而是保留了固件已经做好的平台初始化状态，因为代码注释已经说明：

- 在 LS2K1000 上，通用 `GHC.HR` reset 会把 `PI` 清掉
- 随后需要未知的 SoC 平台重初始化序列

这属于很典型的真机经验：标准 AHCI 规范动作，在这块板上反而不安全。

### 5.5 驱动最终把 Linux 分区暴露成 rootfs

AHCI 驱动不仅探测盘，还做了：

- `IDENTIFY`
- 读 MBR
- 找类型为 `0x83` 的 Linux 分区
- 保存 `start_block` 与 `blocks`
- 对外暴露该分区为块设备

这意味着 2K1000 的根文件系统并不是“整盘 ext4 镜像直挂”，而是面向真实 SSD 分区布局工作的。

## 6. 运行时共享层：为了真机 bring-up，补了一批平台外的支撑逻辑

这次正式落地的价值不只在平台目录，还在共享层。

### 6.1 `axhal` 导出了 2K1000 专用早期标记能力

`arceos/modules/axhal/src/lib.rs` 新增：

- `early_debug_marker(byte)`
- `IS_LS2K1000`

这给更高层提供了“在日志系统没起来之前还能输出诊断字节”的能力。

### 6.2 `axruntime` 对 2K1000 做了 bring-up 导向的初始化分支

`arceos/modules/axruntime/src/lib.rs` 里，2K1000 被单独处理：

- 避开可能卡死的日期/十进制时间格式化
- 在多个初始化阶段打 `early_debug_marker`
- 对 2K1000 关闭常规 `axlog` 时间戳日志
- 挂完 block rootfs 后，不再尝试普通 NIC 初始化
- 改为 `axnet::init_loopback_only()`

这说明移植已经深入到“真机启动时哪些基础库操作会卡住”这一层，而不是只在 HAL 范围内兜着。

### 6.3 `axnet` 专门新增了 loopback-only 路线

`arceos/modules/axnet/src/lib.rs` 和 `smoltcp_impl/mod.rs` 新增了：

- `init_loopback_only()`
- 独立的 loopback 初始化与后台 poller

原因很明确：

- 2K1000 当前没有内核内 GMAC 驱动
- 但用户态仍可能需要 loopback 网络能力

这是一种很务实的真机适配方式：先保住本地 socket 语义，再把真正物理网卡驱动留到后面。

### 6.4 `/proc/meminfo` 改成了动态生成

`core/src/vfs/proc.rs` 的 `/proc/meminfo` 不再返回静态假值，而是改成根据：

- `allocator.used_bytes()`
- `allocator.available_bytes()`

动态生成 `MemTotal/MemFree/MemAvailable`。

这个改动看起来像“顺手优化”，但在真机 bring-up 里很重要，因为 2K1000 引入了多 bank 内存和真实根盘场景，静态内存数字会误导现场调试。

## 7. 构建与部署链：2K1000 的难点还在于镜像格式和写盘流程

### 7.1 `Makefile` 已经把真机限制编码进构建目标

当前 `la_2k_build` 不是简单 `PLATFORM=loongarch64-ls2k1000`，还明确规定：

- `PATH` 前置 `scripts/ls2k-toolchain`
- `FEATURES="$(LS2K_FEATURES)"`
- `SMP=1`
- 输出 `kernel-la-2k`
- 同时生成 `tftpboot/kernel-la-2k.uImage`

`LS2K_FEATURES` 当前只保留：

- `fs`
- `page-alloc-64g`
- `rtc`
- `dyn`
- `driver-ls2k1000-ahci`

注释里也说得很直接：

- 二核启动/IPI 还没实现，真机镜像必须先强制单核
- 没有内核内 GMAC 驱动，不能沿用通用 `net`

这不是保守，而是把真实板子的限制显式固化到了构建入口。

### 7.2 额外补了 vendor-compatible 的 legacy uImage 生成器

`scripts/mkimage_legacy_loongarch.py` 做的事情是：

- 生成 legacy uImage header
- 强制 `IH_ARCH_LOONGARCH = 0x1B`
- 默认 load/entry 为 `0x00200000`

这说明 2K1000 真机并不是“裸 bin 一定能吃”，而是需要兼容板载固件已有的镜像格式习惯。

### 7.3 `la_2k1000_2_ssd.sh` 解决的是“如何把 rootfs 真正送进板载 SSD”

这份脚本做的事情远比“拷文件”复杂：

- 校验 rootfs 是裸 ext4 镜像
- 核对大小、扇区数、可选 SHA256
- 按固定大小切块
- 生成 U-Boot 命令清单
- 生成可 `source` 的 legacy script
- 强制把每次 `scsi write` 限制在 `0x8000` sectors 以内

脚本里明确写了一个非常真机化的约束：

- 旧控制器对单次大块写不可靠
- 128 MiB TFTP 块必须进一步拆成 16 MiB 写入请求

这类逻辑只会出现在真正踩过板子之后。

## 8. 当前实现的边界

从当前代码看，2K1000 已经完成了：

- PMON -> kernel 启动
- DMW + MMU 初始化
- 真实 DDR bank 接入
- uncached UART 控制台
- LoongArch CSR timer
- PMC poweroff
- AHCI SATA 根盘
- loopback-only 网络最小可用路径
- 真机构建、uImage 生成、SSD 写盘流程

但它仍然保留了明显边界：

- SMP 仍未实现，当前只建议 UP
- LIOINTC 外部中断还没完整接通
- 没有板载 GMAC 驱动
- PCI 配置空间不能按标准 ECAM 枚举
- RTC 设备还没有真正驱动化

所以，当前 2K1000 的准确定位应当是：

> 已经完成从 PMON 到内核、从 AHCI 到 rootfs、从串口到用户态 shell 的真实硬件最小闭环；但还没有扩展成覆盖全部 SoC 外设的完整 BSP。

## 9. 审查结论

如果把这次 `la_2k1000` 真实平台移植拆成工作项，它实际完成了下面这些事情：

1. 新建独立 `loongarch64-ls2k1000` 平台族和构建入口。
2. 按 PMON + DMW 模型重写 LoongArch 真机早期启动代码。
3. 把低地址、离散 bank 的 DDR 布局真正接入内存管理。
4. 为 LA264 的未对齐访问补了 trap 级软件模拟和编译期对齐约束。
5. 用 uncached DMW 修正 UART 访问语义，并补串口超时退化路径。
6. 直接接通 LoongArch CSR timer 与 PMC poweroff。
7. 新增板载 AHCI SATA 根盘驱动，并明确绕开危险的 generic PCI ECAM 枚举。
8. 在运行时层面加入 early marker、loopback-only 网络和动态 `/proc/meminfo`。
9. 增加 strict-align 工具链包装器、legacy uImage 生成器和 SSD 写盘脚本。

因此，这次 2K1000 的移植已经深入到了：

- LoongArch 启动模型
- 异常/对齐语义
- 真机内存拓扑
- 设备缓存一致性访问方式
- 根文件系统设备模型
- 构建产物格式
- 上板部署流程

这些都已经超出了“加个平台目录”的范围，属于一套真正面向实板 bring-up 的工程化移植。
