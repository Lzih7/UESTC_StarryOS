#!/bin/sh
# 3.sh — VF2 真机最小启动脚本，无预热，直接进 shell
# 兼容 Debian/glibc 测试盘和 Alpine/musl 盘两种 rootfs

# ---- 探测 busybox 位置 ----
BB=""
for p in /musl/busybox /glibc/busybox /bin/busybox; do
    if [ -x "$p" ]; then BB="$p"; break; fi
done
if [ -z "$BB" ]; then
    echo "ERR: no busybox found"
    while true; do sleep 1; done
fi

# ---- 基础安装 ----
$BB mkdir -p /musl/bin /tmp/bin /tmp/lib /lib /bin
$BB --install /musl/bin 2>/dev/null
$BB rm -f /musl/bin/rustc /musl/bin/cargo /musl/bin/rustfmt /musl/bin/date 2>/dev/null
for cmd in sh rm tee head nproc sync cat mkdir cp ln mv mount umount sed grep awk printf timeout cut find tail sort wc expr dirname basename stat od strings more which; do
    $BB ln -sf "$BB" /bin/$cmd 2>/dev/null || true
done

# ---- 确保 sh 可访问 ----
command -v sh >/dev/null 2>&1 || $BB ln -sf "$BB" /bin/sh 2>/dev/null

# ---- 架构检测 ----
if [ -z "$ARCH" ]; then
    ARCH=$(uname -m 2>/dev/null || echo "")
fi
case "$ARCH" in
    riscv64)
        TOOLCHAIN_TRIPLE="riscv64gc-unknown-linux-gnu"
        if [ -d /lib/riscv64-linux-gnu ]; then
            # Alpine/glibc 盘把 crt 和 glibc syslib 放在 /lib/riscv64-linux-gnu。
            GCC_TRIPLE="riscv64-alpine-linux-musl"
            SYSLIB_DIR="/lib/riscv64-linux-gnu"
        else
            GCC_TRIPLE="riscv64-linux-gnu"
            SYSLIB_DIR="/usr/lib/riscv64-linux-gnu"
        fi
        ;;
    loongarch64)
        TOOLCHAIN_TRIPLE="loongarch64-unknown-linux-gnu"
        GCC_TRIPLE="loongarch64-linux-gnu"
        SYSLIB_DIR="/usr/lib/loongarch64-linux-gnu"
        ;;
    *)
        echo "WARN: unknown arch $ARCH, using riscv64 defaults"
        TOOLCHAIN_TRIPLE="riscv64gc-unknown-linux-gnu"
        GCC_TRIPLE="riscv64-linux-gnu"
        SYSLIB_DIR="/usr/lib/riscv64-linux-gnu"
        ;;
esac

GCC_LIB_DIR=""
for d in /usr/lib/gcc/${GCC_TRIPLE}/*; do
    if [ -f "$d/libgcc_s.so" ]; then
        GCC_LIB_DIR="$d"
        break
    fi
done
[ -n "$GCC_LIB_DIR" ] || GCC_LIB_DIR="$SYSLIB_DIR"

# 确保 ld-linux-*.so.1 在 /lib/ 下可用。
# ld.so 必须和 libc.so.6 来自同一个 glibc 构建（优先 SYSLIB_DIR）。
case "$ARCH" in
    riscv64)   _ld_name="ld-linux-riscv64-lp64d.so.1" ;;
    loongarch64) _ld_name="ld-linux-loongarch-lp64d.so.1" ;;
    *)         _ld_name="" ;;
esac
if [ -n "$_ld_name" ]; then
    for _src in "${SYSLIB_DIR}/${_ld_name}" "/glibc/lib/${_ld_name}"; do
        if [ -f "$_src" ]; then
            ln -sf "$_src" "/lib/${_ld_name}" 2>/dev/null
            break
        fi
    done
fi

RUSTC_BIN="/root/.rustup/toolchains/nightly-2026-05-28-${TOOLCHAIN_TRIPLE}/bin"
export PATH="/tmp/bin:/musl/bin:/root/.cargo/bin:/usr/local/bin:/usr/bin:/bin:/sbin:/usr/sbin:/musl:${RUSTC_BIN}"
export HOME=/root RUSTUP_HOME=/root/.rustup CARGO_HOME=/root/.cargo
export LD_LIBRARY_PATH="${SYSLIB_DIR}:${GCC_LIB_DIR}:/glibc/lib:/lib:/usr/lib"
export CARGO_NET_OFFLINE=true

echo 'nameserver 10.0.2.3' > /etc/resolv.conf 2>/dev/null
echo '127.0.0.1 localhost' > /etc/hosts 2>/dev/null

echo "==== VF2 shell ready (arch=$ARCH, bb=$BB) ===="

cd /
while true; do
    $BB sh -i
    echo "#### shell exited, restarting ####"
    $BB sleep 1
done
