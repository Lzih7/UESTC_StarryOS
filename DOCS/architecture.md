# UESTC_StarryOS 整体架构

本文以 `main` 分支的 RISC-V 64 位和 LoongArch 64 位 QEMU 构建为主，沿着两条路径理解内核。启动时，CPU 从平台入口一路执行到第一个用户程序。启动完成后，用户程序通过系统调用使用内核提供的服务。

## 1. 宏内核与用户态边界

UESTC_StarryOS 把进程管理、调度、虚拟内存、文件系统、网络协议栈和设备驱动编译进同一个内核镜像。这些模块运行在内核态，彼此可以调用 Rust 函数、访问共享的内核对象。RISC-V 上的用户程序运行在 **U-mode**，内核运行在 **S-mode**。LoongArch 上对应 **PLV3** 和 **PLV0**。RISC-V QEMU 启动时还会先运行处于 **M-mode** 的 OpenSBI 固件，随后把控制权交给内核。

| 执行位置 | 项目中的例子 | 这么划分的好处 |
| --- | --- | --- |
| 内核态 | `axtask` 负责调度，`axmm` 管理页表，VFS 负责文件访问，`axdriver` 驱动磁盘和网卡 | 可以用特权指令和设备寄存器。一次文件读取进入内核后，VFS 和磁盘驱动可以沿内核调用链协作，省去跨服务进程的消息传递和切换。 |
| 用户态 | BusyBox shell、测试程序、应用程序，以及它们使用的 musl、glibc 和动态链接器 | 用户代码受页表权限约束，普通进程各有独立的用户地址空间。应用出错通常只影响自身，程序和库也可以随根文件系统更新。操作文件、创建进程和使用网络都经系统调用请求内核服务。 |

