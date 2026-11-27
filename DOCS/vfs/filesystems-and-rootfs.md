# 四种文件系统与 ext4 根盘的挂载

用户程序用同一个 `read(fd, buf, len)` 接口，就能读取磁盘上的程序、刚写到 `/tmp` 的文件、`/dev/zero` 提供的零字节，以及 `/proc/meminfo` 里的内存统计。决定字节从哪里来的，是打开路径时最终找到的节点。本文沿用 [VFS 总览](../vfs.md) 的源码快照 `28bb3eabca9f`，从初赛与决赛 QEMU 配置讲起，真机的根分区选择单列说明。

| 文件系统 | 启动后的路径示例 | 打开节点后，读取什么 |
| --- | --- | --- |
| ext4 | 根挂载 `/` 下的磁盘文件，如初赛环境的 `/musl/busybox` | 按磁盘 inode 查文件数据块，经过块缓存和块设备 |
| tmpfs | `/tmp/result`、`/etc/passwd`、`/dev/shm/x` | 从各自 `MemoryFs` 实例的内存 inode 读字节 |
| devfs | `/dev/null`、`/dev/zero`、`/dev/full` | 调用该设备节点绑定的 `DeviceOps` |
| procfs | `/proc/meminfo`、`/proc/self/status` | 调用节点的读取函数，取得内核统计、进程信息或该节点预设的文本 |

## 1. 镜像如何成为内核看到的根目录

### 第一步：QEMU 把宿主机镜像接成块设备

