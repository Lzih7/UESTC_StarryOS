#!/bin/bash
set -e
cd "$(dirname "$0")"

# 确保 rustup cargo 优先于 homebrew cargo
export PATH="$HOME/.cargo/bin:$PATH"

RUN_TYPE="${RUN_TYPE:-4}"
CMD="${1:-all}"   # build | run | all（默认 all = build + run）
QEMU_BUILD_DIR="${QEMU_BUILD_DIR:-/Users/liubin/tool/qemu-10.0.2/build}"

# ─── 架构选择 ─────────────────────────────
ARCH="${ARCH:-riscv64}"
case "$ARCH" in
    rv) ARCH="riscv64" ;;
    la) ARCH="loongarch64" ;;
esac

case "$ARCH" in
    riscv64)
        BIN_SUFFIX="_riscv64-qemu-virt.bin"
        BUILD_TARGET="rv_build"
        QEMU_ARGS="BUS=mmio"
        LOCAL_QEMU="${LOCAL_QEMU_RISCV64:-$QEMU_BUILD_DIR/qemu-system-riscv64-unsigned}"
        QEMU_FALLBACK="qemu-system-riscv64"
        ;;
    loongarch64)
        BIN_SUFFIX="_loongarch64-qemu-virt.bin"
        BUILD_TARGET="la_build"
        QEMU_ARGS=""
        LOCAL_QEMU="${LOCAL_QEMU_LOONGARCH64:-$QEMU_BUILD_DIR/qemu-system-loongarch64-unsigned}"
        QEMU_FALLBACK="qemu-system-loongarch64"
        ;;
    *)
        echo "错误: 不支持的 ARCH=$ARCH (期望 riscv64/loongarch64 或 rv/la)"
        exit 1
        ;;
esac

# 本地编译的 QEMU 10.0.2（优先于系统版本）
if [ -x "$LOCAL_QEMU" ]; then
    QEMU_BIN="$LOCAL_QEMU"
else
    QEMU_BIN="$QEMU_FALLBACK"
fi

case "$RUN_TYPE" in
    1|2|3|4) ;;
    *) echo "错误: 不支持的 RUN_TYPE=$RUN_TYPE (期望 1/2/3/4)"; exit 1 ;;
esac

# 把 Docker 构建产物 code_*.bin / code_*.elf symlink 到宿主期望名。
# riscv64 的 justrun 加载 .bin，loongarch64 加载 .elf，两个都补齐。
ensure_kernel_symlinks() {
    local bin_base="${BIN_SUFFIX%.bin}"
    local host_base
    host_base="$(basename "$PWD")"
    local src dst ext
    for ext in bin elf; do
        src="code${bin_base}.${ext}"
        dst="${host_base}${bin_base}.${ext}"
        if [ -f "$src" ]; then
            ln -sf "$src" "$dst"
            echo "  symlink: $src -> $dst"
        fi
    done
}

# ─── build：Docker 内构建内核 ─────────────────────────────
cmd_build() {
    LOG="${LOG:-warn}"
    DOCKER_IMG="${DOCKER_IMG:-zhouzhouyi/os-contest:20260510}"
    echo "=== Docker 构建内核 ==="
    echo "  ARCH: $ARCH   RUN_TYPE: $RUN_TYPE   LOG: $LOG"
    echo ""
    docker run --rm --platform linux/amd64 \
        -v "$PWD":/code -w /code \
        --privileged --shm-size=8g \
        "$DOCKER_IMG" \
        make "$BUILD_TARGET" RUN_TYPE="$RUN_TYPE" LOG="$LOG"
    ensure_kernel_symlinks
    echo "=== 构建完成，运行 ./local.sh (或 ./local.sh run) 启动 QEMU ==="
}

