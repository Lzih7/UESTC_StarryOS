# UESTC_Starry_OS

## 第 1 章 概述

UESTC_Starry_OS 是一个基于 ArceOS 和 Starry-next 的宏内核项目，以 ArceOS 的组件化能力为“底座”，在其之上构建面向 POSIX 语义的进程/线程、文件系统、信号与网络子系统，并通过大规模自动化测试（LTP 及多套基准/压测）来驱动功能完善与兼容性修复。项目主要目标是：在保持 ArceOS 组件化、可移植与易复用优势的同时，补齐宏内核在系统调用、资源隔离、文件系统语义与网络栈行为上的完整实现，最终在 `riscv64` 与 `loongarch64` 两条架构线上稳定运行。

本项目参考了往届操作系统大赛内核赛道的 starry-mix 作品，在此基础上进行了大量的改造和优化。

### 1.1 项目分层与代码组织

本仓库整体可视为“宏内核能力 + ArceOS 运行基座”的组合体，各目录承担的职责如下：

- `arceos/`：ArceOS 基座及其模块集合（HAL/驱动/调度/网络/内存等），为内核提供可移植运行时与通用能力。
- `core/`：`starry_core`，宏内核的核心抽象与资源模型（任务、VFS 适配、内存、futex 等）。
- `api/`：`starry_api`，面向 POSIX 行为的系统调用实现（fs/mm/task/signal/net/ipc/time 等）。
- `src/`：最终内核入口与启动流程（挂载 VFS、准备用户态环境、加载并运行测试入口脚本等）。

从运行形态上，UESTC_Starry_OS 更接近“运行在 ArceOS 组件框架上的宏内核实现”：ArceOS 负责跨架构的底层支撑与若干通用子系统，而 UESTC_Starry_OS 在其上实现面向用户态的 POSIX 语义与系统调用边界。

### 1.2 复用的 ArceOS 基础能力

我们复用 ArceOS 的大量基础模块，并在工程化与兼容性层面进行适配，主要包括：

- **axalloc**：内核堆/页分配器与统计。
- **axconfig**：统一的配置入口（平台地址空间、设备与内存布局等），支撑多架构的差异化配置。
- **axdriver**：块设备、网卡等驱动抽象。
- **axhal**：跨架构硬件抽象层（`riscv64`/`loongarch64` 等），提供时钟、中断、上下文切换等基础能力。
- **axlog**：日志输出与等级控制。
- **axmm**：页表管理与地址空间抽象。
- **axnet**：基于 smoltcp 的 TCP/IP 协议栈与网卡对接。
- **axruntime**：启动入口与运行时初始化。
- **axsync**：同步原语（自旋锁/互斥锁/读写锁等）。
- **axtask**：任务调度与等待/定时机制。

### 1.3 面向宏内核的新增与重构模块

为满足宏内核对“进程语义 + 完整系统调用面”的需求，我们在 ArceOS 之上新增或重构了若干关键模块：

- **axfs-ng**：重构后的 VFS/文件系统框架，核心目标是从“路径驱动”转向更接近 Linux 的 inode/目录项语义，并补齐挂载、Bind Mount、挂载传播、特殊文件与高级 I/O 能力。
- **axprocess**：进程、进程组与会话等 POSIX 进程模型，并与线程/调度/等待机制对接。
- **axsignal**：信号递送、队列、信号栈与跳板（sigreturn）等机制，保证复杂信号语义下的可靠性。
- **extern-trait**：以低开销方式扩展任务/进程附加数据，降低宏内核扩展对底层组件的侵入性。
- **scope-local**：以“作用域”为单位管理需要共享/隔离的资源（典型如 FD 表），用于精确实现 `clone` 等系统调用语义。

### 1.4 对 ArceOS 基座的关键改造

除在仓库中新增宏内核模块外，我们也在 `arceos/` 内对若干关键模块进行了针对性修订，以满足多架构运行、POSIX 兼容性与大规模测试稳定性需求。整体而言，我们对 ArceOS 的改造重点集中在“可运行性、可测性与语义一致性”三条主线：

- **任务调度与等待/定时机制（axtask）**：围绕运行队列、任务状态、等待队列与定时器行为进行补强与修复，保证 `epoll`、阻塞 I/O、超时等待等场景下的正确唤醒与调度；同时调整 crate 级配置以适配宏内核对调度与阻塞原语的使用方式（涉及 `modules/axtask/src/{lib,task,run_queue,wait_queue,timers}.rs` 与 `modules/axtask/Cargo.toml`）。
- **网络栈行为一致性（axnet + smoltcp 实现层）**：围绕 TCP/UDP 的收发、阻塞与超时处理进行修正，并补齐地址处理、监听队列与内部 glue 层的细节，使其更贴近 Linux socket 预期，从而支撑 `accept4`、批量消息收发与更复杂的网络测试（涉及 `modules/axnet/src/smoltcp_impl/{addr,listen_table,mod,tcp,udp}.rs`）。
- **内存管理后端与边界修复（axmm）**：完善动态分配映射与共享映射后端的资源释放、同步等细节，并修复地址空间管理与线性映射边界问题，为 `mmap`、共享内存等上层能力提供稳定基础（涉及 `modules/axmm/src/{aspace,backend/alloc,backend/shared,backend/linear}.rs`）。
- **文件高层读写语义与兼容性（axfs-ng）**：修复高层文件读写路径上的 POSIX 兼容问题，强化大规模 I/O 压力下的一致性，作为 `copy_file_range`、高级 I/O 以及测试用例运行的基础（涉及 `modules/axfs-ng/src/highlevel/file.rs`）。
- **POSIX API 补齐与资源接口（arceos_posix_api）**：补充/修正系统与资源相关接口，使上层系统调用实现能够在更清晰的抽象边界上对接 ArceOS 能力（涉及 `api/arceos_posix_api/src/imp/{sys,resources}.rs`）。
- **同步原语与依赖配置（axsync）**：为适配宏内核的并发与阻塞使用方式，调整同步模块的 feature/依赖组合，保证与任务调度、等待队列等机制协同工作（涉及 `modules/axsync/Cargo.toml`）。
- **LoongArch64 平台适配与构建配置（axhal/config/toolchain）**：同步工具链配置，完善 loongarch64 平台配置与时间相关实现，保证 `loongarch64-qemu-virt` 平台的启动稳定性与时钟行为正确性（涉及 `configs/platforms/loongarch64-qemu-virt.toml`、`modules/axhal/src/platform/loongarch64_qemu_virt/time.rs`、`modules/axhal/src/arch/loongarch64/mod.rs`、`rust-toolchain.toml`）。
- **构建入口与工程化脚本（arceos/Makefile）**：调整 ArceOS 内部构建编排与运行入口，使其与本项目的多架构构建、测试与启动流程更好地对齐（涉及 `arceos/Makefile`）。

---

## 第 2 章 内存管理

### 2.1 内存布局

UESTC_Starry_OS 的用户地址空间由 `starry_core::mm` 与 `axmm::AddrSpace` 共同管理。整体上，系统为每个进程维护独立的用户地址空间对象，而页表与虚拟内存区域（VMA）信息则封装在 `AddrSpace` 中。该地址空间的基址与大小由 `starry_config` 提供，因此同一套逻辑可以适配 `riscv64`、`loongarch64` 等不同平台。

从地址布局上看，用户态空间主要包含以下几类区域：
- **ELF 映射区**：装载主程序、动态链接器以及其它用户态映像。
- **用户堆**：以 `USER_HEAP_BASE` 为起点预留一整段可增长区间，`brk()` 仅移动逻辑上的 heap top，而不是每次重新创建 VMA。
- **用户栈**：位于高地址端，自高向低增长；内核在缺页异常中对栈增长进行专门处理。
- **信号跳板页**：将 `sigreturn` 跳板映射到固定用户地址，保证用户态信号处理函数可以安全返回内核。
- **内核映射区**：在共享页表架构下，内核高地址映射保留在地址空间中；在 `aarch64`/`loongarch64` 这类使用分离页表的架构上，则不需要将内核映射复制到用户页表。

用户进程初始化时，系统会创建空地址空间、按架构条件复制内核映射、映射信号跳板、装载 ELF、布置用户栈以及预留堆区。也就是说，本项目的“内存布局”并不是静态写死的一张图，而是通过 `load_user_app()` 这条装载路径按需构造出来的。

### 2.2 内存分配机制

内存分配的底座来自 ArceOS 的 `axalloc` 模块，其核心是一个两层分配器 `GlobalAllocator`：

```rust
pub struct GlobalAllocator {
    balloc: SpinNoIrq<DefaultByteAllocator>,
    palloc: SpinNoIrq<BitmapPageAllocator<PAGE_SIZE>>,
    stats: SpinNoIrq<UsageStats>,
}
```

其工作方式可以理解为：
- **页级分配 (`palloc`)**：使用位图页分配器管理 4 KiB 粒度的物理页，是用户页、页表页以及 DMA 等资源的底层来源。
- **字节级分配 (`balloc`)**：在页分配器之上再扩展出字节级分配器；根据 feature 选择 Slab、Buddy 或 TLSF 作为具体算法。
- **按需扩容**：当字节分配器空间不足时，会反向向页分配器申请更多页并挂回堆中，从而形成“页级供给字节级”的两层结构。
- **分类统计**：系统将内存消耗细分为 `RustHeap`、`UserMem`、`PageTable` 与 `Dma` 四类。这一设计在定位 OOM、泄漏和页表回收不及时等问题时非常关键。


在本项目中，用户页的申请最终会落到 `axmm::backend::alloc::alloc_frame()`，并以 `UsageKind::UserMem` 计入统计；页表相关分配则落入 `PageTable` 统计项。因此，第二章中的“内存分配”并不只服务于内核堆，也直接支撑了用户地址空间、COW 与共享页映射。

### 2.3 虚拟页表管理与后端映射

虚拟内存的核心抽象是 `axmm::AddrSpace`。它内部包含三个关键成员：
- `va_range`：当前地址空间可管理的虚拟地址范围；
- `areas: MemorySet<Backend>`：所有 VMA 的集合；
- `pt: PageTable`：真正交给硬件使用的页表。

`AddrSpace` 对外提供 `map_*`、`unmap`、`protect`、`populate_area`、`handle_page_fault`、`try_clone` 等接口，构成了整个用户地址空间管理的中心。系统当前实现了三种映射后端 `Backend`：

1. **线性映射 (Backend::Linear)**：将虚拟内存范围线性映射到特定物理内存范围，仅用于内核内部初始化，不对用户态暴露。
2. **动态分配映射 (Backend::Alloc)**：表示“逻辑上已经有 VMA，但物理页可以稍后再分配”的区域，是匿名映射、私有映射和用户栈/堆的重要基础。
3. **共享内存映射 (Backend::Shared)**：将一组物理页封装为 `SharedPages`，多个地址空间通过共享同一组物理页实现真实共享。

`AddrSpace` 的结构本身就能很好地说明这一层的职责边界：虚拟地址范围、VMA 集合和实际页表三者被统一收敛到同一个对象中。

```rust
pub struct AddrSpace {
    va_range: VirtAddrRange,
    areas: MemorySet<Backend>,
    pt: PageTable,
}

impl AddrSpace {
    pub fn new_empty(base: VirtAddr, size: usize) -> AxResult<Self> {
        Ok(Self {
            va_range: VirtAddrRange::from_start_size(base, size),
            areas: MemorySet::new(),
            pt: PageTable::try_new().map_err(|_| AxError::NoMemory)?,
        })
    }
}
```

其中几个实现细节值得特别说明：

#### 2.3.1 线性映射与固定映射

线性映射主要服务于内核侧的固定地址映射，例如信号跳板页。这里有一项关键修复：在“低虚拟地址映射到高物理地址”的场景中，线性映射的地址偏移不能直接使用普通减法，否则在 debug 构建下可能因为整数下溢而 panic，因此实现改为使用 `wrapping_sub` 计算偏移。

#### 2.3.2 Alloc 后端：按需分配、预填充与 COW

在`axmm`中，`Backend::Alloc` 通过 `populate` 参数区分两类模式：
- **`populate = false`**：只建立 VMA，真正访问时由缺页异常分配物理页，即典型的 demand paging。
- **`populate = true`**：建立映射时就把物理页全部分配出来，适合需要立即装载文件内容的场景。

`AddrSpace::populate_area()` 在用户内存访问前会主动遍历目标区间：
- 若页尚未映射且该区域允许按需分配，则触发后端的缺页处理逻辑；
- 若页已映射但当前访问需要写权限，则在启用 `cow` 特性时进一步走 COW 处理。

这意味着本项目中的缺页不仅发生在用户态真正执行访存指令时，也可能发生在系统调用内部为了安全访问用户指针而主动“预热”页面时。

#### 2.3.3 Shared 后端：共享页、共享内存与共享文件映射

`Backend::Shared` 的核心是 `SharedPages`，它保存一组已经分配好的物理页。所有映射到这组页的进程共享同一份底层物理内存，因此非常适合：
- `MAP_SHARED` 文件映射；
- SysV 共享内存 (`shmget` / `shmat`)；
- 用户态只读文本页复用等共享场景。

本项目后续在 `mmap` 与 `shm` 两条路径上都大量依赖了该后端。对于共享文件映射，系统不仅共享底层物理页，还额外维护“进程到映射元数据”的登记表，以支持 `munmap`、`msync` 和进程退出时的脏页回写。

#### 2.3.4 地址空间克隆

进程 `fork` 时，地址空间克隆通过 `AddrSpace::try_clone()` 完成。启用 `cow` 特性后，原地址空间与新地址空间会共享原物理页，并统一去掉写权限；后续一旦任意一方发生写缺页，再由 `handle_cow_fault()` 复制新页并恢复写权限。这样既降低了 `fork` 的瞬时内存开销，也减少了大量短命进程场景下的页复制成本。

### 2.4 用户地址的安全访问机制

用户指针访问是本项目内存管理中非常关键的一层。由于系统需要在内核态频繁读写用户传入的缓冲区、字符串和结构体，如果直接解引用裸指针，一旦用户给出非法地址，就可能把一次普通系统调用错误升级为内核崩溃。

为此，我们设计了 `UserPtr<T>` 与 `UserConstPtr<T>` 作为统一的用户地址封装，核心策略如下：

