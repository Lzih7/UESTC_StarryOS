#!/bin/sh

set -eu

ROOT_DIR=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
OUT_DIR_INPUT="${1:-$ROOT_DIR}"
OUT_DIR=$(CDPATH= cd -- "$OUT_DIR_INPUT" 2>/dev/null && pwd || true)
FORCE="${FORCE:-0}"
IMG_SIZE_MB="${IMG_SIZE_MB:-256}"
DOCKER_IMAGE="${DOCKER_IMAGE:-zhouzhouyi/os-contest:20260510}"

if [ -z "$OUT_DIR" ]; then
    mkdir -p "$OUT_DIR_INPUT"
    OUT_DIR=$(CDPATH= cd -- "$OUT_DIR_INPUT" && pwd)
fi

RV_SRC="$ROOT_DIR/sdcard-rv.img"
LA_SRC="$ROOT_DIR/sdcard-la.img"
RV_DST="$OUT_DIR/extra_rv.img"
LA_DST="$OUT_DIR/extra_la.img"

ensure_source_images() {
    if [ -f "$RV_SRC" ] && [ -f "$LA_SRC" ]; then
        return
    fi

    echo "缺少源镜像，先执行 make get_img 下载官方测试盘..."
    make -C "$ROOT_DIR" get_img
}

generate_image() {
    src_img="$1"
    dst_img="$2"
    arch="$3"
    loader_name="$4"
    src_name=$(basename "$src_img")
    dst_name=$(basename "$dst_img")

    if [ -f "$dst_img" ] && [ "$FORCE" != "1" ]; then
        echo "$(basename "$dst_img") 已存在，跳过生成: $dst_img"
        echo "如需覆盖，请使用 FORCE=1 bash ./gen_extra_imgs.sh"
        return
    fi

    rm -f "$dst_img"

    docker run --rm -i --platform linux/amd64 \
        -v "$ROOT_DIR:/code" \
        -v "$OUT_DIR:/out" \
        -w /code \
        --privileged \
        "$DOCKER_IMAGE" \
        bash -s -- "/code/$src_name" "/out/$dst_name" "$IMG_SIZE_MB" "$loader_name" "$arch" <<'EOF'
set -eu

src_img="$1"
dst_img="$2"
img_size_mb="$3"
loader_name="$4"
arch="$5"

workdir=$(mktemp -d)
rootfs="$workdir/rootfs"
mkdir -p "$rootfs/musl/lib" "$rootfs/glibc/lib"

# 中文注释：这里只抽取 init.sh 当前启动路径一定会碰到的最小文件集。
# 目标是保证内核能执行 /musl/busybox、完成初始化脚本里的软链接和预热步骤，
# 并在 BOOT_MODE=shell 下稳定进入交互 shell，而不是保留整套测试盘内容。
debugfs -R "dump /musl/busybox $rootfs/musl/busybox" "$src_img" >/dev/null 2>&1
debugfs -R "dump /musl/lib/libc.so $rootfs/musl/lib/libc.so" "$src_img" >/dev/null 2>&1
debugfs -R "dump /glibc/busybox $rootfs/glibc/busybox" "$src_img" >/dev/null 2>&1
debugfs -R "dump /glibc/lib/libc.so.6 $rootfs/glibc/lib/libc.so.6" "$src_img" >/dev/null 2>&1
debugfs -R "dump /glibc/lib/libm.so.6 $rootfs/glibc/lib/libm.so.6" "$src_img" >/dev/null 2>&1
debugfs -R "dump /glibc/lib/$loader_name $rootfs/glibc/lib/$loader_name" "$src_img" >/dev/null 2>&1

chmod 755 "$rootfs/musl/busybox" "$rootfs/musl/lib/libc.so"
chmod 755 "$rootfs/glibc/busybox" "$rootfs/glibc/lib/libc.so.6" "$rootfs/glibc/lib/libm.so.6" "$rootfs/glibc/lib/$loader_name"

dd if=/dev/zero of="$dst_img" bs=1M count="$img_size_mb" status=none
mkfs.ext4 -F -d "$rootfs" -O ^metadata_csum "$dst_img" >/dev/null
rm -rf "$workdir"
EOF

    echo "$(basename "$dst_img") ($arch, ${IMG_SIZE_MB}M) 生成完成: $dst_img"
}

mkdir -p "$OUT_DIR"
ensure_source_images
generate_image "$RV_SRC" "$RV_DST" "riscv64" "ld-linux-riscv64-lp64d.so.1"
generate_image "$LA_SRC" "$LA_DST" "loongarch64" "ld-linux-loongarch-lp64d.so.1"

echo "全部完成。"
