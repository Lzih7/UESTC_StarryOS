#!/bin/sh
# 解压 2026 决赛现场 Alpine Linux 镜像（.xz -> .img）。
# 用于 RUN_TYPE=3（决赛现场，RV SMP=8 MEM=16G / LA SMP=12 MEM=36G）。
#
# 源文件（项目根目录）：
#   alpine-linux-riscv64-ext4fs.img.xz
#   alpine-linux-loongarch64-ext4fs.img.xz
#
# 产物（arceos/ 下）：
#   arceos/alpine-linux-riscv64-ext4fs.img      (~690MB)
#   arceos/alpine-linux-loongarch64-ext4fs.img   (~690MB)
#
# 用法：
#   ./gen3_img.sh            # 已有 .img 则跳过
#   FORCE=1 ./gen3_img.sh    # 强制重新解压覆盖
set -eu

ROOT_DIR=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
FORCE="${FORCE:-0}"

IMG_DIR="${ROOT_DIR}/arceos"
mkdir -p "${IMG_DIR}"

for arch in rv la; do
    case "$arch" in
        rv) img="${IMG_DIR}/alpine-linux-riscv64-ext4fs.img"
            xz="${ROOT_DIR}/alpine-linux-riscv64-ext4fs.img.xz" ;;
        la) img="${IMG_DIR}/alpine-linux-loongarch64-ext4fs.img"
            xz="${ROOT_DIR}/alpine-linux-loongarch64-ext4fs.img.xz" ;;
    esac

    if [ -f "${img}" ] && [ "${FORCE}" != "1" ]; then
        echo "alpine-linux-${arch}-ext4fs.img already exists, skip (FORCE=1 to overwrite)"
        continue
    fi

    if [ ! -f "${xz}" ]; then
        echo "Missing source: ${xz}" >&2
        exit 1
    fi

    echo "Decompressing ${xz##*/} -> ${img##*/} (~690MB)"
    xz -dc "${xz}" > "${img}"
done

echo "Done:"
echo "  ${IMG_DIR}/alpine-linux-riscv64-ext4fs.img"
echo "  ${IMG_DIR}/alpine-linux-loongarch64-ext4fs.img"
