#!/bin/sh
/musl/busybox --install /musl/bin
export PATH=/musl/bin:/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin:/musl
export TERM="${TERM:-xterm-256color}"
export HOME=/root
export GIT_SSL_NO_VERIFY=1
mkdir -p /root /tmp /var/tmp 2>/dev/null || true

echo 'nameserver 10.0.2.3' > /etc/resolv.conf
echo '127.0.0.1 localhost' > /etc/hosts

# 修复损坏的 ld.so symlink（ino 元数据丢失导致 Debian 二进制 exec 失败）
LD_SO="/usr/lib/ld-linux-riscv64-lp64d.so.1"
if [ -L "$LD_SO" ]; then
    /musl/busybox rm -f "$LD_SO"
fi
/musl/busybox ln -s riscv64-linux-gnu/ld-linux-riscv64-lp64d.so.1 "$LD_SO"

echo "==== shell ready (ARCH=${ARCH:-?}) ===="

while true; do
    /musl/busybox sh -i
    echo "#### shell exited, restarting ####"
    /musl/busybox sleep 1
done
