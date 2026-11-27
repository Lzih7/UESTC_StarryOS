# 虚拟文件系统（VFS）

读根盘上的文件，内核要从 inode 找到磁盘块。读 `/tmp/result`，内核要从 inode 找到内存中的字节。读 `/dev/zero` 或 `/proc/self/status`，甚至可以在调用发生时才生成字节。**VFS 统一的是按名字查找、按偏移读写的接口，具体管理哪些对象由各文件系统决定。**

<a id="scope"></a>

本文沿用[内存管理](memory-management.md)和[进程管理](process-management.md)的比较范围。第一部分的“上游”指本地基线提交 `c0e82013`（提交说明 `main.f3950798430c9573d702bf2e1f9456f985e2200f`，下称 BASE）。第二部分比较 BASE 与项目快照 `28bb3eab`（TIP）。文中的源码链接打开工作树中的对应实现。两版行为不同时，正文分别说明，文末给出读取基线原文的命令。

**第一部分 · 上游设计**　[inode 记录了什么](#inode) → [块与节点接口](#objects) → [ext4](#ext4) → [tmpfs](#tmpfs) → [devfs](#devfs) → [procfs](#procfs) → [挂载树、路径与 fd](#boot)

**第二部分 · 项目改动**　[四个后端分别改了什么](#changes) · [挂载与传播](#mounts) · [打开、权限与缓存](#walk) · [地址实例](#fs-addresses) · [核对源码与验证](#verification)

## 第一部分　上游 VFS 的设计

<a id="inode"></a>

### 0. 项目的 inode 记录了哪些信息

以 `/tmp/result` 为例。父目录保存名字 `result` 及其指向的 inode 编号。沿编号找到 inode，就能知道这个文件属于谁、权限如何、内容有多长，以及从哪里读到字节。如果创建硬链接 `/tmp/alias`，父目录会多一个名字，两个名字指向同一个 inode。通过任一名字修改内容，从另一个名字也能读到。每次打开文件的当前读写偏移则保存在打开对象 `File` 中。[tmpfs 的目录项与 inode](../core/src/vfs/tmp.rs#L329) · [打开对象](../arceos/modules/axfs-ng/src/highlevel/file.rs#L277)

**VFS 能查到哪些属性？** 各后端实现 `NodeOps::metadata()`，用同一个 `Metadata` 类型向上层返回以下字段。[Metadata 定义](../vendor/axfs-ng-vfs/src/types.rs) · [NodeOps 接口](../vendor/axfs-ng-vfs/src/node/mod.rs)

| 字段 | 在项目中的含义 |
| --- | --- |
| `inode`、`device` | `inode` 是节点在所属文件系统中的编号，各实例可以重复使用同一个号。`Location::metadata()` 会用**当前挂载的设备编号**填写 `device`。[挂载层填写设备号](../vendor/axfs-ng-vfs/src/mount.rs#L151) |
| `node_type`、`mode` | 节点类型和权限位。例如普通文件与目录即便都有 `0755` 权限，也由不同的节点操作处理。 |
| `uid`、`gid`、`nlink` | 所有者用户 ID、所属组 ID、硬链接数。给普通文件再建一个硬链接会增加 `nlink`。程序仅仅打开文件时增加的是内核对象的引用，硬链接数保持原值。 |
| `size`、`block_size`、`blocks` | 对普通文件，`size` 是逻辑字节数。`block_size` 是文件系统报告的 I/O 块大小。`blocks` 表示已分配空间，以 **512 字节**为单位。各后端对占用量的统计程度不同，例如项目 tmpfs 的 `blocks` 初始为 0，查询时会重算 `size`。 |
| `rdev` | 特殊文件所代表的设备号。例如 `/dev/zero` 的 `rdev` 是主设备号 1、次设备号 5，而它的 `device` 来自 `/dev` 所在挂载。[设备节点注册](../core/src/vfs/dev.rs#L223) |
| `atime`、`mtime`、`ctime` | 分别表示最近访问、内容修改、inode 状态变更的时间。创建节点时可以同时初始化三者；`ctime` 的字段语义是状态变更时间。具体更新时机取决于后端。 |

**这些信息实际存在哪里？** `Metadata` 描述一次查询的结果。沿后端代码继续追，同一个字段可能来自磁盘记录、内存成员，或查询时的计算。

| 后端 | 节点保存什么，怎样找到内容 |
| --- | --- |
| ext4 | Rust 的 `Inode` 有三个字段。`fs: Arc<Ext4Filesystem>` 持有所属实例，`ino: u32` 定位磁盘 inode，目录节点通过 `this` 弱引用找回自己的目录项。查询属性时用 `get_attr(ino, …)` 读取底层记录。磁盘上的 `ext4_inode` 保存类型与权限、所有者、长度、时间、链接数、占用块数等；其中的 `blocks[]` 区域可保存 extent 树根或块指针，用于定位数据。这里的数组与上表统计占用量的 `Metadata.blocks` 含义不同。[Rust 节点](../arceos/modules/axfs-ng/src/fs/ext4/inode.rs) · [磁盘 inode 布局](../vendor/lwext4_rust/c/lwext4/include/ext4_types.h) |
| tmpfs | 内存中的 `Inode` 直接保存 `ino`、`Mutex<Metadata>` 和 `content: NodeContent`。普通文件的 `content` 持有连续缓冲或稀疏块表，目录的 `content` 持有名字表。查询时先复制元数据，再填写 `size`：普通文件取逻辑长度，目录取名字表的条目数。[inode 结构](../core/src/vfs/tmp.rs#L341) · [查询时计算大小](../core/src/vfs/tmp.rs#L473) |
| devfs | `Device` 内嵌 `SimpleFsNode` 保存实例、编号和元数据，另外持有 `DeviceOps` 操作对象。找到 `/dev/zero` 后，读操作直接调用这个对象填零。[公共节点](../core/src/vfs/simple/fs.rs#L322) · [设备节点](../core/src/vfs/simple/dev.rs) |
| procfs | 普通的 `SimpleFile` 也用 `SimpleFsNode` 保存节点身份和元数据，另存生成内容的回调。例如读 `/proc/self/status` 时，回调根据选中的线程生成文本，再按文件偏移取出请求的部分。[伪文件读取](../core/src/vfs/simple/file.rs#L92) · [进程节点](../core/src/vfs/proc.rs#L316) |

<a id="objects"></a>

### 1. 从设备扇区到 VFS 节点

从设备向上读代码，首先遇到三种编号。**设备扇区号**交给块驱动，**inode 号**交给所属文件系统，**文件偏移**交给已经定位的文件。只有磁盘后端需要把文件偏移换算为磁盘位置。tmpfs 可以把偏移当作数组下标，设备节点还可以直接忽略它。[块设备适配](../arceos/modules/axfs-ng/src/fs/ext4/mod.rs#L12) · [节点接口](../vendor/axfs-ng-vfs/src/node/mod.rs) · [按偏移读写的接口](../vendor/axfs-ng-vfs/src/node/file.rs)

| 层次（从下往上） | 对象与职责 | 读文件时交给上一层什么 |
| --- | --- | --- |
| 数据来源 | 块设备保存扇区，内核堆保存 tmpfs 内容，设备回调和进程子系统提供另外两种来源 | 一段文件数据，或足以生成数据的状态 |
| 后端节点 | `NodeOps` 提供 inode 号、元数据和所属文件系统。`FileNodeOps` 实现 `read_at/write_at`，`DirNodeOps` 实现 `lookup/create/read_dir` 等操作。`FilesystemOps` 提供根目录项和文件系统统计 | 调用 `lookup("a")` 得到子目录项，调用 `read_at(buf, offset)` 得到实际读取长度 |
| 目录项与挂载 | `DirEntry` 把节点与名字、父目录项关联。`Location` 再把目录项与它所在的 `Mountpoint` 配对 | 路径中的一个位置。它知道查子项时何处跨入子挂载，也知道在挂载根如何处理 `..` |
| 打开对象与 fd | `FsContext` 从根或当前目录解析路径。打开普通文件得到带 `Location`、标志和偏移的 `File`。Starry 的 fd 表保存 `Arc<dyn FileLike>` | 进程拿到一个小整数。后续 `read(fd, …)` 从这个槽找到打开对象，直接访问节点 |

一个 inode 可以有多个名字；一次独立的 `open` 又可以为同一个节点建立一个新偏移。区分这三者，就能解释为什么硬链接共享文件内容、两次打开可以分别读、`dup` 出来的两个 fd 却共享偏移。[目录项与父引用](../vendor/axfs-ng-vfs/src/node/mod.rs#L74) · [挂载与位置](../vendor/axfs-ng-vfs/src/mount.rs#L21) · [打开对象](../arceos/modules/axfs-ng/src/highlevel/file.rs#L277) · [fd 表](../api/src/file/mod.rs#L172)

<a id="ext4"></a>

### 2. ext4 · 用磁盘 inode 管理目录、文件和空闲块

**管理对象分布在磁盘和 RAM 两处。** 磁盘超级块描述整个卷的块大小、块数和 inode 数；每个块组有描述符、分配位图和 inode 表。目录的数据块保存“名字 → inode 号”的记录，普通文件的 inode 描述长度以及如何找到数据块。内核堆上的 `Ext4Filesystem` 持有加锁的 lwext4 实例和根目录项。Rust 的 `Inode` 记录 `fs` 和 `ino`，目录节点还持有指回自身目录项的弱引用。`metadata()` 以 `ino` 调用 `get_attr`，`stat()` 则向文件系统取整卷统计。[文件系统实例与统计](../arceos/modules/axfs-ng/src/fs/ext4/fs.rs) · [节点适配](../arceos/modules/axfs-ng/src/fs/ext4/inode.rs) · [磁盘结构定义](../vendor/lwext4_rust/c/lwext4/include/ext4_types.h)

**根盘如何挂成 `/`。** 上游分两步建立根，先让 lwext4 看懂设备，再把文件系统根交给路径解析器。

1. BASE 的 `make rv/la` 各选对应架构的 `sdcard-*.img`，复制为 `arceos/disk.img`。QEMU 把宿主机镜像作为 virtio 块设备暴露给内核。`axdriver::init_drivers()` 发现设备，ArceOS 运行时从 `all_devices.block.take_one()` 取出根设备，调用 `axfs_ng::fs::new_default(dev)`。这一刻还没有挂 `/dev`，整个过程直接传驱动对象。[QEMU 设备参数](../arceos/scripts/make/qemu.mk) · [驱动交接](../arceos/modules/axruntime/src/lib.rs#L199)
2. 根工程通过 `axfeat/lwext4_rs` 启用 ext4。即使同时编入 FAT，`new_default` 也优先选择 `Ext4Filesystem::new(dev)`。`Ext4Disk` 把 lwext4 的块请求拆成 512 字节扇区，通过栈上缓冲调用驱动的 `read_block/write_block`。lwext4 从**所给设备起点加 1024 字节**处读取并校验超级块，按卷的文件系统块大小建立块缓存。后端由编译配置选定，初始化失败会在根盘启动路径报错。[feature 映射](../arceos/api/axfeat/Cargo.toml#L43) · [后端选择](../arceos/modules/axfs-ng/src/fs/mod.rs) · [扇区适配](../arceos/modules/axfs-ng/src/fs/ext4/mod.rs#L12) · [卷初始化](../vendor/lwext4_rust/src/fs.rs#L40)
3. `Ext4Filesystem::new` 用 `EXT4_ROOT_INO`（2）构造根 `DirEntry`。运行时再调用 `Mountpoint::new_root(&fs)`，用其 `root_location()` 建立 `FsContext`，存入 `ROOT_FS_CONTEXT`。从此绝对路径的第一段可以从这个 ext4 根节点查起。[构造根 inode](../arceos/modules/axfs-ng/src/fs/ext4/fs.rs#L20) · [建立根上下文](../arceos/modules/axruntime/src/lib.rs#L206)

BASE 的启动入口用这三行完成从驱动对象到路径起点的交接。

```rust
let fs = axfs_ng::fs::new_default(dev).expect("Failed to initialize filesystem");
let mount = axfs_ng_vfs::Mountpoint::new_root(&fs);
axfs_ng::FsContext::new(mount.root_location())
```

**一次读取要做两次不同的定位。** 设父目录中有文件 `a`。`lookup_locked` 调用 `fs.lookup(父目录 ino, "a")`，读目录记录取得子 inode 号。接下来要分别求出 *inode 记录在哪里* 和 *第 offset 个字节在哪里*。

```mermaid
flowchart TD
    name["父目录 inode + 名字 a"] --> entry["目录记录给出子 inode 号 ino"]
    entry --> group["用 ino − 1 求块组和组内序号"]
    group --> table["组描述符给出 inode 表起始块"]
    table --> inode["读出 inode 记录：大小、类型、数据映射"]
    offset["文件偏移 ÷ 文件系统块大小"] --> logical["文件逻辑块号和块内偏移"]
    logical --> map["查 extent 或直接、间接块指针"]
    inode --> map
    map --> block["已分配的文件系统块号"]
    block --> sector["按设备扇区换算，读取块内目标字节"]
```

设每组有 `N` 个 inode，inode 记录大小为 `I` 字节。块组号为 `(ino − 1) / N`，组内序号为 `(ino − 1) % N`，除法取整。找到该组 inode 表后，从表首前进 `组内序号 × I` 字节即可读到记录。对使用 extent 的文件，一个区段记录逻辑起始块、卷内起始块与长度。所求逻辑块落在区段内时，卷内块号等于 `卷内起始块 + (逻辑块号 − 逻辑起始块)`。两个文件的逻辑块 0 完全可以落在不同的卷内块上。[定位 inode 表](../vendor/lwext4_rust/c/lwext4/src/ext4_fs.c#L724) · [映射文件逻辑块](../vendor/lwext4_rust/c/lwext4/src/ext4_fs.c#L1358)

以工作区 RV 公开镜像为例，每块 4096 字节，每个 inode 256 字节。组 0 的 inode 表始于块 145，因此根 inode 2 的记录在 `145 × 4096 + 256 = 0x91100`。该记录的首个 extent 指向块 4241，故根目录**内容**始于镜像偏移 `0x1091000`，即 512 字节扇区 33928。在 LA 公开镜像中同一个根 inode 2 的内容始于块 9251。这里的数值都是磁盘位置。两张镜像的布局、当前项目的镜像选择和板级分区入口见[根盘挂载详解](vfs/filesystems-and-rootfs.md)。

**修改由谁负责。** `DirNodeOps::create` 把父 inode、名字、节点类型和权限交给 lwext4，取得新 inode 号，再包装成目录项。`link` 给已有 inode 增加目录记录。`FileNodeOps::write_at` 把 inode 号、缓冲和文件偏移交给同一文件系统实例，底层负责数据块分配及元数据更新。在 BASE，一次普通写对整个调用持有实例锁；节点 `sync` 直接返回成功。这是第二部分讨论分段写和落盘的起点。[目录和文件操作](../arceos/modules/axfs-ng/src/fs/ext4/inode.rs) · [lwext4 文件操作](../vendor/lwext4_rust/src/inode/file.rs)

<a id="tmpfs"></a>

### 3. tmpfs · 用一张 inode 表和各目录的名字表管理内存文件

`MemoryFs` 是项目的 tmpfs 实例类型。每次 `MemoryFs::new()` 都在堆上分配一张 `Slab<Arc<Inode>>`，创建根目录 inode，并把根目录项保存在实例里。分配新 inode 时取空闲槽，令 `ino = 槽号 + 1`。以后 `fs.get(ino)` 就取 `inodes[ino - 1]`。启动创建的 `/tmp`、`/etc`、`/dev/shm` 各有一张表，所以单凭 inode 号不能跨实例认出一个文件。[实例和根](../core/src/vfs/tmp.rs#L52) · [inode 分配](../core/src/vfs/tmp.rs#L346)

BASE 中，按 inode 号定位对象的实现只有一次槽位查询。这里的 `clone()` 复制 `Arc`，两个引用指向同一个 inode。

```rust
fn get(&self, ino: u64) -> Arc<Inode> {
    self.inodes.lock()[ino as usize - 1].clone()
}
```

```mermaid
flowchart TD
    fs["一个 MemoryFs 实例"] --> slab["Slab：槽号 = ino − 1"]
    slab --> dir["目录 inode：DirContent.entries"]
    dir -->|"查名字 result"| ref["InodeRef：所属 fs 和 ino"]
    ref -->|"按号从同一张表取出"| file["文件 inode：元数据和 FileContent"]
    file --> dense["DenseFile：连续 Vec"]
    file --> sparse["SparseFile：逻辑长度和 chunks 块表"]
```

**建名、查名、删名。** `MemoryNode::create` 检查父目录的 `BTreeMap<FileName, InodeRef>`，分配 inode，把名字插入表。创建目录时还会加入 `.` 和 `..`。`lookup` 从表里取得 `InodeRef`，找到 inode，再根据类型构造 VFS 目录项。硬链接再建一个 `InodeRef` 指向原编号，两个名字共用文件内容。删除名字会释放对应的 `InodeRef` 并减少 `nlink`；`release_inode` 在链接数和强引用计数均满足条件时才移除槽位。这样，名字、inode 编号、已打开节点的生存期可以分别追踪。[名字表和引用计数](../core/src/vfs/tmp.rs#L329) · [查找、创建和删除](../core/src/vfs/tmp.rs#L575)

**偏移如何变成 RAM 中的字节。** 新普通文件使用 `DenseFile`，顺序写入会扩展 `Vec<u8>`。如果一次写的**起始偏移**或 `set_len` 的目标长度达到“当前长度 + 4 MiB”，`DynamicFile` 会把原内容转入 `SparseFile`。后者单独保存逻辑长度，`chunks` 是 `BTreeMap<u64, [u8; 4096]>`，键是对齐后的**文件字节偏移**。例如向空文件的 `4 MiB + 808` 处写一个 `A`，只需为这次写入建立键为 `4194304` 的块，把 `A` 放在块内下标 `808`，文件长度变成 `4195113`。读之前的未分配区间会在文件长度内得到零，读到文件末尾返回 0 字节。这里的 4096 描述 tmpfs 的分块方式，整个操作只需内核 RAM。[表示转换](../core/src/vfs/tmp.rs#L274) · [块的分配与读取](../core/src/vfs/tmp.rs#L136)

<a id="devfs"></a>

### 4. devfs · 把设备名绑定到操作对象

`new_devfs` 用 `SimpleFs::new_with` 和 `builder` 建树。`SimpleFs` 的 `Slab<()>` 只分配节点编号。真正决定设备行为的是 `DirMapping` 中注册的名字和操作对象。例如注册 `zero` 时传入字符设备类型、`DeviceId::new(1, 5)` 和 `Zero`。`SimpleDir::lookup` 把找到的操作包装成目录项。打开后，`Device::read_at` 沿保存在节点里的 `Arc<dyn DeviceOps>` 调到 `Zero::read_at`。设备号供元数据查询，读路径可以直接使用已经绑定的对象。[SimpleFs 的编号表](../core/src/vfs/simple/fs.rs#L31) · [目录映射](../core/src/vfs/simple/dir.rs#L36) · [设备注册](../core/src/vfs/dev.rs#L223) · [读写转发](../core/src/vfs/simple/dev.rs#L96)

以 `zero` 为例，节点的 `DeviceOps` 回调已经拿到要交付的缓冲，整个读操作只需填零并返回长度。

```rust
buf.fill(0);
Ok(buf.len())
```

| 上游节点 | `read` 从哪里取数据 | `write` 管理什么 |
| --- | --- | --- |
| `/dev/null` | 返回 0 字节，调用者读到 EOF | 丢弃输入，报告消费了整个缓冲 |
| `/dev/zero` | 将缓冲填零，返回所请求的长度 | BASE 返回 0 字节。项目对这一返回值的修改见第二部分 |
| `/dev/full` | 将缓冲填零 | 返回 `ENOSPC`，程序可以用它走写满错误分支 |
| `/dev/loopN` | 从 `LoopDevice.file` 取得绑定的打开文件，按给定偏移读取 | 检查 `ro` 后向后备文件同一偏移写入。对象还记录编号、设备号和预读参数 |

`null`、`zero`、`full` 的读都不访问磁盘。loop 的实际数据来源则取决于绑定了哪个文件。还有一个路径容易看错：`new_devfs` 在挂到 `/dev` 之前，先在自己的 `shm` 目录上挂一个 `MemoryFs`。因此创建 `/dev/shm/a` 时管理内容的是上一章的 tmpfs。[设备回调及子挂载](../core/src/vfs/dev.rs#L49) · [loop 文件转发](../core/src/vfs/dev.rs#L206)

<a id="procfs"></a>

### 5. procfs · 把内核对象变成可查找、可读写的文件

procfs 也用 `SimpleFs` 分配节点编号。区别在于名字和文件内容都可能随任务变化。`builder` 将 `ProcFsHandler` 与固定的 `DirMapping` 串起来。前者列出当前进程的 PID 和 `self`，后者提供 `meminfo`、`mounts`、`sys` 等已知名字。查找时先问前者，返回 `ENOENT` 才问后者。动态处理器将 `is_cacheable()` 设为 `false`，使后续查找重新读取当前任务状态。[proc 根目录](../core/src/vfs/proc.rs#L430) · [目录处理器的组合](../core/src/vfs/simple/dir.rs#L61) · [VFS 缓存条件](../vendor/axfs-ng-vfs/src/node/dir.rs#L149)

以 BASE 读取 `/proc/self/status` 为例：

1. `ProcFsHandler::lookup_child("self")` 取调用者的当前线程，建立 `ThreadDir`。目录处理器持有 `Weak<Thread>`。继续查找 `status` 时先 `upgrade()`，线程已消失就返回 `ENOENT`。BASE 对数字名字直接调用 `get_thread(tid)`，这一点与它按进程 PID 枚举根目录的方式有所差异。
2. `ThreadDir::lookup_child("status")` 建立一个 `SimpleFile`，把取到的线程交给读回调。BASE 回调用进程 PID 和线程 TID 生成 `Tgid`、`Pid`，而 `Uid`、`Gid` 填固定值。若查找的是 `task/<tid>`，`ProcessTaskDir` 还会核对这个线程属于哪个进程。
3. `SimpleFile::read_at` 每次先调 `read_all()` 生成当时的内容，再按偏移和缓冲长度复制。故重复分段读取时，回调可以在两次调用间观察到不同的状态。上游可写的 `oom_score_adj` 则用 `RwFile`，读时格式化线程字段，写时解析整数并存回原子变量。[进程目录与任务目录](../core/src/vfs/proc.rs#L244) · [读写回调](../core/src/vfs/simple/file.rs#L13) · [按偏移取结果](../core/src/vfs/simple/file.rs#L92)

在 BASE 的 `ThreadDir::lookup_child` 中，`stat` 的读回调直接从被选中的线程构造文本。打开这个文件后，实际取样发生在回调执行时。

```rust
"stat" => SimpleFile::new(fs, move || {
    Ok(format!("{}", TaskStat::from_thread(&thread)?).into_bytes())
})
.into(),
```

读一个 proc 文件，准确性取决于它的回调接到了哪里。BASE 的 `stat` 从线程生成，`meminfo2` 读分配器统计；`meminfo`、`maps` 以及两个 `mounts` 入口则返回预设文本。这些节点在目录里都表现为文件，读出的内容分别由各自的回调决定。

<a id="boot"></a>

### 6. 四套后端如何组成一棵目录树，又如何由 fd 访问

ext4 根上下文建立后，Starry 的 `main` 调用 `mount_all`。BASE 的 `mount_at` 先创建目录，再 `resolve(path)?.mount(&mount_fs)`。它依次挂好 `/dev`、`/tmp`、`/proc`、`/etc`，随后 `init_etc` 写入初始 `passwd`。从此 `/etc/passwd` 位于新建的内存文件系统，根盘作为 `/` 继续承接其他路径。[启动调用](../src/main.rs#L132) · [挂载顺序](../core/src/vfs/mod.rs#L641) · [passwd 初始化](../core/src/vfs/etc.rs)

```text
/                       ext4，根 inode 2
├── dev/                devfs
│   ├── zero            Device → Zero
│   └── shm/            tmpfs 实例 A
├── tmp/                tmpfs 实例 B
├── proc/               procfs
│   └── self/status     由调用者的线程生成
└── etc/                tmpfs 实例 C
    └── passwd          init_etc 写入的普通文件
```

跟一次 `openat(AT_FDCWD, "/tmp/result", O_CREAT | O_RDWR, 0666)`。绝对路径从 `FsContext.root_dir` 开始，查 `tmp` 时先经 ext4 根目录得到挂载位置，`Location::resolve_mountpoint` 接着换成 tmpfs 的根。末段 `result` 因而由 `MemoryNode` 查找或创建。`OpenOptions::open` 建立一个偏移为 0 的打开对象，Starry 将它放进 fd 表。若设置 `umask 0022`，新建文件的模式取 `0644`。反向解析 `/tmp/..` 时，挂载根通过挂载关系回到上一级目录。符号链接则由 `FsContext` 展开，相对目标从链接所在目录继续查找。[路径解析](../arceos/modules/axfs-ng/src/highlevel/fs.rs#L102) · [跨入挂载根](../vendor/axfs-ng-vfs/src/mount.rs#L180) · [打开末段](../arceos/modules/axfs-ng/src/highlevel/file.rs#L158)

接着 `write(fd, "abc", 3)` 从表槽找到同一个打开对象，对 tmpfs 节点执行写入并把偏移推到 3。`lseek(fd, 0, SEEK_SET)` 后，`read(dup(fd), buf, 1)` 读出 `a`，原 fd 下次从偏移 1 继续读。最近一次路径查找发生在 `openat`，后续读写已通过节点引用直达相应后端。上游用户态 `mount` 入口则只接受类型 `tmpfs` 并创建新实例；启动时以驱动对象挂载 ext4 走的是第 2 章的运行时入口。[顺序读写与偏移](../arceos/modules/axfs-ng/src/highlevel/file.rs#L367) · [fd 复制](../api/src/imp/fs/fd_ops.rs#L269)

<a id="changes"></a>

## 第二部分　项目在上游基础上改了什么

两个快照之间，`vendor/axfs-ng-vfs` 没有源码净差异。沿第一部分的调用链往下看，修改集中在三处：具体后端怎样保存和交付数据，Starry 怎样记录多个挂载之间的关系，以及系统调用怎样处理进程身份、用户地址和文件缓存。

### 7. 四个文件系统的后端改动

#### 7.1 ext4 的并发写、读写一致性与显式落盘

| 上游行为及问题 | 项目修改的位置和效果 |
| --- | --- |
| 一个大文件的整次 `write_at` 占用同一把文件系统锁。并行编译时，写多 MiB 产物会让其他访问该卷的任务等待 | 普通 `write_at` 默认以 512 KiB 为一段，每段重新取得锁，给其他请求留下进入机会。`append` 仍把“读取文件末尾、从末尾写入”放在一次持锁内，以免两个追加者选中同一偏移。[分段写](../arceos/modules/axfs-ng/src/fs/ext4/inode.rs#L89) · [普通写与追加](../arceos/modules/axfs-ng/src/fs/ext4/inode.rs#L246) |
| BASE 的普通读包含连续块直读设备的路径。启用写回后，设备上的旧内容与内存中的脏块可能暂时不同 | TIP 的普通数据读经 `read_block_buffered` 取块，能读到 lwext4 缓存里的版本。短符号链接从 inode 内联区复制目标后立即返回。对从 EOF 之后开始的写入显式补零，处理链接器跳过一段距离再写文件尾的模式。[lwext4 读路径](../vendor/lwext4_rust/src/inode/file.rs#L174) · [文件增长](../vendor/lwext4_rust/src/inode/file.rs#L242) |
| 上游节点 `sync` 直接返回成功，调用者无法用 `fsync` 请求写回脏块 | `fsync` 和 `fdatasync` 都经节点调到文件系统级的 `ext4_block_cache_flush`，错误向调用者返回。一次刷新覆盖整个实例。全局 `sync` 的失败记入日志，`syncfs(fd)` 在该快照仍直接返回 0。[节点同步](../arceos/modules/axfs-ng/src/fs/ext4/inode.rs#L223) · [缓存刷新](../vendor/lwext4_rust/src/fs.rs#L241) · [系统调用入口](../api/src/imp/fs/ctl.rs#L1191) |
| 只依赖目录项中的类型时，类型为 `Unknown` 的目录会丢失目录语义；一个非 UTF-8 名字会让整次枚举返回错误。构建工具还依赖可信的文件修改时间 | `create_entry` 遇到 `Unknown` 时查 inode 属性补类型。`read_dir` 跳过不能转换成 UTF-8 的名字，继续返回后续目录项。ext4 的时钟接入 `axhal::time::wall_time()`，使 Cargo 可用修改时间判断构建产物的新旧。[类型回查](../arceos/modules/axfs-ng/src/fs/ext4/inode.rs#L33) · [目录枚举](../arceos/modules/axfs-ng/src/fs/ext4/inode.rs#L285) · [时钟接入](../arceos/modules/axfs-ng/src/fs/ext4/util.rs#L8) |

根盘的挂接仍沿第 2 章的运行时路径。项目增加了按运行场景选择 QEMU 镜像和对真实板卡根设备的适配。TIP 默认 `RUN_TYPE=1`，RV 与 LA 各用 `sdcard-rv.img` 和 `sdcard-la.img`；`RUN_TYPE=2` 选择公开镜像，`3` 选择对应架构的 Alpine ext4 镜像。QEMU 普通 virtio 根盘以镜像起点为卷起点。真实板卡若由驱动选择分区，ext4 的偏移 0 相对于驱动交出的分区视图。调试“读不到超级块”时应先确定这个起点。[镜像选择](../Makefile#L52) · [QEMU 与两种板卡的实际路径](vfs/filesystems-and-rootfs.md)

#### 7.2 tmpfs 的重命名、inode 复用和内存回收

**避免重命名时再次获取目录缓存锁。** VFS 的 `DirNode::rename` 已持有源和目标的目录缓存锁。BASE 的 tmpfs 后端又调用 `dst_dir.lookup(dst_name)`，会再次请求已持有的锁。TIP 直接操作 `DirContent.entries`：同目录时在一把名字表锁下移动条目，跨目录时从源表移除再插入目标表。后者分步完成；源码中跨目录目标已指向同一 inode 的分支，也是在移除源名之后才返回。[外层持锁](../vendor/axfs-ng-vfs/src/node/dir.rs#L260) · [后端重命名](../core/src/vfs/tmp.rs#L634)

**让上层辨认复用的 inode 号。** 上游 slab 回收后可再次分配同一槽，且新 inode 的初始时间全为零。项目用单调时钟初始化 `ctime` 等时间字段，使文件页缓存能结合创建时的时间区分删掉后重建的文件。另把 `st_blksize` 从 0 设为 4096，供 `lseek11` 等程序查询 I/O 粒度。第 3 章的稀疏块表示和 4 MiB 转换条件在 BASE 已有。[inode 初始化](../core/src/vfs/tmp.rs#L346) · [文件页缓存](../core/src/page_cache.rs)

**让一个入口找到所有 tmpfs。** 项目在 `MemoryFs::new` 时将 `Arc::downgrade(&fs)` 加入全局 `RECLAIMABLE_FS`。挂载者等对象持有强引用，登记表只需要在回收时临时 `upgrade()` 访问仍存活的实例。选择 `Weak` 的作用是避免这张长期存在的表本身成为每个实例的额外所有者。若改存 `Arc`，即便其他所有者都释放了实例，登记表也会继续持有它。[弱引用注册与遍历](../core/src/vfs/tmp.rs#L58)

具体触发点是 `/proc/sys/vm/drop_caches` 的写回调。首字节为 `1`、`2` 或 `3` 时，先遍历各实例的 inode，把 `NodeContent::File` 的逻辑长度截为 0，再清理文件页缓存。比如原来能读出 `abc` 的 `/tmp/result`，触发后名字仍在，重新从偏移 0 读取会遇到 EOF。`/etc` 和 `/dev/shm` 也在遍历范围内。稀疏表会移除块，连续表示使用 `Vec::truncate`，缩短长度后仍可保留容量。**这个回收入口会丢失文件内容，回收的 RAM 字节数还取决于内容表示。** [触发条件](../core/src/vfs/proc.rs#L662) · [逐 inode 截断](../core/src/vfs/tmp.rs#L88) · [连续缓冲缩短](../core/src/vfs/tmp.rs#L233)

#### 7.3 devfs 的字节计数、日志和设备状态

| 为什么改 | 改了什么 |
| --- | --- |
| `splice09` 根据返回值判断目标设备接收了多少字节。BASE 对 `/dev/zero` 的写返回 0，表现为没有前进 | `Zero::write_at` 丢弃数据后返回 `buf.len()`，与上游已有的 `Null::write_at` 一样报告消费长度。该动机也记录在提交 `137b3aa`。[Zero 实现](../core/src/vfs/dev.rs#L71) |
| 用户程序需要从设备文件读到内核产生的特定消息 | 注册 `/dev/kmsg`，`Kmsg::read_at` 按偏移读内存缓冲，写入追加到末尾。`append_kmsg_line` 供内核生产者使用，例如内存 soft-offline 路径会向它写一行。该入口展示的是这块缓冲里收集的消息。[kmsg 缓冲](../core/src/vfs/dev.rs#L27) · [设备回调](../core/src/vfs/dev.rs#L139) · [消息生产者](../api/src/imp/mm/mmap.rs#L1091) |
| 挂载入口拿到的是 `/dev/loopN` 字符串，还需知道现有 loop 设备是否只读 | 创建节点时把同一个 `Arc<LoopDevice>` 登记到 `LOOP_DEVICES`。以只读 loop 设备为 source 请求普通读写挂载时，`sys_mount` 查询其 `ro` 标志并返回 `EACCES`。loop 的文件转发在 BASE 已有。[注册与查询](../core/src/vfs/dev.rs#L20) · [挂载检查](../api/src/imp/fs/mount.rs#L253) |

#### 7.4 procfs 的数据来源、进程身份和控制节点

| 节点或操作 | BASE 提供的行为 | TIP 从哪里取数据、向哪里写 |
| --- | --- | --- |
| `/proc/<pid>`、`exe` | 根目录按进程列举，数字查找却按线程号执行；进程子目录缺少可执行文件链接 | 数字名先 `get_process(pid)`，优先选 `tid == pid` 的线程，找不到才选进程中的其他线程。`self` 继续取当前线程。`exe` 符号链接从进程的 `exe_path` 生成目标。枚举动态目录时，列举后已查不到的条目会跳过。[进程选择](../core/src/vfs/proc.rs#L441) · [进程子项](../core/src/vfs/proc.rs#L316) · [目录枚举](../core/src/vfs/simple/dir.rs#L119) |
| `/proc/meminfo` | 固定模板不能反映运行中的内存压力 | 从全局分配器取得已用和可用字节，换算为 KiB，以两者之和填写 `MemTotal`。`MemFree` 和 `MemAvailable` 共用可用量，`Cached` 等明细仍填零。[统计字段](../core/src/vfs/proc.rs#L488) |
| `/proc/sysvipc/shm`、`/proc/sys/kernel/shmmax` 等 | 用户程序需要枚举 SysV 共享内存，并能通过 sysctl 改变内核实际检查的上限 | IPC 操作维护供 proc 读取的文本快照。`shmmax` 的写回调解析数值更新静态变量，`shmget` 路径读取同一上限检查申请大小。`SimpleFile::write_at` 从偏移 0 写时把本次输入直接交给回调，避免用短数字覆盖长数字时拼回旧尾部。[快照与上限](../core/src/vfs/proc.rs#L155) · [可写节点](../core/src/vfs/proc.rs#L547) · [写入规则](../core/src/vfs/simple/file.rs#L103) · [IPC 检查](../api/src/imp/ipc/shm.rs#L614) |
| `/proc/self/mounts`、`/proc/<pid>/mounts` | 两个层次的 `mounts` 原先都只返回一行常量，无法观察刚完成的挂载 | 进程子目录读取 `proc_mounts_snapshot()`，其来源是下一章的全局挂载记录。顶层 `/proc/mounts` 在 TIP 仍返回固定行。两个不同 PID 读到的也是同一张表。[进程入口](../core/src/vfs/proc.rs#L392) · [顶层入口](../core/src/vfs/proc.rs#L475) |

<a id="mounts"></a>

### 8. 为什么已有挂载树还要增加挂载记录

BASE 的 `sys_mount` 只需创建 tmpfs，再调用 `target.mount(&fs)`。这足以让 `lookup` 改去新的根，却无法回答“另一个目录能否访问同一棵子树”“在 shared 挂载下新加的挂载要出现在哪些位置”“proc 应该输出哪些记录”。项目保留 VFS 的挂接机制，在 Starry 增加了 `BindFs` 和 `ProcMountTable`。启动时，`mount_at` 也接受创建目录时的 `EEXIST`，从而能把虚拟文件系统挂到根盘上已有的目录，再分别登记 `/dev`、`/tmp`、`/proc`、`/etc`。[启动登记](../core/src/vfs/mod.rs#L625) · [挂载分发](../api/src/imp/fs/mount.rs#L44)

```mermaid
flowchart TD
    req["在 /b 上 bind 已有目录 /a"] --> src["解析源 Location"]
    src --> view["BindFs 以源 Location 提供根"]
    view --> tree["在 /b 挂入新根"]
    tree --> lookup["lookup /b/f → BindDir → /a/f"]
    lookup --> file["BindFile 把 read_at 转给源节点"]
    tree --> record["登记 source、target、选项及 peer group"]
    record --> proc["读取 /proc/self/mounts 时生成快照"]
    record --> peers["后续传播可按父挂载的组号找目标"]
```

一次动态挂载涉及两处状态。**路径查找**依赖目录节点上的挂载引用：`target.mount(&fs)` 把新挂载根接到目标目录，之后 lookup 就会跨过去。**传播、部分只读检查和 proc 快照**依赖 Starry 的全局 `ProcMountTable`。它按目标路径保留一组记录，同一路径叠挂时取最后一条。按 peer group 索引传播对象。移除时清空稳定槽位，快照按活跃槽位生成，表有变化才重建文本。[挂接与卸载](../vendor/axfs-ng-vfs/src/mount.rs#L250) · [记录与索引](../core/src/vfs/mod.rs#L42) · [快照](../core/src/vfs/mod.rs#L441)

| 用户操作 | TIP 实际做什么 |
| --- | --- |
| 普通 `mount` | 接受 `tmpfs`、`vfat` 两种类型名，均调用 `MemoryFs::new()`。记录保留调用者给的类型和来源，`vfat` 分支不会读取来源设备上的 FAT 内容。其他类型返回 `ENODEV`。[源码](../api/src/imp/fs/mount.rs#L247) |
| `MS_BIND`、递归 bind | 用源 `Location` 创建 `BindFs` 并挂到目标目录。`BindDir` 查找并包装源子节点，`BindFile` 把数据读写转交源位置。内容只有一份。置 `MS_REC` 时，另外将已登记的下级挂载按相对路径重放到新树下。[bind 视图](../core/src/vfs/simple/fs.rs#L84) · [挂接](../api/src/imp/fs/mount.rs#L519) · [重放](../api/src/imp/fs/mount.rs#L434) |
| shared、slave 和 private | 例如两个父挂载同属一个 shared 组，在其中一个的 `child` 上做 bind，代码按**父组**找到其他复制目标，再为这批新子挂载确定**子组**。另按记录的 source 寻找需要接收传播的 slave 视图。传播范围依赖登记的路径、选项及组号。[组号选择](../api/src/imp/fs/mount.rs#L543) · [传播](../api/src/imp/fs/mount.rs#L592) |
| `MS_MOVE`、`umount2` | move 在新位置挂 bind 视图、重放子挂载，再拆旧子树并改写记录。卸载从最新记录取得挂载根，shared 情况下还计算关联目标。多个位置逐步更新，中途错误可能发生在前面某一步已经生效之后。`umount2` 的 flags 参数在此实现中未使用。[move](../api/src/imp/fs/mount.rs#L72) · [卸载](../api/src/imp/fs/mount.rs#L294) |
| `MS_REMOUNT` | 更新记录中的 `ro/rw` 选项。`is_mount_readonly` 查精确目标或覆盖该路径的挂载记录，`mkdirat` 和 `unlinkat` 显式调用它。普通文件的打开与写入仍需分别沿入口核对，单看选项文本无法确认所有修改操作都受限。[remount](../api/src/imp/fs/mount.rs#L64) · [只读查询](../api/src/imp/fs/mount.rs#L370) |

根 ext4 由 ArceOS 建立，`/dev/shm` 在 devfs 内部挂接。这两条路径都绕过 `mount_all` 对四个目录的显式登记。因此 `/proc/self/mounts` 显示的是这张表已登记的记录，不能据此反推整棵挂载树。[启动登记位置](../core/src/vfs/mod.rs#L641) · [shm 子挂载](../core/src/vfs/dev.rs#L49)

<a id="walk"></a>
<a id="directory"></a>
<a id="cache"></a>

### 9. 系统调用怎样把新语义接到原有后端

**访问控制放在能看到调用者身份的入口。** 上游 `openat` 已处理创建模式、umask 和有效 UID/GID。项目在已有文件上按请求的读写方式、有效身份、附加组和权限位执行检查。创建普通文件时，若父目录设置 SGID，新文件继承父目录的 GID。`unlinkat` 则检查父目录的写入和搜索权限、sticky 位及目标类型，删除挂载点目录会返回 `EBUSY`。`faccessat2` 默认按实际身份检查，指定 `AT_EACCESS` 则用有效身份。普通文件、目录或符号链接仍由第一部分相应的节点执行实际操作。[打开与组继承](../api/src/imp/fs/fd_ops.rs#L43) · [删除](../api/src/imp/fs/ctl.rs#L692) · [访问检查](../api/src/imp/fs/stat.rs#L300)

**把打开对象共享的状态与每个 fd 的标志分开。** `dup` 的两个 fd 共享同一个文件偏移，但在 `exec` 时可以只关闭其中一个。项目增加逐 fd 的 close-on-exec 集合，`F_DUPFD_CLOEXEC` 标记新槽，普通 `dup` 清除新槽的标志，`close` 清理记录，`exec` 逐项关闭。`CLONE_FILES` 控制子进程共享表和标志集合还是复制二者。TIP 的普通文件 `openat` 入表分支尚无对应的 `O_CLOEXEC` 登记，因而这一入口和 `F_DUPFD_CLOEXEC` 的效果有别。[fd 标志](../api/src/file/mod.rs#L189) · [创建与复制](../api/src/imp/fs/fd_ops.rs#L122) · [fork 继承](../api/src/imp/task/clone.rs#L347) · [exec 关闭](../api/src/imp/task/execve.rs#L218)

**让后端接收内核缓冲。** BASE 的 `sys_read` 用 `get_as_mut_slice` 取得用户区切片后直接交给 `FileLike::read`。项目改为先读入内核临时缓冲，再用当前进程的地址空间把实际读取的字节写到用户指针。这样后端可用内核地址访问缓冲，用户区的页表转换集中在复制边界。代价是一次临时分配和一次复制。下一章用具体地址走一遍这一过程。[sys_read](../api/src/imp/fs/io.rs#L89) · [用户指针写入](../api/src/ptr.rs#L148)

**让文件写入对后续映射可见。** 普通 `read` 通过文件节点取数据，而 ELF 装载或符合条件的文件映射可复用 Starry 的文件页缓存。如果只更新后端，新映射有机会拿到旧文件的缓存页。项目用挂载设备号、inode 和 ctime 区分缓存版本，将普通文件写入放到 `begin_file_write/end_file_write` 之间，成功后按设备号与 inode 清除相关注册项。截断和重命名路径也接入失效。已经建立的映射可能继续持有旧对象。这里清理的是**可用于后续映射的文件页**。第 7.1 节中 `fsync` 写回的是 **lwext4 的脏块**，第 1 章 `lookup` 缓存的则是**名字到目录项的结果**。[普通写与失效](../api/src/file/fs.rs#L259) · [重命名后的失效](../api/src/imp/fs/ctl.rs#L1155) · [缓存注册表](../core/src/page_cache.rs#L358) · [内存管理](memory-management.md)

<a id="fs-addresses"></a>

### 10. 把文件偏移、内核地址和用户地址放在同一次读取里

挂载目录决定名字由哪一个实例解释。四种文件系统的 Rust 对象都从内核可用 RAM 中分配，没有各自预留的固定虚拟地址区。ext4 另管理卷内的块，tmpfs 把内容留在堆上，devfs 保存设备入口，procfs 保存访问任务或其他子系统的回调。下面用 TIP 的地址布局说明，磁盘块号、tmpfs 的块表键和用户指针分别在哪一步起作用。[启动内存分配](../arceos/modules/axruntime/src/lib.rs#L291) · [设备绑定](../core/src/vfs/dev.rs#L223) · [进程节点](../core/src/vfs/proc.rs#L430)

**链接时就有地址的对象。** 从工作区已有的 `code_loongarch64-qemu-virt.elf` 符号表可读出下列内核虚拟地址。数值只对应这一份 LA 镜像。用带符号的 ELF 可执行 `readelf -sW code_loongarch64-qemu-virt.elf | rg 'ROOT_FS_CONTEXT|RECLAIMABLE_FS|SHM_SYSCTL_SHMMAX'` 复核。

| ELF 段与内核虚拟地址 | 地址上放的对象 | 顺着它能找到什么 |
| --- | --- | --- |
| `.bss` · `0x9000_0000_8047_ad10` | `ROOT_FS_CONTEXT`，根文件系统上下文的一次性初始化容器 | 启动后通过根 `Location` 找到 ext4 挂载对象和根目录项。[定义](../arceos/modules/axfs-ng/src/highlevel/fs.rs#L20) |
| `.data` · `0x9000_0000_8016_f618` | `RECLAIMABLE_FS`，含锁的 tmpfs 弱引用列表 | 列表元素和各个 `MemoryFs` 实例在运行时分配。这里的固定地址属于列表本身。[注册代码](../core/src/vfs/tmp.rs#L58) |
| `.data` · `0x9000_0000_8016_f5b8` | `SHM_SYSCTL_SHMMAX`，带锁的共享内存上限 | procfs 读回调把这里的数值格式化为文本，写回调修改它。[定义](../core/src/vfs/proc.rs#L134) |

**运行时分配的对象。** `Arc::new(MemoryFs { … })`、ext4 目录节点和 `SimpleFs` 的分配地址取决于当时的空闲内存。对于内核直接映射区，项目用 `内核虚拟地址 = 客户机物理地址 + 平台偏移`。举例说，**假设**某次分配落在物理地址 `0x8200_1000`，用 RV QEMU 的偏移换算得到 `0xffff_ffc0_8200_1000`，用 LA QEMU 的偏移得到 `0x9000_0000_8200_1000`。这是同一个数值在两种平台配置下的演算；要知道某次启动时 `MemoryFs` 的实际指针，需要观察那次分配。[地址转换](../arceos/modules/axhal/src/mem.rs#L64) · [RV 偏移](../arceos/configs/platforms/riscv64-qemu-virt.toml#L23) · [LA 偏移](../arceos/configs/platforms/loongarch64-qemu-virt.toml#L28)

**用户地址。** RV 和 LA 的用户地址范围都是 `[0x1000, 0x40_0000_0000)`，用户堆基址均为 `0x5000_0000`。每个进程的页表决定其中哪些页已映射，以及它们对应哪块物理 RAM。传给 `read` 的用户指针描述本次读取的**目的地**；换一个 fd，同一块用户缓冲可以接收四种来源的字节。[RV 用户布局](../config/src/riscv64.rs#L5) · [LA 用户布局](../config/src/loongarch64.rs#L5)

#### 例：把 tmpfs 偏移 9000 的字节读到用户地址

假设 `/tmp/result` 已采用稀疏表示，文件偏移 `9000` 处存着字节 `A`，fd 3 正打开它。程序将 fd 偏移定位到 `9000`，调用 `read(3, (void *)0x50001020, 1)`。再假设进程的用户页 `0x5000_1000` 已可写，页表将它映射到物理页 `0x8300_0000`。以下物理页与用户指针均为教学示例。

1. **找源字节。** fd 3 取得已打开的 `File`。顺序读把当前位置 `9000` 传给 tmpfs 节点。由于 `9000 = 8192 + 808`，节点从键为 `8192` 的内存块取出下标 `808` 处的 `A`。这一步使用文件偏移。[顺序读](../arceos/modules/axfs-ng/src/highlevel/file.rs#L397) · [tmpfs 读块](../core/src/vfs/tmp.rs#L182)
2. **经过内核缓冲。** `sys_read` 在内核堆上申请 `kernel_buf`，把它借给后端填入数据。若这里换成 `/dev/zero` 的 fd，后端就把同一位置填为零。两次读取都沿同一个 syscall 返回路径交付字节。[sys_read](../api/src/imp/fs/io.rs#L89) · [Zero::read_at](../core/src/vfs/dev.rs#L71)
3. **写入目的页。** `UserPtr::write_bytes` 检查目的区间，调用当前进程的 `AddrSpace::write`。内核查询该进程的页表，加上页内偏移 `0x20`，得到物理地址 `0x8300_0020`，通过直接映射把字节复制到那里。调用成功返回 1，用户程序从虚拟地址 `0x5000_1020` 读到 `A`。tmpfs 保留自己的原始内容；用户缓冲此时有了一份副本。[用户指针校验与写入](../api/src/ptr.rs#L148) · [查页表并复制](../arceos/modules/axmm/src/aspace.rs#L528)

<a id="verification"></a>

### 11. 实现边界与双架构验证

| 边界 | 阅读代码时可以确定什么 |
| --- | --- |
| 双架构文件传输 | RV 与 LA 的普通 `openat/read/write` 共用上述实现。`splice` 从管道向普通文件写、未给目标偏移时，RV 调用顺序 `file.write`，LA 取当前偏移，按需先扩长，再定点写并更新偏移。两个分支都经内核缓冲搬运数据。[架构分支](../api/src/imp/fs/io.rs#L1001) · [定点写](../api/src/imp/fs/io.rs#L63) |
| 稀疏文件 | `SEEK_DATA/SEEK_HOLE` 读块内容，以块中是否存在非零字节判定 data。已分配但内容全零的块也可能被判成 hole。[源码](../api/src/imp/fs/io.rs#L272) |
| 文件锁与扩展属性 | `flock` 校验 fd 和操作后返回成功，没有保存持锁者或阻塞竞争者。xattr 系列中，列举返回空，读取返回 `ENOENT`，设置和删除返回 `ENOSYS`。fd 版本先检查 fd。[flock](../api/src/imp/fs/fd_ops.rs#L464) · [xattr](../api/src/imp/fs/xattr.rs) |

**验证矩阵（本轮未运行）**

| 场景 | 运行时应核对的结果 |
| --- | --- |
| 打开、复制和定位读 | `open10`、`dup01`、`pread01` 均列入两架构清单。另按第 6 章的例子比较独立 open、dup 和 pread 之后的偏移。 |
| 目录及同步 | `getdents01`、`fsync01` 均列入两架构清单。另在可丢弃的 ext4 镜像写入已知内容并同步，重新挂载后比对字节。 |
| 挂载视图 | 在临时目录挂 tmpfs，再 bind 到第二个目录，分别核对两侧的数据、两个 proc 挂载入口的输出、卸载后的可见目录。初赛脚本在 LA/glibc 显式跳过 `fs_bind_move*`、`fs_bind_rbind*`。[跳过条件](../src/1.sh#L154) |
| pipe 到文件 | 在两个架构分别检查 `splice` 返回的字节数、目标长度、最终偏移和内容，覆盖文件需要扩长的情况。 |

用例名称可在 [RV 清单](../src/rv_case) 与 [LA 清单](../src/la_case) 中核对。按项目流程，在竞赛 Docker 容器中先运行 `make LOG=warn rv RUN_TYPE=1 CASES="open10 dup01 pread01 getdents01 fsync01"`，再以相同 CASES 运行 `make LOG=warn la RUN_TYPE=1`。记录每个 libc 的断言、失败与跳过项。

<a id="reproduce"></a>

### 12. 对照两个版本的源码

在仓库根目录执行。前两条 Git 检查分别给出基线提交和 VFS 核心库的净差异。其余命令定位上游入口、挂载演进、proc 的实际读取路径及双架构 feature。

```sh
BASE=c0e82013acde7acfc92b3b832c8b98b6a610b14f
TIP=28bb3eabca9fa9ab5810f8b1777fa1ce945efa1e
git merge-base "$BASE" "$TIP"
git diff --exit-code "$BASE" "$TIP" -- vendor/axfs-ng-vfs
git show "$BASE":arceos/modules/axfs-ng/src/fs/ext4/inode.rs
git show "$BASE":core/src/vfs/tmp.rs
git show "$BASE":core/src/vfs/dev.rs
git show "$BASE":core/src/vfs/proc.rs
git show "$BASE":api/src/imp/fs/mount.rs
git diff --stat "$BASE" "$TIP" -- api/src/imp/fs api/src/file core/src/vfs arceos/modules/axfs-ng vendor/lwext4_rust
git log --oneline "$BASE..$TIP" -- api/src/imp/fs/mount.rs
git grep -nE 'proc_mounts_snapshot|"mounts"' "$TIP" -- core/src/vfs/proc.rs
for target in riscv64gc-unknown-none-elf loongarch64-unknown-none; do
    cargo tree --locked --offline --target "$target" -e features -i axfs-ng --depth 1
done
```
