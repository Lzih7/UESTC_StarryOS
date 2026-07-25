#!/bin/sh
/musl/busybox mkdir -p /musl/bin /tmp/bin /tmp/lib /lib
/musl/busybox --install /musl/bin
/musl/busybox rm -f /musl/bin/rustc /musl/bin/cargo /musl/bin/rustfmt 2>/dev/null
for cmd in sh rm tee head nproc sync cat mkdir cp ln mv mount umount sed grep awk printf timeout cut find tail sort wc expr dirname basename stat od strings more which; do
    /musl/busybox ln -sf /musl/busybox /bin/$cmd 2>/dev/null || true
done

# ================================================================
# 架构检测：rv / la 分开处理路径和预热策略
# 优先用内核传过来的 $ARCH 环境变量（编译时确定），
# 没有的话再 fallback 到 uname -m（需要 ld.so 已就绪）
# ================================================================
if [ -z "$ARCH" ]; then
    ARCH=$(uname -m 2>/dev/null || echo "")
fi
case "$ARCH" in
    riscv64)
        TOOLCHAIN_TRIPLE="riscv64gc-unknown-linux-gnu"
        SYSLIB_DIR="/usr/lib/riscv64-linux-gnu"
        RUSTLIB_TRIPLE="riscv64gc-unknown-linux-gnu"
        ;;
    loongarch64)
        TOOLCHAIN_TRIPLE="loongarch64-unknown-linux-gnu"
        SYSLIB_DIR="/usr/lib/loongarch64-linux-gnu"
        RUSTLIB_TRIPLE="loongarch64-unknown-linux-gnu"
        ;;
    *)
        echo "WARN: unknown arch $ARCH, using riscv64 defaults"
        TOOLCHAIN_TRIPLE="riscv64gc-unknown-linux-gnu"
        SYSLIB_DIR="/usr/lib/riscv64-linux-gnu"
        RUSTLIB_TRIPLE="riscv64gc-unknown-linux-gnu"
        ;;
esac





