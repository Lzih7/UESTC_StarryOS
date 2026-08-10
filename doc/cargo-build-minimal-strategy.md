# Cargo Build SMP 修复现状

## 目标

本文档记录当前仓库里，针对 `SMP=8` 下 `cargo build` 随机损坏、`build-script-build` 异常和多核不稳定问题，**已经实际落地并正在生效**的修复策略。

这不是早期排查草稿，而是基于当前代码和最新 `rv.log` 的现状说明。

当前阶段目标是：

- 让 `src/2.sh` 中的多核 Rust/Cargo 构建持续推进
- 保住 `exec` 和只读 `.so` 的 page cache 收益
- 对新鲜编译产物使用更保守的一致性边界
- 优先保证正确性，而不是 page cache 覆盖率或写路径性能

## 最新结论

从当前代码和最近 `rv.log` 看，之前最关键的损坏症状已经明显收敛：

- 不再出现 `BUILD_IO_TRACE ... Err(EINVAL)`
- 不再出现 `file truncated`
- 不再出现 `unsupported version 0 of Verneed record`
- 不再出现 `.rcgu.o: file format not recognized`

同时，`build-script-build` 已经可以稳定完成：

- 产物能正常 `BUILD_IO_CLOSE`
- `build-script-build` 可成功 `EXEC_OK`
- `BUILD_SCRIPT_EXEC` 中 `verneed_version=Some(1)`，说明执行前读取到的 ELF 动态段是健康的

也就是说，当前主要问题已经不再是“编译产物在写出阶段随机损坏”，而是进入了“构建继续向前推进”的阶段。

## 当前保留的策略

### 1. Cargo target 目录下的新鲜产物，`exec` 不走 FilePageCache

当前 `exec` 加载 ELF 时，会对 cargo target 目录做特殊处理：

- 普通稳定文件：仍可走 `FilePageCache`
- `/work/tgoskits/target/` 和 `/work/macrocheck-target/` 下的新鲜产物：改走 direct reader

对应代码：

