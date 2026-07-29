#!/bin/sh
/musl/busybox mkdir -p /musl/bin /tmp/bin /tmp/lib /lib
/musl/busybox --install /musl/bin
/musl/busybox rm -f /musl/bin/rustc /musl/bin/cargo /musl/bin/rustfmt 2>/dev/null

# busybox applet symlinks → /bin
echo "[prewarm] setting up busybox symlinks..."
ln -sf /musl/busybox /bin/sh       2>/dev/null
ln -sf /musl/busybox /bin/rm       2>/dev/null
ln -sf /musl/busybox /bin/tee      2>/dev/null
ln -sf /musl/busybox /bin/head     2>/dev/null
ln -sf /musl/busybox /bin/nproc    2>/dev/null
ln -sf /musl/busybox /bin/sync     2>/dev/null
ln -sf /musl/busybox /bin/cat      2>/dev/null
ln -sf /musl/busybox /bin/mkdir    2>/dev/null
ln -sf /musl/busybox /bin/cp       2>/dev/null
ln -sf /musl/busybox /bin/ln       2>/dev/null
ln -sf /musl/busybox /bin/mv       2>/dev/null
ln -sf /musl/busybox /bin/mount    2>/dev/null
ln -sf /musl/busybox /bin/umount   2>/dev/null
ln -sf /musl/busybox /bin/sed      2>/dev/null
ln -sf /musl/busybox /bin/grep     2>/dev/null
ln -sf /musl/busybox /bin/awk      2>/dev/null
ln -sf /musl/busybox /bin/printf   2>/dev/null
ln -sf /musl/busybox /bin/timeout  2>/dev/null
ln -sf /musl/busybox /bin/cut      2>/dev/null
ln -sf /musl/busybox /bin/find     2>/dev/null
ln -sf /musl/busybox /bin/tail     2>/dev/null
ln -sf /musl/busybox /bin/sort     2>/dev/null
ln -sf /musl/busybox /bin/wc       2>/dev/null
ln -sf /musl/busybox /bin/expr     2>/dev/null
ln -sf /musl/busybox /bin/dirname  2>/dev/null
ln -sf /musl/busybox /bin/basename 2>/dev/null
ln -sf /musl/busybox /bin/stat     2>/dev/null
ln -sf /musl/busybox /bin/od       2>/dev/null
ln -sf /musl/busybox /bin/strings  2>/dev/null
ln -sf /musl/busybox /bin/more     2>/dev/null
ln -sf /musl/busybox /bin/which    2>/dev/null
echo "[prewarm]   busybox symlinks done"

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
# 预热：大文件 cp 到 /tmp，小文件 cat 暖 cache
#   工具链/.so/cagent 二进制 -> /tmp（/tmp 在 PATH/LD_LIBRARY_PATH 首位）
#   系统命令/库 -> cat 暖 ext4 block cache（35~210KB，cache 够用）
#   QEMU snapshot=on：写盘不穿透，重启还原
#   真机：/tmp 清空后下次启动重新预热即可
# ================================================================
RUSTC_DIR="/root/.rustup/toolchains/nightly-2026-05-28-${TOOLCHAIN_TRIPLE}"
RUSTC_BIN="$RUSTC_DIR/bin"
RUSTC_LIB="$RUSTC_DIR/lib"

echo "[prewarm] copying to /tmp..."

# -- 工具链二进制 -> /tmp/bin（绕过 rustup 16MB 代理） --
for bin in rustc cargo rustfmt; do
    cp "$RUSTC_BIN/$bin" /tmp/bin/$bin
    ln -sf /tmp/bin/$bin /root/.cargo/bin/$bin
    echo "[prewarm]   /tmp/bin/$bin"
done

# -- .so -> /tmp/lib（300MB 文件 cat 暖不进 4MB cache，必须 cp） --
echo "[prewarm]   copying .so to /tmp/lib..."
for so in "$RUSTC_LIB"/*.so; do
    name="${so##*/}"
    cp "$so" "/tmp/lib/$name" && echo "[prewarm]     $name ok"
done
cp "$SYSLIB_DIR/libgcc_s.so.1" "$SYSLIB_DIR/libgcc_s.so" 2>/dev/null
cp "$SYSLIB_DIR/libgcc_s.so.1" /tmp/lib/libgcc_s.so 2>/dev/null

# -- rustlib（rustc 编译时需要找 std 库） --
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

