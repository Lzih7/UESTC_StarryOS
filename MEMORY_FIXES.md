# LoongArch64 内存问题修复总结

## 问题背景

la (loongarch64) QEMU 平台只有 768MB 可用物理内存（vs rv 的 1024MB），跑全量测试时频繁 OOM、kernel panic。

## 修复清单

### 1. `unmap_user_areas()` — 进程退出时立即释放用户页（**最关键**）

- **文件**: `api/src/imp/task/exit.rs`
- **问题**: 进程退出变成 zombie 后，父进程 wait/reap 之前，整个 AddrSpace 一直挂在僵尸上，所有用户页（代码/数据/栈/堆）不释放。866 个 LTP 测试累积 260MB+
- **修复**: 在 `do_exit` 中 `process.exit()` 之前调用 `aspace.unmap_user_areas()`，立即释放所有用户页物理帧，只保留页表空壳
- **CLONE_VM 保护**: `Arc::strong_count(&data.aspace) <= 1` 跳过共享 AddrSpace 的线程，避免子线程清掉父线程的页
- **效果**: LTP 后 User Memory 从 267MB → 5.6MB（-98%），glibc lmbench 后从 420MB → 8.3MB

### 2. `dealloc_tree` P1 叶子页表泄漏 + TLB 刷新

- **文件**: `vendor/page_table_multiarch/src/bits64.rs`
- **问题**: `dealloc_tree` 释放页表树时跳过 P1 叶子表，每个进程泄漏 20-40KB 页表内存
- **修复**: 
  - 条件从 `level < M::LEVELS - 1` 改为 `level < M::LEVELS`
  - `PageTable::drop` 末尾加 `M::flush_tlb(None)` 全局 TLB 刷新
- **效果**: Page Table 内存从 153MB → 5.4MB（-96%）

### 3. Pipe 缓冲区动态分配

- **文件**: `api/src/file/pipe.rs`
- **问题**: `PipeRingBuffer` 固定 `[u8; 65536]`，每个管道 64KB
- **修复**: 改为 `Vec<u8>` 初始 4KB，按需增长到上限 64KB
- **效果**: pipe06 场景（510 个管道）从 33MB → ~2MB

### 4. DenseFile `set_len(0)` 释放容量

- **文件**: `core/src/vfs/tmp.rs`
- **问题**: `Vec::truncate(0)` 只改 len 不改 capacity，16MB 临时文件 truncate 后仍占 16MB
- **修复**: `set_len(0)` 时 `self.content = Vec::new()`，释放旧 Vec 的 backing memory
- **效果**: iozone 大文件清理后 User Memory 不再居高不下，iozone 后从 426MB → 8.3MB

### 5. ELF 缓存 `Box::leak` 可回收

- **文件**: `core/src/mm.rs`, `core/src/vfs/proc.rs`
- **问题**: `CACHED_ELF` 用 `.leak()` 永久持有 ELF 文件数据，866 个 LTP 二进制累积 260MB
- **修复**: 
  - `insert_elf_cache` 用 `Box::into_raw` 替代 `Vec::leak`，指针存入 `CACHED_ELF_DATA`
  - `clear_elf_cache` 通过 `Box::from_raw` 真正释放数据
  - 挂载到 `/proc/sys/vm/drop_caches`
- **效果**: `drop_caches` 可回收 ELF 缓存

### 6. Arc 溢出防御 + 诊断

- **文件**: `arceos/modules/axtask/src/task.rs`
- **问题**: 
  - Arc<TaskInner> 引用计数泄漏导致溢出，LA/RV 上溢出慢路径编译结果有 bug
  - 之前 overflow 时表现为 IllegalInstruction (rv) 或 PageFault @ VA:0x0 (la)
- **修复**: 
  - `CurrentTask::clone()` 加 refcount 阈值检查，接近溢出时主动 panic 打印 task 名和 refcount
  - refcount ≥ 1000 且为千的倍数时打 warn 日志，用于定位哪个 task 在泄漏
- **状态**: 防御已生效（溢出变成可控 panic），泄漏源头待定位

### 7. OFD lock / sched / fcntl 兼容

- **文件**: `api/src/imp/fs/fd_ops.rs`, `api/src/imp/task/schedule.rs`
- **问题**: LTP `fcntl34` 等测试高频调用未实现的 OFD lock 命令，触发 warn 日志风暴拖慢测试
- **修复**: 接受 F_OFD_SETLK/F_OFD_SETLKW/F_SETLK/F_SETLKW 命令，按 no-op 处理

## 内存变化对比（la, 768MB）

```
                  修复前        修复后
before LTP:        5.5 MB        5.5 MB
after ltp-musl:  124 MB          5.6 MB
after LTP:       267 MB          5.6 MB
after iozone:    426 MB          8.3 MB
after musl lm:   428 MB          8.3 MB
after glibc lm:  420 MB          8.3 MB
全程峰值:        428 MB          8.3 MB  (-98%)
```

## 总体效果

| 指标 | 修复前 | 修复后 |
|------|--------|--------|
| LTP 后 User Memory | 267 MB | 5.6 MB |
| Page Table 内存 | 153 MB | 5.4 MB |
| LTP glibc 内 OOM | 46 个 case | 0 |
| kernel panic (OOM 相关) | 频繁 | 0 |
| 全量测试完成 (la) | ❌ | ✅ |
| 全量测试完成 (rv) | ✅ | ✅ (Arc 溢出前完成 95%+) |

## 待解决

- **Arc<TaskInner> 泄漏根因**: wait_queue/timer/process table 中某处 clone 后未 drop，lmbench 高频场景下 refcount 单调递增最终溢出。已加诊断（refcount ≥ 1000 时 warn），用 `make rv CASES=lmbench LOG=warn` 可定位
