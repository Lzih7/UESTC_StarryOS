# 预热策略文档（2026 最新版）

## 核心策略：4MB 分界线

```
文件 < 4MB  → CACHED_ELFS 内核预热（`src/main.rs` 编译期硬编码列表）
文件 ≥ 4MB → cp 到 /tmp（`src/2.sh` 启动时执行）
```

不再创建 `/bin` symlink，不再 `cat > /dev/null` 暖 block cache。

---

## 一、CACHED_ELFS 内核预热（< 4MB）

`src/main.rs` 中的 `CACHED_ELFS` 常量列出所有 <4MB 的 ELF 文件，在 kernel 启动阶段（init 脚本 执行**之前**）依次调用 `insert_elf_cache()`：

1. 读取文件内容到内核堆
2. 解析 ELF 格式
3. 以 `Arc<ElfFile>` 存入全局 `CACHED_ELF: BTreeMap<(device, inode), Arc<ElfFile>>`

后续 `execve` → `load_user_app` 时，先计算 `cache_key = (device, inode)` 查 `CACHED_ELF`：
- **命中** → `Arc::clone()` 零解析开销
- **miss** → 从磁盘加载（`[APP_LOAD] src=disk`）

当前预热清单（RV / LA 共用，架构相关的动态链接器路径用 `ARCH_LD_SO` 区分）：

```
/musl/busybox          /glibc/busybox          /musl/lib/libc.so
ARCH_LD_SO             libc.so.6               libm.so.6
libgcc_s.so.1

# 系统命令
date  ls  wc  find  grep  nproc  du  uname  stat  cat  rm  mkdir
expr  cut  head  tail  sort  sed  tr  basename  dirname  cp  mv
xargs  touch  tee  test  mount  umount  ln  od  printf  awk
sync  which  strings  strip  ss  bash  sh

# cagent 二进制（<4MB 的）
agent_lite (ext4 原路径)
```

**注意**：预热在内核启动阶段执行，此时 `/tmp` 还不存在，init 脚本 尚未执行。预热解析的是 ext4 原文件路径。预热完成后，后续 exec 即使通过 PATH 找到 `/usr/bin/date`，key 也是 `(ext4_device, date_inode)`，命中预热条目。

---

## 二、大文件 → /tmp（≥ 4MB）

`src/2.sh` 中的 `PREWARM` 段（`PREWARM=1` 时启用，默认关闭）：

### 工具链
```
rustc, cargo, rustfmt → /tmp/bin/           （绕过 rustup 16MB 代理）
18 个 .so            → /tmp/lib/            （librustc_driver.so 300MB 等）
rustlib              → /tmp/lib/rustlib/     （symlink 到原路径）
rust-lld             → /tmp/bin/ld.lld       （symlink）
cc wrapper           → /tmp/bin/cc           （动态生成）
```

### cagent 二进制
```
strip -o /tmp/bin/agent_lite       /glibc/agent_lite
strip -o /tmp/bin/simple_llm_server /glibc/simple_llm_server
```

### 环境变量
```sh
export PATH="/tmp/bin:/musl/bin:/root/.cargo/bin:/usr/local/bin:/usr/bin:/bin:..."
export LD_LIBRARY_PATH="/tmp/lib:..."
```

`/tmp/bin` 在 PATH 首位，大文件 exec 走 `/tmp` 副本。

---

## 三、与旧版的区别

| | 旧版 | 新版 |
|---|---|---|
| 小文件预热 | `cat > /dev/null` 暖 block cache | `CACHED_ELFS` 内核解析缓存 |
| busybox symlink | 30 个 `/bin/* → /musl/busybox` | **已删除** |
| 系统命令 | cat warm 后走 `/usr/bin/` | 内核预热后走 CACHED_ELF 命中 |
| 执行时机 | init 脚本 启动后 | 内核启动阶段（prewarm） + init 脚本（/tmp） |
| 可见性 | 无日志 | `ax_println!` 每文件打 `[prewarm] cached: ...` |
| 缺失文件 | 静默失败 | ENOENT 静默跳过，其他错误打 warn |

---

## 四、扩展 CACHED_ELFS

在 `src/main.rs` 的 `CACHED_ELFS` 数组中添加路径即可。需满足：
- 文件大小 < 4MB
- 路径在镜像上存在（不存在的 ENOENT 静默跳过）
- 预热阶段能访问（不能依赖 init 脚本 创建的 symlink 或 /tmp 副本）

---

## 五、QEMU vs 真机

| | QEMU（snapshot=on） | 真机 |
|---|---|---|
| CACHED_ELFS | 每次启动执行（无持久化开销） | 每次启动执行 |
| /tmp 预热 | 写盘不穿透镜像 | `/tmp` 重启清空，自动重建 |

---

## 六、CPU pin（实验性）

通过环境变量 `STARRY_PIN_CPU=N` 可以将进程及其所有子线程钉在指定 CPU 上。

```sh
STARRY_PIN_CPU=0 ./libcbench_runner
```

- `execve` 时解析 `STARRY_PIN_CPU=N` → 存入 `ProcessData.cpu_pin`
- `clone` 时子线程继承 `cpu_pin` → `task.set_cpumask(AxCpuMask::one_shot(N))`
- 默认 `-1`：不限制
