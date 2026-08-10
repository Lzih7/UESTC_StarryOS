# LA Porting 对 RV 静态逻辑影响审查

## 审查范围

- 范围：当前工作树未提交改动（含 staged 与 unstaged）
- 目标：只看静态逻辑是否变化，重点检查 `porting LA feature` 是否改动了 RV 的既有逻辑路线
- 说明：本结论基于静态代码分析，不包含运行时验证

## 意图判断

本轮改动的主线，是在公共内存管理、TLB shootdown、lazy file-backed mapping、`fork/execve` 等路径中，为 LoongArch 补充专用分流与同步策略，同时尽量给 RISC-V 保留原语义。

```mermaid
flowchart LR
    A[LA bring-up] --> B[公共 MM / Trap / Exec 路径补钩子]
    B --> C{是否改变静态语义}
    C -->|是| D[LA / RV 分流策略]
    C -->|否| E[RV 空实现钩子]
    D --> F[ELF filecache 分流]
    D --> G[COW TLB shootdown 分流]
    D --> H[lazy filecache 同步分流]
    D --> I[munmap/madvise/shmdt 失效策略分流]
    style D fill:#fff3e0,color:#e65100
    style E fill:#c8e6c9,color:#1a5e20
    style F fill:#bbdefb,color:#0d47a1
    style G fill:#bbdefb,color:#0d47a1
    style H fill:#f3e5f5,color:#7b1fa2
    style I fill:#fff3e0,color:#e65100
```

## 结论摘要

结论分两类：

1. **确实发生了静态逻辑变化**
2. **代码触达了 RV，但静态语义没有变化**

当前确认有 **4 处真实逻辑变化**，以及 **1 类 no-op 触达点**。

## 真实逻辑变化

| No. | 变化点 | 变化说明 | 主要位置 |
|-----|--------|----------|----------|
| 1 | ELF 只读段是否使用 `filecache` 改成按架构决定 | 原先满足条件的只读段统一走 `map_filecache`；现在新增 `axhal::arch::user_elf_segment_uses_filecache()`。LoongArch 上 `EXECUTE` 段返回 `false`，会回退到私有 `map_alloc + reader` 路径；RV 仍保持共享。 | `core/src/mm.rs:259-264`，`arceos/modules/axhal/src/arch/loongarch64/mod.rs:244-249` |
| 2 | `fork` / COW 时父地址空间的 TLB 同步策略分流 | 旧思路更接近统一 area 级批量 shootdown；现在变成 RV 在 area 结束后一次 `shootdown_tlb_range`，LA 对每个被降权页立刻 `shootdown_tlb(vaddr)`。 | `arceos/modules/axmm/src/aspace.rs:850-885` |
| 3 | lazy `filecache` 缺页/保护/解绑时新增架构相关同步 | `protect` / 缺页 / fresh map 不再统一 `ignore`，而是通过 `lazy_user_mapping_requires_tlb_flush()` 与 `sync_lazy_user_mapping()` 做架构分流。LA 对 `EXECUTE` 映射会真正 flush TLB 并 `flush_icache_all()`；RV 默认保持 no-op。 | `arceos/modules/axmm/src/backend/filecache.rs:90-112`，`arceos/modules/axmm/src/backend/filecache.rs:136-192`，`arceos/modules/axhal/src/arch/loongarch64/mod.rs:232-240` |
| 4 | `munmap` / `madvise(DONTNEED)` / `shmdt` 后的 TLB 失效策略分流 | 原来统一 `flush_tlb(None)`；现在 RV 继续全局 flush，LA 改为 `shootdown_tlb_range`。这属于实际失效策略变化。 | `api/src/imp/mm/mmap.rs:877-880`，`api/src/imp/mm/mmap.rs:992-995`，`api/src/imp/ipc/shm.rs:944-949` |

### 1. ELF 只读段 `filecache` 选择逻辑变化

`core/src/mm.rs` 在原有只读段共享条件上新增了：

- `axhal::arch::user_elf_segment_uses_filecache(segement.flags)`

对应的 LoongArch 实现在 `arceos/modules/axhal/src/arch/loongarch64/mod.rs:244-249`：

- 非执行只读段：仍允许走 `filecache`
- 执行段（RX）：禁止走 `filecache`

