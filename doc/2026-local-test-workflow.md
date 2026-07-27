# 2026 测试盘本地测试流程

## 概述

本文档说明如何从官方压缩盘生成 2026 决赛测试盘，并在本地 QEMU 中运行自动测试。

整体流程：
1. **解压官方压缩盘** → `arceos/sdcard-{rv,la}-pub.img`
2. **清理旧编译产物**
3. **运行自动测试** → QEMU 加载内核 + 测试盘，跑 LTP 等测试套件

---

## 步骤 1：解压官方压缩盘

使用 [gen_2026_test_imgs.sh](file:///Users/liubin/Desktop/T202510003996120-1441/gen_2026_test_imgs.sh) 解压。

### 前置条件

源压缩包放在项目根目录：
- `sdcard-rv-pub.img.gz`（riscv64，约 15GB）
- `sdcard-la-pub.img.gz`（loongarch64，约 15GB）

### 执行解压

```bash
# 已有 .img 则跳过，否则解压
./gen_2026_test_imgs.sh

# 强制重新解压（覆盖已存在）
FORCE=1 ./gen_2026_test_imgs.sh
```

### 产物

解压到 `arceos/` 下：

| 架构 | 镜像路径 | 大小 |
|---|---|---|
| riscv64 | `arceos/sdcard-rv-pub.img` | ~15GB |
| loongarch64 | `arceos/sdcard-la-pub.img` | ~15GB |

---

## 步骤 2：清理 + 运行自动测试

每次测试前清理一次，避免缓存影响，然后直接跑测试（用 `&&` 串联，清理失败不会继续跑测试）：

### riscv64

```bash
make -C arceos clean && make clean && \
make rv DISK_IMG=sdcard-rv-pub.img LOG=off SNAPSHOT=y | tee rv.log
```

### loongarch64

```bash
make -C arceos clean && make clean && \
make la DISK_IMG=sdcard-la-pub.img LOG=off SNAPSHOT=y | tee la.log
```

### 参数说明

| 参数 | 含义 |
|---|---|
| `DISK_IMG=sdcard-rv-pub.img` | 指定测试盘文件名（脚本会从 `arceos/` 目录查找） |
| `LOG=off` | 关闭内核日志输出（测试时减少干扰，日志只看 LTP 结果） |
| `SNAPSHOT=y` | QEMU 使用快照模式，不回写磁盘镜像（保持测试盘干净） |
| `tee rv.log` | 输出同时保存到 `rv.log`，方便事后分析 |

### 调试时调整日志级别

调试时改用 `LOG=warn` 或 `LOG=info`：

```bash
# 调试推荐
make LOG=warn rv DISK_IMG=sdcard-rv-pub.img

# 严重问题排查（日志量大，慎用）
make LOG=info rv DISK_IMG=sdcard-rv-pub.img
```

> 避免用 `LOG=debug`，日志太噪，影响分析效率。

---

## 工具链预热（prewarm）机制

2026 测试包含编译型测试（`buildstorm_testcode.sh` 调 `rustc`/`cargo`），首次编译冷启动开销很大。代码和 `init.sh` 中做了**两层预热**，把冷启动开销摊到启动阶段，让后续编译测试跑得更快。

### 第 1 层：内核侧 ELF 预缓存（[src/main.rs:304-316](../src/main.rs#L304-L316)）

内核启动时把常用 ELF 文件解析结果缓存到内存：

```rust
warn!("pre-warming {} ELF files...", CACHED_ELFS.len());
for elf in CACHED_ELFS {
    if let Err(err) = insert_elf_cache(elf) { ... }
}
```

预缓存列表（[src/main.rs:84-117](../src/main.rs#L84-L117)）：

| 架构 | 预缓存的 ELF |
|---|---|
| riscv64 | `/musl/busybox`, `/glibc/busybox`, `/musl/lib/libc.so`, `/glibc/lib/ld-linux-riscv64-lp64d.so.1`, `/glibc/lib/{libc.so.6, libm.so.6, libgcc_s.so.1}`, `/bin/bash` |
| loongarch64 | 同上，但动态链接器是 `ld-linux-loongarch-lp64d.so.1` |

**作用**：避免每次 `execve` 这些 ELF 时重新解析 ELF 头、加载 segment。

### 第 2 层：用户态脚本侧工具链预热（[src/2026-init.sh](../src/2026-init.sh)）

`2026-init.sh` 通过 `PREWARM=1` 开关控制，分四块：

#### (a) 工具链二进制搬到 tmpfs（[2026-init.sh:55-100](../src/2026-init.sh#L55-L100)）

把 `rustc`、`cargo` 从 ext4 复制到 `/tmp/bin/`（tmpfs，加速后续读取），原位置改 symlink：

```sh
for bin in rustc cargo; do
    cp "$RUSTC_BIN/$bin" "/tmp/bin/$bin"
    rm -f "$src"
    ln -sf "/tmp/bin/$bin" "$src"
done
```

并把 `/root/.cargo/bin/{rustc,cargo}` 改成直接指向 `/tmp/bin/`，**绕过 15.5MB `rustup` 多线程启动路径**。

#### (b) `.so` 库搬到 tmpfs（[2026-init.sh:103-128](../src/2026-init.sh#L103-L128)）

`rustc` 依赖的所有 `*.so`（librustc_driver 等）从 ext4 复制到 `/tmp/lib/`，原位置改 symlink。`rustlib` 目标平台目录用 symlink。

#### (c) `cc` shell wrapper（[2026-init.sh:140-170](../src/2026-init.sh#L140-L170)）

`rustc` 链接时会调 `cc`，但系统没真正的 `cc`，这里写了个 shell wrapper：
- 剥掉 `-Wl,` 前缀
- 把 `<sysroot>` 占位符展开为 `/tmp`
- 直接 `exec /tmp/bin/ld.lld`（rust-lld 的 symlink）拼接 `Scrt1.o/crti.o/crtn.o`

同时 `cp libgcc_s.so.1 libgcc_s.so`（绕开 VFS symlink bug）。

#### (d) 系统库 block cache 预热（[2026-init.sh:183-200](../src/2026-init.sh#L183-L200)）

纯读取一遍把 ext4 block cache 填满：

```sh
for lib in libc.so.6 libm.so.6 libpthread.so.0 libdl.so.2 libgcc_s.so.1 ...; do
    cat "$lib" > /dev/null
done
```

并在 `/lib/` 建 `libc.so.6`、`libm.so.6` 的 symlink 指向 `/glibc/lib/`。

### 预热流程图

```
内核启动
  └─ main() → insert_elf_cache(busybox, libc.so, ...)     ← 第1层（ELF 解析缓存）
       │
       └─ exec /musl/busybox 2026-init.sh
              │
              ├─ [prewarm] cp rustc/cargo → /tmp/bin/        ← 第2层 (a)
              ├─ [prewarm] cp *.so → /tmp/lib/                ← 第2层 (b)
              ├─ [prewarm] 创建 cc wrapper + ld.lld symlink  ← 第2层 (c)
              ├─ [prewarm] cat libc.so.6/libm.so.6 > /dev/    ← 第2层 (d)
              │
              └─ ./buildstorm_testcode.sh   ← 工具链已热，跑得快
```

### 验证预热是否生效

跑测试时观察日志（用 `LOG=warn`），应有这些行：

```
pre-warming 8 ELF files...
  caching: /musl/busybox
  caching: /glibc/lib/libc.so.6
  ...
pre-warm done in 0.45s
[prewarm] copying toolchain to tmpfs...
[prewarm]   cp rustc (15348232 bytes) -> /tmp/bin/rustc ... ok (dst=15348232 bytes)
[prewarm]   cp cargo (...) -> /tmp/bin/cargo ... ok
[prewarm]   copying *.so -> /tmp/lib/
[prewarm]     librustc_driver-*.so ok
[prewarm]   symlink rustlib/riscv64gc-unknown-linux-gnu -> /tmp/lib/rustlib/
[prewarm]   creating cc shell wrapper...
[prewarm]   warming rust-lld block cache (foreground)...
[prewarm]   rust-lld warm done
[prewarm] done
[prewarm] warming system libs block cache (foreground)...
[prewarm]   /usr/lib/riscv64-linux-gnu/libc.so.6 ok
[prewarm] system libs warm done
==== shell ready (arch=riscv64) ====
```

如果上述日志缺失或 `FAIL`，可能原因：
- `PREWARM` 环境变量未设置（检查 2026-init.sh 开头 `export PREWARM=1`）
- 工具链目录路径错误（检查 `RUSTC_DIR` 是否存在）
- 测试盘镜像损坏（重新解压 `sdcard-{rv,la}-pub.img`）

---

## 在 Docker 中执行（推荐）

本地环境不一定有 RISC-V/LoongArch 工具链，推荐在 Docker 里跑。

### 步骤 1：进入 Docker 交互式 shell

```bash
make docker
```

这会启动一个交互式 Docker 容器，挂载当前目录到 `/code`，并进入 bash shell。

### 步骤 2：在容器内执行测试

进入容器后，shell 提示符变为容器内路径，直接执行：

#### riscv64

```bash
make -C arceos clean && make clean && \
make rv DISK_IMG=sdcard-rv-pub.img LOG=off SNAPSHOT=y | tee rv.log
```

#### loongarch64

```bash
make -C arceos clean && make clean && \
make la DISK_IMG=sdcard-la-pub.img LOG=off SNAPSHOT=y | tee la.log
```

### 步骤 3：退出容器

测试完成后，`exit` 或 `Ctrl+D` 退出容器，日志已保存在宿主机的 `rv.log` / `la.log`。

### 异常处理：QEMU 卡死

如果 QEMU 卡死（无响应、无限等待），先退出 QEMU 再退出容器：

```
Ctrl+A, X        # 先按 Ctrl+A，松开后按 X，强制退出 QEMU
```

> 注意：是先按 `Ctrl+A`，**松开**，再按 `X`，不是同时按。

退出 QEMU 后会回到容器 shell，可以：
- 检查日志：`tail -100 rv.log`
- 重新跑：`make rv DISK_IMG=sdcard-rv-pub.img LOG=warn SNAPSHOT=y | tee rv.log`
- 退出容器：`exit`

---



## 相关文件

| 文件 | 说明 |
|---|---|
| [gen_2026_test_imgs.sh](../gen_2026_test_imgs.sh) | 解压 2026 官方压缩盘 |
| [Makefile](../Makefile) | 顶层 Makefile（`rv` / `la` 目标） |
| [src/2026-init.sh](../src/2026-init.sh) | 2026 测试入口脚本 |
| [src/init.sh](../src/init.sh) | 默认测试入口脚本 |
| [auto-test/analyze_logs.py](../auto-test/analyze_logs.py) | CI 日志分析脚本 |
