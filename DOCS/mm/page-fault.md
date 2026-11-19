# 缺页异常处理

本文沿着当前源码追踪一次缺页：**CPU 如何进入内核，谁找到当前进程的 VMA，谁修改页表，修好后又从哪里继续执行。** 主线用 RISC-V 举例，最后说明 LoongArch 的入口差异。地址和数据均为示例。

## 1. 先看完整调用链

假设用户程序执行 `*p = 'A'`，`p` 位于一段延迟分配的匿名映射中。此时 `mmap` 已经登记了 VMA，但还没有为这一页建立页表项（PTE）。CPU 执行写指令时无法通过当前页表完成访问，于是触发写缺页。

沿着这次写缺页读源码：表中链接指向调用点或函数定义；若预览器只打开文件，可以搜索链接中的符号名。

| 顺序 | 从哪里跟进去 | 这一步做什么 |
| --- | --- | --- |
| 1 | [trap_vector_base](../../arceos/modules/axhal/src/arch/riscv/trap.S#L54) → [riscv_trap_handler](../../arceos/modules/axhal/src/arch/riscv/trap.rs#L55) | CPU 跳到 `stvec` 指定的汇编入口，入口保存寄存器并调用 Rust。 |
| 2 | [StorePageFault](../../arceos/modules/axhal/src/arch/riscv/trap.rs#L73) → [handle_trap!(PAGE_FAULT, …)](../../arceos/modules/axhal/src/arch/riscv/trap.rs#L42) | 架构层把异常解释为写访问，将故障地址交给注册的处理函数。 |
| 3 | [Starry 的 handle_page_fault](../../src/mm.rs#L42) → [handle_user_page_fault](../../src/mm.rs#L19) | 取当前任务所属进程，锁住它的地址空间。 |
| 4 | [AddrSpace::handle_page_fault](../../arceos/modules/axmm/src/aspace.rs#L633) → [Backend::handle_page_fault](../../arceos/modules/axmm/src/backend/mod.rs#L224) | 找到 `p` 所在的匿名 VMA。示例中还没有 PTE，因此进入 `Alloc` 后端。 |
| 5 | [handle_page_fault_alloc](../../arceos/modules/axmm/src/backend/alloc.rs#L178) → [pt.map](../../arceos/modules/axmm/src/backend/alloc.rs#L226) | 分配零初始化物理页，安装可写 PTE。 |
| 6 | [RESTORE_REGS 和 sret](../../arceos/modules/axhal/src/arch/riscv/trap.S#L76) | 回到原指令重试。这一次写入 `'A'` 的是用户指令。 |

**三个同名函数各管一层**：架构层整理异常信息，Starry 层找到当前进程，`AddrSpace` 层根据地址空间的状态决定处理方式。`Backend` 只负责对应区域的具体补页工作，COW 则可以由 `AddrSpace` 直接处理。

## 2. CPU 怎么进入 Starry 的函数

1. **CPU 先进入汇编。** [RISC-V cpu_init()](../../arceos/modules/axhal/src/arch/riscv/mod.rs#L203) 通过 `set_trap_vector_base()` 将 `stvec` 设为 Direct 模式，指向 [trap_vector_base](../../arceos/modules/axhal/src/arch/riscv/trap.S#L54)。这个入口区分用户态和内核态来源，保存寄存器，将 `TrapFrame` 和 `from_user` 传给 Rust。信号 trampoline 不在这条调用链上。
2. **Rust 入口识别读、写、取指缺页。** [riscv_trap_handler()](../../arceos/modules/axhal/src/arch/riscv/trap.rs#L55) 读 `scause` 识别异常原因，从 `stval` 取本次出错的虚拟地址。读、写、取指分别传 `READ`、`WRITE`、`EXECUTE`。`tf.sepc` 保存出错指令的位置，它与被访问的数据地址 `vaddr` 是两个不同的信息。
3. **架构层调用缺页分派宏。** [架构层 handle_page_fault()](../../arceos/modules/axhal/src/arch/riscv/trap.rs#L23) 在异常来自用户态时加上 `USER`，再调用 `handle_trap!(PAGE_FAULT, vaddr, access_flags, is_user)`。
4. **分派宏调用 Starry。** [PAGE_FAULT 的定义](../../arceos/modules/axhal/src/trap.rs#L18) 是一个函数指针列表。[注册宏 register_trap_handler](../../arceos/modules/axhal/src/trap.rs#L8) 是 `linkme::distributed_slice` 的别名；[Starry 的注册位置](../../src/mm.rs#L41) 指定把 `handle_page_fault` 的指针在链接时放进 `PAGE_FAULT`。[handle_trap!](../../arceos/modules/axhal/src/trap.rs#L42) 在异常发生时取出第一个函数调用；有多个时告警，空列表则返回 `false`。

## 3. Starry 怎么找到该进程的地址空间

[src/mm.rs 的 handle_page_fault()](../../src/mm.rs#L42) 用 `current()` 和 `StarryTaskExt` 取得当前任务关联的进程。接着，[handle_user_page_fault()](../../src/mm.rs#L19) 对落在配置的用户栈范围内的地址检查 `RLIMIT_STACK`，然后锁住该进程的地址空间，调用：

```rust
ext.process_data()
    .aspace
    .lock()
    .handle_page_fault(vaddr, access_flags)
```

这里必须找到**当前进程的** `AddrSpace`：两个进程都可以访问 `0x6000_0008`，但各自的 VMA、PTE 和对应物理页可以不同。`is_user` 说明触发异常的代码运行在哪个特权级；内核在访问用户内存时也可能触发这条路径。

## 4. AddrSpace 怎么分流

[AddrSpace::handle_page_fault()](../../arceos/modules/axmm/src/aspace.rs#L633) 先检查地址范围，再用 `self.areas.find(vaddr)` 查找覆盖出错地址的 VMA。找到后，读取区域权限和后端，按下面的顺序处理：

| 当前状态 | 代码走向 |
| --- | --- |
| 编译时启用了 `cow`，本次是写缺页，且 `pt.query(vaddr)` 成功 | 先进入 `handle_cow_fault()`，由 `AddrSpace` 直接修改映射 |
| VMA 权限包含本次访问所需权限 | 调用 `area.backend().handle_page_fault(vaddr, orig_flags, &mut self.pt)` |
| 没进入 COW 分支，且 VMA 权限不足 | 当前代码把访问所需权限并入传给 Backend 的权限，继续尝试处理；没有在这里直接拒绝 |

最后一行是**本项目当前的宽松行为**，不能把它解释成严格的权限保护。同样，当前 COW 分支在 VMA 权限检查之前，入口条件也没有额外验证原 PTE 确实只读或后端一定允许 COW。

没找到 VMA 时，当前代码也有特殊分支：对页 0 的非取指异常，可能直接填零并建立用户可读写 PTE，不登记 VMA；对其他地址空间内的非取指异常，可能新建一个 4 KiB 的匿名 VMA 再补页。**没有 VMA 的取指缺页会失败**，这些地址和权限兜底属于当前实现，不是常规缺页语义。对应代码在[页 0 分支](../../arceos/modules/axmm/src/aspace.rs#L685)和[自动创建 VMA 分支](../../arceos/modules/axmm/src/aspace.rs#L725)。

## 5. Backend 怎么补页：两个例子

### 5.1 匿名映射首次写入：`Alloc`

比如 `mmap(..., MAP_PRIVATE | MAP_ANONYMOUS, -1, 0)` 建立了 `Alloc { populate: false, ... }` 区域。随后用户写 `0x6000_0008`：

1. [Backend::handle_page_fault()](../../arceos/modules/axmm/src/backend/mod.rs#L224) 根据枚举类型转到 [handle_page_fault_alloc()](../../arceos/modules/axmm/src/backend/alloc.rs#L178)。没有 PTE 时，匿名页用 `alloc_frame(true, align)` 分配零初始化物理页；带 `PageFiller` 的区域则分配私有页，并先调用回调填入内容。
2. `pt.map(vaddr, frame, align, flags)` 为 `0x6000_0000` 所在虚拟页安装 PTE。[pt.map() 的语义](../../vendor/page_table_multiarch/src/bits64.rs#L54) 是按页映射，即使传入的是页内地址。此处 `Alloc` 会调用返回的 TLB 刷新操作。
3. 返回用户态后，原指令再执行一次，才把 `'A'` 写到新物理页的偏移 `8`。内核补页时没有替用户执行这条写指令。

如果 `Alloc` 处理时发现 PTE 已存在，代码会尝试 `pt.protect()` 调整权限并在成功时刷新 TLB，走的是另一条路径。`PageFiller` 则只负责填充新分配的私有页；不是每个文件映射都使用它，也不是每个带 filler 的映射都延迟分配。

### 5.2 文件映射首次读取：`FileCache`

假设某个文件映射选择了 `FileCache`，起始虚拟地址为 `0x7000_0000`，对应文件偏移 `0x2000`。用户读取 `0x7000_1008`：

```text
VMA 内偏移   = 0x7000_1008 - 0x7000_0000 = 0x1008
文件字节偏移 = 0x2000 + 0x1008           = 0x3008
文件页偏移   = 对齐到 4 KiB 页首         = 0x3000
文件页号     = 0x3000 / 0x1000           = 3
```

[handle_page_fault_filecache()](../../arceos/modules/axmm/src/backend/filecache.rs#L202) 和 [handle_page_fault_filecache_shared()](../../arceos/modules/axmm/src/backend/filecache.rs#L224) 都进入[同一个实现](../../arceos/modules/axmm/src/backend/filecache.rs#L118)，后者允许保留原映射的写权限。以无 PTE 的普通 `FileCache` 路径为例：

1. **Backend 找数据来源。** 从 VMA 起点和映射文件偏移算出 `0x3000`，调用 `provider.get_page(0x3000, Size4K)`。
2. **PageCache 准备物理页。** [FilePageCache::get_page()](../../core/src/page_cache.rs#L182) 算出页号 `3`，调用 [populate()](../../core/src/page_cache.rs#L84)。缓存命中就拿到已有的物理页；未命中则分配页、清零，并用文件的 [read_at](../../core/src/page_cache.rs#L411) 读入数据。这一路可能访问文件系统缓存，也可能需要设备 I/O；`get_page()` 还会尝试预读后续文件页。
3. **Backend 安装 PTE。** [pt.map()](../../arceos/modules/axmm/src/backend/filecache.rs#L172) 把 `0x7000_1000` 映射到该物理页。重新执行读指令时，CPU 读取物理页中偏移 `8` 处的内容。

**文件缓存命中与进程页表命中是两回事。** 别的进程可能已经把文件页 3 放进 RAM；当前进程没有 PTE，仍会缺页一次。`populate()` 只返回 RAM 里的物理地址；把这个地址写进当前页表的是 `FileCache` 后端。

`Linear` 和 `Shared` 通常在建立区域时安装 PTE，[这两个后端的缺页方法](../../arceos/modules/axmm/src/backend/mod.rs#L232) 返回 `false`，没有像 `Alloc` 那样的延迟补页逻辑。

## 6. COW 写缺页为什么不用先分配一张零页

在启用 `cow` 的构建中，[AddrSpace::try_clone()](../../arceos/modules/axmm/src/aspace.rs#L761) 可让父子进程的私有可写页暂时指向同一个物理页，并把相应 PTE 降为只读。此时读仍能成功，写才触发异常：**页已存在，处理的是写权限和页面共享。**

[handle_cow_fault()](../../arceos/modules/axmm/src/aspace.rs#L906) 查询原物理页的引用计数：计数为 `1` 时，用 `pt.protect()` 恢复写权限；多于 `1` 时，申请新页、复制原页内容，再把写入者的虚拟页改映射到新页。修改权限或物理页之后还会处理旧 TLB 缓存。返回后重试写指令，另一个进程仍看到原物理页的内容。

这条链受 `#[cfg(feature = "cow")]` 控制。[当前项目的依赖配置](../../core/Cargo.toml#L46) 给 RISC-V 启用了 `cow`，没有在该配置里给 LoongArch 启用。源码中存在 LoongArch 的 COW 分支，不表示默认构建就走此路径。

## 7. 处理成功后是重试，失败时看哪一层返回

- **成功**：补页或改好 PTE 后，Starry 的处理函数返回 `true`。[用户态异常返回路径](../../arceos/modules/axhal/src/arch/riscv/trap.S#L76) 恢复寄存器，再执行 `sret`。缺页分支没有推进 `sepc`，因此回到原指令重试。对照[系统调用推进 sepc 的位置](../../arceos/modules/axhal/src/arch/riscv/trap.rs#L67)。
- **用户页没修好**：如果 `handle_user_page_fault()` 返回 `false`，Starry 打印 `[PF_FAIL]` 并[调用 force_exit_current(139)](../../src/mm.rs#L70)。[force_exit_current 的实现](../../api/src/signal.rs#L157) 直接终止进程，不经过普通的 `SIGSEGV` 投递流程。
- **上层未接手**：例如内核态访问用户范围外地址、且没有处于标记的用户内存访问上下文，Starry 的处理入口会返回 `false`。架构层把这个返回值视为未处理并进入 `panic!` 路径。不要把 `AddrSpace` 的 `false` 与架构层收到的 `false` 当成同一回事。

## 8. LoongArch 和内核主动补页的入口差异

**LoongArch 的普通缺页异常**从 [exception_entry_base](../../arceos/modules/axhal/src/arch/loongarch64/trap.S#L45) 进入 [loongarch64_trap_handler()](../../arceos/modules/axhal/src/arch/loongarch64/trap.rs#L226)。后者读 `estat` 判断原因；[架构层缺页函数](../../arceos/modules/axhal/src/arch/loongarch64/trap.rs#L191) 对数据访问从 `BADV` 取地址，在取指分支用 `tf.era`。随后也调用 `handle_trap!(PAGE_FAULT, ...)`，进入相同的 Starry 软件链。成功后用 `ertn` 返回；和 RISC-V 一样，普通缺页分支不推进故障指令的位置。

LoongArch 还有[单独的 TLB refill 汇编入口](../../arceos/modules/axhal/src/arch/loongarch64/trap.S#L72)，由 [init_tlb()](../../arceos/modules/axhal/src/arch/loongarch64/mod.rs#L184) 安装到 `TLBRENTRY`。它用 `lddir`、`ldpte` 和 `tlbfill` 从已有页表补充 TLB，不调用 `PAGE_FAULT`，也不分配进程数据页。**TLB 没缓存转换，与进程页表缺少可用映射，是两件事。**

**内核主动补页**则可能完全不经过 trap。比如 `UserPtr::write_bytes()` 通过 [check_region()](../../api/src/ptr.rs#L9) 验证用户范围后，调用 [AddrSpace::populate_area()](../../arceos/modules/axmm/src/aspace.rs#L376)。这个函数可以主动调用同一套 Backend 缺页方法准备页面，再由内核复制数据。因此，看到 `backend.handle_page_fault()` 被调用，不一定意味着 CPU 刚触发过硬件异常。

建立 VMA 的流程见 [sys_mmap 详解](sys_mmap.md)，普通访存和各类 Backend 的关系见 [地址访问流程与 Backend](address-access.md)。外部参考：[RISC-V 特权规范：Supervisor-Level ISA](https://docs.riscv.org/reference/isa/priv/supervisor.html)、[linkme：如何把函数注册进分布式切片](https://docs.rs/linkme/latest/linkme/struct.DistributedSlice.html#function-elements)。
