#!/bin/sh
/musl/busybox mkdir -p /musl/bin
/musl/busybox --install /musl/bin
# 磁盘镜像里 /bin/rm 等是动态链接旧文件（ld.so 可能不匹配导致 exec 失败），
# 用静态链接的 musl busybox 覆盖这些测试脚本需要的 applet
for cmd in sh rm tee head nproc sync cat mkdir cp ln mv mount umount sed grep awk printf timeout cut find tail sort wc expr dirname basename stat od strings more which; do
    /musl/busybox ln -sf /musl/busybox /bin/$cmd 2>/dev/null || true
done
export PATH=/musl/bin:/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin:/musl:/root/.cargo/bin:/root/.rustup/toolchains/nightly-2026-05-28-riscv64gc-unknown-linux-gnu/bin
export TERM="${TERM:-xterm-256color}"
export HOME=/root
export GIT_SSL_NO_VERIFY=1
mkdir -p /root /tmp /var/tmp 2>/dev/null || true

echo 'nameserver 10.0.2.3' > /etc/resolv.conf
echo '127.0.0.1 localhost' > /etc/hosts

# ext4 symlink 在 execve 时会损坏（i_block 被清空导致 target 变空字符串），
# 直接 cp 实际文件代替 symlink，彻底绕过。
LD_SO_REAL="/usr/lib/riscv64-linux-gnu/ld-linux-riscv64-lp64d.so.1"
for so in /lib/ld-linux-riscv64-lp64d.so.1 /usr/lib/ld-linux-riscv64-lp64d.so.1; do
    /musl/busybox rm -f "$so"
    /musl/busybox cp "$LD_SO_REAL" "$so"
done

# 确保 rustc/cargo symlink 有效（磁盘镜像可能包含损坏的 rustup 链接）
RUSTC_BIN="/root/.rustup/toolchains/nightly-2026-05-28-riscv64gc-unknown-linux-gnu/bin"
RUSTC_LIB="/root/.rustup/toolchains/nightly-2026-05-28-riscv64gc-unknown-linux-gnu/lib"
mkdir -p /root/.cargo/bin 2>/dev/null || true
if [ -d "$RUSTC_BIN" ]; then
    /musl/busybox ln -sf "$RUSTC_BIN/rustc" /root/.cargo/bin/rustc 2>/dev/null || true
    /musl/busybox ln -sf "$RUSTC_BIN/cargo" /root/.cargo/bin/cargo 2>/dev/null || true
fi
export LD_LIBRARY_PATH="$RUSTC_LIB:/usr/lib/riscv64-linux-gnu${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}"

echo "==== shell ready (ARCH=${ARCH:-?}) ===="
# echo "==== auto test ===="
# cd /musl && ./buildstorm_testcode.sh 2>&1; echo "==== done, poweroff ===="
# /musl/busybox poweroff -f 2>/dev/null
# while true; do /musl/busybox sleep 1; done
while true; do
    /musl/busybox sh -i
    echo "#### shell exited, restarting ####"
    /musl/busybox sleep 1
done