这意味着 LA 上的 ELF text 段不再共享 filecache，而改走私有映射路径；这是明确的策略变化，不是简单重构。

### 2. `fork` / COW 的 shootdown 策略变化

`arceos/modules/axmm/src/aspace.rs:850-885` 里，父地址空间被降权的可写页现在分架构处理：

- RV：只打标记，循环结束后对整个 area 一次 `shootdown_tlb_range(area.start(), area.size())`
- LA：每个页在 `protect` 之后立即 `shootdown_tlb(vaddr)`

也就是说，逻辑已经从“统一批量思路”变成“RV 批量、LA 即时逐页”。

### 3. lazy `filecache` 的同步语义变化

`arceos/modules/axmm/src/backend/filecache.rs` 中新增了三类行为：

- `protect_filecache()` 对已映射页在 `protect` 后调用 `sync_lazy_user_mapping(new_flags)`
- 缺页时 fresh map 不再固定 `tlb.ignore()`，而是由 `lazy_user_mapping_requires_tlb_flush(flags)` 决定是否 `flush`
- 已映射或竞争映射成功后，也会调用 `sync_lazy_user_mapping(flags)`

LoongArch 的对应实现：

- `lazy_user_mapping_requires_tlb_flush(flags)`：`EXECUTE` 返回 `true`
- `sync_lazy_user_mapping(flags)`：`EXECUTE` 时调用 `flush_icache_all()`

所以这里不是“加了个空壳接口”，而是 LA 的执行映射缺页路径被真实改写了。

### 4. `munmap` / `madvise` / `shmdt` 的 TLB 失效策略变化

以下位置都从统一的 `flush_tlb(None)` 改成了按架构分流：

- `api/src/imp/mm/mmap.rs:877-880`
- `api/src/imp/mm/mmap.rs:992-995`
- `api/src/imp/ipc/shm.rs:944-949`

当前语义是：

- RV：保持全局 flush
- LA：使用 `shootdown_tlb_range`

这是静态可见的行为变化，不只是性能优化注释。

## 触达 RV 但静态语义未变

### 1. RV timer IRQ 调用了空钩子

`arceos/modules/axhal/src/platform/riscv64_qemu_virt/irq.rs:63-72` 新增：

- `crate::arch::maybe_report_stalled_shootdown();`

但 RV 侧实现位于 `arceos/modules/axhal/src/arch/riscv/mod.rs:128-145`，其中：

- `maybe_report_stalled_shootdown()` 是空函数
- `sync_lazy_user_mapping()` 是空函数
- `lazy_user_mapping_requires_tlb_flush()` 固定返回 `false`

因此这一类改动属于“公共接口补齐”，不是 RV 逻辑路线变化。

## 当前已收回、目前不再构成 RV 外溢的问题

本轮检查时，以下两个风险点已经被收回，不再算当前问题：

1. `execve()` 中 `argc/argv/envp` 的 TrapFrame 注入已经重新限制在 LoongArch  
   见 `api/src/imp/task/execve.rs:220-255`

2. `maybe_pace_process_launch()` 仍然只在 LoongArch 实际 `yield_now()`  
   RV 分支仅保留空分支与消警告代码  
   见 `api/src/imp/task/mod.rs:25-40`

## 对“是否改变 RV 逻辑路线”的判断

如果标准是“**RV 逻辑路线完全不变**”，那当前最值得继续关注的是：

- `arceos/modules/axmm/src/aspace.rs`
- `arceos/modules/axmm/src/backend/filecache.rs`
- `api/src/imp/mm/mmap.rs`
- `api/src/imp/ipc/shm.rs`

原因不是它们已经把 RV 改成了 LA 的行为，而是它们把**公共内存/TLB 路径改成了按架构分流**。这种分流本身就是逻辑层面的变化，后续如果继续演进，最容易再次把 RV 带偏。

## 建议

1. 对所有公共层新增架构钩子，明确区分“仅补接口”和“真的要改行为”
2. 对 `fork/COW`、`execve`、`mmap/unmap/madvise/shmdt` 这些公共路径增加 RV/LA 对照注释
3. 后续 review 时，把 `axhal::arch::*` 新增钩子当成一级风险点单独检查
