# 死代码 / 无用代码清理清单

更新时间：2026-08-07
适用范围：当前工作树（未提交改动）全量扫描。

> 行号为本次扫描时的快照，后续编辑后会漂移；按 **函数名 / 变量名** grep 定位最稳妥。

---

## 1. 🗑️ 直接删除（0 调用方，零风险）

| # | 文件:行 | 对象 | 行数 | 说明 |
|---|---|---|---|---|
| 1 | `arceos/modules/axhal/src/arch/riscv/mod.rs:112` | `pub fn flush_tlb_all_global()` | ~16 | 全仓库 0 调用。clone 路径曾用、后改回逐页 `shootdown_tlb`，函数本身没清。 |
| 2 | `core/src/page_cache.rs:154` | `pub fn read_bytes_cached()` | ~15 | 0 调用。 |
| 3 | `core/src/page_cache.rs:380` | `pub fn get_or_create_file_cache_for_file()` | ~56 | 0 调用。 |
| 4 | `core/src/page_cache.rs:446` | `pub fn file_page_cache_total_pages()` | ~7 | 0 调用。 |
| 5 | `core/src/page_cache.rs:414` | `warn!("[PG_ERR] …")` | 1 | 不可达——外层函数 #3 已是死代码。 |
| 6 | `arceos/modules/axmm/src/backend/filecache.rs:62-96` | `pub(crate) fn map_filecache_eager()` | ~35 | 0 调用。lazy 映射已替代（`mod.rs:159-175` 有注释说明放弃 eager）。 |

**合计：~130 行可直接删除。**

---

## 2. 🔧 死变量 / 死语句

| # | 文件:行 | 代码 | 说明 |
|---|---|---|---|
| 7 | `core/src/page_cache.rs:315` | `let _total_pages: usize = removed.iter().map(\|e\| e.resident_pages()).sum();` | **计算后直接丢弃**。每次调用还会对每个 cache 取 `pages.lock()` 求和——纯开销，是某个被删 `warn!`/`debug!` 的残留。直接删这行。 |
| 8 | `api/src/imp/mm/mmap.rs:638` | `let mut mapped_via_shared_filecache = false;` | 全文件（全仓库）**没有任何地方把它设 true** → `:756` 的 `if !mapped_via_shared_filecache` 永真。flag 是死的；可直接删 flag + 把 `:756` 的条件简化。 |
| 9 | `arceos/modules/axmm/src/aspace.rs:707` | `debug!("[AUTO_VMA] VMA created but find failed at {:#x}", vaddr)` | 近乎不可达：`map_alloc` 刚把 area 插入 `self.areas`，紧接的 `self.areas.find(vaddr)` 不应返回 `None`。低价值防御日志，可删。 |

---

## 3. 🧊 废弃形参（函数活着，但参数进来就 `let _ = (...)` 丢掉）

这些函数仍被 5–6 个调用方使用（不能删函数），但它们接收的 `op / offset / len / ok / size_after / reason` 参数进来后被 `let _ = (...)` 直接丢弃，**所有调用方仍在老老实实填这些值**——纯白干。

| # | 文件:行 | 函数签名 | 被丢弃的形参 | 建议处理 |
|---|---|---|---|---|
| 10 | `core/src/page_cache.rs:256` | `begin_file_write(device, inode, **op, offset, len**)` | `let _ = (op, offset, len)` | 要么删形参（+ 改 5 个调用方），要么真的用起来（如恢复 `warn!`）。 |
| 11 | `core/src/page_cache.rs:265` | `end_file_write(device, inode, **op, ok, size_after**)` | `let _ = (op, ok, size_after)` | 同上。 |
| 12 | `core/src/page_cache.rs:314` | `invalidate_file_page_cache(device, inode, **reason**)` | `reason` 丢弃 | 同上（6 个调用方传 `"unlink"` / `"rename_src"` / `"truncate"` 等）。 |
| 13 | `axmm/backend/filecache.rs:162` | `_debug_name: Option<&str>` | 透传 4 层（`mod.rs:243,255` → `filecache.rs:240,264` → `:162`），**带下划线前缀从不读**。 | 删 `_debug_name` 参数 + 两个 `debug_name.as_deref()` 传参点。（注意：`Backend` 上的 `debug_name` **字段**不是死的——被 `describe_vaddr` 用——只删 fault-handler 的透传链。）|

