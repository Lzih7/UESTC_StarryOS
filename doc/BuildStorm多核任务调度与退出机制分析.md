# BuildStorm 多核任务调度与退出机制分析

本文以项目根目录当前的 `rv.log` 为样本，说明一次完整 BuildStorm 编译中各类进程、线程和等待者分别承担什么角色，以及内核如何保证它们在 8 核并发下最终收敛，不因 futex、wait4、execve 或 exit_group 的竞态永久卡死。

## 1. 本次样本的结果

日志中的关键结果如下：

```text
BUILDSTORM_TOOLCHAIN ok
BUILDSTORM_MINIBUILD ok
BUILDSTORM_BEGIN mode=multi
Finished `release` profile [optimized] target(s) in 33m 10s
PROCESS_EXIT pid=245 tid=264 code=0 group=true
BUILDSTORM_COMPILE mode=multi ok=true elapsed_s=0 cores=8 bytes=1683456 arch=riscv64
PROCESS_EXIT pid=152 tid=152 code=0 group=true
```

这轮测试完成了工具链检查、minibuild、多核 release 编译和产物检查。最终产物为 1,683,456 字节。最重要的稳定性证据不只是最终成功，而是整个过程中出现了大量跨 CPU 的线程创建、futex 等待、线程退出和父子进程等待，所有依赖链最终都能继续推进。

## 2. 编译过程中的角色

| 角色 | 样本 PID/TID | 主要职责 | 典型阻塞点 |
|---|---:|---|---|
| 顶层测试脚本 | PID 152 | 顺序执行工具链检查、minibuild、预构建和正式 BuildStorm | `wait4` 等待各阶段子进程 |
| 预构建 Cargo | PID 196 | 构建 `tg-xtask` | 等待 rustc 子进程和内部辅助线程 |
| 正式 Cargo/xtask | PID 211 | 先作为 Cargo 工作，随后 `execve` 成 `tg-xtask` | exec de-thread、等待 shell/cargo 子进程 |
| 正式目标 Cargo | PID 245 | 管理依赖图并并行启动 rustc | futex/条件变量等待 job 完成 |
| rustc 进程 | 如 PID 273、397、537、1937 | 编译 core、alloc、std、ArceOS crates 等编译单元 | worker pool、join、文件写入、链接等待 |
| rustc worker | 同 PID 下的多个 TID | 并行 codegen、查询和归档任务 | 私有 futex、线程 join |
| 构建脚本/探测程序 | 如 PID 234～244 | 运行 shell、`rust-ar`、编译器探测和 build.rs | `wait4` 等待子命令 |
| 链接器 | PID 1960 | `rust-lld` 链接最终 ELF | 多线程链接、共享文件映射和写回 |
| 父进程等待者 | PID 152、191、192、211 等 | 回收 zombie，并向上游传播完成状态 | `child_exit_wq` |

一个“进程”在日志中经常包含多个线程。例如：

```text
THREAD_EXIT pid=196 tid=206 code=0
THREAD_EXIT pid=196 tid=196 code=0
PROCESS_EXIT pid=196 tid=203 code=0 group=true
WAIT4_WAKE parent=152 child=Some(196) zombie=true
```

这表示进程 196 的线程不是同时退出：TID 206 和 leader 196 先退出，TID 203 最后退出。只有最后一个真实线程才把进程变成 zombie，并唤醒父进程 152。父进程不会因为 leader 已退出就错误回收仍有活动线程的进程。

## 3. 调度与退出的核心状态机

任务调度状态可简化为：

```text
Running ──阻塞条件未满足──> Blocked ──事件/信号/退出请求──> Ready ──调度──> Running
   │                            │
   └──── 当前任务自行退出 ──────┴──────────────────────────> Exited
```

这里最重要的规则是：**任何任务只能在自己正在运行的 CPU 上完成最终退出，其他 CPU 只能发布请求并唤醒它。**

旧方式如果从 CPU A 直接对 CPU B 正在运行的线程调用 `thread.exit()`，会产生两个严重问题：

1. CPU B 仍可能使用已经从线程组移除的线程对象或地址空间。
2. 线程若睡在 futex、pipe、poll、wait4 或 sleep 中，单纯修改进程结构并不能让它执行退出路径。

现在使用两步协议：

1. `request_task_exit()` 原子设置目标任务的 `exit_pending`。
2. `wake_task()` 将 `Blocked` 任务转为 `Ready`，或给正在运行的任务设置抢占提示。

目标任务恢复执行后，在安全内核边界检查 `exit_pending`，再由它自己调用退出路径。

## 4. 为什么不会丢失“退出请求与睡眠”的竞态

最危险的时序是：

```text
CPU 0（目标线程）                  CPU 1（退出发起者）
检查条件，准备睡眠
                                  设置 exit_pending
                                  看到目标仍是 Running，无法按 Blocked 唤醒
目标切为 Blocked 并睡下
```

