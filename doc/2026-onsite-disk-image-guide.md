# 2026 决赛磁盘镜像指引

## 镜像文件命名

| 架构 | 源压缩包 | 解压后 | 大小（约） |
|------|----------|-----------------|-----------|
| RISC-V 64 | `sdcard-2026-rv.img.gz` 或 `sdcard-2026-rv.img.xz` | `sdcard-2026-rv.img` | 2.9 GB |
| LoongArch 64 | `sdcard-2026-la.img.gz` 或 `sdcard-2026-la.img.xz` | `sdcard-2026-la.img` | 2.7 GB |

支持两种压缩格式：
- **`.xz`** — 基础镜像（GitHub Release 分发，体积较小）
- **`.gz`** — 公开镜像（百度网盘分发，含 `-pub` 后缀）

---

## 快速开始

### 1. 准备镜像

```bash
# 把 xz 或 gz 压缩包放到项目根目录，然后：
./gen_2026_onsite_img.sh

# 强制重新解压（已有 .img 也覆盖）：
FORCE=1 ./gen_2026_onsite_img.sh
```

脚本自动查找 `sdcard-rv*.img.xz` / `sdcard-rv*.img.gz` / `sdcard-la*.img.xz` / `sdcard-la*.img.gz`，解压到 `./sdcard-rv.img` 和 `./sdcard-la.img`。

### 2. 编译并运行

```bash
# RISC-V
make rv

# LoongArch
make la

# 指定镜像路径（非默认位置时）
make rv DISK_IMG=/path/to/sdcard-rv.img
```

QEMU 使用 `snapshot=on` 模式，**写操作不穿透到镜像文件**，重启还原。调试时可直接在 QEMU shell 里任意操作，不会损坏镜像。

---

## 镜像内容

镜像是一个 ext4 根文件系统，包含：

### Debian 用户态
```
/usr/bin/       — GNU coreutils（date, ls, wc, find, ...），均为独立 ELF
/usr/lib/       — glibc 系统库
/bin/           — busybox symlinks
/musl/          — musl busybox（用作 init shell）
```

### Rust 工具链
```
/root/.rustup/toolchains/nightly-2026-05-28-{riscv64gc,loongarch64}-unknown-linux-gnu/
    bin/rustc      — rustc wrapper（13KB RV / 5MB LA）
    bin/cargo      — cargo（45MB RV / 41MB LA）
    bin/rustfmt    — rustfmt（6.6MB）
    lib/*.so       — proc-macro .so（5-300MB）
    lib/rustlib/   — 标准库 .rlib
```

### 比赛用文件
```
/glibc/
    busybox                  — glibc busybox
    simple_llm_server        — CAgent LLM 服务器
    agent_lite               — CAgent 测试代理
    cagent_testcode.sh       — CAgent 测试脚本
    buildstorm_testcode.sh   — BuildStorm 测试脚本
/work/tgoskits/              — BuildStorm 编译任务源码
```

---

## 预热机制

`src/2.sh` 在启动时自动预热，策略见 [`doc/prewarm.md`](prewarm.md)。

核心思路：
- **> 4MB 的文件**（.so、cargo）cp 到 `/tmp`，PATH/LD_LIBRARY_PATH 指向 `/tmp` 首位
- **< 4MB 的文件**（系统命令、系统库）cat 暖 ext4 block cache（cache 大小 1024 块 × 4KB = 4MB）

QEMU `snapshot=on` 保证预热写盘不穿透镜像。真机 `/tmp` 重启清空，下次启动自动重新预热。

---

## 镜像构建（自定义场景）

如果需要修改镜像内容（添加二进制、更新测试脚本等），在 QEMU 中挂载并修改后导出：

```bash
# 1. 以 snapshot=off 启动（允许写穿透）
# 2. 在 QEMU shell 中修改文件
# 3. 退出 QEMU，镜像已被修改
```

或参考 `scripts/` 下的打包工具。日常调试建议使用默认 `snapshot=on`，完全安全。

---

## FAQ

**Q: 解压后磁盘空间不够？**
镜像解压后 ~3GB。确保有至少 10GB 空闲空间（需额外空间用于 QEMU snapshot 临时文件 + cargo 编译产物）。

**Q: 可以用自己的镜像吗？**
可以。`make rv DISK_IMG=/path/to/my.img`。镜像需为 ext4 格式，包含上述目录结构。

**Q: LA 镜像和 RV 镜像有什么区别？**
工具链二进制大小不同（LA 的 agent_lite/simple_llm_server 带 debug_info，prewarm 脚本会自动 strip）。其余内容一致。
