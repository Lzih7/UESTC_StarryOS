# sys_setpriority：nice 值的设置、查询与继承

假设 shell 的 PID 是 40，它 fork 出 PID 51 的孩子，孩子执行 `nice -n 5 sleep 100`。**`setpriority` 只改写进程 51 的 `ProcessData.nice`，把它从 0 改成 5；之后 51 再 fork 出的孩子会继承 5，`getpriority` 和 `/proc/51/stat` 也能读到 5。但调度器不读这个字段，51 分到的 CPU 时间不会变少。** 本文先说明这个值存在哪里、谁来修改，再逐步讲解系统调用的执行过程，最后说明它目前与调度器之间的关系。

本文说明的是 RV/LA 上的原始系统调用，以及本项目自己的实现，不是 Linux 全部语义的承诺。涉及的源码有：

- 分发入口 [`src/syscall.rs`](../../src/syscall.rs#L406)
- 实现 [`api/src/imp/task/schedule.rs`](../../api/src/imp/task/schedule.rs#L193)
- 字段定义 [`core/src/task.rs`](../../core/src/task.rs#L351)
- fork 时的继承 [`api/src/imp/task/clone.rs`](../../api/src/imp/task/clone.rs#L299)
- `/proc` 导出 [`core/src/task/stat.rs`](../../core/src/task/stat.rs#L91)

## 1. 三个数要分清：nice、系统调用返回值、`/proc` 的 priority 列

| 名称 | 取值范围 | 出现在哪里 | 与 nice 的关系 |
| --- | --- | --- | --- |
| nice | −20 … 19，默认 0 | `ProcessData.nice`、`setpriority` 第三个参数、libc `getpriority()` 的返回值 | 本身 |
| 原始 `getpriority` 返回值 | 1 … 40 | 内核直接返回给 libc 的值 | `20 − nice` |
| `/proc/<pid>/stat` 第 18 列 priority | 0 … 39 | `ps`、`top` 读取的值 | `20 + nice` |

nice **越小**，优先级**越高**。

原始 `getpriority` 不直接返回 nice，因为 nice 可以是负数，而系统调用用负的返回值表示错误码。如果直接返回 −5，libc 会把它当成错误 `EIO`。所以内核返回 `20 − nice`，它一定是正数；musl 和 glibc 的包装函数再用 `20 − ret` 换算回 nice。用户程序调用 libc 的 `getpriority()` 拿到的是 nice 本身，不需要关心这层转换。

## 2. nice 存在哪里，跟着谁走

nice 是**进程级**的，存放在 `ProcessData` 中：

```rust
/// 进程的 nice 值，范围 [-20, 19]，由 `setpriority(2)` 设置、fork 继承、execve 保留。
pub nice: AtomicI32,
```

它在 [`ProcessData::new`](../../core/src/task.rs#L408) 中初始化为 0。下面几个关键时刻，这个值的去向如下：

| 时刻 | 行为 | 原因 |
| --- | --- | --- |
| 内核装配第一个用户进程 | 0 | [`src/entry.rs`](../../src/entry.rs#L38) 调用 `ProcessData::new` |
| `fork`，即不带 `CLONE_THREAD` 的 `clone` | 复制父进程的当前值 | `sys_clone` 新建 `ProcessData` 后，像 umask 和 uid 一样[显式拷贝](../../api/src/imp/task/clone.rs#L299) |
| 带 `CLONE_THREAD` 的 `clone`，即新建线程 | 与进程内所有线程共用同一个值 | 线程复用整个 `ProcessData`，见 [sys_clone 详解](sys_clone.md) |
| `execve` | 保留 | execve 更换地址空间，但不重建 `ProcessData` |

用 `AtomicI32` 而不用锁，是因为读和写都只涉及这一个整数，不需要与其他字段保持一致。

> 与 Linux 的差异：Linux 的 nice 属于每个线程（`task_struct`），`setpriority(PRIO_PROCESS, tid, …)` 可以只修改一个线程。本项目只有进程级的值，传入 TID 时会作用到它所属的整个进程（见 3.2）。

## 3. 一次调用的执行过程

### 3.1 入口

```rust
Sysno::setpriority => sys_setpriority(tf.arg0() as _, tf.arg1() as _, tf.arg2() as _),
```

三个参数依次是 `which`（按什么选目标）、`who`（目标的编号）和 `prio`（新的 nice 值）。在此之前，这一行固定返回 `Ok(0)`：调用永远“成功”，但什么都不做。

### 3.2 选出目标进程：`priority_targets`

`getpriority` 和 `setpriority` 共用 [`priority_targets`](../../api/src/imp/task/schedule.rs#L208)，所以两者对同一组参数选中的进程完全一致：

| `which` | `who == 0` | `who != 0` | 查找方式 |
| --- | --- | --- | --- |
| `PRIO_PROCESS`（0） | 调用者所在的进程 | 编号为 `who` 的进程。找不到时再把 `who` 当作 TID 查找，作用到该线程所属的进程 | `get_process`，失败后用 `get_thread` |
| `PRIO_PGRP`（1） | 调用者所在的进程组 | 进程组 `who` | `ProcessGroup::processes()`，排除僵尸进程 |
| `PRIO_USER`（2） | 真实 UID 等于调用者真实 UID 的进程 | 真实 UID 等于 `who` 的进程 | 遍历全局进程表，排除僵尸进程 |
| 其他 | — | — | 返回 `EINVAL` |

选出的集合为空时返回 `ESRCH`。LTP 用例 `getpriority02` 和 `setpriority02` 传入 `who = -1`，转成 `u32` 后是 `0xffffffff`，这样的 PID、进程组号和 UID 都不存在，所以三种 `which` 都应返回 `ESRCH`。

排除僵尸进程的原因是：已退出、尚未被回收的进程仍留在进程组中，修改它的 nice 没有意义。在 `PRIO_USER` 下，它也不应该参与“取最高优先级”的比较。

### 3.3 处理越界的 `prio`

```rust
let nice = prio.clamp(MIN_NICE, MAX_NICE);
```

超出范围的值不报错，而是截断到边界，这与 Linux 相同。`nice(-50)` 在 libc 中会变成 `setpriority(…, 当前值 − 50)`，内核把它截断为 −20。`nice01`、`nice02` 两个用例验证的就是这一点。

### 3.4 逐个目标做权限检查

```rust
let caller_euid = curr_data.euid.load(Ordering::Relaxed);
let privileged = caller_euid == 0;

for proc in targets {
    let data = proc_data_of(&proc)?;
    if !privileged
        && data.uid.load(Ordering::Relaxed) != caller_euid
        && data.euid.load(Ordering::Relaxed) != caller_euid
    {
        error = Some(LinuxError::EPERM);
        continue;
    }
    if !privileged && nice < data.nice.load(Ordering::Relaxed) {
        error = Some(LinuxError::EACCES);
        continue;
    }
    data.nice.store(nice, Ordering::Relaxed);
}
```

这里有两道检查，失败时给出不同的错误码：

1. **能不能改这个进程（`EPERM`）。** 调用者的 **有效** UID 必须等于目标进程的真实 UID 或有效 UID。例如 UID 1000 的用户不能修改 UID 0 的进程。
2. **能不能提高优先级（`EACCES`）。** 普通用户只能把 nice 调大，也就是降低优先级。从 5 改成 10 可以，从 5 改回 0 会返回 `EACCES`。这是“非特权进程不能抢占更多 CPU”的规则。

root 跳过这两道检查。这里的“root”指 **有效 UID 为 0**。本项目没有真正的 capability 机制（`capget` 固定返回全部能力），所以用 euid 代替 `CAP_SYS_NICE` 的判断。

目标有多个时（`PRIO_PGRP` 或 `PRIO_USER`），一个目标检查失败**不会中断循环**：能修改的目标照常修改，最后返回遇到的错误。这与 Linux 的行为一致，所以调用返回错误时，部分进程的值可能已经被改掉了。

> 与 Linux 的差异：Linux 允许普通用户在 `RLIMIT_NICE` 范围内调低 nice。本项目的 `prlimit64` 不处理 `RLIMIT_NICE`，非特权调用者一律不能调低。

### 3.5 一个具体例子

PID 40（uid 0）是 shell，PID 51 和 52 是它的孩子，三者在同一个进程组 40 中。51 用 `setuid(1000)` 降权后调用：

| 调用方 | 调用 | 结果 |
| --- | --- | --- |
| 51 | `setpriority(PRIO_PROCESS, 0, 5)` | 51 的 nice 从 0 变为 5，返回 0 |
| 51 | `setpriority(PRIO_PROCESS, 0, 0)` | 0 < 5，属于提高优先级，返回 `EACCES`，值仍为 5 |
| 51 | `setpriority(PRIO_PROCESS, 40, 10)` | 40 的 uid 为 0，不等于 1000，返回 `EPERM` |
| 51 | `setpriority(PRIO_PGRP, 0, 10)` | 40 和 52 返回 `EPERM`，51 被改为 10，调用整体返回 `EPERM` |
| 40 | `setpriority(PRIO_PGRP, 40, -3)` | root，40、51、52 全部变为 −3，返回 0 |
| 40 | `getpriority(PRIO_PGRP, 40)` | 三者的最小 nice 是 −3，原始返回值为 23，libc 换算后得到 −3 |

## 4. getpriority 的变化

改动前，`sys_getpriority` 只检查目标是否存在，然后固定返回 20，即 nice 0。现在它复用同一套目标选择逻辑，返回所有目标中**最小的 nice**，也就是最高的优先级：

```rust
let mut min_nice = MAX_NICE;
for proc in priority_targets(which, who)? {
    min_nice = min_nice.min(proc_data_of(&proc)?.nice.load(Ordering::Relaxed));
}
Ok((20 - min_nice) as isize)
```

`PRIO_USER` 的行为也变了。以前只有 `who == 0` 返回 20，其他 UID 一律返回 `ESRCH`；现在会真正按 UID 去查找进程。

## 5. `/proc/<pid>/stat` 的导出

`TaskStat` 原来的 priority 和 nice 两列是 `u32` 类型，且始终为 0，无法表示负的 nice。现在两列改为 `i32`，并从 `ProcessData` 读取：

```rust
let nice = proc_data.nice.load(core::sync::atomic::Ordering::Relaxed);
priority: 20 + nice,
nice,
```

这样 `ps -o pid,ni,pri` 或 `top` 的 NI 列就能看到 `setpriority` 的效果。

## 6. 它目前不影响调度

修改后的 nice 值只被记录，不起作用。原因在调度器的选择上：项目的 `Cargo.toml` 启用的是 `sched_rr`。axtask 的 [`set_priority`](../../arceos/modules/axtask/src/api.rs#L158) 会转发给调度器，而 [round-robin 调度器的实现](../../vendor/scheduler/src/round_robin.rs#L110)直接返回 `false`，忽略这个值。所以本实现**没有调用** `axtask::set_priority`，只在 `ProcessData` 中保存 nice。

vendor 中的 [CFS 调度器](../../vendor/scheduler/src/cfs.rs#L182)支持 −20 … 19 的 nice 值，并按它调整 vruntime 的增长速度。要让 nice 真正生效，需要做三件事：

1. 把 axtask 的特性从 `sched_rr` 换成 `sched_cfs`。
2. 在 `sys_setpriority` 中，对目标进程的**每个线程**设置调度优先级。axtask 现有的 API 只能设置**当前**任务，需要新增一个按任务设置的接口，或者在任务下次被调度时，从 `ProcessData` 读取 nice 并同步过去。
3. 在 `sys_clone` 创建新任务时，把继承来的 nice 同步给调度器。

切换调度器会改变所有测例的时间行为，尤其是 cyclictest 和 lmbench，需要单独评估。

## 7. 测试情况

| 用例 | RV musl | RV glibc | LA musl | LA glibc | 说明 |
| --- | --- | --- | --- | --- | --- |
| getpriority01 / 02 | ✅ | ✅ | ✅ | ✅ | 三种 `which` 的读取，以及 `EINVAL`、`ESRCH` |
| setpriority02 | ✅ | ✅ | ✅ | ✅ | `EINVAL`、`ESRCH`、`EACCES`、`EPERM` 共 7 项检查 |
| nice01 / 02 / 03 | ✅ | ✅ | ✅ | ✅ | 调高、调低和越界截断 |
| nice04 | ❌ | ✅ | 未测 | 未测 | 见下文 |
| setpriority01 | TBROK | TBROK | 未测 | 未测 | LTP 的 `tst_checkpoint_wait` 返回 `ENOMEM`，还没执行到 setpriority |
| nice05 | TBROK | TBROK | 未测 | 未测 | 用例使用了内核不支持的时钟，`clock_gettime` 返回 `EINVAL` |

**nice04 在 musl 下失败的原因。** 非 root 调用 `nice(-10)` 时，内核按 3.4 节返回 `EACCES`。这是 Linux 的行为，`setpriority02` 也是按 `EACCES` 验收的。glibc 的 `nice()` 包装函数会把 `EACCES` 转换成 `EPERM` 再交给程序，所以 glibc 版 nice04 通过。测试镜像中的 musl 没有做这个转换，用例直接看到 `EACCES`。要让两个用例同时通过，只能在内核中区分调用来源，这违背了系统调用的语义，所以没有这样做。

## 8. 小结

- nice 是进程级的原子整数：`setpriority` 写入它，`getpriority` 和 `/proc` 读取它，fork 时继承，execve 后保留。
- 两个调用共用 `priority_targets` 选择目标，`which`、`who` 的解释和 `ESRCH`、`EINVAL` 的语义完全一致。
- 权限检查遵循 Linux：跨用户修改返回 `EPERM`，非特权调用者提高优先级返回 `EACCES`；多个目标时逐个处理，最后统一报告错误。
- 当前的 RR 调度器忽略 nice。要让它影响 CPU 份额，需要切换到 CFS，并补上按任务设置优先级的接口。
