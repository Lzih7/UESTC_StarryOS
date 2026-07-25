#!/bin/sh
# 容器内执行：从官方测试盘抽取最小 rootfs，生成精简的 extra 镜像。
# 参数通过环境变量传入：SRC_IMG / DST_IMG / IMG_SIZE_MB / LOADER_NAME
set -eu

: "${SRC_IMG:?SRC_IMG 未设置}"
: "${DST_IMG:?DST_IMG 未设置}"
: "${IMG_SIZE_MB:?IMG_SIZE_MB 未设置}"
: "${LOADER_NAME:?LOADER_NAME 未设置}"

workdir=$(mktemp -d)
rootfs="$workdir/rootfs"
mkdir -p "$rootfs/musl/lib" "$rootfs/glibc/lib"

# 这里只抽取 init.sh 当前启动路径一定会碰到的最小文件集。
# 目标是保证内核能执行 /musl/busybox、完成初始化脚本里的软链接和预热步骤，
# 并在 BOOT_MODE=shell 下稳定进入交互 shell，而不是保留整套测试盘内容。
dump() { debugfs -R "dump $1 $2" "$SRC_IMG" >/dev/null 2>&1; }
dump /musl/busybox              "$rootfs/musl/busybox"
dump /musl/lib/libc.so         "$rootfs/musl/lib/libc.so"
dump /glibc/busybox            "$rootfs/glibc/busybox"
dump /glibc/lib/libc.so.6      "$rootfs/glibc/lib/libc.so.6"
dump /glibc/lib/libm.so.6      "$rootfs/glibc/lib/libm.so.6"
dump "/glibc/lib/$LOADER_NAME" "$rootfs/glibc/lib/$LOADER_NAME"

chmod 755 "$rootfs"/musl/* "$rootfs"/musl/lib/* \
          "$rootfs"/glibc/* "$rootfs"/glibc/lib/*

# 把 extra/ 下属于本架构的二进制（文件名以 -rv / -la 结尾）拷进镜像根目录。
# 静态链接，不依赖 rootfs 里的 loader/libc，丢到根下即可直接运行，如 /hello-rv。
case "${ARCH:-}" in
    riscv64)     bin_suffix=rv ;;
    loongarch64) bin_suffix=la ;;
    *)           bin_suffix= ;;
esac
if [ -n "$bin_suffix" ]; then
    found=0
    for f in /code/extra/*-"$bin_suffix"; do
        [ -f "$f" ] || continue
        cp "$f" "$rootfs/$(basename "$f")"
        chmod 755 "$rootfs/$(basename "$f")"
        found=1
    done
    [ "$found" = 1 ] || echo "提示: /code/extra 下未找到 *-$bin_suffix 二进制，跳过拷贝"
fi

dd if=/dev/zero of="$DST_IMG" bs=1M count="$IMG_SIZE_MB" status=none
mkfs.ext4 -F -d "$rootfs" -O ^metadata_csum "$DST_IMG" >/dev/null
rm -rf "$workdir"
