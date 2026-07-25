#!/bin/sh
# 解压 2026 官方发布的比赛镜像（sdcard-<arch>-pub.img.gz -> sdcard-<arch>-pub.img）。
# 这是 2026 决赛的原始镜像（CAAgent / BuildStorm 等用），约 15GB/张。
#
# 用法：
#   ./get_final_2026_imgs.sh            # 已有 .img 则跳过
#   FORCE=1 ./get_final_2026_imgs.sh    # 强制从 .gz 重新解压覆盖
set -eu

ROOT_DIR=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
FORCE="${FORCE:-0}"

IMG_DIR="${ROOT_DIR}/arceos"
mkdir -p "${IMG_DIR}"

# // la 
for arch in rv; do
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

	echo "Extracting ${gz} -> ${img} (~15GB, please wait)"
	gzip -dc "${gz}" > "${img}"
done

echo "Done:"
echo "  ${IMG_DIR}/sdcard-rv-pub.img"
echo "  ${IMG_DIR}/sdcard-la-pub.img"
