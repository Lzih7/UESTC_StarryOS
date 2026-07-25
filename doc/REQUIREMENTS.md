# 2026 决赛测试盘需求分析 & 2026-init.sh 配置指南

> 基于 `sdcard-rv-pub.img`（官方 15GB 原始盘）+ `buildstorm_testcode.sh` + `cagent_testcode.sh` 的深度分析。

---

## 1. 测试盘布局（sdcard-rv-pub.img）

| 路径 | 类型 | 内容 |
|---|---|---|
| `/bin`, `/lib`, `/sbin` | symlink | → `/usr/bin`, `/usr/lib`, `/usr/sbin`（FHS） |
| `/bin/bash` | regular (glibc) | bash shell（测试脚本 shebang） |
| `/bin/sh` | symlink | → bash 或 dash |
| `/usr/bin/` | FHS 工具 | cat, ls, grep, mount, mkdir, rm, nproc, timeout, find, wc, awk, tee, sync, uname, ... |
| `/root/.cargo/bin/` | rustup proxies | rustup, rust-analyzer, rustfmt |
| `/root/.rustup/toolchains/nightly-2026-05-28-riscv64gc-unknown-linux-gnu/` | Rust 工具链 | rustc, cargo, rustfmt, ... (在 bin/ 下) |
| `/root/.cargo/` | CARGO_HOME | registry 缓存、git 缓存（离线编译用） |
| `/work/tgoskits/` | 源码 | arceos-helloworld 编译源 + tg-xtask |
| `/musl/` | 测试二进制 + 工具 | agent_lite, simple_llm_server, busybox, buildstorm_testcode.sh, cagent.sh, ... |
| `/musl/lib/` | musl libc | libc.so（静态 busybox 用） |
| `/glibc/` | glibc 运行时 | busybox + lib/{libc.so.6, libm.so.6, ld-linux-riscv64-lp64d.so.1} |
| `/proc/` | 内核挂载 | procfs（内核 mount_all 挂载） |
| `/dev/` | 内核挂载 | devtmpfs（内核 mount_all 挂载） |
| `/etc/` | tmpfs | 内核 mount_all 挂载为 tmpfs |

**关键：pub 盘的 `/bin/bash`、`/usr/bin/*` 工具都是 glibc 动态链接的** — 需要 ld-linux + libc.so.6 才能运行。

---

## 2. BuildStorm 测试脚本分析（buildstorm_testcode.sh）

### 2.1 脚本自设的环境
```sh
export PATH=/musl/bin:/root/.cargo/bin:/usr/local/bin:/usr/bin:/bin:/sbin:/usr/sbin:/musl:/root/.rustup/toolchains/nightly-2026-05-28-riscv64gc-unknown-linux-gnu/bin
export HOME=/root RUSTUP_HOME=/root/.rustup CARGO_HOME=/root/.cargo
export RUSTUP_TOOLCHAIN=nightly-2026-05-28
export CARGO_NET_OFFLINE=true
```

### 2.2 脚本依赖的工具/文件

| 工具/文件 | 用途 | 盘上位置 | 链接方式 |
|---|---|---|---|
| `mount` | 挂载 /proc /sys /dev | `/usr/bin/mount` | glibc 动态 |
| `uname` | 检测架构 | `/usr/bin/uname` | glibc 动态 |
| `rustc` | 工具链版本检查 | `/root/.rustup/.../bin/rustc`（rustup 代理） | glibc 动态 |
| `cargo` | 编译管理 | `/root/.rustup/.../bin/cargo`（rustup 代理） | glibc 动态 |
| `timeout` | 超时控制 | `/usr/bin/timeout` | glibc 动态 |
| `cut` | 解析 /proc/uptime | `/usr/bin/cut` | glibc 动态 |
| `awk` | 计算耗时 | `/usr/bin/awk` (symlink) | glibc 动态 |
| `find` | 查找编译产物 | `/usr/bin/find` | glibc 动态 |
| `wc` | 统计产物大小 | `/usr/bin/wc` | glibc 动态 |
| `tee` | 日志分流 | `/usr/bin/tee` | glibc 动态 |
| `tail` | 输出末尾 | `/usr/bin/tail` | glibc 动态 |
| `sync` | 落盘 | `/usr/bin/sync` | glibc 动态 |
| `nproc` | CPU 核数 | `/usr/bin/nproc` | glibc 动态 |
| `rm`, `mkdir`, `cd` | 基本操作 | `/usr/bin/` 或 shell 内建 | glibc 或内建 |
| `/proc/uptime` | 编译计时 | 内核 procfs | 内核 |
| `/proc/self/exe` | cargo 自定位 | 内核 procfs | 内核（已修复） |
| `/proc` | procfs | 内核挂载 | 内核 |
| `/work/tgoskits/` | 编译源码 | ext4 盘 | ext4 |

### 2.3 关键内核需求

