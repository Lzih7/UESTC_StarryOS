#!/bin/sh
# 2.sh
# 只保留当前用于内核侧 cargo build 验证的最小环境。
# 目前只支持 riscv64 / loongarch64，两者共用同一套准备流程。

/musl/busybox mkdir -p /musl/bin /lib
/musl/busybox --install /musl/bin
/musl/busybox rm -f /musl/bin/rustc /musl/bin/cargo /musl/bin/rustfmt /musl/bin/date 2>/dev/null

# 只支持比赛当前会用到的两种架构；不再保留“未知架构走默认值”。
if [ -z "$ARCH" ]; then
    ARCH=$(uname -m 2>/dev/null || echo "")
fi

case "$ARCH" in
    riscv64)
        TOOLCHAIN_TRIPLE="riscv64gc-unknown-linux-gnu"
        GCC_TRIPLE="riscv64-linux-gnu"
        SYSLIB_DIR="/usr/lib/riscv64-linux-gnu"
        RUSTLIB_TRIPLE="riscv64gc-unknown-linux-gnu"
        LD_SO_NAME="ld-linux-riscv64-lp64d.so.1"
        CARGO_BUILD_JOBS=8
        ;;
    loongarch64)
        TOOLCHAIN_TRIPLE="loongarch64-unknown-linux-gnu"
        GCC_TRIPLE="loongarch64-linux-gnu"
        SYSLIB_DIR="/usr/lib/loongarch64-linux-gnu"
        RUSTLIB_TRIPLE="loongarch64-unknown-linux-gnu"
        LD_SO_NAME="ld-linux-loongarch-lp64d.so.1"
        # LA 12 核下 Cargo 同时运行多个 rustc 会概率触发内存损坏，表现为
        # rustc ADE/PF 或内部索引异常。现场连续验证 jobs=1 稳定通过；
        # 仅限制 Cargo 的并行编译单元，不关闭单个 rustc 自身的工作线程。
        export CARGO_BUILD_JOBS=1
        ;;
    *)
        echo "FATAL: unsupported ARCH '$ARCH' (only riscv64/loongarch64)"
        exit 1
        ;;
esac

