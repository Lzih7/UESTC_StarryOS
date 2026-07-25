# [OPEN] vf2-boot-crash

## 现象

- 板子：StarFive VisionFive 2
- 启动方式：U-Boot `fatload mmc 1:1 0x40200000 kernel-rv-vf2 && go 0x40200000`
- 最新失败点：
  - `SD: card init failed (no card inserted?)`
  - `No block device found!`

## 当前结论

1. 这次最后的 crash 已经不是早前的页故障问题。
2. 内核已经走到 `axdriver::init_drivers()`，说明基础启动、内存初始化、调度初始化都已经过了。
3. 当前直接失败在 VF2 的 `dw_mmc` SD 驱动探测阶段，导致文件系统层拿不到 block device。

## 当前假设

1. `MMC1_BASE = 0x1602_0000` 对，但驱动初始化序列过于简化，复位/时钟/总线宽度还不满足 JH7110 真机要求。
2. U-Boot 已经把卡读起来了，但内核重新 reset 控制器后，没有重新完成 JH7110 相关 clock/reset/power 配置。
3. `CMD8/CMD55/ACMD41/CMD2/CMD3/CMD7` 中有一步失败，当前日志太粗，只被归并成了 “no card inserted?”。
4. SD 插槽实际控制器实例、时钟源或寄存器位定义和当前驱动假设不完全一致。

## 当前动作

- 已在 `arceos/modules/axdriver/src/dw_mmc/mod.rs` 增加最小插桩：
  - 打印关键寄存器状态
  - 打印每条 SD 命令的成功/失败/超时信息
- 根据最新板上日志，当前已确认：
  - `CMD0/CMD8/CMD55/ACMD41/CMD2/CMD3/CMD7/ACMD6` 都能走通
  - 真正首个致命失败点是 `CMD9` 超时
  - `ACMD41` 之前错误带了 CRC 标志，真机会打出 `rint=0x42`
- 已做最小修复：
  - `ACMD41` 改成只带 `CMD_RESP_EXP`
  - `CMD9(SEND_CSD)` 前移到 `CMD7(SELECT_CARD)` 之前
- 新证据显示上述修复已生效：
  - SD 卡初始化成功
  - 块设备 `dw-mmc-sd` 已注册成功
  - 新的首个失败点前移为：`lwext4_rust::blockdev: read_blocks failed: ext4 error 5`
- 结合用户“只能插一张卡、p1 已放内核”的约束，已新增 **VF2 专用单卡方案**：
  - 只在 `jh7110-sd` 驱动路径中解析 MBR
  - 固定把 **第 2 分区** 暴露为 rootfs 块设备
  - 不修改 QEMU / 公共文件系统挂载逻辑
- 新日志进一步确认：
  - `block 0` 的 MBR 读取成功
  - rootfs 分区解析成功：`start_lba=1003520`
  - 首个 rootfs 读失败点在 `block=1003523`
  - 错误形态是 `rint=0x4100` 且 `buf_idx=0`
- 已做新的最小修复：
  - `CMD17` 去掉 `CMD_SEND_STOP`
  - 原因：单块读不应携带 stop 语义，这会在 VF2 真机上把后续扇区读取打坏
- 最新日志进一步表明：
  - `block 0` 读成功
  - `p2 rootfs` 分区解析成功
  - 不再出现之前的 `dw_mmc read failed`
  - `vendor/lwext4_rust/src/blockdev.rs:156` 实际是 **write_blocks 失败**，只是日志文案误写成了 `read_blocks failed`
- 已做新的最小修复：
  - 为 VF2 的 `dw_mmc` 增加 `CMD24` 单块写
  - `Vf2SdRootfsBlock` 也转发第 2 分区上的写请求
- 当前已继续加插桩到 `read_block_pio(CMD17)`：
  - 打印首次读块的 block id、状态寄存器、RINTSTS、已搬运字节数
  - 区分“数据阶段失败”和“等待 CMD_DONE 失败”
- 下一步：
  - 把 SD 卡整理成 `p1 FAT(kernel) + p2 ext4(extra_rv.img)` 布局
  - 重新上板复现
  - 若仍失败，再看首次 `dw_mmc read ...` 日志继续收敛 CMD17 路径
