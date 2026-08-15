#!/usr/bin/env bash

set -euo pipefail

# 中文注释：这个脚本只负责“把已经准备好的内核和 rootfs 写入 SD 卡”。
# 使用前请先由用户自己完成编译，至少保证下面两个文件已经存在：
# 1. `kernel-rv-vf2`
# 2. `arceos/alpine-linux-riscv64-ext4fs.img`
#
# 推荐先手工执行：
#   make docker
#   # 容器内
#   make rv_vf2_build
#
# 然后再执行本脚本完成烧卡。本脚本会：
# 1. 检测 VF2 的整张 SD 卡；
# 2. 自动把整张卡重分区成：
#    - p1: FAT32，给 U-Boot 放内核; 此处是kernel-rv-vf2 和 code_riscv64-starfive-vf2.bin (这个可以先不管)
#    - p2: rootfs 分区，直接写入 xxx.img，本例是 arceos/alpine-linux-riscv64-ext4fs.img
# 3. 最后自动 eject 整张卡。

ROOT_DIR="$(cd "$(dirname "$0")" && pwd)"
VF2_SD_LABEL="${VF2_SD_LABEL:-VF2BOOT}"
VF2_ROOTFS_LABEL="${VF2_ROOTFS_LABEL:-ROOTFS}"
VF2_BOOT_SIZE="${VF2_BOOT_SIZE:-512M}"
LOG_LEVEL="${LOG:-warn}"

KERNEL_FILE="${ROOT_DIR}/kernel-rv-vf2"
RAW_BIN_FILE="${ROOT_DIR}/code_riscv64-starfive-vf2.bin"
ROOTFS_IMG="${ROOT_DIR}/arceos/alpine-linux-riscv64-ext4fs.img"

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

need_cmd diskutil
need_cmd sudo

if [ ! -f "${ROOTFS_IMG}" ]; then
    echo "未找到 rootfs 镜像: ${ROOTFS_IMG}"
    echo "请先生成 extra_rv.img，再重新执行本脚本。"
    exit 1
fi

echo "========== SD 卡检测调试信息 =========="
echo "[DEBUG] 查找卷标 '${VF2_SD_LABEL}' ..."

SD_PARTITION="$(find_sd_partition || true)"
WHOLE_DISK=""

