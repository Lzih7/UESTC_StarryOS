# sys_mmap 详解

本文逐阶段讲解 [`sys_mmap`](../../api/src/imp/mm/mmap.rs#L586)，覆盖参数校验、选址、文件后端判定、四种映射后端路由，以及最后遗留的隐患。文中的行号均指向 [`api/src/imp/mm/mmap.rs`](../../api/src/imp/mm/mmap.rs)。

## 1. 函数签名与职责

```rust
pub fn sys_mmap(
    addr: usize,     // 期望映射地址（0 表示由内核选址）
    length: usize,   // 映射长度（字节）
    prot: u32,       // PROT_* 权限
    flags: u32,      // MAP_* 标志
    fd: i32,         // 文件描述符，-1 表示匿名映射
    offset: isize,   // 文件内偏移（有符号，页对齐）
) -> LinuxResult<isize>
```

返回值为映射到的实际虚拟地址（作为 `isize` 传给用户态）。所有失败以 `LinuxError` 表达，最终由系统调用层翻译成 `-errno`。

## 2. 参数与标志位

`prot` 和 `flags` 都通过 `from_bits_truncate()` 转成 bitflags 结构，**未知位被静默丢弃而非报错**（见 [mmap.rs:601、604](../../api/src/imp/mm/mmap.rs#L601)），这是本文末尾"隐患"之一。

### 2.1 `MmapProt`（权限）

定义于 [mmap.rs:516-533](../../api/src/imp/mm/mmap.rs#L516)，只保留 `READ / WRITE / EXEC / GROWDOWN / GROWSUP`。`From<MmapProt> for MappingFlags` 始终带上 `USER` 位，并把三项权限映射成页表属性（[mmap.rs:535-549](../../api/src/imp/mm/mmap.rs#L535)）。

### 2.2 `MmapFlags`（标志）

定义于 [mmap.rs:551-584](../../api/src/imp/mm/mmap.rs#L551)，关键位值如下（与 Linux 一致）：

| 常量 | 值 | 含义 |
| --- | --- | --- |
| `SHARED` | `0x01` | 共享映射 |
| `PRIVATE` | `0x02` | 私有映射（写时复制） |
| `SHARED_VALIDATE` | `0x03` | 共享且校验未知位（数值等于 `0x03`，即 SHARED 位 `0x01` 加校验位 `0x02`，本身已含 SHARED 位） |
| `FIXED` | — | 必须使用指定地址 |
| `FIXED_NOREPLACE` | `0x100000` | 指定地址被占用则失败而非覆盖 |
| `ANONYMOUS` | — | 匿名映射，不关联文件 |
| `LOCKED` | — | 相当于隐式 `mlock` |
| `TYPE` | `0x0f` | 类型掩码，用于从 flags 中取出映射类型 |

## 3. 整体流程

`sys_mmap` 按顺序做以下事情：

1. `length == 0` → `EINVAL`
2. 类型二选一校验（PRIVATE / SHARED / SHARED_VALIDATE）
3. 按 `HUGE`/`HUGE_1GB` 选择页大小（默认 4 KiB）
4. 地址对齐：`start = addr.align_down(page_size)`，`end = (addr + length).align_up(page_size)`
5. 选址（`FIXED` 覆盖 / 默认与 hint 的空洞搜索）
6. 文件后端判定与校验（仅 `!ANONYMOUS && fd >= 0`）
7. 按类型路由到四种后端之一并建映射
8. 若 `populate`，主动把文件数据拷入映射
9. 登记共享页缓存、共享文件写回映射、`MAP_LOCKED` 区间
10. 返回 `start_addr`

## 4. 逐阶段详解

### 4.1 长度与映射类型校验（[mmap.rs:594-610](../../api/src/imp/mm/mmap.rs#L594)）

```rust
if length == 0 { return Err(LinuxError::EINVAL); }
```

然后两道类型检查：

- `map_flags.contains(PRIVATE | SHARED)`：两者同时设置 → `EINVAL`（类型冲突）。
- `!map_flags.intersects(PRIVATE | SHARED | SHARED_VALIDATE)`：三者一个都不含 → `EINVAL`（类型缺失）。

注意这里用的是 `contains`/`intersects`（方法调用，位运算语义），与后文 `match`/`matches!` 里的 `|` 含义不同，详见 §7。

### 4.2 页大小选择（[mmap.rs:612-618](../../api/src/imp/mm/mmap.rs#L612)）

`HUGE_1GB` → `Size1G`；`HUGE` → `Size2M`；否则 `Size4K`。`HUGE_1GB` 被定义为 `MAP_HUGETLB | MAP_HUGE_1GB`，单独检查时优先判断。

### 4.3 地址对齐（[mmap.rs:620-622](../../api/src/imp/mm/mmap.rs#L620)）

```rust
let start = addr.align_down(page_size);
let end = (addr + length).align_up(page_size);
let aligned_length = end - start;
```

`addr` 向下对齐、`addr + length` 向上对齐，得到包含整个请求区间的页对齐范围。这里有两处未做 `checked` 运算（`addr + length` 可能溢出），见 §7。

### 4.4 选址（[mmap.rs:628-662](../../api/src/imp/mm/mmap.rs#L628)）

**`FIXED` / `FIXED_NOREPLACE` 分支**：直接使用 `start` 作为目标地址。`FIXED`（非 NOREPLACE）会先 `aspace.unmap(dst_addr, aligned_length)` 覆盖已有映射；`FIXED_NOREPLACE` 不 unmap，若地址被占用则后续建映射失败。

**默认选址分支**：

```rust
let search_base = if addr == 0 {
    VirtAddr::from_usize((USER_HEAP_BASE + USER_HEAP_SIZE).align_up(page_size))
} else {
    VirtAddr::from(start)
};
aspace.find_free_area(search_base, aligned_length, range, page_size)
    .or(if addr == 0 { None } else {
        aspace.find_free_area(aspace.base(), aligned_length, range, page_size)
    })
    .ok_or(LinuxError::ENOMEM)?
```

要点：

- `addr == 0` 时从 `USER_HEAP_BASE + USER_HEAP_SIZE`（riscv64/loongarch64 上为 `0x5000_0000 + 0x400_0000 = 0x5400_0000`）起搜索，避免把匿名映射塞到靠近 NULL 的低地址（否则 `grep/sed/hush` 会频繁拿到 `0x1000/0x2000` 的地址）。
- 只有**非零 hint** 失败时才回退到 `aspace.base()` 的低地址重搜；`addr == 0` 不提供回退，找不到直接 `ENOMEM`。

`find_free_area`（[aspace.rs:128-165](../../arceos/modules/axmm/src/aspace.rs#L128)）在已占用区域之间找第一个满足对齐与 `size` 的空洞，并保证区间不超出 `limit`（即地址空间 `base..end`）。

### 4.5 文件后端判定与校验（[mmap.rs:664-783](../../api/src/imp/mm/mmap.rs#L664)）

```rust
let mut populate = fd >= 0 && !map_flags.contains(MmapFlags::ANONYMOUS);
```

`fd >= 0` 覆盖了 `fd == 0`（stdin）。随后，仅当 `!ANONYMOUS && fd >= 0` 时进入文件分支：

1. `get_file_like(fd)` 失败 → `EBADF`。
2. 类型为 `Pipe` / `Socket` / `UnixSocket` / `Directory` → `EACCES`（这些类型不可 mmap）。
3. 能 `downcast` 成 `File` 后：
   - 无读权限 → `EACCES`；
   - 写共享映射再查写权限（有 bug，见 §7）；
   - `offset < 0` 或非 4 KiB 对齐 → `EINVAL`；
   - 构造 `SharedFileCacheKey`（`device/inode/generation/offset/length/page_size`），`generation` 用 `ctime` 纳秒区分 tmpfs 中"删除后复用 inode"的新文件。

### 4.6 四种后端路由

路由分两段：先在文件分支内按类型决定数据来源，最后在 [mmap.rs:786-830](../../api/src/imp/mm/mmap.rs#L786) 的 `match map_flags & TYPE` 中真正建映射。四种情况：

**A. `SHARED` / `SHARED_VALIDATE` 文件映射（[mmap.rs:712-727](../../api/src/imp/mm/mmap.rs#L712)）**

- 可写（`PROT_WRITE`）：构造 `SharedFileMapping` 供后续 `msync/munmap/exit` 回写，不查共享页缓存。
- 只读：`lookup_shared_pages(cache_key)` 尝试复用已缓存的 `SharedPages`，未命中则 `load_file_data = true` 准备主动读入。
- 建映射统一走 `map_shared`（`Backend::Shared`）。

**B. `PRIVATE` 文件映射（[mmap.rs:728-782](../../api/src/imp/mm/mmap.rs#L728)）**

- 只读、路径可解析、且非 `is_mutable_cargo_target_path`（即非 `target/`、`macrocheck-target/` 下会被反复写回的可变产物）：走 `get_or_create_file_cache` + `map_filecache`（FileCache，按需缺页 + 跨地址空间共享物理帧）。新缓存会 `prefetch()` 整文件。成功则置 `mapped_via_filecache = true`、`populate = false`。
  - 映射失败则回退到下方私有 `page_filler`。
- 可写，或 FileCache 路径旁路/失败：构造私有 `page_filler` 闭包，缺页时从文件读入对应偏移，走 `map_alloc_with_filler`。可写段必须私有，否则 COW 风暴会拖慢 `cargo build`（见 [mmap.rs:733-741](../../api/src/imp/mm/mmap.rs#L733) 的注释）。

**C. `PRIVATE` + `ANONYMOUS`**

不进入文件分支，`private_page_filler` 为空、`populate` 为 false，走 `map_alloc`（`Backend::Alloc`），按需零页，RISC-V fork 可走 COW。

**D. `SHARED` + `ANONYMOUS`**

同样不进入文件分支，走 `map_shared`，`source` 为 `None` 时新建 `SharedPages`，fork 后复用同一组物理帧。

`match` 的兜底分支 `_ => Err(EINVAL)` 处理了类型既不 SHARED 也不 PRIVATE 的异常情况。

### 4.7 实际建映射（[mmap.rs:786-830](../../api/src/imp/mm/mmap.rs#L786)）

```rust
match map_flags & MmapFlags::TYPE {
    MmapFlags::SHARED | MmapFlags::SHARED_VALIDATE => aspace.map_shared(...)?,
    MmapFlags::PRIVATE => {
        if mapped_via_filecache {
            // FileCache 已建映射，不能再建 Alloc/Shared 区，否则同一 start 叠两个区
        } else if shared_cache_key.is_some() {
            aspace.map_shared(...)?,
        } else if let Some(filler) = private_page_filler.take() {
            aspace.map_alloc_with_filler(..., populate, ..., filler)?,
        } else {
            aspace.map_alloc(..., populate, ...)?,
        }
    }
    _ => return Err(LinuxError::EINVAL),
}
```

这里 `MmapFlags::SHARED | MmapFlags::SHARED_VALIDATE` 出现在 `match` 模式里，是**或模式**（匹配任一值），与 §7 里 `.contains()` 的按位或不同。注意 `PRIVATE` 分支里 `mapped_via_filecache` 为真时什么都不做，因为 `map_filecache` 已在同一 `start` 上建好区域，再建会造成两区叠加、`find()` 可能返回空的 Alloc 区。

### 4.8 populate 预填充（[mmap.rs:832-849](../../api/src/imp/mm/mmap.rs#L832)）

当 `populate` 为真（`fd >= 0` 且非匿名）时，重新打开 `File`、校验 `offset` 在文件长度内，读出 `min(length, file_size - offset)` 字节，并在 `load_file_data || shared_cache_key.is_none()` 时 `aspace.write(start_addr, ...)` 写入映射。这为只读/可写共享文件映射、私有 `page_filler` 映射提供首份数据。

### 4.9 共享页缓存与写回登记（[mmap.rs:850-861](../../api/src/imp/mm/mmap.rs#L850)）

- 若存在 `shared_cache_key`，从刚建的区域取出 `Backend::Shared { pages }`，当 `load_file_data` 时把 `pages` 以 `Weak` 存入 `SHARED_FILE_PAGE_CACHE`（[mmap.rs:82-85](../../api/src/imp/mm/mmap.rs#L82)），供后续完全相同范围的只读共享映射复用。
- 若存在 `file_mapping`（可写共享文件），`register_shared_file_mapping` 登记到 `SHARED_FILE_MAPPINGS`（[mmap.rs:181-208](../../api/src/imp/mm/mmap.rs#L181)），用于退出/`munmap`/`msync` 时回写。

### 4.10 MAP_LOCKED 登记（[mmap.rs:862-868](../../api/src/imp/mm/mmap.rs#L862)）

```rust
if map_flags.contains(MmapFlags::LOCKED) {
    add_or_merge_range(&mut ext.process_data().mlock_ranges.write(),
        start_addr.as_usize(), start_addr.as_usize() + aligned_length);
}
```

把区间合并进 `mlock_ranges`，与 `mlock()` 共用同一状态，使 `MADV_DONTNEED`、`msync MS_INVALIDATE`、`munmap` 等对"已锁区间"的判断保持一致。

## 5. 后端路由总结

| mmap 类型 | 后端 | 数据来源与共享行为 |
| --- | --- | --- |
| PRIVATE + ANONYMOUS | `Alloc`（`populate=false`） | 按需零页；RISC-V fork 走 COW |
| SHARED + ANONYMOUS | `SharedPages` | 直接分配映射；fork 复用同一组帧 |
| PRIVATE 文件，只读，路径可解析，非可变产物目录 | `FileCache`（失败回退） | 新缓存先 `prefetch`；PTE 按需；相同 provider 复用物理帧 |
| PRIVATE 文件，可写或缓存旁路/失败 | `Alloc + PageFiller` | 首次预分配并主动拷文件数据；filler 供后续缺页补数据 |
| SHARED 文件，只读 | `SharedPages`（可按完整范围键复用） | 初始文件数据拷入；缓存键含 device/inode/generation/offset/length/page_size |
| SHARED 文件，可写 | 新 `SharedPages` + `SharedFileMapping` | 初始文件数据拷入；经 `msync/munmap/exit` 显式回写；独立 mmap 不复用可写帧 |

## 6. 两个缓存的区别

- **`FILE_PAGE_CACHE`**（第 3 节提及）：逐文件、逐页提供物理帧，按页号复用，用于只读私有文件映射的 FileCache 后端。
- **`SHARED_FILE_PAGE_CACHE`**（[mmap.rs:84-85](../../api/src/imp/mm/mmap.rs#L84)）：保存 `Weak<SharedPages>`，只对**完全匹配的范围键**（device/inode/generation/offset/length/page_size）复用整段共享页，用于只读共享文件映射。

两者不能混作一套机制。

## 7. 当前局限与隐患

1. **`from_bits_truncate()` 丢弃未知位**：`prot`/`flags` 的非法位被静默清掉，除类型二选一外没有全面校验所有 mmap 参数（[mmap.rs:601-604](../../api/src/imp/mm/mmap.rs#L601)，`TODO` 注释仍保留）。
2. **固定地址先向下对齐**：`MAP_FIXED` 语义要求地址严格使用，这里却 `align_down(page_size)`（[mmap.rs:620](../../api/src/imp/mm/mmap.rs#L620)），与 Linux 的页对齐 `EINVAL` 校验不一致。
3. **`addr + length` 未用 checked 运算**：直接相加（[mmap.rs:621](../../api/src/imp/mm/mmap.rs#L621)），理论上可 wrap-around 到错误区间。
4. **写权限检查的 `contains(SHARED | SHARED_VALIDATE)` 有 bug**（[mmap.rs:690](../../api/src/imp/mm/mmap.rs#L690)）——最重要的一条：

   这里 `|` 是**方法调用参数里的按位或**，`SHARED | SHARED_VALIDATE = 0x01 | 0x03 = 0x03`。bitflags 的 `contains(0x03)` 要求这些位**全都在**：

   - 普通 `MAP_SHARED`（`0x01`）：`0x01 & 0x03 = 0x01 ≠ 0x03` → `false`，写权限检查被跳过；
   - `MAP_SHARED_VALIDATE`（`0x03`）：`0x03 & 0x03 = 0x03` → `true`，检查生效。

   也就是说，"对可写共享映射检查文件写权限"实际只对 `MAP_SHARED_VALIDATE` 生效，普通 `MAP_SHARED` 被漏掉。正确写法应为 `intersects(...)` 或 `contains(SHARED) || contains(SHARED_VALIDATE)`。

   需要区分：同一段代码里 `matches!`（[mmap.rs:712](../../api/src/imp/mm/mmap.rs#L712)）和 `match`（[mmap.rs:786-787](../../api/src/imp/mm/mmap.rs#L786)）中的 `SHARED | SHARED_VALIDATE` 是**或模式**，语义正确；只有 `.contains()` 里那处是位运算，才会漏掉普通 `MAP_SHARED`。这一点必须单独用 `MAP_SHARED` 对只读文件做写映射测试来确认，不能仅因存在检查代码就认定完整。
