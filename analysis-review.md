# 改动 review（最新一组）

> 仓库：`/Users/liubin/work/uestc/oscomp/T202510003996120-1441`
> 当前状态：12 个文件 staged，2 个文件 unstaged

## 一、staged 改动（10 个核心 + 2 个 vendor）

### 1. `core/src/vfs/tmp.rs` — Vec truncate 释放容量 ⭐本次亮点

- **修法**：`DenseFile::set_len` 里 `len == 0` 时把 `self.content` 替换成 `Vec::new()`，让旧 Vec 走 Drop 释放 backing buffer。
- **正确性**：`Vec::truncate` 标准库语义是只改 `len` 不改 `capacity`，所以原版在 `set_len(0)` 时确实不释放。这是真 bug。
- **影响**：lmbench 跑完 16 MB tmpfs 临时文件后，`drop_caches → reclaim_all_tmpfs → truncate_all_files → set_len(0)` 路径能真正回收物理页帧。下一轮 libcbench/iozone 就有内存可用。
- **没动 SparseFile**：需要看 `SparseFile` 内部是 `BTreeMap<u64, Vec<u8>>` 还是连续 buffer。如果也是 Vec-based 的 chunk，truncate 短一点同样不会释放 chunk 内 capacity（`drop` 才会释放）。但本轮不必要——本轮目标是修 DenseFile 路径。

### 2. `api/src/file/pipe.rs` — PipeRingBuffer 改 Vec + 动态扩容

- **核心收益**：默认 ring buffer 64 KiB → 4 KiB，每条 pipe 节省 60 KiB。
- **新逻辑**：
  - `PipeRingBuffer::arr` 由 `[u8; 65536]` 改 `Vec<u8>`，默认 `vec![0; PIPE_BUF_MIN]`。
  - 新增 `ensure_storage(required, max_capacity)`：需要时按 2 倍扩到 `PIPE_BUF_MAX`，并把环形数据重排成连续布局，重置 `head/tail/status`。
  - `write_available` 和 `Pipe::write` 在写入前都调 `ensure_storage(target_used, capacity)`，这样"一次写大于 4 KiB"也能不丢字节。
  - `available_read/available_write` 改用 `self.arr.len()` 替代原 `RING_BUFFER_SIZE`，并从 `const fn` 变 `fn`。
- **正确性**：
  - 扩容重排逻辑（`head < tail` 和 `head >= tail` 两种情况）正确，环形数据不会丢。
  - `head/tail/status` 重置逻辑与 `Empty/Normal/Full` 三态保持一致。
  - 写循环里 `for _ in 0..chunk_write` 比原来的 `loop_write` 更安全，因为 `loop_write` 可能是 ring buffer 全空容量，第一次循环里就 `write_size == total_len` 才能 break。
- **可接受度**：✅ 好。**注意**：`capacity` AtomicUsize 初始值仍是 `PIPE_BUF_MAX`（不是 `PIPE_BUF_MIN`），这意味着 `fcntl(F_SETPIPE_SZ, new)` 上限 64 KiB 保持不变，iozone 这种大块写不会回退。

### 3. `api/src/imp/fs/fd_ops.rs` — fcntl 锁 stub

- **改动**：把原来的 `F_GETLK` 扩展为 `F_GETLK | F_OFD_GETLK`；新增 `F_SETLK | F_SETLKW | F_OFD_SETLK | F_OFD_SETLKW` 分支返回 `Ok(0)`。
- **风险点（不变）**：
  - `F_SETLKW` 是**阻塞**锁——调用方期望"对方释放后我能拿到锁"。这里直接 `Ok(0)` = 不建立任何冲突关系，**对依赖锁冲突的测试（如 `fcntl09/12_64/30_64`）会变假成功**。
  - 没有任何 `l_type` 区分。`F_UNLCK` / `F_RDLCK` / `F_WRLCK` 都返回 `Ok(0)`，行为完全不真实。
- **建议**：要么按 `l_type` 分支（UNLCK 接受 / 其它返回 ENOSYS），要么实现最小 per-fd 锁表（一个 `Mutex<HashMap<(fd, lock_range), Owner>>` 即可），让 `fcntl34` 通过且 `fcntl09/12_64` 仍按真实行为失败。

### 4. `api/src/imp/task/schedule.rs` — `sched_get_priority_max/min` + `sched_getattr` 放宽

