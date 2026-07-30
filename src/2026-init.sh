#!/bin/sh
# ================================================================
# 2026-init.sh — 精简版
# 预热策略：
#   - 小文件 (<4MB)  → CACHED_ELFS 内核预热（main.rs）
#   - 大文件 (>=4MB) → cp 到 /tmp
#   - 不创建 /bin symlink、不 cat 暖 cache
# ================================================================

/musl/busybox mkdir -p /musl/bin /tmp/bin /tmp/lib /lib
/musl/busybox --install /musl/bin
/musl/busybox rm -f /musl/bin/rustc /musl/bin/cargo /musl/bin/rustfmt 2>/dev/null

# ================================================================
# 架构检测
# ================================================================
if [ -z "$ARCH" ]; then
    ARCH=$(uname -m 2>/dev/null || echo "")
fi

case "$ARCH" in
    riscv64)
        TOOLCHAIN_TRIPLE="riscv64gc-unknown-linux-gnu"
        SYSLIB_DIR="/usr/lib/riscv64-linux-gnu"
        RUSTLIB_TRIPLE="riscv64gc-unknown-linux-gnu"
        LD_SO_NAME="ld-linux-riscv64-lp64d.so.1"
        ;;
    loongarch64)
        TOOLCHAIN_TRIPLE="loongarch64-unknown-linux-gnu"
        SYSLIB_DIR="/usr/lib/loongarch64-linux-gnu"
        RUSTLIB_TRIPLE="loongarch64-unknown-linux-gnu"
        LD_SO_NAME="ld-linux-loongarch-lp64d.so.1"
        ;;
    *)
        echo "WARN: unknown arch $ARCH, using riscv64 defaults"
        TOOLCHAIN_TRIPLE="riscv64gc-unknown-linux-gnu"
        SYSLIB_DIR="/usr/lib/riscv64-linux-gnu"
        RUSTLIB_TRIPLE="riscv64gc-unknown-linux-gnu"
        ;;
esac

# ================================================================
# 大文件 (>4MB) 预热到 /tmp
# ================================================================
PREWARM="${PREWARM:-1}"

if [ "$PREWARM" = "1" ]; then
    RUSTC_DIR="/root/.rustup/toolchains/nightly-2026-05-28-${TOOLCHAIN_TRIPLE}"
    RUSTC_BIN="$RUSTC_DIR/bin"
    RUSTC_LIB="$RUSTC_DIR/lib"

    echo "[prewarm] copying large files to /tmp..."

    # -- 工具链二进制 --
    for bin in rustc cargo rustfmt; do
        cp "$RUSTC_BIN/$bin" /tmp/bin/$bin
        ln -sf /tmp/bin/$bin /root/.cargo/bin/$bin
        echo "[prewarm]   /tmp/bin/$bin"
    done

    # -- .so 到 /tmp/lib --
    echo "[prewarm]   copying .so to /tmp/lib..."
    for so in "$RUSTC_LIB"/*.so; do
        name="${so##*/}"
        cp "$so" "/tmp/lib/$name" && echo "[prewarm]     $name ok"
    done
    cp "$SYSLIB_DIR/libgcc_s.so.1" "$SYSLIB_DIR/libgcc_s.so" 2>/dev/null
    cp "$SYSLIB_DIR/libgcc_s.so.1" /tmp/lib/libgcc_s.so 2>/dev/null

    # -- rustlib --
    mkdir -p /tmp/lib/rustlib
    rm -rf "/tmp/lib/rustlib/${RUSTLIB_TRIPLE}" 2>/dev/null
    ln -sf "$RUSTC_LIB/rustlib/${RUSTLIB_TRIPLE}" "/tmp/lib/rustlib/${RUSTLIB_TRIPLE}"
    echo "[prewarm]   rustlib -> /tmp/lib/rustlib/${RUSTLIB_TRIPLE}"

    # -- rust-lld + cc wrapper --
    RUST_LLD="${RUSTC_LIB}/rustlib/${RUSTLIB_TRIPLE}/bin/rust-lld"
    ln -sf "$RUST_LLD" /tmp/bin/ld.lld 2>/dev/null
    cat > /tmp/bin/cc << 'CCEOF'
#!/bin/sh
args=""
for a in "$@"; do
  a=$(echo "$a" | sed "s|<sysroot>|/tmp|g")
  case "$a" in
    -Wl,*) a="${a#-Wl,}" ;;
    -nodefaultlibs) continue ;;
  esac
  a=$(echo "$a" | sed "s/,/ /g")
  args="$args $a"
done
CCEOF
    echo "exec /tmp/bin/ld.lld ${SYSLIB_DIR}/Scrt1.o ${SYSLIB_DIR}/crti.o -L ${SYSLIB_DIR} -L /glibc/lib -dynamic-linker /lib/${LD_SO_NAME} \$args ${SYSLIB_DIR}/crtn.o" \
        >> /tmp/bin/cc
    chmod +x /tmp/bin/cc
    echo "[prewarm]   cc wrapper"

    # -- 系统库 --
    ln -sf /glibc/lib/libc.so.6 /lib/libc.so.6 2>/dev/null
    ln -sf /glibc/lib/libm.so.6 /lib/libm.so.6 2>/dev/null

    echo "[prewarm] done"
fi

# ================================================================
# cagent 大文件 -> /tmp
# ================================================================
strip -o /tmp/bin/simple_llm_server /glibc/simple_llm_server 2>/dev/null
strip -o /tmp/bin/agent_lite       /glibc/agent_lite       2>/dev/null

# ================================================================
# 环境变量
# ================================================================
export PATH="/tmp/bin:/musl/bin:/root/.cargo/bin:/usr/local/bin:/usr/bin:/bin:/sbin:/usr/sbin"
export HOME=/root RUSTUP_HOME=/root/.rustup CARGO_HOME=/root/.cargo
export RUSTUP_TOOLCHAIN=nightly-2026-05-28
export CARGO_NET_OFFLINE=true
export LD_LIBRARY_PATH="/tmp/lib:${RUSTC_LIB}:${SYSLIB_DIR}"
export CARGO_BUILD_JOBS=1
export TERM=dumb
export CARGO_TERM_COLOR=never

echo 'nameserver 10.0.2.3' > /etc/resolv.conf
echo '127.0.0.1 localhost' > /etc/hosts

echo "==== shell ready (arch=$ARCH) ===="

# 修复 buildstorm 脚本里硬编码的 PATH
sed -i 's|^export PATH=/root/.cargo/bin|export PATH=/tmp/bin:/musl/bin:/root/.cargo/bin|' /glibc/buildstorm_testcode.sh 2>/dev/null

cd /glibc

# cagent date 测试需要 GNU date，删掉 busybox date
rm -f /musl/bin/date

# ================================================================
# cagent 测试
# ================================================================
bash ./cagent_testcode.sh

# 等 simple_llm_server 退出后再跑 buildstorm
while /musl/busybox pidof simple_llm_server > /dev/null 2>&1; do
    /musl/busybox sleep 0.5
done

# ================================================================
# buildstorm
# ================================================================
./buildstorm_testcode.sh

echo "==== done ===="
/musl/busybox poweroff -f 2>/dev/null
while true; do /musl/busybox sleep 1; done

# while true; do
#     /musl/busybox sh -i
#     echo "#### shell exited, restarting ####"
#     /musl/busybox sleep 1
# done