如果只在睡眠前检查一次，目标会永久睡眠。当前 `blocked_resched()` 在持有等待队列锁时采用双重检查：

1. 入队前检查 `exit_pending`，已请求退出则不睡。
2. 完成 `Running -> Blocked` 并入队后再次检查。
3. 若请求恰好落在两次检查之间，则把任务从队列移除，并恢复为 `Running`。
4. 若远端已经完成 `Blocked -> Ready`，本地状态转换会失败，随后正常 reschedule，任务仍会再次运行。

因此，请求落在睡眠转换前、转换中或转换后，都至少有一条唤醒路径成立。

WaitQueue 的 `wait()`、`wait_until()`、带超时等待以及 `sleep_until()` 也都会检查 `exit_pending`，避免被唤醒后再次进入同一阻塞循环。

## 5. futex 日志为什么通常不是卡死

日志中常见：

```text
FUTEX_WAIT_ENTER tid=158 ... expected=0
THREAD_EXIT pid=157 tid=157 code=0
FUTEX_WAIT_RETURN tid=158 ... observed=0
PROCESS_EXIT pid=157 tid=158 code=0 group=true
```

这里 leader 157 先退出，辅助线程 158 原本睡在 futex。退出/同步事件使它返回，TID 158 随后成为最后线程并完成进程退出。这个序列是正常收敛，而不是卡死。

另一类日志是：

```text
FUTEX_TIMEOUT tid=245 ... expected=849 observed=849
```

PID 245 是正式 Cargo 调度者。它在没有即时完成事件时通过带超时 futex 等待 worker，超时后重新检查 job 状态。只要后续仍有 `THREAD_CLONE`、`THREAD_EXIT`、`Compiling ...` 或文件写入，说明系统仍在推进。单条甚至间隔较长的 `FUTEX_TIMEOUT` 不能独立证明卡死。

真正的卡死特征应当是：很长时间没有任何 worker 状态变化、QEMU CPU 活动异常降低，并且某个父进程一直 `WAIT4_SLEEP`，对应子进程也永远没有 `PROCESS_EXIT`。

## 6. exit_group 如何收敛整个线程组

`prepare_group_exit()` 使用 `group_exit_code` 实现一次性发布：

1. `i32::MIN` 表示尚未发起组退出。
2. 第一个发起者通过 compare-exchange 成为 winner，保存统一退出码。
3. winner 标记进程进入 group-exit 状态。
4. 遍历兄弟线程，设置 `exit_pending` 并通用唤醒，同时投递 SIGKILL。
5. 后续进入退出路径的线程读取已经发布的统一退出码，不能用自己的 137 等状态覆盖它。

每个线程只删除自己。`thread.exit()` 返回“是否为最后线程”，只有返回 true 的线程才执行进程级工作：

- 清理进程资源；
- 将进程设为 zombie；
- 保存最终退出状态；
- 唤醒父进程的 `child_exit_wq`。

这解释了日志为何经常先出现多条 `THREAD_EXIT`，最后才出现一条 `PROCESS_EXIT`。这种设计牺牲了一点退出延迟，但避免了跨 CPU 强制删除造成的 use-after-free、地址空间提前释放和父进程过早回收。

## 7. execve de-thread 是本轮最关键的验证点

正式 Cargo PID 211 在执行 `tg-xtask` 前仍有辅助线程 TID 218：

```text
[execve] process has 2 threads, terminating others...
THREAD_EXIT pid=211 tid=218 code=0
[execve] de-threaded 1 of 2 threads, remaining=1
EXEC_OK tid=211 pid=211 path='target/debug/tg-xtask'
```

这段时间线验证了新的 exec 规则：

1. PID 211 不调用 `process.group_exit()`，因为 exec 不是整个进程退出。
2. 它只对 sibling TID 218 发布线程级 `exit_pending`。
3. TID 218 被唤醒，在自己的 CPU 上执行 `do_exit(0, false)`。
4. leader 211 通过 `yield_now()` 有界等待线程数收敛到 1。
5. 只有确认 `remaining=1` 后，才替换地址空间并完成 `EXEC_OK`。

如果 100,000 次 yield 后仍有兄弟线程，execve 返回 `EBUSY`，保留旧地址空间。这样即使遇到内核缺陷，也会显式失败，而不会无限等待或在其他线程仍运行时替换页表。

旧实现曾把 exec de-thread 误当作 exit_group，并从远端直接执行 sibling 的 `thread.exit()`。结果是 leader 完成 exec 后又观察到整个进程正在退出，`tg-xtask` 随即以 137 结束。本次日志证明该冲突已经消失：exec 后 PID 211 继续创建 TID 222～229，并启动后续 Cargo 和构建脚本。

## 8. wait4 如何保证父子链不断裂

父进程等待采用“条件检查 + WaitQueue”而不是无条件睡眠：

