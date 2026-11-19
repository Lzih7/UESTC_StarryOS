# load_user_app：ELF 文件的字节如何变成进程里的指令和数据

[`load_user_app`](../../core/src/mm.rs#L321) 的关键是第一个参数 `uspace: &mut AddrSpace`：**调用者把要装程序的地址空间传进来，装载器就修改这个对象的虚拟内存区域和页表。** 它不按 PID 找进程，不需要先把 CPU 切到这张页表，也不会在函数里跳到用户程序。

以 `execve("/bin/ls", ...)` 为例，可以先区分三个时刻：

| 时刻 | 对应源码 | 实际发生什么 |
| --- | --- | --- |
| 创建目标 | [execve.rs：准备新空间](../../api/src/imp/task/execve.rs#L174) | 创建 `new_aspace`，按架构补内核映射、建立信号跳板，然后调用 `load_user_app(&mut new_aspace, ...)`。此时 CPU 仍使用旧页表。 |
| 装载 | [mm.rs：load_user_app](../../core/src/mm.rs#L321) | 在传入的空间布置 ELF 段、栈、堆和必要的 TLS，返回 `(entry, user_sp, tp)`。文件内容不一定全都已经进入本进程的物理页。 |
| 切换并执行 | [切换页表根](../../api/src/imp/task/execve.rs#L183)、[RV 改写返回现场](../../api/src/imp/task/execve.rs#L256) | 调用者在装载成功后才切换页表、替换旧空间，把入口和栈写入陷阱帧。以 RV 为例，[返回用户态的 `sret`](../../arceos/modules/axhal/src/arch/riscv/trap.S#L75) 之后才取新程序的第一条用户指令。 |

启动第一个 shell 时也用同一个装载器：[run_user_app](../../src/entry.rs#L13) 传入自己刚建的 `uspace`，拿到三个返回值后才构造用户任务。也就是说，**可以先把镜像装好，再创建持有这个地址空间的进程**。

## 1. 先确定读哪个文件、从哪里读

显式传入的 `path` 优先；没有才取 `args[0]`，两者都没有则报错。普通文件使用 `FilePageCache` 提供的 reader；对代码里指定的两类可变 Cargo 构建产物路径，使用直接文件 reader。两者向后续代码提供相同的操作：**从指定文件偏移读若干字节**。

函数先读 `min(文件大小, 65536)` 字节到内核的 `header_buf`。这是用来解析 ELF 头和程序头的缓冲区，**不是最终要映射到用户空间的镜像**。若文件以 `#!` 开头，先把解释器、脚本路径和参数重组，再递归装载解释器；没有 shebang 的 `.sh` 另有 `/bin/sh` 回退。普通 ELF 则继续处理程序头。见[文件读取](../../core/src/mm.rs#L327)和[脚本分支](../../core/src/mm.rs#L377)。

## 2. 一个 PT_LOAD 给出文件和内存之间的对应关系

真正把段布置到地址空间的是 [`map_elf`](../../core/src/mm.rs#L237)。它不是按名查找 `.text`、`.data`、`.bss`，而是遍历 ELF 程序头中的 **`PT_LOAD` 可装载段**。每个段给出：

| 字段 | 装载器如何使用 |
| --- | --- |
| `p_offset`、`p_filesz` | 从文件哪个字节开始，取多少字节作为初始内容。 |
| `p_vaddr`、`p_memsz` | 初始内容要放在哪个用户虚拟地址，该段运行时总共需要多大。对合法 ELF，超过 `p_filesz` 的内存尾部应为零。 |
| `p_flags` | 决定用户映射的读、写、执行权限。例如代码段通常可读可执行，数据段通常可读可写。 |

[`ELFParser`](../../vendor/kernel-elf-parser/src/info.rs#L39) 遇到 `ET_DYN` 时使用调用者传入的装载偏移 `base`，否则取零。于是段中第 `i` 个文件字节的关系是：

```text
文件偏移 p_offset + i  →  用户虚拟地址 base + p_vaddr + i     (0 ≤ i < p_filesz)
```

这是**文件偏移到用户虚拟地址**的对应，还没有指定物理地址。页表只能按整页映射，所以代码再令 `V = base + p_vaddr`、`pad = V % 4096`，检查 `pad == p_offset % 4096`。映射从 `V - pad` 开始，长度是将 `pad + p_memsz` 向上取整到 4 KiB。文件缓存后端对应的起始文件偏移也要退回到 `p_offset - pad`。**映射从页首开始，段的有效数据不一定从页首开始。**

## 3. 私有段：先建页表项，再实际复制字节

这是最直观的路径。用一个**假设的可写段**走一遍（地址只用于算例，区间不含右端点）：

```text
文件起点 p_offset = 0x2120       目标用户地址 V = 0x401120
文件字节 p_filesz = 0x1000       内存长度 p_memsz = 0x1800
```

1. **建映射。** 页内偏移是 `0x120`。段末尾是 `0x402920`，所以要映射两页：`[0x401000, 0x403000)`。[`map_alloc(..., true, ...)`](../../core/src/mm.rs#L288) 里的 `true` 表示立即填充。它在 **这个 `uspace`** 登记一条区域（VMA），[Alloc 后端](../../arceos/modules/axmm/src/backend/alloc.rs#L104)分配清零的物理帧，并调用 `pt.map`。把两帧的物理基址记为 `P0`、`P1`，此时新页表里就有 `0x401000 → P0`、`0x402000 → P1`，并不要求两帧连续。
2. **读文件。** [`reader(segement.offset, &mut data)`](../../core/src/mm.rs#L300) 的目标是内核临时缓冲区。它从文件 `0x2120` 读 `0x1000` 字节。即使 reader 命中页缓存，下面的私有页仍然是独立物理帧，并不是直接共享缓存页。
3. **写到正确的帧。** `uspace.write(0x401120, ..., &data)` 不是把 `0x401120` 强转成指针。[`AddrSpace::write`](../../arceos/modules/axmm/src/aspace.rs#L571) 调用[逐页写入辅助函数](../../arceos/modules/axmm/src/aspace.rs#L507)，查的是 **`uspace` 自己的 `self.pt`**。它查出物理地址，用 `phys_to_virt` 得到内核可访问的地址，再复制字节。本例前 `0xEE0` 字节写到 `P0 + 0x120` 起，余下 `0x120` 字节写到 `P1` 起。**这就是 CPU 尚未装入新页表，内核却能给新进程写数据的原因。**
4. **留下零尾部。** 文件内容到用户地址 `0x402120` 为止；`[0x402120, 0x402920)` 的 `0x800` 字节没有文件数据。由于分配时已经清零，装载器不再写它，这部分就是常说的 BSS 尾部。若 `p_filesz == 0`，连读文件和复制这一步都不用做。

以后 CPU 使用新页表访问 `0x401120`，硬件也会找到 `P0 + 0x120`，读到的正是文件偏移 `0x2120` 的那个字节。**装载时内核软件查表，运行时 CPU 硬件查表，两者落到同一个物理位置。**

## 4. 符合条件的只读段：先登记来源，访问时才建立页表项

[`map_elf` 的另一个分支](../../core/src/mm.rs#L256)需要同时满足：段不可写、有文件缓存、`p_filesz > 0` 且等于 `p_memsz`、架构钩子允许。此时调用 `map_filecache` 而不是 `map_alloc + write`。不满足任一条件，就走第 3 节的私有复制路径。

| 时刻 | 内核知道什么、做了什么 |
| --- | --- |
| 装载时 | [建立 FileCache 区域](../../arceos/modules/axmm/src/aspace.rs#L303)，记下用户页起点、长度、权限、文件页提供者、对齐后的文件偏移。[后端此时不填叶级页表项](../../arceos/modules/axmm/src/backend/mod.rs#L159)。 |
| 首次访问尚未映射的页 | 触发缺页；按 VMA 找到后端。对应文件页的偏移为 `起始文件页偏移 + (故障页地址 - VMA 起点)`。通过 [`FilePageCache::get_page`](../../core/src/page_cache.rs#L182) 取得对应物理帧，再[将它映射到故障虚拟页](../../arceos/modules/axmm/src/backend/filecache.rs#L116)。 |
| 重试同一条用户指令 | 页表项已经存在，CPU 可以从缓存帧取指或读数据。另一个进程映射同一文件页时可以指向同一物理帧，不必各复制一份。 |

例如，某段映射从用户地址 `0x400000` 开始，对应文件偏移 `0x1000`。第一次取位于 `0x401034` 的指令，需要的是**文件页 `0x2000` 的缓存帧**，指令在帧内偏移 `0x34`。即使头部读取或预读早已把这页放进缓存，**文件页已驻留**与**本进程页表已有这条映射**仍是两件事。

这条路径在双架构上不完全相同：[RV 钩子](../../arceos/modules/axhal/src/arch/riscv/mod.rs#L165)允许符合条件的 RX 代码段使用 FileCache；[LA 钩子](../../arceos/modules/axhal/src/arch/loongarch64/mod.rs#L244)排除可执行段，因此 LA 装载同一 RX 段时走私有复制，只读非执行段仍可能共享缓存帧。

## 5. 哪个程序先执行？栈和线程指针从哪里来？

- **入口。** 无 `PT_INTERP` 时返回主程序的 `base + e_entry`。有 `PT_INTERP` 时，先取其中的解释器路径，把解释器（通常为动态加载器）按 `USER_INTERP_BASE` 传入 `map_elf`，随后映射主程序。**两次传入的是同一个 `uspace`**，并未创建两个进程。此时返回解释器入口；初始栈上的辅助向量仍用 `AT_ENTRY` 告诉它主程序的入口，`AT_BASE` 指出解释器基址。见[装载顺序与入口选择](../../core/src/mm.rs#L408)和[辅助向量构造](../../vendor/kernel-elf-parser/src/info.rs#L99)。
- **TLS。** 若主 ELF 有非空 `PT_TLS`，在目标空间查找空闲区，分配可读写的零页，写入 TLS 模板的文件字节，并为线程控制信息留出空间；返回的 `tp` 是用户线程指针，不是内核临时缓冲区地址。没有该段时返回零。注意该分支有些映射、写入结果用 `let _ =` 忽略，并非每个错误都会向调用者报告。见 [TLS 初始化](../../core/src/mm.rs#L469)。
- **栈。** [`app_stack_region`](../../vendor/kernel-elf-parser/src/user_stack.rs#L139) 按目标用户栈地址生成启动数据，包含 `argc`、`argv`、`envp`、辅助向量和字符串。随后用 `map_alloc(..., true, ...)` 建栈，以 `user_sp = USER_STACK_TOP - stack_data.len()` 定位，调用 `uspace.write` 写进去。程序拿到的是栈中字符串的**用户地址**。当前源码在建堆后又向同一 `user_sp` 写了一遍相同数据，不是第二个栈。见[用户栈](../../core/src/mm.rs#L529)。
- **堆。** 在 `USER_HEAP_BASE` 建可读写的 Alloc 区域，但这次 `populate=false`：先留虚拟范围，不立即给全部堆页分配物理帧。最后一行只返回 `(entry, user_sp, tp)`，不改变 CPU 当前的 PC。见[建堆与返回](../../core/src/mm.rs#L553)。

读这个函数时，可以用三个问题定位：**“装给谁？”看 `uspace`；“字节落在哪？”看 `map_elf` 选了私有页复制还是缓存帧映射；“什么时候开始执行？”看调用者恢复新用户现场，而不是看装载器的返回语句。**
