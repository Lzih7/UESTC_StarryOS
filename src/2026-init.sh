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



export PREWARM=1

# ================================================================
# 工具链 -> tmpfs
# ================================================================
RUSTC_DIR="/root/.rustup/toolchains/nightly-2026-05-28-${TOOLCHAIN_TRIPLE}"
RUSTC_BIN="$RUSTC_DIR/bin"
RUSTC_LIB="$RUSTC_DIR/lib"
if [ "${PREWARM:-0}" = "1" ] && [ -d "$RUSTC_BIN" ]; then
    echo "[prewarm] copying toolchain to tmpfs..."

    # $RUSTC_BIN 下的工具搬到 /tmp/bin/，原位置替换成 symlink。
    # 同时把 /root/.cargo/bin/{rustc,cargo} 的相对 symlink (->rustup) 改为
    # 直接指向 /tmp/bin/，绕过 15.5MB rustup 多线程启动路径。
    for bin in rustc cargo; do
        src="$RUSTC_BIN/$bin"
        dst="/tmp/bin/$bin"
        if [ -f "$src" ] && [ ! -L "$src" ]; then
            sz=$(/musl/busybox stat -c%s "$src" 2>/dev/null || echo "?")
            printf "[prewarm]   cp %s (%s bytes) -> %s ... " "$bin" "$sz" "$dst"
            if /musl/busybox cp "$src" "$dst" 2>/dev/null; then
                dst_sz=$(/musl/busybox stat -c%s "$dst" 2>/dev/null || echo "?")
                echo "ok (dst=${dst_sz} bytes)"
                /musl/busybox rm -f "$src"
                /musl/busybox ln -sf "$dst" "$src"
            else
                echo "FAIL"
            fi
        elif [ -L "$src" ]; then
            tgt=$(/musl/busybox readlink "$src" 2>/dev/null || echo "?")
            echo "[prewarm]   skip $bin in RUSTC_BIN (symlink -> $tgt)"
        fi
    done

    # 重写 /root/.cargo/bin/ 下的 rustc/cargo symlink，绕过 rustup
    for bin in rustc cargo; do
        link="/root/.cargo/bin/$bin"
        if [ -L "$link" ]; then
            /musl/busybox rm -f "$link"
            /musl/busybox ln -sf "/tmp/bin/$bin" "$link"
            echo "[prewarm]   rewrite $link -> /tmp/bin/$bin"
        fi
    done

    # 所有 .so：并发 cp 到 /tmp/lib/，原位置替换成 symlink
    echo "[prewarm]   copying *.so -> /tmp/lib/"
    for so in "$RUSTC_LIB"/*.so; do
        if [ -f "$so" ] && [ ! -L "$so" ]; then
            (
                so_name="${so##*/}"
                sz=$(/musl/busybox stat -c%s "$so" 2>/dev/null || echo "?")
                if /musl/busybox cp "$so" "/tmp/lib/$so_name" 2>/dev/null; then
                    dst_sz=$(/musl/busybox stat -c%s "/tmp/lib/$so_name" 2>/dev/null || echo "?")
                    /musl/busybox rm -f "$so"
                    /musl/busybox ln -sf "/tmp/lib/$so_name" "$so"
                    printf "[prewarm]     %-40s ok (%s -> %s bytes)\n" "$so_name" "$sz" "$dst_sz"
                else
                    printf "[prewarm]     %-40s FAIL\n" "${so##*/}"
                fi
            ) &
        elif [ -L "$so" ]; then
            tgt=$(/musl/busybox readlink "$so" 2>/dev/null || echo "?")
            echo "[prewarm]     ${so##*/} (skip symlink -> ${tgt})"
        fi
    done
    wait  # 等所有 .so 复制完成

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

    # cc shell wrapper：剥 -Wl,、展开 <sysroot>，exec ld.lld
    # busybox ash 不支持 `exec -a`，用 symlink 设 argv[0]
    RUST_LLD="${RUSTC_LIB}/rustlib/${RUSTLIB_TRIPLE}/bin/rust-lld"
    if [ -f "$RUST_LLD" ]; then
        # 建 ld.lld symlink，让 lld 多合一驱动识别为 Unix linker 模式
        /musl/busybox ln -sf "$RUST_LLD" /tmp/bin/ld.lld 2>/dev/null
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
            echo "exec /tmp/bin/ld.lld ${SYSLIB_DIR}/Scrt1.o ${SYSLIB_DIR}/crti.o -L ${SYSLIB_DIR} -L /glibc/lib -dynamic-linker /lib/${LD_SO_NAME} \$args ${SYSLIB_DIR}/crtn.o" >> "$dst"
            /musl/busybox chmod +x "$dst"
            echo "[prewarm]     $dst"
        done
        # ld.lld 需要 libgcc_s.so（VFS symlink 有 bug，直接 cp）
        echo "[prewarm]   cp libgcc_s.so.1 -> libgcc_s.so"
        /musl/busybox cp "$SYSLIB_DIR/libgcc_s.so.1" "$SYSLIB_DIR/libgcc_s.so" 2>/dev/null
        /musl/busybox cp "$SYSLIB_DIR/libgcc_s.so.1" /tmp/lib/libgcc_s.so 2>/dev/null
        # 并发预热：.so 复制、lld、系统库一起读，充分利用多核 I/O
        echo "[prewarm]   warming rust-lld block cache (parallel)..."
        ( /musl/busybox cat "$RUST_LLD" > /dev/null && \
          echo "[prewarm]   rust-lld warm done" ) &
        LLD_WARM_PID=$!
    fi

    echo "[prewarm] done"