- **权限验证**：在访问前检查虚拟地址是否对齐，内存权限是否允许用户读写。
- **透明的页分配**：访问前预先将范围内未分配的按需分配页进行分配。
- **跨页扫描支持**：对空字符结尾字符串等不定长对象，按页推进检查访问权限，避免扫描过程中跨入未授权页面。
- **架构无关写入接口**：对于某些用户页表与内核页表隔离的架构，`write_bytes()` 会转而调用 `AddrSpace::write()`，而不是依赖“内核直接写用户虚拟地址”这一假设。

这里最关键的一点是：`check_region()` 不仅检查 VMA 权限，还会调用 `populate_area()` 预先确保目标区间已经有实际映射。这使得很多原本会在“真正解引用时爆炸”的问题，被提前转化为系统调用返回 `EFAULT`。

`UserPtr` 的关键不在于“包了一层裸指针”，而在于它把权限检查、按需补页和架构差异一并封装进了访问入口：

```rust
fn check_region(start: VirtAddr, layout: Layout, access_flags: MappingFlags) -> LinuxResult<()> {
    let current = current();
    let mut aspace = StarryTaskExt::of(&current).process_data().aspace.lock();

    let range =
        VirtAddrRange::try_from_start_size(start, layout.size()).ok_or(LinuxError::EFAULT)?;
    if !aspace.check_region_access(range, access_flags) {
        return Err(LinuxError::EFAULT);
    }

    let page_start = start.align_down_4k();
    let page_end = (start + layout.size()).align_up_4k();
    aspace.populate_area(page_start, page_end - page_start, access_flags)?;
    Ok(())
}

pub struct UserPtr<T>(*mut T);

pub fn write_bytes(self, data: &[u8]) -> LinuxResult<()> {
    check_region(self.address(), Layout::from_size_align(data.len(), 1).unwrap(), Self::ACCESS_FLAGS)?;
    let current = current();
    let aspace = StarryTaskExt::of(&current).process_data().aspace.lock();
    aspace.write(self.address(), PageSize::Size4K, data).map_err(|_| LinuxError::EFAULT)?;
    Ok(())
}
```

#### 2.4.1 `ACCESSING_USER_MEM` 与缺页容错

为了安全处理 `get_as_str()` 这类不定长读取，系统在 `starry_core::mm` 中引入了 percpu 变量 `ACCESSING_USER_MEM`。当内核进入受控的用户内存访问区间时，会通过 `access_user_memory()` 将该标志置为 `true`。

`src/mm.rs` 中的页错误处理逻辑会检查这一标志：
- 如果当前是内核态，但正在受控地访问用户内存，则允许把缺页继续交给用户地址空间处理；
- 如果既不是用户态缺页，也不处于受控用户访存上下文，并且 fault 地址落在用户空间外，则直接判定为非法，不再错误地把它当作普通用户页缺页处理。

这套机制把“内核访问用户地址”从一种危险操作，转化为了可控、可恢复、可返回错误码的普通系统调用路径。

这一设计在代码里的核心非常简洁：通过一个 percpu 标志把“现在正在受控访问用户内存”显式暴露给缺页异常处理器。

```rust
#[percpu::def_percpu]
static mut ACCESSING_USER_MEM: bool = false;

pub fn access_user_memory<R>(f: impl FnOnce() -> R) -> R {
    ACCESSING_USER_MEM.with_current(|v| {
        *v = true;
        let result = f();
        *v = false;
        result
    })
}

pub fn is_accessing_user_memory() -> bool {
    ACCESSING_USER_MEM.read_current()
}
```

与之对应，页错误处理器会根据 `is_user` 和 `is_accessing_user_memory()` 共同判断这次 fault 到底应不应该继续按用户页错误来处理：

```rust
if !is_user
    && !is_accessing_user_memory()
    && (vaddr < VirtAddr::from(starry_config::USER_SPACE_BASE)
        || vaddr >= VirtAddr::from(
            starry_config::USER_SPACE_BASE + starry_config::USER_SPACE_SIZE,
        ))
{
    return false;
}

if !handle_user_page_fault(ext, vaddr, access_flags) {
    send_signal_process(
        ext.thread.process(),
        SignalInfo::new(Signo::SIGSEGV, SI_KERNEL as _),
    )
    .expect("Failed to send SIGSEGV");
}
```

#### 2.4.2 栈增长与 SIGSEGV

当缺页地址落在用户栈保留区间内时，页错误处理会先检查 `RLIMIT_STACK`，只有未超过资源限制时才允许扩栈。若地址不合法或无法成功补页，则内核不会直接 panic，而是向进程发送 `SIGSEGV`，尽量复现 Linux 用户可见的故障语义。

### 2.5 `brk`、`mmap` 与高级内存语义

除了页表和用户指针封装，本项目还实现了较完整的 Linux 风格虚拟内存接口，这部分主要集中在 `api/src/imp/mm/{brk,mmap}.rs`。

#### 2.5.1 `brk` 与堆顶管理

当前 `sys_brk()` 的设计比较克制：它只在预留的用户堆区间内移动 heap top，而不为每次 `brk` 调整重新创建或销毁 VMA。这种做法的好处是实现简单、调整开销小，但也带来一个语义细节：**堆的“保留区间”可能大于“真实已经分配到的堆顶”**。后续 `msync` 的范围校验就专门处理了这个问题，避免把超过当前 heap top 的保留区误认为已经映射。

#### 2.5.2 `mmap` 的几种核心路径

`sys_mmap()` 会根据 `MAP_SHARED`、`MAP_PRIVATE`、`MAP_ANONYMOUS`、`MAP_LOCKED` 等标志走不同分支：
- **匿名私有映射**：一般走 `Alloc` 后端，支持按需分配。
- **文件私有映射**：通常也走 `Alloc`，但在建立映射时会根据文件内容进行预填充。
- **共享文件映射**：走 `Shared` 后端，并在内核中登记文件、偏移、页大小、是否可写等元数据。
- **SysV 共享内存**：通过 `shmat` 最终映射到 `SharedPages`，本质上复用了共享后端机制。

对于共享文件映射，系统还维护了 `SHARED_FILE_PAGE_CACHE`。其缓存键不只包含 `(device, inode)`，还额外加入了 `generation`（基于 `ctime`）以及 offset/length/page_size。这一设计是为了解决 tmpfs 等场景下“inode 被复用，旧缓存页被错误命中”的问题。

从实现上看，共享文件映射并不是简单按 `(device, inode)` 做缓存，而是把文件世代与页粒度信息也纳入键值：

```rust
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct SharedFileCacheKey {
    device: u64,
    inode: u64,
    generation: u64,
    offset: u64,
    length: usize,
    page_size: usize,
}

static SHARED_FILE_MAPPINGS: RwLock<BTreeMap<Pid, Vec<SharedFileMapping>>> =
    RwLock::new(BTreeMap::new());
static SHARED_FILE_PAGE_CACHE: RwLock<BTreeMap<SharedFileCacheKey, Weak<SharedPages>>> =
    RwLock::new(BTreeMap::new());
```

#### 2.5.3 `msync`、`madvise` 与 `mlock`

在 `mmap` 基础上，系统进一步实现了多种高级语义：
- **`msync`**：支持将共享映射的内容刷回文件，或在 `MS_INVALIDATE` 语义下重新从文件回填映射数据。
- **`madvise`**：支持 `MADV_DONTNEED`、`MADV_FREE`、`MADV_DONTDUMP`、`MADV_DODUMP`、`MADV_WIPEONFORK`、`MADV_KEEPONFORK` 等建议接口，并维护对应的进程内区间集合。
- **`mlock` / `munlock`**：记录被锁定的区间，为后续行为判断提供依据。

其中 `MADV_WIPEONFORK` 的实现非常具有项目特色：内核并不强制为该区域建立特殊后端，而是在 `fork` 后对子进程地址空间调用 `apply_wipe_on_fork_ranges()`，直接把指定区间清零，从而以较低复杂度复现 Linux 语义。

这一点在实现上也很直观：`WIPEONFORK` 最终落实为对子进程地址空间指定区间执行零填充，而不是单独引入新的映射后端类型。

```rust
pub(crate) fn apply_wipe_on_fork_ranges(
    aspace: &mut axmm::AddrSpace,
    ranges: &[(usize, usize)],
) -> LinuxResult<()> {
    for &(start, end) in ranges {
        if start >= end {
            continue;
        }
        let len = end - start;
        let zeros = vec![0u8; len];
        aspace
            .write(VirtAddr::from(start), PageSize::Size4K, &zeros)
            .map_err(|_| LinuxError::ENOMEM)?;
    }
    Ok(())
}
```

#### 2.5.4 `msync` 死锁与边界兼容修复

这一部分在实现过程中经过了多轮完善，主要包括：
- 修复 `msync` 持锁回填文件内容导致的卡死问题，避免在持有地址空间锁时执行可能阻塞的文件同步路径；
- 修复 `brk` 保留堆区与真实 heap top 不一致时，`msync` 范围判断错误的问题；
- 完善 `munmap`、进程退出与共享文件映射之间的同步关系，保证脏页回写与映射元数据拆分/删除顺序正确。

这些修改直接关系到 `lmbench`、LTP `mmap/msync` 相关用例能否稳定通过，因此它们不是边角修补，而是本项目内存子系统从“能跑”走向“语义稳定”的关键步骤。

### 2.6 内存稳定性、缓存回收与 OOM 防护

针对测试套件（如 LTP）中出现的高压 fork 炸弹和频繁的系统调用，我们进行了以下深度优化：
1. **tmpfs 与匿名页压力控制**：在高频 `fork`、大规模短命进程与海量临时文件场景下，系统引入了更积极的内存回收策略，避免匿名页与 tmpfs 内容叠加导致 OOM。
2. **ELF/text 页缓存优化**：在 `core/src/mm.rs` 中，我们为主程序与动态链接器引入了可开关的只读 text 页缓存。`fs_bind` 这类会反复拉起大量短命 glibc helper 的测试，能够直接复用只读代码页，显著降低 exec 冷启动与重复分配开销。
3. **缓存生命周期治理**：早期实现中，ELF 缓存和某些共享映射路径会出现内存无法及时释放的问题。后续改造加入了显式清理路径，使缓存不再“只增不减”。
4. **进程退出时主动回收用户区**：为避免进程退出后用户虚拟内存迟迟不释放，系统在退出路径中显式执行用户区 `unmap`，减少长时间测试下的累计内存占用。
5. **COW 与缺页处理修正**：启用 `axmm` 的 COW 特性后，`fork` 的成本显著下降；与此同时，页错误处理还额外修复了“内核写用户只读 COW 页”时的判定逻辑，防止误判为不可恢复错误。
6. **页表与映射释放修复**：我们修复了页表树释放、共享映射拆除和 TLB 刷新等若干边界问题，避免出现页已回收但旧翻译仍残留的隐患。

---

## 第 3 章 文件系统 (axfs-ng)

原有 ArceOS 的 `axfs` 更偏向“简单可用的组件化文件系统接口”，但在宏内核场景下存在几个明显不足：其一，路径解析与节点对象之间耦合较重，不利于表达挂载、Bind Mount、命名空间与符号链接穿透等复杂语义；其二，inode、目录项缓存、硬链接/重命名、特殊文件与高级 I/O 的抽象不够完整；其三，面向实际 POSIX 测试套件时，VFS 层还缺少足够细的系统调用行为兼容。

我们围绕 `axfs-ng`、`starry_core::vfs` 与 `starry_api::file/fs/io_mpx` 三层重新组织了文件系统子系统。

### 3.1 `axfs-ng` 的整体结构

`axfs-ng` 本身由两层组成：
- **底层文件系统后端层**：位于 `arceos/modules/axfs-ng/src/fs/`，负责 FAT、Ext4 等具体磁盘文件系统的 inode/目录/文件操作封装。
- **高层上下文与文件对象层**：位于 `arceos/modules/axfs-ng/src/highlevel/`，对外暴露 `FsContext`、`OpenOptions`、`File` 等更接近 `std::fs` 风格的接口。

在内核集成时，`FS_CONTEXT` 通过 `scope-local` 维护“当前进程可见的文件系统上下文”，其中记录根目录与当前工作目录。这样一来，路径解析不再依赖全局状态，而是天然适配 `chdir`、按 `dirfd` 解析相对路径、以及未来可能的命名空间扩展。

从系统分层上看：
- `axfs-ng` 负责“文件系统对象模型与路径解析”；
- `starry_core::vfs` 负责 `tmpfs`、`procfs`、`devfs`、bind 视图文件系统及挂载影子表；
- `starry_api::imp::fs` 负责把这些能力组织成 Linux 风格系统调用。

### 3.2 节点对象模型与路径解析

#### 3.2.1 Node Traits 与对象封装

`axfs-ng-vfs` 中最核心的抽象是三类 Traits：
- `NodeOps<M>`：所有节点共有的接口，如 inode、metadata、sync、所属文件系统等；
- `FileNodeOps<M>`：普通文件节点接口，如 `read_at`、`write_at`、`set_len`；
- `DirNodeOps<M>`：目录节点接口，如 `read_dir`、`lookup`、`create`、`link`、`unlink`、`rename`。

为了避免上层直接面对繁杂的 trait 对象，系统进一步把它们封装为：
- `FileNode`：文件节点包装器；
- `DirNode`：目录节点包装器；
- `DirEntry`：带有名字、父引用、节点类型等信息的目录项对象；
- `Location<M>`：在 `DirEntry` 之上再叠加“挂载上下文”的定位对象。

其中，`Location` 是整个设计中最关键的补充。因为在存在 mount/bind mount 的情况下，仅靠“目录项本身”已经无法唯一描述一个节点在当前文件系统视图中的位置；同一个底层节点可能被多个挂载点、多层 bind 视图、或不同路径上下文引用。`Location` 正是为了解决这个问题。

下面这段 `DirNodeOps` 与 `DirNode` 的定义，能够直接反映 `axfs-ng` 的对象模型：目录节点既暴露了查找、创建、链接、重命名等 Unix 风格操作，又把缓存和 mountpoint 状态收敛到同一个对象中。