# ─── run：本地 QEMU 运行已构建的内核 ──────────────────────
cmd_run() {
    # RUN_TYPE → SMP/MEM/启动盘（可用 SMP=/MEM=/DISK_IMG= 覆盖）
    case "$ARCH:$RUN_TYPE" in
        riscv64:1|riscv64:4) SMP="${SMP:-1}"; MEM="${MEM:-1G}"; DISK_IMG_DEFAULT="arceos/sdcard-rv.img" ;;
        riscv64:2)      SMP="${SMP:-8}";  MEM="${MEM:-16G}"; DISK_IMG_DEFAULT="arceos/sdcard-rv-pub.img" ;;
        riscv64:3)      SMP="${SMP:-1}";  MEM="${MEM:-1G}"; DISK_IMG_DEFAULT="arceos/alpine-linux-riscv64-ext4fs.img" ;;
        loongarch64:1|loongarch64:4) SMP="${SMP:-1}"; MEM="${MEM:-1G}"; DISK_IMG_DEFAULT="arceos/sdcard-la.img" ;;
        loongarch64:2)  SMP="${SMP:-12}"; MEM="${MEM:-36G}"; DISK_IMG_DEFAULT="arceos/sdcard-la-pub.img" ;;
        loongarch64:3)  SMP="${SMP:-1}";  MEM="${MEM:-1G}"; DISK_IMG_DEFAULT="arceos/alpine-linux-loongarch64-ext4fs.img" ;;
        *) echo "错误: 不支持的 ARCH/RUN_TYPE 组合: $ARCH / $RUN_TYPE"; exit 1 ;;
    esac
    HOSTFWD="${HOSTFWD:-5555}"

    ensure_kernel_symlinks

    # 检测内核
    REAL_BIN=$(ls -t *$BIN_SUFFIX 2>/dev/null | head -1)
    if [ -z "$REAL_BIN" ]; then
        echo "错误: 找不到内核文件 *$BIN_SUFFIX，请先 ./local.sh build"
        exit 1
    fi
    EXPECTED_BIN="$(basename "$PWD")$BIN_SUFFIX"
    if [ "$REAL_BIN" != "$EXPECTED_BIN" ]; then
        ln -sf "$REAL_BIN" "$EXPECTED_BIN"
        echo "  symlink: $REAL_BIN -> $EXPECTED_BIN"
    fi

    # 检测磁盘（不存在即报错）
    DISK_IMG="${DISK_IMG:-$DISK_IMG_DEFAULT}"
    if [ ! -f "$DISK_IMG" ]; then
        echo "错误: 找不到磁盘镜像 $DISK_IMG，请设置 DISK_IMG=/path/to/rootfs.img"
        exit 1
    fi
    DISK_IMG="$(cd "$(dirname "$DISK_IMG")" && pwd)/$(basename "$DISK_IMG")"

    echo "============================================"
    echo "  内核: $REAL_BIN"
    echo "  ARCH: $ARCH   RUN_TYPE: $RUN_TYPE"
    echo "  磁盘: $DISK_IMG"
    echo "  内存: $MEM   SMP: $SMP"
    echo "  QEMU: $QEMU_BIN"
    echo "  转发: host ${HOSTFWD} -> guest 5555"
    echo "  快照: ${SNAPSHOT:-y}"
    echo "============================================"

    make -C arceos justrun \
        ARCH="$ARCH" \
        MODE="${MODE:-release}" \
        LOG="${LOG:-warn}" \
        SMP="${SMP}" \
        MEM="${MEM}" \
        FEATURES="${FEATURES:-net,fs,page-alloc-64g,smp,rtc}" \
        BLK=y \
        NET=y \
        $QEMU_ARGS \
        A="$PWD" \
        NO_AXSTD=y \
        AX_LIB=axfeat \
        DISK_IMG="$DISK_IMG" \
        HOSTFWD="${HOSTFWD}" \
        ACCEL="${ACCEL:-}" \
        SNAPSHOT="${SNAPSHOT:-y}" \
        QEMU_LOG="${QEMU_LOG:-n}" \
        QEMU="$QEMU_BIN" || RC=$?
    RC=${RC:-0}
    echo ""
    echo "=== QEMU 已退出 (code=$RC) ==="
    show_usage
}

show_usage() {
    cat <<'EOF'
用法: ./local.sh [build|run|all]   (默认 all = build + run)
  build  仅 Docker 构建内核
  run    仅运行已构建的内核
  all    build + run
环境变量:
  ARCH      riscv64/loongarch64（也接受 rv/la，默认 riscv64）
  RUN_TYPE  1=初赛 / 2=决赛线上 / 3=决赛现场 / 4=交互式 shell（默认 4）
  LOG       off/warn/info/debug/trace       (默认 warn)
  HOSTFWD   宿主机转发端口，映射到 guest 5555（默认 5555）
  SMP / MEM / DISK_IMG   覆盖 RUN_TYPE 预设（仅影响 run）
示例:
  ./local.sh                                  # build + run（交互式 shell）
  ARCH=loongarch64 ./local.sh build           # 仅构建 loongarch64
  RUN_TYPE=1 ./local.sh                       # build + run（初赛）
  HOSTFWD=5557 ARCH=loongarch64 ./local.sh run  # 并行跑第二个 QEMU
  ./local.sh run                              # 只运行已构建的内核
EOF
}

case "$CMD" in
    build) cmd_build ;;
    run)   cmd_run ;;
    all)   cmd_build; cmd_run ;;
    *) show_usage; exit 1 ;;
esac