# -- cagent 二进制：strip 去 debug，cp 到 /tmp/bin --
strip -o /tmp/bin/simple_llm_server /glibc/simple_llm_server 2>/dev/null
strip -o /tmp/bin/agent_lite       /glibc/agent_lite       2>/dev/null
echo "[prewarm]   agent_lite, simple_llm_server -> /tmp/bin"

# -- 系统命令：cat 暖 cache（小文件 35~210KB，cache 够用） --
echo "[prewarm]   warming system commands..."
cat /usr/bin/date     > /dev/null 2>/dev/null
cat /usr/bin/touch    > /dev/null 2>/dev/null
cat /usr/bin/uname    > /dev/null 2>/dev/null
cat /usr/bin/ls       > /dev/null 2>/dev/null
cat /usr/bin/wc       > /dev/null 2>/dev/null
cat /usr/bin/find     > /dev/null 2>/dev/null
cat /usr/bin/rm       > /dev/null 2>/dev/null
cat /usr/bin/mkdir    > /dev/null 2>/dev/null
cat /usr/bin/cat      > /dev/null 2>/dev/null
cat /usr/bin/du       > /dev/null 2>/dev/null
cat /usr/bin/grep     > /dev/null 2>/dev/null
cat /usr/bin/nproc    > /dev/null 2>/dev/null
cat /usr/bin/test     > /dev/null 2>/dev/null
cat /usr/bin/stat     > /dev/null 2>/dev/null
cat /usr/bin/cut      > /dev/null 2>/dev/null
cat /usr/bin/head     > /dev/null 2>/dev/null
cat /usr/bin/tail     > /dev/null 2>/dev/null
cat /usr/bin/sort     > /dev/null 2>/dev/null
cat /usr/bin/expr     > /dev/null 2>/dev/null
cat /usr/bin/sed      > /dev/null 2>/dev/null
cat /usr/bin/tr       > /dev/null 2>/dev/null
cat /usr/bin/basename > /dev/null 2>/dev/null
cat /usr/bin/dirname  > /dev/null 2>/dev/null
cat /usr/bin/cp       > /dev/null 2>/dev/null
cat /usr/bin/mv       > /dev/null 2>/dev/null
cat /usr/bin/ln       > /dev/null 2>/dev/null
cat /usr/bin/xargs    > /dev/null 2>/dev/null
cat /usr/bin/tee      > /dev/null 2>/dev/null
cat /usr/bin/ss       > /dev/null 2>/dev/null || \
cat /usr/sbin/ss      > /dev/null 2>/dev/null
cat /usr/bin/busybox  > /dev/null 2>/dev/null
echo "[prewarm]   system commands warm done"

# -- 系统库 --
cat "$SYSLIB_DIR/libc.so.6"      > /dev/null 2>/dev/null && echo "[prewarm]   libc.so.6"
cat "$SYSLIB_DIR/libm.so.6"      > /dev/null 2>/dev/null && echo "[prewarm]   libm.so.6"
cat "$SYSLIB_DIR/libpthread.so.0" > /dev/null 2>/dev/null && echo "[prewarm]   libpthread.so.0"
cat "$SYSLIB_DIR/libdl.so.2"      > /dev/null 2>/dev/null && echo "[prewarm]   libdl.so.2"
cat "$SYSLIB_DIR/libgcc_s.so.1"   > /dev/null 2>/dev/null && echo "[prewarm]   libgcc_s.so.1"
cat /glibc/lib/libc.so.6           > /dev/null 2>/dev/null && echo "[prewarm]   /glibc/lib/libc.so.6"
cat /glibc/lib/libm.so.6           > /dev/null 2>/dev/null && echo "[prewarm]   /glibc/lib/libm.so.6"
ln -sf /glibc/lib/libc.so.6 /lib/libc.so.6 2>/dev/null
ln -sf /glibc/lib/libm.so.6 /lib/libm.so.6 2>/dev/null
echo "[prewarm]   /lib/libc.so.6 -> /glibc/lib/libc.so.6"

echo "[prewarm] done"

# ================================================================
# 环境变量
# ================================================================
export PATH="/tmp/bin:/musl/bin:/root/.cargo/bin:/usr/local/bin:/usr/bin:/bin:/sbin:/usr/sbin:/musl:${RUSTC_BIN}"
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

# ================================================================
# cagent 测试（内联版，带 sleep 5 防 server 早杀）
# ================================================================
USE_INLINE_CAGENT=0