```rust
pub trait DirNodeOps<M: RawMutex>: NodeOps<M> {
    fn read_dir(&self, offset: u64, sink: &mut dyn DirEntrySink) -> VfsResult<usize>;
    fn lookup(&self, name: &str) -> VfsResult<DirEntry<M>>;

    fn is_cacheable(&self) -> bool {
        true
    }

    fn create(
        &self,
        name: &str,
        node_type: NodeType,
        permission: NodePermission,
    ) -> VfsResult<DirEntry<M>>;
    fn link(&self, name: &str, node: &DirEntry<M>) -> VfsResult<DirEntry<M>>;
    fn unlink(&self, name: &str) -> VfsResult<()>;
    fn rename(&self, src_name: &str, dst_dir: &DirNode<M>, dst_name: &str) -> VfsResult<()>;
}

pub struct DirNode<M> {
    ops: Arc<dyn DirNodeOps<M>>,
    cache: Mutex<M, BTreeMap<String, DirEntry<M>>>,
    pub(crate) mountpoint: Mutex<M, Option<Arc<Mountpoint<M>>>>,
}
```

#### 3.2.2 `FsContext` 与路径解析流程

`FsContext` 维护 `root_dir` 与 `current_dir`，并提供：
- `resolve()`：常规路径解析，按需跟随符号链接；
- `resolve_no_follow()`：不跟随最终符号链接；
- `resolve_parent()`：得到父目录与目标名称，用于 `openat`/`mkdirat`/`unlinkat` 等系统调用；
- `resolve_nonexistent()`：要求父目录存在而目标尚不存在，用于创建路径。

路径解析过程中，系统会：
1. 先从 `current_dir` 或 `root_dir` 出发逐段解析；
2. 每遇到普通路径分量时调用 `lookup_no_follow()`；
3. 若命中符号链接，则在受控次数内继续解析，避免无限循环；
4. 若命中挂载点，则由 `Location` 自动切换到挂载根。

因此，路径解析已经从“字符串 -> 节点”的简单映射，提升为“字符串 -> 当前可见文件系统视图中的位置”的解析模型。

### 3.3 目录项缓存与动态目录

`DirNode` 内部维护一个 `Mutex<BTreeMap<String, DirEntry>>` 作为目录项缓存。其设计目标有两个：
- **性能**：避免同一路径下重复执行后端 `lookup`；
- **一致性**：尽量保证同一目录项在内存中只有一份 `DirEntry` 表示，从而简化父子关系和引用管理。

缓存命中路径由 `DirNode::lookup()` 统一处理：若目录允许缓存，则优先查缓存；未命中时调用后端 `lookup()` 并回填缓存。对于 `link`、`unlink`、`rename` 等修改操作，`DirNode` 也会同步刷新或遗忘缓存项。

不过，并不是所有目录都适合缓存。例如 `procfs` 中的 `/proc/[pid]`、`/proc/[pid]/task` 等目录，会随着进程和线程的消亡动态变化。对此，`DirNodeOps` 提供了 `is_cacheable()` 钩子：
- 对静态目录，返回 `true`，启用 dentry 缓存；
- 对动态目录，返回 `false`，每次都重新查找，避免缓存滞留或指向失效对象。

这也是本项目文件系统设计区别于“纯静态树型 VFS”的一个关键点：缓存不是全局强制策略，而是由具体文件系统根据语义自行声明。

这一点在代码里体现得非常直接：`DirNode` 自带 `cache` 字段，而 `DirNodeOps` 则通过 `is_cacheable()` 把“要不要缓存”交给具体文件系统决定。

```rust
pub struct DirNode<M> {
    ops: Arc<dyn DirNodeOps<M>>,
    cache: Mutex<M, BTreeMap<String, DirEntry<M>>>,
    pub(crate) mountpoint: Mutex<M, Option<Arc<Mountpoint<M>>>>,
}

fn is_cacheable(&self) -> bool {
    true
}
```

### 3.4 挂载、Bind Mount 与传播机制

#### 3.4.1 普通挂载

系统调用层的 `mount()` 主要由 `api/src/imp/fs/mount.rs` 实现。当前运行时路径主要服务于比赛与测试场景：
- 普通挂载默认以 `tmpfs` 为主要后端；
- 对 `vfat` 类型的挂载请求，为兼容某些测试用例也予以接受；
- 挂载后会在内核内部记录挂载根、选项、传播类型和 peer group 等信息。

这意味着：**从框架能力上，`axfs-ng` 支持 FAT/Ext4 等块文件系统；从本仓库当前运行时集成上，`mount()` 系统调用重点使用 tmpfs 与 bind 视图来满足测试场景。**

#### 3.4.2 Bind 视图文件系统

为了实现 bind mount，我们没有简单复制目录树，而是构造了一个 `BindFs`：
- 其根节点并不是新的真实目录，而是对 source `Location` 的包装；
- `BindDir` / `BindFile` 的所有元数据、读写和目录遍历操作都会转发到 source 侧；
- 因此 bind mount 能看到 source 目录树的实时变化，而不是某次挂载时刻的快照。

这一点尤其重要。比如 source 目录下后续又出现了新的子挂载，bind 视图必须能够“继续看到”这层变化，否则就不符合 Linux 语义。为此，`BindDir::lookup_source_child()` 显式使用 `lookup_no_follow()`，确保后续还能继续触发 VFS 的 mountpoint 解析逻辑。

`BindFs` 的核心并不是“复制”目录树，而是构造一个把操作继续转发给 source `Location` 的视图文件系统。下面这段定义很好地体现了这一点：

```rust
pub struct BindFs<M: RawMutex> {
    root: Mutex<M, Option<DirEntry<M>>>,
    source: Location<M>,
}

impl<M: RawMutex + Send + Sync + 'static> FilesystemOps<M> for BindFs<M> {
    fn name(&self) -> &str {
        "bind"
    }

    fn root_dir(&self) -> DirEntry<M> {
        self.root.lock().clone().unwrap()
    }

    fn stat(&self) -> VfsResult<StatFs> {
        self.source.filesystem().stat()
    }
}

fn lookup_source_child(&self, name: &str) -> VfsResult<Location<M>> {
    self.source.lookup_no_follow(name)
}
```

#### 3.4.3 挂载传播与 `/proc/mounts`

在支持 bind 之后，系统进一步实现了 `shared`、`slave`、`private`、`unbindable` 等传播类型。`starry_core::vfs` 中维护了一套面向当前进程视图的挂载影子表 `ProcMountTable`，记录：
- source / target / fs_type / options；
- 传播类型；
- peer group；
- 对应的 mount root；
- `/proc/mounts` 的缓存快照。

这样做的原因是：真实 VFS 挂载树本身不足以直接回答“当前进程视图下某个挂载的传播关系、对等组和历史叠挂顺序”。因此我们额外维护了一份影子记录表，用于：
- `mount --bind` / `mount --move` 的子树重放；
- shared peer 的同步卸载；
- `remount` 与传播属性更新；
- `/proc/mounts` 的一致性输出。

这一机制是第三章中最具“宏内核工程化”特征的部分之一：我们不仅做了底层挂载，还做了 Linux 语义所需的管理平面。

### 3.5 支持的文件系统类型与内核侧伪文件系统

#### 3.5.1 FAT 与 Ext4

`axfs-ng` 框架支持多种块设备文件系统后端：

1. **vfat (fat16/fat32)**  
   基于 `rust-fatfs`，外层再包一层 `FsRef` 与互斥锁，解决原库并发访问能力不足的问题。目录与文件节点分别由 `fat/dir.rs`、`fat/file.rs` 封装为统一 VFS 对象。

2. **Ext4**  
   基于 `lwext4_rust` 封装，对 inode、目录和 metadata 做了统一适配，尽量消除底层 C 库全局状态在上层接口中的影响。配合 `Ext4Filesystem`、`inode.rs` 与 `util.rs`，上层可以像使用其它后端一样操作 Ext4。

#### 3.5.2 tmpfs (`MemoryFs`)

内核运行时最常用的文件系统后端是 `MemoryFs`，它不仅承担普通 tmpfs 的角色，也承担大量测试环境下的挂载与临时文件职责。其实现特点包括：
- 使用 `Slab<Arc<Inode>>` 管理 inode；
- 根目录、普通文件、目录都用统一 inode 结构组织；
- inode 生命周期通过引用计数与链接计数共同控制，接近 Unix 语义；
- 使用单调时钟初始化并更新时间戳；
- 支持两种文件内容表示：
  - `DenseFile`：连续字节数组，适合普通小文件；
  - `SparseFile`：按 4 KiB chunk 存储到 `BTreeMap`，支持文件空洞和稀疏扩展。

这使得 tmpfs 不再只是“一个内存里的 Vec<u8> 文件系统”，而是可以支撑 `ftruncate`、空洞文件、偏移写入以及较大文件压力测试的完整内存文件系统。

下面这段代码能看出 `MemoryFs` 不只是“内存里放文件”，它还显式维护了可回收实例表，并提供全局回收入口；同时 `SparseFile` 用 `BTreeMap` 按 chunk 保存真实写入的数据：

```rust
pub struct MemoryFs {
    inodes: Mutex<Slab<Arc<Inode>>>,
    root: Mutex<Option<DirEntry<RawMutex>>>,
}

static RECLAIMABLE_FS: Mutex<Vec<Weak<MemoryFs>>> = Mutex::new(Vec::new());

pub fn reclaim_all_tmpfs() {
    let mut guard = RECLAIMABLE_FS.lock();
    guard.retain(|w| w.strong_count() > 0);
    for weak in guard.iter() {
        if let Some(fs) = weak.upgrade() {
            fs.truncate_all_files();
        }
    }
}

#[derive(Default)]
struct SparseFile {
    chunks: BTreeMap<u64, [u8; SPARSE_CHUNK_SIZE as usize]>,
    length: u64,
}
```

#### 3.5.3 procfs 与 devfs

`procfs` 与 `devfs` 主要由 `starry_core::vfs` 中的 `SimpleFs` 框架搭建：
- `SimpleFs` 提供简单 inode 分配和静态树组装能力；
- `procfs` 通过动态目录和可读写伪文件暴露 `/proc/[pid]`、`/proc/mounts`、`/proc/sysvipc/shm`、`/proc/sys/*` 等节点；
- `devfs` 通过 `DeviceOps` 抽象字符设备与伪设备行为，如 `/dev/zero`。

其中 `/proc` 中大量目录显式声明 `is_cacheable() = false`，这是因为它们的内容依赖实时进程状态，不能被 dentry 长时间缓存。

### 3.6 特殊文件、管道与测试导向的稳定性改造

#### 3.6.1 特殊文件节点

项目对 `/dev/zero`、`/proc` 只读节点、可写控制节点等都做了专门适配。特别是 `/dev/zero` 的 `write_at` 返回值曾影响 `splice` 语义判断，后续修复后它会像 Linux 一样返回“看似写入成功的字节数”，避免测试错误地把它视作短写或失败。

#### 3.6.2 Pipe 的对象模型

管道由 `api/src/file/pipe.rs` 中的 `Pipe` 类型实现，其核心是：
- 一个共享的环形缓冲区 `PipeRingBuffer`；
- 两端共享的容量上限；
- 等待队列 `WaitQueue`；
- 每端独立的读/写属性与非阻塞标志。

这套实现补齐了许多 Linux 语义细节：
- 读端在空缓冲区上阻塞，写端在满缓冲区上阻塞；
- 非阻塞模式下返回 `EAGAIN`；
- 对不超过 `PIPE_BUF` 的写入尽量保证原子性；
- 写入无读端的 pipe 时发送 `SIGPIPE` 并返回 `EPIPE`；
- 支持 `F_SETPIPE_SZ` / `F_GETPIPE_SZ`、`FIONREAD` / `TIOCINQ` 等 ioctl/fcntl 能力。

在后续迭代中，我们还把环形缓冲区容量调整为 64 KiB，并明确要求不小于 `PIPE_MAX`，以避免 pipe-to-pipe `splice` 时出现拼接死锁。这是一个非常典型的“为了通过真实压力用例而修正抽象”的案例。

`Pipe` 的定义本身也很能说明问题：读端和写端共享同一份 ring buffer、容量和等待队列，而端点差异只体现在 `readable` 与非阻塞属性上。

```rust
pub struct Pipe {
    readable: bool,
    nonblocking: AtomicBool,
    buffer: Arc<Mutex<PipeRingBuffer>>,
    capacity: Arc<AtomicUsize>,
    wait_queue: Arc<WaitQueue>,
}

pub fn new() -> (Pipe, Pipe) {
    let buffer = Arc::new(Mutex::new(PipeRingBuffer::new()));
    let capacity = Arc::new(AtomicUsize::new(RING_BUFFER_SIZE));
    let wait_queue = Arc::new(WaitQueue::new());
    ...
}
```

### 3.7 文件系统系统调用与高级 I/O

#### 3.7.1 打开、权限与描述符管理

`open/openat` 通过 `flags_to_options()` 把 Linux 标志位转换为 `axfs-ng::OpenOptions`，并在打开前补做：
- `O_NOFOLLOW`、`O_DIRECTORY`、`O_CREAT`、`O_EXCL` 等语义检查；
- 按属主/属组/other 权限位进行访问控制；
- `umask`、SGID 目录继承组、`O_NOATIME` 权限限制等兼容行为；
- `O_PATH`、`FD_CLOEXEC`、`F_DUPFD_CLOEXEC` 等描述符语义。

这使得 VFS 层不再只是“能打开文件”，而是能够在打开阶段就尽量复现 Linux 的权限与标志语义。

#### 3.7.2 安全读写与多架构兼容

`read`、`readv`、`pread64` 等路径在本项目中做了一个重要调整：不再默认把用户缓冲区当作可以直接写入的普通内存，而是优先读到内核临时缓冲，再统一拷贝回用户态。这样做主要是为了适配 `loongarch64`、`aarch64` 等“内核不能直接按同一种方式访问用户虚拟地址”的架构。

因此，文件系统 I/O 与第二章中的用户内存访问机制是紧密耦合的：VFS 读写语义的正确性，依赖 `UserPtr`、临时缓冲和地址空间写回路径共同完成。

#### 3.7.3 `copy_file_range`、`sendfile` 与 `splice`

高级零拷贝/近零拷贝 I/O 方面，我们实现了：
- `sendfile`
- `copy_file_range`
- `splice`

