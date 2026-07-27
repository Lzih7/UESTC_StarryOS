#!/bin/sh
# 解压 2025 现场赛 Alpine Linux 镜像
# (alpine-linux-<arch>-ext4fs.img.xz -> arceos/alpine-linux-<arch>-ext4fs.img)
#
# 用法：
#   ./gen_2025_onsite_img.sh            # 已有 .img 则跳过
#   FORCE=1 ./gen_2025_onsite_img.sh    # 强制从 .xz 重新解压覆盖
set -eu

ROOT_DIR=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
FORCE="${FORCE:-0}"

IMG_DIR="${ROOT_DIR}/arceos"
mkdir -p "${IMG_DIR}"

for arch in riscv64 loongarch64; do
	img="${IMG_DIR}/alpine-linux-${arch}-ext4fs.img"
	xz="${ROOT_DIR}/alpine-linux-${arch}-ext4fs.img.xz"

	if [ -f "${img}" ] && [ "${FORCE}" != "1" ]; then
		echo "alpine-linux-${arch}-ext4fs.img already exists, skip (FORCE=1 to overwrite)"
		continue
	fi

	if [ ! -f "${xz}" ]; then
		echo "Missing source: ${xz}" >&2
		exit 1
	fi

	echo "Extracting ${xz} -> ${img}"
	xz -dc "${xz}" > "${img}"
done

echo "Done:"
echo "  ${IMG_DIR}/alpine-linux-riscv64-ext4fs.img"
echo "  ${IMG_DIR}/alpine-linux-loongarch64-ext4fs.img"