---

## 4. 🏚️ 大块 stale 代码（硬编码 `/work/tgoskits/`、`/work/macrocheck` 门控）

这些代码用**特定测试目录**做门控。在决赛/真机/其它环境里**永远不触发**，是纯维护负担。

| # | 位置 | 内容 | 大约行数 |
|---|---|---|---|
| 14 | `api/src/imp/fs/ctl.rs:96–427` + 调用点 | **整个 artifact-health 子系统**： | **~330 行** |
| | | 门控函数：`is_debug_dep_artifact` / `is_debug_build_script` / `is_debug_tracked_artifact` / `is_debug_target_path` | |
| | | ELF/rlib 解析 helper：`read_u16_le` / `read_u32_le` / `read_u64_le` / `read_exact_at` / `elf_section_name` | |
| | | 诊断 helper：`summarize_zero_pages` / `find_tail_marker` / `summarize_tail_window` | |
| | | 日志函数：`debug_dep_artifact_health` / `log_debug_dep_artifact_health` / `log_debug_dep_artifact_event` / `log_file_ctl_slow` | |
| | | 对应 warn：`[FILE_ARTIFACT_HEALTH]` / `[FILE_ARTIFACT]` / `[FILE_CTL_TRACE]` | |
| | | 调用点：`sys_unlinkat` ~1086-1100、`sys_renameat2` ~1539-1556 | |
| 15 | `api/src/imp/mm/mmap.rs:62` | `fn is_mutable_cargo_target_path(path)` | 硬编码 `/work/tgoskits/target/` + `/work/macrocheck-target/`。`core/src/mm.rs:22` 还有一份**重复**。 |
| 16 | `api/src/imp/fs/fd_ops.rs:34` + `api/src/file/fs.rs:20` | `let in_debug_build = path.contains("/work/tgoskits/target/debug/build/")` | 硬编码路径检查。 |

**建议**：#14 单独一个 commit 删除（最大一坨，~330 行）。#15/#16 评估是否还需要。

---

## 5. 🔊 可选降噪 warn（按当前调试需求保留，不默认删）

当前口径调整为：**线程 clone / exit、重要读盘写盘动作、以及异常处理相关插桩默认保留**。  
只有在后续明确确认“不再依赖该类日志”时，才考虑降级或删除。

以下项目属于“如果要降噪，可以单独评估”，**不是当前默认清理项**：

| # | 位置 | 标签 | 触发频率 | 建议 |
|---|---|---|---|---|
| 17 | `api/src/file/fs.rs:188` | `[BUILD_IO_CLOSE]` | 每次文件 close | 当前保留（重要写盘动作） |
| 18 | `api/src/file/fs.rs:256` | `[BUILD_IO_BULK]` | 每次大块 write | 当前保留（重要大文件写盘动作） |
| 19 | `api/src/imp/mm/mmap.rs:166` | `[SHARED_FILEMAP]` | 每个 shared-file mmap 注册（限流：前 8 + 2^n） | 当前保留（共享文件映射动作） |
| 20 | `api/src/imp/mm/mmap.rs:282` | `[SHARED_FILESYNC]` | 每个 shared-file flush（限流） | 当前保留（共享文件落盘动作） |
| 21 | `api/src/imp/mm/mmap.rs:813` | `[MMAP_POPULATE]` | 每个 file mmap populate；**还 dump 文件前 32 字节** | 保留事件本身；若要收敛，只去掉 bytes dump |
| 22 | `api/src/imp/fs/ctl.rs:388` | `[FILE_ARTIFACT_HEALTH]` | 只对硬编码 bench 路径触发（#14 的一部分） | 随 #14 一起删 |

