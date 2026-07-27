#!/usr/bin/env bash

set -euo pipefail

# 中文注释：这个脚本走“单卡全自动”流程：
# 1. 检测 VF2 的整张 SD 卡；
# 2. 用 docker 执行 `make rv_vf2_build LOG=info`；
# 3. 自动把整张卡重分区成：
#    - p1: FAT32，给 U-Boot 放内核
#    - p2: rootfs 分区，直接写入 extra_rv.img
# 4. 最后自动 eject 整张卡。

ROOT_DIR="$(cd "$(dirname "$0")" && pwd)"
DOCKER_IMAGE="${DOCKER_IMAGE:-zhouzhouyi/os-contest:20260510}"
VF2_SD_LABEL="${VF2_SD_LABEL:-VF2BOOT}"
VF2_ROOTFS_LABEL="${VF2_ROOTFS_LABEL:-ROOTFS}"
VF2_BOOT_SIZE="${VF2_BOOT_SIZE:-512M}"
LOG_LEVEL="${LOG:-info}"

KERNEL_FILE="${ROOT_DIR}/kernel-rv-vf2"
RAW_BIN_FILE="${ROOT_DIR}/code_riscv64-starfive-vf2.bin"
ROOTFS_IMG="${ROOT_DIR}/extra_rv.img"

need_cmd() {
    if ! command -v "$1" >/dev/null 2>&1; then
        echo "缺少命令: $1"
        exit 1
    fi
}

find_sd_partition() {
    # 中文注释：优先按卷标匹配，避免把别的可移动盘误当成 VF2 启动卡。
    diskutil list external physical 2>/dev/null | awk -v label="$VF2_SD_LABEL" '
        $0 ~ label { print $NF; exit }
    '
}

find_external_disks() {
    diskutil list external physical 2>/dev/null | awk '/^\/dev\/disk/ { print $1 }'
}

get_mount_point() {
    local dev="$1"
    diskutil info "$dev" 2>/dev/null | awk -F': *' '/Mount Point/ { print $2; exit }'
}

get_whole_disk() {
    local dev="$1"
    diskutil info "$dev" 2>/dev/null | awk -F': *' '/Part of Whole/ { print $2; exit }'
}

force_unmount_whole_disk() {
    local disk="$1"
    local try

    # 中文注释：macOS 里的 mdsync/Spotlight 可能会瞬间重新占用分区，
    # 这里在 dd 前直接强制卸载整张卡，并做几次短重试，把干扰项先清干净。
    for try in 1 2 3; do
        if sudo diskutil unmountDisk force "$disk" >/dev/null 2>&1; then
            return 0
        fi
        sleep 1
    done

    echo "无法强制卸载整张 SD 卡: ${disk}"
    return 1
}

need_cmd docker
need_cmd diskutil
need_cmd sudo

if [ ! -f "${ROOTFS_IMG}" ]; then
    echo "未找到 rootfs 镜像: ${ROOTFS_IMG}"
    echo "请先生成 extra_rv.img，再重新执行本脚本。"
    exit 1
fi

SD_PARTITION="$(find_sd_partition || true)"
WHOLE_DISK=""