当前工作树的顶层 Makefile 默认 `RUN_TYPE=4`，导出 `BLK=y`。`make rv` 和 `make la` 分别设置架构，再将选中的 `DISK_IMG` 传给 `make -C arceos … run`。表中的默认相对文件名由 QEMU 在 `arceos/` 工作目录下打开，也可以用绝对路径覆盖，例如 `make rv DISK_IMG=/absolute/path/rootfs.img`。[镜像选择](../../Makefile#L46) · [传递给 ArceOS](../../Makefile#L122)

| RUN_TYPE | RISC-V 镜像 | LoongArch 镜像 |
| --- | --- | --- |
| 1 | `sdcard-rv.img` | `sdcard-la.img` |
| 2 | `sdcard-rv-pub.img` | `sdcard-la-pub.img` |
| 3 | `alpine-linux-riscv64-ext4fs.img` | `alpine-linux-loongarch64-ext4fs.img` |
| 4（默认） | `sdcard-rv.img` | `sdcard-la.img` |

QEMU 的 `-drive id=disk0,if=none,format=raw,file=…` 指定扇区数据来自哪个文件，`-device virtio-blk-…,drive=disk0` 把这块盘呈现给客户机。RV 默认用 MMIO，对应 `virtio-blk-device`；LA 默认用 PCI，对应 `virtio-blk-pci`。客户机只收到块设备，宿主机的镜像文件名到这一层就不再参与查找。显式设置 `SNAPSHOT=y` 时，客户机写入进入 QEMU 临时层，原镜像保留启动前的内容。[QEMU 参数](../../arceos/scripts/make/qemu.mk#L49) · [总线选择](../../arceos/scripts/make/qemu.mk#L6) · [默认 PCI 配置](../../arceos/Makefile#L56)

### 第二步：ArceOS 取得设备，选择 ext4 后端

`axdriver::init_drivers()` 探测设备，把块设备加入 `AllDevices.block`。启用 `fs` 的运行时在 `ROOT_FS_CONTEXT.call_once` 中调用 `all_devices.block.take_one()`，把取得的设备移交给 `axfs_ng::fs::new_default(dev)`。这条启动路径直接使用驱动对象，此时尚不需要 `/dev/vda` 之类的路径。[设备分类](../../arceos/modules/axdriver/src/lib.rs#L145) · [根设备交接](../../arceos/modules/axruntime/src/lib.rs#L199)

根工程通过 `axfeat/lwext4_rs` 启用 `axfs-ng/ext4`。即使同时编入 FAT，`new_default` 的第一个编译条件也会选择 `Ext4Filesystem::new(dev)`。驱动没有提供设备时，运行时会报 `No block device found!`；设备已找到但 ext4 初始化失败时，则报 `Failed to initialize filesystem`，ext4 适配层还会记录底层错误码和上下文。这是两个不同的故障位置。[根工程依赖](../../Cargo.toml#L17) · [feature 映射](../../arceos/api/axfeat/Cargo.toml#L43) · [后端选择](../../arceos/modules/axfs-ng/src/fs/mod.rs#L13) · [初始化错误](../../arceos/modules/axfs-ng/src/fs/ext4/fs.rs#L26)

### 第三步：lwext4 读取超级块，建立块缓存

`Ext4Disk(dev)` 把内核驱动包装成 lwext4 可调用的块设备。lwext4 注册读写回调，设备打开时取得容量，令 `part_offset = 0`。这个零点是**交给 ext4 的设备起点**。QEMU 的普通 virtio 根盘路径直接将镜像作为设备，因此需要在镜像起点布局 ext4 文件系统。[设备回调与起点](../../vendor/lwext4_rust/src/blockdev.rs#L106) · [Ext4Disk 适配](../../arceos/modules/axfs-ng/src/fs/ext4/mod.rs#L12)

`ext4_fs_init` 从距该起点 **1024 字节**处读超级块，校验格式，检查块大小和文件系统特性。随后 Rust 封装从超级块取出逻辑块大小，以这个大小初始化并绑定块缓存。这样，底层可以使用 512 字节设备扇区，上层仍以镜像自己的文件系统块大小工作。[超级块偏移](../../vendor/lwext4_rust/c/lwext4/include/ext4_types.h#L185) · [读取与校验](../../vendor/lwext4_rust/c/lwext4/src/ext4_fs.c#L74) · [绑定块缓存](../../vendor/lwext4_rust/src/fs.rs#L40)

### 第四步：让 ext4 的 inode 2 成为路径解析的起点

ext4 约定根目录的 inode 号为 **2**。适配层用 `Inode::new(fs.clone(), EXT4_ROOT_INO, …)` 构造根目录节点，包成 VFS 的 `DirEntry`。运行时随后执行下面两行。这就是此项目将 ext4 设为根文件系统的位置。[根目录构造](../../arceos/modules/axfs-ng/src/fs/ext4/fs.rs#L38) · [运行时调用](../../arceos/modules/axruntime/src/lib.rs#L214)

```rust
let mount = axfs_ng_vfs::Mountpoint::new_root(&fs);
axfs_ng::FsContext::new(mount.root_location())
```

`new_root` 建立一个没有父挂载位置的挂载对象。`root_location()` 将它和 ext4 根目录项配对，`FsContext::new` 把这个位置同时设为根目录和初始工作目录。返回值保存在 `ROOT_FS_CONTEXT`，之后作用域内的 `FS_CONTEXT` 从这里初始化。至此解析绝对路径 `/a/b` 已经有了起点：从 inode 2 的目录内容查找名字 `a`。[根挂载对象](../../vendor/axfs-ng-vfs/src/mount.rs#L43) · [作用域与初始目录](../../arceos/modules/axfs-ng/src/highlevel/fs.rs#L39)

**真机上的分区偏移由谁加？** VF2 的 SD 驱动读取 MBR 第 2 项，把该分区作为根设备。2K1000 的 AHCI 驱动从四个 MBR 主分区项中选择第一个范围有效、类型为 `0x83` 的项。两者在实际读写时都把分区起始扇区加到请求块号上。于是同一套 lwext4 代码仍从所见设备偏移 1024 读超级块，底层访问的已经是物理盘上的根分区。[VF2 选择分区](../../arceos/modules/axdriver/src/dw_mmc/mod.rs#L557) · [VF2 地址换算](../../arceos/modules/axdriver/src/dw_mmc/mod.rs#L682) · [2K1000 读写与分区选择](../../arceos/modules/axdriver/src/ls2k1000_ahci.rs#L394)

## 2. ext4 如何从文件名读到具体的磁盘块

读取普通文件时，路径中的每个名字都由它的父目录解释。ext4 的 `lookup_locked` 用父目录的 inode 号和待查名字调用 `fs.lookup`，取出子目录项里的 inode 号。VFS 接到的 ext4 节点保存了文件系统实例 `fs` 和编号 `ino`。打开以后，`read_at(buf, offset)` 直接带着这个编号和偏移进入 lwext4。[目录查找](../../arceos/modules/axfs-ng/src/fs/ext4/inode.rs#L33) · [读文件入口](../../arceos/modules/axfs-ng/src/fs/ext4/inode.rs#L239)

这里有两次定位，使用不同的信息：

1. **从 inode 号找到元数据。** 对 `ino - 1` 按“每组 inode 数”做除法，商是块组号，余数是组内序号。组描述符记录该组 inode 表的起始块，再加上 `组内序号 × inode 大小` 对应的字节偏移，就能读到该文件的磁盘 inode。[inode 表定位](../../vendor/lwext4_rust/c/lwext4/src/ext4_fs.c#L724)
2. **从文件偏移找到内容。** 对文件偏移按文件系统块大小做除法，商是文件逻辑块号，余数是块内偏移。对于使用 extent 的 inode，lwext4 查找覆盖该逻辑块的连续块区间，换算出文件系统块号。代码也保留了直接块和间接块指针的路径。有数据的块由缓存或设备提供；读到稀疏空洞时返回零字节填充的内容。[普通文件读路径](../../vendor/lwext4_rust/src/inode/file.rs#L174) · [逻辑块映射](../../vendor/lwext4_rust/c/lwext4/src/ext4_fs.c#L1358)

**两张项目镜像中的实例。** 下表来自对工作区 `arceos/sdcard-*-pub.img` 的只读检查。两张盘的文件系统块都是 4096 字节，inode 大小都是 256 字节。根 inode 为 2，位于组 0 的 inode 表起始块内，字节偏移为 `(2 − 1) × 256 = 256`。再读这个 inode 的首个 extent，才得到根目录内容的位置。

| 公开镜像 | 组 0 的 inode 表起始块 | 根目录逻辑块 0 对应的文件系统块 | 对应首个 512 B 扇区 | 从目录数据读到的前几个名字 |
| --- | ---: | ---: | ---: | --- |
| RV | 145 | 4241 | 33928 | `.`、`..`、`lost+found`、`root` |
| LA | 1059 | 9251 | 74008 | `.`、`..`、`lost+found`、`bin` |

以 RV 为例，读第 **145** 块内偏移 256 得到的是根目录的 **inode 记录**；读第 **4241** 块得到的是根目录中的**名字和子 inode 号**。每个文件系统块占 8 个扇区，故后者从扇区 `4241 × 8 = 33928` 开始。块号会随镜像布局变化。持久化写入还取决于缓存刷新：ext4 节点的 `sync` 最终调用 `ext4_block_cache_flush`，在 QEMU 下刷到原镜像还是快照层，由启动参数决定。[扇区换算](../../vendor/lwext4_rust/c/lwext4/src/ext4_blockdev.c#L289) · [节点同步](../../arceos/modules/axfs-ng/src/fs/ext4/inode.rs#L223) · [块缓存刷新](../../vendor/lwext4_rust/src/fs.rs#L241)

## 3. tmpfs 如何用 MemoryFs 保存一棵目录树

**一个 `MemoryFs` 对应一个 tmpfs 实例，一个 `Inode` 对应该实例里的一个节点。** `MemoryFs` 持有根目录项 `root` 和节点表 `inodes: Slab<Arc<Inode>>`，两者分别受锁保护。`MemoryFs::new()` 创建空表、分配根目录 inode，再将根目录包装成 VFS 可查找的目录项。因此两次调用 `new()` 会得到两棵独立的树。[实例和根目录构造](../../core/src/vfs/tmp.rs#L52)

以在已挂载的 `/tmp` 下创建并读取 `a.txt` 为例：

1. **创建名字。** `MemoryNode::create` 在父目录的名字表中查重，分配一个 inode，再插入 `"a.txt" → InodeRef`。`InodeRef` 同时保存所属 `MemoryFs` 和 inode 号。inode 号取空闲槽位索引加 1，后续按 `ino - 1` 取回同一节点。[分配编号](../../core/src/vfs/tmp.rs#L347) · [目录项引用](../../core/src/vfs/tmp.rs#L413) · [创建与查找](../../core/src/vfs/tmp.rs#L575)
2. **保存字节。** inode 有 `ino`、`metadata` 和 `content` 三个字段。目录的 `content` 是名字表，普通文件的 `content` 是 `DynamicFile`。若向新文件顺序写入 `abc`，字节保存在连续的 `Vec<u8>` 里。以后从偏移 1 读一个字节，文件节点直接从内存缓冲取出 `b`。[内容与 inode 定义](../../core/src/vfs/tmp.rs#L329) · [连续缓冲读写](../../core/src/vfs/tmp.rs#L230) · [节点读写入口](../../core/src/vfs/tmp.rs#L522)
3. **处理空洞。** 若写入位置或扩展目标比当前长度至少大 4 MiB，`DynamicFile` 可转为稀疏表示，用有序表保存实际有内容的 4 KiB 内存块。文件长度单独记录，在文件长度内读未分配的区间会得到零。这些块由 tmpfs 在内存中分配，无须换算成磁盘扇区。[转换条件](../../core/src/vfs/tmp.rs#L282) · [稀疏读取](../../core/src/vfs/tmp.rs#L182)

启动时 `/tmp`、`/etc` 和 `/dev/shm` 各自获得独立实例。即使 `/tmp/a` 和 `/etc/b` 的 inode 号相同，也会分别查两张节点表。内核挂好 `/etc` 才写初始 `passwd`，所以这些初始化字节保存在本次启动的内存中。项目的回收函数还能遍历已登记实例，将文件内容截短为零；分析 tmpfs 文件变空时，应同时检查这个入口。[启动挂载](../../core/src/vfs/mod.rs#L641) · [shm 子挂载](../../core/src/vfs/dev.rs#L49) · [初始化 passwd](../../core/src/vfs/etc.rs) · [集中截断](../../core/src/vfs/tmp.rs#L88)

## 4. devfs 怎样把文件操作交给设备

`new_devfs()` 通过 `SimpleFs::new_with` 建立设备目录。`builder` 把 `zero` 等名字放进 `DirMapping`。每个 `Device` 持有一份 `SimpleFsNode` 元数据和一个 `Arc<dyn DeviceOps>`；例如 `zero` 是字符设备，设备号为 `(1, 5)`，操作对象为 `Zero`。查找名字得到设备节点后，普通文件接口 `FileNodeOps::read_at` 直接调用这个对象的 `read_at`。[设备目录](../../core/src/vfs/dev.rs#L223) · [设备对象](../../core/src/vfs/simple/dev.rs#L41) · [读写转发](../../core/src/vfs/simple/dev.rs#L95)

| 节点 | 请求读取 4 字节 | 请求写入 4 字节 |
| --- | --- | --- |
| `/dev/null` | 返回 0，表示已到 EOF | 丢弃输入，返回 4 |
| `/dev/zero` | 将缓冲填入四个零字节，返回 4 | 丢弃输入，返回 4 |
| `/dev/full` | 将缓冲填入四个零字节，返回 4 | 返回 `ENOSPC` |

这三个例子说明 `read` 的**返回长度**和**字节值**是两件事：从 `null` 读取时没有字节可交给调用者，从 `zero` 读取时则确实交付了四个字节。调用者看到相同的文件接口，各节点的设备操作决定结果。[Null 与 Zero](../../core/src/vfs/dev.rs#L58) · [Full](../../core/src/vfs/dev.rs#L124)

`/dev/shm` 是另一个值得沿路径跟踪的例子。创建 devfs 时，代码先在设备目录中准备 `shm` 目录，再把一个新的 `MemoryFs` 挂在这里。查找 `/dev/zero` 停在设备节点；查找 `/dev/shm/x` 则在 `shm` 处跨入 tmpfs，用内存目录查找 `x`。启动记录里 `/dev` 的类型名写作 `devtmpfs`，构造该树的代码位于 `new_devfs`。[子挂载构造](../../core/src/vfs/dev.rs#L49) · [启动记录](../../core/src/vfs/mod.rs#L641)

## 5. procfs 怎样把内核状态变成可读写的文件

procfs 也复用 `SimpleFs` 的目录与元数据。它的根目录组合了两类名字：`meminfo`、`sys` 等由构造器登记，`self` 和数字 PID 由 `ProcFsHandler` 在查找时解释。`self` 取当前线程，数字 PID 查进程并优先取线程组 leader。动态目录禁用目录项缓存，避免把一次查找时的调用者或进程成员关系固定下来。[procfs 构造](../../core/src/vfs/proc.rs#L240) · [self 与 PID 查找](../../core/src/vfs/proc.rs#L430)

- **读取系统数据。** `/proc/meminfo` 的回调查询内核分配器，用已用量和可用量生成部分字段，`Cached`、`SwapTotal` 等字段固定为零。`SimpleFile::read_at` 调用 `read_all()` 取得文本，再根据文件偏移和用户缓冲长度截取这一段。因此连续两次分段读取动态节点时，回调可能执行两次。[meminfo 生成](../../core/src/vfs/proc.rs#L488) · [按偏移读取](../../core/src/vfs/simple/file.rs#L92)
- **读取进程数据。** 查找 `/proc/self/status` 时先确定线程，再建立 `status` 节点。读取回调从线程和所属进程取得 `Pid`、`Tgid`，该实现中的 `Uid`、`Gid` 字段是固定文本。另一个节点 `/proc/self/mounts` 读取全局挂载记录的快照；直接读 `/proc/mounts` 则只返回预设的一行 proc 记录。[status](../../core/src/vfs/proc.rs#L341) · [进程 mounts](../../core/src/vfs/proc.rs#L392) · [根目录 mounts](../../core/src/vfs/proc.rs#L475)
- **写入内核参数。** `/proc/sys/kernel/shmmax` 使用 `RwFile`。从偏移 0 写入十进制文本时，`SimpleFile` 将输入交给写回调，后者解析并更新内核保存的共享内存上限。下次读取时，由读回调把数值重新格式化为文本。[shmmax 回调](../../core/src/vfs/proc.rs#L547) · [数值解析](../../core/src/vfs/proc.rs#L211) · [写回调分发](../../core/src/vfs/simple/file.rs#L103)

## 6. 四种文件系统如何出现在同一棵树上

ArceOS 建好 ext4 根之后，Starry 的 `main` 才调用 `mount_all()`。它依次处理 `/dev`、`/tmp`、`/proc`、`/etc`。`mount_at` 确保目标目录存在，解析出它的 `Location`，再调用 `Location::mount` 将新文件系统的根挂到这个目录节点。此后查找子项时，`lookup_no_follow` 会沿挂载引用切到当前可见的根，才继续解析下一级名字。原来磁盘上同名目录里的内容仍在原处，挂载期间该路径展示上层文件系统的内容。[Starry 入口](../../src/main.rs#L132) · [挂载顺序](../../core/src/vfs/mod.rs#L625) · [挂接](../../vendor/axfs-ng-vfs/src/mount.rs#L250) · [跨挂载查找](../../vendor/axfs-ng-vfs/src/mount.rs#L180)

```text
/                     ext4 根挂载，起点为磁盘 inode 2
├── musl/busybox      初赛镜像中的磁盘文件，沿 ext4 查找
├── tmp/              跨入 MemoryFs 实例 A
├── etc/              跨入 MemoryFs 实例 B
│   └── passwd        内核在 B 中创建
├── dev/              跨入设备文件系统
│   ├── zero          读操作转发给 Zero
│   └── shm/          再跨入 MemoryFs 实例 C
└── proc/             跨入进程文件系统
    └── self/status   解析当前线程，再生成文本
```

最后可以用两个源码入口区分两种“挂载 ext4”的提问。**项目自己的启动根盘**走 `axruntime → new_default → Mountpoint::new_root`。**用户程序调用 mount 挂另一块盘**走 `sys_mount`：在本文快照中，其普通新挂载分支只接受 `tmpfs` 和 `vfat`，两者均构造 `MemoryFs`；传入 `"ext4"` 返回 `ENODEV`。因此要替换 QEMU 启动用的 ext4 根镜像，应在启动前选择 `DISK_IMG`。[根挂载入口](../../arceos/modules/axruntime/src/lib.rs#L206) · [用户挂载入口](../../api/src/imp/fs/mount.rs#L247)

**核对范围。** 挂载顺序和读写行为按项目源码追踪，镜像表中的数值来自对两张公开镜像的只读解析。本次未启动 QEMU 或真机。在装有 e2fsprogs 的环境中，可从仓库根目录执行以下只读命令复核组 0 的 inode 表、根目录的 extent 和名字。

```sh
for disk in arceos/sdcard-rv-pub.img arceos/sdcard-la-pub.img; do
    dumpe2fs "$disk" 2>/dev/null | sed -n '/^Group 0:/,/^Group 1:/p'
    debugfs -R 'stat <2>' "$disk"
    debugfs -R 'ls -l /' "$disk"
done
```