同处内核态也意味着故障域更大。某个驱动或内核模块若写坏内核内存，可能影响其他模块乃至整个系统。用户态的 UID 0 只影响内核的权限判断，root shell 仍在用户态执行。[内核依赖配置](../Cargo.toml#L17) · [RISC-V 用户态上下文](../arceos/modules/axhal/src/arch/riscv/context.rs#L251) · [LoongArch 用户态上下文](../arceos/modules/axhal/src/arch/loongarch64/context.rs#L233)

## 2. 模块怎样协作

```mermaid
flowchart TB
    subgraph User["用户态"]
        App["BusyBox、libc、应用程序"]
    end
    subgraph Kernel["内核态"]
        Trap["axhal 架构异常入口"]
        Dispatch["src/syscall.rs 系统调用分发"]
        Api["starry-api 系统调用实现"]
        Core["starry-core 进程、地址空间和挂载状态"]
        Ax["ArceOS 内存、调度、文件系统与网络模块"]
        Drivers["axhal 与 axdriver 平台和设备操作"]
        Trap --> Dispatch --> Api
        Api --> Core
        Api --> Ax
        Core --> Ax
        Ax --> Drivers
    end
    App -->|"ecall 或 syscall"| Trap
    Drivers --> Hardware["CPU、定时器、磁盘和网卡"]
```

### 2.1 从目录找到代码

| 目录或模块 | 负责什么 |
| --- | --- |
| `src/` | `main.rs` 完成项目内核的启动，`entry.rs` 创建第一个用户任务，`syscall.rs` 分发系统调用，`mm.rs` 处理架构层交来的缺页异常。[内核入口](../src/main.rs#L128) · [系统调用分发](../src/syscall.rs#L675) |
| `api/` · `starry-api` | 实现 Linux ABI 的系统调用，处理参数、用户指针和错误码，再调用进程、内存、VFS 和网络等服务。[系统调用实现](../api/src/imp/mod.rs) · [用户指针](../api/src/ptr.rs#L9) |
| `core/` · `starry-core` | 管理进程与线程的扩展数据、用户地址空间和 ELF 装载、文件页缓存及挂载状态。[进程状态](../core/src/task.rs#L277) · [ELF 装载](../core/src/mm.rs#L321) · [挂载](../core/src/vfs/mod.rs#L641) |
| `arceos/` | 提供通用内核机制。 `axruntime` 按顺序初始化各组件，`axhal` 封装平台和 CPU 操作，`axalloc` 与 `axmm` 提供分配和映射，`axtask` 提供任务调度，`axfs-ng` 与 `axnet` 提供文件系统和网络服务，`axdriver` 管理实际设备。[运行时入口](../arceos/modules/axruntime/src/lib.rs#L118) · [设备探测](../arceos/modules/axdriver/src/lib.rs#L163) |
| `config/` 和 `vendor/` | `config/` 放项目的架构常量。 `vendor/` 保存依赖源码，例如进程关系所用的 `axprocess`、信号所用的 `axsignal` 和网络协议栈 `smoltcp`。[项目配置](../config/src/lib.rs) · [依赖配置](../Cargo.toml) |

### 2.2 沿一次系统调用走到底

以程序从一个已打开的普通文件读取数据为例。

1. 用户程序调用 libc 的 `read(fd, buf, len)`。libc 按 ABI 放好调用号和参数，执行 RISC-V 的 `ecall` 或 LoongArch 的 `syscall`，CPU 进入 `axhal` 的异常处理入口。内核保存用户寄存器，并用 `a7` 中的调用号分发。[RISC-V 异常入口](../arceos/modules/axhal/src/arch/riscv/trap.rs#L65) · [LoongArch 异常入口](../arceos/modules/axhal/src/arch/loongarch64/trap.rs#L235)
2. `src/syscall.rs` 把调用号转成 `Sysno`，交给 `starry-api` 的 `sys_read`。它用 fd 找到文件对象，先读进内核缓冲区，再拷到用户缓冲区。[分发表](../src/syscall.rs#L149) · [读取实现](../api/src/imp/fs/io.rs#L89)
3. 普通文件通过 `axfs-ng` 访问对应的文件系统。在 ext4 根盘上，实际需要读盘时，I/O 最终交给块设备驱动。内核将字节数或负的错误码写进返回寄存器，异常返回后程序继续在用户态执行。[普通文件实现](../api/src/file/fs.rs#L381) · [根盘文件系统](../arceos/modules/axfs-ng/src/fs/mod.rs#L12) · [返回值处理](../src/syscall.rs#L675)

进程创建和内存访问也走类似的分工。`clone` 由 `starry-api` 组织进程、线程及地址空间，最后把任务交给 `axtask` 调度。缺页则由 CPU 产生异常，`axhal` 把故障地址交给 `src/mm.rs`，再由 `axmm` 查找映射并按需补页。互联网套接字由 `starry-api` 连接到 `axnet` 的 TCP/UDP 实现，需要收发网络数据时使用网卡驱动。[clone 实现](../api/src/imp/task/clone.rs) · [缺页入口](../src/mm.rs#L17) · [套接字实现](../api/src/imp/net/socket.rs#L64) · [网络模块](../arceos/modules/axnet/src/lib.rs#L48)

## 3. 从上电到第一个用户程序

```mermaid
flowchart TD
    Loader["固件或 QEMU 装载内核"]
    Boot["平台 _start 建立启动栈和临时映射"]
    Entry["rust_entry 清理 BSS 并初始化主核"]
    Runtime["axruntime::rust_main 初始化内存、调度、设备和根盘"]
    Main["内核 main 创建内部 init 并挂载伪文件系统"]
    App["run_user_app 装载 BusyBox 并创建用户任务"]
    User["调度到该任务，进入用户态执行"]
    Loader --> Boot --> Entry --> Runtime --> Main --> App --> User
```

### 3.1 内核如何被装载

- **RISC-V QEMU** 的 `make rv` 使用 `-machine virt -bios default`，由默认的 OpenSBI 固件启动，再进入 `-kernel` 指定的内核二进制。QEMU 平台的 `_start` 接收 hart ID 和设备树（DTB）地址，设置启动栈和临时 Sv39 页表，最后跳到高地址的 `rust_entry`。内核进入 S-mode 后仍可通过 SBI 请求固件服务，例如启动其他 hart。应用从 U-mode 发起的系统调用则由内核处理。[QEMU 参数](../arceos/scripts/make/qemu.mk#L33) · [RISC-V 启动入口](../arceos/modules/axhal/src/platform/riscv64_qemu_virt/boot.rs#L33) · [SBI 次核启动](../arceos/modules/axhal/src/platform/riscv64_qemu_virt/mp.rs#L52)
- **LoongArch QEMU** 的 `make la` 通过 `-kernel` 传入内核 ELF。平台 `_start` 配置直接映射窗口和启动栈，建立早期页表、开启分页，再把 CPU ID 传给 `rust_entry`。[QEMU 参数](../arceos/scripts/make/qemu.mk#L43) · [LoongArch 启动入口](../arceos/modules/axhal/src/platform/loongarch64_qemu_virt/boot.rs#L52)
- **真实开发板** 有各自的固件和内核装载方式。例如 VisionFive 2 可以用 U-Boot 从 SD 卡的启动分区加载内核，2K1000LA 可按仓库说明从 PMON 加载，也有 U-Boot 整理镜像和启动的脚本。内核开始执行后会走该开发板对应的 `axhal` 入口。[开发板构建说明](../README.md#真实开发板构建) · [2K1000LA U-Boot 脚本](../la_2k1000_2_ssd.sh#L176)

在 QEMU 中，`-kernel` 和 `-drive` 是两项独立输入。前者提供 CPU 要执行的内核，后者作为虚拟块设备接入，供内核稍后打开根文件系统。BusyBox 和测试二进制来自根盘。[QEMU 磁盘参数](../arceos/scripts/make/qemu.mk#L56) · [ext4 根盘挂载详解](vfs/filesystems-and-rootfs.md)

### 3.2 从平台入口到运行时

1. **平台早期初始化。** 两个平台的 `rust_entry` 都会清零 BSS、初始化主核的 CPU 本地状态和早期计时，再进入 `rust_main`。此时 CPU 执行的是内核启动代码，还没有用户进程。[RISC-V 入口](../arceos/modules/axhal/src/platform/riscv64_qemu_virt/mod.rs#L20) · [LoongArch 入口](../arceos/modules/axhal/src/platform/loongarch64_qemu_virt/mod.rs#L33)
2. **ArceOS 接管。** `axruntime::rust_main` 初始化内存分配器、正式的内核地址空间、平台设备和调度器，再探测块设备及网卡。它从块设备构造 ext4 根文件系统，发布根路径的 VFS 上下文。配置启用 SMP 时，运行时启动次核并等待各核就绪。运行时还会注册定时器中断处理，使 tick 能进入调度器。[运行时初始化](../arceos/modules/axruntime/src/lib.rs#L181) · [中断初始化](../arceos/modules/axruntime/src/lib.rs#L320) · [SMP 启动详解](smp.md)

启用 RTC 的 QEMU 构建会在 `rust_main` 早期打印 `Boot at ...`。此时根盘和用户程序还在后续阶段初始化。等到出现交互提示符时，BusyBox 才已经在用户态运行。[启动日志位置](../arceos/modules/axruntime/src/lib.rs#L118)

### 3.3 从内核入口进入用户态

1. **准备用户环境。** `src/main.rs` 的 `main` 创建内部根进程对象，并在已可用的根文件系统上挂载 `/dev`、`/proc`、`/tmp` 和 `/etc`。顶层 Makefile 默认 `RUN_TYPE=4`，因此通常会选 BusyBox 作为第一个用户程序，由它执行初始化命令并进入交互 shell。其他模式根据配置启动相应脚本，其中模式 1 在找到 `/bin/busybox` 时走交互 shell 分支。[内核入口](../src/main.rs#L128) · [挂载点](../core/src/vfs/mod.rs#L641) · [启动模式](../Makefile#L9)
2. **装载程序。** `run_user_app` 建立新用户地址空间，装载 ELF 和用户栈，准备入口地址、栈指针及线程指针。如果 ELF 指定了动态链接器，内核也装载它，首条用户指令从动态链接器的入口开始。随后建立内部根进程的子进程、首线程和可调度任务，并把任务交给 `axtask`。[首个用户任务](../src/entry.rs#L13) · [ELF 装载](mm/load_user_app.md)
3. **切换特权级。** 调度器选中该任务后，任务使用准备好的用户上下文，RISC-V 执行 `sret`，LoongArch 执行 `ertn`，开始运行用户代码。以后用户程序发起系统调用、触发缺页或被中断时，CPU 再沿异常入口回到内核。[任务入口](../core/src/task.rs#L44) · [RISC-V 模式切换](../arceos/modules/axhal/src/arch/riscv/context.rs#L251) · [LoongArch 模式切换](../arceos/modules/axhal/src/arch/loongarch64/context.rs#L233)