这些接口的实现并没有简单转调普通 `read + write`，而是补上了大量 Linux 语义边界：
- `copy_file_range` 明确拒绝跨文件系统复制，返回 `EXDEV`；
- 检查同 inode 且区间重叠的非法复制；
- 在写入前预扩展文件长度，避免某些后端扩容路径造成不一致；
- `splice` 对 O_APPEND 文件、非法源/目标端、pipe 方向错误、空 pipe + 非法目标端等情况都做了专门判定；
- 针对不同架构和测试表现，对 pipe -> file 写入路径做了有针对性的实现选择。

这些逻辑说明，本项目文件系统层已经从“实现基础 VFS 接口”进一步延伸到了“实现复杂数据通道系统调用”的层次。

#### 3.7.4 `epoll` 与 I/O 多路复用

`epoll` 由 `api/src/imp/io_mpx/epoll.rs` 实现。当前实现采用一个 `BTreeMap<fd, epoll_event>` 维护关注集合，并通过轮询各 `FileLike` 对象的 `poll()` 返回值来判断可读/可写状态。

虽然这是一个相对直接的实现，但它已经完整支持：
- `epoll_create1`
- `epoll_ctl`
- `epoll_wait`
- `epoll_pwait`
- `epoll_pwait2`
- `EPOLL_CLOEXEC`

并把 `Pipe`、`Socket`、`UnixSocket`、标准输入输出等统一纳入事件模型。对于当前项目而言，这样的实现已经足以支撑 LTP 和常见应用场景中的事件驱动 I/O。

`epoll` 的实现也比较直观：用一个 `BTreeMap<fd, epoll_event>` 维护关注集合，再统一轮询 `FileLike::poll()` 的返回值拼装就绪事件。

```rust
pub struct EpollInstance {
    events: Mutex<BTreeMap<c_int, epoll_event>>,
}

impl EpollInstance {
    fn control(
        &self,
        epfd: c_int,
        op: c_int,
        fd: c_int,
        event: Option<&epoll_event>,
    ) -> LinuxResult<isize> {
        match op as u32 {
            EPOLL_CTL_ADD => { ... }
            EPOLL_CTL_MOD => { ... }
            EPOLL_CTL_DEL => { ... }
            _ => Err(LinuxError::EINVAL),
        }
    }

    fn poll_all(&self, events: &mut [epoll_event]) -> LinuxResult<usize> {
        for (fd, watched) in self.events.lock().iter() {
            match get_file_like(*fd)?.poll() {
                Ok(PollState { readable, writable }) => { ... }
                Err(_) => { ... }
            }
        }
        ...
    }
}
```

### 3.8 核心增强：从“能操作文件”到“能承载复杂 Linux 语义”

第三章体现出的核心增强，并不只是“又多支持了几个系统调用”，而是文件系统子系统整体能力发生了质变：
- `axfs-ng` 从简单路径接口演进为以 `Location`、`DirEntry`、`DirNode` 为核心的完整对象模型；
- 挂载从基本 mount 扩展到 bind mount、move mount、传播组与 `/proc/mounts` 管理平面；
- tmpfs 从普通内存文件系统扩展到支持稀疏文件、回收机制和时间戳管理；
- 特殊文件、pipe、`splice`、`copy_file_range`、`epoll` 等高级 I/O 能力逐步补齐；
- 大量行为细节通过 LTP、`fs_bind`、`splice*`、`copy_file_range*` 等测试用例反复打磨后趋于稳定。

因此，UESTC_Starry_OS 的文件系统部分已经不是一个“为了把文件读出来”而存在的子模块，而是一个足以承载挂载视图、伪文件系统、动态目录、共享 I/O 与复杂系统调用语义的完整 Linux 风格 VFS 子系统。

---

## 第 4 章 进程管理

### 4.1 任务调度与扩展

UESTC_Starry_OS 的进程管理建立在 ArceOS 的任务调度器之上，但并没有直接停留在“若干任务切换”的层面，而是进一步引入了 Linux 风格的进程、线程、进程组、会话、资源作用域和退出回收语义。整体上，这一章涉及三个层次：
- `axtask`：负责底层调度、运行队列、CPU 亲和性与上下文切换；
- `axprocess`：负责 Session / ProcessGroup / Process / Thread 这棵逻辑树；
- `starry_core::task` 与 `starry_api::imp::task`：负责把内存、信号、文件、futex、资源限制等具体内核状态绑定到进程/线程对象，并实现 `clone`、`execve`、`waitpid`、`setsid`、`setpgid` 等系统调用。

### 4.2 调度基座：从 ArceOS 任务到宏内核线程

ArceOS 的 `axtask` 提供有栈上下文切换和多调度器支持。当前配置下，调度器类型在编译期确定，可选 FIFO、RR 和 CFS：

```rust
cfg_if::cfg_if! {
    if #[cfg(feature = "sched_rr")] {
        const MAX_TIME_SLICE: usize = 5;
        pub(crate) type AxTask = scheduler::RRTask<TaskInner, MAX_TIME_SLICE>;
        pub(crate) type Scheduler = scheduler::RRScheduler<TaskInner, MAX_TIME_SLICE>;
    } else if #[cfg(feature = "sched_cfs")] {
        pub(crate) type AxTask = scheduler::CFSTask<TaskInner>;
        pub(crate) type Scheduler = scheduler::CFScheduler<TaskInner>;
    } else {
        pub(crate) type AxTask = scheduler::FifoTask<TaskInner>;
        pub(crate) type Scheduler = scheduler::FifoScheduler<TaskInner>;
    }
}
```

运行时上，每个 CPU 都维护自己的 `AxRunQueue`，内部持有一个 `scheduler: SpinRaw<Scheduler>`。这意味着：
- **调度器对象是每 CPU 的**，便于 SMP 场景下按 run queue 管理任务；
- **任务的 Ready / Running / Blocked / Exited 状态由调度器与等待队列共同维护**；
- **抢占、亲和性迁移和唤醒逻辑都统一汇聚到 run queue 上**。

```rust
pub(crate) struct AxRunQueue {
    cpu_id: usize,
    scheduler: SpinRaw<Scheduler>,
}

pub(crate) struct CurrentRunQueueRef<'a, G: BaseGuard> {
    inner: &'a mut AxRunQueue,
    current_task: CurrentTask,
    state: G::State,
    _phantom: core::marker::PhantomData<G>,
}
```

在此基础上，项目又补充了与 Linux 用户态更相关的调度接口：
- `sched_yield`
- `sched_getaffinity` / `sched_setaffinity`
- `sched_getscheduler` / `sched_setscheduler`
- `sched_getparam`
- `sched_getattr` / `sched_setattr`

其中 `sched_getattr` / `sched_setattr` 是为满足 `cyclictest` 等场景需求而补齐的接口。当前实现仍偏“最小兼容桩”，但它确保用户态不会因为系统调用缺失直接失败，而能读取到 `SCHED_OTHER` / `priority=0` 这一默认调度视图。

### 4.3 `TaskExt`：把宏内核状态挂接到调度器任务

ArceOS 原始任务对象 `TaskInner` 主要面向调度和上下文切换，并不了解“这个任务属于哪个进程、它的地址空间是什么、它的文件描述符表和信号处理器在哪里”。为了解决这个问题，我们没有引入传统 `dyn Trait + Box` 风格的扩展对象，而是设计了 `extern-trait` 机制，在几乎零额外开销的前提下为每个任务注入扩展数据。

```rust
#[cfg(feature = "task-ext")]
#[extern_trait::extern_trait(pub TaskExtProxy)]
pub unsafe trait TaskExt {
    fn on_enter(&self) {}
    fn on_leave(&self) {}
}
```

在本项目中，这个扩展实现就是 `StarryTaskExt`：

```rust
pub struct StarryTaskExt {
    pub thread: Arc<Thread>,
}

#[extern_trait]
unsafe impl TaskExt for StarryTaskExt {
    fn on_enter(&self) {
        let scope = self.process_data().scope.read();
        unsafe { ActiveScope::set(&scope) };
        core::mem::forget(scope);
    }

    fn on_leave(&self) {
        ActiveScope::set_global();
        unsafe { self.process_data().scope.force_read_decrement() };
    }
}
```

这段实现非常关键，它说明了两个事实：
- **任务切入时，不只是切寄存器和栈，还会切换当前激活的资源作用域**；
- **任务切出时，会恢复全局 scope，避免把前一个进程的资源视图泄露给下一个任务**。

因此，`StarryTaskExt` 实际上是“调度器任务”和“宏内核线程/进程语义”之间的桥梁。

### 4.4 进程层次结构：Session / Group / Process / Thread

`axprocess` 提供了一棵很清晰的层次结构：
- **Session**：一组进程组的集合，对应作业控制中的会话层；
- **ProcessGroup**：一组进程的集合，对应前台/后台作业分组；
- **Process**：拥有父子关系、线程组和进程级数据；
- **Thread**：实际执行流，对应一个可调度实体。

几个基础对象的内部组织如下：

```rust
pub struct Session {
    sid: Pid,
    pub(crate) process_groups: SpinNoIrq<WeakMap<Pid, Weak<ProcessGroup>>>,
}

pub struct ProcessGroup {
    pgid: Pid,
    pub(crate) session: Arc<Session>,
    pub(crate) processes: SpinNoIrq<WeakMap<Pid, Weak<Process>>>,
}

pub struct Process {
    pid: Pid,
    is_zombie: AtomicBool,
    pub(crate) tg: SpinNoIrq<ThreadGroup>,
    data: Box<dyn Any + Send + Sync>,
    children: SpinNoIrq<StrongMap<Pid, Arc<Process>>>,
    parent: SpinNoIrq<Weak<Process>>,
    group: SpinNoIrq<Arc<ProcessGroup>>,
}

pub struct Thread {
    tid: Pid,
    process: Arc<Process>,
    data: Box<dyn Any + Send + Sync>,
}
```

这套结构和传统 Unix 模型基本一致，但有一个很重要的工程化差异：**线程、进程、进程组、会话本体只负责保存层次关系与泛型数据槽，而真正的内核状态附着在 `ThreadData` / `ProcessData` 上。**

### 4.5 `ThreadData` 与 `ProcessData`：真正的进程管理状态

在 `starry_core::task` 中，我们为 `Thread` 和 `Process` 补充了丰富的扩展数据，形成真正可运行的 Linux 风格任务对象。

`ThreadData` 负责线程级状态，例如：
- `clear_child_tid`
- `robust_list_head`
- 线程级信号管理器
- 时间统计器
- futex bitset
- `oom_score_adj`

`ProcessData` 则负责进程级状态，例如：
- 地址空间 `aspace`
- 资源作用域 `scope`
- 用户堆顶 / 堆底
- `rlimit`
- `child_exit_wq` 与 `stop_wq`
- 进程级信号管理器
- futex 表
- `umask`
- uid/gid/euid/egid/suid/sgid
- `mlock_ranges`
- `MADV_DONTDUMP` / `MADV_DODUMP` / `MADV_WIPEONFORK` 区间

下面这段代码基本概括了 UESTC_Starry_OS 对“进程对象”的理解：

```rust
pub struct ProcessData {
    pub exe_path: RwLock<String>,
    pub aspace: Arc<Mutex<AddrSpace>>,
    pub scope: RwLock<Scope>,
    heap_bottom: AtomicUsize,
    heap_top: AtomicUsize,
    pub rlim: RwLock<Rlimits>,
    pub child_exit_wq: WaitQueue,
    pub stop_wq: WaitQueue,
    pub exit_signal: Option<Signo>,
    pub signal: Arc<ProcessSignalManager<RawMutex, WaitQueueWrapper>>,
    stopped_signal: AtomicU32,
    stop_report_pending: AtomicBool,
    futex_table: FutexTable,
    pub umask: AtomicU32,
    pub uid: AtomicU32,
    pub euid: AtomicU32,
    pub suid: AtomicU32,
    pub gid: AtomicU32,
    pub egid: AtomicU32,
    pub sgid: AtomicU32,
    pub supplementary_gids: RwLock<Vec<u32>>,
    pub mlock_ranges: RwLock<Vec<(usize, usize)>>,
    pub wipe_on_fork_ranges: RwLock<Vec<(usize, usize)>>,
}
```

和第二章、第三章联系起来看可以发现，`ProcessData` 实际上就是多个子系统的交汇点：内存管理、信号系统、文件表、futex、权限模型和 core dump 语义都在这里汇合。

### 4.6 自动回收：倒置树与 `WeakMap`

进程树管理里最麻烦的问题之一，是“谁来负责最终清理父子关系”。如果让每一层都维护强引用，很容易形成引用环；如果每次退出都全表扫描，又会让 `waitpid`、`exit_group` 之类的路径越来越复杂。

本项目的做法是：
- **父对象对真正拥有生命周期的子对象持强引用**，例如 `Process.children`；
- **跨层索引表统一使用 `WeakMap`**，例如线程表、进程表、进程组表、会话表；
- **进程组和会话内部对子成员也只保留弱引用**，从而让对象在最后一个强引用消失后自动回收。

全局索引表在 `core/src/task.rs` 中定义为：

```rust
static THREAD_TABLE: RwLock<WeakMap<Pid, Weak<Thread>>> = RwLock::new(WeakMap::new());
static PROCESS_TABLE: RwLock<WeakMap<Pid, Weak<Process>>> = RwLock::new(WeakMap::new());
static PROCESS_GROUP_TABLE: RwLock<WeakMap<Pid, Weak<ProcessGroup>>> = RwLock::new(WeakMap::new());
static SESSION_TABLE: RwLock<WeakMap<Pid, Weak<Session>>> = RwLock::new(WeakMap::new());
```

`WeakMap` 本身支持懒惰清理：

```rust
const OPS_THRESHOLD: usize = 1000;

fn try_bump(&mut self) {
    self.ops.bump();
    if self.ops.reach_threshold() {
        self.cleanup();
    }
}

fn cleanup(&mut self) {
    self.ops.reset();
    self.inner.retain(|_, v| !v.is_expired());
}
```

这种设计的好处是：
- 不需要在每次线程/进程退出时手动深入多层结构逐一摘链；
- `get_process()`、`get_thread()`、`get_process_group()` 这类查询天然只会返回仍存活的对象；
- 进程组、会话和线程组的生命周期可以顺着引用关系自然结束。

因此，第四章中的“自动回收”并不是某个单独的 GC 线程完成的，而是对象所有权设计和 `WeakMap` 清理策略共同完成的。

### 4.7 资源作用域：`scope-local` 与 `CLONE_FILES`