# ================================================================
# 工具链 -> tmpfs
# ================================================================
RUSTC_DIR="/root/.rustup/toolchains/nightly-2026-05-28-${TOOLCHAIN_TRIPLE}"
RUSTC_BIN="$RUSTC_DIR/bin"
RUSTC_LIB="$RUSTC_DIR/lib"
if [ "${PREWARM:-0}" = "1" ] && [ -d "$RUSTC_BIN" ]; then
    echo "[prewarm] copying toolchain to tmpfs..."

    # 二进制：cp 到 /tmp/bin/，原地 symlink → /tmp/bin/
    # 测试脚本 PATH 不含 /tmp/bin，替换原路径确保命中 tmpfs
    echo "[prewarm]   cp rustc -> /tmp/bin/"
    /musl/busybox cp "$RUSTC_BIN/rustc" /tmp/bin/rustc
    /musl/busybox rm -f "$RUSTC_BIN/rustc"
    /musl/busybox ln -sf /tmp/bin/rustc "$RUSTC_BIN/rustc"

    echo "[prewarm]   cp cargo -> /tmp/bin/"
    /musl/busybox cp "$RUSTC_BIN/cargo" /tmp/bin/cargo
    /musl/busybox rm -f "$RUSTC_BIN/cargo"
    /musl/busybox ln -sf /tmp/bin/cargo "$RUSTC_BIN/cargo"

    echo "[prewarm]   cp rustfmt -> /tmp/bin/"
    if /musl/busybox cp "$RUSTC_BIN/rustfmt" /tmp/bin/rustfmt 2>/dev/null; then
        /musl/busybox rm -f "$RUSTC_BIN/rustfmt"
        /musl/busybox ln -sf /tmp/bin/rustfmt "$RUSTC_BIN/rustfmt"
    else
        echo "[prewarm]     (skip, not found)"
    fi

    # rustup proxy 也替换（/root/.cargo/bin/ 在测试脚本 PATH 里）
    for bin in rustc cargo rustfmt; do
        proxy="/root/.cargo/bin/$bin"
        if [ -f "$proxy" ] && [ ! -L "$proxy" ]; then
            /musl/busybox cp "$proxy" "/tmp/bin/.proxy-$bin" 2>/dev/null
            /musl/busybox rm -f "$proxy"
            /musl/busybox ln -sf "/tmp/bin/.proxy-$bin" "$proxy"
            echo "[prewarm]   rustup proxy $bin -> /tmp/bin/"
        fi
    done

    # 所有 .so：cp → /tmp/lib/，原地 symlink → /tmp/lib/
    # ld.so 走 RUNPATH 或 LD_LIBRARY_PATH 都能命中 tmpfs
    echo "[prewarm]   copying *.so -> /tmp/lib/"
    for so in "$RUSTC_LIB"/*.so; do
        if [ -f "$so" ] && [ ! -L "$so" ]; then
            so_name=$(/musl/busybox basename "$so")
            printf "[prewarm]     %s" "$so_name"
            if /musl/busybox cp "$so" /tmp/lib/ 2>/dev/null; then
                sz=$(/musl/busybox stat -c%s "/tmp/lib/$so_name" 2>/dev/null)
                /musl/busybox rm -f "$so"
                /musl/busybox ln -sf "/tmp/lib/$so_name" "$so"
                echo " ok (${sz} bytes, ext4->tmpfs)"
            else
                echo " FAIL"
            fi
        fi
    done

    # rustlib — cp -r 有 bug，直接用 symlink，src 在 ext4 上不变
    RUSTLIB_SRC="$RUSTC_LIB/rustlib/${RUSTLIB_TRIPLE}"
    if [ -d "$RUSTLIB_SRC" ]; then
        echo "[prewarm]   symlink rustlib/${RUSTLIB_TRIPLE} -> /tmp/lib/rustlib/"
        /musl/busybox mkdir -p /tmp/lib/rustlib
        /musl/busybox rm -rf "/tmp/lib/rustlib/${RUSTLIB_TRIPLE}" 2>/dev/null
        /musl/busybox ln -sf "$RUSTLIB_SRC" "/tmp/lib/rustlib/${RUSTLIB_TRIPLE}"
        n=$(/musl/busybox find -L "/tmp/lib/rustlib/${RUSTLIB_TRIPLE}" -type f 2>/dev/null | /musl/busybox wc -l)
        echo "[prewarm]   rustlib: ${n} files"
    fi

    # cc shell wrapper：剥 -Wl,、展开 <sysroot>、exec -a ld.lld
    RUST_LLD="${RUSTC_LIB}/rustlib/${RUSTLIB_TRIPLE}/bin/rust-lld"
    if [ -f "$RUST_LLD" ]; then
        echo "[prewarm]   creating cc shell wrapper..."
        for dst in \
            "$RUSTC_LIB/rustlib/${RUSTLIB_TRIPLE}/bin/cc" \
            /tmp/bin/cc; do
            echo '#!/bin/sh' > "$dst"
            echo 'args=""' >> "$dst"
            echo 'for a in "$@"; do' >> "$dst"
            echo '  a=$(echo "$a" | sed "s|<sysroot>|/tmp|g")' >> "$dst"
            echo '  case "$a" in' >> "$dst"
            echo '    -Wl,*) a="${a#-Wl,}" ;;' >> "$dst"
            echo '    -nodefaultlibs) continue ;;' >> "$dst"
            echo '  esac' >> "$dst"
            echo '  a=$(echo "$a" | sed "s/,/ /g")' >> "$dst"
            echo '  args="$args $a"' >> "$dst"
            echo 'done' >> "$dst"
            echo "exec -a ld.lld ${RUST_LLD} ${SYSLIB_DIR}/Scrt1.o ${SYSLIB_DIR}/crti.o -L ${SYSLIB_DIR} -L /glibc/lib -dynamic-linker /lib/ld-linux-riscv64-lp64d.so.1 \$args ${SYSLIB_DIR}/crtn.o" >> "$dst"
            /musl/busybox chmod +x "$dst"
            echo "[prewarm]     $dst"
        done
            # ld.lld 需要 libgcc_s.so（VFS symlink 有 bug，直接 cp）
        echo "[prewarm]   cp libgcc_s.so.1 -> libgcc_s.so"
        /musl/busybox cp "$SYSLIB_DIR/libgcc_s.so.1" "$SYSLIB_DIR/libgcc_s.so" 2>/dev/null
        /musl/busybox cp "$SYSLIB_DIR/libgcc_s.so.1" /tmp/lib/libgcc_s.so 2>/dev/null
        echo "[prewarm]   warming rust-lld block cache (146MB)..."
        /musl/busybox cat "$RUST_LLD" > /dev/null
        echo "[prewarm]   rust-lld warm done"
    fi

    echo "[prewarm] done"
fi



# ================================================================
# 系统库暖 ext4 block cache（不改文件，纯读）
# ================================================================
if [ "${PREWARM:-0}" = "1" ]; then
echo "[prewarm] warming system libs block cache..."
for lib in \
    "$SYSLIB_DIR"/libc.so.6 \
    "$SYSLIB_DIR"/libm.so.6 \
    "$SYSLIB_DIR"/libpthread.so.0 \
    "$SYSLIB_DIR"/libdl.so.2 \
    "$SYSLIB_DIR"/libgcc_s.so.1 \
    /glibc/lib/libc.so.6 \
    /glibc/lib/libm.so.6; do
    if [ -f "$lib" ]; then
        printf "[prewarm]   %s" "$lib"
        /musl/busybox cat "$lib" > /dev/null 2>/dev/null && echo " ok" || echo " FAIL"
    fi
done
# libc/libm 在 /glibc/lib，ld.so 默认搜 /lib/，建 symlink 不污染 LD_LIBRARY_PATH
/musl/busybox rm -f /tmp/lib/libc.so.6 /tmp/lib/libm.so.6 2>/dev/null
/musl/busybox ln -sf /glibc/lib/libc.so.6 /lib/libc.so.6 2>/dev/null
/musl/busybox ln -sf /glibc/lib/libm.so.6 /lib/libm.so.6 2>/dev/null
echo "[prewarm]   /lib/libc.so.6 -> /glibc/lib/libc.so.6"
echo "[prewarm] system libs warm done"
fi

# ================================================================
# 环境变量
# ================================================================
export PATH="/tmp/bin:/musl/bin:/root/.cargo/bin:/usr/local/bin:/usr/bin:/bin:/sbin:/usr/sbin:/musl:${RUSTC_BIN}"
export HOME=/root RUSTUP_HOME=/root/.rustup CARGO_HOME=/root/.cargo
export RUSTUP_TOOLCHAIN=nightly-2026-05-28
export CARGO_NET_OFFLINE=true
export LD_LIBRARY_PATH="/tmp/lib:${RUSTC_LIB}:${SYSLIB_DIR}"
export CARGO_BUILD_JOBS=1

echo "==== shell ready (arch=$ARCH) ===="
cd /musl


# echo "==== done ===="
# /musl/busybox poweroff -f 2>/dev/null
# while true; do /musl/busybox sleep 1; done



while true; do
    /musl/busybox sh -i
    echo "#### shell exited, restarting ####"
    /musl/busybox sleep 1
done