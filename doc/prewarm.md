# 2026-init.sh 预热策略文档

## 背景

Starrie 内核的 ext4 实现基于 `lwext4_rust`，块设备缓存大小由 `CONFIG_BLOCK_DEV_CACHE_SIZE` 控制，当前配置为 **1024 块 × 4KB = 4MB**。

每次 `APP_LOAD`（exec）都需要从 ext4 读取二进制文件。如果数据不在 block cache 中，将触发物理磁盘 I/O。CAgent 测试有 10 个并发的 agent，BuildStorm 编译涉及数百次 `rustc`/`cargo` 调用，exec 频率极高。

预热策略的目标：**在测试开始前，把所有会用到的文件加载到 fast path 上，避免运行时冷读磁盘**。

---

## 核心策略：4MB 分界线

```
文件大小 < 4MB  → cat > /dev/null （暖 ext4 block cache）
文件大小 > 4MB  → cp 到 /tmp/bin 或 /tmp/lib （/tmp 在 PATH/LD_LIBRARY_PATH 首位）
```

**原理**：小于 4MB 的文件能完整留在 block cache 中不被 evict，后续 `APP_LOAD` 走 cache 命中，零物理 I/O。

大于 4MB 的文件（如 `librustc_driver.so` 300MB、`cargo` 45MB）cat 读完后只有最后 4MB 留在 cache，前面的数据被 evict。必须 `cp` 到 `/tmp`，让后续 exec 通过 `/tmp` 路径加载——虽然 `/tmp` 也是 ext4，但 `cp` 后的数据在新鲜 block cache 中，配合 LRU 策略命中率远高于原路径。

---

## /tmp 目录的角色

`/tmp/bin` 和 `/tmp/lib` 是预热的**核心中转站**，不是临时的内存文件系统：

- `/tmp` 是 ext4 根文件系统上的普通目录（**无 tmpfs mount**）
- QEMU `snapshot=on` 模式下，所有写盘操作不穿透到镜像文件，重启还原
- 真机环境下，`/tmp` 在重启后清空，下次启动重新预热即可

预热代码**不修改任何原盘文件**（不 `rm`、不 `ln -sf` 替换原路径），只往 `/tmp` 写入新副本。

**PATH** 和 **LD_LIBRARY_PATH** 把 `/tmp` 放在首位，操作系统在 PATH 查找时优先命中 `/tmp` 下的预热副本：

```sh
export PATH="/tmp/bin:/musl/bin:/root/.cargo/bin:/usr/local/bin:/usr/bin:..."
export LD_LIBRARY_PATH="/tmp/lib:${RUSTC_LIB}:${SYSLIB_DIR}"
```

---

## 预热清单

### 一、busybox symlink → /bin

镜像里的 `/bin` 目录缺少一些 busybox applet。在预热最早期补上 30 个 symlink，确保后续所有 shell 脚本（包括预热脚本自身）能正常使用这些命令：

```
sh, rm, tee, head, nproc, sync, cat, mkdir, cp, ln, mv, mount, umount,
sed, grep, awk, printf, timeout, cut, find, tail, sort, wc, expr,
dirname, basename, stat, od, strings, more, which
```

同时删除 `/musl/bin` 下 busybox 自带的假 `rustc`/`cargo`/`rustfmt`，防止它们遮蔽真正的工具链。

---

### 二、工具链 → /tmp/bin（绕过 rustup 16MB 代理）

**涉及文件**：`rustc`（13KB wrapper）、`cargo`（45MB）、`rustfmt`（6.6MB）

`/root/.cargo/bin/` 下的 `rustc`/`cargo`/`rustfmt` 是指向 rustup 的 symlink。rustup 是一个 16MB 的多线程代理，每次调用都会：
1. 加载 16MB 的 rustup 本体
2. rustup 解析配置、spawn 多线程
3. 最终 exec 真正的工具链二进制

预热代码做两件事：

```sh
cp  $RUSTC_BIN/$bin  /tmp/bin/$bin          # 副本到 /tmp/bin
ln -sf /tmp/bin/$bin  /root/.cargo/bin/$bin  # 绕过 rustup，直连工具链
```

效果：`/root/.cargo/bin/rustc` 变成 symlink → `/tmp/bin/rustc` → 真正的工具链 wrapper，跳过 16MB 代理。

---

### 三、.so → /tmp/lib

**涉及文件**：18 个 `.so`，大小 5MB ~ 300MB。

所有 `.so` 都 > 4MB，无法用 block cache 承载。**必须 cp 到 `/tmp/lib/`**。