传统 `thread_local!` 适合表达“线程独有状态”，但对 Linux 进程模型来说并不够，因为很多资源既可能被线程共享，也可能在 `fork/clone` 时按标志选择复制。为此，我们设计了 `scope-local`。

`Scope` 本质上是一个按注册项索引的资源容器，而 `ActiveScope` 则通过 percpu 指针决定当前任务访问的是哪个 scope：

```rust
pub struct Scope {
    ptr: NonNull<ItemBox>,
}

#[percpu::def_percpu]
pub(crate) static ACTIVE_SCOPE_PTR: usize = 0;

pub struct ActiveScope;

impl ActiveScope {
    pub unsafe fn set(scope: &Scope) {
        ACTIVE_SCOPE_PTR.write_current(scope.ptr.addr().into());
    }

    pub fn set_global() {
        ACTIVE_SCOPE_PTR.write_current(0);
    }
}
```

实际使用时，我们把进程级文件资源注册成 scope-local 项：

```rust
scope_local::scope_local! {
    pub static FD_TABLE: Arc<RwLock<FlattenObjects<Arc<dyn FileLike>, AX_FILE_LIMIT>>> =
        Arc::new(RwLock::new(...));

    pub static FD_CLOEXEC_TABLE: Arc<RwLock<BTreeSet<c_int>>> =
        Arc::new(RwLock::new(BTreeSet::new()));
}
```

这直接决定了 `clone` 时资源继承的实现方式：
- 若带 `CLONE_FILES`，子进程/线程共享父进程的 `FD_TABLE` 与 `FD_CLOEXEC_TABLE`；
- 否则执行深拷贝，得到独立文件表；
- `FS_CONTEXT` 也按同样逻辑决定共享还是复制。

对应代码如下：

```rust
let mut scope = process_data.scope.write();
if flags.contains(CloneFlags::FILES) {
    FD_TABLE.scope_mut(&mut scope).clone_from(&FD_TABLE);
    FD_CLOEXEC_TABLE.scope_mut(&mut scope).clone_from(&FD_CLOEXEC_TABLE);
} else {
    FD_TABLE.scope_mut(&mut scope).write().clone_from(&FD_TABLE.read());
    FD_CLOEXEC_TABLE
        .scope_mut(&mut scope)
        .write()
        .clone_from(&FD_CLOEXEC_TABLE.read());
}
```

因此，`scope-local` 并不是单纯为了“保存一份文件表”，而是为了把 Linux 的共享/复制资源语义抽象成统一、可组合的作用域操作。

### 4.8 进程创建：`clone` / `fork` 的真实语义

`sys_clone()` 是整个进程管理子系统最复杂的入口之一，因为它需要同时协调：
- 地址空间是否共享；
- 文件表 / 文件系统上下文是否共享；
- 线程组还是新进程；
- TLS / `set_tid_address` / `clear_child_tid`；
- `vfork` 语义；
- `MADV_WIPEONFORK`、共享文件映射、SysV SHM 等跨子系统状态继承。

代码入口处就可以看到，系统并不只是“复制一个 task”，而是先按 Linux 规则解释一整组 `CloneFlags`：

```rust
bitflags! {
    struct CloneFlags: u32 {
        const VM = CLONE_VM;
        const FS = CLONE_FS;
        const FILES = CLONE_FILES;
        const SIGHAND = CLONE_SIGHAND;
        const VFORK = CLONE_VFORK;
        const PARENT = CLONE_PARENT;
        const THREAD = CLONE_THREAD;
        const SETTLS = CLONE_SETTLS;
        const PARENT_SETTID = CLONE_PARENT_SETTID;
        const CHILD_CLEARTID = CLONE_CHILD_CLEARTID;
        const CHILD_SETTID = CLONE_CHILD_SETTID;
        const NEWNS = CLONE_NEWNS;
        ...
    }
}
```

实现中的几个关键点包括：
- **线程创建**：若带 `CLONE_THREAD`，新实体加入现有 `Process` 的线程组，共享进程级状态；
- **地址空间继承**：`CLONE_VM` 时直接共享地址空间；否则调用 `AddrSpace::try_clone()` 复制；
- **`vfork` 兼容**：对子进程仍构造独立地址空间副本，避免后续 `execve()` 覆盖父进程仍需访问的用户栈；
- **`MADV_WIPEONFORK`**：复制完地址空间后对子进程指定区间执行清零；
- **共享文件映射 / SysV SHM**：在 `fork()` 后额外复制映射元数据与共享内存 attach 信息；
- **tmpfs 主动回收**：高频 `fork` 时定期调用 `reclaim_all_tmpfs()`，避免 fork 风暴 OOM。

下面这段代码很好地体现了“资源复制/共享 + 附加修正”的整体流程：

```rust
if !flags.contains(CloneFlags::VM) {
    let wipe_on_fork_ranges = process_data.wipe_on_fork_ranges.read().clone();
    apply_wipe_on_fork_ranges(&mut process_data.aspace.lock(), &wipe_on_fork_ranges)?;
}

if !flags.contains(CloneFlags::THREAD) {
    inherit_proc_shm(ext.thread.process().pid(), process.pid());
    clone_process_file_mappings(ext.thread.process().pid(), process.pid());
}

if flags.contains(CloneFlags::CHILD_CLEARTID) {
    thread_data.set_clear_child_tid(child_tid);
}
```

从实现能力上看，第四章中与 `clone` 相关的机制已经从“最基础的 fork/clone 能跑”扩展到了与 `mlock`、`madvise`、共享文件映射、SysV SHM、命名空间权限检查等多种内核语义协同的层次。

### 4.9 作业控制与进程层次调整

有了 `Session` 和 `ProcessGroup` 之后，系统进一步实现了 `getsid`、`setsid`、`getpgid`、`setpgid`，补齐了 Unix 作业控制的基本骨架。

对应实现非常直接：

```rust
pub fn sys_setsid() -> LinuxResult<isize> {
    let process = StarryTaskExt::of(&current()).thread.process();
    if get_process_group(process.pid()).is_ok() {
        return Err(LinuxError::EPERM);
    }

    if let Some((session, _)) = process.create_session() {
        Ok(session.sid() as _)
    } else {
        Ok(process.pid() as _)
    }
}

pub fn sys_setpgid(pid: Pid, pgid: Pid) -> LinuxResult<isize> {
    let process = if pid == 0 {
        StarryTaskExt::of(&current()).thread.process()
    } else {
        &get_process(pid)?
    };

    if pgid == 0 {
        process.create_group();
    } else if !process.move_to_group(&get_process_group(pgid)?) {
        return Err(LinuxError::EPERM);
    }
    Ok(0)
}
```

这里依赖 `axprocess` 自身的 `create_session()`、`create_group()` 和 `move_to_group()` 完成结构变换，而不需要系统调用层直接篡改底层树结构。这种分层设计让作业控制语义保持相对清晰。

### 4.10 `execve`、退出与 `waitpid`

进程管理除了“创建”，另一个重点是“替换镜像、退出、回收”。这三部分在本项目里已经形成相对完整的生命周期闭环。

#### 4.10.1 `execve`

`execve()` 的核心策略是：
- 先解析路径和参数，检查执行权限；
- 新建一个地址空间并完整装载新程序；
- **只有全部成功后才原子替换旧地址空间**；
- 根据 `FD_CLOEXEC` 关闭应在新程序中消失的 fd；
- 更新线程入口寄存器与进程可执行文件路径。

这能避免“加载失败但旧进程镜像已被破坏”的问题。相应代码如下：

```rust
let mut new_aspace = new_user_aspace_empty()?;
copy_from_kernel(&mut new_aspace)?;
map_trampoline(&mut new_aspace)?;
let (entry_point, user_stack_base) =
    load_user_app(&mut new_aspace, Some(&path), &args, &envs)?;

let new_root = new_aspace.page_table_root();
let mut aspace = ext.process_data().aspace.lock();
unsafe { curr.set_page_table_root(new_root) };
...
*aspace = new_aspace;
```

#### 4.10.2 退出路径

`do_exit()` 不只是设置一个 exit code 就结束，它还会依次处理：
- `clear_child_tid` 与 futex 唤醒；
- robust list 清理；
- 关闭 fd、清空 `FD_CLOEXEC_TABLE`；
- 回写共享文件映射；
- 适当卸载用户地址空间；
- 发送 `SIGCHLD`；
- 唤醒父进程的 `child_exit_wq`；
- 清理 SysV SHM 与文件映射元数据；
- 在 `exit_group()` 场景下显式唤醒 futex 等待者。

这条路径之所以复杂，是因为现代用户态很多同步和资源释放语义并不靠“进程对象 drop”自动完成，而要在内核退出路径中主动收尾。

#### 4.10.3 `waitpid`

`waitpid()` 目前已经支持：
- 按 PID / PGID / 任意子进程等待；
- `WNOHANG`
- `WNOWAIT`
- `WUNTRACED`
- `WCLONE` / `__WALL`

并且对停止态也有专门处理：

```rust
if options.contains(WaitOptions::WUNTRACED)
    && let Some((child, signo)) =
        take_waitable_stopped_child(&children, !options.contains(WaitOptions::WNOWAIT))
{
    if let Some(exit_code) = exit_code {
        *exit_code = encode_stopped_status(signo);
    }
    return Ok(child.pid() as _);
}

if let Some(child) = children.iter().find(|child| child.is_zombie()) {
    if !options.contains(WaitOptions::WNOWAIT) {
        child.free();
    }
    ...
}
```

也就是说，本项目里的 `waitpid` 已经不只是“等子进程退出”，而是能够按 Linux 语义感知停止态、clone child 和非阻塞等待行为。

### 4.11 核心增强：从任务切换到完整进程语义

第四章体现出的核心变化可以概括为：
- `axtask` 从简单调度器扩展为支持任务扩展数据、CPU 亲和性、调度接口和更清晰断言的底层基座；
- `axprocess` 提供了会话、进程组、进程、线程四层模型，并通过引用关系实现自然回收；
- `WeakMap` 让线程表、进程表、会话表等全局索引具备低维护成本的自动失效能力；
- `scope-local` 把文件表、文件系统上下文等资源的共享/复制语义统一起来；
- `clone`、`execve`、`waitpid`、`setsid`、`setpgid`、`sched_*` 等系统调用逐步补齐，真正把底层任务切换提升为 Linux 风格进程管理。

因此，UESTC_Starry_OS 的进程管理已经不再是“任务调度模块 + 若干系统调用”的简单堆叠，而是一个把调度、对象层次、资源作用域、退出回收和兼容性语义整合到一起的完整进程子系统。

---

## 第 5 章 信号系统与进程间通信 (IPC)

UESTC_Starry_OS 的 IPC 子系统主要由两条线组成：一条是与调度、异常返回和 `waitpid` 紧密耦合的 Linux 信号系统，另一条是以 SysV 共享内存为代表的跨进程共享数据通道。它们共同承担了“异步控制流 + 共享状态”这两类宏内核程序最常见的进程间交互模式。

### 5.1 信号子系统的整体分层

本项目将信号系统拆分为三个层次：
- `vendor/axsignal`：提供与架构无关的信号类型、pending 队列、信号动作和线程/进程级信号管理器；
- `api/src/imp/signal.rs`：实现 `rt_sigaction`、`rt_sigprocmask`、`kill/tkill/tgkill`、`rt_sigreturn`、`sigaltstack` 等系统调用；
- `api/src/signal.rs` + `core/src/task.rs`：负责把信号递送与 UESTC_Starry_OS 的进程退出、停止态、`waitpid`、core dump 和 trap 返回流程整合起来。

也就是说，本项目不是把“信号”当成一组孤立系统调用来实现，而是把它纳入线程调度、异常回到用户态以及进程生命周期管理的主路径中。

### 5.2 信号表示与待处理队列

`axsignal` 中的基础类型包括 `Signo`、`SignalSet`、`SignalInfo`、`SignalStack` 和 `SignalAction`。其中最基础的是 `Signo` 对默认动作的编码，这决定了内核面对未安装 handler 的信号时到底应终止、忽略、停止还是继续执行：

```rust
pub enum DefaultSignalAction {
    Terminate,
    Ignore,
    CoreDump,
    Stop,
    Continue,
}

impl Signo {
    pub fn default_action(&self) -> DefaultSignalAction {
        match self {
            Signo::SIGSEGV => DefaultSignalAction::CoreDump,
            Signo::SIGCHLD => DefaultSignalAction::Ignore,
            Signo::SIGCONT => DefaultSignalAction::Continue,
            Signo::SIGSTOP | Signo::SIGTSTP | Signo::SIGTTIN | Signo::SIGTTOU => {
                DefaultSignalAction::Stop
            }
            ...
        }
    }
}
```

实际的待处理队列统一使用 `PendingSignals` 表示：

```rust
pub struct PendingSignals {
    pub set: SignalSet,
    info_std: [Option<SignalInfo>; 32],
    info_rt: [VecDeque<SignalInfo>; 33],
}

pub fn put_signal(&mut self, sig: SignalInfo) -> bool {
    let signo = sig.signo();
    let added = self.set.add(signo);

    if signo.is_realtime() {
        self.info_rt[signo as usize - 32].push_back(sig);
    } else {
        if !added {
            return false;
        }
        self.info_std[signo as usize] = Some(sig);
    }
    true
}
```

这段实现体现了 Linux 信号语义里非常关键的一点：
- **标准信号**最多只保留一个 pending 实例，因此重复到达会合并；
- **实时信号**按 FIFO 队列保留全部 `siginfo`，不会因为多次到达而覆盖。

这一差异对 `rt_sigqueueinfo`、线程取消、定时器信号等场景都非常重要。

### 5.3 线程级与进程级双层信号管理

信号在本项目里不是“只有一个全局队列”，而是分为进程级共享 pending 队列和线程级私有 pending 队列两层：

```rust
pub struct ProcessSignalManager<M, WQ> {
    pending: Mutex<M, PendingSignals>,
    pub actions: Arc<Mutex<M, SignalActions>>,
    pub(crate) wq: WQ,
    pub(crate) default_restorer: usize,
}

pub struct ThreadSignalManager<M, WQ> {
    proc: Arc<ProcessSignalManager<M, WQ>>,
    pending: Mutex<M, PendingSignals>,
    blocked: Mutex<M, SignalSet>,
    stack: Mutex<M, SignalStack>,
}
```