| 需求 | 状态 | 说明 |
|---|---|---|
| glibc 动态链接（ld-linux + libc） | ⚠️ | `/lib/ld-linux-riscv64-lp64d.so.1` 是 symlink，内核需能解析。目前有 0x91c segfault（早期 glibc 启动） |
| `/proc/self/exe` readlink | ✅ 已修复 | proc.rs 读取 process data（而非 thread data） |
| `/proc/uptime` | ❓ | 存在但准确性需验证 |
| `nproc` 返回正确值 | ⚠️ | 需 `/proc/cpuinfo` 或 `sysconf(_SC_NPROCESSORS)` |
| `clone` + 线程支持 | ⚠️ | cargo/rustc 多线程编译，TLS 参数顺序需确认 |

---

## 3. CAgent 测试脚本分析（cagent_testcode.sh）

### 3.1 脚本依赖的工具/文件

| 工具/文件 | 用途 | 盘上位置 |
|---|---|---|
| `#!/bin/bash` | 脚本解释器 | `/bin/bash`（glibc） |
| `./busybox echo` | 输出 | `/musl/busybox`（musl 静态） |
| `./simple_llm_server` | LLM 后端 | `/musl/simple_llm_server` |
| `./agent_lite` | AI agent | `/musl/agent_lite` |
| `date +%s%3N` | 毫秒时间戳 | `/usr/bin/date`（glibc） |
| `timeout`, `sleep`, `grep` | 测试辅助 | `/usr/bin/`（glibc） |
| `test`, `ls`, `wc`, `rm`, `mkdir`, `kill` | 文件/进程操作 | `/usr/bin/` 或 shell 内建 |
| `/proc/net/tcp` | network 测试（统计 TCP 连接） | 内核 procfs（**未实现**） |
| `/proc/cpuinfo` | cpu 测试 | 内核 procfs（**未实现**） |
| `/proc/version` 或 `uname` | kernel 测试 | 内核 procfs/syscall |

### 3.2 CAgent 测试的运行方式
- 脚本运行在 `/musl/` 目录下（`cd /musl; ./cagent_testcode.sh`）
- 用 `&` + `wait` 并行跑 10 个测试（需要 shell job control / fork）
- agent_lite 调用 simple_llm_server（localhost:8080）做 AI 推理

---

## 4. 内核能力需求清单（两题合并）

### P0 — 必须修复（不修则测试无法启动）

| # | 需求 | 当前状态 | 影响 |
|---|---|---|---|
| 1 | **glibc 动态链接执行**（bash/mount/rustc/cargo/date/...） | ⚠️ 0x91c segfault | 两题所有工具都是 glibc；不修则什么都跑不了 |
| 2 | **`/proc/self/exe`** readlink | ✅ 已修复 | cargo/rustc 自定位 |
| 3 | **`/proc` 挂载**（procfs） | ✅ 内核 mount_all | 测试脚本依赖 /proc/uptime, /proc/self/exe |
| 4 | **`fork`/`exec`** 基本可用 | ✅ 单核可用 | CAgent 并行测试 + cargo 子进程 |

### P1 — 计分需要

| # | 需求 | 当前状态 | 影响 |
|---|---|---|---|
| 5 | **`/proc/uptime`**（准确） | ❓ | BuildStorm 加速分计时 + 防作弊 |
| 6 | **`nproc`/`sysconf(_SC_NPROCESSORS)`** = 8 | ❓ | BuildStorm `cores` 字段 |
| 7 | **SMP `smp=8`** 启动 | ✅ 已修复（boot race） | BuildStorm 硬性要求 -smp 8 |
| 8 | **多线程** `clone(CLONE_THREAD|SETTLS)` | ⚠️ TLS 参数顺序待确认 | cargo/rustc 多线程编译 |
| 9 | **`/proc/net/tcp`** | ❌ 未实现 | CAgent network 测试 |
| 10 | **`/proc/cpuinfo`** | ❌ 未实现 | CAgent cpu 测试 |
| 11 | **`/proc/version`** / `uname` | ❓ | CAgent kernel 测试 |

### P2 — 性能优化（BuildStorm 加速分）

| # | 需求 | 说明 |
|---|---|---|
| 12 | fs 性能（ext4 大量小文件读写） | 数百 crate 编译 |
| 13 | fork/exec 性能 | cargo 大量子进程 |
| 14 | mmap 性能 | rustc 大量 mmap |
| 15 | SMP 调度效率 | IPI 实现（目前无） |

---

## 5. 2026-init.sh 配置建议

### 5.1 核心原则

**pub 盘自带完整的 FHS 用户态**（/bin, /usr/bin, /root/.cargo 等），2026-init.sh **不需要**：
- ❌ 安装 busybox applet（/bin 已有 glibc 工具）
- ❌ 创建 /lib 符号链接（/lib → /usr/lib 已存在）
- ❌ 创建 /etc/passwd（pub 盘已有）

2026-init.sh **只需要**：
- ✅ 设置 PATH（让 shell 能找到工具）
- ✅ 设置 DNS（/etc/resolv.conf）
- ✅ 设置 /etc/hosts
- ✅ 确保目录存在（/tmp, /var/tmp, /root）
- ✅ 进入交互 shell