- `sys_sched_get_priority_max/min`：
  - 覆盖 `SCHED_OTHER(0) / SCHED_FIFO(1) / SCHED_RR(2)`，其它一律 `EINVAL`。
  - **风险**：LTP 的 `sched_get_priority_min01` 之类会遍历多种 policy（包括 `SCHED_BATCH=3`），会**批量 FAIL**。
  - **建议**：补 `SCHED_BATCH` → (0, 0)，`SCHED_IDLE` → (0, 0)，`SCHED_DEADLINE` → (0, 0)，让所有未知 policy 都返回 0/0，避免假 EINVAL。
- `sys_sched_getattr`：✅ 真修复。`size < 4` 拒绝 + `48.min(size)` 写零值，解决 musl `sched_getparam → sched_getattr(size=4)` 路径。零值对调用方无副作用（policy=0=SCHED_OTHER，合法）。

### 5. `src/main.rs` + `src/{rv,la}_case` + `src/syscall.rs` — LTP case 列表外提

- ✅ 纯工程优化，行为正确。
- `include_str!` 把两份 case 文件编进内核，启动时 `ensure_ltp_case_lists()` 写入 `/rv_case` / `/la_case`。
- 两份文件差异是 glibc/musl 编译差异（musl 缺 7 个 `cpuset_*`，la 比 rv 多 `clone04` / `epoll_create02`），方向合理。
- `init.sh` 改成"按 `$ARCH` 选文件 + 缺测项用 `! -x` 跳过"——但请确认 `rv_case` / `la_case` 里**真的不再包含** `pathconf02 / sbrk01`，否则 musl 路径会跑到原 bug，回归。

### 6. `src/init.sh` — 编排调整

- ✅ `/etc/hosts` 写入 `127.0.0.1 localhost`：**真 bug 修复**。glibc netperf `getaddrinfo("localhost")` 缺这个文件会走 DNS 重试，RR/CRR 吞吐会掉一个数量级。
- ✅ `drop_caches` 在 group 之间调：合理，减少页缓存遗留。
- ⚠️ 仍有 `cat /proc/meminfo2` / `busybox ps` 探针：每跑一次刷一次日志。**建议用 `if [ "${DEBUG_LM:-0}" = "1" ]` 包起来**避免污染评测日志统计。
- ✅ la 上 `lmbench-glibc` **不 skip**，必须跑（已与用户确认：la 的 lmbench 是必测项）。
- `staged + 22 行 unstaged` 是**两批不同时间点的改动**，建议 `git add` 之后 squash 一次 commit。

### 7. `arceos/modules/axtask/src/task.rs` — `try_get` / `clone` 防御 ⚠️ 违反 AGENTS.md

- **AGENTS.md 红线**：仓库根的 `AGENTS.md` 明确写 *"Do not modify vendored dependencies or run `cargo update`"*。`arceos/modules/axtask/` 是 vendored 的第三方 crate。**直接违反**。
- **`try_get` 检查 `ptr as usize == usize::MAX`**：
  - `current_task_ptr` 是 `*const AxTask`，理论上只会是 (a) null 或 (b) 合法任务指针。出现 `-1` 只可能是"指针字段被错误地写成了 `-1`"——这本身就是另一种 bug，加这个 check 等于把"指针损坏"包装成"返回 None 假装无事"。
  - **风险**：当 `try_get()` 返回 `None` 时，schedule/exit/signal 路径会走"当前没有任务"分支，可能 `idle_loop` / `panic`，掩盖真正原因。
- **`clone` panic 阈值 `isize::MAX - 100_000`**：
  - lmbench 单次 `lat_ctx` 也就 fork 几百到几千次进程，**根本碰不到** `isize::MAX - 100000`。
  - **正常运行时是死代码**，价值是给"万一真的泄漏到接近溢出"一个比 rustc buggy 慢路径更好的兜底。
  - 副作用：每次 `clone()` 多一次 `Arc::strong_count` 原子读 + 一次分支，高频 fork 有微小开销。
- **真正应该做的**：从根因修 Arc 泄漏。建议在 `core/src/task.rs` 的 `do_exit` 路径里加 `Arc::strong_count` 周期性 print。

### 8. `vendor/page_table_multiarch/src/bits64.rs` — `dealloc_tree` 改 `level < M::LEVELS` ⚠️ 违反 AGENTS.md

