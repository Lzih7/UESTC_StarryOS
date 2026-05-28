#!/bin/bash
set -e

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
BASE_DIR="$(dirname "$SCRIPT_DIR")"
WORK_DIR="$SCRIPT_DIR/rv"

cleanup_work_dir() {
    local dir="$1"
    local stale_dir

    if [ ! -e "$dir" ]; then
        return 0
    fi

    # 中文注释：先走一次正常递归删除；大多数情况下这里就能清干净。
    rm -rf "$dir" 2>/dev/null || true
    if [ ! -e "$dir" ]; then
        return 0
    fi

    # 中文注释：mac 上有时会在删除过程中瞬时回写 `.DS_Store`，
    # 导致目录被判定为“非空”。这里先把旧目录改名挪走，保证原路径立刻可重建。
    stale_dir="${dir}.stale.$(date +%s).$$"
    mv "$dir" "$stale_dir"

    # 中文注释：旧目录删除失败不影响本次运行，只把告警打印出来，避免脚本卡死在清理阶段。
    rm -rf "$stale_dir" 2>/dev/null || true
    if [ -e "$stale_dir" ]; then
        echo "Warning: failed to fully delete stale work dir: $stale_dir"
    fi
}

# Detect platform
if [[ "$OSTYPE" == "darwin"* ]]; then
    PLATFORM="mac"
elif grep -q Microsoft /proc/version 2>/dev/null; then
    PLATFORM="wsl"
else
    PLATFORM="linux"
fi

echo "=== Detected platform: $PLATFORM ==="

echo "=== Step 1: Remove existing rv directory ==="
cleanup_work_dir "$WORK_DIR"

echo "=== Step 2: Create and enter rv directory ==="
mkdir -p "$WORK_DIR"
cd "$WORK_DIR"

echo "=== Step 3: Clone repository ==="
git clone https://codeup.aliyun.com/68d14676f3eec50950f5181e/uestc-starry-os.git
cd uestc-starry-os
git checkout master

echo "=== Step 4: Copy sdcard-rv.img (4GB, please wait...) ==="
echo "Source: $BASE_DIR/sdcard-rv.img"
echo "Dest:   $(pwd)/sdcard-rv.img"
rsync -ah --progress "$BASE_DIR/sdcard-rv.img" .

echo "=== Step 5: Run make rv in Docker ==="
docker run --rm --platform linux/amd64 \
    -v "$(pwd)":/code \
    -w /code \
    --privileged \
    zhouzhouyi/os-contest:20260104 \
    bash -c "make rv 2>&1" | tee ../../rv.log

echo "=== Done ==="
