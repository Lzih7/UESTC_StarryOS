#!/bin/sh
# 3.sh — VF2 真机最小启动脚本
# 当前现场盘已经自带 busybox、bash 和基础网络工具，这里只保留最基本初始化。

export PATH="/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin"
export HOME=/root

mkdir -p /tmp /var/run 2>/dev/null
[ -s /etc/resolv.conf ] || echo 'nameserver 10.0.2.3' > /etc/resolv.conf 2>/dev/null
[ -s /etc/hosts ] || echo '127.0.0.1 localhost' > /etc/hosts 2>/dev/null

ARCH=$(uname -m 2>/dev/null || echo "riscv64")

# `dmesg -n N` 调的是运行时控制台日志阈值，数值越小越严格：
# - `0`：只显示 emergency
# - `1`：显示 alert 及以上
# - `2`：显示 critical 及以上
# - `3`：显示 error 及以上
# - `4`：显示 warning/warn 及以上
# - `5`：显示 notice 及以上
# - `6`：显示 info 及以上
# - `7`：显示 debug 及以上
# - `8`：打印所有内核消息（等价于放开全部控制台输出）
# 这里在进入 VF2 交互 shell 前临时放开到 warn，便于现场看启动/驱动告警；
# 如果 shell 路线退出或被中断，再恢复回 error，避免后续串口日志过多。
dmesg -n 3 >/dev/null 2>&1 || true

if command -v ip >/dev/null 2>&1; then
    ip link set lo up 2>/dev/null || true
elif command -v ifconfig >/dev/null 2>&1; then
    ifconfig lo up 2>/dev/null || true
fi

if [ -x /bin/bash ]; then
    SHELL_BIN=/bin/bash
    SHELL_ARG=
elif [ -x /bin/sh ]; then
    SHELL_BIN=/bin/sh
    SHELL_ARG=
elif [ -x /bin/busybox ]; then
    SHELL_BIN=/bin/busybox
    SHELL_ARG=sh
else
    echo "ERR: no shell found"
    while true; do sleep 1; done
fi

echo "==== VF2 shell ready (arch=$ARCH, shell=$SHELL_BIN) ===="
echo "==== net tools: ip=$(command -v ip 2>/dev/null || echo none) ifconfig=$(command -v ifconfig 2>/dev/null || echo none) udhcpc=$(command -v udhcpc 2>/dev/null || echo none) ===="

cd /root 2>/dev/null || cd /
while true; do
    if [ -n "$SHELL_ARG" ]; then
        "$SHELL_BIN" "$SHELL_ARG" -i
    else
        "$SHELL_BIN" -i
    fi
    echo "#### shell exited, restarting ####"
    sleep 1
done
