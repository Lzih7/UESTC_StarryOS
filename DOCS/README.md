# UESTC_StarryOS 实现分析

本目录记录 UESTC_StarryOS 相对于指定上游基线的实现变化，按子系统逐步整理。

| 文档 | 内容 |
| --- | --- |
| [整体架构](architecture.md) | 内核态与用户态的分工、模块调用关系，以及从固件装载内核到启动首个用户程序的流程 |
| [Linux ABI 支持现状](linux-abi.md) | 按子系统列出已接入、桩实现与缺失的系统调用和伪文件，并给出值得扩展的功能及建议顺序 |
| [内存管理](memory-management.md) | 从物理分配、地址空间、映射后端、缺页、fork/exec 到内存系统调用，区分继承实现、实际启用路径、新增能力与当前限制 |
| [进程管理](process-management.md) | 从 shell 启动子命令串起进程、线程与调度任务，比较 clone、exec、组退出和 wait 的上游实现、双架构差异与验证边界 |
| [多核机制（SMP）](smp.md) | 从双架构次核启动和每核数据区讲到任务分配、亲和性迁移、跨核唤醒与 TLB 刷新 |
| [虚拟文件系统（VFS）](vfs.md) | 从扇区、inode 和节点回调读懂上游 ext4、tmpfs、devfs、procfs，再对照项目的同步、回收、权限和挂载传播改动 |
| [四种文件系统与 ext4 根盘的挂载](vfs/filesystems-and-rootfs.md) | 从 QEMU 镜像、块驱动和超级块追到根目录 inode 2，用两张公开镜像的实际块号解释 ext4，再对照 tmpfs、devfs、procfs 的数据来源 |
| [sys_clone 详解](process/sys_clone.md) | 对照 flags 跟踪新进程和线程的创建、资源共享、TID 写回与 vfork 等待 |
| [sys_setpriority 详解](process/sys_setpriority.md) | nice 值的存放、继承与查询，目标选择与权限检查流程，以及它为何尚不影响 RR 调度 |
| [地址访问流程与 Backend](./mm/address-access.md) | 从用户指令、TLB/页表到缺页处理，结合匿名页、文件页、共享页和 COW 说明 Backend 的职责 |
| [缺页异常处理](./mm/page-fault.md) | 从汇编异常入口、`PAGE_FAULT` 注册到 `AddrSpace` 和后端补页，说明成功重试及失败处理 |
| [load_user_app：ELF 如何装入用户地址空间](./mm/load_user_app.md) | 沿一个跨页的 ELF 段追踪文件偏移、用户虚拟地址和物理帧，对比立即复制与按需映射，并说明新程序从哪个入口开始执行 |
| [sys_mmap 详解](./mm/sys_mmap.md) | 逐阶段讲解 `sys_mmap` 的参数校验、选址、文件后端判定、四种后端路由与遗留隐患 |

本轮基线是本地提交 `c0e82013acde7acfc92b3b832c8b98b6a610b14f`，其提交说明为 `main.f3950798430c9573d702bf2e1f9456f985e2200f`；分析目标为 `28bb3eabca9fa9ab5810f8b1777fa1ce945efa1e`。

文档依据代码和 Git 差异，不把功能存在、默认启用与测试通过混为一谈，也不依据提交作者字段推断个人贡献归属。
