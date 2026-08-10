# 调试插桩 & 无效代码清理清单

更新时间：2026-08-06
适用范围：当前工作树（未提交改动）相对于 HEAD 的全量 review。

> 行号为本次 review 时的快照，后续编辑后会漂移；按 **标签名 / 函数名** grep 定位最稳妥。

---

## 0. 背景：已经清理掉的部分（不要再找）

在一次中间清理中，以下"重锤"插桩**已经从工作树移除**，无需再处理：

- `lwext4_rust/src/inode/file.rs`：已重构成 cache-backed（`read_block_buffered`/`write_block_buffered`/`zero_fill_range`），**无任何** `[EXT4_*]` 日志、无 `debug_sample_fblocks`/`debug_tail_sample`/`debug_trace_write_window` 等 helper。
- `lwext4_rust/c/lwext4/src/ext4_blockdev.c`：仅功能性改动（per-call 栈 `tmp_buf` + 写后 `ext4_bcache_invalidate_lba`），无 `printf`/`EXT4_LOG`。
- `axmm/aspace.rs`：`[TRY_CLONE_LOWNONZERO]` / `[COW_COPY_TRACE]` / `[COW_SINGLE_OWNER_LOWNONZERO]` 已删。
- `axmm/backend/alloc.rs`：`[ALLOC_PTE_LOWNONZERO]` / `[ALLOC_FILLED_LOWNONZERO]` 已删（剩余的 `[ALLOC_*]` 是更早就有的 `trace!`，见 §2.6）。
- `axmm/backend/filecache.rs`：`[FILECACHE_EXEC_PAGE]` 已删。
- `api/imp/fs/io.rs`：`[USER_WRITE_PAGE_PROBE]` 已删。
- `api/imp/mm/mmap.rs`：`[MMAP_WRITEBACK]` / `[MMAP_READBACK_ZERO]` 已删。

下面的清单是**当前仍残留**、需要处理的项。

---

## 1. 🗑️ DEAD 代码 —— 直接删除（零调用方 / 不可达）

| # | 位置 | 对象 | 说明 |
|---|---|---|---|
| 1.1 | `arceos/modules/axhal/src/arch/riscv/mod.rs:112` | `pub fn flush_tlb_all_global()` | 全仓库无调用方（clone 路径曾用、后改回逐页 `shootdown_tlb`，函数本身没清） |
| 1.2 | `core/src/page_cache.rs:154` | `pub fn read_bytes_cached` | 0 调用方 |
| 1.3 | `core/src/page_cache.rs:380` | `pub fn get_or_create_file_cache_for_file`（~56 行） | 0 调用方 |
| 1.4 | `core/src/page_cache.rs:446` | `pub fn file_page_cache_total_pages` | 0 调用方 |
| 1.5 | `core/src/page_cache.rs:414` | `warn!("[PG_ERR] …")` | 不可达——外层函数 `get_or_create_file_cache_for_file` 已是 DEAD（1.3） |
| 1.6 | `core/src/page_cache.rs:315` | `let _total_pages = removed.iter().map(\|e\| e.resident_pages()).sum();` | **死语句**，且每次调用会对每个 cache 取 `pages.lock()`，纯属开销 |
| 1.7 | `core/src/page_cache.rs:255 / 264 / 299` | `begin_file_write` / `end_file_write` / `invalidate_file_page_cache` 的参数 `op/offset/len/ok/size_after/reason` | 形参进来后立刻 `let _ = (…)` 丢弃；**所有调用方**（`io.rs`、`fd_ops.rs`、`file/fs.rs`、`mmap.rs`）仍在老老实实填这些值——纯白干。建议：要么删形参，要么真的用起来 |
| 1.8 | `arceos/modules/axmm/src/backend/filecache.rs:62-96` | `pub(crate) fn map_filecache_eager` | 0 调用方；`mod.rs:159-175` 有注释说明已放弃 eager 策略改用 lazy |
| 1.9 | `filecache.rs:162,240,264` + `backend/mod.rs:243,255` | `_debug_name` 参数链 | 一路透传 4 层进 fault handler，**带下划线前缀从不读取**。注意：`Backend` 上的 `debug_name` **字段**不是死的（被 `describe_vaddr` 用），只删这条 fault-handler 透传链 |
| 1.10 | `api/src/imp/mm/mmap.rs:638` + `:756` | `let mut mapped_via_shared_filecache = false;` | 全文件（全仓库）没有任何地方把它置 `true` → `:756` 的 `if !mapped_via_shared_filecache` 永真，flag 是死的 |
| 1.11 | `arceos/modules/axmm/src/aspace.rs:707` | `debug!("[AUTO_VMA] VMA created but find failed …")` 分支 | 近乎不可达：`map_alloc` 刚把 area 插进去，紧接的 `areas.find(vaddr)` 不应返回 `None`。低价值防御日志 |