# cagent date 测试需要 GNU date，删掉 busybox date
rm -f /musl/bin/date

if [ "$USE_INLINE_CAGENT" = "1" ]; then
    # 清理残留
    ./busybox kill $(./busybox pidof simple_llm_server) 2>/dev/null
    ./busybox rm -f test_file.txt test_input.txt
    ./busybox rm -rf test_dir

    ./busybox echo "#### OS COMP TEST GROUP START cagent-glibc ####"

    /tmp/bin/simple_llm_server 8080 &
    SERVER_PID=$!
    TEST_PIDS=""
    sleep 1

    run_test() {
        test_name=$1
        prompt=$2
        validation=$3
        timeout=${4:-30}

        start_time=$(date +%s%3N)
        output_file="/tmp/cagent_${test_name}_$$"

        timeout ${timeout}s /tmp/bin/agent_lite --workspace . --host 127.0.0.1 --port 8080 \
            "$prompt" > "$output_file" 2>&1
        exit_code=$?

        end_time=$(date +%s%3N)
        duration=$((end_time - start_time))

        success=0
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

    run_test "factorial" \
        "Calculate factorial of 10 using bash" \
        "grep -q '3628800'" \
        20 &
        TEST_PIDS="$TEST_PIDS $!"

    run_test "date" \
        "What day was it 100 days ago?" \
        "grep -qE '(Monday|Tuesday|Wednesday|Thursday|Friday|Saturday|Sunday)'" \
        20 &
        TEST_PIDS="$TEST_PIDS $!"

    run_test "network" \
        "Count ESTABLISHED TCP connections" \
        "grep -qE '[0-9]+'" \
        25 &
        TEST_PIDS="$TEST_PIDS $!"

    run_test "cpu" \
        "How many CPU cores?" \
        "grep -qE '[0-9]+'" \
        20 &
        TEST_PIDS="$TEST_PIDS $!"

    run_test "kernel" \
        "What is the kernel version?" \
        "grep -qE '[0-9]+\.[0-9]+'" \
        20 &
        TEST_PIDS="$TEST_PIDS $!"

    run_test "fs-create" \
        "Create a file named test_file.txt with content 'Hello OS'" \
        "test -f test_file.txt && grep -q 'Hello OS' test_file.txt" \
        25 &
        TEST_PIDS="$TEST_PIDS $!"

    run_test "fs-readwrite" \
        "Create test_input.txt with numbers 1 to 5, then read it and sum the numbers" \
        "grep -qE '15|fifteen'" \
        30 &
        TEST_PIDS="$TEST_PIDS $!"

    run_test "fs-directory" \
        "Create directory test_dir, create 3 files inside it, then count the files" \
        "test -d test_dir && [ \$(ls test_dir | wc -l) -ge 3 ]" \
        30 &
        TEST_PIDS="$TEST_PIDS $!"

    run_test "fs-search" \
        "Find all .sh files in current directory and count them" \
        "grep -qE '[0-9]+'" \
        35 &
        TEST_PIDS="$TEST_PIDS $!"

    run_test "fs-usage" \
        "Check disk usage of current directory in human readable format" \
        "grep -qE '[0-9]+[KMG]?'" \
        25 &
        TEST_PIDS="$TEST_PIDS $!"

    wait $TEST_PIDS

    # 等慢的 LLM response 到齐再杀 server
    ./busybox sleep 5

    rm -f test_file.txt test_input.txt
    rm -rf test_dir

    kill $SERVER_PID 2>/dev/null

    ./busybox echo "#### OS COMP TEST GROUP END cagent-glibc ####"
else
    sed 's|TEST_PIDS=()|TEST_PIDS=""|; s|TEST_PIDS+=($!)|TEST_PIDS="$TEST_PIDS $!"|g; s|wait "${TEST_PIDS\[@\]}"|wait $TEST_PIDS|; s| pass | success |g; s| reject | fail |g' cagent_testcode.sh | ./busybox sh
fi

./busybox sh ./buildstorm_testcode.sh

# mkdir -p /dev
# mount -t devtmpfs devtmpfs /dev 2>/dev/null

echo "==== done ===="
/musl/busybox poweroff -f 2>/dev/null
while true; do /musl/busybox sleep 1; done

while true; do
    /musl/busybox sh -i
    echo "#### shell exited, restarting ####"
    /musl/busybox sleep 1
done
