# Starry Mix 操作系统架构文档 🌟

本文档详细介绍了基于 `starry-next` 和 `arceos` 的 **Starry Mix** 操作系统的整体架构、模块划分以及系统的启动与执行流程。

---

## 1. 系统架构图 📊

Starry Mix 采用了分层的架构设计，从底层硬件抽象到上层系统调用接口，层层递进，实现了高度模块化和对 Linux 接口的兼容。

```mermaid
graph TD
    %% 外部应用层
    subgraph UserSpace ["用户态 (User Space)"]
        Apps[用户应用程序 - busybox, 测试用例]
        Libs[C标准库 - musl, glibc]
    end

    %% 系统调用层
    subgraph API_Layer ["系统调用接口层 (starry-api)"]
        Syscall[Syscall Dispatcher - src/syscall.rs]
        FileAPI[文件API - file]
        SignalAPI[信号API - signal]
        SocketAPI[网络API - socket]
        TimeAPI[时间API - time]
    end

    %% 核心业务逻辑层
    subgraph Core_Layer ["系统核心层 (starry-core)"]
        ProcessMgr[进程管理 - task/process]
        VFS[虚拟文件系统 - vfs]
        MM[内存管理与ELF加载 - mm]
        Futex[进程间同步 - futex]
        Resource[资源管理 - resources]
    end

    %% 基础操作系统层
    subgraph ArceOS_Layer ["基础底座层 (ArceOS Modules)"]
        axhal[硬件抽象层 - axhal]
        axmm[基础内存管理 - axmm]
        axtask[基础任务调度 - axtask]
        axfs[底层文件系统 - axfs-ng]
        axnet[底层网络堆栈 - axnet]
        axdriver[设备驱动 - axdriver]
    end

    %% 硬件层
    subgraph Hardware ["底层硬件 (Hardware)"]
        RISCV[RISC-V 64]
        LoongArch[LoongArch 64]
    end

    %% 依赖关系箭头
    UserSpace -->|系统调用 - Syscall| Syscall
    Syscall --> FileAPI & SignalAPI & SocketAPI & TimeAPI
    API_Layer --> Core_Layer
    Core_Layer --> ArceOS_Layer
    ArceOS_Layer --> Hardware
    
    %% 配置模块
    Config[配置层 - starry-config] -.-> API_Layer
    Config -.-> Core_Layer
```

---

## 2. 核心组件分析 🧩

项目代码库主要被拆分为以下几个核心目录/Crate：

### 2.1 底层底座：`arceos` (组件化 OS 框架)
ArceOS 提供了系统运行的基础组件（以 `ax` 前缀命名），实现了操作系统的基础设施：
- **`axhal`**: 硬件抽象层，处理架构相关（如 RISC-V, LoongArch）的底层细节（中断、页表、上下文切换）。
- **`axtask` / `axmm`**: 基础的线程级任务调度和物理/虚拟内存管理。
- **`axfs-ng` / `axnet` / `axdriver`**: 提供基础的文件系统驱动、网络协议栈和设备驱动。

### 2.2 系统核心层：`core` (`starry-core`)
在 ArceOS 的基础上，封装并实现了宏内核所需的高级抽象：
- **进程与任务 (`task` / `process`)**: 引入了完整的进程生命周期管理，支持 Linux 语意的进程层次结构。
- **文件系统扩展 (`vfs`)**: 挂载各类文件系统，管理全局的文件描述符和目录结构。
- **内存与加载 (`mm`)**: 负责解析并加载 ELF 格式的可执行文件，支持将常用动态库缓存入内存以提升性能。

### 2.3 系统调用接口层：`api` (`starry-api`)
充当内核与用户态程序之间的桥梁：
- 接收并解析来自用户态的系统调用（Syscall）。
- 实现了大量与 Linux 兼容的 POSIX 接口（包括 `file`, `ptr`, `signal`, `socket`, `time` 等模块）。
- 将用户态的请求转发给 `starry-core` 或更底层的 ArceOS 模块执行。

### 2.4 顶层入口：`src` (`starry`)
整个内核的顶层包装器，负责系统的初始化组装：
- **`main.rs`**: 内核的入口点，进行系统初始化、VFS 挂载和 ELF 缓存。
- **`entry.rs`**: 提供进入用户态运行应用程序的逻辑。
- **`syscall.rs`**: 全局系统调用分发器，根据调用号转发到 `starry-api` 的具体实现。
- **`init.sh`**: 系统启动后执行的首个初始化脚本。

### 2.5 配置模块：`config` (`starry-config`)
管理不同硬件架构的常量与特定配置（例如 `riscv64`, `loongarch64` 等相关的地址空间、寄存器配置）。

---

## 3. 启动与执行流程 🚀

当系统上电后，内核是如何一步步启动并执行第一个用户进程的呢？以下是详细的启动流程：

```mermaid
sequenceDiagram
    participant Boot as Bootloader/OpenSBI
    participant ArceOS as ArceOS 底层初始化
    participant Main as starry::main (src/main.rs)
    participant Core as starry-core (进程/VFS)
    participant User as 用户态 (busybox)

    Boot->>ArceOS: 引导启动 (跳转到内核入口)
    Note over ArceOS: 初始化 HAL, MM, 调度器等基础模块
    ArceOS->>Main: 调用 rust_main / 切换到主任务
    
    activate Main
    Main->>Core: 创建 Init 进程 (PID 1)
    Main->>Core: 挂载虚拟文件系统 (vfs::mount_all)
    Main->>Core: 缓存常用 ELF 文件 (musl/glibc 等)
    Note over Main: 准备参数: ["/musl/busybox", "sh", "-c", init.sh]
    Main->>User: 进入用户态 (run_user_app)
    deactivate Main
    
    activate User
    User->>User: 解析并执行 init.sh
    Note over User: 系统进入正常的响应与执行循环
    User-->>Main: Init 脚本执行完毕/退出
    deactivate User
    
    Main->>ArceOS: 关机/退出
```

### 流程说明：
1. **引导阶段**：Bootloader 将控制权移交给 ArceOS 的架构相关入口，初始化硬件抽象层（HAL）、内存分配器等。
2. **内核主函数**：进入 `src/main.rs` 中的 `main()` 函数。
3. **环境准备**：
   - 初始化 `Init` 进程。
   - 挂载全局虚拟文件系统（VFS）。
   - 将常用的 `libc.so` 和 `busybox` 等二进制文件载入 ELF 缓存池，以加速后续启动。
4. **启动用户进程**：调用 `busybox sh` 运行内置的 `init.sh` 脚本，从而拉起用户空间的各项测试和程序。

---

## 4. 构建与运行系统 🛠️

项目使用 `Makefile` 进行自动化构建管理，主要的构建命令如下：

- **编译与运行**：
  - RISC-V 架构：`make rv` (会自动下载测例镜像并调用 QEMU 启动)
  - LoongArch 架构：`make la`
- **交叉编译配置**：使用 `cargo_config.toml` 作为本地依赖替换，并将 Rust 的 Toolchain 锁定在了特定的 Nightly 版本 (`nightly-2025-05-20`)。

---

*“保持模块化与简单性” —— 这是 Starry Mix 架构设计的核心理念，使它能够完美适应各类全国大学生操作系统比赛（oscomp）的测试需求。*