---

## 2. 🔊 NOISE —— 热路径上的 `warn!`，会刷爆内核日志

> 这些都是**每次 syscall / 每个线程 / 每次缺页**就触发的高频日志，且当前是 `warn!` 级别。
> `cargo build` 这种进程密集场景会把 kmsg 灌满。建议：降级到 `debug!`/`trace!`，或直接删。

| # | 位置 | 标签 | 触发频率 | 处理建议 |
|---|---|---|---|---|
| 2.1 | `api/src/imp/task/execve.rs:82` + `:216` | `[EXEC]` + `[EXEC_OK]` | **每次 execve 两条，且互为重复**（同一调用打印两遍）；相对 HEAD 还从 `trace`/`debug` 升级到了 `warn!` | 二选一保留，并降回 `debug!`/`trace!` |
| 2.2 | `api/src/imp/task/clone.rs:324` | `[THREAD_CLONE]` | 每次 `pthread_create` | 降级或删 |
| 2.3 | `api/src/imp/task/exit.rs:85` | `[THREAD_EXIT]` | 每个非 last 线程 exit（线程池负载下大量） | 降级或删 |
| 2.4 | `api/src/imp/mm/mmap.rs:154` | `[SHARED_FILEMAP]` | 每次 `mmap(MAP_SHARED, PROT_WRITE)` 注册（有限流：前 8 条 + 2 的幂） | 探针形态，可删 |
| 2.5 | `api/src/imp/mm/mmap.rs:271` | `[SHARED_FILESYNC]` | 每次 shared-file flush（`msync`/`munmap`/进程退出） | 探针形态，可删 |
| 2.6 | `api/src/imp/mm/mmap.rs:813` | `[MMAP_POPULATE]` | 每个 populate 的 file `mmap`；**还会把文件前 32 字节 dump 进日志**（轻微信息泄露） | 删或去掉 bytes dump |
| 2.7 | `axmm/backend/alloc.rs:177/183/201/203/209` | `[ALLOC_PTE_EXISTS]`/`[ALLOC_NEW_PAGE]`/`[ALLOC_FILL_FILE]`/`[ALLOC_ZERO_PAGE]`/`[ALLOC_MAP_OK]`（均为 `trace!`） | 每次缺页的各子步骤（**很早就有，非本次新增**） | 默认级别下被编译掉，无害；若有人开 `trace` 会瞬间饱和。可按需精简 |

---

## 3. 🧊 STALE —— 硬编码测试环境路径（脱离 bench 环境就是死代码）

> 这些日志/逻辑用 `/work/tgoskits/`、`/work/macrocheck-target/` 等**特定测试目录**做门控。
> 在决赛/真机/其它环境里**永远不触发**，纯属维护负担。

| # | 位置 | 对象 | 说明 |
|---|---|---|---|
| 3.1 | `api/src/imp/fs/ctl.rs:96–427` + 调用点（`sys_unlinkat` ~1086-1100、`sys_renameat2` ~1539-1556） | **整个 `[FILE_ARTIFACT]` / `[FILE_ARTIFACT_HEALTH]` / `[FILE_CTL_TRACE]` 子系统 + ~14 个 helper 函数（约 330 行）** | 所有门控都硬编码 `/work/tgoskits/` 或 `/work/macrocheck-target/`。包含：`is_debug_dep_artifact`/`is_debug_build_script`/`is_debug_tracked_artifact`/`is_debug_target_path`、`read_u16/u32/u64_le`、`read_exact_at`、`elf_section_name`、`summarize_zero_pages`、`find_tail_marker`（找 `ODHT`/`lib.rmeta`）、`summarize_tail_window`、`debug_dep_artifact_health`、`log_debug_dep_artifact_health`、`log_debug_dep_artifact_event`、`log_file_ctl_slow`。**最大的一坨死重，建议整体删除**（单独一个 commit） |
| 3.2 | `api/src/imp/mm/mmap.rs:61` | `fn is_mutable_cargo_target_path` | 同样硬编码 `/work/tgoskits/target/`、`/work/macrocheck-target/`；在 `:711` 用于强制走 private-filler 路径。**同样的前缀在 `core/src/mm.rs:27` 还重复了一份** |
| 3.3 | `api/src/imp/task/clone.rs:108` | `if option_env!("RUN_TYPE") != Some("2")` | 把 `2.sh` 的预热约定编进了 syscall（RUN_TYPE=2 跳过 `reclaim_all_tmpfs`）。环境相关、功能无害，但读起来像 bench 残留开关 |

---

