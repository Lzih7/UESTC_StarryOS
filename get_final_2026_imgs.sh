#!/bin/sh
# 解压 2026 官方发布的比赛镜像（sdcard-<arch>-pub.img.gz → sdcard-<arch>-pub.img）。
# 这是 2026 决赛的原始镜像（CAAgent / BuildStorm 等用），约 15GB/张。
#
# 用法：
#   ./get_final_2026_imgs.sh            # 已有 .img 则跳过
#   FORCE=1 ./get_final_2026_imgs.sh    # 强制从 .gz 重新解压覆盖
set -eu

ROOT_DIR=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
FORCE="${FORCE:-0}"

for arch in rv la; do
	img="$ROOT_DIR/sdcard-$arch-pub.img"
	gz="$ROOT_DIR/sdcard-$arch-pub.img.gz"

	if [ -f "$img" ] && [ "$FORCE" != "1" ]; then
		echo "sdcard-$arch-pub.img 已存在，跳过（FORCE=1 可强制重新解压）"
		continue
	fi

	if [ ! -f "$gz" ]; then
		echo "缺少 2026 镜像源: $gz" >&2
		exit 1
	fi

	echo "解压 $gz -> $img（约 15GB，请耐心等待）"
	gzip -dc "$gz" > "$img"
done

echo "完成："
echo "  $ROOT_DIR/sdcard-rv-pub.img"
echo "  $ROOT_DIR/sdcard-la-pub.img"
