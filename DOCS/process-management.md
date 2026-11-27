# 进程管理

shell 执行一条外部命令，内核要回答三个不同的问题：**创建了谁？现在谁能占用 CPU？退出以后谁来收走结果？** 在 Starry 中，这三个问题分别由进程与线程对象、ArceOS 调度任务、父子关系与等待队列回答。理解这层分工，就能解释为什么 `execve` 不换 PID、为什么主线程退出不一定唤醒父进程，以及为什么 `wait` 和调度器回收任务不是一回事。

阅读导航：

- [比较口径](#scope) · [上游架构与第一个用户进程](#architecture) · [BASE→HEAD 改动总览](#changes)
- [clone、fork 与 vfork](#creation) · [任务调度与阻塞](#scheduling) · [exec 更换镜像](#exec)
- [信号、进程组与停止](#signals) · [线程及进程退出](#exit) · [父进程等待与回收](#wait)
- [身份、资源与可观察性](#observability) · [双架构差异](#architectures) · [实现边界](#limits)
- [源码与历史证据](#evidence) · [验证矩阵](#validation) · [复现比较](#reproduce)

<a id="scope"></a>
## 0. 比较对象、范围与证据口径

| 项目 | 本文口径 |
| --- | --- |
| 上游基线（BASE） | 本地提交 `c0e82013acde7acfc92b3b832c8b98b6a610b14f`，提交说明为 `main.f3950798430c9573d702bf2e1f9456f985e2200f` |
| 分析目标（HEAD） | `28bb3eabca9fa9ab5810f8b1777fa1ce945efa1e`；BASE 是它的祖先 |
| 对象 | RV（RISC-V 64 位）和 LA（LoongArch 64 位）的用户进程、线程、调度任务，以及连接它们的系统调用和退出通知 |
| 证据 | 两个本地 Git 快照、系统调用分发和真实调用点、两个交叉目标的离线 Cargo feature 树。源码链接与行号指向 HEAD |

“上游已有”指 BASE，不指远端最新版；“新增”指两个快照的净差异，不据此判断个人贡献。正文区分**源码中存在、当前配置启用、运行时验证通过**。本轮只做前两类检查，未编译内核或运行 QEMU。ELF 段、COW 缺页和跨核 TLB 的底层算法见[内存管理](memory-management.md)，这里关注它们发生在进程生命周期的哪一步。

<a id="architecture"></a>
## 1. 上游进程管理的整体架构

### 1.1 CPU 调度的不是 `Process`

| 对象 | 回答的问题 | 关键状态与源码 |
| --- | --- | --- |
| `axprocess::Process` | 谁是谁的孩子？哪些线程属于同一进程？ | PID、父子关系、线程组、所属进程组、僵尸位；[process.rs](../vendor/axprocess/src/process.rs#L35) |
| `axprocess::Thread` | 本次调用来自进程内的哪个线程？ | TID 以及指向所属 `Process` 的强引用；[thread.rs](../vendor/axprocess/src/thread.rs#L7) |
| `ProcessData` / `ThreadData` | 哪些资源同进程共享，哪些跟线程走？ | 前者持有地址空间、资源作用域、进程信号管理器和子进程退出队列；后者持有线程信号管理器、`clear_child_tid`、robust list 和计时状态；[进程数据](../core/src/task.rs#L277)、[线程数据](../core/src/task.rs#L194) |
| `axtask::TaskInner` | 调度器下一次恢复谁的执行现场？ | 任务 ID、内核栈、上下文、CPU 掩码和运行状态；[task.rs](../arceos/modules/axtask/src/task.rs#L47) |

**图 1：一个用户进程有两个线程时，哪些对象有两份，哪些只有一份？** 示例取 PID 40、TID 40 和 41。箭头从持有字段的对象指向字段关联的对象；实线表示持有（内嵌、Box 或 Arc），虚线表示弱引用，不延长目标的生命周期。

```mermaid
flowchart TB
    subgraph mainThread["主线程 · TID 40"]
        taskA["TaskInner 40<br/>内核栈、寄存器上下文"]
        extA["StarryTaskExt"]
        threadA["Thread 40"]
        dataA["ThreadData 40<br/>线程信号、计时、clear_child_tid"]
        taskA -->|task_ext 代理| extA
        extA -->|thread · Arc| threadA
        threadA -->|data · Box| dataA
        dataA -.->|task · Weak| taskA
    end
    subgraph workerThread["工作线程 · TID 41"]
        taskB["TaskInner 41<br/>内核栈、寄存器上下文"]
        extB["StarryTaskExt"]
        threadB["Thread 41"]
        dataB["ThreadData 41<br/>线程信号、计时、clear_child_tid"]
        taskB -->|task_ext 代理| extB
        extB -->|thread · Arc| threadB
        threadB -->|data · Box| dataB
        dataB -.->|task · Weak| taskB
    end
    threadA -->|process · Arc| proc["Process 40<br/>PID、亲子关系、线程组"]
    threadB -->|process · Arc| proc
    proc -->|data · Box| pd["ProcessData · 两个线程共用一份"]
    pd -->|aspace| vm["AddrSpace<br/>用户地址空间"]
    pd -->|scope| scope["Scope<br/>fd 表、文件系统上下文"]
    pd -->|signal| sig["ProcessSignalManager<br/>进程级信号"]
```

**顺着工作线程读图：** TID 41 调用 `getpid()`，沿 `TaskInner 41 → StarryTaskExt → Thread 41 → Process 40`，得到 **40**。要找它退出时应清零的用户地址，则在 `Thread 41` 处转向自己的 `ThreadData 41.clear_child_tid`，不会读到主线程的地址。`ProcessData` 不是另一个进程，而是 Starry 挂在这个 `Process.data` 槽位里的资源对象；`ThreadData` 与 `Thread` 同理。参见[实际装配](../src/entry.rs#L47)和[沿当前任务取两类数据](../core/src/task.rs#L90)。

**图 2：以同一个 Process 40 为中心，区分三种“成员关系”。** 父子关系决定谁能等待谁，线程组记录进程内的线程，而进程组和会话用于作业控制。这三种关系可以同时存在，不是同一棵树的三个层级。

```mermaid
flowchart LR
    parent["父 Process"] -->|children · 强引用| proc["Process 40"]
    proc -.->|parent · Weak| parent
    proc -->|tg · 内嵌| tg["ThreadGroup"]
    tg -.->|threads · 按 TID 弱索引| threads["Thread 40、41"]
    threads -->|process · Arc| proc
    proc -->|group · Arc| pg["ProcessGroup · PGID"]
    pg -.->|processes · 按 PID 弱索引| proc
    pg -->|session · Arc| session["Session · SID"]
    session -.->|process_groups · 按 PGID 弱索引| pg
```

用户任务的引用链是 `Task → StarryTaskExt → Thread → Process`。反方向，`ThreadData` 只保存指向任务的**弱引用**；从 TID 找线程，不等于一定还能取得可运行任务。全局线程、进程、进程组、会话表也用弱引用做索引。真正让已退出孩子留在进程树上的，是父进程 `children` 表中的**强引用**，而不是全局 PID 表。见[扩展与反查](../core/src/task.rs#L71)、[全局登记](../core/src/task.rs#L499)、[父子关系](../vendor/axprocess/src/process.rs#L42)。

从用户态看，`getpid()` 读所属 `Process.pid`，`gettid()` 读当前调度任务 ID，`getppid()` 沿 `Process.parent` 取父 PID。新进程用首线程任务 ID 作为 PID，所以主线程起初 `PID == TID`；同一进程的后续线程有自己的 TID，却报告同一 PID。不要把**线程组**（共享 PID 的线程）与**进程组**（使用 PGID 的一组进程）混淆。见[三个身份查询](../api/src/imp/task/thread.rs#L6)。

#### 1.1.1 `data` 是怎样挂到对象上，又怎样取回的？

“挂载”在这里就是**把一个值的所有权交给对象的字段**，不是把它记进 PID/TID 表。`axprocess` 定义通用的 `Process` 和 `Thread`，两者各有一个私有字段 `data: Box<dyn Any + Send + Sync>`。字段类型没有写死为 Starry 的结构；创建对象的代码决定里面装什么。对普通 Starry 用户进程装的是 `ProcessData`，对它的每个用户线程装的是各自的 `ThreadData`。

**第一步：把数据交给构造器。** 把[首个用户进程的创建代码](../src/entry.rs#L38)拆开，关键操作如下（`process_data` 是前面刚构造的值）：

```rust
let process = init_proc().fork(tid).data(process_data).build();

let thread_data = ThreadData::new(process.data::<ProcessData>().unwrap());
let thread = process.new_thread(tid).data(thread_data).build();
```

这三行里有两个同名但方向相反的 `data` 方法：

| 写法 | 接收者 | 实际动作 |
| --- | --- | --- |
| `.data(process_data)` / `.data(thread_data)` | **构造器** | 消费构造器和值，用 `Box::new(data)` 替换默认的 `Box::new(())`，返回新构造器。随后 `build()` 将这个 Box 移入最终对象的 `data` 字段，并返回 `Arc<Process>` 或 `Arc<Thread>`；不再复制一份数据 |
| `process.data::<ProcessData>()` | **已建好的对象** | 调用 `downcast_ref::<ProcessData>()` 检查盒中值的实际类型。匹配返回 `Some(&ProcessData)`，不匹配返回 `None`。取出的是借用，不是移出或复制 |

对照源码：[进程构造器写入与 build](../vendor/axprocess/src/process.rs#L291)、[进程对象读取](../vendor/axprocess/src/process.rs#L55)、[线程构造器写入与 build](../vendor/axprocess/src/thread.rs#L64)、[线程对象读取](../vendor/axprocess/src/thread.rs#L24)。例如，内部 init 只调用 `new_init(...).build()`，没有设置数据，盒中仍是 `()`；它不是装有 `ProcessData` 的用户进程。

**第二步：把线程挂到调度任务上。** `process.new_thread(tid)` 已经把所属进程的 `Arc` 交给线程构造器，所以建好的 `Thread` 一边持有自己的 `data`，一边通过 `process` 字段指回所属进程。`ThreadData::new(&ProcessData)` **没有把进程数据装进线程数据**：它只借用进程数据完成初始化，例如复用进程信号管理器的 `Arc`。[启动代码](../src/entry.rs#L55)随后将持有 `Arc<Thread>` 的 `StarryTaskExt` 封装为 `TaskExtProxy`，放入 `TaskInner.task_ext`，再把任务送进调度器。此前的 `add_thread_to_table` 只是让别人能按 ID 找到对象，不负责装配这些字段。

**第三步：从正在运行的任务取回数据。** 系统调用可以从 `current()` 出发，不必再按 ID 查表。两条路径只在最后分叉：

```text
current() → TaskInner.task_ext → StarryTaskExt.thread → Thread
                                                        ├─ data::<ThreadData>()           → 当前线程独有的数据
                                                        └─ process().data::<ProcessData>() → 同进程线程共享的数据
```

这就是 [`thread_data()` 与 `process_data()`](../core/src/task.rs#L103) 的实现。比如读取当前程序的可执行路径，应走第二条路径找 `exe_path`；若在 `Thread` 上直接调用 `data::<ProcessData>()`，类型检查只会得到 `None`，不会自动转到所属进程。创建第二个线程时也一样：[`CLONE_THREAD` 分支](../api/src/imp/task/clone.rs#L212)复用原来的 `Process`，但仍[创建并装入新的 `ThreadData`](../api/src/imp/task/clone.rs#L376)。因此两个线程读到的是同一份进程数据，却各有自己的线程数据。

### 1.2 从内核入口到第一个用户进程

```mermaid
flowchart TD
    Boot[主 CPU 在启动栈上执行内核代码] --> A[调度器将当前执行登记为 main 任务]
    A --> B[Starry 创建第一个 Process：内部 init 根对象]
    B --> C[挂载 VFS，选择 BusyBox 和启动参数]
    C --> D[run_user_app 加载 ELF，准备用户栈和 Task]
    D --> E[创建第一个用户 Process：根的子进程，并建立首线程]
    E --> F[spawn_task 将任务送入就绪队列]
    F --> G[调度到该任务，enter_uspace 进入用户态运行 BusyBox]
    G --> H[shell 通过 clone 创建后续子进程]
    H --> I[子进程通过 execve 换成外部程序，PID 不变]
```

1. **CPU 先执行指令，此时还没有进程。** 在 QEMU 的 [RV 入口](../arceos/modules/axhal/src/platform/riscv64_qemu_virt/boot.rs#L33)或 [LA 入口](../arceos/modules/axhal/src/platform/loongarch64_qemu_virt/boot.rs#L52)，主 CPU 从 `_start` 使用启动栈，经平台的 `rust_entry` 进入 ArceOS 的 `rust_main`。这段执行不需要 PID、用户栈或用户 ELF。
2. **先有调度任务，再有进程。** [运行时](../arceos/modules/axruntime/src/lib.rs#L181)初始化分配器、内存管理和平台设备，随后初始化调度器。[主 CPU 的调度队列](../arceos/modules/axtask/src/run_queue.rs#L660)先建备用的 `idle`，再用 `TaskInner::new_init("main".into())` 把已经在执行的启动代码登记为当前 `Running` 任务。它没有切换到另一个线程。其余启动工作完成后，[运行时直接调用 Starry 的 `main()`](../arceos/modules/axruntime/src/lib.rs#L279)。
3. **第一个进程对象，在挂载 VFS 之前创建。** 此时 `axtask::current()` 就是上述内核任务。Starry 执行 [`Process::new_init(当前任务 ID).build()`](../src/main.rs#L122)：`new_init` 返回构造器，`build` 创建没有父进程的 `Process` 并[保存到全局 `INIT_PROC`](../vendor/axprocess/src/process.rs#L324)。以后调用 `init_proc()` 是取这个对象，不是再创建一次。这里没有加载程序，也没给根进程建用户线程。
4. **第一个用户进程，由内核直接装配。** [挂载 VFS](../src/main.rs#L132) 后，Starry 选定 BusyBox 及其参数；通常是 `busybox sh -c <脚本文本>`，也有交互式 `sh -i` 分支。脚本文本不是另一个进程。[`run_user_app`](../src/entry.rs#L13) 先在新地址空间加载 ELF，得到入口、用户栈顶和线程指针，再建立用户任务并设置页表根。真正建立用户 `Process` 的一行是 [`init_proc().fork(tid).data(process_data).build()`](../src/entry.rs#L47)：它将新进程挂在根下面，用新任务 ID 同时作为子 PID 和首线程 TID。这里的 `fork` 是**内核对象的构造方法**，没有用户发起系统调用，也没有复制根进程的用户镜像。
5. **建好进程，不等于已经在用户态运行。** 内核再创建首线程，关联 `ThreadData`，通过 `StarryTaskExt` 将线程连到任务，然后 [`spawn_task`](../src/entry.rs#L57) 入队。调度器选中它时，任务的[入口闭包调用 `enter_uspace`](../core/src/task.rs#L63)，CPU 才开始执行所加载镜像的用户态入口。原先的内核 `main` 则调用 `task.join()` 等这个首任务，而不是变成了 shell。

### 1.3 贯穿本文的例子：shell 启动一个子命令

**后续进程不再由启动代码调用 `run_user_app`。** 已经在用户态运行的程序可以发起系统调用。以 shell 用普通 fork 语义启动一条外部命令为例（不是每条命令都要建进程，例如 shell 可自己执行内建命令）。假设单线程 shell 的 PID 是 40，新任务 ID 是 51：

1. shell 通过 `clone` 陷入内核。[`sys_clone`](../api/src/imp/task/clone.rs#L171) 从 shell 的系统调用现场构造子任务；普通 fork 分支以 shell 为父进程，复制其地址空间，建立新的 `ProcessData`、`Process` 和首线程，再把任务加入就绪队列。父线程得到 `51`；子线程从相同的系统调用返回点看到 `0`。此时除内部根外，已有 shell 和孩子两个用户进程。若指定 `CLONE_THREAD`，则复用 shell 的 `Process`，新增的是线程，不是子进程。
2. 子进程 `execve` 装入命令。变的是 PID 51 的程序、用户栈和执行入口；父进程仍然是 40，内核没有再创建 PID 52。
3. shell 调用 `wait4(51, ...)`。如果 51 仍在运行，睡下的是 **shell 的调用线程**，不是子进程。
4. 若 51 的唯一线程直接执行 `sys_exit(7)`，退出状态是 `7 << 8`，即 `0x0700`。进程变为僵尸，父线程被通知；普通 `wait4` 返回 **PID 51**，而 `0x0700` 写入状态指针。返回值和退出状态不是同一个数。`exit_group` 的状态传播另见第 7 节。

<a id="changes"></a>
## 2. BASE→HEAD 的改动总览

| 路径 | BASE 已有 | HEAD 的主要净变化 |
| --- | --- | --- |
| 对象与资源 | `TaskExt` 连接任务和线程；父子树、进程组、会话、按进程切换资源作用域 | `ProcessData` 增加[真实、有效、保存的 UID/GID 及补充组](#observability)，以及 stop 状态、逐子进程的 vfork 完成通知和组退出码；`vendor/axprocess` 的对象实现未变 |
| `clone` | 按 `THREAD/VM/FILES/FS` 决定创建或共享；设置子返回值、栈和 TLS | 非线程 vfork 改用独立地址空间并等待子进程；补充凭据、CLOEXEC 标志及共享内存/文件映射登记的继承 |
| `execve` | 多线程直接 `EAGAIN`；单线程先撤销旧映射再装载；只改 IP/SP | 请求兄弟线程退出并等待调度静止点；先构造新空间，再发布；重建寄存器、关闭 CLOEXEC fd |
| `exit/exit_group` | 线程自行移出线程组；最后一个线程发布僵尸状态；组退出向兄弟发信号 | 先发布组退出请求，主动唤醒阻塞任务；最后线程清理 fd 和映射、填充 `SIGCHLD` 信息；RV/LA 的地址空间回收分流 |
| `wait` 与信号 | 按 PID/PGID 筛选孩子、识别僵尸、支持非阻塞和不回收查询 | `wait_until` 同时检查僵尸与可报告的 stop；拒绝未知选项；补上 `SIGCONT` 唤醒路径 |

<a id="creation"></a>
## 3. 创建：同一个 `clone` 入口，三种不同结果

### 3.1 先判断对象，再判断共享什么

在 RV 和 LA 的[系统调用分发](../src/syscall.rs#L436)中，这条路径的入口是 `clone`；单独的 `Sysno::fork` 分支只为 x86_64 编译。下文的 “fork” 指用 `clone` 表达的普通子进程语义，不代表两个目标都存在独立的 fork 系统调用。`clone3` 在本快照明确返回 `ENOSYS`。

| 典型请求 | 是否创建新 `Process` | 地址空间 | 创建者何时从 `clone` 返回 |
| --- | --- | --- | --- |
| 普通 fork：无 `THREAD/VM/VFORK`，退出信号 `SIGCHLD` | 是，以新 TID 作 PID | `try_clone()` 构造独立容器；私有页策略依架构配置 | 发布新任务后，不等孩子 `exec` 或退出 |
| 线程：`THREAD + VM + SIGHAND` | 否，只向已有进程加入线程 | 使用已有进程的页表根和 `ProcessData` | 发布新任务后返回新 TID |
| 非线程 `VFORK`，常与 `VM` 并用 | 是 | **即使带 `VM` 也走 `try_clone()`** | 等这个孩子成功 `exec` 或退出 |

还有第四种容易漏掉的组合：**只共享 VM，不共享线程组**。只要带 `VM` 而不带 `THREAD/VFORK`，代码会新建 `Process`，但克隆同一个 `Arc<Mutex<AddrSpace>>`。因此“PID 不同”不能作为“地址空间独立”的判据。见[两层分支](../api/src/imp/task/clone.rs#L212)。

### 3.2 一次创建在什么时候对外可见？

[`sys_clone`](../api/src/imp/task/clone.rs#L120) 把 flags 的低 8 位解释为退出信号，再从父 `TrapFrame` 构造子用户现场：提供了栈才改 SP，设置 `CLONE_SETTLS` 才改线程指针，子返回值置零。`CLONE_THREAD` 要求同时有 `VM` 和 `SIGHAND`。随后分配新任务，选定或构造进程，再创建并登记线程、安装 `StarryTaskExt`，最后 [`spawn_task`](../api/src/imp/task/clone.rs#L400) 入队。`PARENT_SETTID` 在父调用路径写入；`CHILD_SETTID` 由[子任务入口闭包](../core/src/task.rs#L44)写入。两次写入发生在不同的执行上下文。

对**新进程**，资源继承并非简单地克隆整个 `ProcessData`：

| 资源 | HEAD 的实际选择 |
| --- | --- |
| 父子关系 | 通常新进程挂到调用者名下；`CLONE_PARENT` 改挂到调用者的父进程。新线程不创建父子边 |
| fd 表、CLOEXEC 标志表、文件系统上下文 | `CLONE_FILES` 共享两张 fd 相关表，否则复制表项和标志集合；复制表项不代表复制打开的文件对象。`CLONE_FS` 单独决定是否共享 FS 上下文 |
| 凭据与资源限制 | 显式复制真实/有效/保存 UID、GID、补充组和 umask。`rlim` 在 `ProcessData::new` 中走默认值，当前 `sys_clone` 未显式复制父进程改过的限制 |
| 信号与映射 | 非线程分支带 `SIGHAND` 时取所选父进程的 actions，否则用默认表，并非复制父进程已经安装的处理器。新进程还登记继承的 SysV shm 附着与文件映射元数据，以便后续 detach、回写或退出 |

源码：[资源选择与继承](../api/src/imp/task/clone.rs#L289)、[作用域内的 fd/FS 与映射登记](../api/src/imp/task/clone.rs#L344)、[新进程默认值](../core/src/task.rs#L354)。

### 3.3 为什么把 vfork 等待队列放在孩子身上？

设父进程有线程 A、B，各自创建孩子 X、Y。如果两者等待父进程上的同一个“已完成”布尔值，X 完成时就无法表达“只允许 A 继续”。HEAD 的做法是：A 在 **X 的** `vfork_wq` 上等 **X 的** `vfork_done`；B 对 Y 同理。子进程成功 exec 或最后退出时先写完成标志（Release），再通知；父线程用 Acquire 检查条件。因此即使孩子先完成，父线程后开始等待，也能从标志看到结果。exec 失败返回旧程序本身不是完成事件。

“父线程要等”和“父子共享同一份 VM”是两项独立约定。本项目保留前者，但非线程 vfork 特意不做后者：否则子进程 exec 时替换共享容器的内容，也会替换父进程恢复时要用的镜像。见[创建者等待](../api/src/imp/task/clone.rs#L417)、[exec 完成通知](../api/src/imp/task/execve.rs#L284)、[退出通知](../api/src/imp/task/exit.rs#L328)。

<a id="scheduling"></a>
## 4. 调度：就绪、阻塞和退出请求

[任务状态](../arceos/modules/axtask/src/task.rs#L25)只有 `Ready`、`Running`、`Blocked`、`Exited`。新任务入就绪队列后，选中才进入 `Running`；主动让出或被抢占可回到就绪队列，等待事件会进入 `Blocked`，唤醒后是 `Ready` 而非直接 `Running`。**僵尸不是第五种任务状态**。任务切换还执行 `StarryTaskExt.on_leave/on_enter`：离开旧任务的资源作用域，安装新进程的作用域。这样，两个进程都访问名为 `FD_TABLE` 的接口，却可得到各自的 fd 表。见[切换点](../arceos/modules/axtask/src/run_queue.rs#L557)、[作用域钩子](../core/src/task.rs#L77)。

两个交叉目标当前都启用 `sched_rr`。内核选的是时间片为 **5 个调度 tick** 的轮转调度器，并非 5 毫秒的承诺。RR 从就绪队首取任务；时间片用完后重置并排回队尾，有剩余时间片且因抢占回队的任务则可放回队首。这个**编译时算法**不等于用户程序可以用 `sched_setscheduler` 动态切到实时策略。见[调度器选择](../arceos/modules/axtask/src/api.rs#L31)、[RR 队列实现](../vendor/scheduler/src/round_robin.rs#L92)。

`execve` 和 `exit_group` 共用一条重要路径：[`request_task_exit`](../arceos/modules/axtask/src/api.rs#L222) **请求退出，而不代替另一线程退出**。它先置 `exit_pending`；已阻塞的任务被移回就绪队列，运行中的任务在启用抢占时设置抢占标记。等待路径在[持队列锁检查条件](../arceos/modules/axtask/src/wait_queue.rs#L93)和[进入阻塞](../arceos/modules/axtask/src/run_queue.rs#L395)时都考虑退出请求，避免目标刚被唤醒又睡回去。目标从用户态陷入内核后，在 [POST_TRAP 回调](../api/src/signal.rs#L129)检查标志，走本线程的 `do_exit`。置标志不是同步销毁，也不保证目标已经离开 CPU。

<a id="exec"></a>
## 5. exec：换程序，不换进程

| 阶段 | HEAD 做什么 | 为什么有这一步 |
| --- | --- | --- |
| 取参数 | 将用户态路径、argv、envp 读成内核持有的值 | 新镜像发布后，旧地址空间中的指针不再适合作为输入 |
| 收束兄弟线程 | 向其他线程请求退出，同时等待线程组只剩自己，且收集到的兄弟任务均不再 `on_cpu`；最多让出 100,000 次，未满足返回 `EBUSY` | 兄弟可以先从线程组移除，但其 CPU 还在旧上下文的切换尾声；只数线程不够 |
| 准备新镜像 | 查文件与执行位，在独立的新 `AddrSpace` 建立 trampoline、加载 ELF 和栈 | 与 BASE 先拆旧映射不同，装载失败时旧映射还在 |
| 发布与收尾 | 设置任务和硬件页表根，交换地址空间并执行跨核 TLB 失效，然后释放旧空间；更新进程映像路径、关闭 CLOEXEC fd、重建用户寄存器，最后通知 vfork 创建者 | 下次回用户态从新程序入口执行；子进程 PID 和父子关系不变 |

源码：[兄弟线程的两个等待条件](../api/src/imp/task/execve.rs#L91)、[构造与提交新空间](../api/src/imp/task/execve.rs#L174)、[CLOEXEC 与用户寄存器](../api/src/imp/task/execve.rs#L217)。例如，管道某端设了 CLOEXEC，它不应成为新命令的隐形持有者；否则另一端可能一直等不到 EOF。

**失败边界是“装载失败不拆旧映射”，不是“失败无副作用”。** 请求兄弟线程退出发生在验证目标文件之前；处理 CLOEXEC 的 `close_file_like(fd)?` 又在切换页表之后。仅由这份代码，不能保证 exec 失败时原线程组完整，也不能声称提交后的所有操作都可回滚。此处也没有非 leader 调用 exec 时把其 TID 改为 PID 的步骤。

<a id="signals"></a>
## 6. 进程组、会话与信号如何衔接

`ProcessGroup` 聚合多个进程，`Session` 聚合进程组；普通 fork 的孩子最初沿用父进程的组。`getpgid/getsid` 沿对象关系读取，`setpgid/setsid` 调用组迁移或会话创建逻辑。它们不是线程调度接口。例如 `kill(0, sig)` 面向调用者的**进程组**，不是仅给本进程的所有线程发信号。见[组和会话操作](../api/src/imp/task/job.rs#L6)、[组的继承](../vendor/axprocess/src/process.rs#L301)。

信号要分清“入队”和“执行动作”。[`kill`](../api/src/imp/signal.rs#L143)按 PID 或 PGID 选择进程，`tkill` 按 TID，`tgkill` 对非零信号还核对 TID 属于指定进程。进程定向信号进入 `ProcessSignalManager`，发送路径同时唤醒进程的私有 futex 等待者；线程定向信号进入对应 `ThreadSignalManager`。普通的信号入队不等于目标当场退出。返回用户态前的[信号检查](../api/src/signal.rs#L59)才按处置方式执行 handler、终止、停止或继续等动作。

**停止 ≠ 退出。** 默认 stop 动作先在 `ProcessData` 写入信号号和待报告标志，通知父进程的 `child_exit_wq`，再让处理该动作的线程睡在 `stop_wq`。父进程可用 `WUNTRACED` 观察；进程定向 `SIGCONT` 的发送路径会清除停止状态并唤醒它。没有移除线程或发布僵尸状态。这里实现的是最小 stop/continue；不能由一个线程睡眠推导出整个多线程进程已同步停住，也不能推导出完整的终端作业控制。见[停止和恢复](../core/src/task.rs#L435)、[信号发送与恢复](../api/src/signal.rs#L170)。

<a id="exit"></a>
## 7. 退出：谁有权宣布进程结束？

1. **每个线程清自己的状态。** `do_exit` 若能向 `clear_child_tid` 地址写零，就通知该地址上的一个 futex 等待者；随后尝试处理 robust list。这与父进程的 `wait4` 不同：前者服务于等待线程结束的用户态代码。
2. **组退出才要求兄弟一起离开。** `sys_exit` 和 `sys_exit_group` 都把普通退出码左移 8 位。后者经 `prepare_group_exit` 用原子比较交换发布首个组退出码，由成功者设置组退出标志、给兄弟任务发退出请求和 `SIGKILL`。exec 收束兄弟时不发布组退出码，否则留下来执行新程序的线程也会被当作组退出的一员。
3. **最后一个线程负责进程级清理。** 每个线程调用自己的 `Thread::exit`，从同一线程组移除自己；它返回“组已空”而非“我是 leader”。只有返回真才清理 fd 表和 CLOEXEC 集合、关闭文件、尝试回写共享文件映射，调用 `Process::exit`，再通知父进程、完成 vfork 等待并清理 shm/文件映射登记。进程若普通退出，leader 先退而工作线程仍活着时，父进程还不能回收它。
4. **进程树和调度器分别收尾。** `Process::exit` 发布僵尸状态，并把尚存孩子改挂到内部 init。可发送退出信号时，默认的 `SIGCHLD` 路径填入子 PID、UID 和状态；是否睡在 `child_exit_wq` 与是否安装信号处理器是两件事。随后 `axtask::exit` 将普通用户任务标记 `Exited`，通知 `join` 等待者，放入 `EXITED_TASKS`，由调度器 GC 在任务只剩最后一个强引用时释放。

源码：[组退出请求](../api/src/imp/task/exit.rs#L52)、[线程移除](../vendor/axprocess/src/thread.rs#L32)、[进程变僵尸与托孤](../vendor/axprocess/src/process.rs#L207)、[任务退出](../arceos/modules/axtask/src/run_queue.rs#L355)、[任务 GC](../arceos/modules/axtask/src/run_queue.rs#L611)。

**退出状态有两处存储，不能只看通知。** `prepare_group_exit` 把状态写到 Starry 的 `ProcessData.group_exit_code`，用于兄弟退出和填充 `SIGCHLD`；`wait4` 却读 axprocess 的 `ThreadGroup.exit_code`。HEAD 先调用 `Process::group_exit()` 设置 `group_exited`，而 `Thread::exit(code)` 仅在 `!group_exited` 时更新后一个字段。因此组退出时，`wait4` 读到的可能是初始值或之前某线程留下的状态；收到 `SIGCHLD` 并不能证明非零退出码也传对了。这个区别不影响第 1.3 节单线程直接 `sys_exit` 的例子。见[状态写入条件](../vendor/axprocess/src/thread.rs#L32)、[状态读取点](../api/src/imp/task/wait.rs#L124)。

<a id="wait"></a>
## 8. wait：选孩子、等事件、取走状态

RV/LA 的 `wait4` 分发到 [`sys_waitpid`](../api/src/imp/task/wait.rs#L75)。它先取调用进程的**直接子进程**快照，再筛选；不是从全局 PID 表任意挑一个僵尸。`pid > 0` 指定子 PID，`-1` 表示任一孩子，`0` 选与调用者同进程组的孩子，`< -1` 按 `-pid` 选 PGID；`i32::MIN` 单独返回 `ESRCH`。默认只等退出信号是 `SIGCHLD` 的孩子，`__WCLONE` 切换类别，`__WALL` 包含两类。

| 当前观察结果 | 返回给父线程的结果 | 是否消费 |
| --- | --- | --- |
| 没有符合选择条件的孩子 | `ECHILD`，即便设置了 `WNOHANG` | 无 |
| `WUNTRACED` 且有待报告的 stop | 返回子 PID，写入 `0x7f \| (signo << 8)` | 默认消费这次 stop，不删除孩子；`WNOWAIT` 保留事件 |
| 孩子已经是僵尸 | 返回子 PID，写入保存的退出状态 | 默认 `child.free()` 从父进程 `children` 摘除；`WNOWAIT` 只读 |
| 有孩子但没有可报告事件 | `WNOHANG` 让出一次 CPU 后返回 `0`；否则在父进程的 `child_exit_wq` 等待 | 醒来后重新检查条件 |

所以，`wait4` 返回 `0` 表示“有合适的孩子，暂时没结果”，而非“没有孩子”；`free()` 解除的是**亲子引用**，不是释放某个 CPU 正在使用的内核栈。分发只传 `pid/status/options`，不写 `wait4` 第四参数 `rusage`。`WCONTINUED` 虽在标志定义中，等待循环没有产生 continued 状态的分支。见[分发](../src/syscall.rs#L448)、[等待循环](../api/src/imp/task/wait.rs#L115)、[从父表摘除](../vendor/axprocess/src/process.rs#L230)。

<a id="observability"></a>
## 9. 身份、资源与可观察性

这里的“身份”指**进程以哪个用户、哪些用户组的资格操作资源**，不是 PID、TID 或作业控制的 PGID。HEAD 在 `ProcessData` 增加了六个 ID 和一张组列表：

| 类型 | 字段 | 本项目中的用途 |
| --- | --- | --- |
| 真实身份 | `uid`、`gid` | 记录进程的真实用户和主组，供 `getuid/getgid` 查询。文件访问检查未指定 `AT_EACCESS` 时选用这对 ID。 |
| 有效身份 | `euid`、`egid` | 表示当前按谁的权限执行。比如 `execve` 用它们与文件属主、属组比较，选择检查哪一组执行位；`faccessat2` 的 `AT_EACCESS` 路径也选用这对 ID。 |
| 保存的身份 | `suid`、`sgid` | 记录允许切回的用户或组身份，不直接决定文件能否执行。`setresuid/setresgid` 判断非特权调用者能否切换时，会检查请求值是否属于已有的真实、有效或保存 ID。 |
| 补充组 | `supplementary_gids` | 主组之外的组成员列表，可通过 `getgroups/setgroups` 查询或设置。例如判断 SysV 共享内存的组权限时，也会检查该列表是否包含共享段的属组或创建者组。 |

例如，进程的 `uid=1000`、`euid=1000` 即使不变，也可能因属于补充组 2000，在访问属组为 2000 的共享内存时按组权限而非“其他用户”权限判断。反过来，不能假定所有权限检查都用了补充组：当前 `execve` 的执行位选择只比较 `egid` 与文件属组。普通 fork 会把这些凭据复制给子进程；同进程线程则读同一个 `ProcessData`。见[文件访问检查](../api/src/imp/fs/stat.rs#L321)、[执行权限](../api/src/imp/task/execve.rs#L20)、[身份切换](../api/src/imp/task/ctl.rs#L51)、[共享内存组匹配](../api/src/imp/ipc/shm.rs#L220)、[clone 继承](../api/src/imp/task/clone.rs#L307)。

**沿一次 `openat` 看凭据怎样参与判断。** 用户程序打开一个已有普通文件时，[分发器](../src/syscall.rs#L134)进入 `sys_openat`；它[取得当前进程的 `euid/egid`](../api/src/imp/fs/fd_ops.rs#L158)，再把这两个值与文件元数据中的 `meta.uid/meta.gid` [一起传给权限检查](../api/src/imp/fs/fd_ops.rs#L207)。前者是“谁在请求”，后者是“文件属于谁”。对非 root 的普通读请求，[检查函数](../api/src/imp/fs/fd_ops.rs#L43)先比属主；非属主再查有效组或补充组，最后才用 other 权限位。选中的类别没有读位就返回 `EACCES`；这个判断不读取 `suid/sgid`。

另外有些调用只**传递身份**，不做鉴权：例如 [`clone`](../api/src/imp/task/clone.rs#L307) 把凭据复制给新进程；[构造普通信号信息](../api/src/imp/signal.rs#L138)时用发送者的 `euid`，而[退出通知 `SIGCHLD`](../api/src/imp/task/exit.rs#L319) 记录的是退出子进程的真实 `uid`。

| 观察或控制接口 | 可以看出什么 | 不能据此推断什么 |
| --- | --- | --- |
| [`/proc/<pid>`、`/proc/self/exe`、`status`](../core/src/vfs/proc.rs#L320) | 数字 PID 目录先取进程，再优先选 leader、否则选一个活线程；`exe` 从所属进程取得，`status` 区分 Tgid 和 Pid | `status` 的 UID/GID 行是固定的零，不等于实际凭据；僵尸可能仍可 wait，却因不再有线程而打不开其 PID 目录 |
| [`get_process(1)`](../core/src/task.rs#L549) | 先查真实索引，再尝试内部 init；必要时把 1 作为最低 PID 活跃进程的查询别名 | 别名不会改进程的真实 PID、父子关系或任务 ID |
| [身份与 capability](../api/src/imp/task/ctl.rs#L19) | `setreuid/setresuid` 等操作更新进程凭据；创建新进程时有显式继承路径 | `capget` 写固定全 1 的能力字段，`capset` 校验头部后不保存能力集，不是完整 capability 模型 |
| [调度 ABI](../api/src/imp/task/schedule.rs#L100) | affinity 读写当前任务真实 CPU 掩码；get 返回实际写回字节数 | 两个 affinity 接口均忽略 `pid`；`sched_getscheduler(0)` 报 `SCHED_OTHER`，`sched_setscheduler` 对可接受参数返回成功，但不更换内核 RR 算法 |

<a id="architectures"></a>
## 10. 双架构差异：同一进程语义，不同执行路径

| 位置 | RV | LA |
| --- | --- | --- |
| 普通 fork / 非线程 vfork 的私有页 | 默认 `axmm/cow` 启用，写时再复制 | 默认未启用 `cow`；同样走 `try_clone`，不能把独立容器一律叫作 COW |
| 创建新任务 | `sys_clone` 参数末两项依次为 TLS、child TID | 顺序是 child TID、TLS；额外把当前浮点现场继承到子任务的 `TaskContext` |
| exec 与并发镜像操作 | 写当前用户页表根，重建用户现场 | 重建现场时还设置 argc/argv/envp 参数寄存器；复制地址空间的 fork 与 exec 使用同一把 `LA_PROCESS_IMAGE_GATE`。诊断节流在相应启动路径让出 16 次，不是 vfork 正确性的条件 |
| 最后线程退出 | 不在 `do_exit` 内主动拆用户映射，依赖对象引用释放 | 若地址空间 `Arc` 没有其他持有者，会尝试 `unmap_user_areas()`；共享容器时不如此处理 |

依据：[条件依赖](../core/Cargo.toml#L46)、[地址复制](../arceos/modules/axmm/src/aspace.rs#L761)、[clone ABI](../api/src/imp/task/clone.rs#L120)、[LA 门闩与节流](../api/src/imp/task/mod.rs#L24)、[exec 寄存器](../api/src/imp/task/execve.rs#L234)、[LA 退出清理](../api/src/imp/task/exit.rs#L166)。两目标启用 `axtask/smp` 说明相应代码参与编译，不说明实测有多个 CPU；例如 [Makefile](../Makefile#L9) 的 `RUN_TYPE=1` 默认给两种 QEMU 各一个核。

<a id="limits"></a>
## 11. 实现状态与优先复核项

| 容易误判的说法 | 按 HEAD 源码可得的结论 |
| --- | --- |
| “线程退出后父进程就会收到 SIGCHLD” | `clear_child_tid` 面向线程等待者；父进程退出事件由真正的最后线程发布，退出信号还取决于创建时的设置 |
| “vfork 的孩子 exec 之后就可以 wait 回收” | exec 成功只解除 vfork 创建者的等待；子进程继续运行，直到退出才可能被当作僵尸回收 |
| “`exit_group` 原子保存了状态，`wait4` 必然读到同一值” | 两条路径读写不同对象的字段，应同时核对通知状态与 wait status，而非只看进程有没有退出 |
| “支持多线程 exec 就等于完全兼容” | 有退出请求和双条件等待，仍有 `EBUSY`、失败后的兄弟线程状态、非 leader 身份和提交后出错等边界 |
| “能识别 `CLONE_NEW*` 就做了命名空间隔离” | `sys_clone` 对非特权请求返回 `EPERM`；未见为特权请求构造独立 PID 等命名空间的路径 |

<a id="evidence"></a>
## 12. 文件与历史证据索引

| 入口 | BASE 行号 | HEAD 入口 | 对照时看什么 |
| --- | ---: | --- | --- |
| `sys_clone` | 83 | [clone.rs:120](../api/src/imp/task/clone.rs#L120) | 先区分线程与进程，再看 `VM` 与 `VFORK` 的组合 |
| `sys_execve` | 14 | [execve.rs:51](../api/src/imp/task/execve.rs#L51) | 原地拆映射变为构造后替换；线程数与 `on_cpu` 分开检查 |
| `do_exit` | 18 | [LA:99](../api/src/imp/task/exit.rs#L99)、[RV:217](../api/src/imp/task/exit.rs#L217) | 区分每线程工作、最后线程工作和架构特有清理 |
| `sys_waitpid` | 58 | [wait.rs:75](../api/src/imp/task/wait.rs#L75) | 基线已可 reap；增量是 stop 事件、条件等待和参数检查 |

历史线索：`3ccf62e` 涉及 stop/wait；`20bf64b` 的同步变更包含兄弟线程退出请求和逐子进程 vfork 完成通知；`ac959bd` 合并 LA 的 fork/exec 镜像门闩。可用 `git show <提交> -- <文件>` 看当时的改动，以 BASE→HEAD 净差异判断哪些保留至今。两个快照中 `vendor/axprocess` 指向同一 Git tree；不要把其僵尸或托孤算法算作此次新增。

<a id="validation"></a>
## 13. 验证范围与后续验证矩阵

本轮已核对 Git 祖先关系、关键函数的双快照、实际分发与跨模块调用，以及两目标 `axtask`、`axmm` 的 feature 树。下表是**建议运行的验证，不是通过记录**。具名用例来自 [RV 清单](../src/rv_case#L35) 和 [LA 清单](../src/la_case#L35)；标为“专项”的场景不是现成 `CASES` 名称。

| 路径 | 用例或场景 | 建议记录的可观察结果 |
| --- | --- | --- |
| 创建与换镜像 | `clone01`、`fork01`、`execve01`；专项：子进程 exec 失败 | 新进程的父子返回值与 PID；exec 成功后 PID 不变；装载失败时旧程序能继续执行 |
| 组退出与等待 | `exit_group01`、`waitpid01`；专项：工作线程仍阻塞时以非零状态组退出 | 父线程是否挂住；是否只回收一次；`SIGCHLD.si_status` 与 `wait4` 解码后的退出码是否一致 |
| 作业状态 | `waitpid08`、`getpgid02` | stop 报告与僵尸状态应不同；恢复后孩子仍可执行；区分错误 PID 与暂无状态 |
| 多线程 exec（专项） | 显式配置多核，让兄弟线程分别运行和阻塞，由其中一个线程 exec | 分开记录线程组剩余数和 `siblings_on_cpu`，核对 `EBUSY` 或新程序入口，而非只看命令是否返回 |
| 并行 vfork（专项） | 同一父进程的两个创建线程，一子 exec、一子直接退出 | 两个父线程各自在对应孩子完成后恢复；成功 exec 的孩子仍须单独等待退出 |

按仓库工作流，在竞赛 Docker 容器内先运行 `make LOG=warn rv RUN_TYPE=1 CASES="fork01 execve01 exit_group01 waitpid08"`，再用相同用例运行 `make LOG=warn la RUN_TYPE=1 CASES="fork01 execve01 exit_group01 waitpid08"`。分别记录架构、核数、libc、跳过项和实际断言；清单收录、能编译或单架构成功，都不等于双架构通过。

<a id="reproduce"></a>
## 14. 复现本文比较的方法

在仓库根目录执行。以下命令只读源码、Git 对象与锁定依赖，不启动内核：

```sh
BASE=c0e82013acde7acfc92b3b832c8b98b6a610b14f
TIP=28bb3eabca9fa9ab5810f8b1777fa1ce945efa1e
git merge-base "$BASE" "$TIP"
git show "$BASE":api/src/imp/task/execve.rs
git diff -w "$BASE" "$TIP" -- api/src/imp/task core/src/task.rs api/src/signal.rs arceos/modules/axtask/src
git diff --exit-code "$BASE" "$TIP" -- vendor/axprocess
git grep -nE 'request_task_exit|task_is_on_cpu|group_exit_code|vfork_done|child_exit_wq' "$TIP" -- api core arceos/modules/axtask
for target in riscv64gc-unknown-none-elf loongarch64-unknown-none; do
    cargo tree --locked --offline --target "$target" -e features -i axtask --depth 1
    cargo tree --locked --offline --target "$target" -e features -i axmm --depth 1
done
```
