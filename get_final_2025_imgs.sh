#!/bin/sh
# 下载 2025 现场比赛镜像（Alpine Linux ext4），解压到 arceos/ 目录下。
# 产物：
#   arceos/alpine-linux-loongarch64-ext4fs.img
#   arceos/alpine-linux-riscv64-ext4fs.img
set -eu

ROOT_DIR=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
OUT_DIR="$ROOT_DIR/arceos"
FORCE="${FORCE:-0}"
mkdir -p "$OUT_DIR"

RV_URL="https://github.com/oscomp/testsuits-for-oskernel/releases/download/on-site-final-2025-rv64-fs/alpine-linux-riscv64-ext4fs.img.xz"
LA_URL="https://github.com/oscomp/testsuits-for-oskernel/releases/download/on-site-final-2025-la64-fs/alpine-linux-loongarch64-ext4fs.img.xz"

download_and_extract() {
	url="$1"
	xz_name=$(basename "$url")
	img_name="${xz_name%.xz}"
	dst="$OUT_DIR/$img_name"
	xz_path="$OUT_DIR/$xz_name"
	tmp_dst="$dst.tmp"

	if [ -f "$dst" ]; then
		if [ "$FORCE" = "1" ]; then
			echo "FORCE=1，覆盖已有镜像: $dst"
			rm -f "$dst"
		else
			echo "已存在，跳过: $dst"
			echo "如需重新解压覆盖，使用 FORCE=1。"
			return
		fi
	fi

	if [ ! -f "$xz_path" ]; then
		echo "下载 $xz_name ..."
		curl -L "$url" -o "$xz_path"
	else
		echo "已下载，直接解压: $xz_path"
	fi

	echo "解压到 $dst ..."
	# 中文注释：保留本地 `.xz`，这样后续 `FORCE=1` 时可以直接重新解压，
	# 不需要再走一遍下载。
	rm -f "$tmp_dst"
	xz -dc "$xz_path" > "$tmp_dst"
	mv "$tmp_dst" "$dst"

	echo "完成: $dst"
}

download_and_extract "$RV_URL"
download_and_extract "$LA_URL"

echo "全部完成。"
echo "镜像位置："
echo "  $OUT_DIR/alpine-linux-riscv64-ext4fs.img"
echo "  $OUT_DIR/alpine-linux-loongarch64-ext4fs.img"