# 某些 build script / 链接步骤会通过 native cc 间接依赖 libgcc_s.so。
# 这里优先定位当前目标架构 gcc 自带的运行库目录；如果镜像布局不标准，
# 再退回到该架构的系统库目录，保证运行时能从 LD_LIBRARY_PATH 找到它。
GCC_LIB_DIR=""
for d in /usr/lib/gcc/${GCC_TRIPLE}/*; do
    if [ -f "$d/libgcc_s.so" ]; then
        GCC_LIB_DIR="$d"
        break
    fi
done
[ -n "$GCC_LIB_DIR" ] || GCC_LIB_DIR="$SYSLIB_DIR"

# 让 guest 内后续产出的 glibc 程序都能稳定找到对应架构的动态加载器。
# 这里优先使用系统库目录里的 ld.so，保证它和 libc.so.6 来自同一套 glibc。
for _src in "${SYSLIB_DIR}/${LD_SO_NAME}" "/glibc/lib/${LD_SO_NAME}"; do
    if [ -f "$_src" ]; then
        ln -sf "$_src" "/lib/${LD_SO_NAME}" 2>/dev/null
        break
    fi
done

# Rust toolchain 路径固定指向镜像内的 nightly。
RUSTC_DIR="/root/.rustup/toolchains/nightly-2026-05-28-${TOOLCHAIN_TRIPLE}"
RUSTC_BIN="$RUSTC_DIR/bin"
RUSTC_LIB="$RUSTC_DIR/lib"
RUST_LLD="${RUSTC_LIB}/rustlib/${RUSTLIB_TRIPLE}/bin/rust-lld"

# 只暴露 rust-lld 二进制路径，不再手工拼 linker 参数。
ln -sf "$RUST_LLD" /musl/bin/ld.lld 2>/dev/null

# rustup proxy 会先创建辅助线程再 exec 真实工具；当前内核尚未完整支持
# 多线程 execve 的 de-thread 语义。把官方 PATH 优先访问的三个入口统一
# 指向当前架构真实工具，既保留官方命令路径，也避免随机卡死/提前 wait。
/musl/busybox mkdir -p /root/.cargo/bin 2>/dev/null
ln -sf "${RUSTC_BIN}/cargo" /root/.cargo/bin/cargo 2>/dev/null
ln -sf "${RUSTC_BIN}/rustc" /root/.cargo/bin/rustc 2>/dev/null
ln -sf "${RUSTC_BIN}/rustfmt" /root/.cargo/bin/rustfmt 2>/dev/null

NATIVE_CC=""
for _cc in "/usr/bin/cc" "/usr/bin/${GCC_TRIPLE}-gcc" "/usr/bin/gcc"; do
    if [ -x "$_cc" ]; then
        NATIVE_CC="$_cc"
        break
    fi
done
[ -n "$NATIVE_CC" ] || {
    echo "FATAL: no native cc driver found in guest image"
    exit 1
}
# Cargo / cc 都走镜像自带的原生 driver，避免自定义 wrapper 改坏 link line。
ln -sf "$NATIVE_CC" /musl/bin/cc 2>/dev/null
# 官方 BuildStorm 会把 PATH 重置为 /root/.cargo/bin:/usr/local/bin:...，
# 不包含 /musl/bin；同时镜像内 /usr/bin/cc 的 alternatives 链可能不可用。
# 暴露同一个架构专用 driver，保持 CC 未设置也能让 rustc 完成链接。
ln -sf "$NATIVE_CC" /root/.cargo/bin/cc 2>/dev/null

# 运行环境尽量保持简单：
# - PATH 里显式放入 rustup toolchain 和原生工具
# - CARGO_NET_OFFLINE=true，避免 guest 内网络因素干扰复现
# - LD_LIBRARY_PATH 先放 toolchain/lib，再放目标架构系统库
export PATH="/musl/bin:${RUSTC_BIN}:/usr/local/bin:/usr/bin:/bin:/sbin:/usr/sbin"
export HOME=/root RUSTUP_HOME=/root/.rustup CARGO_HOME=/root/.cargo
export RUSTUP_TOOLCHAIN=nightly-2026-05-28
export CARGO_NET_OFFLINE=true
export LD_LIBRARY_PATH="${RUSTC_LIB}:${SYSLIB_DIR}:${GCC_LIB_DIR}"
# export CC="$NATIVE_CC"

export CARGO_BUILD_JOBS
# export CARGO_PROFILE_DEV_DEBUG=0
# export CARGO_PROFILE_DEV_SPLIT_DEBUGINFO=off
# export CARGO_PROFILE_DEV_CODEGEN_UNITS=32
# export CARGO_PROFILE_DEV_DEBUG_ASSERTIONS=false
# export CARGO_INCREMENTAL=0
export TERM=dumb
export CARGO_TERM_COLOR=never

# BuildStorm 脚本里有几条固定 export，会覆盖 init shell 已经准备好的全局环境。
# 这里直接把冲突行删掉，让脚本自然继承外面的 PATH / cargo / rustup / profile 设置。

# BUILDSTORM_SCRIPT="/glibc/buildstorm_testcode.sh"
# if [ -f "$BUILDSTORM_SCRIPT" ]; then
#     /musl/bin/sed -i \
#         -e '/^export PATH=\/root\/\.cargo\/bin:\/usr\/local\/bin:\/usr\/bin:\/bin:\/sbin:\/usr\/sbin$/d' \
#         -e '/^export HOME=\/root RUSTUP_HOME=\/root\/\.rustup CARGO_HOME=\/root\/\.cargo$/d' \
#         -e '/^export RUSTUP_TOOLCHAIN=nightly-2026-05-28$/d' \
#         -e '/^export CARGO_NET_OFFLINE=true$/d' \
#         "$BUILDSTORM_SCRIPT"
#     echo "==== stripped buildstorm env overrides ===="
# fi

echo 'nameserver 10.0.2.3' > /etc/resolv.conf
echo '127.0.0.1 localhost' > /etc/hosts

echo "==== shell ready (arch=$ARCH cc=$NATIVE_CC) ===="

# 自动测试只保留当前最关键的一条：tg-xtask。
# 这条路径能同时覆盖 build script、proc-macro、链接和较高并发压力。
echo "==== AUTO_TEST ===="
cargo --version
rustc --version

# echo "==== AUTO_TEST: tg-xtask ===="
# cd /work/tgoskits
# AUTO_TEST_RC=0
# cargo build -p tg-xtask 2>&1 || AUTO_TEST_RC=$?
# echo "==== AUTO_TEST: exit=${AUTO_TEST_RC} ===="
# echo "==== AUTO_TEST done ===="


cd /glibc
bash cagent_testcode.sh

# 官方 BuildStorm 脚本会 `rm -rf target/$AXTGT`（std 目标产物必须全量重编），
# 预置产物本来就会被丢弃 —— 把该子目录挂到 tmpfs 不损失任何预置内容，
# 同时消除 8 个 rustc 并发写 .o/.rlib 时的 ext4 锁竞争与磁盘 I/O。
# 注意只挂 $AXTGT 子目录：debug/（tg-xtask 增量）与 release/（host build-script
# 预置二进制）必须留在 ext4 上，官方预置指纹才能被复用。
# 失败则回退 ext4，不阻断后续流程。
if [ -d /work/tgoskits/target ]; then
    case "$ARCH" in
        riscv64)     AXTGT="riscv64gc-unknown-linux-musl" ;;
        loongarch64) AXTGT="loongarch64-unknown-linux-musl" ;;
        *)           AXTGT="" ;;
    esac
    if [ -n "$AXTGT" ]; then
        /musl/busybox mkdir -p "/work/tgoskits/target/$AXTGT" 2>/dev/null
        if /musl/busybox mount -t tmpfs tmpfs "/work/tgoskits/target/$AXTGT" 2>/dev/null; then
            echo "==== target/$AXTGT -> tmpfs (RAM) ===="
        else
            echo "==== WARN: tmpfs mount failed, target/$AXTGT stays on ext4 ===="
        fi
    fi
fi

# RV/LA 的 BuildStorm 定向诊断仅在测试运行期间开启；官方测试脚本保持不变。
# 若 2.sh 在 wait 期间被中断，trap 也会把运行时日志级别恢复为 error。
# 注：riscv64 已过功能验证，构建期降到 kern.err 省掉 [EXEC]/[THREAD_*] 的 UART
# 输出开销；loongarch64 仍在调试损坏问题，保留 warn 级诊断。
case "$ARCH" in
    riscv64)
        dmesg -n 4 >/dev/null 2>&1 || true
        trap 'dmesg -n 3 >/dev/null 2>&1 || true' EXIT HUP INT TERM
        ;;
    loongarch64)
        dmesg -n 4 >/dev/null 2>&1 || true
        trap 'dmesg -n 3 >/dev/null 2>&1 || true' EXIT HUP INT TERM
        ;;
esac
./buildstorm_testcode.sh &
BUILDSTORM_PID=$!
echo "==== buildstorm started pid=${BUILDSTORM_PID} ===="

BUILDSTORM_RC=0
wait "$BUILDSTORM_PID" || BUILDSTORM_RC=$?
case "$ARCH" in
    riscv64)
        dmesg -n 3 >/dev/null 2>&1 || true
        trap - EXIT HUP INT TERM
        ;;
    loongarch64)
        dmesg -n 3 >/dev/null 2>&1 || true
        trap - EXIT HUP INT TERM
        ;;
esac
echo "==== buildstorm finished pid=${BUILDSTORM_PID} rc=${BUILDSTORM_RC} ===="
echo "==== done, powering off ===="
/musl/busybox sync 2>/dev/null
/musl/busybox poweroff -f 2>/dev/null

# poweroff 不可用时保留交互 shell，避免 init 脚本直接退出。
while true; do
    /musl/busybox sh -i
    echo "#### shell exited, restarting ####"
    /musl/busybox sleep 1
done