---

## 6. ✅ 合理保留（无改动建议）

以下日志/代码是**合理的稀有/错误路径**（`warn!`-level + 失败门控），保留：

- `axmm/aspace.rs`：`[PF_RANGE]`(641)、`[PF_COW_FAIL]`(661)、`[PF_PERM_FIX]`(667-672, 已降 `debug!`)、`[PF_ALLOC_FAIL]`(677)、`[PF_NONE]`(filecache:192)
- `axmm/backend/mod.rs`：`[PF_BAD_BACKEND]`(227)
- `axmm/backend/alloc.rs`：`[ALLOC_FAIL_FRAME]`(189)、`[ALLOC_FAIL_MAP]`(206)
- `core/src/page_cache.rs:351`：`[PG_ERR]`（live 那条）
- `api/src/imp/fs/io.rs`：`[WRITE_FAIL]`（仅 write 出错时）
- `api/src/imp/task/exit.rs:140`：`flush shared file mappings failed`（真错误路径）
- `axmm/aspace.rs:912-927`：`describe_vaddr`（被 `src/mm.rs:102/109` 用于 trap 上报）
- `axmm/backend/mod.rs:261-278`：`debug_kind()` / `debug_name()`（`describe_vaddr` 的唯一消费者）

另按当前调试需求，以下**高价值运行态日志**也默认保留：

- `task clone/exit` 相关日志：用于观察并发度窗口、线程风暴、构建期间的任务生命周期。
- 重要读盘/写盘动作日志：如 `BUILD_IO_CLOSE`、`BUILD_IO_BULK`、shared-file mmap/sync 等。
- 异常/缺页/权限修复/COW/分配失败等异常处理插桩：用于定位真正的运行态故障，而不是单纯性能问题。

---

## 7. 建议处理顺序（风险从低到高）

1. **纯删除（零行为风险）**：§1 全部 + §2 全部。
   - `flush_tlb_all_global`、3 个 page_cache 死函数、`map_filecache_eager`、`_total_pages` 死语句、`mapped_via_shared_filecache` 死 flag、aspace 近不可达防御日志。
   - 合计 **~140 行**，删完零影响。
2. **大块 stale 删除（单独 commit）**：§4 #14（ctl.rs artifact 子系统 ~330 行）。删前再 grep 一遍 `is_debug_target_path` / `is_debug_tracked_artifact` 的所有引用，确认没被非日志逻辑依赖。
3. **参数链收尾**：§3 #10–#13。要么删形参（+ 改 5–6 个调用方），要么把 `reason/op` 真用起来做日志。
4. **可选降噪**：§5 #17–#21 仅在明确不再需要这些运行态日志时处理；当前默认不做。
5. **可选**：§4 #15/#16（`is_mutable_cargo_target_path` / `in_debug_build` 硬编码路径评估）。

---

## 附：验证用 grep（删完跑一遍确认干净）

```bash
for t in FILE_ARTIFACT_HEALTH FILE_ARTIFACT FILE_CTL_TRACE \
         BUILD_IO_CLOSE BUILD_IO_BULK SHARED_FILEMAP SHARED_FILESYNC MMAP_POPULATE \
         map_filecache_eager flush_tlb_all_global \
         read_bytes_cached get_or_create_file_cache_for_file file_page_cache_total_pages \
         is_mutable_cargo_target_path _total_pages mapped_via_shared_filecache; do
  hits=$(grep -rl "$t" --include='*.rs' arceos api core src 2>/dev/null | wc -l | tr -d ' ')
  [ "$hits" -gt 0 ] && echo "  STILL PRESENT: $t ($hits files)" || true
done
echo "  (no output = all cleaned)"
```