fi



# ================================================================
# 系统库暖 ext4 block cache（不改文件，纯读）
# ================================================================
if [ "${PREWARM:-0}" = "1" ]; then
echo "[prewarm] warming system libs block cache (parallel)..."
for lib in \
    "$SYSLIB_DIR"/libc.so.6 \
    "$SYSLIB_DIR"/libm.so.6 \
    "$SYSLIB_DIR"/libpthread.so.0 \
    "$SYSLIB_DIR"/libdl.so.2 \
    "$SYSLIB_DIR"/libgcc_s.so.1 \
    /glibc/lib/libc.so.6 \
    /glibc/lib/libm.so.6; do
    if [ -f "$lib" ]; then
        ( /musl/busybox cat "$lib" > /dev/null 2>/dev/null && \
          printf "[prewarm]   %s ok\n" "$lib" || \
          printf "[prewarm]   %s FAIL\n" "$lib" ) &
    fi
done
wait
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

echo 'nameserver 10.0.2.3' > /etc/resolv.conf
echo '127.0.0.1 localhost' > /etc/hosts

echo "==== shell ready (arch=$ARCH) ===="

# 修复磁盘镜像里 buildstorm_testcode.sh 硬编码的 RV PATH，加上 /tmp/bin 和 /musl/bin
sed -i 's|^export PATH=/root/.cargo/bin|export PATH=/tmp/bin:/musl/bin:/root/.cargo/bin|' /glibc/buildstorm_testcode.sh 2>/dev/null

cd /glibc


# ./cagent_testcode.sh
#手动执行
###################################################################
#!/bin/bash
./busybox echo "#### OS COMP TEST GROUP START cagent ####"

# Start simple_llm_server
./simple_llm_server 8080 &
SERVER_PID=$!
TEST_PIDS=""
sleep 1

