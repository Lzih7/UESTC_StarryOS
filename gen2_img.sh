#!/bin/sh
# 解压 2026 决赛公开镜像（sdcard-<arch>-pub.img.gz -> sdcard-<arch>-pub.img）。
# 用于 RUN_TYPE=2（决赛线上，RV SMP=8 MEM=16G / LA SMP=12 MEM=36G）。
# 含完整测试用例（LTP、CAgent、BuildStorm 等），约 15GB/张。
#
# 源文件（放项目根目录）：
#   sdcard-rv-pub.img.gz
#   sdcard-la-pub.img.gz
#
# 产物（arceos/ 下）：
#   arceos/sdcard-rv-pub.img
#   arceos/sdcard-la-pub.img
#
# 用法：
#   ./gen2_img.sh            # 已有 .img 则跳过
#   FORCE=1 ./gen2_img.sh    # 强制重新解压覆盖
set -eu

ROOT_DIR=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
FORCE="${FORCE:-0}"

IMG_DIR="${ROOT_DIR}/arceos"
mkdir -p "${IMG_DIR}"

for arch in rv la; do
    img="${IMG_DIR}/sdcard-${arch}-pub.img"
    gz="${ROOT_DIR}/sdcard-${arch}-pub.img.gz"

    if [ -f "${img}" ] && [ "${FORCE}" != "1" ]; then
        echo "sdcard-${arch}-pub.img already exists, skip (FORCE=1 to overwrite)"
        continue
    fi

    if [ ! -f "${gz}" ]; then
        echo "Missing source: ${gz}" >&2
        exit 1
    fi

    echo "Decompressing sdcard-${arch}-pub.img.gz -> sdcard-${arch}-pub.img (~15GB, please wait)"
    gzip -dc "${gz}" > "${img}"
done

echo "Done:"
echo "  ${IMG_DIR}/sdcard-rv-pub.img"
echo "  ${IMG_DIR}/sdcard-la-pub.img"
