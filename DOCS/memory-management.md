# 内存管理

阅读导航：

- [比较口径](#0-比较对象范围与证据口径)；[上游整体架构](#1-上游内存管理的整体架构)；[改动总览](#2-basehead-的改动总览)。
- [文件页缓存](#3-新增文件页缓存从缓存-elf-文件到缓存可映射物理页)；[为何需要两层缓存](#36-已有块缓存为什么还需要-pagecache)；[映射后端](#4-地址空间后端扩展)；[mmap 与回写](#5-mmapmunmap-与共享文件回写)。
- [ELF/TLS](#6-elf用户镜像与-tls-的改造)；[fork/COW/vfork](#7-forkcow-和-vfork)；[exec/exit](#8-exec-和-exit-的地址空间生命周期)。
- [堆与 brk](#9-地址布局与-brk-的实际变化)；[缺页策略](#10-缺页处理和用户内存访问策略)；[页表/TLB](#11-页表回收tlb-和指令同步)。
- [系统调用完成度](#12-内存系统调用扩展的实际完成度)；[System V shm](#13-system-v-共享内存的增量改造)；[回收与诊断](#14-内存压力处理与可观察性)。
- [复核清单](#15-实现状态和优先复核清单)；[文件和历史](#16-文件与历史证据索引)；[验证范围](#17-验证范围与后续验证矩阵)；[复现命令](#18-复现本文比较的方法)。

## 0. 比较对象、范围与证据口径

| 项目 | 本次采用的值 |
| --- | --- |
| 用户指定的上游标识 | `main.f3950798430c9573d702bf2e1f9456f985e2200f` |
| 对应的本地 Git 提交 | `c0e82013acde7acfc92b3b832c8b98b6a610b14f`，下文简称 **BASE** |
| 基线提交说明 | `main.f3950798430c9573d702bf2e1f9456f985e2200f` |
| 分析目标 | 当前 `main` 的 `28bb3eabca9fa9ab5810f8b1777fa1ce945efa1e`，下文简称 **HEAD** |
| 分析日期 | 2026-11-14 |
| 分析方法 | `git show BASE:path`、`git diff BASE HEAD`、忽略空白的差异复核、当前调用点检索、两个交叉目标的 Cargo feature 树检查 |

注意：`f395079…` 在本仓库里不是可以直接读取的 Git 对象；这里根据**完整提交说明的精确匹配**定位到 `c0e8201`，并确认它是 HEAD 的祖先。全文“上游”指该本地基线的代码树，不代表重新抓取了远端 `starry-next` 最新版。

本次内存管理范围包括：

- 物理页与内核堆分配、用户地址空间、页表和虚拟内存区域（下文简称 VMA）。
- 匿名映射、共享页、文件映射、页缓存、缺页与权限处理。
- ELF、用户栈、堆、TLS 初始化，以及 fork、vfork、exec、exit 中的地址空间生命周期。
- `brk/mmap/munmap/mprotect/msync/madvise/mincore/mlock` 和 System V 共享内存。
- 与上述路径直接相关的跨核 TLB 失效、指令同步、回收和诊断接口。

不展开通用调度、驱动和文件系统全部实现；只分析它们与内存管理交汇的部分。没有修改内核或第三方依赖，没有运行 QEMU 用例。因此下文“实现了某路径”是静态代码结论，**不等于已证明双架构测试通过，也不提供未经实测的性能提升比例**。“本仓库改动”描述 BASE→HEAD 净变化，不将合并引入的代码自动归为某一个人的独立实现。

文中的源码链接指向 HEAD 文件，并以 `#L行号` 标记位置；查看上游同名实现应使用第 18 节的 `git show` 命令，不能直接用 HEAD 行号代替 BASE 行号。

## 1. 上游内存管理的整体架构

### 1.1 分层关系

上游并非只有一个 `mm.rs`。它采用“Starry 提供进程与系统调用语义，ArceOS 提供地址空间与分配机制，页表库落实架构页表”的分层结构。

```mermaid
flowchart TD
    A[用户程序 / libc] --> B[系统调用分发 src/syscall.rs]
    B --> C[starry-api: brk / mmap / mprotect / shm / clone / execve]
    C --> D[ProcessData: Arc Mutex AddrSpace + heap_top / rlim]
    E[starry-core mm: ELF / 栈 / 堆 / trampoline] --> D
    F[CPU 缺页异常] --> G[src/mm.rs: 用户访问与栈限制检查]
    G --> D
    D --> H[axmm AddrSpace]
    H --> I[MemorySet + MemoryArea: VMA 与权限]
    I --> J[Backend: Linear / Alloc / Shared]
    H --> K[axhal PageTable / PagingHandlerImpl]
    J --> K
    K --> L[page_table_multiarch + page_table_entry]
    J --> M[axalloc: 页分配器 + 字节分配器]
    K --> M
    L --> N[RISC-V Sv39 / LoongArch 四级页表 + TLB]
```

| 层次 | 上游职责 | 代码入口（HEAD 对应路径） |
| --- | --- | --- |
| 启动与物理内存发现 | 从平台内存区域筛出 FREE 区，初始化分配器，再初始化内核地址空间 | [axruntime](../arceos/modules/axruntime/src/lib.rs#L291)、[axhal paging](../arceos/modules/axhal/src/paging.rs#L1) |
| 全局内存分配 | Rust 动态对象按字节分配；用户页、页表页等按页分配并记录用途 | [axalloc](../arceos/modules/axalloc/src/lib.rs#L100) |
| 虚拟地址空间 | 管理地址边界、VMA 集合和页表，提供映射、撤销、权限、复制、缺页处理 | [AddrSpace](../arceos/modules/axmm/src/aspace.rs#L19) |
| 用户镜像构造 | ELF 段、动态解释器、启动参数栈、堆、信号 trampoline | [core mm](../core/src/mm.rs#L191) |
| 进程资源所有权 | 由 `ProcessData.aspace` 持有地址空间；线程通过进程访问它 | [ProcessData](../core/src/task.rs#L277) |
| Linux 接口语义 | 参数检查、fd→文件解析、映射选择、IPC 管理 | [mmap](../api/src/imp/mm/mmap.rs#L586)、[shm](../api/src/imp/ipc/shm.rs#L607) |
| 异常适配 | 把 CPU 访问异常转成通用 `MappingFlags`，再交给地址空间修复或报错 | [用户缺页入口](../src/mm.rs#L18) |

### 1.2 物理页和内核堆：上游已经具备的机制

`axruntime::init_allocator()` 遍历 `axhal::mem::memory_regions()`，选择最大的 FREE 区域调用 `axalloc::global_init()`；其他 FREE 区域通过 `global_add_memory()` 补充。它使用内核直接映射地址访问物理内存。

`GlobalAllocator` 有两类分配器：

```rust
pub struct GlobalAllocator {
    balloc: SpinNoIrq<DefaultByteAllocator>,
    palloc: SpinNoIrq<BitmapPageAllocator<PAGE_SIZE>>,
    stats: SpinNoIrq<UsageStats>,
}
```

- `palloc` 以 4 KiB 为基础单位分配连续页。
- `balloc` 供 `Vec/Box/Arc/String` 等使用；不够时向页分配器申请更多页扩展自身。
- 根工作区选择 `alloc-slab`，所以本项目使用 slab 字节分配器；代码虽也支持 buddy/TLSF，不能据此说项目默认使用它们。
- `UsageKind::{RustHeap, UserMem, PageTable, Dma}` 区分用途。
- 用户页分配经过 `axmm::backend::alloc_frame()`，页表页分配经过 `axhal::paging::PagingHandlerImpl`，两者最终使用同一个全局页分配器。

**归属结论：分配器、用途统计和两级分配结构来自上游。HEAD 相对 BASE 没有修改 `arceos/modules/axalloc/` 的实现。**

### 1.3 地址空间、VMA 和页表分别管理什么

上游 `AddrSpace` 的核心字段已经是：

```rust
pub struct AddrSpace {
    va_range: VirtAddrRange,
    areas: MemorySet<Backend>,
    pt: PageTable,
}
```

三者不能混淆：

1. `va_range`：整个地址空间允许的虚拟地址区间。
2. `areas`：哪些区间具有某种语义、权限和分配后端。存在 VMA 不代表该区间的物理页已经分配。
3. `pt`：CPU 实际使用的虚实地址翻译。lazy VMA 可以暂时没有 PTE。

上游已经提供 `new_empty/validate_region/find_free_area/map_linear/map_alloc/map_shared/unmap/protect/populate_area/handle_page_fault/try_clone`。VMA 的查找、切割、保护等基础组织来自 `memory_set::MemorySet`；不是本仓库新写了一套 VMA 树。

页表适配层把 `PageTable` 解析成 RISC-V 的 `Sv39PageTable<PagingHandlerImpl>` 或 LoongArch 的 `LA64PageTable<PagingHandlerImpl>`，后者 `LEVELS=4`。`MappingFlags` 是通用权限，PTE 库负责翻译成架构位。

从用户指令到页表、缺页和 Backend 的逐步执行过程，另见 [地址访问流程与 Backend](address-access.md)。该文专门区分硬件普通访问路径与内核映射管理路径。

### 1.4 上游的三种映射后端

| 后端 | 物理页来源和所有权 | 建立映射时的行为 | 典型用途 |
| --- | --- | --- | --- |
| `Linear { pa_va_offset, align }` | 外部提供，不由该 VMA 分配 | 按固定 VA−PA 偏移建页表 | 内核直接映射、信号 trampoline |
| `Alloc { populate, align }` | 全局页分配器分配，撤销时释放或减少引用 | `populate=true` 立即分配；`false` 缺页时分配零页 | 用户私有内存、匿名 mmap、ELF/堆栈 |
| `Shared { pages: Arc<SharedPages> }` | `SharedPages` 持有一组帧，最后一个 Arc 释放时回收 | 新建时集中分配，复用时把同一组帧映射到另一地址空间 | 共享匿名映射、System V shm |

`SharedPages::Drop` 调用 `dealloc_frame()`。撤销某个共享映射主要移除 PTE，不等同于立刻释放共享数据页。上游已经有 `map_shared(source: Option<Arc<SharedPages>>)`，因此“支持共享物理页”本身不是 HEAD 新增能力。

### 1.5 上游用户空间布局

以下数值在 BASE 的 `config/src/riscv64.rs` 和 `loongarch64.rs` 相同：

| 对象 | 上游配置 | 含义 |
| --- | --- | --- |
| 用户空间下界 | `0x1000` | 排除第 0 页 |
| 用户空间大小 | `0x3f_ffff_f000` | 上界为 `0x40_0000_0000`，区间右开 |
| 用户解释器基址 | `0x0400_0000` | 动态链接器映射基址 |
| 堆基址 | `0x4000_0000` | `brk` 使用的固定堆区 |
| 堆大小 | `0x1_0000`，64 KiB | 上游加载时预先分配 |
| 信号 trampoline | `0x4001_0000` | 映射到内核已有的 trampoline 物理页 |
| 用户栈顶 | `0x4_0000_0000` | 栈向低地址使用 |
| 用户栈大小 | `0x8_0000`，512 KiB | 初始创建整段栈 VMA |
| 内核任务栈 | `0x40000`，256 KiB | 与用户栈不同 |

RISC-V 的 `copy_from_kernel()` 复制高地址内核页表映射到用户页表；LoongArch 使用 PGDL/PGDH 分离用户/内核页表，不复制这部分。这个架构差异在上游已经存在。

### 1.6 上游 ELF、栈和堆的创建过程

调用链：`run_user_app/sys_execve → load_user_app → map_elf → AddrSpace::map_alloc/write`。

上游的 `map_elf()` 遍历 `PT_LOAD`，对每段先 `map_alloc(..., populate=true)`，再从完整 ELF 文件字节中取出 `filesz` 数据，调用 `AddrSpace::write()` 拷贝；零初始化保留 `memsz-filesz` 的 BSS。动态解释器也沿同一路径加载。

上游另有 `CACHED_ELF: RwLock<BTreeMap<usize, Arc<ElfFile>>>`：以解析后的目录项指针为键，`insert_elf_cache()` 读取整文件并 `.leak()`，保存解析结果。这只是**整文件/解析对象缓存**；每次用户映射仍分配私有页并拷贝，不是多个进程共享物理 text 页的文件页缓存。

启动栈由 `app_stack_region()` 放入 argv/envp/auxv，栈和 64 KiB 堆都以 `populate=true` 建立。上游没有 HEAD 中的 `PT_TLS` 初始映像和 pre-TCB/DTV 构造逻辑。

### 1.7 上游缺页、用户指针和地址空间复制

上游缺页流程：

```text
架构 trap
  → src/mm.rs::handle_page_fault
      仅允许用户异常或 ACCESSING_USER_MEM 上下文
      → 用户栈区内检查 RLIMIT_STACK
      → ProcessData.aspace.lock().handle_page_fault
          地址必须属于 va_range
          地址必须有 VMA，且 VMA 权限满足访问
          → COW 分支（若 feature 启用）或后端按需分配
      → 不能处理则给进程发送 SIGSEGV
```

用户指针层原本就有 `check_region_access → populate_area → 读取/写入用户指针`，以及 `access_user_memory()` 的 per-CPU 标记。它把合法 lazy 页补齐，也能在 COW 启用时为写入拆分共享页。

上游 `try_clone()` 已经包含两套条件编译路径：

- 无 `cow`：为私有分配区复制已存在的页内容。
- 有 `cow`：增加帧引用计数，将父子页表都降为只读，写缺页时按引用数恢复写权限或复制整页。

`frameinfo.rs` 以物理页号索引 `AtomicUsize` 引用计数表，`alloc_frame()` 增加初始引用，`dealloc_frame()` 用 `fetch_sub` 的**旧值**判断是否是最后一个引用。此结构和主要 COW 算法已经在 BASE 存在。

但 **BASE 的默认 Cargo 依赖只为 RISC-V 等目标开启 `copy-from`，没有开启 `cow`**；BASE 的 `axmm` 默认 feature 也为空。因此“源码提供了 COW”与“比赛默认构建使用 COW”是两个结论。HEAD 新增了启用和后续修正，见第 7 节。

### 1.8 上游系统调用能力的边界

| 接口 | BASE 行为 |
| --- | --- |
| `brk` | 只在固定 64 KiB 堆范围内更新 `heap_top`，不动态建 VMA |
| 私有匿名 mmap | `Alloc(populate=false)`，按需零页 |
| 共享匿名 mmap | `SharedPages` |
| 文件 mmap | 用 `fd > 0` 判断文件预填充，读文件到临时 Vec 再拷入映射；对可写文件映射只警告，不提供回写闭环 |
| `munmap` | 撤销映射，再刷新本地 TLB |
| `mprotect` | `populate_area` 后修改区域权限；增长方向标志仍 TODO |
| `madvise` / `msync` | 输出日志并直接成功，基本为空实现 |
| System V shm | 已有 `shmget/shmat/shmctl/shmdt` 和全局管理表，不是 HEAD 从零增加 |
| `execve` | 先清空原用户区再加载；加载失败时原程序镜像已被拆除；多线程返回 EAGAIN |

## 2. BASE→HEAD 的改动总览

阅读顺序是“后端机制 → 文件缓存 → Linux 接口 → 生命周期 → 架构一致性”。

| 方向 | 净变化 | 主要代码 |
| --- | --- | --- |
| 文件页缓存 | 新增按文件身份和页号缓存物理帧、预读、失效及写者跟踪 | `core/src/page_cache.rs`（新增） |
| 映射后端 | `Alloc` 增加 `PageFiller`；新增 `FileCache/FileCacheShared` | `axmm/src/backend/{mod,alloc,filecache}.rs` |
| ELF 加载 | 移除 CACHED_ELF；读头解析、选择性共享只读段、私有数据段、TLS 初始化 | `core/src/mm.rs` |
| COW 与 fork | RISC-V 默认启用 COW；保留 filler、继承重定位后页；增加跨核失效；LA 有条件编译的转换锁 | `core/Cargo.toml`、`aspace.rs`、`cow_arch.rs` |
| 共享文件映射 | 新增映射登记、显式回写、部分撤销拆分、fork/exit 配套 | `api/src/imp/mm/mmap.rs`、`task/{clone,exit}.rs` |
| 系统调用 | `madvise/msync` 从空实现扩展；新增 mincore、mlock、NUMA 最小接口等 | `mmap.rs`、`src/syscall.rs` |
| 布局与堆 | 堆移至 0x50000000，容量变为 64 MiB，解释器移至 0x20000000，堆改 lazy | `config/src/{riscv64,loongarch64}.rs`、`brk.rs` |
| 缺页策略 | 内核访问用户页兜底、权限放宽、无 VMA 自动补页、不可恢复异常直接退出 | `src/mm.rs`、`aspace.rs`、`backend/alloc.rs` |
| exec 事务 | 新地址空间加载成功再切换，等待兄弟线程静止，再全核失效和释放旧空间 | `api/src/imp/task/execve.rs` |
| 页表和架构 | 叶级页表释放修复、LA D 位/ASID 修正、RV RFENCE、LA IPI+ACK | `vendor/page_table_*`、`axhal` |
| shm 兼容 | ABI 布局、权限/限制、统计、fork 挂接继承、LA 对齐适配 | `api/src/imp/ipc/shm.rs` |
| 内存压力与诊断 | tmpfs 截断回收、回退约束、VMA/异常信息和缓存写者诊断 | `core/src/vfs/tmp.rs`、`clone.rs` 等 |

这些扩展没有更换 `AddrSpace + MemorySet + PageTable` 的主干，也没有重写 slab/bitmap 分配器。

## 3. 新增文件页缓存：从“缓存 ELF 文件”到“缓存可映射物理页”

### 3.1 数据结构与访问路径

新增 [FilePageCache](../core/src/page_cache.rs#L41)：

```text
FILE_PAGE_CACHE: (device, inode, generation) → Arc<FilePageCache>
FilePageCache.pages: page_index → PhysAddr
generation = metadata.ctime.as_nanos() as u64
```

缓存保存 `size`、诊断路径和 `read_page` 闭包。闭包捕获已解析 `Location`，每次创建轻量文件对象并 `read_at`，避免持有全局 `FS_CONTEXT` 做缺页 I/O。

`get_page(file_offset, align)` → `populate(page_idx)` → 全局帧分配 → 读文件填入 → 返回物理帧。首次真正映射时才为该进程安装 PTE；另一个进程可通过同一 provider 获取同一物理帧。

`FilePageCache::read_bytes()` 提供跨页读取，供 ELF 头、数据段和 TLS 初始映像使用。这是消费页缓存数据的接口，不代表这些数据段最终都共享物理页。

### 3.2 预读有两个粒度

- [get_page](../core/src/page_cache.rs#L181) 请求一页时，还尝试填入后续最多 32 页，受文件大小限制。
- [prefetch](../core/src/page_cache.rs#L113) 是全文件预热，每批最多 128 页，即 512 KiB 临时读取，再分发到各帧。
- 私有只读文件 mmap 的缓存首次使用路径会调用 `prefetch()`（`mmap.rs:748`）；ELF 主程序加载没有无条件全文件 prefetch。

因此这里有两个独立维度：**物理缓存页可以提前读取，进程 PTE 仍然可以按需建立**。不能把所有路径描述成“只读取实际访问的页”。

### 3.3 并发锁与死锁规避

[populate](../core/src/page_cache.rs#L84) 使用双阶段逻辑：短暂锁住 `pages` 查询 → 释放锁 → 分配和 I/O → 重加锁检查并发赢家并插入。这样避免持有页表项缓存锁进入文件锁，与映射回写的文件锁路径形成 ABBA。

[invalidate_file_page_cache](../core/src/page_cache.rs#L366) 只从全局注册表删除同一 `(device,inode)` 的所有 generation；不同时持有全局注册表写锁和每文件页锁。已经建立的映射通过 Arc 保持原 provider。

### 3.4 文件修改与缓存失效衔接

[ACTIVE_FILE_WRITES](../core/src/page_cache.rs#L205) 按文件身份统计活跃写者，还记录 pid/tid、操作类型、路径和嵌套计数。`get_or_create_file_cache()` 发现写者后 `yield_now()`，等待静止，并在注册缓存前再检查。

写入路径的连接点包括：

| 路径 | 处理 |
| --- | --- |
| [File 写操作包装](../api/src/file/fs.rs#L260) | begin → 写入/调整大小 → 成功后 invalidate → end |
| [O_TRUNC](../api/src/imp/fs/fd_ops.rs#L218) | 对截断过程跟踪并失效 |
| [truncate](../api/src/imp/fs/io.rs#L385) | 同上 |
| [共享映射回写](../api/src/imp/mm/mmap.rs#L236) | 写回文件时跟踪并失效 |
| unlink/rename 的相关分支 | 在 `api/src/imp/fs/ctl.rs` 对相关 inode 失效 |

额外针对 `/work/tgoskits/target/` 和 `/work/macrocheck-target/` 下的可变构建产物绕过全局文件页缓存，降低复用旧产物的风险。这是明确的场景适配，不是通用的文件版本快照机制。

### 3.5 当前缓存生命周期的限制

代码直接注明无 eviction，且没有 `Drop` 逐帧释放 `FilePageCache.pages`。清空注册表或释放 provider 元数据，不会自动把表中 `PhysAddr` 代表的帧归还分配器。

此外 `populate()` 并发重复填充发现赢家时明确“使用已有帧，泄漏新帧”；`prefetch()` 遇到已有页同样没有回收多申请帧。因此它是偏向常驻、复用和吞吐的实现，**尚不是可在长期内存压力下闭环回收的通用页缓存**。generation/写者跟踪也不把已经存在的 provider 冻结成文件快照。

### 3.6 已有块缓存，为什么还需要 PageCache？



#### 3.6.1 本项目实际有两层，缓存的对象不同

当前 ext4 路径已经使用 lwext4 的 `ext4_bcache`。[文件系统初始化](../vendor/lwext4_rust/src/fs.rs#L47) 按超级块里的逻辑块大小创建缓存，再绑定到设备；[ext4_block_get](../vendor/lwext4_rust/c/lwext4/src/ext4_blockdev.c#L244) 命中有效缓存时不读取设备，未命中才加载数据。

| 比较项 | lwext4 的 ext4_bcache | 本项目的 FilePageCache |
| --- | --- | --- |
| 查找问题 | 这个文件系统逻辑块是否在内存里？ | 这个文件的某个页是否已有可复用物理帧？ |
| 定位 | 每套 bcache 内按逻辑块号 LBA 查找 | 文件身份 `(device,inode,generation)`，再按文件内页号查找 |
| 内容 | 文件数据块，以及 inode、位图等元数据块 | 文件内容，不缓存 inode/位图等原始文件系统结构 |
| 缓冲形式 | lwext4 管理的块缓冲，随缓存引用和淘汰规则使用 | `PhysAddr` 指向的数据帧，供 FileCache 后端安装 PTE |
| 主要服务对象 | 文件系统的块访问 | ELF 加载、部分私有文件 mmap 和按需映射 |
| 生命周期 | 有脏标记、回写和淘汰 | 当前常驻策略，尚缺少完整帧回收闭环 |

这两层在 ext4 文件缓存缺失路径中的关系是：

```text
用户执行/访问 FileCache 映射，触发缺页
    ↓
FilePageCache 按文件页号查找物理帧
    ├─ 目标页已缓存 → 取得已有帧，安装到该进程页表
    └─ 目标页未缓存
          ↓ 申请页帧，执行文件 read_at
        ext4 解析文件偏移对应的逻辑块
          ↓
        ext4_bcache 查找逻辑块
          ├─ 命中 → 从块缓冲复制数据到页帧
          └─ 未命中 → 读取块设备，再复制数据到页帧
```

这里“目标页命中”只说明该页不必再次读取；`get_page()` 的预读还可能加载其他尚未缓存的页。tmpfs 文件不走上述磁盘块路径，这张图专指当前 ext4 普通文件的数据读取。

#### 3.6.2 只有块缓存，仍可能为每个进程复制一份内容

以多个进程加载同一可共享只读段为例。如果每次都走“为进程申请私有页，再读文件拷入”的路径，即使磁盘块全部缓存命中，仍要做：

```text
ext4 块缓存中的数据
    ├─ 文件系统读取 + 拷贝 → 进程 A 的私有物理页
    ├─ 文件系统读取 + 拷贝 → 进程 B 的私有物理页
    └─ 文件系统读取 + 拷贝 → 进程 C 的私有物理页
```

底层缓存省掉了重复设备 I/O，但文件偏移解析、相关锁操作、拷贝以及每个进程的数据页分配仍然存在。[read_block_buffered](../vendor/lwext4_rust/src/inode/file.rs#L103) 就有明确的拷贝动作：

```rust
ext4_block_get(bdev, &mut block, fblock).context("ext4_block_get")?;
// ……取得块缓冲并检查范围……
dst_buf.copy_from_slice(&src[block_off..block_off + dst_buf.len()]);
```

有文件页缓存后，[populate](../core/src/page_cache.rs#L84) 可以返回已经保存的物理地址；[FileCache 缺页后端](../arceos/modules/axmm/src/backend/filecache.rs#L153) 用该地址直接建立映射：

```rust
let frame = match provider.get_page(foff_page, align) {
    Some(frame) => frame,
    None => return false,
};
pt.map(vaddr, frame, align, flags);
```

以上为突出调用关系的代码片段，省略了周围的日志、引用计数和映射结果处理。

其结果是：

```text
ext4 块缓存 → 首次读取/复制 → 文件页缓存物理页 P0、P1
                                      ↑
              A 的 PTE ────────────────┤
              B 的 PTE ────────────────┤
              C 的 PTE ────────────────┘
```

假设只计算已触及的两个 4 KiB 只读页：三个进程各持有一份，需要 24 KiB 进程数据页；都映射同一组缓存帧时，只需 8 KiB 文件页缓存数据。两种情况都还可能占用底层块缓存，也都需要各自页表及其他管理结构。这是机制示例，不是本项目的性能实测。

该收益仅适用于实际选择 FileCache、文件身份匹配且内容可共享的路径。可写 ELF 段、缓存旁路或私有 filler 回退仍可能分配私有页；LA 的 ELF RX 回退和 mmap 路由差异见第 6.2 节。

#### 3.6.3 为什么不直接把块缓存缓冲区映射给用户？

当前 lwext4 块缓存的接口是“取得块缓冲、读取/修改、释放本次块引用”，不是“把受用户页表持有的页帧交给地址空间”。例如 `read_block_buffered()` 在拷贝后调用 `ext4_block_set()` 释放本次块引用；缓存满时 [shake](../vendor/lwext4_rust/c/lwext4/src/ext4_blockdev.c#L186) 会挑选可淘汰缓冲、必要时刷脏，再释放它。

直接映射这些缓冲需要额外解决：

- **页粒度和对齐**：文件系统块大小不必等于 CPU 页大小；即使都为 4 KiB，也不能仅凭长度相同认定缓冲按页对齐、可直接交给 PTE。
- **生命周期**：用户 PTE 仍指向缓冲时，块缓存不能淘汰或复用那块内存，需要由映射参与的 pin/引用协议。
- **文件语义和权限**：必须正确关联文件页、文件偏移与块位置，处理 EOF/空洞及私有写入，不能让用户直接改共享文件原始块或暴露元数据。
- **回写与失效**：要衔接用户写入、块脏状态、文件修改和撤销映射，不能只把一个缓存地址转换成物理地址。

本项目用 `FilePageProvider → PhysAddr → FileCache 后端` 建立了单独的文件页/映射边界，避免把 lwext4 缓冲对象的使用规则直接交给用户地址空间。理论上可以继续设计统一缓存或共享底层页，但那需要调整上述接口和所有权协议；不是删掉 PageCache 就能等价完成。

## 4. 地址空间后端扩展

### 4.1 Alloc 增加 PageFiller

[PageFiller](../arceos/modules/axmm/src/backend/mod.rs#L49) 的定义是：

```rust
pub type PageFiller = Arc<dyn Fn(VirtAddr, &mut [u8]) + Send + Sync>;
```
> PageFiller 就是：内核申请到一张新物理页后，用来填写这一页内容的函数。

`Backend::Alloc` 多了 `page_filler: Option<PageFiller>`，`AddrSpace` 多了 [map_alloc_with_filler](../arceos/modules/axmm/src/aspace.rs#L227)。缺页分配私有帧后可调用文件回调填充，不再只能分配全零页。

`try_clone()` 克隆这份闭包，保证尚未触碰的文件私有页在 fork 后仍有数据来源；`MADV_DONTNEED` 重建区域时同样保留 filler。该设计复用了上游私有页的回收和 COW 机制。

但 `map_alloc(populate=true)` 的立即分配路径本身不调用 filler；当前 mmap 对私有文件分支仍保留 `populate=true`，由 syscall 尾部主动读文件、`aspace.write()` 完成首次填充。**有 filler 不等于当前所有私有文件 mmap 都是 lazy。**

### 4.2 FileCache：共享缓存帧，允许写时复制

新增 [FileCache 后端](../arceos/modules/axmm/src/backend/filecache.rs#L1)，通过 `FilePageProvider` 接口解耦 axmm 与 VFS。

它记录 `provider/start/file_offset/align/debug_name`，按 `fault_va-start+file_offset` 定位文件页；建立 VMA 时不立即建 PTE，缺页时才请求帧。普通 FileCache 会移除 WRITE，必要时补 READ。

启用 COW 时，缓存持有初始帧引用，进程映射另加一个引用。之后发生写入可复制成私有页，避免污染所有进程共用的文件缓存。这也是动态链接器重定位后还要正确继承已映射页的原因。

撤销路径减少映射引用，缓存页继续常驻；若它已是 COW 私有副本，当前撤销仅 `dec_ref`，没有在降为零时真正归还帧，代码也明确标注该泄漏。

### 4.3 FileCacheShared：后端存在，主 syscall 尚未接入

新增 [map_filecache_shared](../arceos/modules/axmm/src/aspace.rs#L330) 和 `Backend::FileCacheShared`，缺页直接保留共享可写权限，不增加私有 COW 映射引用。

但当前仓库搜索不到 syscall/ELF 对 `map_filecache_shared()` 的实际调用；`mmap(MAP_SHARED)` 仍走 `map_shared()`。该后端也没有自己的脏页和回写管理。因此准确归属是：**新增可写共享文件缓存映射的底层接口，但还未替代当前共享文件 syscall 的实现。**

### 4.4 populate、protect 与诊断接口适配

[populate_area](../arceos/modules/axmm/src/aspace.rs#L376) 把 FileCache/FileCacheShared 纳入补页范围；`protect_filecache()` 对已驻留页改权限，跳过空洞，并增加架构同步钩子。不过 `AddrSpace::protect()` 仍先调用 `populate_area()`，所以通过这个公开接口的 mprotect 仍可能把整段 lazy 映射补齐。

新增 `is_page_resident()` 查询 PTE，供 mincore 使用；`describe_vaddr()` 输出区域边界、权限、后端类型、区域内偏移及文件名，供异常日志定位。它们改善可观察性，不改变分配算法。

## 5. mmap、munmap 与共享文件回写

### 5.1 mmap 的参数与选址变化

[sys_mmap](../api/src/imp/mm/mmap.rs#L586) 相比 BASE：

1. 增加缺失 PRIVATE/SHARED 映射类型的 EINVAL 检查。
2. 文件预填充判断由 `fd > 0` 改成 `fd >= 0`，覆盖 fd 0。
3. 对 pipe/socket/unix socket/directory 映射返回 EACCES；对文件检查读权限、偏移非负及 4 KiB 对齐。
4. 默认 `addr==0` 从 `USER_HEAP_BASE+USER_HEAP_SIZE` 开始找空洞，当前为 `0x5400_0000`，不再从 `0x1000` 优先分配。非零 hint 失败仍可回退低地址搜索。
5. 增加 `MAP_LOCKED` 区间登记。

当前仍用 `from_bits_truncate()` 丢弃未知标志，没有全面校验所有 mmap 参数；固定映射地址仍先向下对齐，长度和地址相加也并非全部使用 checked arithmetic。文件权限检查中 `contains(SHARED | SHARED_VALIDATE)` 的组合是否覆盖普通 MAP_SHARED 需要单独测试，不能仅因存在检查代码就认定完整。

### 5.2 当前实际路由表

| mmap 类型 | HEAD 选择 | 数据加载和共享行为 |
| --- | --- | --- |
| PRIVATE+ANONYMOUS | `Alloc`，通常 `populate=false` | 按需零页，RISC-V fork 可走 COW |
| SHARED+ANONYMOUS | `SharedPages` | 直接分配和映射，fork 复用同一组帧 |
| PRIVATE 文件，只读、路径可解析、非指定可变目录 | `FileCache`；失败回退 | 新缓存可能先全文件预热；PTE 按需；相同 provider 复用物理帧 |
| PRIVATE 文件，可写或缓存旁路/失败 | `Alloc+PageFiller` | 当前首次仍预分配并主动拷入文件数据，filler 为后续补页保留文件来源 |
| SHARED 文件，只读 | `SharedPages`，可按完整范围键复用 | 缓存键含 device/inode/generation/offset/length/page_size |
| SHARED 文件，可写 | 新 `SharedPages`，登记 `SharedFileMapping` | 初始文件数据拷入；经 msync/munmap/exit 显式回写；独立 mmap 不统一复用可写帧 |

这里有**两个不同缓存**：第 3 节逐文件逐页的 `FILE_PAGE_CACHE`，以及 `mmap.rs` 中保存 `Weak<SharedPages>` 的 `SHARED_FILE_PAGE_CACHE`。后者只有完全匹配的范围键才复用；前者按页号提供帧，不能混作一套机制。

### 5.3 共享文件映射登记表

新增 [SharedFileMapping](../api/src/imp/mm/mmap.rs#L60)：

```rust
struct SharedFileMapping {
    start: usize,
    end: usize,
    file_offset: u64,
    page_size: PageSize,
    writable: bool,
    file: Arc<Mutex<axfs_ng::File<RawMutex>>>,
}
```

`SHARED_FILE_MAPPINGS` 是 `Pid → Vec<SharedFileMapping>`。保存 Arc 文件句柄让用户关闭 fd 后仍能回写。新增 `clone_process_file_mappings()` 在非线程 clone 后复制登记，退出时清理。

### 5.4 msync 从空实现变成显式同步路径

[sys_msync](../api/src/imp/mm/mmap.rs#L1150) 新增：页对齐检查、标志检查、连续 VMA 覆盖检查、与 mlock 区间冲突检查；`MS_SYNC|MS_ASYNC` 同时出现返回 EINVAL。

- 普通同步：把映射范围按物理页读取到 Vec，再 `write_at()` 写回文件；`MS_SYNC` 额外 `file.sync(false)`。
- `MS_INVALIDATE`：从文件读回，覆盖相应映射。
- 与 mlock 相交且请求 invalidate：返回 EBUSY。
- 校验时把保留堆区中超过当前 `heap_top` 的部分视为未映射，针对代码注释中提到的 `msync03` 场景。

读写循环补足短 I/O，并在写回时执行缓存失效。`MS_ASYNC` 没有独立的后台回写队列：它也同步执行复制和文件写操作，只是不额外调用持久化 sync。

### 5.5 munmap 和 exit 的配套

`munmap` 先回写相交范围，再撤销 VMA；登记表按左侧剩余段、右侧剩余段拆分，右段 `file_offset` 随起点偏移。还裁剪 mlock、dontdump、dodump 和 wipe-on-fork 标记区间。

[exit 的两条架构路径](../api/src/imp/task/exit.rs#L165) 都在清理前尝试回写；RISC-V 路径在约第 302 行执行同样操作。fork 在 [clone.rs](../api/src/imp/task/clone.rs#L383) 继承登记。

### 5.6 不能由这些代码推导出的能力

- 可写文件的两个独立 MAP_SHARED 调用并不统一共享同一物理页，不能保证无需 msync 的即时可见性；fork 继承 SharedPages 是另一种情况。
- 没有 PTE dirty 位驱动的细粒度脏页跟踪，回写按登记范围拷贝，可能把未修改内容也写回。
- invalidate 以文件内容覆盖内存，没有完整的脏页冲突处理。
- `MAP_FIXED` 的内部 `aspace.unmap()` 没走 `sys_munmap()` 回写/登记拆分路径。
- `execve` 没有调用 `clear_process_file_mappings()` 或回写旧文件登记，也未清理全部内存策略元数据。旧地址空间销毁后，按 PID 保存的旧登记可能留存。这是当前静态调用链暴露的待复核点。

因此这是从“读文件副本且无回写”到“带生命周期管理的显式共享映射回写”的扩展，尚不能概括为完整 Linux 文件页缓存一致性。

## 6. ELF、用户镜像与 TLS 的改造

### 6.1 主程序和解释器按头部解析

[load_user_app](../core/src/mm.rs#L321) 先选缓存或直接文件 reader，只读取 `min(file_size,65536)` 字节用于 ELF 头和 program header 解析。解释器有独立缓存和同样的头部读取流程。

这替代了上游 `CACHED_ELF + read(path) + leak()` 的整体文件缓存。移除 `src/main.rs` 中旧预缓存调用后，不再依赖那份永久借用的 ElfFile 对象。当前 ELF 解析仍依赖所需头信息落在 64 KiB 缓冲区中，不是任意布局的完整流式解析器。

### 6.2 PT_LOAD 段的策略

[map_elf](../core/src/mm.rs#L237) 仅在以下条件全部满足时使用 FileCache：

```text
段不含 WRITE
存在 cache
filesz > 0 且 filesz == memsz
架构 user_elf_segment_uses_filecache(flags) 允许
```

其他段先 `map_alloc(populate=true)` 零初始化，再通过选定 reader 读取 `filesz` 字节并写入；因此 BSS 尾部保持零。这里的“数据段读取使用缓存”不等于“数据段映射共享缓存帧”。

架构策略尤其重要：

| 入口 | RISC-V | LoongArch |
| --- | --- | --- |
| 主程序/解释器 `map_elf` 的段选择 | 架构钩子返回 true；符合上述条件的 RX/RO 段可走缓存 | [钩子](../arceos/modules/axhal/src/arch/loongarch64/mod.rs#L244) 排除 EXECUTE 和 WRITE，RX 仍走私有拷贝 |
| 动态链接器通过 sys_mmap 映射的只读 `.so` 区域 | 可走 FileCache | mmap 分支未调用上述 ELF 钩子，所以 RX mmap 仍可能走 FileCache |

不能把 LA 的 ELF RX 回退误写成“LA 完全不使用可执行文件缓存页”。

### 6.3 TLS 是明确新增的用户镜像能力

上游 `load_user_app()` 返回 `(entry,sp)`；HEAD 返回 `(entry,sp,tp)`，并增加 [PT_TLS 初始化](../core/src/mm.rs#L464)。

- 读取 PT_TLS 的 `memsz/filesz/align`，对齐至少 16 字节。
- RISC-V/LoongArch 预留 `0x8000` 字节 pre-TCB 区域。
- 为 `tcbhead_t` 预留 16 字节，为 DTV 数据预留 48 字节，设置初始模块指针和 generation。
- 申请用户可读写区域，复制 TLS 初始字节，保留零初始化尾部。
- [entry.rs](../src/entry.rs#L30) 和 `sys_execve()` 把返回的 tp 传入新 `UspaceContext`；两架构 context 构造函数也增加 tp 参数。

目的在于支持 glibc 启动时访问 tp 前方的 pthread descriptor/TCB/DTV。它不等于完整实现动态 TLS 模块扩展器，映射和写入的一些错误还被 `let _ = ...` 忽略。

### 6.4 用户栈与堆

用户栈仍为 512 KiB、`populate=true`；参数和 auxv 构造机制沿用上游。函数末尾重复写同一份 stack_data 的代码上游就存在，不能归为新增优化。

堆从立即分配改为 `populate=false`。当前 64 MiB 堆 VMA 建立时不必为全部页分配物理内存，实际访问时再补页；这是一处明确的驻留内存策略变化。

## 7. fork、COW 和 vfork

### 7.1 实现存在与默认启用的核对

[core/Cargo.toml](../core/Cargo.toml#L46) 的变化是：

```diff
 [target.'cfg(not(any(target_arch = "aarch64", target_arch = "loongarch64")))'.dependencies]
-axmm = { workspace = true, features = ["copy-from"] }
+axmm = { workspace = true, features = ["copy-from", "cow"] }
```

离线、锁文件不变地执行两个交叉目标的 `cargo tree -e features -i axmm` 得到：

| 目标 | 当前解析到的 axmm feature | 默认 fork 私有页策略 |
| --- | --- | --- |
| `riscv64gc-unknown-none-elf` | `default, copy-from, cow` | COW |
| `loongarch64-unknown-none` | 只有 `default` | 不进入 `#[cfg(feature="cow")]`，走无 COW 复制路径 |

根工作区、Makefile 默认参数和相关 manifests 未找到额外启用 LA `axmm/cow` 的入口。所以下文 LA 的 `cow_arch.rs` 是**已写入但需额外启用 cow 才参与构建**的代码，不能称为当前默认 LA 构建已运行验证的机制。

### 7.2 try_clone 对文件映射的适配

[try_clone](../arceos/modules/axmm/src/aspace.rs#L761) 变化包括：

1. 克隆 `Alloc` 时保留 page_filler，并在 COW 下保持 lazy，避免为子进程提前分配整区。
2. 把 `FileCache` 纳入逐页复制/共享循环，不再像 Linear/Shared 那样跳过。
3. 已驻留 FileCache 页以父进程当前 PTE 指向的页为准，避免丢失 ld.so 重定位后形成的私有页；未驻留页保持 lazy。
4. COW 下只对 VMA 原本可写的区域撤销父表 WRITE；原本只读的区域保持原权限。
5. RISC-V 在一个可写 area 的 PTE 更新结束后做一次 range shootdown，降低逐页远程失效的开销；子页表尚未启用，建映射时忽略 flush。
6. LA COW 分支在逐页权限下降时请求跨核失效，并用全局转换锁覆盖复制过程。

第 2 点也影响无 COW 构建，但涉及缓存页复用与无 COW 的逐页复制组合，仍需要独立测试，不能拿 RV 的 COW 正确性推导 LA 等价正确。

### 7.3 COW 缺页算法与跨核顺序

继承的基本算法仍是：引用数为 1 则恢复写权限；大于 1 则申请新帧、复制、重映射、减少旧引用。

HEAD 为恢复权限和重映射增加 `shootdown_tlb(vaddr)`。LA 另新增 [cow_arch.rs](../arceos/modules/axmm/src/cow_arch.rs#L8)：

```text
lock_transition（SpinRaw，等待时不主动关闭中断）
  → 锁内重查当前 PTE，避免使用锁前已过期的物理地址
  → 检查引用数，必要时复制
  → 发布新 PTE
  → 本地失效 + 远程 shootdown 并等待 ACK
  → dealloc_frame(old_frame)
```

关键是旧帧在远程 CPU 确认不再使用旧翻译之前不能重用。当前非 LA 分支仍先减少旧帧引用再 remap/shootdown，没有统一采用 LA 的提交顺序；文档不把局部顺序修正扩大为所有回收路径都已满足相同协议。

### 7.4 vfork 的保守地址空间隔离

上游按 `CLONE_VM` 直接复用地址空间 Arc。HEAD [clone.rs](../api/src/imp/task/clone.rs#L233) 改为：

- 普通线程/非 VFORK 的 CLONE_VM 继续共享地址空间容器。
- 非线程 VFORK 即使带 CLONE_VM，也调用 `try_clone()` 创建独立地址空间，父进程仍等子进程 exec/exit。

这样避免子进程 exec 用 `*aspace=new_aspace` 替换共享容器、连带毁掉父镜像。RV 默认可由 COW 降低复制成本；LA 默认不能直接称为 COW 副本。它保留“父等待子”的行为，但**不同于 Linux vfork 的完全共享 VM 语义**。

### 7.5 MADV_WIPEONFORK 的实现边界

新 `wipe_on_fork_ranges` 在 clone 时继承；不带 CLONE_VM 时调用 `apply_wipe_on_fork_ranges()` 写零。

这里使用 `AddrSpace::write()`，而该函数沿物理直接映射拷贝，不会自动触发用户页 COW。若子页与父页仍共享，直接清零可能影响父页；若是尚未驻留的 lazy 页又可能返回错误。因此“已接上清零调用”成立，“父页绝不受影响且任意 lazy 区间都正确”尚不能从代码得到保证。这是需要优先复核的隔离问题。

## 8. exec 和 exit 的地址空间生命周期

### 8.1 exec 从原地拆除改成构造后提交

上游先 `aspace.unmap_user_areas()`，然后加载新 ELF；任意加载错误都可能使旧程序无镜像可返回。

HEAD [execve.rs](../api/src/imp/task/execve.rs#L172) 的主要顺序：

```mermaid
sequenceDiagram
    participant P as 当前进程
    participant N as 新 AddrSpace
    participant C as 其他 CPU
    P->>P: 读取 argv/envp，检查路径和执行权限
    P->>N: new_empty + kernel mappings + trampoline
    P->>N: load_user_app，构造 ELF / 栈 / 堆 / TLS
    Note over P,N: 加载失败时不替换旧地址空间
    P->>P: 更新任务保存的页表根和当前硬件页表根
    P->>P: replace 进程 aspace，暂留 old_aspace
    P->>C: 对整个用户区执行 shootdown
    C-->>P: 完成失效
    P->>P: drop(old_aspace)
    P->>P: 构造干净的用户寄存器上下文和 tp
```

改进点是避免加载失败破坏旧映射，并让旧页表回收晚于跨核失效。成功后重建 TrapFrame，避免旧参数寄存器和线程状态污染新镜像。

### 8.2 多线程 exec 的静止点

HEAD 不再直接拒绝多线程 exec：先请求兄弟任务退出，唤醒阻塞任务，既等待进程线程表收敛，也等待 `task_is_on_cpu()` 为 false。最多 yield 100000 次，不能形成静止点则 EBUSY。

同时检查逻辑线程退出与实际 CPU 所有权，是为了避免另一 CPU 仍在执行旧页表上的退出尾声时把它释放。该阶段发生在新镜像加载之前；所以“失败保留旧地址空间”不能扩大解释成“exec 失败对兄弟线程也完全没有副作用”。

### 8.3 LA 的进程镜像门闩

[task/mod.rs](../api/src/imp/task/mod.rs) 中的 `LA_PROCESS_IMAGE_GATE` 由 exec 和重型 fork 共用，降低它们同时触发页表复制/替换和 IPI 失效的复杂度。门闩在成功镜像发布后、主动节流和 vfork 通知前释放。

这是进程镜像操作的全局串行化措施，会限制 LA 并发 fork/exec 吞吐；它与只在 COW 构建里存在的 `cow_arch::TRANSITION_LOCK` 不是同一把锁。

### 8.4 exit 的架构分流

HEAD 的 exit 拆成架构路径。LA 等路径在 `Arc::strong_count(aspace)<=1` 时主动 `unmap_user_areas()`；RV 路径不在当前退出上下文直接清空用户页，等待对象释放/任务回收。最终 `AddrSpace::Drop → clear` 与页表 Drop 仍是兜底。

共享文件回写、shm 挂接清理和 vfork 唤醒都接入退出流程。但退出回收不是一般性的 OOM 管理器，涉及 CPU 静止与页表回收的全部调度协议也超出本章范围。

## 9. 地址布局与 brk 的实际变化

### 9.1 两架构配置的净差异

| 配置 | BASE | HEAD | 说明 |
| --- | --- | --- | --- |
| USER_HEAP_BASE | `0x4000_0000` | `0x5000_0000` | 放在 trampoline 上方，扩大堆区时避免碰撞 |
| USER_HEAP_SIZE | 64 KiB | `0x400_0000`，64 MiB | 保留虚拟区变大，实际页改 lazy |
| USER_HEAP_MAX | 无 | 64 MiB | brk 上限和 SIZE 当前相同 |
| USER_INTERP_BASE | `0x0400_0000` | `0x2000_0000` | 调整解释器布局 |
| USER_STACK_TOP / SIZE | 16 GiB / 512 KiB | 相同 | 没有净变化 |
| KERNEL_STACK_SIZE | 256 KiB | 相同 | 历史曾调整，但 BASE→HEAD 不能算新增扩大 |

此外根 Cargo 配置把 `page-alloc-4g` 改成 `page-alloc-64g`；这扩大页分配器可管理容量的配置，不等于物理内存始终为 64 GiB。实际内存还取决于平台和 Make 的 MEM；当前 Make `RUN_TYPE=1` 默认 RV/LA 均为 1 GiB，`RUN_TYPE=2` 分别为 16/36 GiB。不能沿用 README 的旧默认值推断运行配置。

### 9.2 brk 的实现和不一致点

[sys_brk](../api/src/imp/mm/brk.rs#L7) 在增长跨页时尝试创建新 lazy Alloc 区，失败则返回旧 top；合法区间内更新 top。缩小时不撤销页，也不归还物理内存。

但 [ProcessData::new](../core/src/task.rs#L368) 把初始 top 从堆基址改成 `BASE+SIZE`，此时已经等于 `BASE+MAX`；同时加载器已预建整个 64 MiB VMA。这意味着：

1. 新进程初始 brk 已位于配置上限，增长分支默认没有额外上升空间。
2. 若先缩小再跨页增大，新 map_alloc 可能与尚未撤销的保留 VMA 重叠，失败后返回旧 top。
3. exec 没有显式重置 heap top；fork 新建 ProcessData 也没有复制父亲已调整的 top。

所以确实新增了 brk 建 VMA 的尝试，并显著放大保留堆，但目前不能说“已完成按 brk 精确增长/收缩并按需回收的动态堆”。`msync` 校验中的注释仍称 brk 只移动 top，也反映出实现和历史注释需要分开阅读。

## 10. 缺页处理和用户内存访问策略

### 10.1 内核态访问用户地址的入口放宽

[src/mm.rs](../src/mm.rs#L48) 上游只允许 `is_user || is_accessing_user_memory()`。HEAD 还允许异常地址落在用户地址空间的内核态 fault，即使 ACCESSING_USER_MEM 未设置，也尝试修复。意图是覆盖 syscall 内直接写用户 COW 页的情况。

这增加了容错范围，也让未被显式标记的内核用户内存访问进入补页逻辑；不能据此认为所有内核异常都能安全修复。

### 10.2 Alloc 后端更宽松的补页

[handle_page_fault_alloc](../arceos/modules/axmm/src/backend/alloc.rs#L178) 相比上游：

- 不再因为 `populate=true` 就拒绝缺页。
- 若 PTE 已存在，尝试恢复权限并刷新，处理重复 fault。
- 可写标志会补 READ，以适应 RISC-V 页权限约束。
- 新页可由 filler 填入文件数据。

当前 filler 收到的是传入 fault 地址，而非强制对齐后的页首；mmap 回调又据此计算文件偏移。对于非页首 fault 的数据填充需要专项验证，不能仅因 PTE 自动对齐就认为文件读取也已经对齐。

### 10.3 VMA 权限不足时的行为变化

[AddrSpace::handle_page_fault](../arceos/modules/axmm/src/aspace.rs#L633) 不再先严格检查 VMA 权限：

1. COW 启用且 WRITE fault 命中 PTE 时，先以 `orig_flags | WRITE` 处理 COW。
2. VMA 权限不足时，仍以 `orig_flags | access_flags` 调用后端。

这能绕过某些场景中的权限不匹配，但也可能让 PROT_NONE、只读区或 NX 区的访问被放行。COW 判断又未显式排除 Shared 等后端，不能只按“写 fault+PTE 存在”推导该页一定是私有 COW 页。它应被归类为兼容性放宽及待收紧的权限策略，而不是严格权限保护的增强。

### 10.4 无 VMA 时自动补页

HEAD 有两种新增兜底：

- 页 0 的非执行 fault：直接在页表中安装用户 RW 零页，绕过 `va_range` 下界和 VMA 管理。
- 合法用户范围内其他无 VMA 非执行 fault：创建一页 RW lazy VMA 并分配。

执行 fault 没有 VMA 时仍拒绝。页 0 代码注释写“仅 RISC-V”，但分支没有对应 target cfg，因此实际不能写成只对 RV 生效。

自动补页可帮助特定用户二进制继续执行，却弱化了 NULL/野指针保护；页 0 没有进入 `areas`，其数据帧也缺少常规 `clear()` 遍历释放路径。它不是正常 VMA 驱动的 demand paging。

### 10.5 不可恢复异常与信号行为

上游给进程排队 SIGSEGV；HEAD 记录 `[PF_FAIL]` 后 `force_exit_current(139)`。这避免错误指令反复返回导致异常循环，但用户安装的 SIGSEGV handler 不再沿原上游路径执行，不能称为保持标准可捕获信号语义。

新增 ADDRESS_ERROR 处理和 VMA 描述日志，帮助 LA 定位 BADV/ERA 所属区间；尽管注释提到“等效 SIGBUS”，实际调用也是 139 强制退出。`LAST_SEGV_TID/LAST_SEGV_VADDR` 还保留定义，但当前未参与该处理流程，不能把它们算成在用的死循环检测算法。

### 10.6 UserPtr 新的显式写入接口

新增 [UserPtr::write_bytes](../api/src/ptr.rs#L148)：先检查区域权限并补页，再使用 `AddrSpace::write()` 通过物理直接映射写数据。mincore 使用此接口写回驻留数组，避免完全依赖内核直接解引用用户 VA。

该接口的预检查能触发必要补页/COW；直接调用 `AddrSpace::write()` 本身没有这层保证。二者不能视为等价的安全用户内存写入接口。

## 11. 页表回收、TLB 和指令同步

### 11.1 叶级页表页回收修正

[vendor/page_table_multiarch/src/bits64.rs](../vendor/page_table_multiarch/src/bits64.rs#L535) 的 `dealloc_tree()` 上游只在 `level < LEVELS-1` 时进入处理，连叶级页表所在的物理帧也跳过了。

HEAD 把外层条件改成 `level < LEVELS`：叶级不递归其数据页 PTE，但仍释放**叶级页表自身**。它修正的是页表帧回收，不是顺便释放所有用户数据帧；数据页主要由 VMA 后端处理。

`PageTable64::Drop` 释放根后还调用 `M::flush_tlb(None)`。这是页表库的本地架构失效；exec 的全核 shootdown 是另一个层次，不能把两者混为一条远程回收屏障。

### 11.2 RISC-V：新增 SBI RFENCE 远程失效

[axhal arch/riscv/mod.rs](../arceos/modules/axhal/src/arch/riscv/mod.rs#L107) 新增：

- `shootdown_tlb(vaddr)`：本地 sfence，再通过 SBI RFENCE 的 remote_sfence_vma 请求所有 hart 对指定 4 KiB 区间失效。
- `shootdown_tlb_range(start,size)`：本地全刷，再发送范围远程失效。
- `flush_icache_all_harts(local_only)`：本地 `fence.i`，必要时请求 remote_fence_i。

`src/syscall.rs` 新接入 [riscv_flush_icache](../src/syscall.rs#L615)，检查 flags 后选择 local/all-hart 路径。它与缺页补帧后的 TLB 失效不是同一个缓存操作。

目前 RV 的部分 unmap/madvise 路径仍只调用本地 `flush_tlb`，并非所有撤销路径都统一远程失效；SBI ecall 返回值也没有在这些封装中被检查。因此文档只确认新增机制和具体调用点，不声称所有 SMP 页表修改都已完成一致性审计。

### 11.3 LoongArch：页表权限与 ASID 修正

[LA64PTE](../vendor/page_table_entry/src/arch/loongarch64.rs#L99) 上游构造和设 flags 都无条件加 D 位；HEAD 改成仅存在 WRITE 时设置 W 和 D。它让只读/COW 页有机会在写时触发架构异常，而不是 PTE 标记层面始终允许已修改状态。

[axhal 页表根切换](../arceos/modules/axhal/src/arch/loongarch64/mod.rs#L75) 显式设置 ASID 0，表示当前不做每地址空间 ASID 分配。按页 invtlb 使用读出的当前 ASID；vendor 页表库的 LA 元数据也改成相同方向。

这些是默认 LA 构建也涉及的页表/TLB 变化，和可选 COW 代码是否编译是两个问题。

### 11.4 LoongArch：软件 IPI、序号和 ACK

在 [loongarch64_qemu_virt/mp.rs](../arceos/modules/axhal/src/platform/loongarch64_qemu_virt/mp.rs#L224) 新增完整的 shootdown 请求路径：

1. 用 `TLB_IPI_LOCK` 串行化请求。
2. 发布本代 seq、操作种类、起点、大小。
3. Release fence 和包含 `dbar` 的本地刷新先于远端 IPI 发送，避免远端先 ACK 再读到旧 PTE。
4. 给其他 CPU 发送 `ACTION_TLB_SHOOTDOWN`。
5. 接收方失效，记录 `ACK_SEQ[cpu]=seq`。
6. 发起方等所有目标的本代 ACK，再释放请求锁。
7. 等待锁或 ACK 时主动处理本核 pending IPI，避免两个 CPU 互相等 ACK。
8. 超时只重发和记录诊断，不能因为等待久就退化为只刷本核继续执行。

当前 `DIAG_FORCE_FULL_TLB_SHOOTDOWN=true`，所以即使接口名为 page/range，实际本地操作仍被提升为全 TLB 失效。这是诊断/稳健优先的策略，不能描述成当前已使用最优的按页失效。

该实现位于 QEMU 平台；2K1000 真机默认单核，不能直接把这套 QEMU 多核 ACK 协议写成已完成 2K1000 SMP 移植。

### 11.5 LA 解除映射后延迟归还物理页

[unmap_alloc](../arceos/modules/axmm/src/backend/alloc.rs#L138) 的 LA 分支先撤销所有 PTE，把待释放帧暂存 Vec，执行范围 shootdown 后再依次 `dealloc_frame()`。`Shared` 和 FileCache 的撤销、保护也补充 LA 范围失效。

LA 最后一个用户帧引用释放前还执行整页清零。这能减少复用残留，但增加释放成本；不能替代“远端再也不会使用旧翻译”的回收屏障。

### 11.6 指令可见性与可执行页策略

LA 新增 `flush_icache_all()`，实现为 `ibar 0`。ELF 建段、执行权限文件页懒映射和返回用户态处增加同步；FileCache 的新映射是否需要 TLB flush 也由架构钩子决定：LA 对 EXECUTE 为 true，RV 为 false。

RV 的 `sync_lazy_user_mapping()` 当前为空；显式指令缓存 syscall 是独立能力，不能据此断言每一次新 ELF/共享库可执行帧填充都已经完成全核指令缓存同步。

## 12. 内存系统调用扩展的实际完成度

### 12.1 madvise：从空实现到校验、区间状态和部分行为

[sys_madvise](../api/src/imp/mm/mmap.rs#L942) 增加对齐、advice 白名单、VMA 覆盖和类型校验。不同 advice 完成度不相同：

| advice | HEAD 行为 | 不能扩大宣称的部分 |
| --- | --- | --- |
| DONTNEED | 对 `Alloc(populate=false)` unmap 后重建 lazy VMA，保留 filler；已 mlock 返回 EINVAL | 对其他后端通常只成功返回；跨多个不同 VMA 的语义未完整逐区处理 |
| FREE | 仅允许 `Alloc(populate=false,page_filler=None)`，然后返回成功 | 没有内存压力触发的惰性回收队列 |
| REMOVE | 检查共享可写后端后成功 | 没有对文件打洞或真正移除后备存储 |
| WIPEONFORK/KEEPONFORK | 维护区间并在 fork 调用写零 | COW 隔离和 lazy 清零见第 7.5 节 |
| DONTDUMP/DODUMP | 维护互斥区间集合 | 不是完整 core dump 选择策略 |
| MERGEABLE/UNMERGEABLE | 返回 EINVAL | 没有 KSM 合并 |
| SOFT_OFFLINE | 校验后输出每页的软下线日志 | 不迁移物理页，日志中的页号来自 VA，不是真实物理迁移结果 |
| HWPOISON | 校验后成功 | 没有隔离/毒化物理页 |
| 其他白名单值 | 大多检查区域后成功 | NORMAL/预取/页出/THP 等不能仅凭成功码认定生效 |

`is_private_anonymous_backend()` 注释称 MAP_POPULATE 不应影响类型判断，但实际仍要求 `populate:false`，实现与注释并不完全一致。

### 12.2 mlock/munlock：区间兼容层

[sys_mlock](../api/src/imp/mm/mmap.rs#L1112) 验证用户 VMA，登记锁区间；`munlock` 裁剪区间。MAP_LOCKED 也写入同一状态。

这些状态用于 madvise/msync 的失败路径，不是真正的物理驻留锁：没有统一补齐所有页、没有 swap 页固定机制，也没有完整 RLIMIT_MEMLOCK 计费。mlock 的合并逻辑与通用 `add_or_merge_range()` 也不完全一致，只更新首个重叠区间的右端，需要边界用例复核。

### 12.3 mincore：区分 VMA 存在与 PTE 驻留

新增 [sys_mincore](../api/src/imp/mm/mmap.rs#L33)，逐 4 KiB 页检查 VMA 是否存在，再通过 `is_page_resident()` 查询 PTE，有则写 1，无则写 0；不为了查询而补齐该映射。处理长度/地址溢出，并用 `UserPtr::write_bytes` 返回向量。

这是 PTE 驻留视角：文件页可能已在全局缓存，但当前进程没装 PTE，结果仍为 0。因此不能把该结果直接当作全局文件页缓存命中情况。

### 12.4 NUMA 和 mremap

- `get_mempolicy()` 填默认模式 0 和 node 0 位图；`set_mempolicy` 在分发层直接成功，属于单节点最小兼容层。
- 新增 `sys_mremap` 入口，但明确返回 ENOSYS，没有搬移/扩缩映射实现。
- `mprotect` 的 GROWSDOWN/GROWSUP 仍有 TODO，不能因新增了其他 syscall 就认为它完整支持这些标志。

### 12.5 资源限制与最小 core dump

`prlimit64` 对 root 提升 hard limit、非特权进程 EPERM 等行为有修正，为 madvise/core 相关测试提供基础；RLIMIT_STACK 检查机制本身继承自上游。

新增 `coredump_filter/dontdump/dodump` 状态和 [write_core_dump](../api/src/signal.rs#L25)。实际 dump 仅把显式 DODUMP 区间按顺序读取后拼入文件，没有 ELF core header、寄存器 notes 或完整的内存映射描述，不能叫完整 Linux ELF core dump。当前函数也未以 `coredump_filter` 和 DONTDUMP 集合遍历所有 VMA 做选择。

## 13. System V 共享内存的增量改造

### 13.1 shm 是什么：共享对象、映射和物理页

shm 是 shared memory（共享内存）的简称：让多个进程通过各自的虚拟地址访问同一份数据。这里讨论的是项目 `api/src/imp/ipc/shm.rs` 实现的 **System V shm**。

阅读代码时先分清三层：

| 层次 | 含义 | 本项目的对应对象 |
| --- | --- | --- |
| 共享段对象 | 内核管理的一段共享内存，具有大小、权限、标识和挂接状态 | `ShmInner`，由 `ShmManager` 管理 |
| 进程映射 | 某个进程把共享段挂接到自己地址空间中的哪个位置 | VMA、PTE，以及 `ShmInner.va_range` 的记录 |
| 物理数据页 | 真正保存内容的内存页，可以被多个进程映射 | `Arc<SharedPages>` 持有的 `Vec<PhysAddr>` |

例如 A、B 挂接同一段 4 KiB 共享内存，以下地址仅作示意：

```text
进程 A 页表：VA 0x10000 ──┐
                         ├──→ 同一个物理页 P，里面保存共享数据
进程 B 页表：VA 0x30000 ──┘
```

A 写 `*(char *)0x10000`，B 可以通过 `*(char *)0x30000` 访问同一个字节，不需要每次先把数据复制到另一个进程。但双方仍要同步访问，不能据此认为任意并发读写都没有竞争。

“共享”指向同一物理数据，不要求虚拟地址相同。在共享段中保存数据位置时，通常保存相对段首的偏移：B 应使用 `B_base+offset`，不能直接解引用 A 写入的绝对虚拟地址。这个地址差异也是 `shmat(NULL)` 的使用注意事项，见 [Linux shmat/shmdt 手册](https://man7.org/linux/man-pages/man2/shmat.2.html)。

### 13.2 key、shmid 和地址是三个不同的值

| 名称 | 用途 | 不能当成什么 |
| --- | --- | --- |
| `key` | 供进程约定查找哪一个共享段 | 不是虚拟地址，也不是物理页号 |
| `shmid` | 内核返回的共享段标识，交给后续 shm 系统调用 | 不是可解引用的指针，也不是 fd |
| `shmat()` 返回的地址 | 当前进程访问共享段的虚拟地址 | 不保证在其他进程中也有效 |

例如 A、B 约定 key 为 1234：

```c
// A：创建共享段并得到标识。
int id_a = shmget(1234, 4096, IPC_CREAT | IPC_EXCL | 0600);

// B：在 A 已创建之后，按相同 key 查找。
int id_b = shmget(1234, 4096, 0600);
```

前提是调用成功、B 有访问权限且共享段仍存在，二者得到同一段的 shmid。随后分别 `shmat()`，才得到各自可访问的指针。以上片段省略错误处理，不是本轮运行记录。

`IPC_CREAT` 表示不存在时创建；配合 `IPC_EXCL` 可要求必须新建，已存在则失败。`IPC_PRIVATE` 则是特殊 key，表示新建一段，**不表示只有创建者能访问**：其他进程仍可在有权限时使用获知的 shmid，子进程也可继承挂接。参见 [Linux shmget 手册](https://man7.org/linux/man-pages/man2/shmget.2.html)。

本项目的管理表对应这条查找链：

```text
key
  → ShmManager.key_shmid
shmid
  → ShmManager.shmid_inner
ShmInner
  ├→ shmid_ds：大小、权限、时间、挂接数
  ├→ va_range：各进程的挂接区间
  └→ phys_pages：共享物理页
```

### 13.3 四个系统调用与本项目的执行过程

| 接口 | 应用程序的目的 | 本项目的主要动作 |
| --- | --- | --- |
| `shmget(key,size,flags)` | 创建或查找共享段，取得 shmid | 检查 key、权限和限额，创建/查找 `ShmInner` |
| `shmat(shmid,addr,flags)` | 把共享段挂到自己的地址空间 | 查找空闲虚拟区，用 `map_shared()` 建 VMA/PTE，登记挂接 |
| `shmdt(addr)` | 解除本进程的这次挂接 | 撤销映射、更新记录和计数；满足条件时删除共享段 |
| `shmctl(shmid,cmd,buf)` | 查询、修改属性或请求删除 | 分发 IPC_STAT/SET/RMID 等控制操作 |

特别注意：**本项目不是在 shmget 时就分配全部共享数据页。** [ShmInner::new](../api/src/imp/ipc/shm.rs#L258) 初始化 `phys_pages: None`，先建立内核管理对象；第一次 `shmat()` 才分配数据页。此处描述项目实现，不把它推广为所有操作系统的物理分配时机。

[sys_shmat](../api/src/imp/ipc/shm.rs#L765) 有两个分支：

```rust
// 已有物理页：新进程复用它们。
if let Some(phys_pages) = shm_inner.phys_pages.clone() {
    aspace.map_shared(
        start_addr, length, mapping_flags,
        Some(phys_pages), PageSize::Size4K,
    )?;
} else {
    // 第一次挂接：创建一组物理页，然后保存在共享段对象中。
    let pages = aspace.map_shared(
        start_addr, length, mapping_flags,
        None, PageSize::Size4K,
    )?;
    shm_inner.map_to_phys(pages);
}
```

该片段压缩了原代码的日志和错误处理，只突出数据页来源。`None` 表示需要新建 SharedPages；`Some(...)` 表示复用已有页，不能理解成每次 attach 都复制内容。

[Backend::new_shared](../arceos/modules/axmm/src/backend/shared.rs#L11) 在新建时按页调用 `alloc_frame(true,align)`，分配零初始化页；后续 [map_shared](../arceos/modules/axmm/src/backend/shared.rs#L32) 遍历同一组物理地址，在各进程页表中安装 PTE。

完整路径是：

```text
shmget → 共享段管理对象（尚无数据页）
    ↓ A 第一次 shmat
分配 SharedPages → A 的 VMA/PTE → ShmInner 保存同一份 Arc
    ↓ B shmat
复用 SharedPages → B 的 VMA/PTE → 更新挂接记录
    ↓
A、B 直接通过各自虚拟地址访问同一组数据页
```

### 13.4 生命周期：detach、删除标记和真正回收

`shmdt()` 解除的是一个进程的挂接，`IPC_RMID` 请求删除的是共享段对象。它们不是同一个动作。按 Linux 接口语义，请求删除时若仍有挂接，要等最后一次挂接解除后才销毁；可用 IPC_STAT 查询大小、权限和挂接状态。参见 [Linux shmctl 手册](https://man7.org/linux/man-pages/man2/shmctl.2.html)。

本项目的正常双进程场景可以按下表理解：

| 时刻 | 共享段/挂接状态 | 数据页是否保留 |
| --- | --- | --- |
| shmget 后、无人 attach | 管理器持有对象，`phys_pages=None` | 本实现尚未申请共享数据页 |
| A、B 都 attach | 两个 VMA 和管理器持有 SharedPages | 保留，供双方访问 |
| A 执行 shmdt | A 的 PTE/VMA 被移除，B 仍挂接 | 保留 |
| 无人 attach，但没有 RMID | 管理器仍持有共享段及其页 | 保留，后续可再次 attach |
| 已 RMID，仍有人 attach | `rmid=true`，等待最后 detach | 保留，已有挂接仍可使用 |
| 已 RMID，最后挂接解除 | 从管理器删除共享段，释放相关引用 | 最后持有者消失后走帧回收 |

代码上，[IPC_RMID 分支](../api/src/imp/ipc/shm.rs#L880) 在无人挂接时立即从管理表删除，否则只设 `rmid=true`；[sys_shmdt](../api/src/imp/ipc/shm.rs#L941) 在 unmap/detach 后再次检查这两个条件。

这里还有**两个不同的计数**：

- `shm_nattch` 是用户可观察的挂接数，属于 shm 语义；一般不应简单等同于进程数，因为一个进程可以有多次挂接，但本项目当前限制同一进程对同一段只挂接一次。
- `Arc<SharedPages>` 的强引用数是 Rust 对象所有权计数，包含 VMA、管理器和临时变量，不能把它直接作为 shm_nattch。

最后一个 Arc 消失才调用 [SharedPages::Drop](../arceos/modules/axmm/src/backend/mod.rs#L40)，逐帧 `dealloc_frame()`。即使 Arc 只剩管理器那一份，数据页也还不会释放；这解释了为什么进程退出并不自动等于共享段删除。

进程镜像变化还要处理管理记录：

| 操作 | 接口语义/当前代码 |
| --- | --- |
| fork | 子进程继承挂接；本项目既让 Shared 后端复用页，又调用 `inherit_proc_shm()` 补充管理器记录和挂接数 |
| exit | 本项目 `do_exit()` 调用 `clear_proc_shm()`，减少挂接并尝试清理已 RMID 的共享段 |
| exec | Linux 语义是解除旧挂接；本项目替换地址空间会移除旧映射，但 `sys_execve()` 未调用 `clear_proc_shm()`，管理记录/计数是否同步清理需要复核 |

fork/exec/exit 的接口语义可对照 [Linux shmat/shmdt 手册](https://man7.org/linux/man-pages/man2/shmat.2.html)；项目限制以本节源码调用链为准。

### 13.5 与 COW、Linear、POSIX shm 的区别，以及同步要求

| 机制 | 共享的目的 | 写入后的预期 | 本项目对应 |
| --- | --- | --- | --- |
| 私有内存 fork+COW | 延迟复制，减少 fork 开销 | 首次写入拆分；另一进程保持原内容 | `Alloc` 的 COW 路径 |
| System V shm | 让进程主动交换数据 | 对同一数据页的修改可由其他挂接者读取 | shm 管理器 + `Shared` 后端 |
| 信号跳板 Linear 映射 | 复用内核已有的固定代码页 | 用户态只读/执行，不用于交换可写数据 | `map_trampoline → map_linear` |

`try_clone()` 对 `Backend::Shared` 复用 Arc，不进入私有 Alloc 的逐页 COW 循环（[aspace.rs](../arceos/modules/axmm/src/aspace.rs#L787)）。否则 fork 后一写就分裂，会破坏应用要求的共享语义。trampoline 也能被多个进程映射，但其内核代码页不由 SharedPages 分配和回收，所以使用 Linear；**共享效果不等于必须使用 Shared 后端。**

另外，“shm”也可能指 POSIX 共享内存，其典型调用链是 `shm_open → ftruncate → mmap(MAP_SHARED)`，用名称和 fd 操作；System V 使用 key/shmid 和本节四个接口。两套接口不能混用，`Backend::Shared` 也不只服务 System V shm，匿名共享 mmap 同样可使用它。Linux 上 POSIX shm 的概念与接口见 [shm_overview 手册](https://man7.org/linux/man-pages/man7/shm_overview.7.html)；此处只是区分接口，不宣称本项目已经完整实现 POSIX shm。

最后，Shared 后端只解决“映射到同一份内存”，**不负责应用数据的并发协议**。例如两个进程同时做 `counter++`，都可能先读到 0 再写回 1，导致丢失一次增加。应用需要合适的进程间信号量、支持进程共享的互斥量，或具有正确原子操作与内存序的协议；共享页本身不会让复合操作变成原子操作。缓存一致性也不等于访问顺序和数据结构更新自动安全。

本项目的 `ShmManager` 锁保护内核管理表，`aspace` 锁保护地址空间操作；它们不会围住用户态之后的每次 load/store，所以不能替代应用的共享数据锁。下面继续分析 ABI、权限和管理路径相对上游的变化。

### 13.6 上游已有的骨架

BASE 已有 `ShmInner`、`ShmManager`、key↔shmid、shmid→对象、pid↔挂接地址管理。实际物理页由 `Arc<SharedPages>` 提供，第一次 attach 分配，以后 attach 复用。`IPC_RMID`、detach 和退出关联清理也有基础实现。

所以新增成果应表述为“完善 shm ABI、权限、限制与生命周期”，不是“新增整个共享内存子系统”。

### 13.7 ABI 布局修正

[IpcPerm/ShmidDs](../api/src/imp/ipc/shm.rs#L115) 改用 uid32/gid32，补齐 mode 后填充，`shm_nattch` 从 ushort 改成内核 ulong，并补充尾部保留字段。用户态 IPC_STAT 依赖精确布局；修正后字段不再因为类型宽度和 padding 错位。

时间由 monotonic nanos 方向改成 wall time 秒值，用于 `shm_ctime/atime/dtime`；创建者 uid/gid 从进程有效身份读取，而不是固定 root。

### 13.8 权限、创建和资源限制

[shmget](../api/src/imp/ipc/shm.rs#L607) 增加：

- owner/group/other 和补充组权限检查，root 放行。
- 同 key+IPC_CREAT+IPC_EXCL 返回 EEXIST；缺 key 且无 CREAT 返回 ENOENT。
- shmmin/shmmax、shmmni、shmall 检查，段数/总页数超限返回 ENOSPC。
- 拒绝 SHM_HUGETLB，避免把请求无声当成普通页共享段。
- 从 `/proc/sys/kernel/shm*` 读取运行时限制。

`shmctl` 新增 IPC_INFO、SHM_INFO、SHM_STAT、SHM_STAT_ANY、SHM_LOCK/UNLOCK。LOCK 只设置状态位；统计结构中 swap 等信息不代表真的有交换系统。控制命令的授权和 STAT/STAT_ANY 区别仍不能按完整 Linux 实现推断。

### 13.9 shmat 对齐与 fork 继承

非零地址现在优先检查能否精确挂接，非 SHM_RND 的非页对齐地址返回 EINVAL。LA 设置 64 KiB 的候选 SHMLBA，并根据传入地址低位在 64 KiB 与 4 KiB 之间做兼容判断，以照顾 glibc/musl 差异；这是启发式适配，不是统一 ABI 规则。

新增 [inherit_proc_shm](../api/src/imp/ipc/shm.rs#L585)，在 fork 后除了共享页本身，还复制管理器的挂接关系并更新 attach 统计。shmdt 也补充架构 TLB 失效。

当前一个 `ShmInner.va_range` 以 pid 为键，`shmat` 仍断言同一 pid 未挂接该段；因此单进程多次挂接同一共享段的通用能力并未完成。

### 13.10 /proc/sysvipc/shm 快照

新增快照导出，创建时只追加一行而不每次重建所有记录，降低大量建段时近似 O(n²) 的快照生成成本；detach、控制命令后适时刷新。该优化针对管理数据，不改变共享页的物理分配方式。

## 14. 内存压力处理与可观察性

### 14.1 tmpfs 回收是截断策略

[core/src/vfs/tmp.rs](../core/src/vfs/tmp.rs#L57) 新增全局可回收文件系统弱引用列表，`reclaim_all_tmpfs()` 遍历所有注册 tmpfs，调用 `set_len(0)` 截断普通文件。

在本文的分析快照中，clone 前的周期性回收和地址空间复制失败后的重试都会调用它，部分运行配置例外。当前工作树已移除这两处自动截断。tmpfs 的截断入口由 [drop_caches](../core/src/vfs/proc.rs#L661) 的显式写入触发。

当前 `sys_clone` 在分配新任务前，以页分配器的可用页数判断内存压力。水位取页分配器总页数的 1%，下限为 4 MiB，上限为 64 MiB，RV 和 LA 使用同一套策略。低于水位时，回收器从仅由注册表持有的文件缓存中释放从未交给用户映射的缓存帧，目标是补足水位差额。已交给映射的帧仍保留，直到有覆盖其映射和 TLB 生命周期的回收机制。地址空间复制只有在返回 `NoMemory` 且本轮实际回收到页时才重试一次。[水位与页回收](../core/src/page_cache.rs) · [clone 调用点](../api/src/imp/task/clone.rs)

这是破坏文件内容的应急策略，不能描述成 Linux 那种丢弃可重建缓存且保持 tmpfs 文件数据的 reclaim。并且 DenseFile 的 `Vec::truncate(0)` 只缩小长度、不保证释放 capacity，不能把“截断了文件”直接等同于“对应容量已全部归还分配器”。

tmpfs 新 inode 引入创建时间，配合缓存 generation 区分 inode 复用；Dense/Sparse 文件存储机制本身在 BASE 就存在，不是此次新增设计。

### 14.2 drop_caches 与 meminfo 的含义

`drop_caches` 同时截断 tmpfs 并清空文件页缓存注册表。当前缓存对象销毁时会归还从未交给用户映射的帧，仍被访问的缓存对象由外部引用继续持有。

[meminfo](../core/src/vfs/proc.rs#L488) 把部分分配器数据转成 Linux 风格字段，但 Cached/Shmem/PageTables/Swap 等仍是固定 0；`meminfo2` 使用上游用途统计接口输出分类。`/proc/[pid]/maps` 仍是固定 vdso 文本，不能用于验证真实 VMA 布局；真实定位应使用新增 `describe_vaddr()` 或专门遍历地址空间。

### 14.3 诊断点

| 日志/接口 | 能帮助回答的问题 |
| --- | --- |
| `[PF_FAIL]`、`[PF_COW_FAIL]`、`[PF_ALLOC_FAIL]` | 是无法分配、权限/区域问题，还是 COW 转换失败 |
| `describe_vaddr`、`[UNHANDLED_USER_TRAP]`、ADE | PC/BADV 属于什么区域、哪类后端和哪个文件 |
| `[PAGE_CACHE_WAIT]` | 哪个 pid/tid、哪次写操作让缓存创建等待 |
| `[SHARED_FILEMAP]`、`[SHARED_FILESYNC]` | 共享文件实际走哪个路由，何时回写哪段 |
| LA shootdown seq/ACK/owner 诊断 | 哪个 CPU 尚未完成本代失效，是否有锁等待 |
| `[BUILD_SCRIPT_EXEC]` | 构建产物的 ELF/动态节信息是否符合预期 |

日志能力不代表默认均可见：当前 Make 默认 LOG=off，`src/main.rs` 也设置运行期日志等级。具体排障还需核对编译期和运行期过滤，不能把文档列出的日志名当作默认输出承诺。

## 15. 实现状态和优先复核清单

下表是基于静态代码的结论或风险推导，不是本轮已复现的测试故障，也不在本轮修改它们。

| 类别 | 结论/待复核项 | 直接依据 |
| --- | --- | --- |
| 默认构建 | RV 启用 COW，LA 未启用；LA COW 修正是条件代码 | manifests + 两目标 feature 树 |
| 权限隔离 | fault 路径可放宽 VMA 权限；页 0/无 VMA 自动分配 | `aspace.rs:633` 起 |
| 父子隔离 | WIPEONFORK 通过物理直接映射写零，可能修改共享 COW 页 | `mmap.rs:470` 与 `aspace.rs:571` |
| 缓存私有化 | `protect_filecache` 可直接给缓存共享帧 WRITE；配合 `mprotect` 的 populate/protect 顺序需验证是否绕过 COW | `filecache.rs:90`、`aspace.rs:581` |
| 物理页回收 | 文件缓存无 Drop/eviction、并发填充重复帧泄漏、FileCache COW 私有页只减引用 | `page_cache.rs:84/113`、`filecache.rs:60` |
| 零页回收 | 第 0 页直接装 PTE，不在 VMA 清理循环内 | `aspace.rs:685` 附近 |
| 文件偏移 | filler 以 fault 地址计算 offset，非页首 fault 需要对齐核对 | `alloc.rs:178`、`mmap.rs:772` |
| 堆状态 | 初始 top 等于 MAX；缩小不 unmap；exec 未重置、fork 未复制实际 top | `task.rs:368`、`brk.rs:7`、`execve.rs` |
| 文件共享 | 可写 MAP_SHARED 独立 mmap 不统一共享帧；显式回写不能替代即时一致性 | `mmap.rs:712/786` |
| 生命周期 | exec/MAP_FIXED 未走登记表清理与回写闭环 | `execve.rs`、`mmap.rs:628` |
| SMP 回收 | 远程失效和延迟释放并未覆盖所有 RV/LA 路径 | `alloc.rs:138`、`aspace.rs:906`、`mmap.rs:905` |
| advice/锁页 | 多项仅校验或记账，未实现迁移、回收、固定、合并等完整机制 | `mmap.rs:942` 起 |
| 压力回退 | tmpfs 截断会丢数据，且 Vec capacity 不一定释放 | `tmp.rs:89/238`、`clone.rs:247` |

从贡献描述角度，可以确定的是：在组件化地址空间管理之上，扩展文件页缓存与映射后端，重构 ELF/TLS 加载，启用并改进 RV COW 和远程失效，改善 exec 的替换/回收顺序，补齐内存系统调用及 shm 的多处兼容路径。上述限制决定了它还不适合描述为“完整实现 Linux 虚拟内存子系统”。

## 16. 文件与历史证据索引

### 16.1 核心文件净变化

以下是 `git diff --numstat BASE HEAD` 的原始文本行统计，包含注释、日志与格式变化，不等于有效逻辑行数：

| 文件 | 新增行 | 删除行 | 主要变化 |
| --- | ---: | ---: | --- |
| `core/src/mm.rs` | 414 | 89 | ELF/缓存/TLS/堆 |
| `core/src/page_cache.rs` | 445 | 0 | 新缓存与写者管理 |
| `src/mm.rs` | 104 | 14 | 异常终止与诊断 |
| `api/src/imp/mm/mmap.rs` | 1004 | 32 | 映射/回写/advice/信息接口 |
| `api/src/imp/mm/brk.rs` | 24 | 5 | 堆增长尝试 |
| `api/src/ptr.rs` | 19 | 1 | write_bytes |
| `arceos/modules/axmm/src/aspace.rs` | 348 | 96 | 后端集成/fault/COW |
| `arceos/modules/axmm/src/backend/mod.rs` | 160 | 9 | 后端类型与 provider 接口 |
| `arceos/modules/axmm/src/backend/alloc.rs` | 87 | 17 | filler/释放顺序/宽松补页 |
| `arceos/modules/axmm/src/backend/filecache.rs` | 244 | 0 | 新文件缓存后端 |
| `arceos/modules/axmm/src/cow_arch.rs` | 52 | 0 | 可选 LA COW 转换策略 |
| `vendor/page_table_multiarch/src/bits64.rs` | 11 | 4 | 页表帧回收 |

`axalloc/`、`axmm/src/frameinfo.rs`、`axhal/src/paging.rs` 没有 BASE→HEAD 净变化；它们仍是理解架构必需的依赖代码，不能因被本报告介绍就算作新增贡献。

### 16.2 代表性历史提交

这些提交可辅助追踪引入过程；最终行为仍以 BASE→HEAD 净差异为准，回滚/后续替换不能遗漏。

| 提交 | 提交说明/检查方向 |
| --- | --- |
| `90dc5ae` | 汇总 mmap 与资源限制相关改动 |
| `81d4ca6` | 新增共享文件映射支持，完善各内核子系统 |
| `553d4cb` | 添加 tmpfs 内存回收，调整栈与克隆处理 |
| `37db3c2` | 内存泄漏、退出清理与兼容性修正 |
| `057ee92` | msync 卡死处理 |
| `2a58611`、`19e24da` | 后续开发/同步中的地址空间、页缓存和架构改动；需看具体 diff |
| `20bf64b` | 多核镜像生命周期、RV 指令同步和 mincore 等最终合入状态 |
| `cab282b`、`ac959bd` | LA exec 串行化，再合并 fork/exec 门闩 |

仓库有批量同步与合并，因此仅按 commit subject 或作者名字累计“个人实现了哪些”不可靠。若要写个人职责，需要再结合实际分工核对。

### 16.3 关键符号的双快照行号

下表直接从 BASE 与当前源码按符号定义提取，不使用提交说明推测。BASE 行号应配合 `git show BASE:path` 查看；HEAD 列链接指向当前文件。相同行号不代表实现没有变化。

| 文件（链接到 HEAD 定义） | 符号 | BASE 行号 | HEAD 行号 |
| --- | --- | ---: | ---: |
| [arceos/modules/axalloc/src/lib.rs](../arceos/modules/axalloc/src/lib.rs#L100) | `GlobalAllocator` | 100 | 100 |
| [arceos/modules/axhal/src/paging.rs](../arceos/modules/axhal/src/paging.rs#L36) | `PagingHandlerImpl` | 36 | 36 |
| [arceos/modules/axmm/src/aspace.rs](../arceos/modules/axmm/src/aspace.rs#L19) | `AddrSpace` | 20 | 19 |
| [arceos/modules/axmm/src/aspace.rs](../arceos/modules/axmm/src/aspace.rs#L215) | `map_alloc` | 206 | 215 |
| [arceos/modules/axmm/src/aspace.rs](../arceos/modules/axmm/src/aspace.rs#L227) | `map_alloc_with_filler` | 不存在 | 227 |
| [arceos/modules/axmm/src/aspace.rs](../arceos/modules/axmm/src/aspace.rs#L269) | `map_shared` | 231 | 269 |
| [arceos/modules/axmm/src/aspace.rs](../arceos/modules/axmm/src/aspace.rs#L303) | `map_filecache` | 不存在 | 303 |
| [arceos/modules/axmm/src/aspace.rs](../arceos/modules/axmm/src/aspace.rs#L330) | `map_filecache_shared` | 不存在 | 330 |
| [arceos/modules/axmm/src/aspace.rs](../arceos/modules/axmm/src/aspace.rs#L376) | `populate_area` | 281 | 376 |
| [arceos/modules/axmm/src/aspace.rs](../arceos/modules/axmm/src/aspace.rs#L633) | `handle_page_fault` | 538 | 633 |
| [arceos/modules/axmm/src/aspace.rs](../arceos/modules/axmm/src/aspace.rs#L761) | `try_clone` | 595 | 761 |
| [arceos/modules/axmm/src/aspace.rs](../arceos/modules/axmm/src/aspace.rs#L906) | `handle_cow_fault` | 703 | 906 |
| [arceos/modules/axmm/src/backend/alloc.rs](../arceos/modules/axmm/src/backend/alloc.rs#L69) | `dealloc_frame` | 69 | 69 |
| [arceos/modules/axmm/src/backend/alloc.rs](../arceos/modules/axmm/src/backend/alloc.rs#L138) | `unmap_alloc` | 121 | 138 |
| [arceos/modules/axmm/src/backend/alloc.rs](../arceos/modules/axmm/src/backend/alloc.rs#L178) | `handle_page_fault_alloc` | 144 | 178 |
| [core/src/mm.rs](../core/src/mm.rs#L237) | `map_elf` | 62 | 237 |
| [core/src/mm.rs](../core/src/mm.rs#L321) | `load_user_app` | 119 | 321 |
| [core/src/mm.rs](../core/src/mm.rs) | `insert_elf_cache` | 98 | 已移除 |
| [core/src/page_cache.rs](../core/src/page_cache.rs#L42) | `FilePageCache` | 不存在 | 42 |
| [core/src/page_cache.rs](../core/src/page_cache.rs#L390) | `get_or_create_file_cache` | 不存在 | 390 |
| [api/src/imp/mm/mmap.rs](../api/src/imp/mm/mmap.rs#L586) | `sys_mmap` | 79 | 586 |
| [api/src/imp/mm/mmap.rs](../api/src/imp/mm/mmap.rs#L1150) | `sys_msync` | 225 | 1150 |
| [api/src/imp/mm/mmap.rs](../api/src/imp/mm/mmap.rs#L942) | `sys_madvise` | 217 | 942 |
| [api/src/imp/mm/mmap.rs](../api/src/imp/mm/mmap.rs#L33) | `sys_mincore` | 不存在 | 33 |
| [api/src/imp/mm/mmap.rs](../api/src/imp/mm/mmap.rs#L1112) | `sys_mlock` | 不存在 | 1112 |
| [api/src/imp/mm/brk.rs](../api/src/imp/mm/brk.rs#L7) | `sys_brk` | 5 | 7 |
| [api/src/imp/task/clone.rs](../api/src/imp/task/clone.rs#L120) | `sys_clone` | 83 | 120 |
| [api/src/imp/task/execve.rs](../api/src/imp/task/execve.rs#L51) | `sys_execve` | 14 | 51 |
| [api/src/imp/ipc/shm.rs](../api/src/imp/ipc/shm.rs#L585) | `inherit_proc_shm` | 不存在 | 585 |
| [api/src/imp/ipc/shm.rs](../api/src/imp/ipc/shm.rs#L607) | `sys_shmget` | 316 | 607 |
| [api/src/imp/ipc/shm.rs](../api/src/imp/ipc/shm.rs#L687) | `sys_shmat` | 363 | 687 |
| [api/src/imp/ipc/shm.rs](../api/src/imp/ipc/shm.rs#L809) | `sys_shmctl` | 459 | 809 |
| [core/src/vfs/tmp.rs](../core/src/vfs/tmp.rs#L100) | `reclaim_all_tmpfs` | 不存在 | 100 |

## 17. 验证范围与后续验证矩阵

### 17.1 本轮已做的检查

- 精确匹配基线提交说明，确认 BASE 是 HEAD 祖先。
- 对比基线和当前源码，辅助使用 `git diff -w` 排除纯空白干扰。
- 检索 FileCacheShared、映射登记、fork/exec/exit、写入失效的实际调用点。
- 两个交叉目标的 `cargo tree --offline --locked -e features -i axmm`，核对 COW 条件。
- 核对新文档中的本地源码链接、行号范围及 Markdown 基本完整性。

没有运行编译和 QEMU，也没有核实历史测试日志是否与当前 HEAD、同一磁盘和相同配置对应。因此本报告不列测试通过率或性能实测值。文档变更不触发 testcase 代码修改后的双架构运行流程。

### 17.2 后续针对机制的验证建议（本轮未执行）

| 机制 | 应验证的行为 |
| --- | --- |
| 匿名 lazy / mincore | 触页前后 0→1、跨 VMA/空洞、向量指针错误 |
| COW | 父子对同页写入互不影响，内核 copyout 也隔离，多核并发 fork/write |
| FileCache | 冷/热 exec 的驻留页数和实际 I/O；fork 前后的重定位内容 |
| mprotect | 缓存页 RO→RW 后另一进程是否仍见原内容；PROT_NONE/NX 访问能否拒绝 |
| WIPEONFORK | 父不变子全零，覆盖未驻留和已驻留页、重复 fork |
| 共享文件 | 两个独立映射/两个进程、不同 offset、关闭 fd 后 msync、部分 munmap |
| exec | 不存在/非法 ELF 保留旧映射，多线程静止点，旧登记和 heap 状态重置 |
| brk | 初始查询、增长到上限、缩小再增长、fork/exec 后 top |
| 回收 | 循环 exec/fork/exit 后 UserMem/PageTable 统计是否收敛 |
| shm | ABI 字段、权限、限额、fork nattch、重复挂接、SHM_RND |
| SMP | 页表降权/重映射/释放后远核不再命中旧翻译；LA ACK 不跨代 |

在本仓库工作流中，应先用 Docker 运行 RV 的单个相关用例，证据充分后再运行 LA，并抽查已通过的相关用例；不能把只编译成功当成机制正确。可从已有 `madvise*`、`msync*`、`shm*` 等测试及专门的 fork/exec 压力程序切入，实际 case 名称应先核对磁盘和测试脚本。

## 18. 复现本文比较的方法

以下命令在仓库根目录执行。`BASE/TARGET` 是本次固定快照，而非随未来提交变化的 HEAD：

```bash
BASE=c0e82013acde7acfc92b3b832c8b98b6a610b14f
TARGET=28bb3eabca9fa9ab5810f8b1777fa1ce945efa1e

git log --all --format='%H %s' --grep='main.f3950798430c9573d702bf2e1f9456f985e2200f' --fixed-strings
git merge-base --is-ancestor "$BASE" "$TARGET"

# 上游完整架构与关键实现
git show "$BASE:arceos/modules/axmm/src/aspace.rs"
git show "$BASE:arceos/modules/axmm/src/backend/mod.rs"
git show "$BASE:core/src/mm.rs"
git show "$BASE:api/src/imp/mm/mmap.rs"
git show "$BASE:api/src/imp/task/execve.rs"
git show "$BASE:core/Cargo.toml"

# 净差异（-w 用于阅读时去掉空白噪声）
git diff -w "$BASE" "$TARGET" -- arceos/modules/axmm core/src/mm.rs core/src/page_cache.rs
git diff -w "$BASE" "$TARGET" -- api/src/imp/mm api/src/imp/ipc/shm.rs api/src/imp/task
git diff -w "$BASE" "$TARGET" -- config core/Cargo.toml vendor/page_table_entry/src/arch/loongarch64.rs vendor/page_table_multiarch/src

# 在当前树核对后端是否被调用、生命周期挂钩和条件编译
rg -n 'map_filecache_shared|clone_process_file_mappings|clear_process_file_mappings|flush_process_file_mappings' api core arceos/modules/axmm
rg -n 'cow|axmm' core/Cargo.toml api/Cargo.toml Cargo.toml arceos/modules/axmm/Cargo.toml

# 仅解析交叉目标依赖，不执行 host 编译
cargo +nightly-2025-05-20 tree --offline --locked --target riscv64gc-unknown-none-elf -e features -i axmm --depth 1
cargo +nightly-2025-05-20 tree --offline --locked --target loongarch64-unknown-none -e features -i axmm --depth 1
```

建议阅读代码的主链为：`axalloc → axhal/paging → axmm/aspace + backend → core/mm + page_cache → mmap/clone/execve → src/mm`。先理解上游的所有权和页表分层，再看改动，才能分清新增机制、构建开关、场景适配和仍待完成的语义。
