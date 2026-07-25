#!/bin/sh

set -eu

ROOT_DIR=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
# 中文注释：默认输出到 arceos/ 目录。docker 的工作目录挂 /code，
# QEMU 也从 arceos/ 下找盘（DISK_IMG 默认 disk.img），extra*.img 放这里
# 方便直接用 DISK_IMG=arceos/extra_rv.img 启动，无需额外复制。
OUT_DIR_INPUT="${1:-$ROOT_DIR/arceos}"
OUT_DIR=$(CDPATH= cd -- "$OUT_DIR_INPUT" 2>/dev/null && pwd || true)
# 默认覆盖已存在的镜像（原来有就覆盖）
FORCE="${FORCE:-1}"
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

    docker run --rm --platform linux/amd64 \
        -v "$ROOT_DIR:/code" \
        -v "$OUT_DIR:/out" \
        -w /code \
        --privileged \
        -e SRC_IMG="/code/$src_name" \
        -e DST_IMG="/out/$dst_name" \
        -e IMG_SIZE_MB="$IMG_SIZE_MB" \
        -e LOADER_NAME="$loader_name" \
        -e ARCH="$arch" \
        "$DOCKER_IMAGE" \
        sh /code/scripts/build_extra_img.sh

    echo "$(basename "$dst_img") ($arch, ${IMG_SIZE_MB}M) 生成完成: $dst_img"
}

mkdir -p "$OUT_DIR"
ensure_source_images
generate_image "$RV_SRC" "$RV_DST" "riscv64" "ld-linux-riscv64-lp64d.so.1"
generate_image "$LA_SRC" "$LA_DST" "loongarch64" "ld-linux-loongarch-lp64d.so.1"

echo "全部完成。"
