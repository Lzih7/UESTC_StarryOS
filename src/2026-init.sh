#!/bin/sh
# 2026-init.sh —— 默认交互 shell init
#
# 适配随仓库打包的比赛测试盘（/musl + /glibc 布局，初始没有 /bin、/etc），
# 同时兼容 2025 现场 Alpine 盘（/bin/busybox 的 FHS 布局）。
# 内核通过运行时探测到的 busybox 以 `sh -c` 方式执行本脚本。
#
# 目标：用最小代价搭好一个可用的交互 shell 环境（标准命令、动态库、
# DNS/账户/终端），然后进入"退出即重启"的 shell 循环。
# 本脚本不跑 LTP/other 测试；需要跑比赛测试请改用 INIT_SH=init.sh。

# 1) 选一个可用的 busybox。脚本启动时 PATH 里还没有任何 applet，
#    所以引导阶段必须用绝对路径显式调用 busybox（与比赛 init.sh 一致）。
if [ -x /bin/busybox ]; then
    BB=/bin/busybox
elif [ -x /musl/busybox ]; then
    BB=/musl/busybox
else
    BB=/glibc/busybox
fi
"$BB" mkdir -p /bin
"$BB" --install -s /bin
export PATH=/bin

# 2) 比赛盘布局：把 musl/glibc 的动态库链接到 /lib，
#    方便在 shell 里手动跑 musl/glibc 编译的程序。
#    （Alpine 盘自带 /lib，这里整体跳过。）
if [ -d /musl ] || [ -d /glibc ]; then
    mkdir -p /lib
    ln -sf /glibc/lib/libc.so.6     /lib/libc.so.6     2>/dev/null || true
    ln -sf /glibc/lib/libm.so.6     /lib/libm.so.6     2>/dev/null || true
    ln -sf /glibc/lib/libc.so.6     /lib/libc.so       2>/dev/null || true
    ln -sf /glibc/lib/libm.so.6     /lib/libm.so       2>/dev/null || true
    ln -sf /glibc/lib/libgcc_s.so.1 /lib/libgcc_s.so.1 2>/dev/null || true
    case "$ARCH" in
        loongarch64)
            ln -sf /musl/lib/libc.so /lib/ld-musl-loongarch-lp64d.so.1 2>/dev/null || true
            ln -sf /glibc/lib/ld-linux-loongarch-lp64d.so.1 /lib/ld-linux-loongarch-lp64d.so.1 2>/dev/null || true
            ;;
        riscv64)
            ln -sf /musl/lib/libc.so /lib/ld-musl-riscv64.so.1    2>/dev/null || true
            ln -sf /musl/lib/libc.so /lib/ld-musl-riscv64-sf.so.1 2>/dev/null || true
            ln -sf /glibc/lib/ld-linux-riscv64-lp64d.so.1 /lib/ld-linux-riscv64-lp64d.so.1 2>/dev/null || true
            ;;
    esac
    ln -sf /lib /lib64 2>/dev/null || true
    mkdir -p /usr
    ln -sf /lib /usr/lib64 2>/dev/null || true
fi

# 3) 最小 /etc：DNS、hosts、账户
mkdir -p /etc
# QEMU user-net 内建 DNS 代理是 10.0.2.3；比赛盘里没有 /etc/resolv.conf 时，
# busybox 的域名解析会直接退化成 bad address。
cat >/etc/resolv.conf <<'EOF'
nameserver 10.0.2.3
EOF
cat >/etc/hosts <<'EOF'
127.0.0.1 localhost
EOF
cat >/etc/passwd <<'EOF'
root:x:0:0:root:/root:/bin/sh
EOF
cat >/etc/group <<'EOF'
root:x:0:
users:x:100:
EOF

# 4) 终端与工作目录
export TERM="${TERM:-xterm-256color}"
export LINES="${LINES:-48}"
export COLUMNS="${COLUMNS:-120}"
export HOME=/root
export GIT_SSL_NO_VERIFY=1
mkdir -p /root /tmp /var/tmp

# 5) 预热 glibc 运行时：首次 exec 冷加载 ld-linux/libc 明显偏慢，
#    先 fault 进 page cache，后续手动跑程序走热路径。
[ -x /glibc/busybox ] && /glibc/busybox true 2>/dev/null || true

# 6) BOOT_MODE=test 时给个明确提示：本脚本只负责 shell，不跑比赛测试。
if [ "${BOOT_MODE:-}" = "test" ]; then
    echo "#### BOOT_MODE=test 但 INIT_SH=2026-init.sh 只进 shell；跑比赛测试请用 INIT_SH=init.sh ####"
fi

echo "==== interactive shell ready (ARCH=${ARCH:-?}) ===="

# 7) 交互 shell 循环：用户 exit 后自动重启，避免 init 退出导致停机
while true; do
    /bin/sh -i
    echo "#### shell exited, restarting ####"
    sleep 1
done