- [`core/src/mm.rs:27-55`](file:///Users/liubin/Desktop/T202510003996120-1441/core/src/mm.rs#L27-L55)
- [`core/src/mm.rs:309-326`](file:///Users/liubin/Desktop/T202510003996120-1441/core/src/mm.rs#L309-L326)

这样做的目的很明确：

- 避开新鲜编译产物刚写完又立刻 `exec` 时，命中旧 cache 实例的风险
- 保留系统 ELF、稳定 `.so` 的 page cache 收益

### 2. Cargo target 目录下的 `MAP_PRIVATE` 文件映射，也不强制走 FilePageCache

对于文件 `mmap`，当前只让**非可写**且**非 mutable cargo target 路径**的映射走 `map_filecache`。

对应代码：

- [`api/src/imp/mm/mmap.rs:709-730`](file:///Users/liubin/Desktop/T202510003996120-1441/api/src/imp/mm/mmap.rs#L709-L730)

这条边界的含义是：

- 只读 `.so`、稳定系统库：继续保留共享 file cache/page cache 收益
- cargo target 里的新鲜私有映射：回退到普通 private page filler

### 3. writable `MAP_SHARED` 仍回退到旧 shared mapping + flush 路径

当前没有重新启用 writable shared file mapping 走 FileCacheShared。

对应代码里仍保留 fallback 路径和验证日志：

- [`api/src/imp/mm/mmap.rs:153-179`](file:///Users/liubin/Desktop/T202510003996120-1441/api/src/imp/mm/mmap.rs#L153-L179)
- [`api/src/imp/mm/mmap.rs:208-230`](file:///Users/liubin/Desktop/T202510003996120-1441/api/src/imp/mm/mmap.rs#L208-L230)

保守策略是：

- writable shared mmap 不参与新的共享 file cache 语义
- 回写仍走显式 `write_at + invalidate`

## 当前真正解决问题的几条修复

### 1. regular file 写路径引入 writer guard，并覆盖 FD 生命周期

当前 regular file 在 `open` 时就进入 active writer 集合，直到 `close` 才退出。

对应代码：

- [`api/src/file/fs.rs:156-186`](file:///Users/liubin/Desktop/T202510003996120-1441/api/src/file/fs.rs#L156-L186)
- [`core/src/page_cache.rs:255-276`](file:///Users/liubin/Desktop/T202510003996120-1441/core/src/page_cache.rs#L255-L276)

目的：

- 避免“文件还处在可写 FD 生命周期里，但读侧已经开始复用/创建 cache”
- 让 `get_or_create_file_cache()` 只在文件 quiescent 时发生

对应 page cache 入口：

- [`core/src/page_cache.rs:240-253`](file:///Users/liubin/Desktop/T202510003996120-1441/core/src/page_cache.rs#L240-L253)
- [`core/src/page_cache.rs:325-340`](file:///Users/liubin/Desktop/T202510003996120-1441/core/src/page_cache.rs#L325-L340)

### 2. 所有 regular file 写后统一 invalidate page cache registry

当前 regular file 写成功后，会删除对应 `(device, inode)` 的 page cache registry 项。

对应代码：

- [`api/src/file/fs.rs:228-297`](file:///Users/liubin/Desktop/T202510003996120-1441/api/src/file/fs.rs#L228-L297)
- [`core/src/page_cache.rs:292-317`](file:///Users/liubin/Desktop/T202510003996120-1441/core/src/page_cache.rs#L292-L317)

这适用于：

- `write/write_at/append/set_len`
- `truncate`
- `open(O_TRUNC)`
- `shared_file_sync`
- `rename/unlink` 等目录项变更路径

注意：

- `invalidate_file_page_cache()` 仍然只能删除 registry 条目
- 已经分发出去的旧 `Arc<FilePageCache>` 不能被“瞬时杀死”
- 因此它必须和 writer guard 配合使用，单独 invalidate 仍然不够

### 3. `sys_write/sys_pwrite64/writev` 先拷到内核缓冲，再写文件

当前普通写系统调用已经先把用户缓冲拷入内核缓冲，再交给文件层。

对应代码：

- [`api/src/imp/fs/io.rs:15-24`](file:///Users/liubin/Desktop/T202510003996120-1441/api/src/imp/fs/io.rs#L15-L24)
- [`api/src/imp/fs/io.rs:174-214`](file:///Users/liubin/Desktop/T202510003996120-1441/api/src/imp/fs/io.rs#L174-L214)

这一步的意义是：

- 避免高并发编译时，写路径直接从用户页取数据
- 防止用户页内容变化把 `.o/.a/.rlib/.d` 写坏

### 4. ext4 文件扩容不再是“只改 inode size”，而是 dense zero-fill

这是这轮修复里最关键的一刀。

当前 `vendor/lwext4_rust` 中：

- `set_len(len > cur_len)` 不再只是改 inode size
- `write_at(pos > EOF)` 也不会先稀疏扩容再补尾写
- 统一改成真实的 `zero_fill_range()`：逐块分配、逐块补零、最后再更新 size

对应代码：

- [`vendor/lwext4_rust/src/inode/file.rs:124-168`](file:///Users/liubin/Desktop/T202510003996120-1441/vendor/lwext4_rust/src/inode/file.rs#L124-L168)
- [`vendor/lwext4_rust/src/inode/file.rs:239-293`](file:///Users/liubin/Desktop/T202510003996120-1441/vendor/lwext4_rust/src/inode/file.rs#L239-L293)
- [`vendor/lwext4_rust/src/inode/file.rs:341-349`](file:///Users/liubin/Desktop/T202510003996120-1441/vendor/lwext4_rust/src/inode/file.rs#L341-L349)

这个修复针对的正是之前日志里出现过的典型链路：

- `set_len_with_cache(end)` 先把 inode size 拉大
- 后续大偏移尾写失败
- 文件大小看起来已经变大，但实际块并没有正确写出来
- 最终表现成 `file truncated` 或 ELF 动态段损坏

当前这条链已经被新的 dense zero-fill 替换掉。

### 5. ext4 读路径不再“顺手分配块”

之前 `get_inode_fblock()` 读写共用，底层是：

- `ext4_fs_get_inode_dblk_idx(..., true)`

这意味着读路径查空洞时，也可能带着 `create=true` 去分配块，污染 inode/extent 元数据。

现在已经明确拆开：

- 读路径：[`get_inode_fblock_read()`](file:///Users/liubin/Desktop/T202510003996120-1441/vendor/lwext4_rust/src/inode/file.rs#L28-L35)
- 写路径：[`get_inode_fblock_write()`](file:///Users/liubin/Desktop/T202510003996120-1441/vendor/lwext4_rust/src/inode/file.rs#L36-L43)

`read_at()` 已全部改成只用 read 版本：

- [`vendor/lwext4_rust/src/inode/file.rs:171-237`](file:///Users/liubin/Desktop/T202510003996120-1441/vendor/lwext4_rust/src/inode/file.rs#L171-L237)

这是当前另一个已经确认正确的修复。

## 当前保留的验证日志

这些日志仍然有价值，而且从最新 `rv.log` 看，信息密度是够的：

### 1. `BUILD_IO_CLOSE`

用于确认 build 输出文件真的成功走到 close：

- [`api/src/file/fs.rs:173-186`](file:///Users/liubin/Desktop/T202510003996120-1441/api/src/file/fs.rs#L173-L186)

### 2. `BUILD_IO_TRACE`

仅在异常或可疑尺寸变化时打印：

- [`api/src/file/fs.rs:267-289`](file:///Users/liubin/Desktop/T202510003996120-1441/api/src/file/fs.rs#L267-L289)

它之前帮助定位了：

- `write_at` 大偏移尾写失败
- `size_after < expected_end`
- `Err(EINVAL)`

### 3. `BUILD_SCRIPT_EXEC`

在 `exec build-script-build` 之前，低频检查 ELF 摘要：

- [`core/src/mm.rs:21-25`](file:///Users/liubin/Desktop/T202510003996120-1441/core/src/mm.rs#L21-L25)
- [`core/src/mm.rs:94-162`](file:///Users/liubin/Desktop/T202510003996120-1441/core/src/mm.rs#L94-L162)

当前它已经给出正面证据：

- `verneed_found=true`
- `verneed_version=Some(1)`

### 4. `FUTEX_TIMEOUT`

仍用于判断 cargo 主线程是否长时间停在同一个 futex：

- `api/src/imp/futex.rs`

当前它仍然适合作为“构建是否只是慢、还是已经挂死”的探针。

### 5. `SHARED_FILEMAP` / `SHARED_FILESYNC`

用于确认 writable shared file mapping 仍走回退路径：

- [`api/src/imp/mm/mmap.rs:153-179`](file:///Users/liubin/Desktop/T202510003996120-1441/api/src/imp/mm/mmap.rs#L153-L179)
- [`api/src/imp/mm/mmap.rs:208-230`](file:///Users/liubin/Desktop/T202510003996120-1441/api/src/imp/mm/mmap.rs#L208-L230)

## 最新 `rv.log` 对当前策略的反馈

当前日志给出的信号是正向的：

- `build_script_build-*` 对应 `.d/.o/symbols.o/build-script-build` 都能正常 `BUILD_IO_CLOSE`
- `quote` / `proc-macro2` / `libc` 的 `build-script-build` 都能成功 `EXEC_OK`
- 构建过程持续推进到更多 crate，例如 `allocator-api2`、`foldhash`、`errno`、`mio`、`thiserror`

因此当前判断是：

- “产物写坏”这一主问题已经明显收敛
- 现在看到的更多是正常推进过程中的并发压力，而不是旧的文件一致性灾难

## 当前仍然保守处理的点

### 1. Cargo target 目录仍继续绕开 page cache

这是阶段性保守边界，不是最终理想形态。

原因很现实：

- 新鲜产物生命周期最复杂
- 刚生成就被 `exec` / `mmap` / `ld.so` 再次读取
- 即使 registry invalidate 已做，旧 cache 实例存活问题仍然存在

### 2. writable shared mmap 继续回退

当前不建议在未重新验证前，把 writable `MAP_SHARED` 接回共享 file cache。

### 3. `prefetch` 仍不能激进恢复

当前 `build-script-build` 和 `rustc/ld` 压力下，不应把大 ELF 的整文件预取重新打开。

## 后续演进顺序

如果后面继续推进，不建议同时动太多层。推荐顺序是：

1. 继续观察 `src/2.sh` 下多核 `cargo build` 是否能长时间稳定推进
2. 继续保留现有低频日志，确认没有旧的损坏症状回归
3. 若后续只剩性能问题，再单独评估：
   - ext4 大写持锁时间
   - shared/private mmap 路径的代价
   - 是否需要收窄 cargo target 绕开 page cache 的范围
4. 在没有新证据前，不要贸然重新打开：
   - writable `MAP_SHARED -> FileCacheShared`
   - cargo target 新鲜产物的 file cache 复用
   - 大 ELF 整文件预取

## 结论

当前仓库里，针对 `SMP=8 cargo build` 的最新可用策略可以概括成一句话：

**对稳定系统文件继续保留 page cache 收益；对 cargo target 里的新鲜产物，坚持 direct read + 写后失效 + writer guard + dense zero-fill 这条保守路径，优先保住多核构建正确性。**