## 4. ✅ KEEP —— 合理保留（稀有 / 错误级 / 有门控）

以下日志都是**真错误路径**或**`va > 0x40000000` 高地址门控**的 `warn!`，信号干净，保留：

- `axmm/aspace.rs`：`[PF_RANGE]`(641)、`[PF_COW_FAIL]`(661)、`[PF_PERM_FIX]`(667-672，本次已由 `warn!` 降为 `debug!`，正确)、`[PF_ALLOC_FAIL]`(677)、`[AUTO_VMA]`(694/699/709)
- `axmm/backend/alloc.rs`：`map_alloc`(108)、`unmap_alloc`(141)、`[ALLOC_FAIL_FRAME]`(189)、`[ALLOC_FAIL_MAP]`(206)
- `axmm/backend/filecache.rs`：`[PF_NONE]`(192)（该文件唯一一条日志，真失败诊断）
- `axmm/backend/mod.rs`：`[PF_BAD_BACKEND]`(227)
- `api/src/imp/fs/io.rs`：`[WRITE_FAIL]`（仅 write 出错时）
- `core/src/page_cache.rs:351`：`[PG_ERR]`（live 的那条，read_at 失败时）
- `api/src/imp/task/exit.rs:140`：`flush shared file mappings failed`（真错误路径，本次新增但合理）
- `core/src/page_cache.rs`：`debug_path_arc()`（被 `core/src/mm.rs:239` 用）、`clear_file_page_cache()`（被 `core/src/vfs/proc.rs:648` 用）
- `axmm/aspace.rs:912-927`：`describe_vaddr`（被 `src/mm.rs:102/109` 用于 trap 上报；是 `Backend::debug_kind()`/`debug_name()` 的唯一消费者）

---

## 5. 建议处理顺序（风险从低到高）

1. **纯删除（零行为风险）**：§1 全部 + §2.1 的重复 `[EXEC_OK]`。
   - `flush_tlb_all_global`、3 个 page_cache 死函数、`_total_pages` 死语句、`map_filecache_eager`、`_debug_name` 透传链、mmap 死 flag、aspace 近不可达分支。
2. **降级 `warn!→debug!/trace!`**：§2.2–2.6（`THREAD_CLONE`/`THREAD_EXIT`/`SHARED_FILEMAP`/`SHARED_FILESYNC`/`MMAP_POPULATE`）。
3. **大块 stale 删除（单独 commit）**：§3.1 的 ctl.rs artifact-health 子系统（~330 行）。删前确认 `is_debug_*` 系列门控函数没有被其它非日志逻辑依赖（review 显示没有，但删前再 grep 一遍 `is_debug_target_path`/`is_debug_tracked_artifact` 的所有引用）。
4. **参数链收尾**：§1.7（`begin/end_file_write`/`invalidate_file_page_cache` 的丢弃形参）——要么删形参，要么真的把 `reason/op` 用起来。
5. **可选**：§3.2（`is_mutable_cargo_target_path` 两处重复硬编码）、§3.3（`RUN_TYPE` 开关）——评估是否还需要这套 bench 专用逃逸逻辑。

---

## 6. 附：验证用 grep（删完跑一遍确认干净）

```bash
# 这些 tag 删除后应全部返回 0
for t in FILE_ARTIFACT_HEALTH FILE_ARTIFACT FILE_CTL_TRACE \
         SHARED_FILEMAP SHARED_FILESYNC MMAP_POPULATE \
         THREAD_CLONE THREAD_EXIT \
         map_filecache_eager flush_tlb_all_global \
         read_bytes_cached get_or_create_file_cache_for_file file_page_cache_total_pages \
         is_mutable_cargo_target_path is_debug_dep_artifact; do
  printf "%-40s %s\n" "$t" "$(grep -rl "$t" --include='*.rs' arceos api core src vendor | wc -l | tr -d ' ')"
done
```

---

## 备注

- 本次 review 的两个并行子任务覆盖了：用户态（`io.rs`/`ctl.rs`/`mmap.rs`/`page_cache.rs`/`clone.rs`/`exit.rs`/`execve.rs`）与 内核/fs（`axmm/aspace.rs`/`alloc.rs`/`filecache.rs`/`mod.rs`/`lwext4 file.rs`/`ext4_blockdev.c`）。
- 早期排查时出现过的 `EXT4_*` 全套 trace、`TRY_CLONE_LOWNONZERO` 等、`USER_WRITE_PAGE_PROBE`/`MMAP_READBACK_ZERO` 均已在之前的清理中删除，本清单不再列入。
- 相关历史背景见 `doc/buildstorm-bitvec-analysis-v4-final.md`、`doc/tgxtask-so-corruption-debugging-2026-08-05.md`（如存在）。
