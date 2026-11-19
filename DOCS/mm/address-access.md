# 地址访问流程与 Backend

本文从用户程序的一次读、写或取指开始，说明本项目如何使用页表、VMA、Backend 和缓存完成地址访问。主线使用 RISC-V、4 KiB 页；LoongArch 的差异在相关位置单独说明。

依据代码快照 `28bb3eabca9fa9ab5810f8b1777fa1ce945efa1e`，整理于 2026-11-16。文中的地址和内容值为教学示例，源码链接指向本地实现；本轮只整理文档，没有运行示例或内核测试。与上游的差异及完整限制另见 [内存管理](memory-management.md)。

阅读导航：

- [先分清参与者](#1-先分清地址访问中的参与者)
- [映射建立过程](#2-访问之前映射怎样建立)
- [访问成功的硬件路径](#3-已有可用映射时cpu-直接完成访问)
- [缺页进入软件路径](#4-缺页后怎样找到-backend)
- [匿名内存示例](#5-例一首次写入匿名内存)
- [文件映射和缓存示例](#6-例二读取文件缓存映射)
- [共享内存与 Linear](#7-例三共享内存与-linear-映射)
- [COW 写缺页](#8-例四fork-之后写入-cow-页面)
- [内核读写用户数据](#9-内核访问用户地址时还有另一条入口)
- [Backend 的完整职责](#10-backend-不只参与缺页)
- [当前实现与常规语义的差别](#11-阅读当前代码时需要保留的边界)
- [调用链和源码索引](#12-按代码追踪一次访问)

## 1. 先分清地址访问中的参与者

例如用户代码执行：

```c
char value = *p;  // 读
*p = 'A';        // 写
```

最终由 CPU 执行 load/store 指令。执行用户程序的机器指令也需要取指，同样涉及地址翻译和执行权限检查。

| 参与者 | 负责什么 | 是否每次普通访问都进入它的软件函数 |
| --- | --- | --- |
| MMU | 根据页表进行地址翻译和权限检查 | 硬件参与，无需调用 Rust 函数 |
| TLB | 缓存地址翻译及权限，减少重复查页表 | 硬件管理 |
| PTE / 页表 | 描述当前虚拟页对应哪一物理页、具有什么权限 | 硬件可直接读取；内核修改 |
| VMA / MemoryArea | 描述某段虚拟地址的范围、权限和后端策略 | 不在普通硬件访问路径中查询 |
| AddrSpace | 组织一个地址空间的 VMA 集合和页表 | 建映射、缺页、改权限等操作时参与 |
| Backend | 决定这个 VMA 的物理页来源、建映射方式、补页和撤销策略 | 由内核在相应管理路径中调用 |
| FilePageCache | 按文件页保存可复用物理帧 | FileCache 后端需要取得文件页时参与 |

**CPU 不认识 `Backend::Alloc` 或 `Backend::FileCache` 这些 Rust 类型。Backend 把策略落实为 PTE 后，CPU 就依据 PTE 访问物理页。**

### 1.1 同一个虚拟地址有三种不同的信息

假设 `p=0x6000_1008`，页大小为 `0x1000`：

```text
虚拟页起点：0x6000_1000
页内偏移：  0x8

VMA：  [0x6000_0000, 0x6000_2000)，用户可读写，Alloc 后端
PTE：  虚拟页 0x6000_1000 → 物理页 P1（可能尚未建立）
数据： 如果映射有效，访问物理页 P1 的偏移 0x8
```

VMA 存在不保证有 PTE；PTE 存在也不保证允许这次访问，例如 COW 页暂时不可写。它们分别描述区域策略和硬件当前可用的翻译。

### 1.2 结构体关系

[AddrSpace](../arceos/modules/axmm/src/aspace.rs#L19) 的主干是：

```rust
pub struct AddrSpace {
    va_range: VirtAddrRange,
    areas: MemorySet<Backend>,
    pt: PageTable,
}
```

而 [MemoryArea](../vendor/memory_set/src/area.rs#L12) 保存：

```rust
pub struct MemoryArea<B: MappingBackend> {
    va_range: AddrRange<B::Addr>,
    flags: B::Flags,
    backend: B,
}
```

因此并不是“整个进程只选择一个 Backend”：同一个进程可以有多个 VMA，分别使用 Linear、Alloc、Shared、FileCache。

## 2. 访问之前：映射怎样建立

程序加载、mmap、shmat 等操作先决定创建什么区域。以匿名私有 mmap 为例，syscall 选择 `Alloc(populate=false)`；信号跳板选择 Linear；shmat 选择 Shared。

整体调用关系是：

```text
sys_mmap / sys_shmat / ELF 加载器
    ↓
AddrSpace::map_alloc / map_shared / map_linear / map_filecache
    ↓ 创建 MemoryArea，保存范围、权限和 Backend
MemorySet::map(area, pt, unmap_overlap)
    ↓ 检查 VMA 冲突
MemoryArea::map_area(pt)
    ↓
Backend::map(start, size, flags, pt)
    ↓ 根据后端类型选择实际实现
可能立刻安装 PTE，也可能先保持空洞
    ↓ 成功后
MemorySet 登记这个 VMA
```

[MemorySet::map](../vendor/memory_set/src/set.rs#L113) 先调用 `area.map_area()`，成功后插入 VMA；[MemoryArea::map_area](../vendor/memory_set/src/area.rs#L75) 再调用 `self.backend.map(...)`。上层负责区域组织，后端负责映射策略，底层 PageTable 负责实际修改 PTE。

### 2.1 map 成功不一定意味着数据页已经准备好

| 后端 | `Backend::map()` 的主要效果 |
| --- | --- |
| Linear | 把外部已有物理地址按固定偏移映射到虚拟地址 |
| Alloc，populate=true | 申请数据页并建立映射；当前立即分配路径先清零 |
| Alloc，populate=false | 暂不申请数据页、不建立该区间的数据页 PTE，等待补页 |
| Shared | 新建或复用 SharedPages，把已有页映射进来 |
| FileCache | 暂不安装数据页 PTE，缺页时向 provider 请求缓存帧 |
| FileCacheShared | 同样延迟安装 PTE；该底层后端尚未接入当前 mmap 主路径 |

所以 `map_filecache()` 成功时，可以只有 VMA 和 provider 信息，尚无用户 PTE。反过来，缓存里可能早已有物理帧，只是这个进程还没有映射它。

### 2.2 为什么有两层 map_linear

- [AddrSpace::map_linear](../arceos/modules/axmm/src/aspace.rs#L175)：校验范围和对齐，计算 VA−PA 偏移，创建 VMA，并交给 MemorySet。
- [Backend::map_linear](../arceos/modules/axmm/src/backend/linear.rs#L15)：利用固定偏移调用 `PageTable::map_region()` 写入页表。

它们通过 `MemoryArea → Backend::map()` 串起来，不是两个互相独立的映射选择。前者管理区域，后者落实该区域的映射策略。

## 3. 已有可用映射时：CPU 直接完成访问

正常情况下，不管数据来自文件、匿名页还是 shm，已安装且权限满足的 PTE 都可以走相同硬件路径：

```mermaid
flowchart TD
    A[用户 load / store / 取指] --> B[检查 TLB 翻译和权限]
    B -->|命中且允许| C[得到物理地址并访问数据或指令]
    B -->|未命中| D[MMU 根据当前页表根查页表]
    D -->|PTE 有效且允许| E[缓存翻译到 TLB]
    E --> C
    D -->|映射或权限不满足| F[页异常进入内核]
    B -->|缓存权限不允许| F
```

RISC-V 的当前页表根由 `satp` 选择，项目使用 Sv39；[write_page_table_root](../arceos/modules/axhal/src/arch/riscv/mod.rs#L63) 负责写入相应配置。任务切换到不同页表根时，[TaskContext::switch_to](../arceos/modules/axhal/src/arch/riscv/context.rs#L393) 更新硬件页表根。

**TLB 未命中不等于发生缺页。** 如果硬件查页表能得到有效且允许访问的 PTE，就可以完成这次访问，不需要进入 Rust 缺页处理函数。数据本身还可能由 CPU 的数据/指令缓存提供，这又不同于 TLB 的翻译缓存。

此时不会因为页面最初来自文件，就在每次读一个字节时调用 `FilePageCache::get_page()`，更不会每次访问文件系统或块设备。Backend 的准备工作已经体现在当前映射中。

## 4. 缺页后：怎样找到 Backend

### 4.1 RISC-V trap 入口识别访问类型

CPU 发生页异常时，转入 `stvec` 指定的 trap 入口；[trap.S](../arceos/modules/axhal/src/arch/riscv/trap.S#L54) 保存现场，再调用 `riscv_trap_handler()`。

[trap.rs](../arceos/modules/axhal/src/arch/riscv/trap.rs#L55) 从 `scause/stval` 读取异常原因和地址，区分：

| 异常 | 传入通用内存管理的访问标志 |
| --- | --- |
| LoadPageFault | READ |
| StorePageFault | WRITE |
| InstructionPageFault | EXECUTE |

用户态异常再补 USER 标志。`stval` 在这里表示出错的访问地址，`sepc` 表示发生异常的指令位置，二者不能混淆。

RISC-V 用户页表已包含高地址内核映射，trap 代码本身处于内核 `.text`，普通 trap 进出不需要采用 rCore 教程的专用 trampoline 来切换两套页表；这也不是信号返回用的 `signal_trampoline`。详见 [copy_from_kernel](../core/src/mm.rs#L205)。

### 4.2 Starry 获取当前进程的 AddrSpace

架构层通过 `handle_trap!(PAGE_FAULT,...)` 调用 [src/mm.rs 注册的处理函数](../src/mm.rs#L41)，再进入：

```rust
ext.process_data()
    .aspace
    .lock()
    .handle_page_fault(vaddr, access_flags)
```

这一步找的是**当前进程**的地址空间，不是直接去全局缓存里搜地址。对于用户栈范围，这层还检查 RLIMIT_STACK；内核态访问用户页的准入条件见第 9 节。

### 4.3 AddrSpace 找 VMA，再选择处理策略

[AddrSpace::handle_page_fault](../arceos/modules/axmm/src/aspace.rs#L633) 会查找包含 fault 地址的区域：

```rust
if let Some(area) = self.areas.find(vaddr) {
    let orig_flags = area.flags();
    // COW、权限分支等……
    area.backend().handle_page_fault(vaddr, orig_flags, &mut self.pt)
}
```

上面是截取主干的示意，当前完整实现会优先检查 COW，并有放宽权限、自动补 VMA 的兼容分支，第 11 节专门说明。

[Backend::handle_page_fault](../arceos/modules/axmm/src/backend/mod.rs#L224) 再按类型分发：

```text
Alloc               → 分配新帧，清零或调用 PageFiller，然后建 PTE
FileCache           → 向 provider 取缓存帧，以私有文件缓存策略建 PTE
FileCacheShared     → 向 provider 取缓存帧，保留共享可写策略
Linear / Shared     → 该后端没有常规 lazy 补页路径，返回 false
```

Linear/Shared 的“返回 false”指这个后端函数本身；完整 AddrSpace 可能在调用后端前就完成 COW 等处理，不能推断任何落在这些 VMA 的 fault 都必然直接退出。

### 4.4 修复后重新执行原指令

修复映射或权限、完成必要的 TLB 同步后，trap 返回，CPU 重试原来的访问指令。

可以对照 `trap.rs`：系统调用 `UserEnvCall` 会把 `sepc` 增加 4，缺页分支没有做这一步。缺页修复后要重新执行失败的 load/store/取指，而不是跳过它。

如果无法修复，当前 `src/mm.rs` 调用 `force_exit_current(139)`；并不是让用户指令无限重试，也不是完整的可捕获 SIGSEGV 递送语义。

## 5. 例一：首次写入匿名内存

假设用户执行：

```c
char *p = mmap(NULL, 8192, PROT_READ | PROT_WRITE,
               MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
p[0] = 'A';
p[4096] = 'B';
```

为便于说明，假设 mmap 返回 `0x6000_0000`，不把它当作每次运行的固定返回值。

### 5.1 mmap 刚返回

[sys_mmap](../api/src/imp/mm/mmap.rs#L664) 对匿名私有映射通常选择 `Alloc(populate=false,page_filler=None)`：

```text
VMA：[0x6000_0000, 0x6000_2000)，USER | READ | WRITE

第一页 PTE：没有对应数据页映射
第二页 PTE：没有对应数据页映射
```

这里 VMA 已占用地址空间，但两页用户数据尚未分配。内核的 VMA 元数据、页表结构等自身仍可能占用内存，不能理解成 mmap 完全没有内存开销。

### 5.2 写 p[0]

```text
写 0x6000_0000
  → StorePageFault
  → 找到 Alloc VMA
  → Backend::handle_page_fault_alloc
  → alloc_frame(true, Size4K)，得到零初始化帧 P0
  → pt.map(0x6000_0000, P0, Size4K, USER|READ|WRITE)
  → 刷新相应翻译
  → 返回并重试，P0 的第 0 字节变成 'A'
```

[alloc.rs](../arceos/modules/axmm/src/backend/alloc.rs#L205) 中，`page_filler.is_none()` 决定新分配时直接清零。底层 [PageTable::map](../vendor/page_table_multiarch/src/bits64.rs#L63) 会按页大小向下对齐映射地址，因此后续访问 `p[8]` 翻译到的是同一帧 P0 加偏移 8。

### 5.3 写 p[4096]，再访问第一页

写第二页会走一次相同补页流程，得到 P1。此后：

```text
0x6000_0000 → P0，开头是 'A'
0x6000_1000 → P1，开头是 'B'
```

再读写第一页且权限允许时，走硬件路径，不再调用 Alloc 后端。`populate=true` 的区别只是这些数据页提前在建映射时分配，并不改变准备好之后的普通访问路径。

## 6. 例二：读取文件缓存映射

假设已有一个只读文件 VMA，使用 `Backend::FileCache`：

```text
用户虚拟区：[0x6000_0000, 0x6000_2000)
对应文件起始偏移：0x2000
provider：该文件的 FilePageCache
当前用户 PTE：尚未安装
```

### 6.1 第一次访问第二页

访问 `0x6000_1000` 时，FileCache 后端根据映射信息得到文件偏移 `0x3000`，向 `provider.get_page()` 请求这一页。具体计算和页对齐见 [filecache.rs](../arceos/modules/axmm/src/backend/filecache.rs#L145)。

```text
FileCache 后端：确定需要哪个文件页
    ↓
FilePageCache：查找这个文件页对应的物理帧
    ├─ 已缓存：返回已有帧 P
    └─ 未缓存：分配帧 P，read_at 填充，保存后返回
    ↓
FileCache 后端：pt.map(用户地址, P, 权限)
```

**FileCache 是 VMA 的映射策略，FilePageCache 是文件数据缓存。** 两者由 `FilePageProvider` trait 连接，名字相近但不是两个相同缓存。

### 6.2 另一个进程访问同一文件页

如果另一进程使用同一 provider，它第一次触页可能也需要建 PTE，但不必为目标页重新分配并拷贝一份数据：

```text
进程 A 的 PTE ──┐
                ├──→ 文件页缓存帧 P
进程 B 的 PTE ──┘
```

两进程的虚拟地址可以不同。各自 PTE 建好后，正常读取不再经过 provider。目标页命中仍可能伴随额外的邻页预读，不能断言整个 get_page 调用没有其他 I/O。

### 6.3 PageFiller 路径与 FileCache 路径不同

`Alloc+PageFiller` 在需要补页时，先申请**自己的数据帧**，再让闭包读文件填入；FileCache 则可以直接映射 provider 提供的已有缓存帧。

| 路径 | 新页内容来源 | 数据帧来源 |
| --- | --- | --- |
| 匿名 Alloc | 零初始化 | Alloc 申请 |
| Alloc+PageFiller | 回调填充，例如从文件读取 | Alloc 申请 |
| FileCache | provider 缓存的文件内容 | provider 返回，可被多个映射复用 |

当前私有可写文件 mmap 回退通常仍 `populate=true`，首次由 syscall 尾部主动读取和写入，不一定等首次 fault 再调用 filler。不能把“后端保存了 filler”直接理解成“本次 mmap 必然 lazy”。

### 6.4 块缓存在哪里参与

目标文件页不在 FilePageCache、且后备文件位于 ext4 时，读取可进入：

```text
FilePageCache → 文件 read_at → lwext4 块缓存 → 块设备
```

块缓存缓存逻辑块，文件页缓存缓存可映射帧；都不是 CPU 的 TLB。两层缓存的收益、重复拷贝和一致性代价见 [内存管理第 3.6 节](memory-management.md#36-已有块缓存为什么还需要-pagecache)。

## 7. 例三：共享内存与 Linear 映射

### 7.1 System V shm：多数准备工作发生在 shmat

第一次 shmat 调用 `map_shared(...,None,...)` 分配 SharedPages；后续进程调用 `map_shared(...,Some(pages),...)` 复用已有页。`Backend::Shared::map` 当时就安装 PTE。

```text
A 的 shmat → 分配共享帧 P，建立 A 的 PTE
B 的 shmat → 复用共享帧 P，建立 B 的 PTE

A 写共享数据 → 硬件访问 P
B 读共享数据 → 硬件访问 P
```

通常不需要每次读写都调用 shm 管理器或 Backend；应用层同步仍由信号量、进程共享锁或正确的原子协议完成。内核管理表的锁不会包围用户态的每次访问。

Shared 的主要职责在建映射、复用所有权以及撤销映射，正常情况下不需要 lazy 补页。fork 也应保留显式共享语义，不把这类数据一律转成私有 COW；当前宽松写缺页分支的边界见第 11 节。

### 7.2 Linear：映射的物理页原本就存在

信号 trampoline 是项目中具体例子：[map_trampoline](../core/src/mm.rs#L217) 把内核已有的跳板代码物理页映射到用户地址 `0x4001_0000`，权限为 USER|READ|EXECUTE。

```text
map_linear → 建立 PTE
    ↓
用户取指执行 signal trampoline → 硬件翻译到已有代码页
    ↓ ecall
进入内核处理 rt_sigreturn
```

这里的 ecall 是代码主动发起系统调用，不是缺页；该跳板和高地址 `trap.S` 是不同代码。多个进程可通过 Linear 指向同一代码页，但 Linear 不负责释放原有内核代码页。

## 8. 例四：fork 之后写入 COW 页面

**不是所有页异常都表示“没有物理页”。** COW 是“已有 PTE 和物理页，但暂时没有写权限”的典型情况。

本仓库当前默认为 RV 开启 `cow`；LA 默认未开启，不能把以下 COW 分支视为默认 LA 行为。配置入口是 [core/Cargo.toml](../core/Cargo.toml#L46)。

假设 fork 前父进程有一页可写私有数据，内容为 42。fork 后：

```text
父 VMA：仍允许写       父 PTE：暂时只读 ──┐
                                        ├→ 物理页 P，引用数 2
子 VMA：仍允许写       子 PTE：暂时只读 ──┘
```

父子读取都可以直接走硬件。子进程写入时：

```text
写访问遇到只读 PTE
  → StorePageFault
  → AddrSpace::handle_page_fault
  → 查询现有 PTE
  → AddrSpace::handle_cow_fault
      引用数为 1：恢复当前页写权限
      引用数大于 1：申请新帧、复制当前内容、改映射并调整引用
  → TLB 同步
  → 重试写入
```

关键是：**本项目 COW 的核心处理在 AddrSpace 层，不是由普通 Alloc::handle_page_fault_alloc 再分配零页完成。** 分配/释放帧等机制仍会复用 axmm 的底层工具。

若子进程拆出 P2 并写成 100：

```text
父进程 → P，内容 42
子进程 → P2，内容 100
```

此时若用文件 filler 重读或直接补零来代替复制，会丢掉 fork 时应该继承的已有内容。COW 复制的是当前物理页，包括父进程 fork 之前的修改。

权限下降、重映射和旧帧回收必须衔接 TLB 同步，否则 CPU 可能继续按旧翻译访问。当前各架构的同步和释放顺序并不完全相同，详见 [内存管理第 7、11 节](memory-management.md)。

## 9. 内核访问用户地址时，还有另一条入口

### 9.1 syscall 可以先准备页面，再访问

例如内核要把结果写回用户缓冲区，可以先通过 [UserPtr::check_region](../api/src/ptr.rs#L9) 检查：

```text
用户指针的地址与类型对齐
  → check_region_access：检查 VMA 覆盖和访问权限
  → populate_area：准备页面，必要时补页或处理 COW
  → 执行数据读写
```

[populate_area](../arceos/modules/axmm/src/aspace.rs#L376) 是主动准备，不要求 CPU 先触发异常；它能在 PTE 缺失时调用后端补页，也能在有写意图时尝试 COW。因此 `Backend::handle_page_fault()` 虽然以 fault 命名，也会被软件主动补页路径复用。

### 9.2 AddrSpace::read/write 是软件遍历映射

[AddrSpace::write](../arceos/modules/axmm/src/aspace.rs#L571) 不是把用户地址直接交给 CPU 去触发用户页的写缺页，而是：

```text
软件查询用户页表，得到物理地址
    ↓
phys_to_virt：找到物理页的内核直接映射地址
    ↓
内核通过这个地址 copy_nonoverlapping
```

页不存在时，它可能返回错误；只读 COW PTE 也不会因为使用内核别名写入而自动按用户写权限触发 COW。因此需要调用者预先补页、检查权限和私有化，不能把直接调用 AddrSpace::write 当作完整的安全 copyout。

新增的 `UserPtr::write_bytes()` 先执行 check_region，再调用 AddrSpace::write，是两层组合；WIPEONFORK 直接调用 write 的隔离风险则另见主文档。

### 9.3 内核直接解引用用户地址也可能 fault

项目保留 `access_user_memory()` 标记。在 `src/mm.rs` 中，内核访问用户范围的异常还可能被放行处理，即使未设置该标记。发生异常后仍需获取当前进程 AddrSpace，选择 COW 或后端。

这条兼容路径不表示内核可以任意安全解引用地址，非法指针、锁重入和退出语义仍需要调用者正确处理。

## 10. Backend 不只参与缺页

### 10.1 生命周期中的四类职责

| 阶段 | 接口 | Backend 的角色 |
| --- | --- | --- |
| 建立区域 | MappingBackend::map | 决定立即映射、分配页、复用页，或保留 lazy 空洞 |
| 补齐缺失页 | Backend::handle_page_fault | 按后端来源取得数据页并建 PTE，或返回不能处理 |
| 修改权限 | MappingBackend::protect | 更新已有 PTE、适配 lazy 空洞和架构同步 |
| 撤销区域 | MappingBackend::unmap | 撤销 PTE，并按页所有权释放或减少引用 |

fork 也要依据 Backend 决定继承方式，但实际遍历和 COW 克隆的组织由 `AddrSpace::try_clone()` 完成，不是所有策略都塞在一个后端方法里。

### 10.2 为什么撤销也需要区分 Backend

| 后端 | 撤销当前映射后，数据页怎样处理 |
| --- | --- |
| Linear | 不释放外部已有数据页，例如内核跳板代码 |
| Alloc | 释放该映射的数据页引用，满足条件时归还分配器 |
| Shared | 移除映射，SharedPages 最后一个持有者消失后逐帧释放 |
| FileCache | 移除 PTE 和相应映射引用，保留缓存所有者；当前私有副本等回收仍有缺口 |

只看 PTE 里的物理地址，无法充分知道这页是否是内核代码、进程独占页或缓存持有页。Backend 保存策略和所有权线索，让内核选择相应的撤销方法。

### 10.3 mprotect 不只是改 VMA 字段

[AddrSpace::protect](../arceos/modules/axmm/src/aspace.rs#L581) 当前先 populate_area，再调用 MemorySet::protect，经后端更新 PTE。修改 VMA 权限但不修改硬件映射，CPU 不会因为 Rust 对象字段变化而自动改变访问权限。

反过来，COW 会有意保留 VMA 的写许可、暂时撤掉 PTE 写许可，表示“可以写，但写之前要由内核拆分”。两套权限服务不同层次，不能要求在所有时刻逐位相同。

## 11. 阅读当前代码时需要保留的边界

前面说明机制分工和正常路径；当前源码还有场景适配分支，不能把它自动当作标准 Linux 权限模型：

1. `AddrSpace::handle_page_fault()` 在检查 VMA 权限前，可能对 WRITE+已有 PTE 进入 COW；没有明确按后端类型和原始写许可完整区分。
2. VMA 权限不足时，可能用 `orig_flags|access_flags` 调用后端放宽访问，而不是直接拒绝。
3. 没有 VMA 的部分读写 fault 会自动创建一页；第 0 页还有绕过 VMA、直接安装 PTE 的特殊路径。
4. Alloc fault 处理不再因 populate=true 就拒绝，可能修复已有 PTE 权限或补建缺失页。
5. 文件 filler 收到原始 fault 地址，非页首偏移处理需要复核；文件读取错误也没有完整向上传递。
6. FileCacheShared 只是底层接口，当前共享文件 mmap 实际仍使用 SharedPages 和显式回写登记。
7. FilePageCache 没有完整 eviction/Drop 回收；FileCache 的 COW 私有帧撤销也有回收缺口。

因此分析某次实际 fault 时，应顺序看“AddrSpace 是否先处理 COW/兼容分支 → 是否真正调用后端 → 后端改变了什么 PTE”，不能只凭 VMA 类型推断最终结果。以上是静态代码观察，不是本轮新复现的测试结论。

LoongArch 还使用 PGDL/PGDH 分离用户与内核页表，trap 和 TLB 机制也不同。本文硬件主线限定 RV；“VMA 选择策略、Backend 提供映射机制”的分工可用于理解两架构，但不能照搬 satp、stvec、sret 等具体步骤。

## 12. 按代码追踪一次访问

下面是两条最需要区分的调用链：

```text
普通访问成功：
用户指令 → TLB / MMU / PTE → 物理页

发生页异常：
用户指令
  → trap_vector_base / trap.S
  → riscv_trap_handler / trap.rs
  → PAGE_FAULT 注册处理器 / src/mm.rs
  → 当前进程 AddrSpace::handle_page_fault
      ├→ AddrSpace::handle_cow_fault
      └→ MemoryArea.backend().handle_page_fault
          ├→ Alloc：申请帧 → 清零或 filler → map
          └→ FileCache：provider.get_page → map
  → 按路径进行 TLB / 指令同步
  → trap 返回，重试用户指令
```

| 要回答的问题 | 代码入口 |
| --- | --- |
| 当前区域是什么后端？ | [MemoryArea::backend](../vendor/memory_set/src/area.rs#L58) |
| 创建区域会不会立刻分配？ | [Backend::map](../arceos/modules/axmm/src/backend/mod.rs#L149) |
| 异常是读、写还是取指？ | [RV trap 分发](../arceos/modules/axhal/src/arch/riscv/trap.rs#L70) |
| 找哪个进程的空间？ | [Starry fault 入口](../src/mm.rs#L19) |
| 是否先走 COW/权限兜底？ | [AddrSpace fault](../arceos/modules/axmm/src/aspace.rs#L633) |
| 匿名页和文件填充页如何分配？ | [Alloc fault](../arceos/modules/axmm/src/backend/alloc.rs#L178) |
| 文件帧如何映射给进程？ | [FileCache fault](../arceos/modules/axmm/src/backend/filecache.rs#L118) |
| 页是否已缓存？ | [FilePageCache::populate](../core/src/page_cache.rs#L84) |
| 页表项怎样被修改？ | [PageTable::map/remap/protect](../vendor/page_table_multiarch/src/bits64.rs#L63) |
| syscall 主动准备用户页？ | [check_region](../api/src/ptr.rs#L9)、[populate_area](../arceos/modules/axmm/src/aspace.rs#L376) |
| unmap 后释放哪类页？ | [Backend::unmap](../arceos/modules/axmm/src/backend/mod.rs#L178) |

阅读时抓住这个分界：**映射可用时，硬件按 PTE 访问；需要建立、修复或撤销映射时，内核结合 VMA 和 Backend 管理它。**