```text
WAIT4_SLEEP parent=191 children=[192]
WAIT4_SLEEP parent=192 children=[193]
PROCESS_EXIT pid=193 ...
WAIT4_WAKE parent=192 child=Some(193) zombie=true
PROCESS_EXIT pid=192 ...
WAIT4_WAKE parent=191 child=Some(192) zombie=true
```

这是一个两层依赖链：191 等 192，192 等 193。PID 193 退出后只唤醒直接父进程 192；192 回收并退出，再唤醒 191。

`wait_until()` 在持锁状态下检查“是否已有 zombie”，因此能处理两种顺序：

- 父进程先睡，子进程后退出：子进程 notify 唤醒父进程。
- 子进程先退出，父进程后准备睡：条件检查直接看到 zombie，不会丢失先前通知。

如果等待者本身收到退出请求，`wait_until()` 因 `exit_pending` 返回，`waitpid` 返回 `EINTR`，让该线程进入自己的退出路径，而不是作为父进程永远睡在 wait4 中。

## 9. 正式多核编译中的调度形态

PID 245 是正式构建的 Cargo 调度中心。它本身通常不持续占满 CPU，而是反复执行：

```text
分析依赖图 -> 创建 rustc 子进程/worker -> futex 等待 -> worker 完成 -> 回收 -> 启动下一批
```

各 rustc 进程内部又建立线程池。日志中同一个 PID 下 TID 会在不同 CPU 编号上运行，例如 `[CPU:TID]` 中 CPU 编号持续变化。这说明任务没有永久绑死在单核，Ready 任务可由多核调度器继续执行。

在 33 分钟编译期间，系统经历了：

- core、compiler_builtins、alloc、std 等大型编译单元；
- 大量普通依赖和 ArceOS crate；
- 多层 build.rs/shell/compiler 探测；
- 并行 rustc worker 创建和 join；
- 大型归档文件写入；
- `rust-lld` 多线程链接。

最终链接阶段 PID 1960 创建多个链接 worker，随后所有 TID 自行退出，最后产生：

```text
PROCESS_EXIT pid=1960 ... code=0
Finished `release` profile ... in 33m 10s
PROCESS_EXIT pid=245 ... code=0
```

这说明从叶子 worker、rustc、链接器到 Cargo 的退出传播链完整闭合。

## 10. “不卡死”依赖的五条不变量

当前机制的稳定性可以归纳为五条不变量：

1. **远端只请求，不强删。** 其他 CPU 不能替仍在运行的线程完成 `thread.exit()`。
2. **退出请求必带通用唤醒。** 不依赖线程具体睡在 futex、pipe、poll、wait4 还是 timer。
3. **阻塞转换前后都检查退出。** 消除 `Running -> Blocked` 与请求退出之间的丢失唤醒窗口。
4. **只有最后线程发布进程死亡。** 地址空间和进程资源不会在 sibling 仍运行时被清理，父进程也不会过早回收。
5. **exec 必须先完成 de-thread。** 未收敛则显式失败，不允许带着兄弟线程替换页表。

五条规则形成闭环：请求能到达、睡眠能被打断、目标能自行退出、最后线程能发布 zombie、父进程能被可靠唤醒。

## 11. RV 与 LA 的适用范围

任务状态、WaitQueue、通用唤醒、exit_pending、exit_group 协议和 exec de-thread 都位于公共代码，RV 与 LA 都使用。两种架构共享上述五条不变量。

架构差异仍保留在进程级地址空间清理和页表切换部分。LA 可以从公共退出协议中直接受益，尤其是避免 sibling 仍在其他 CPU 运行时提前拆除地址空间；但本文的动态证据来自 RV。LA 是否覆盖所有边界情况仍应以一次完整 LA BuildStorm 运行确认。

## 12. 仍需单独关注的日志尾部现象

本轮内核日志显示 PID 152 最终以 code 0 退出，但外层启动脚本打印过 `BuildStorm exited rc=252`。这与多核编译是否卡死、产物是否生成是不同问题，更像 shell 后台 job/wait 状态解释或脚本关机路径的问题。它不影响本文对任务收敛的结论，但如果评分直接读取该 shell 返回码，应单独修正，不能用编译成功掩盖。

## 13. 结论

这次成功不是通过单 JOB 或固定单核规避并发，而是在 8 核、多进程、多线程和大量 futex/wait4 依赖下完成。稳定性的核心不是让所有线程同时退出，而是允许它们以任意 CPU 时序逐步收敛，同时严格保证：线程只退出自己、进程只由最后线程清理、父进程只在 zombie 条件成立后回收。

当前 `rv.log` 已实际覆盖最关键的三类历史卡点：

- Cargo/rustc leader 先退出、辅助线程后退出；
- Cargo 多线程状态下 exec `tg-xtask`；
- 多层父子进程 wait4 链与大型多线程链接。

它们全部完成，构成当前“不再随机卡死”机制的主要动态证据。