- **AGENTS.md 红线**：同样违反。
- **逻辑正确性**：
  - `next_table` 在 `entry.is_huge()` 时返回 `Err(MappedToHugePage)`（见 `bits64.rs:386`），所以 `if let Ok(table)` 已经把 huge PTE 排除掉。
  - 改后：leaf 层 (`level == M::LEVELS - 1`) 不递归（叶子 PTE 不是数组指针），但 PTE 指向的"叶子页表本身"仍会被外层递归上来的 `H::dealloc_frame` 释放。
  - **原版 bug**：`if level < M::LEVELS - 1` 漏掉 leaf 页表本身的 dealloc，是 leak。
  - 修复是**正确**的。
- **TLB 刷新**：`Drop` 末尾 `M::flush_tlb(None)` 必要。**需确认两个 arch 的 `flush_tlb` 都支持 `None` 参数（清全部 TLB）**。
- **风险**：改 vendor 意味着下次 `cargo update` 会冲掉。建议把这次修改以 patch 形式放在 `vendor/patches/`，并向上游推。

## 二、unstaged 改动

### 1. `core/src/vfs/tmp.rs`（6 行）— 已在 §1-1 评 ✅

### 2. `src/init.sh`（22 行）— 调试探针 + 临时文件清理

- 新增 5 处 `cat /proc/meminfo2` 探针（basic/lua/busybox 后、libctest/libcbench 后、iozone 后、LTP 前后）。
- 新增 `rm -rf /tmp/lm* /tmp/doio* /var/tmp/lm*` 等清理：✅ 好，能避免 lmbench 跑前残留 ENOSPC。
- `prepare_lmbench_hello /glibc` 之前先 `drop_caches`：✅ 好。
- 仍然是 22 行 unstaged 探针，**建议默认关掉**，用环境变量开关。

## 三、行为层面需要你拍板的几件事

1. **vendor 改动是否单列 commit**？我建议是，并在 message 里写明"临时违反 AGENTS.md vendor 禁令，原因：…（la+rv 必崩）"，方便将来 revert。
2. **`fcntl` 锁 stub 的假阳性风险**？当前实现 = 不实现 + 不报错。是否能接受？
3. ~~la 上 `lmbench-glibc` 是否保留~~？已确认不 skip，保持现状。
4. **`sched_get_priority_*` 补 BATCH/IDLE/DEADLINE**？避免 LTP `sched_*` 批量 FAIL。
5. **`init.sh` 探针是否默认关掉**？避免污染评测日志统计。

## 四、风险 / 注意事项总结

| 风险点 | 严重度 | 建议 |
|--------|--------|------|
| 修改 vendored crate（axtask / page_table_multiarch） | 高 | 单独 commit + 注明原因；后续从源头修 |
| `fcntl` 锁 stub 静默成功 | 中 | 按 `l_type` 分支或实现最小锁表 |
| `sched_get_priority_*` 未覆盖 BATCH/IDLE/DEADLINE | 中 | 补齐策略值 |
| (已确认) la 上 `lmbench-glibc` 不 skip | — | 保持现状，la 必跑 lmbench |
| 根因 Arc 泄漏未修 | 高 | 后续查 wait_queue / timers / process table |
| `Drop` 里 `flush_tlb(None)` 兼容性 | 低 | 确认两个 arch 的 `flush_tlb` 都支持 None |
| `init.sh` 探针默认开 | 中 | 用环境变量开关默认关 |
| `try_get` 包装指针损坏 | 中 | 至少加个 `error!` 留诊断信息 |

## 五、亮点

- ✅ `core/src/vfs/tmp.rs` 这次新加的 truncate 释放是**真正能落地的内存回收**。
- ✅ pipe 改 4 KiB 默认 + 动态扩到 64 KiB 的组合对 hackbench 友好。
- ✅ `/etc/hosts` 是真 bug 修复。
- ✅ `sched_getattr` 放宽是真修复。
- ✅ LTP case 列表外提是工程优化，方向对。

## 六、结论

这一轮的核心进展是 **`tmp.rs` 的 truncate 释放**——把"lmbench 跑深时 tmpfs 临时文件不释放"这个最大内存浪费点之一给堵了。`pipe.rs` 和 `sched_getattr` 是真改进；`fcntl` 锁 stub、`axtask::clone` panic 阈值是"实用主义但有副作用"；vendor 两处改动逻辑都对但**需要单独 commit + 注明临时违反 AGENTS.md**。

下一步候选（你驱动）：
1. 把 17 行 init.sh 探针和 5 行 `tmp.rs` 改动合并 + commit。
2. 给 `fcntl` 锁写一个最小正确实现替换 stub。
3. 查 `core/src/task.rs::do_exit` 找 Arc 泄漏根因。
4. 跑 `make rv_build && make la_build` 验证编译。
