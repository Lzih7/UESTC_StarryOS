# sys_clone：一次调用如何创建进程或线程

假设 shell 的 PID 是 40，内核给新任务分配的 TID 是 51。**不带 `CLONE_THREAD`，内核新建一个 PID 为 51 的进程；带上 `CLONE_THREAD` 并满足它的前置条件，内核只给进程 40 增加线程 51。** 两条路径都要新建调度任务和线程；区别在于这个线程指向哪个 `Process`。至于地址空间、fd 表是否共享，要看其他 flag，而不能仅凭 PID 判断。

本文对应仓库快照 `28bb3ea` 的 [`sys_clone`](../../api/src/imp/task/clone.rs#L120)，说明的是当前 RV/LA 的原始系统调用，不是 libc 的 `clone(fn, stack, flags, arg, ...)` 包装函数，也不是 Linux 所有版本的行为承诺。第一个 shell 是内核直接装配的，不经过这个系统调用；背景见[进程管理：从内核入口到第一个用户进程](../process-management.md#architecture)。

## 1. 入口：五个用户参数，两个返回现场

[`src/syscall.rs`](../../src/syscall.rs#L436) 把当前陷阱帧 `tf` 和五个用户参数传给 `sys_clone`。帧由内核提供，不占用户参数的位置。按**本仓库的函数签名**，最后两个参数在两个架构上顺序不同：

| 目标 | arg0 | arg1 | arg2 | arg3 | arg4 |
| --- | --- | --- | --- | --- | --- |
| RISC-V 64 | flags | stack | parent_tid | tls | child_tid |
| LoongArch 64 | flags | stack | parent_tid | child_tid | tls |

- `stack` 是要写入子现场的用户栈指针；传零则保留从父现场复制的 SP，不表示内核会为用户分配一段新栈。
- `parent_tid`、`child_tid` 是**存放 TID 的用户地址**，不是现有线程号。`tls` 是子线程的线程指针值；三者都由相应 flag 决定是否使用。
- 成功时，父调用者得到新 TID；子任务首次进入用户态时从复制的系统调用返回现场继续，返回寄存器已置为 0。不是父子分别调用了一次内核函数。RV/LA 通过 `clone` 表达 fork 语义；本仓库的 [`clone3` 分发](../../src/syscall.rs#L632)明确返回 `ENOSYS`。

## 2. flags 怎么读：先拆退出信号，再看选项

源码先做两步：[取低 8 位，再解析剩余位](../../api/src/imp/task/clone.rs#L141)。

```rust
let exit_signal = flags & 0xff;
let flags = CloneFlags::from_bits_truncate(flags & !0xff);
```

低 8 位是**一个信号编号**，不是八个开关。普通 fork 使用 `SIGCHLD`（17，即 `0x11`），新进程最后退出时用它通知父进程；0 表示不指定退出信号。在本实现中，无法转换成 `Signo` 的编号也得到 `None`，这里并不统一返回 `EINVAL`。退出信号还影响 [wait 的子进程筛选](../../core/src/task.rs#L431)：默认等待的是以 `SIGCHLD` 通知的孩子。

高位才是可按位或组合的选项。下面按用途列全本文件 [`CloneFlags` 声明](../../api/src/imp/task/clone.rs#L30)中的标志；**有名字不等于有实现**。

### 2.1 决定“是谁的线程、是谁的孩子、父线程要不要等”

| Flag | 当前实现 |
| --- | --- |
| `CLONE_THREAD` | 在调用者已有的 `Process` 中新建线程：新 TID、原 PID、原 `ProcessData`。必须同时有 `CLONE_VM` 和 `CLONE_SIGHAND`，否则返回 `EINVAL`。不走新进程的资源复制分支。 |
| `CLONE_PARENT` | 新建进程时，以**调用者的父进程**为父，而非调用者自己。例如进程 40 的父进程是 12，这个孩子也挂在 12 下；找不到父进程则返回 `EINVAL`。它与写入 TID 的 `CLONE_PARENT_SETTID` 无关。 |
| `CLONE_VFORK` | 典型用法是新建进程后让**发起调用的父线程**等待，直至这个孩子成功 exec 或最后退出。等待的不是整个父进程。对非线程孩子，本项目即使看到 `CLONE_VM` 也会复制地址空间容器；原因见第 4 节。 |

校验有一处容易读反：对非零退出信号，源码判断的是 `contains(THREAD | PARENT)`，即两位**同时**出现才触发这一条 `EINVAL`，不是任意一位出现就触发。上述规则是源码实际检查的条件，并非对所有可能组合都保证合理行为。

### 2.2 决定“哪些资源真的是同一份”

下表说明**新建进程**的路径；若建的是同进程线程，它已经复用整个 `ProcessData`。

| Flag | 设置时 | 不设置时 |
| --- | --- | --- |
| `CLONE_VM` | 非 vfork 时共享同一个 `Arc<Mutex<AddrSpace>>`：PID 可以不同，内存却可互见 | 用 `try_clone()` 构造独立地址空间；私有页默认 RV 走 COW，LA 不启用该 feature |
| `CLONE_FILES` | fd 表及其 CLOEXEC 标志表都共享；一方删除表项，另一方也看不到它 | 复制两张表的内容。关闭一方的 fd 不会删除另一张表中的条目，但两边最初的条目仍引用同一个打开文件对象 |
| `CLONE_FS` | 共享 `FS_CONTEXT`，例如一方变更当前目录会影响另一方 | 复制当前文件系统上下文。注意本项目的 umask 在 `ProcessData` 中单独按值继承，不由这个共享开关管理 |
| `CLONE_SIGHAND` | 从选定父进程的 `ProcessData` 取得信号处置表的共享引用；取不到则使用默认表 | 当前代码使用默认表，并没有复制父进程已安装的处理器。处置表也不是线程的待处理信号队列 |

源码：[地址空间分支](../../api/src/imp/task/clone.rs#L233)、[信号与凭据](../../api/src/imp/task/clone.rs#L289)、[fd 与 FS 的作用域](../../api/src/imp/task/clone.rs#L344)。

### 2.3 决定“谁在何时写哪块用户内存”

| Flag | 使用的参数 | 执行时刻与效果 |
| --- | --- | --- |
| `CLONE_SETTLS` | `tls` | 构造子现场时设置线程指针；不设置就保留复制来的值。这里不分配 TLS 存储。 |
| `CLONE_PARENT_SETTID` | `parent_tid` | 新任务 ID 已分配、任务尚未入队时，调用者在该用户地址写入新 TID。 |
| `CLONE_CHILD_SETTID` | `child_tid` | 创建时准备写入位置，由[子任务的入口闭包](../../core/src/task.rs#L44)在第一次进入用户态前写入自己的 TID。不要把它理解成父线程返回前必已完成。 |
| `CLONE_CHILD_CLEARTID` | `child_tid` | 创建时仅把地址记入 `ThreadData`；在线程退出时向非零地址写 0，写成功且找到相应 futex 时唤醒一个等待者。见 [RV 退出路径](../../api/src/imp/task/exit.rs#L232)和 [LA 退出路径](../../api/src/imp/task/exit.rs#L114)。 |

后两项可以指向同一位置，却不是同一动作：一项在子线程**开始**时写 TID，另一项在**结束**时清零。线程库可以据此等待线程退出；这与父进程通过 `wait4` 回收子进程是两套机制。

### 2.4 只做权限检查或没有对应行为的标志

| Flag | 想控制的对象 | 当前路径 |
| --- | --- | --- |
| `CLONE_NEWNS`、`CLONE_NEWUTS` | 挂载命名空间；主机名等 UTS 信息 | 仅命名空间权限检查 |
| `CLONE_NEWIPC`、`CLONE_NEWUSER` | IPC 命名空间；用户命名空间 | 同上 |
| `CLONE_NEWPID`、`CLONE_NEWNET`、`CLONE_NEWCGROUP` | PID、网络、cgroup 命名空间 | 同上 |
| `CLONE_PTRACE`、`CLONE_UNTRACED` | 让孩子继承跟踪；禁止跟踪器强制跟踪孩子 | 位已声明，本调用无对应跟踪逻辑 |
| `CLONE_SYSVSEM` | 共享 System V 信号量调整记录 | 位已声明，未接入；不要与实际执行的 SysV **共享内存**附着登记混淆 |
| `CLONE_IO` | 共享 I/O 调度上下文 | 位已声明，未接入；不是共享 fd 表的开关 |

这里的“权限检查”指：只要命中七个命名空间标志中的任一位，且调用者 `euid != 0`，便返回 `EPERM`；通过检查也**不会创建隔离的命名空间**。另外，`from_bits_truncate` 会丢弃本地枚举未声明的高位，例如 `CLONE_PIDFD`：不能因为调用成功就认为已生成 pidfd。

## 3. 跟一次调用：从陷阱帧到就绪队列

1. **构造可独立调度的任务。** [复制父陷阱帧](../../api/src/imp/task/clone.rs#L171)，按参数改子 SP、TLS 和返回寄存器；`new_user_task` 准备内核栈和首次运行的入口。LA 还显式继承当前浮点现场。此时已经有 TID，但任务还不能被选中运行。
2. **选择线程所属的进程。** [先看 `THREAD`](../../api/src/imp/task/clone.rs#L212)：有则取原进程并设置子任务页表根；无则选择父进程，调用 `parent.fork(tid)` 取得构造器，按 flags 确定地址空间、信号表、fd 表等，最后 `builder.data(process_data).build()`。子进程的 PID 就是新任务的 TID。
3. **把对象连起来。** 两条路径都新建 `ThreadData`，调用 [`process.new_thread(tid).data(thread_data).build()`](../../api/src/imp/task/clone.rs#L389)。新进程还要登记继承的 SysV shm 附着和文件映射元数据。把线程加入索引，再用 `StarryTaskExt` 将其挂到任务上：调度器运行的是任务，系统调用沿 `Task → Thread → Process` 找资源。
4. **发布任务，分别返回。** [`spawn_task`](../../api/src/imp/task/clone.rs#L400) 使子任务可被调度，随后保存从线程回查任务的弱引用。普通 clone 不等待子任务先运行；非线程 vfork 则等待第 4 节的完成条件。父线程最终返回新 TID，子现场早在第 1 步就准备好了返回值 0。

## 4. 用四组 flags 检查理解

下列是原始 `flags` 参数的组合示意，不是要求特定 libc 必须发出完全相同的一组位：

| flags | 新任务属于谁？ | 父调用者在等什么？ |
| --- | --- | --- |
| `SIGCHLD`（`0x11`） | 新进程、独立地址空间。普通 fork：父子从同一返回点分别得到新 PID 和 0 | clone 不等孩子；父进程可另行 `wait4` |
| `CLONE_VM + SIGCHLD`（`0x111`，按位或） | **新进程**，但父子共享地址空间；缺的是 `CLONE_THREAD` | clone 不等孩子 |
| `CLONE_THREAD + CLONE_VM + CLONE_SIGHAND`（`0x10900`，按位或） | **原进程的新线程**；这是本实现通过线程分支校验的最小 flags 组合，不是一套完整的 pthread 创建参数 | clone 不等线程退出；子线程通常还需要合适的用户栈、TLS 和 TID 写回设置 |
| `CLONE_VFORK + CLONE_VM + SIGCHLD`（`0x4111`，按位或） | 新进程；Starry 特意使用独立地址空间容器，而不把父进程的容器交给子 exec 替换 | 只等**这个孩子**成功 exec 或最后退出，不等新程序运行结束 |

**为什么 vfork 唤醒后还可能要 wait？** 创建者睡在子进程自己的 `vfork_wq` 上。[成功 exec](../../api/src/imp/task/execve.rs#L284) 和[最后退出](../../api/src/imp/task/exit.rs#L331)都先将该孩子的 `vfork_done` 置真，再通知队列。前一种情况下，孩子只是换了程序，仍活着；`wait4` 等的退出状态尚未产生。若只是 exec 失败，失败本身不会发出这个完成通知。

以上是对源码路径的说明，不是双架构运行报告。
