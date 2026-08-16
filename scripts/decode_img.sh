#!/bin/bash
# scripts/decode_img.sh
#
# 解开 ext4 镜像到 img_decode/<镜像名>/ 下，方便查看和修改内容。
#
# 用法:
#   ./scripts/decode_img.sh <img_path>
#
# 示例:
#   ./scripts/decode_img.sh arceos/alpine-linux-riscv64-ext4fs.img
#   ./scripts/decode_img.sh arceos/sdcard-rv-pub.img
#   ./scripts/decode_img.sh arceos/sdcard-rv-toolchain.img
#
# 产物路径: img_decode/<镜像名(不含扩展名)>/
# 例如 arceos/alpine-linux-riscv64-ext4fs.img -> img_decode/alpine-linux-riscv64-ext4fs/
#
# 依赖: docker (因为需要 mount ext4，macOS 原生不支持)

set -euo pipefail

if [ $# -lt 1 ]; then
    echo "用法: $0 <img_path>"
    echo "示例:"
    echo "  $0 arceos/alpine-linux-riscv64-ext4fs.img"
    echo "  $0 arceos/sdcard-rv-pub.img"
    exit 1
fi

IMG_PATH="$1"
IMG_ABSPATH="$(cd "$(dirname "$IMG_PATH")" && pwd)/$(basename "$IMG_PATH")"

if [ ! -f "$IMG_ABSPATH" ]; then
    echo "ERR: 镜像不存在: $IMG_ABSPATH" >&2
    exit 1
fi

# 镜像名（不含 .img 后缀），作为解压目录名
IMG_NAME="$(basename "$IMG_ABSPATH")"
case "$IMG_NAME" in
    *.img)       BASE_NAME="${IMG_NAME%.img}" ;;
    *.img.gz)    BASE_NAME="${IMG_NAME%.img.gz}" ;;
    *.img.xz)    BASE_NAME="${IMG_NAME%.img.xz}" ;;
    *)           BASE_NAME="$IMG_NAME" ;;
esac

PROJECT_ROOT="$(cd "$(dirname "$0")/.." && pwd)"
DECODE_ROOT="$PROJECT_ROOT/img_decode"
DEST_DIR="$DECODE_ROOT/$BASE_NAME"

echo "=========================================="
echo " 解开 ext4 镜像"
echo "=========================================="
echo "  源镜像 : $IMG_ABSPATH ($(du -h "$IMG_ABSPATH" | cut -f1))"
echo "  目标   : $DEST_DIR"
echo "=========================================="
echo

# 如果目录已存在，先清理
if [ -d "$DEST_DIR" ]; then
    echo "-- 目录已存在，清理旧内容: $DEST_DIR"
    sudo rm -rf "$DEST_DIR"
fi
mkdir -p "$DEST_DIR"

# 用 docker 挂载镜像并 cp 出来
# macOS 原生不支持 ext4，必须借助 docker (linux container) 的 loop mount
echo "-- 通过 Docker 挂载镜像并复制内容..."
docker run --rm --platform linux/amd64 \
    -v "$IMG_ABSPATH:/src.img:ro" \
    -v "$DEST_DIR:/dst" \
    --privileged \
    zhouzhouyi/os-contest:20260510 \
    bash -c "
        set -uo pipefail
        mkdir -p /mnt/src
        mount -o loop,ro /src.img /mnt/src
        echo '-- 镜像挂载成功，开始复制...'
        # 用 tar 流复制，避免 cp 遇到特殊目录/符号链接报错中断
        # --no-recursion + -T- 用 stream 方式，避开 /proc /sys 等特殊目录
        cd /mnt/src
        tar -cf - --exclude=proc --exclude=sys --exclude=dev \
                  --exclude=run --exclude=tmp --warning=no-file-changed . 2>/dev/null | \
            tar -xf - -C /dst --no-same-owner 2>/dev/null || true
        sync
        umount /mnt/src 2>/dev/null || true
        echo '-- 复制完成'
        echo '-- 文件统计:'
        du -sh /dst 2>/dev/null || true
        find /dst -type f 2>/dev/null | wc -l | xargs -I{} echo '   文件数: {}'
        find /dst -type d 2>/dev/null | wc -l | xargs -I{} echo '   目录数: {}'
    "

# 修正所有者（docker cp 出来是 root，mac 上改回当前用户）
echo
echo "-- 修正文件所有者..."
sudo chown -R "\$(id -u):\$(id -g)" "$DEST_DIR" 2>/dev/null || true

echo
echo "=========================================="
echo " ✅ 完成"
echo "=========================================="
echo " 解压目录: $DEST_DIR"
echo
echo " 内容预览:"
ls -lah "$DEST_DIR" | head -20
echo
echo " 提示: img_decode/ 已在 .gitignore 中"