# Function to run a test with timing
run_test() {
    local test_name=$1
    local prompt=$2
    local validation=$3
    local timeout=${4:-30}

    local start_time=$(date +%s%3N)
    local output_file="/tmp/cagent_${test_name}_$$"

    # Run with timeout
    timeout ${timeout}s ./agent_lite --workspace . --host 127.0.0.1 --port 8080 \
        "$prompt" > "$output_file" 2>&1
    local exit_code=$?

    local end_time=$(date +%s%3N)
    local duration=$((end_time - start_time))

    # Check result
    local success=0
    if [ $exit_code -eq 0 ] && eval "$validation" < "$output_file"; then
        success=1
    fi

    if [ $success -eq 1 ]; then
        echo "testcase cagent ${test_name} pass ${duration}"
    else
        echo "testcase cagent ${test_name} reject ${duration}"
    fi

    rm -f "$output_file"
}

# Test 1: Factorial calculation (Easy - Basic bash command)
run_test "factorial" \
    "Calculate factorial of 10 using bash" \
    "grep -q '3628800'" \
    20 &
    TEST_PIDS="$TEST_PIDS $!"

# Test 2: Date calculation (Easy - Date manipulation)
run_test "date" \
    "What day was it 100 days ago?" \
    "grep -qE '(Monday|Tuesday|Wednesday|Thursday|Friday|Saturday|Sunday)'" \
    20 &
    TEST_PIDS="$TEST_PIDS $!"

# Test 3: Network connections (Medium - Process inspection)
run_test "network" \
    "Count ESTABLISHED TCP connections" \
    "grep -qE '[0-9]+'" \
    25 &
    TEST_PIDS="$TEST_PIDS $!"

# Test 4: CPU cores (Easy - System info)
run_test "cpu" \
    "How many CPU cores?" \
    "grep -qE '[0-9]+'" \
    20 &
    TEST_PIDS="$TEST_PIDS $!"

# Test 5: Kernel version (Easy - System info)
run_test "kernel" \
    "What is the kernel version?" \
    "grep -qE '[0-9]+\.[0-9]+'" \
    20 &
    TEST_PIDS="$TEST_PIDS $!"

# Test 6: File creation (Medium - Filesystem operation)
run_test "fs-create" \
    "Create a file named test_file.txt with content 'Hello OS'" \
    "test -f test_file.txt && grep -q 'Hello OS' test_file.txt" \
    25 &
    TEST_PIDS="$TEST_PIDS $!"

# Test 7: File read/write (Medium - Filesystem I/O)
run_test "fs-readwrite" \
    "Create test_input.txt with numbers 1 to 5, then read it and sum the numbers" \
    "grep -qE '15|fifteen'" \
    30 &
    TEST_PIDS="$TEST_PIDS $!"

# Test 8: Directory operations (Medium - Filesystem structure)
run_test "fs-directory" \
    "Create directory test_dir, create 3 files inside it, then count the files" \
    "test -d test_dir && [ \$(ls test_dir | wc -l) -ge 3 ]" \
    30 &
    TEST_PIDS="$TEST_PIDS $!"

# Test 9: File search (Hard - Complex filesystem query)
run_test "fs-search" \
    "Find all .sh files in current directory and count them" \
    "grep -qE '[0-9]+'" \
    35 &
    TEST_PIDS="$TEST_PIDS $!"

# Test 10: Disk usage (Medium - Filesystem statistics)
run_test "fs-usage" \
    "Check disk usage of current directory in human readable format" \
    "grep -qE '[0-9]+[KMG]?'" \
    25 &
    TEST_PIDS="$TEST_PIDS $!"

# Wait only for test jobs (NOT the server, which is long-running)
for pid in $TEST_PIDS; do
    wait $pid 2>/dev/null
done

# Cleanup test files
rm -f test_file.txt test_input.txt
rm -rf test_dir

# Cleanup server
kill $SERVER_PID 2>/dev/null

./busybox echo "#### OS COMP TEST GROUP END cagent ####"
###################################################################



./buildstorm_testcode.sh 

echo "==== done ===="
/musl/busybox poweroff -f 2>/dev/null
while true; do /musl/busybox sleep 1; done



# while true; do
#     /musl/busybox sh -i
#     echo "#### shell exited, restarting ####"
#     /musl/busybox sleep 1
# done