if [ -n "${SD_PARTITION}" ]; then
    echo "[DEBUG] 通过卷标找到分区: ${SD_PARTITION}"
    if [[ "${SD_PARTITION}" != /dev/* ]]; then
        SD_PARTITION="/dev/${SD_PARTITION}"
        echo "[DEBUG] 补全设备路径: ${SD_PARTITION}"
    fi
    WHOLE_DISK="$(get_whole_disk "${SD_PARTITION}")"
    echo "[DEBUG] 分区 ${SD_PARTITION} 所属整盘: ${WHOLE_DISK}"
    if [ -n "${WHOLE_DISK}" ] && [[ "${WHOLE_DISK}" != /dev/* ]]; then
        WHOLE_DISK="/dev/${WHOLE_DISK}"
        echo "[DEBUG] 补全整盘路径: ${WHOLE_DISK}"
    fi
else
    echo "[DEBUG] 未通过卷标找到分区，枚举全部外置物理磁盘..."
    EXTERNAL_DISKS="$(find_external_disks | sed '/^$/d')"
    if [ -z "${EXTERNAL_DISKS}" ]; then
        echo "未检测到外置物理 SD 卡。"
        echo "请先插入 SD card，再重新执行本脚本。"
        exit 1
    fi
    echo "[DEBUG] 发现外置物理磁盘:"
    while IFS= read -r disk; do
        DISK_INFO="$(diskutil info "${disk}" 2>/dev/null | awk -F': *' '/Device \/ Media Name|Disk Size|Volume Name/ {printf "  %s", $0}')"
        echo "  ${disk}${DISK_INFO}"
    done <<EOF
${EXTERNAL_DISKS}
EOF
    DISK_COUNT="$(printf '%s\n' "${EXTERNAL_DISKS}" | wc -l | tr -d ' ')"
    echo "[DEBUG] 共发现 ${DISK_COUNT} 张外置磁盘"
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
    echo "[DEBUG] 唯一外置磁盘，选定: ${WHOLE_DISK}"
fi

if [ -z "${WHOLE_DISK}" ]; then
    echo "无法确定 SD 卡整盘设备。"
    exit 1
fi

echo ""
echo "========== 目标 SD 卡详细信息 =========="
echo "[INFO] 整盘设备: ${WHOLE_DISK}"
diskutil info "${WHOLE_DISK}" 2>/dev/null | grep -E 'Device \/ Media Name|Disk Size|SMART Status|Device Location|Volume Name|Protocol' | sed 's/^/  /' || true
echo "========================================"
echo ""

# 安全检查：确认目标盘不是内置系统盘
if diskutil info "${WHOLE_DISK}" 2>/dev/null | grep -q 'Internal'; then
    echo "!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!"
    echo "!! 警告: ${WHOLE_DISK} 标记为 Internal（内置盘）!!"
    echo "!! 如果你不确定这是 SD 卡，请立即 Ctrl-C 终止 !!"
    echo "!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!"
    echo ""
fi

BOOT_PARTITION="${WHOLE_DISK}s1"
ROOTFS_PARTITION="${WHOLE_DISK}s2"
RAW_ROOTFS_PARTITION="/dev/r$(basename "${ROOTFS_PARTITION}")"

echo "使用 SD 卡整盘: ${WHOLE_DISK}"
echo "本脚本不负责编译，请先确认内核和 rootfs 已经准备好。"
echo "期望内核产物: ${KERNEL_FILE}"
echo "期望 rootfs 镜像: ${ROOTFS_IMG}"

if [ ! -f "${KERNEL_FILE}" ]; then
    echo "未找到内核产物: ${KERNEL_FILE}"
    echo "请先手工执行 make rv_vf2_build LOG=${LOG_LEVEL}，再重新运行本脚本。"
    exit 1
fi

echo "即将重分区整张 SD 卡并覆盖其中数据: ${WHOLE_DISK}"
echo "分区布局将变为: p1=${VF2_SD_LABEL}(FAT32, ${VF2_BOOT_SIZE}), p2=${VF2_ROOTFS_LABEL}(rootfs, 余下全部空间)"
echo ""
echo "!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!"
echo "!!  以上所有数据将被永久清除 !!"
echo "!!  目标盘: ${WHOLE_DISK}"
echo "!!  内核文件: ${KERNEL_FILE}"
echo "!!  Rootfs镜像: ${ROOTFS_IMG} ($(du -h "${ROOTFS_IMG}" | cut -f1))"
echo "!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!"
echo ""
read -r -p "确认写入? 输入 yes 继续: " CONFIRM
if [ "${CONFIRM}" != "yes" ]; then
    echo "已取消。"
    exit 0
fi
echo "[DEBUG] 用户确认，继续执行..."

sudo -v

echo "[DEBUG] 正在分区 ${WHOLE_DISK} ..."
sudo diskutil partitionDisk "${WHOLE_DISK}" 2 MBR \
    "MS-DOS FAT32" "${VF2_SD_LABEL}" "${VF2_BOOT_SIZE}" \
    ExFAT "${VF2_ROOTFS_LABEL}" R >/dev/null
echo "[DEBUG] 分区完成"

echo "正在挂载启动分区 ${BOOT_PARTITION} ..."
diskutil mount "${BOOT_PARTITION}" >/dev/null
MOUNT_POINT="$(get_mount_point "${BOOT_PARTITION}")"
echo "[DEBUG] 启动分区挂载点: ${MOUNT_POINT}"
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
sudo dd if="${ROOTFS_IMG}" of="${RAW_ROOTFS_PARTITION}" bs=8m conv=noerror status=progress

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