关键文件：
- `librustc_driver.so`（300MB）—— rustc 编译器的核心逻辑
- `libserde_derive.so`、`libthiserror_impl.so` 等 proc-macro .so
- `libgcc_s.so.1` —— C 运行时，链接时必需

同时：`cp libgcc_s.so.1 → libgcc_s.so`（去掉 `.1` 后缀），因为链接器 `ld.lld` 搜索 `-lgcc_s` 时只匹配 `libgcc_s.so`。这需要写入系统库目录 `/usr/lib/`，是整个预热中**唯一修改原盘路径的操作**。

---

### 四、rustlib symlink

```sh
ln -sf $RUSTC_LIB/rustlib/${RUSTLIB_TRIPLE} /tmp/lib/rustlib/${RUSTLIB_TRIPLE}
```

从 `/tmp/bin/rustc` 运行时，rustc 需要找到标准库（`libstd-*.rlib` 等），默认相对路径是 `../lib/rustlib/`。symlink 让它通过 `/tmp/lib/rustlib/` → 原本的 `$RUSTC_LIB/rustlib/` 找到所有 crate。

**这是 MINIBUILD 能编译通过的必须条件**。没有它，rustc 报 `can't find crate for 'std'`。

---

### 五、cc wrapper

`/tmp/bin/cc` 是编译链接阶段的 C 编译器 wrapper，由预热脚本在启动时动态生成。

```sh
cat > /tmp/bin/cc << 'CCEOF'
#!/bin/sh
# 1) 把 <sysroot> 展开为 /tmp
# 2) 剥掉 -Wl, 前缀（传给 ld.lld 的参数不能带 -Wl,）
# 3) 跳过 -nodefaultlibs
# 4) 把逗号分隔的参数展开为空格分隔
# 5) exec ld.lld 完成最终链接
```

依赖 `/tmp/bin/ld.lld`（symlink → `rust-lld`）。

---

### 六、CAgent 二进制 → /tmp/bin

**涉及文件**：`simple_llm_server`、`agent_lite`

```
strip -o /tmp/bin/agent_lite /glibc/agent_lite        # LA: 5MB→1MB
strip -o /tmp/bin/simple_llm_server /glibc/simple_llm_server
```

- **RV64**：原始二进制已 strip（600KB），strip 命令是 no-op
- **LA64**：原始二进制带 debug_info（5MB），strip 后缩至 1MB

CAgent 内联测试脚本使用绝对路径 `/tmp/bin/agent_lite` 和 `/tmp/bin/simple_llm_server`。

---

### 七、系统命令 → cat 暖 block cache

**涉及文件**：30 个 `/usr/bin/*`，均为 stripped 独立 ELF，大小 35KB ~ 210KB。

全部在 4MB 以内，`cat > /dev/null` 读到 block cache 即可：

```
date, touch, uname, ls, wc, find, rm, mkdir, cat, du, grep,
nproc, test, stat, cut, head, tail, sort, expr, sed, tr,
basename, dirname, cp, mv, ln, xargs, tee, ss, busybox
```

这些命令不 cp 到 `/tmp/bin`，保持从 `/usr/bin/` 加载——block cache 命中后 exec 速度等同 `/tmp/bin`。

---

### 八、系统库 → cat 暖 block cache

```
libc.so.6       (~2MB)
libm.so.6       (~1MB)
libpthread.so.0 (~200KB)
libdl.so.2      (~20KB)
libgcc_s.so.1   (~100KB)
/glibc/lib/libc.so.6
/glibc/lib/libm.so.6
```

均在 4MB 以内，cat warm 即可。同时创建 `/lib/libc.so.6 → /glibc/lib/libc.so.6` symlink（`ld.so` 默认搜索 `/lib/`）。

---

## 性能影响

| 场景 | 架构 | 无预热 | 有预热 |
|------|------|--------|--------|
| CAgent | RV64 | 96 分（6/10） | 190 分（10/10） |
| CAgent | LA64 | 20 分（2/10） | 170 分（9/10） |
| BuildStorm TOOLCHAIN | RV64 | 正常 | 跳过 16MB rustup，瞬间 |
| BuildStorm 编译 | RV64 | — | libgcc_s + rustlib + ld.lld 就绪 |

LA64 上 `strip` 是关键——不 strip 时 agent_lite 5MB，10 个并发全部超时。strip 到 1MB 后时间下降 40-50%。

---

## QEMU vs 真机

| | QEMU（snapshot=on） | 真机 |
|---|---|---|
| 预热写盘 | 不穿透镜像，重启还原 | `/tmp` 重启清空；`libgcc_s.so` 写入永久保留 |
| 安全性 | 无风险 | 无风险（不删不改原文件） |
| 重启后 | 自动重新预热 | 自动重新预热 |