这样的设计直接对应 Linux 的语义分工：
- **进程级 pending**：用于 `kill(pid, sig)`、进程级定时器等“投递给整个进程”的信号；
- **线程级 pending**：用于 `tkill/tgkill` 等明确投递到某个线程的信号；
- **共享 action 表**：同一进程内所有线程共享 `sigaction` 处置方式；
- **私有 blocked mask 和 alt stack**：每个线程独立维护自身屏蔽字与备用信号栈。

线程在真正检查信号时，会先看自己的 pending，再回退到进程级 pending：

```rust
fn dequeue_signal(&self, mask: &SignalSet) -> Option<SignalInfo> {
    self.pending
        .lock()
        .dequeue_signal(mask)
        .or_else(|| self.proc.dequeue_signal(mask))
}
```

这使得“精确定向到线程”的信号总能优先被目标线程消费，而共享信号则仍然保留进程级广播语义。

### 5.4 信号递送与 handler 建栈

信号真正变成用户态可见行为，是在 trap 返回用户态之前完成的。`api/src/signal.rs` 中注册了 `POST_TRAP` 回调，在每次从内核返回用户态前检查是否有可递送信号：

```rust
#[register_trap_handler(POST_TRAP)]
fn post_trap_callback(tf: &mut TrapFrame, from_user: bool) {
    if !from_user {
        return;
    }
    if BLOCK_NEXT_SIGNAL_CHECK.swap(false, Ordering::SeqCst) {
        return;
    }

    check_signals(tf, None);
}
```

一旦某个信号需要进入用户态 handler，`ThreadSignalManager::handle_signal()` 会在当前用户栈或备用信号栈上压入 `SignalFrame`，再直接改写 trap frame：

```rust
struct SignalFrame {
    ucontext: UContext,
    siginfo: SignalInfo,
    tf: TrapFrame,
}

let frame_ptr = aligned_sp as *mut SignalFrame;
let frame = unsafe { &mut *frame_ptr };

*frame = SignalFrame {
    ucontext: UContext::new(tf, restore_blocked),
    siginfo: sig.clone(),
    tf: *tf,
};

tf.set_ip(handler as usize);
tf.set_sp(aligned_sp);
tf.set_arg0(signo as _);
tf.set_arg1(&frame.siginfo as *const _ as _);
tf.set_arg2(&frame.ucontext as *const _ as _);
```

这意味着用户态 handler 看上去像是“被正常调用”的：
- 参数 1 是信号号；
- 参数 2 是 `siginfo_t`；
- 参数 3 是 `ucontext_t`；
- 返回地址被设置为信号跳板（restorer），供 handler 返回后进入 `rt_sigreturn`。

同时，`SA_NODEFER`、`SA_RESETHAND`、`SA_ONSTACK` 等标志也在这里生效，因此信号子系统本身就承担了一部分“用户栈构造器”的角色。

### 5.5 信号返回、重入风暴与备用栈

用户态 handler 执行完后，会通过 trampoline 进入 `rt_sigreturn`。此时内核需要从刚才压入的 `SignalFrame` 恢复原始 trap frame 和旧的 blocked mask：

```rust
pub fn restore(&self, tf: &mut TrapFrame) {
    let frame_ptr = tf.sp() as *const SignalFrame;
    let frame = unsafe { &*frame_ptr };

    *tf = frame.tf;
    frame.ucontext.mcontext.restore(tf);
    *self.blocked.lock() = frame.ucontext.sigmask;
}
```

但仅仅恢复上下文还不够。本项目还专门修复了 `setitimer01` 一类场景下的“同一信号处理函数刚返回就被下一次周期信号立刻重入”的问题，因此在 `sys_rt_sigreturn()` 中额外引入了“跳过下一次立即检查”的最小防抖机制：

```rust
let returning_signo = Signo::from_repr(
    ext.thread_data()
        .current_handler_signo
        .swap(0, Ordering::SeqCst) as u8,
);
access_user_memory(|| {
    ext.thread_data().signal.restore(tf);
});
let pending_after = ext.thread_data().signal.pending();

BLOCK_NEXT_SIGNAL_CHECK.store(
    returning_signo.is_some_and(|signo| pending_after.has(signo)),
    Ordering::SeqCst,
);
```

这段逻辑的意义是：
- 如果刚返回的那个信号仍然 pending，则跳过一次 post-trap 检查；
- 只跳过“同一个信号”的立即重入，不影响别的信号继续递送；
- 因此既避免 handler 风暴，又不破坏多信号连续递送语义。

此外，`sigaltstack` 也已实现最小但足够兼容的语义：内核允许线程登记备用信号栈，检查 `SS_DISABLE` 和最小栈大小，并验证用户提供地址确实可访问。这对 `sigaltstack02` 之类测试用例是必须的。

### 5.6 停止态、继续态与 `waitpid` 联动

本项目第五章里一个非常有特色的点，是把 `SIGSTOP/SIGCONT` 真正打通到了第四章的进程生命周期管理。默认 stop 信号不再只是“让 handler 不执行”，而是会把进程状态写回 `ProcessData`，并通知父进程的 `waitpid(WUNTRACED)`：

```rust
SignalOSAction::Stop => {
    let process = StarryTaskExt::of(&curr).thread.process();
    let proc_data = process.data::<ProcessData>().unwrap();

    proc_data.mark_stopped(signo);
    if let Some(parent) = process.parent()
        && let Some(parent_data) = parent.data::<ProcessData>()
    {
        parent_data.child_exit_wq.notify_all(false);
    }

    proc_data.stop_wq.wait_until(|| !proc_data.is_stopped());
}
```

对应的 `ProcessData` 中维护了停止态和“一次性待上报”的 stop 事件：

```rust
pub fn mark_stopped(&self, signo: Signo) {
    self.stopped_signal.store(signo as u32, Ordering::SeqCst);
    self.stop_report_pending.store(true, Ordering::SeqCst);
}

pub fn resume_stopped(&self) {
    if self.stopped_signal.swap(0, Ordering::SeqCst) != 0 {
        self.stop_wq.notify_all(false);
    }
}
```

这使得第五章和第四章真正连了起来：
- 默认 stop 信号会把当前进程挂进 `stop_wq`；
- `SIGCONT` 会清除停止态并唤醒等待线程；
- 父进程可以在 `waitpid(WUNTRACED)` 中观察到停止状态，而不是只能看到最终退出。

对于 shell、作业控制和 LTP 的 `waitpid08/13` 等测试，这条路径都是必要的。

### 5.7 信号系统调用面

在接口层面，本项目已经补齐了较为完整的 Linux 信号调用族：
- `rt_sigaction`
- `rt_sigprocmask`
- `rt_sigpending`
- `kill`
- `tkill`
- `tgkill`
- `rt_sigqueueinfo`
- `rt_sigtimedwait`
- `rt_sigsuspend`
- `rt_sigreturn`
- `sigaltstack`

其中有几个细节尤其重要：
- `rt_sigaction` 禁止用户改写 `SIGKILL` / `SIGSTOP` 的处置方式；
- `kill/tkill/tgkill` 会把 sender pid/uid 写入 `siginfo_t`，兼容用户态对信号来源的校验；
- `rt_sigsuspend` 在被信号打断后明确返回 `-EINTR`，而不是错误返回 0；
- `rt_sigtimedwait` 使用进程级 wait queue 轮询 pending 队列，支持超时等待。

这一章最重要的增强，并不是简单“多实现了几个 syscall”，而是让这些 syscall 与停止态、`sigreturn`、core dump、备用栈以及线程/进程级 pending 队列形成了可工作的整体。

### 5.8 SysV SHM 的设计目标

为了通过 LTP IPC 测试，并支持更真实的多进程共享内存程序，本项目实现了完整的 SysV 共享内存子系统。它的设计目标包括：
- 支持 `shmget/shmat/shmdt/shmctl` 完整接口；
- 支持 `IPC_PRIVATE`、`IPC_CREAT`、`IPC_EXCL`、`IPC_RMID`、`IPC_STAT`、`IPC_SET`、`IPC_INFO`、`SHM_STAT`、`SHM_INFO`、`SHM_LOCK`、`SHM_UNLOCK`；
- 兼容 `loongarch64` 下 `SHMLBA` 对齐差异；
- 支持进程退出清理、`fork` 继承 attach 状态和 `/proc/sysvipc/shm` 快照。

其基础控制块 `ShmInner` 和全局管理器 `ShmManager` 定义如下：

```rust
struct ShmInner {
    pub shmid: i32,
    pub page_num: usize,
    pub va_range: BTreeMap<Pid, VirtAddrRange>,
    pub phys_pages: Option<Arc<SharedPages>>,
    pub rmid: bool,
    pub mapping_flags: MappingFlags,
    pub shmid_ds: ShmidDs,
}

struct ShmManager {
    key_shmid: BiBTreeMap<i32, i32>,
    shmid_inner: BTreeMap<i32, Arc<Mutex<ShmInner>>>,
    pid_shmid_vaddr: BTreeMap<Pid, BiBTreeMap<i32, VirtAddr>>,
}
```

这两层结构分别解决不同问题：
- `ShmInner` 负责共享段本体、物理页、attach 计数和 `shmid_ds` 元数据；
- `ShmManager` 负责 key、shmid、pid、vaddr 之间的多向索引，便于 `shmat/shmdt/fork/exit` 做映射维护。

### 5.9 `shmget`：段创建与资源限制

`sys_shmget()` 首先负责判定“这个 key 对应的段是否已存在”，然后再检查是否允许创建新段。实现中特别补齐了 Linux 对资源上限的约束：

```rust
if shm_manager.segment_count() >= proc_shmctl_shmmni()
    || shm_manager
        .total_pages()
        .checked_add(page_num)
        .ok_or(LinuxError::ENOSPC)?
        > proc_shmctl_shmall()
{
    return Err(LinuxError::ENOSPC);
}
```

也就是说，UESTC_Starry_OS 不只是“能创建共享段”，而是已经把以下资源边界纳入实现：
- 最大段数 `shmmni`
- 总页数上限 `shmall`
- 单段大小上限 `shmmax`

这正是 `shmget03` 这类 LTP 用例关注的重点。

### 5.10 `shmat/shmdt`：基于 `Backend::Shared` 的真实共享映射

`sys_shmat()` 的核心逻辑，是为当前进程找到一段可用虚拟地址区间，然后把该区间映射到共享段对应的物理页集合上。它会优先复用已存在的 `SharedPages`，只有第一个 attach 的进程才真正创建物理页：

```rust
if let Some(phys_pages) = shm_inner.phys_pages.clone() {
    aspace.map_shared(
        start_addr,
        length,
        mapping_flags,
        Some(phys_pages),
        PageSize::Size4K,
    )?;
} else {
    let result = aspace.map_shared(start_addr, length, mapping_flags, None, PageSize::Size4K);
    match result {
        Ok(pages) => {
            shm_inner.map_to_phys(pages);
        }
        Err(_) => return Err(LinuxError::ENOMEM),
    }
}

shm_inner.attach_process(pid, va_range);
```

这说明 SysV SHM 与第二章介绍的 `Backend::Shared` 是直接协同的，而不是另造一套页共享机制。

`sys_shmdt()` 则执行相反过程：
- 找到当前进程在该共享段上的起始虚拟地址；
- 在当前地址空间中 `unmap` 该区间；
- 从 `pid_shmid_vaddr` 和 `ShmInner.va_range` 中删掉这次 attach；
- 若段已被 `IPC_RMID` 标记且 attach 数归零，则真正删除共享段。

因此，SysV SHM 的生存期已经遵循 Linux 的“remove-on-last-detach”语义，而不是简单地在 `IPC_RMID` 时立即销毁。

### 5.11 `shmctl`、权限与 `/proc/sysvipc/shm`

`sys_shmctl()` 已实现三类能力：
- **元数据查询**：`IPC_STAT`、`SHM_STAT`、`SHM_INFO`、`IPC_INFO`
- **属性修改**：`IPC_SET`、`SHM_LOCK`、`SHM_UNLOCK`
- **生命周期控制**：`IPC_RMID`

其中权限检查不是简单“当前用户是否 root”，而是会按 uid/gid/supplementary groups 计算实际可授予位：

```rust
fn check_shm_access(shmid_ds: &ShmidDs, requested_mode: __kernel_mode_t) -> LinuxResult<()> {
    let proc_data = StarryTaskExt::of(&current()).process_data();
    let euid = proc_data.euid.load(core::sync::atomic::Ordering::Relaxed);
    ...
    let granted_bits = if euid == shm_perm.uid || euid == shm_perm.cuid {
        (shm_perm.mode >> 6) & 0o7
    } else if egid == shm_perm.gid || supplementary_gids.contains(&shm_perm.gid) {
        (shm_perm.mode >> 3) & 0o7
    } else {
        shm_perm.mode & 0o7
    };
    ...
}
```

此外，本项目还把共享内存状态同步到了 `procfs`：
- `/proc/sysvipc/shm` 会根据 `ShmManager` 生成快照；
- `IPC_INFO` 使用 `/proc/sys/kernel/shmmax`、`shmmni`、`shmall` 相关节点参与校验；
- 为避免大量创建共享段时反复全量重建快照，创建路径只追加一行文本，降低 setup 开销。

这说明第五章里的 SysV SHM 并不是“只够 syscall 勉强返回正确值”的实现，而是已经和 `procfs`、资源限制和退出清理形成了联动。

### 5.12 `fork` 继承与退出清理

SysV SHM 还有两个最容易遗漏的环节：`fork` 继承和进程退出清理。项目里这两点都已经补齐。

`fork` 后，子进程会继承父进程当前 attach 的共享段关系：

```rust
pub fn inherit_proc_shm(parent_pid: Pid, child_pid: Pid) {
    let mut shm_manager = SHM_MANAGER.lock();
    let Some(parent_map) = shm_manager.pid_shmid_vaddr.get(&parent_pid).cloned() else {
        return;
    };

    for (shmid, shmaddr) in parent_map.forward {
        let Some(shm_inner) = shm_manager.get_inner_by_shmid(shmid) else {
            continue;
        };
        let mut shm_inner = shm_inner.lock();
        let Some(va_range) = shm_inner.get_addr_range(parent_pid) else {
            continue;
        };
        shm_manager.insert_shmid_vaddr(child_pid, shmid, shmaddr);
        shm_inner.attach_process(child_pid, va_range);
    }
}
```