if [ -n "${SD_PARTITION}" ]; then
    if [[ "${SD_PARTITION}" != /dev/* ]]; then
        SD_PARTITION="/dev/${SD_PARTITION}"
    fi
    WHOLE_DISK="$(get_whole_disk "${SD_PARTITION}")"
    if [ -n "${WHOLE_DISK}" ] && [[ "${WHOLE_DISK}" != /dev/* ]]; then
        WHOLE_DISK="/dev/${WHOLE_DISK}"
    fi
else
    EXTERNAL_DISKS="$(find_external_disks | sed '/^$/d')"
    if [ -z "${EXTERNAL_DISKS}" ]; then
        echo "未检测到外置物理 SD 卡。"
        echo "请先插入 SD card，再重新执行本脚本。"
        exit 1
    fi
    DISK_COUNT="$(printf '%s\n' "${EXTERNAL_DISKS}" | wc -l | tr -d ' ')"
    if [ "${DISK_COUNT}" -gt 1 ]; then
        echo "检测到多张外置物理磁盘，当前脚本不自动猜测目标盘："
        while IFS= read -r disk; do
            echo "  ${disk}"
        done <<EOF
${EXTERNAL_DISKS}
EOF
        echo "请只保留 VF2 的 SD card 后重试。"
        exit 1
    fi
    WHOLE_DISK="$(printf '%s\n' "${EXTERNAL_DISKS}" | sed -n '1p')"
fi

if [ -z "${WHOLE_DISK}" ]; then
    echo "无法确定 SD 卡整盘设备。"
    exit 1
fi

BOOT_PARTITION="${WHOLE_DISK}s1"
ROOTFS_PARTITION="${WHOLE_DISK}s2"
RAW_ROOTFS_PARTITION="/dev/r$(basename "${ROOTFS_PARTITION}")"

echo "使用 SD 卡整盘: ${WHOLE_DISK}"
echo "开始通过 docker 编译 rv_vf2_build (LOG=${LOG_LEVEL}) ..."

docker run --rm \
    --platform linux/amd64 \
    -v "${ROOT_DIR}:/code" \
    -w /code \
    --privileged \
    "${DOCKER_IMAGE}" \
    bash -lc "export PATH=/code/bin:\$PATH; make rv_vf2_build LOG=${LOG_LEVEL}"

if [ ! -f "${KERNEL_FILE}" ]; then
    echo "编译完成后未找到产物: ${KERNEL_FILE}"
    exit 1
fi

echo "即将重分区整张 SD 卡并覆盖其中数据: ${WHOLE_DISK}"
echo "分区布局将变为: p1=${VF2_SD_LABEL}(FAT32, ${VF2_BOOT_SIZE}), p2=${VF2_ROOTFS_LABEL}(rootfs, 余下全部空间)"

sudo -v

sudo diskutil partitionDisk "${WHOLE_DISK}" 2 MBR \
    "MS-DOS FAT32" "${VF2_SD_LABEL}" "${VF2_BOOT_SIZE}" \
    ExFAT "${VF2_ROOTFS_LABEL}" R >/dev/null

echo "正在挂载启动分区 ${BOOT_PARTITION} ..."
diskutil mount "${BOOT_PARTITION}" >/dev/null
MOUNT_POINT="$(get_mount_point "${BOOT_PARTITION}")"
if [ -z "${MOUNT_POINT}" ] || [ "${MOUNT_POINT}" = "Not mounted" ]; then
    echo "无法挂载 ${BOOT_PARTITION}"
    exit 1
fi

echo "正在写入启动分区内核文件..."
cp -f "${KERNEL_FILE}" "${MOUNT_POINT}/kernel-rv-vf2"

# 中文注释：保留底层原始 bin，方便你在 U-Boot 里按不同文件名试加载。
if [ -f "${RAW_BIN_FILE}" ]; then
    cp -f "${RAW_BIN_FILE}" "${MOUNT_POINT}/code_riscv64-starfive-vf2.bin"
fi

echo "正在将 ${ROOTFS_IMG} 写入 ${ROOTFS_PARTITION} ..."
sync
echo "正在强制卸载整张 SD 卡，清理后台占用..."
force_unmount_whole_disk "${WHOLE_DISK}"
sudo dd if="${ROOTFS_IMG}" of="${RAW_ROOTFS_PARTITION}" bs=1m

sync

if [ -n "${WHOLE_DISK:-}" ]; then
    echo "正在弹出整张 SD 卡: ${WHOLE_DISK}"
    diskutil eject "${WHOLE_DISK}" >/dev/null
else
    echo "未获取到整盘设备号，跳过自动弹出。"
fi

echo "已完成。"
echo "已写入:"
echo "  ${MOUNT_POINT}/kernel-rv-vf2"
if [ -f "${RAW_BIN_FILE}" ]; then
    echo "  ${MOUNT_POINT}/code_riscv64-starfive-vf2.bin"
fi
echo "  ${ROOTFS_PARTITION} <= ${ROOTFS_IMG}"