### 5.2 推荐的 2026-init.sh

```sh
#!/bin/sh
# 2026-init.sh — pub 盘（FHS Debian/glibc）的交互 shell init
# pub 盘自带 /bin/bash, /usr/bin/*, /root/.cargo, /root/.rustup, /work/tgoskits 等。
# 本脚本只需补 DNS/hosts + PATH，然后进 shell。

# --- 终端/环境 ---
export TERM="${TERM:-xterm-256color}"
export HOME=/root
export PATH=/root/.cargo/bin:/root/.rustup/toolchains/nightly-2026-05-28-riscv64gc-unknown-linux-gnu/bin:/usr/local/bin:/usr/bin:/bin:/sbin:/usr/sbin:/musl

# --- DNS & hosts（pub 盘的 /etc 是 tmpfs，需要重建）---
echo 'nameserver 10.0.2.3' > /etc/resolv.conf
echo '127.0.0.1 localhost' > /etc/hosts

# --- 确保目录存在 ---
mkdir -p /tmp /var/tmp /root /work 2>/dev/null

# --- Rust 工具链环境（供手动跑 cargo 用） ---
export RUSTUP_HOME=/root/.rustup
export CARGO_HOME=/root/.cargo
export RUSTUP_TOOLCHAIN=nightly-2026-05-28
export CARGO_NET_OFFLINE=true

echo "==== shell ready (ARCH=${ARCH:-?}) ===="
echo "  BuildStorm: cd /musl && ./buildstorm_testcode.sh"
echo "  CAgent:     cd /musl && ./cagent_testcode.sh"

# --- 交互 shell 循环 ---
while true; do
    /musl/busybox sh -i
    echo "#### shell exited, restarting ####"
    /musl/busybox sleep 1
done
```

### 5.3 为什么用 `/musl/busybox sh` 而不是 `/bin/bash`

| | /musl/busybox sh | /bin/bash |
|---|---|---|
| 链接方式 | musl 静态 | glibc 动态 |
| 当前能否运行 | ✅ | ⚠️ 取决于 glibc 动态链接修复 |
| PATH 设置后手动切 bash | 可以 `exec /bin/bash` | — |

init 脚本必须用 musl busybox（保证能启动）。一旦 glibc 修复后，用户可在 shell 里 `exec /bin/bash` 切换。

### 5.4 测试脚本的 PATH（脚本自带，不需要 init 设置）

**buildstorm_testcode.sh** 自设 PATH：
```
/musl/bin:/root/.cargo/bin:/usr/local/bin:/usr/bin:/bin:/sbin:/usr/sbin:/musl:/root/.rustup/toolchains/.../bin
```

**cagent_testcode.sh** 使用 `#!/bin/bash`，PATH 继承自 init 脚本。

所以 2026-init.sh 的 PATH 只需覆盖手动使用场景（用户在 shell 里跑命令）。测试脚本自己处理 PATH。

---

## 6. 端到端验证清单

```sh
# 1. 启动（pub 盘 + SMP=8）
make clean && make rv BOOT_MODE=shell INIT_SH=2026-init.sh DISK_IMG=sdcard-rv-pub.img SMP=8 MEM=8G LOG=warn

# 2. 进入 shell 后，手动验证工具：
which bash          # /bin/bash
which rustc         # /root/.cargo/bin/rustc (rustup proxy)
which cargo         # /root/.cargo/bin/cargo
rustc --version     # rustc 1.98.0-nightly
nproc              # 8
cat /proc/uptime   # 数字
cat /proc/self/exe # 应返回 rustc/cargo 的路径

# 3. 跑 BuildStorm:
cd /musl && ./buildstorm_testcode.sh

# 4. 跑 CAgent:
cd /musl && ./cagent_testcode.sh
```

---

## 7. 已知阻塞项 & 优先级

| 优先级 | 阻塞项 | 影响 | 修复方向 |
|---|---|---|---|
| **P0** | glibc 动态执行（0x91c segfault） | bash/mount/rustc/cargo/date 全跑不了 | 修复 ELF 加载器 ld-linux 解析 + auxv/TLS |
| **P0** | clone SETTLS 参数顺序 | cargo/rustc 多线程 crash | 确认 riscv64 clone ABI（a3=tls vs a3=ctid） |
| **P1** | /proc/cpuinfo | CAgent cpu 测试 | 在 procfs 添加 cpuinfo 节点 |
| **P1** | /proc/version | CAgent kernel 测试 | 在 procfs 添加 version 节点 |
| **P1** | /proc/net/tcp | CAgent network 测试 | 在 procfs 添加 net/tcp 节点 |
| **P1** | /proc/uptime 准确性 | BuildStorm 计时 | 确保返回真实 wall time |
| **P1** | nproc = 8 | BuildStorm cores 字段 | sysconf 或 /proc/cpuinfo |
| **P2** | IPI（跨核唤醒） | BuildStorm 加速分 | 实现 ACLINT MSWI |
| **P2** | fs/mm/fork 性能 | BuildStorm 加速分 | profile + 优化 |