进程退出时，`clear_proc_shm(pid)` 会遍历该进程 attach 的所有共享段，逐个 detach，并在 `rmid && nattch == 0` 时删除共享段。这样共享内存不会因为异常退出而永久泄漏。

### 5.13 核心增强：从基础信号到完整 IPC 语义

第五章体现出的核心增强可以概括为：
- `axsignal` 从基础信号队列扩展为线程/进程双层 pending、完整 `sigaction` 标志和跨架构 `sigreturn` 恢复机制；
- 信号递送被真正接入 trap 返回路径，并补齐 `sigaltstack`、`rt_sigtimedwait`、`rt_sigsuspend`、`rt_sigqueueinfo` 等关键接口；
- `SIGSTOP/SIGCONT`、`waitpid(WUNTRACED)` 与第四章进程状态实现了真实联动；
- `sigreturn` 后的 handler 重入风暴得到修复，core dump 与 `coredump_filter` 语义开始成型；
- SysV SHM 从简单共享页映射扩展为完整的段管理、权限控制、`fork` 继承、退出清理和 `procfs` 快照系统。

因此，UESTC_Starry_OS 的第五章已经不再是“实现若干传统 Unix IPC 接口”的层次，而是形成了一个把异步信号控制流、停止/继续语义和共享内存生命周期统一起来的完整 IPC 子系统。

---

## 第 6 章 网络子系统

UESTC_Starry_OS 的网络子系统建立在 ArceOS 的 `axnet + smoltcp` 之上，但当前实现已经明显超出了“提供一个最小 TCP/UDP 接口”的范围。为了支持 LTP、iperf、netperf、glibc 网络接口以及本地 Unix 域通信，项目在这一层同时补齐了三类能力：
- 面向用户态 ABI 的 socket 系统调用族；
- 面向内核对象模型的 `Socket` / `UnixSocket` / `FileLike` 抽象；
- 面向底层网络栈的 `axnet::TcpSocket` / `UdpSocket`、监听队列、地址归一化和超时控制。

### 6.1 整体分层：系统调用、文件对象与底层协议栈

网络子系统可以概括为三层：
- `api/src/imp/net/*`：负责 Linux socket 系统调用 ABI，例如 `socket/bind/connect/accept4/sendmsg/recvmsg/getsockopt`；
- `api/src/file/*`：把网络端点包装成 `FileLike`，接入 fd 表、`poll/select/epoll` 和 close-on-exec 语义；
- `arceos/modules/axnet/src/smoltcp_impl/*`：负责 TCP/UDP socket、本地地址、监听表、loopback/eth0 接口轮询和 socket set 管理。

在对象模型上，网络 socket 先被分成 Internet 域和 Unix 域两类。前者继续细分为 TCP/UDP，后者单独实现本地 IPC 语义：

```rust
pub enum Socket {
    Udp(Mutex<UdpSocket>),
    Tcp(Mutex<TcpSocket>),
}

pub struct UnixSocket {
    pub sock_type: u32,
    pub bound_addr: Mutex<Option<UnixAddr>>,
    pub peer_addr: Mutex<Option<UnixAddr>>,
    pub peer_socket: Mutex<Option<Arc<UnixSocket>>>,
    pub peer_cred: Mutex<Option<ucred>>,
    listening: AtomicBool,
    accept_queue: Mutex<VecDeque<Arc<UnixSocket>>>,
    accept_wq: WaitQueue,
    pub recv_buffer: Mutex<VecDeque<(Vec<u8>, UnixAddr)>>,
    pub recv_wq: WaitQueue,
    pub nonblocking: AtomicBool,
}
```

这层抽象非常重要，因为它把“socket 也是一种文件描述符”这件事落到了实现上：
- `Socket` 和 `UnixSocket` 都能加入 fd 表；
- 它们统一提供 `poll()` 能力，从而可被 `select/poll/epoll` 复用；
- `SOCK_NONBLOCK`、`SOCK_CLOEXEC`、`accept4` 等语义也因此可以和普通 fd 机制对齐。

### 6.2 `socket()` 与域/类型选择

`sys_socket()` 目前已经支持 `AF_INET`、`AF_INET6`、`AF_UNIX` 三类域，以及 `SOCK_STREAM`、`SOCK_DGRAM` 这两类最常用的 socket 类型。对 Internet 域而言，它会在 syscall 层直接把协议类型映射为底层 `TcpSocket` 或 `UdpSocket`：

```rust
pub fn sys_socket(domain: u32, raw_ty: u32, proto: u32) -> LinuxResult<isize> {
    let ty = raw_ty & 0xFF;

    match domain {
        AF_INET | AF_INET6 => {
            let socket = match ty {
                SOCK_STREAM => {
                    if proto != 0 && proto != IPPROTO_TCP as _ {
                        return Err(LinuxError::EPROTONOSUPPORT);
                    }
                    Socket::Tcp(Mutex::new(TcpSocket::new()))
                }
                SOCK_DGRAM => {
                    if proto != 0 && proto != IPPROTO_UDP as _ {
                        return Err(LinuxError::EPROTONOSUPPORT);
                    }
                    Socket::Udp(Mutex::new(UdpSocket::new()))
                }
                _ => return Err(LinuxError::EINVAL),
            };
            ...
        }
        AF_UNIX => { ... }
        _ => Err(LinuxError::EAFNOSUPPORT),
    }
}
```

这里与 Linux 的一致性主要体现在三点：
- `proto` 会和 `SOCK_STREAM/SOCK_DGRAM` 做一致性校验；
- `SOCK_NONBLOCK` 会直接转成底层 nonblocking 标志；
- `SOCK_CLOEXEC` 会在 fd 分配完成后立即标记 close-on-exec。

因此，第六章里的网络接口从一开始就不是“先创建对象，后面再慢慢修饰”，而是在创建阶段就对齐了 Linux socket ABI 的核心语义。

### 6.3 TCP/UDP 底层对象：状态、缓冲与超时

底层 `TcpSocket` 与 `UdpSocket` 都扩展了大量 Linux 兼容所需的状态位，而不是只保留 smoltcp 原生句柄。以 TCP 为例：

```rust
pub struct TcpSocket {
    state: AtomicU8,
    handle: UnsafeCell<Option<SocketHandle>>,
    local_addr: UnsafeCell<IpEndpoint>,
    peer_addr: UnsafeCell<IpEndpoint>,
    write_shutdown: AtomicBool,
    nonblock: AtomicBool,
    reuse_addr: AtomicBool,
    recv_buf_size: AtomicUsize,
    send_buf_size: AtomicUsize,
    recv_timeout_ns: AtomicU64,
}
```

对应地，UDP 也维护了 `local_addr`、`peer_addr`、`reuse_addr`、收发缓冲大小和接收超时：

```rust
pub struct UdpSocket {
    handle: SocketHandle,
    local_addr: RwLock<Option<IpEndpoint>>,
    peer_addr: RwLock<Option<IpEndpoint>>,
    nonblock: AtomicBool,
    reuse_addr: AtomicBool,
    recv_buf_size: AtomicUsize,
    send_buf_size: AtomicUsize,
    recv_timeout_ns: AtomicU64,
}
```

这些字段直接支撑了后续实现中的 Linux 语义：
- `SO_REUSEADDR`
- `SO_RCVBUF` / `SO_SNDBUF`
- `SO_RCVTIMEO`
- `shutdown(SHUT_WR)`
- `getsockname/getpeername`
- 非阻塞 connect/accept/recv/send

因此，网络子系统的“兼容性”并不是只靠 syscall 层补丁实现的，而是深入到底层 socket 对象内部。

### 6.4 Unix Domain Socket：本地 IPC 视图

本项目已经实现了可工作的 Unix domain socket，覆盖了 `SOCK_STREAM` 和 `SOCK_DGRAM` 两种主要语义。其核心思路是：
- 通过全局命名空间维护路径到 Unix socket 的映射；
- `SOCK_STREAM` 在 `connect()` 时直接为服务端生成一个已连接的 accepted socket，并压入监听端的 `accept_queue`；
- `SOCK_DGRAM` 则把报文直接压入对端的 `recv_buffer`；
- stream 连接建立后，记录对端进程凭据 `ucred`，供 `SO_PEERCRED` 等接口读取。

下面这段 `connect()` 逻辑很能说明它不是“伪实现”，而是真正具备服务端接受队列语义：

```rust
pub fn connect(self: &Arc<Self>, addr: UnixAddr) -> LinuxResult {
    let peer = {
        let namespace = UNIX_SOCKET_NAMESPACE.lock();
        namespace.get(&addr).cloned()
    };

    if let Some(peer) = peer {
        if self.sock_type == SOCK_STREAM {
            if !peer.is_listening() {
                return Err(LinuxError::ECONNREFUSED);
            }

            let accepted = Arc::new(Self::new(self.sock_type));
            *accepted.bound_addr.lock() = peer.bound_addr.lock().clone();
            *accepted.peer_addr.lock() = Some(
                self.bound_addr
                    .lock()
                    .clone()
                    .unwrap_or_else(|| UnixAddr::Abstract(vec![])),
            );
            *accepted.peer_socket.lock() = Some(self.clone());
            *accepted.peer_cred.lock() = Some(current_ucred());

            *self.peer_addr.lock() = Some(addr);
            *self.peer_socket.lock() = Some(accepted.clone());

            peer.accept_queue.lock().push_back(accepted);
            peer.accept_wq.notify_one(true);
            return Ok(());
        }
        ...
    }
    ...
}
```

这使得 Unix socket 不只是“凑 ABI”，而是能支撑本地 stream accept、报文收发和凭据查询等常见用户态场景。

### 6.5 `accept` / `accept4`：连接建立与文件描述符语义

第六章一个比较明确的增强点，就是 `accept4()` 的补齐。当前实现遵循 Linux 的习惯做法：先沿用 `accept()` 建立连接，再根据 flag 为新 fd 补充 `O_NONBLOCK` 与 `O_CLOEXEC`。

```rust
pub fn sys_accept4(
    fd: i32,
    addr: UserPtr<sockaddr>,
    addrlen: UserPtr<socklen_t>,
    flags: i32,
) -> LinuxResult<isize> {
    let valid_flags = (O_CLOEXEC | O_NONBLOCK) as i32;
    if flags & !valid_flags != 0 {
        return Err(LinuxError::EINVAL);
    }

    let new_fd = sys_accept(fd, addr, addrlen)? as i32;
    if flags & O_NONBLOCK as i32 != 0 {
        Socket::from_fd(new_fd)?.set_nonblocking(true)?;
    }
    if flags & O_CLOEXEC as i32 != 0 {
        set_fd_cloexec(new_fd, true)?;
    }
    Ok(new_fd as isize)
}
```

与此同时，`accept()` 本身也修复了一个非常关键的兼容性问题：返回给用户态的地址应当是**对端地址**，而不是本地地址。这个细节看似小，但会直接影响用户态对客户端来源的判断。

### 6.6 批量消息系统调用：`sendmsg/recvmsg/sendmmsg/recvmmsg`

为了支撑 iperf、netperf、glibc 网络接口以及更复杂的 scatter/gather I/O，本项目补齐了 `sendmsg`、`recvmsg`、`sendmmsg`、`recvmmsg`。

其核心实现思路是：
- 先从用户态 `iovec` 聚合成一个内核连续缓冲；
- 调用 `Socket` / `UnixSocket` 的统一发送接口；
- 接收时先把报文收进内核临时缓冲，再按 `iovec` 回填到用户空间；
- 控制消息 `msg_control` 目前仍保持最小实现，重点先保证主数据路径正确。

下面这段 `sendmsg_impl()` 能比较直观地展示这个思路：

```rust
fn sendmsg_impl(fd: i32, msg: &msghdr, flags: u32) -> LinuxResult<usize> {
    validate_send_flags(flags)?;
    let bytes = gather_iovecs(
        UserConstPtr::from(msg.msg_iov as *const iovec),
        msg.msg_iovlen,
    )?;

    if let Ok(unix_sock) = UnixSocket::from_fd(fd) {
        return if msg.msg_name.is_null() || msg.msg_namelen == 0 {
            unix_sock.send(&bytes)
        } else {
            let unix_addr = UnixAddr::read_from_user(
                UserConstPtr::from(msg.msg_name as *const sockaddr),
                msg.msg_namelen as u32,
            )?;
            unix_sock.sendto(&bytes, unix_addr)
        };
    }

    let socket = Socket::from_fd(fd)?;
    if msg.msg_name.is_null() || msg.msg_namelen == 0 {
        socket.send(&bytes)
    } else {
        let addr = core::net::SocketAddr::read_from_user(
            UserConstPtr::from(msg.msg_name as *const sockaddr),
            msg.msg_namelen as u32,
        )?;
        socket.sendto(&bytes, addr)
    }
}
```

`sendmmsg()` 则遵循 Linux 的“部分成功即返回已完成条数”语义，而不是一旦某条消息失败就整体报错，这对批量发送程序非常关键。

### 6.7 地址处理与 `socklen_t` 边界

网络系统调用里最容易出错的地方之一，是 `sockaddr + addrlen` 的读写边界。项目中这一块已经专门做了补强：
- `getsockname/getpeername` 会把用户传入的 `addrlen` 当作“可写上限”，而不是盲目覆盖；
- 若 `socklen_t` 其实来自 `-1` 之类负数转换，会按 Linux 习惯返回 `EINVAL`；
- `sendto/recvfrom/sendmsg/recvmsg` 都会在真正收发前先校验地址长度；
- `write_to_user_limited()` 被统一用于“有限写回地址结构”，避免覆盖超出用户缓冲上限的内容。

这一点在 `sys_getsockname()` / `sys_getpeername()` 中体现得很清楚：

```rust
fn read_input_addrlen(addrlen: UserPtr<socklen_t>) -> LinuxResult<socklen_t> {
    let input_len = *addrlen.get_as_mut()?;
    if input_len > i32::MAX as socklen_t {
        return Err(LinuxError::EINVAL);
    }
    Ok(input_len)
}

pub fn sys_getpeername(
    fd: i32,
    addr: UserPtr<sockaddr>,
    addrlen: UserPtr<socklen_t>,
) -> LinuxResult<isize> {
    let input_len = read_input_addrlen(addrlen)?;
    let socket = Socket::from_fd(fd)?;
    let peer_addr = socket.peer_addr()?;
    let written_len = peer_addr.write_to_user_limited(addr, input_len)?;
    write_addrlen(addrlen, written_len)?;
    Ok(0)
}
```

