#!/bin/sh
# 解压 2026 初赛基础镜像（sdcard-<arch>.img.xz -> sdcard-<arch>.img）。
# 用于 RUN_TYPE=1（初赛，SMP=1 MEM=1G）。
#
# 源文件（放项目根目录）：
#   sdcard-rv.img.xz
#   sdcard-la.img.xz
#
# 产物（arceos/ 下）：
#   arceos/sdcard-rv.img
#   arceos/sdcard-la.img
#
# 用法：
#   ./gen1_img.sh            # 已有 .img 则跳过
#   FORCE=1 ./gen1_img.sh    # 强制重新解压覆盖
set -eu

ROOT_DIR=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
FORCE="${FORCE:-0}"

IMG_DIR="${ROOT_DIR}/arceos"
mkdir -p "${IMG_DIR}"

for arch in rv la; do
    img="${IMG_DIR}/sdcard-${arch}.img"
    xz="${ROOT_DIR}/sdcard-${arch}.img.xz"

    if [ -f "${img}" ] && [ "${FORCE}" != "1" ]; then
        echo "sdcard-${arch}.img already exists, skip (FORCE=1 to overwrite)"
        continue
    fi

    if [ ! -f "${xz}" ]; then
        echo "Missing source: ${xz}" >&2
        exit 1
    fi

    echo "Decompressing sdcard-${arch}.img.xz -> sdcard-${arch}.img"
    xz -dc "${xz}" > "${img}"
done

echo "Done:"
echo "  ${IMG_DIR}/sdcard-rv.img"
echo "  ${IMG_DIR}/sdcard-la.img"