因此，第六章里“地址规范化”不仅指网络地址本身，也包含对用户空间 `addrlen` 协议的兼容实现。

### 6.8 通配符地址、端口冲突与 `bind_check`

在底层 `axnet` 中，项目专门修复了 `bind_check()` 对 wildcard 地址的处理。这里的关键难点在于：
- `0.0.0.0:port` 应当占据该端口上的所有本地地址；
- 具体地址 `a.b.c.d:port` 只与同地址或 wildcard 绑定冲突；
- 不能把“同端口不同具体 IP”错误地全部判成冲突。

当前实现通过 `bind_addr_conflicts()` 精确表达了这一语义：

```rust
fn bind_addr_conflicts(bound: Option<IpAddress>, req: IpAddress) -> bool {
    bound.is_none() || req.is_unspecified() || bound == Some(req)
}

pub fn bind_check(&self, is_tcp: bool, addr: IpAddress, port: u16) -> AxResult {
    let mut sockets = self.0.lock();
    for item in sockets.iter_mut() {
        match item.1 {
            Socket::Tcp(s) => {
                if !is_tcp {
                    continue;
                }
                let local_addr = s.get_bound_endpoint();
                if local_addr.port == port && Self::bind_addr_conflicts(local_addr.addr, addr) {
                    return Err(AxError::AddrInUse);
                }
            }
            Socket::Udp(s) => {
                if is_tcp {
                    continue;
                }
                let endpoint = s.endpoint();
                if endpoint.port == port && Self::bind_addr_conflicts(endpoint.addr, addr) {
                    return Err(AxError::AddrInUse);
                }
            }
            _ => continue,
        };
    }
    Ok(())
}
```

配合 `TcpSocket::bind()` / `UdpSocket::bind()` 中把 `::` 和 `0.0.0.0` 统一收敛到 IPv4 wildcard 的逻辑，项目现在已经能较稳定地处理常见本地监听场景。

### 6.9 `select/poll/ppoll`：阻塞控制与信号打断

网络程序的另一个核心能力，是等待 fd 就绪。这里的关键不是“把所有 fd 轮询一遍”这么简单，而是必须保证：
- 零超时时立刻返回；
- 超时在正确时刻生效；
- 被信号打断时返回 `EINTR`；
- 等待过程中能持续推进底层网卡/loopback 接口状态。

当前 `select()` 的主循环如下：

```rust
let deadline = timeout.map(|t| wall_time() + t);
loop {
    axnet::poll_interfaces();

    let res = sets.poll(
        readfds.as_deref_mut(),
        writefds.as_deref_mut(),
        exceptfds.as_deref_mut(),
    )?;
    if res > 0 {
        return Ok(res as _);
    }

    if deadline.is_some_and(|d| wall_time() >= d) {
        return Ok(0);
    }

    axtask::yield_now();
}
```

这个实现的关键改动是：**先 poll，再判断 deadline，最后才 yield**。这样零超时探针不会被错误地变成一次阻塞调度。

`poll/ppoll` 则在此基础上进一步加入了信号打断和临时 signal mask 的处理：

```rust
fn do_poll(fds: &mut [pollfd], timeout: Option<TimeValue>) -> LinuxResult<isize> {
    let deadline = timeout.map(|t| wall_time() + t);

    loop {
        axnet::poll_interfaces();
        ...
        if res > 0 {
            return Ok(res as _);
        }

        if has_unblocked_pending_signals() {
            return Err(LinuxError::EINTR);
        }

        if deadline.is_some_and(|d| wall_time() >= d) {
            return Ok(0);
        }

        axtask::yield_now();
    }
}
```

因此，第六章中的 `select/poll` 已不再是“仅供文件系统 fd 使用”的通用接口，而是被真正打通到了网络协议栈推进和信号系统之中。

### 6.10 TCP/UDP 超时接收与阻塞推进

为了对齐 `SO_RCVTIMEO` 语义，本项目专门修正了 TCP/UDP 阻塞接收的超时判断位置。此前如果超时判断放在错误分支里，socket 队列始终为空时就会无限循环 `WouldBlock`，永远到不了超时返回。

以 TCP 为例，当前 `recv_timeout()` 的关键逻辑是：

```rust
loop {
    SOCKET_SET.poll_interfaces();
    let result = SOCKET_SET.with_socket_mut::<tcp::Socket, _, _>(handle, |socket| {
        if socket.recv_queue() > 0 {
            let len = socket.recv_slice(buf)?;
            Ok(len)
        } else if !socket.may_recv() {
            Ok(0)
        } else if !socket.is_active() {
            ax_err!(ConnectionRefused, "socket recv() failed")
        } else if wall_time() >= deadline {
            Err(AxError::Unsupported)
        } else {
            Err(AxError::WouldBlock)
        }
    });
    match result {
        Ok(value) => return Ok(value),
        Err(AxError::WouldBlock) => axtask::yield_now(),
        Err(e) => return Err(e),
    }
}
```

UDP 上也做了同样修正：超时判断必须放在“当前没有数据可收”的主分支里，而不是等某个失败路径偶然触发。这一点对 `SO_RCVTIMEO`、`recvfrom` 和多种 LTP/网络基准测试都非常关键。

此外，TCP `accept()` 和 `connect()` 路径中还会主动调用 `poll_interfaces()`，以推进 loopback 握手，降低本地测试下因调度时序导致的假性卡死。

### 6.11 Socket 选项与行为细节

在 `getsockopt/setsockopt` 层面，项目已经补齐了一批常用选项：
- `SO_REUSEADDR`
- `SO_RCVBUF` / `SO_SNDBUF`
- `SO_RCVTIMEO`
- `SO_TYPE`
- `SO_ERROR`
- `SO_PEERCRED`
- `IP_TTL`
- `TCP_NODELAY`

例如 `setsockopt()` 已能把这些选项真正写到底层 socket 对象，而不是只返回成功：

```rust
match (level as u32, optname as u32) {
    (SOL_SOCKET, SO_REUSEADDR) => {
        let reuse_addr = *optval.cast::<u32>().get_as_mut()? != 0;
        Socket::from_fd(fd)?.set_reuse_addr(reuse_addr);
    }
    (SOL_SOCKET, SO_SNDBUF | SO_SNDBUFFORCE) => {
        let size = *optval.cast::<u32>().get_as_mut()? as usize;
        Socket::from_fd(fd)?.set_send_buf_size(size);
    }
    (SOL_SOCKET, SO_RCVBUF | SO_RCVBUFFORCE) => {
        let size = *optval.cast::<u32>().get_as_mut()? as usize;
        Socket::from_fd(fd)?.set_recv_buf_size(size);
    }
    (SOL_SOCKET, opt)
        if opt == SO_RCVTIMEO || opt == SO_RCVTIMEO_OLD || opt == SO_RCVTIMEO_NEW =>
    {
        let timeout = *optval.cast::<__kernel_sock_timeval>().get_as_mut()?;
        let timeout = timeout.try_into_time_value()?;
        Socket::from_fd(fd)?.set_recv_timeout_ns(timeout.as_nanos() as u64);
    }
    ...
}
```

这一层还补了若干容易被忽略但对兼容性很关键的细节：
- TCP 已连接 socket 的 `sendto()` 会忽略用户传入目标地址，而不是像 UDP 那样重新解析；
- `shutdown(SHUT_WR)` 会额外标记发送半关闭，供上层把后续写入翻译成 Linux 期望的错误；
- `SO_PEERCRED` 能从 Unix stream 连接中读取对端进程凭据。

### 6.12 核心增强：从基础网络栈到 Linux 风格 Socket 子系统

第六章体现出的核心增强可以概括为：
- `axnet` 从基础 TCP/UDP 能力扩展为支持本地地址归一化、端口冲突检测、监听队列和接收超时的完整 socket 基座；
- `api/src/imp/net` 补齐了 `accept4`、`sendmsg/recvmsg/sendmmsg/recvmmsg`、`getsockopt/setsockopt`、`getsockname/getpeername` 等关键接口；
- Unix domain socket 已能提供 stream accept 队列、datagram 收发和 `SO_PEERCRED` 所需的本地 IPC 语义；
- `select/poll/ppoll` 与底层 `poll_interfaces()`、信号打断和超时逻辑完成整合；
- 多处容易引发行为偏差的边界细节，如 wildcard bind、`socklen_t` 负值、TCP `sendto()` 地址忽略、`accept()` 返回对端地址等，也都得到修正。

因此，UESTC_Starry_OS 的网络子系统已经不再只是 “smoltcp 的一层 syscall 包装”，而是一个能够面向 Linux 用户态程序提供较完整 socket 语义、并与 fd、信号、调度和测试框架协同工作的网络子系统。

---

## 7. 开源项目
本项目基于 ArceOS、starry-next 开源项目，参考了2025年操作系统大赛内核赛道的 starry-mix 作品`https://gitlab.eduxiji.net/educg-group-32146-2710490/T202510003996120-1441.git`，在此基础上进行了大量的改造和优化。
### 性能优化

本项目在 4 平台综合性能与功能覆盖上都有明显提升，优化效果主要集中在 LTP、网络与微基准测试三类场景。

整体得分增量如下：

| 套件         | 4 平台合计增量 | 说明 |
| ------------ | -------------: | ---- |
| **LTP**      | **+11529.00**  | 主战场，4 平台 1642/1648/1661/1649 提升到 4766/3810/4770/4783 |
| basic        | +40.00         | 4 平台 92 -> 102，达到满量程 |
| iperf        | +24.00         | 4 平台 0 -> 6，全平台首次跑通 |
| netperf      | +22.94         | 4 平台 0 -> 5.26/5.56/5.75/6.37，全平台首次跑通 |
| lmbench      | +26.67         | loongarch64 从 0 起步，riscv64 进一步稳定 |
| cyclictest   | +6.48          | 3 平台首次产出 latency 数据 |

其中 LTP 4 平台独立得分从 `glibc-rv 4270 / glibc-la 3297 / musl-rv 3291 / musl-la 3297`，提升到 `glibc-rv 6275 / glibc-la 5637 / musl-rv 5650 / musl-la 5637`。busybox、lua、libctest 与基线基本持平，说明本轮优化主要收益来自内核核心路径而非测试脚本扰动。

从 LTP 内部结构看，本次改进有以下特征：

| 维度 | 数量 | 净增分 |
| ---- | ---: | ----: |
| 新出现 case（init=0 -> now>0） | 148 | +3320 |
| 升级 case（init>0 -> now>init） | 103 | +1300 |
| 4 平台同步改进 | 162 | - |
| 3 平台同步改进 | 41 | - |

LTP 净增分合计约 `+4514`，说明优化并非个别测例偶然波动，而是多个基础子系统同时改善后的结果。

高价值性能与兼容性亮点包括：

- `epoll` 子系统整组打通，11 个 `epoll_*` case 在 4 平台全部通过，单族贡献约 `+1160` 分，其中 `epoll_ctl03` 单点贡献 `+1024`。
- `posix_fadvise03/_64`、`open11`、`splice07`、`copy_file_range02`、`select01`、`access01/access02`、`lseek02/lseek11`、`kill11`、`madvise02`、`statx01` 等高价值 case 均有明显提升。
- `iperf`、`netperf` 首次在 4 平台稳定跑通，说明 socket、poll/select、超时与缓冲语义不再只是“能跑通接口”，而是进入了可用于真实基准测试的状态。
- `lmbench` 与 `cyclictest` 的提升，说明调度、时间、文件系统与网络改动没有破坏性能路径，反而减少了大量行为偏差带来的测试损耗。

从架构无关性上看，各组合的 LTP 净增分分别为 `glibc-rv +1480`、`musl-rv +1174`、`glibc-la +1162`、`musl-la +1162`。`rv` 与 `la` 的差异较小，说明收益主要来自通用 syscall / VFS / IPC / net / mm 路径，而不是某个特定架构或 libc 的偶然适配。

### 测例支持

本项目当前的测例支持可以分为两类：一类是 LTP 主线回归，另一类是 `other` 类综合评分套件。前者体现 Linux 语义兼容性，后者体现网络、时延、文件系统与基础用户态生态的综合可用性。

在 LTP 方面，本轮改进覆盖了以下重点子系统：

| 子系统 | 新增/显著改善 case 数 | 净增分 |
| ------ | --------------------: | ----: |
| epoll | 11 | +1160 |
| fcntl / flock | 12 | +182 |
| fs_path（link/symlink/rename/mkdir/...） | 11 | +159 |
| pread / pwrite | 8 | +140 |
| net（socket/connect/accept/...） | 9 | +116 |
| chmod / chown | 7 | +89 |
| poll / select | 2 | +86 |
| cred / rlimit | 11 | +72 |
| mmap / mprotect | 4 | +40 |
| process / task | 5 | +37 |

这些改进说明本项目已经不再只依赖少量“定向修补”测例，而是在以下 16 个方向建立了较系统的兼容能力：

- `epoll`
- `fcntl`
- `fs_path`
- `net`
- `pread/pwrite`
- `posix_fadvise`
- `select/poll`
- `SysV shm`
- `xattr/utime`
- `mount/umount`
- `process`
- `time`
- `mmap/madvise`
- `copy_file_range`
- `brk`
- `权限与凭据管理`

在 `非LTP` 套件方面，当前具备如下支撑能力：

- `basic`：基础系统调用测试恢复满分，覆盖进程、文件、目录、管道、时间等最常见 Linux 用户态入口。
- `busybox` / `lua`：保持稳定通过，说明命令行工具链和脚本执行环境可持续工作。
- `iperf` / `netperf`：4 平台可稳定出分，反映了 TCP/UDP、监听、连接、缓冲与阻塞唤醒语义的完善。
- `lmbench`：可稳定运行，说明在 syscall、VFS、页缓存与调度路径上的长期性能回归风险可控。
- `cyclictest`：目前可稳定支持 `NO_STRESS` 计分段，能够产出时延数据；`STRESS` 段受单核 QEMU + 协作式调度模型限制，仍作为后续继续完善的方向。

总体来看，本项目的测例支持已经从“让单个用例不报错”提升为“让成体系的测例集稳定出分”。这既说明内核语义兼容性持续增强，也说明测试入口、运行环境、脚本组织和评分关键字输出已逐步工程化、可复用。
