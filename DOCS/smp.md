# 多核机制（SMP）

Starry 的 SMP（对称多处理）让多个 CPU 运行同一个内核。每个 CPU 都能执行用户线程、进入系统调用并运行调度器。启动时，主核先准备全局资源，再依次启动次核。进入运行期后，每个 CPU 从自己的运行队列选任务，各核通过锁、原子状态和架构相关的跨核机制协调共享数据。

本文沿用 [进程管理](process-management.md) 和 [内存管理](memory-management.md) 的比较口径。上游基线为 `c0e82013`，分析目标为 `28bb3eab`。正文以 RISC-V 64 位 QEMU（RV）和 LoongArch 64 位 QEMU（LA）为主，真机配置单独说明。代码链接指向工作树中的对应实现。

[配置核数](#config) · [主核与次核启动](#boot) · [每核数据](#percpu) · [任务放置、抢占与迁移](#scheduler) · [跨核唤醒](#wake) · [跨核 TLB 刷新](#tlb) · [项目改动与验证](#changes)

<a id="config"></a>

## 1. 编译支持 SMP 后，实际有几个 CPU

**`smp` 是 Cargo feature，`SMP` 是核数。** 根工程的 `axfeat` 依赖启用 `smp`，将能力传给 `axruntime`、`axhal`、`axtask` 和 `kspin`。即使把核数设成 1，这个项目默认仍会编译这些 SMP 路径。Makefile 把同一个核数写进 `axconfig::SMP`、传给 QEMU 的 `-smp`，并用于内核中每核数据区、启动栈与运行队列索引等结构的尺寸。启动屏幕打印的 `smp = N` 是内核配置值，可以据此核对编译参数。[Cargo 依赖](../Cargo.toml#L16) · [feature 转发](../arceos/api/axfeat/Cargo.toml#L16) · [内核配置生成](../arceos/scripts/make/config.mk#L20) · [QEMU 参数](../arceos/scripts/make/qemu.mk#L47) · [启动信息](../arceos/modules/axruntime/src/lib.rs#L111)

| 顶层入口使用的默认配置 | `make rv` | `make la` |
| --- | --- | --- |
| `RUN_TYPE=1` | 1 核、1 GiB | 1 核、1 GiB |
| `RUN_TYPE=2` | 8 核、16 GiB | 12 核、36 GiB |
| `RUN_TYPE=3` | 1 核、1 GiB | 1 核、1 GiB |
| `RUN_TYPE=4`（默认） | 1 核、1 GiB | 1 核、1 GiB |

`make rv`、`make rv_build` 从 `RV_SMP` 取核数，LA 对应入口从 `LA_SMP` 取值。直接在顶层执行 `make qemu` 时才使用该入口的 `SMP` 值。单独替换 QEMU 的 `-smp` 会与内核的启动计数和每核数组尺寸脱节。两个真机构建入口均传入 `SMP=1`。2K1000LA 平台的次核启动和 IPI 路由当前仍是占位实现。[各场景预设](../Makefile#L9) · [架构入口与真机参数](../Makefile#L92) · [直接 QEMU 入口](../Makefile#L127) · [2K1000LA 平台](../arceos/modules/axhal/src/platform/loongarch64_ls2k1000/mp.rs)

<a id="boot"></a>

## 2. 主核怎样把次核带起来

主核（BSP）进入 `rust_main`，初始化内存分配器、全局内核页表、调度器及设备。开启 `smp` 时，`start_secondary_cpus` 遍历配置中的 CPU 编号，跳过实际进入主核路径的编号。`SECONDARY_BOOT_STACK` 为每个次核预留一份启动栈，主核把栈顶物理地址交给平台启动函数。[主核初始化](../arceos/modules/axruntime/src/lib.rs#L181) · [次核启动循环](../arceos/modules/axruntime/src/mp.rs#L6)

| 平台 | 主核交给硬件或固件什么 | 次核引导入口做什么 |
| --- | --- | --- |
| RV QEMU | 通过 SBI HSM 的 `hart_start` 传目标 hart ID、入口物理地址和栈顶物理地址 | `_start_secondary` 从参数取 hart ID 和栈，启用引导页表，切换到内核虚拟地址后进入 Rust。[SBI 启动](../arceos/modules/axhal/src/platform/riscv64_qemu_virt/mp.rs#L48) · [次核汇编入口](../arceos/modules/axhal/src/platform/riscv64_qemu_virt/boot.rs#L70) |
| LA QEMU | 将栈顶虚拟地址存入 `SMP_BOOT_STACK_TOP`，把次核入口地址写入目标 CPU 的 mailbox，再发启动 IPI | `_start_secondary` 先设置直接映射窗口，从共享变量取栈，初始化 MMU，再从寄存器取 CPU ID 进入 Rust。[mailbox 与启动 IPI](../arceos/modules/axhal/src/platform/loongarch64_qemu_virt/mp.rs#L324) · [次核汇编入口](../arceos/modules/axhal/src/platform/loongarch64_qemu_virt/boot.rs#L86) |

两条路径最终汇合到 `rust_main_secondary`。下面两个计数器对应不同阶段。

1. **`ENTERED_CPUS` 记录有几个 CPU 到达运行时。** 初值为 1，次核进入 `rust_main_secondary` 立即加 1。主核等到当前启动的次核到达才发起下一次启动。对 LA 而言，此时该核已经从 `SMP_BOOT_STACK_TOP` 取走了自己的启动栈地址，主核可继续为下一个核改写这个槽位。[启动握手](../arceos/modules/axruntime/src/mp.rs#L8)
2. **`INITED_CPUS` 记录有几个 CPU 完成各自的初始化。** 次核接入全局内核页表，完成平台和本地调度器初始化后加 1。主核完成运行时中断初始化也加 1。各核等到计数等于 `axconfig::SMP` 才继续。之后主核运行 Starry 的 `main()`，次核开启本地中断并进入 `run_idle()`，等待执行分给自己的任务。[次核初始化](../arceos/modules/axruntime/src/mp.rs#L35) · [内核页表](../arceos/modules/axmm/src/lib.rs#L81) · [主核等待条件](../arceos/modules/axruntime/src/lib.rs#L88) · [进入应用](../arceos/modules/axruntime/src/lib.rs#L256)

<a id="percpu"></a>

## 3. 哪些数据每核一份，哪些数据共享

`#[percpu::def_percpu]` 将变量放入 `.percpu`。主核调用 `percpu::init`，按初始模板准备各 CPU 的数据区。每个核初始化自己的基址寄存器，再用“当前核数据区基址 + 变量偏移”访问本核副本。裸机 RV 用 `gp` 保存此基址，LA 用 `$r21`。RV 和 LA 读取当前任务指针时，在这段由多条指令组成的访问前后用 `IrqSave` 保护本核执行。[链接布局](../arceos/modules/axhal/linker.lds.S#L57) · [基址计算与模板拷贝](../vendor/percpu/src/imp.rs#L35) · [基址寄存器](../vendor/percpu/src/imp.rs#L126) · [CPU 初始化及当前任务指针](../arceos/modules/axhal/src/cpu.rs)

| 数据 | 生命周期和访问方式 |
| --- | --- |
| `CPU_ID`、`IS_BSP`、`CURRENT_TASK_PTR` | 每核一份。两个核可同时读出不同的当前任务，切换任务时更新正在执行该切换的 CPU 的指针。 |
| `RUN_QUEUE`、`IDLE_TASK`、`PREV_TASK` | 每核一份。一个核从本核队列选下一个任务。`PREV_TASK` 用弱引用记录这次切换的前任任务，供切换完成后更新状态。 |
| `RUN_QUEUES[cpu_id]` | 全局索引，指向各核的运行队列。这样 CPU 0 可以把任务加入 CPU 1 的队列。队列里面的 `Scheduler` 用 `SpinRaw` 保护。 |
| `NEXT_DEADLINE` | 每核保存下一次定时器的截止时刻，各核独立推进自己的调度 tick。 |
| 全局分配器、内核页表、进程和线程对象 | 内核各 CPU 可以共同访问。使用何种锁或原子操作，由相应子系统的访问方式决定。 |

本地禁中断和禁止抢占用于保护“我当前在哪个核、正在使用这个核的哪份状态”。另一个 CPU 仍可同时入队，因此远端和本地修改同一个调度器时还要获取队列的自旋锁。[每核队列与全局索引](../arceos/modules/axtask/src/run_queue.rs#L21) · [调度器锁](../arceos/modules/axtask/src/run_queue.rs#L182) · [定时器状态](../arceos/modules/axruntime/src/lib.rs#L324)

<a id="scheduler"></a>

## 4. 一个新线程跑在哪个 CPU 上

### 4.1 先选队列，再在该队列内调度

`spawn_task` 先取任务的 CPU 亲和性掩码 `AxCpuMask`。每一位表示任务能否在相应编号的 CPU 上执行，新任务初始化时默认允许所有配置的 CPU。`select_run_queue_index` 用一个全局原子计数器递增取模，再跳过掩码不允许的编号。例如配置 4 核，掩码为 `0b1010`，可入队的 CPU 只有 1 和 3。分配依据是轮转顺序和掩码，代码没有比较目标队列长度，也没有从其他核队列偷取任务的路径。[掩码初值](../arceos/modules/axtask/src/task.rs#L250) · [轮转选核](../arceos/modules/axtask/src/run_queue.rs#L100) · [新任务入队](../arceos/modules/axtask/src/api.rs#L119)

**选核的轮转和每核的 RR 时间片是两层决策。** 前者选任务放进哪一条队列。后者由该核的 `RRScheduler` 决定队列内何时换人。项目根工程启用 `sched_rr`，`MAX_TIME_SLICE=5`，默认时钟频率为 100 Hz，按配置一个完整时间片约 50 ms。各核定时器到期后调用 `on_timer_tick` 更新本地调度状态。普通任务的时间片耗尽时设置抢占标志，到允许抢占的边界执行切换。主动 `yield`、睡眠和等待事件也能触发调度。[调度器类型](../arceos/modules/axtask/src/api.rs#L31) · [默认 tick 频率](../arceos/configs/defconfig.toml#L6) · [定时器回调](../arceos/modules/axruntime/src/lib.rs#L324) · [抢占检查](../arceos/modules/axtask/src/task.rs#L416)

### 4.2 当前任务改了亲和性，怎样迁走

任务正在 CPU 0 上执行，调用 `sched_setaffinity` 把掩码改为只允许 CPU 1。`set_current_affinity` 写入新掩码后，发现当前核已被排除，于是切到一个临时的 `migration-task`。这个辅助任务在 CPU 0 上完成交接，把原任务放进 CPU 1 的队列。原任务排到执行机会时，从 CPU 1 恢复刚才的系统调用。当前实现的 `sched_setaffinity` 和 `sched_getaffinity` 都取当前任务，传入的 `pid` 没有参与目标选择。[syscall 入口](../api/src/imp/task/schedule.rs#L100) · [检查掩码与迁移](../arceos/modules/axtask/src/api.rs#L167) · [辅助任务入队](../arceos/modules/axtask/src/run_queue.rs#L638)

<a id="wake"></a>

## 5. CPU 0 唤醒 CPU 1 上的线程时，怎样避免同时运行同一个任务

设线程 A 在 CPU 1 上等待事件，CPU 0 上的线程 B 使事件就绪。这时 A 可能刚被设为 `Blocked`，但 CPU 1 还在用它的内核栈执行上下文切换。调度器用 `TaskState` 记录逻辑状态，再用独立的 `on_cpu` 表示切换是否已经交出执行权。[阻塞入队](../arceos/modules/axtask/src/run_queue.rs#L395) · [原子任务状态](../arceos/modules/axtask/src/task.rs#L311)

```text
CPU 1                                    CPU 0
A 标为 Blocked，加入等待队列
开始切出 A                               取出 A，CAS：Blocked → Ready
                                        等待 A.on_cpu 变为 false
切到下一任务，清除 A.on_cpu
                                        把 A 放进掩码允许的目标队列
目标 CPU 下次调度时可以选中 A
```

`Blocked → Ready` 的原子转换只有一个唤醒者能成功。随后等 `on_cpu` 清零，保证前一个核已经切走，才允许另一个核选中 A。切换到新任务之前会设置新任务的 `on_cpu`，真正切换后清掉前任任务的标志。这个顺序把「已可入队」和「上一核已交出执行权」两个条件都纳入调度。[唤醒与等待交接](../arceos/modules/axtask/src/run_queue.rs#L508) · [切换上下文](../arceos/modules/axtask/src/run_queue.rs#L556) · [清除前任标志](../arceos/modules/axtask/src/run_queue.rs#L650)

唤醒时允许重新选队列，上例的 A 可以回到 CPU 1，也可以进入掩码允许的其他核。**远端入队成功之后，要等目标 CPU 自己进入调度。** 当前 `unblock_task` 仅在目标队列属于本核、且要求重新调度时设置本核的抢占标志。远端队列入队不会通过这条路径发送重调度 IPI。若目标 CPU 正在 idle，它由本地中断唤醒后继续 `yield_now()` 并尝试取任务。[唤醒入队分支](../arceos/modules/axtask/src/run_queue.rs#L247) · [idle 循环](../arceos/modules/axtask/src/api.rs#L270)

<a id="tlb"></a>

## 6. 修改页表后，为什么要通知其他 CPU

每个 CPU 有自己的 TLB，其中缓存虚拟地址对应的物理页以及访问权限。设一个进程的两个线程同时跑在 CPU 0 和 CPU 1。CPU 0 执行 `fork` 并把父进程的可写页设为 COW 只读时，CPU 1 可能还缓存着旧的可写转换。刷新 CPU 1 的这条缓存后，CPU 1 再写入时就会根据新权限触发 COW。这个例子对应默认启用 `cow` 的 RV。默认 LA 构建走 eager copy，也要在解除映射和释放旧帧时处理跨核失效。旧帧交还给分配器前，其他核必须停止使用它的旧映射。[COW 的架构配置](../core/Cargo.toml#L46) · [fork 期间的权限修改与刷新](../arceos/modules/axmm/src/aspace.rs#L810) · [解除映射时的处理](../arceos/modules/axmm/src/backend/alloc.rs#L140)

| 平台 | 本地核与远端核怎样同步 |
| --- | --- |
| RV QEMU | 发起核先做本地 `sfence.vma`，再通过 SBI RFENCE 的 `remote_sfence_vma` 请求固件刷新其他 hart 的指定地址或范围。范围接口在本地整刷一次，远端仍按指定范围发请求。[RV 架构实现](../arceos/modules/axhal/src/arch/riscv/mod.rs#L105) |
| LA QEMU | 发起核串行化请求，发布操作种类、地址、长度和本次序号。它先做本地刷新，保证页表更新可见，再向其他配置 CPU 发 shootdown IPI。接收核执行本地 TLB 失效，再用对应序号写 ACK。发起核收齐本次请求的 ACK 才结束，等待太久时会向尚未应答的 CPU 重发。当前 `DIAG_FORCE_FULL_TLB_SHOOTDOWN=true`，各参与核实际执行全 TLB 失效。[IPI 接收与 ACK](../arceos/modules/axhal/src/platform/loongarch64_qemu_virt/mp.rs#L190) · [请求发布与等待](../arceos/modules/axhal/src/platform/loongarch64_qemu_virt/mp.rs#L224) |

LA 上两个核都可能在本地 IRQ 已关闭的上下文发起刷新。如果 CPU 0 持有请求锁、等待 CPU 1 的 ACK，CPU 1 又在等同一把请求锁，双方会互等。实现会在自旋等待时检查本核待处理的 shootdown IPI，直接执行本核刷新和应答，从而让前一个请求完成。LA 的匿名页后端会先收集已解除映射的帧，完成 shootdown 后统一释放。RV 的匿名页解除映射分支仍调用本地刷新后释放帧，说明远程失效机制目前只接入了部分页表操作。[持锁与等待逻辑](../arceos/modules/axhal/src/platform/loongarch64_qemu_virt/mp.rs#L224) · [解除映射的双架构分支](../arceos/modules/axmm/src/backend/alloc.rs#L140)

<a id="changes"></a>

## 7. 项目在上游 SMP 基础上改了什么

上游已经有双架构次核启动、每核调度器、轮转选核、CPU 亲和性以及 `on_cpu` 交接。两个快照的 `axruntime/src/mp.rs` 没有净差异。项目的主要变化落在实际启用的并行配置，以及多个核同时操作进程和页表时的同步。

| 改动 | 对应的问题与代码 |
| --- | --- |
| 把根工程默认调度器从 FIFO 改为 RR，增加双架构运行预设 | 同一核上的计算任务能因时间片用尽而让出 CPU。`RUN_TYPE=2` 将配置核数扩大到 RV 8、LA 12，使多线程工作负载有多个运行队列可用。[调度器 feature](../Cargo.toml#L16) · [运行预设](../Makefile#L9) |
| 主核先把所有队列索引槽填为本核队列 | 处理次核调度器尚未就绪时，定时唤醒或选核可能访问未初始化槽位的问题。每个次核初始化自己的队列后，再覆盖对应索引。启动阶段经兜底槽送入的任务会落到主核队列。[索引初始化](../arceos/modules/axtask/src/run_queue.rs#L670) |
| 在线程阻塞前后检查退出请求 | 避免 CPU 0 请求 A 退出时看到它仍是 `Running`，随后 A 在 CPU 1 上变成 `Blocked` 并睡下。当前代码入队前查一次，入队后再查一次。若远端已完成 `Blocked → Ready`，本核继续完成切换，远端按 `on_cpu` 等待交接。[退出请求](../arceos/modules/axtask/src/api.rs#L222) · [阻塞竞态处理](../arceos/modules/axtask/src/run_queue.rs#L395) |
| 增加跨核 TLB 失效，保护 LA 的 COW 状态转换 | 页表变化后，仅刷新发起核会让其他 CPU 继续使用旧页帧或旧权限。项目增加 RV RFENCE、LA IPI/ACK 两条路径。LA 在启用可选 `cow` 时用状态转换锁协调 fork 和写缺页，在锁内重查映射，换帧完成刷新后才释放旧帧。[LA COW 同步](../arceos/modules/axmm/src/cow_arch.rs) |
| LA 对重型 fork 与 exec 使用同一个进程镜像门闩 | 两条路径都会重建或转换页表，各自并发进入会扩大锁竞争。重型 fork 在复制地址空间期间持门闩，exec 在进入进程镜像处理前取同一把锁。共享地址空间的常规线程创建走独立分支。[共享门闩](../api/src/imp/task/mod.rs#L23) · [fork 入口](../api/src/imp/task/clone.rs#L222) · [exec 入口](../api/src/imp/task/execve.rs#L87) |

<a id="validation"></a>

## 8. 如何确认次核在线、任务并行和跨核共享正确

本轮用 Makefile 求值核对了三组默认核数，并检查 RV 与 LA 两个交叉目标的离线 Cargo feature 树，均包含 `smp`、`sched_rr`、`preempt`。`axmm` 的 `cow` feature 默认只在 RV 目标启用。以下是运行时的观察点，本轮未运行 QEMU。

| 验证目标 | 在启动或运行时观察什么 |
| --- | --- |
| CPU 上线 | 用 `make LOG=info rv RUN_TYPE=1 RV_SMP=2`，再用 `make LOG=info la RUN_TYPE=1 LA_SMP=2`。两次都需要对应初赛镜像，核数改为 2。启动屏幕应显示 `smp = 2`，主核和一个次核都应打印 `init OK`。 |
| 并行与迁移 | 在两核配置下运行两个 CPU 密集线程，让它们分别在自己的上下文中用 `sched_setaffinity(0, …)` 请求 CPU 0、CPU 1。用 `LOG=trace` 查看 `task migrate` 和 `context switch` 记录，并结合日志前缀里的 CPU 编号核对放置与迁移。 |
| 跨核唤醒与页表一致性 | 把等待者和唤醒者分别放在两个核上，重复执行阻塞与唤醒。用 RV 的 `fork` 后写入覆盖 COW 隔离，用 LA 的跨核解除映射覆盖 IPI 应答与帧释放，分别检查数据和执行进度。 |

以下仓库根目录命令可复查关键净差异和两个交叉目标的 feature。

```sh
git diff c0e82013 28bb3eab -- Cargo.toml Makefile
git diff c0e82013 28bb3eab -- arceos/modules/axruntime/src/mp.rs arceos/modules/axtask/src/run_queue.rs
git diff --stat c0e82013 28bb3eab -- arceos/modules/axhal arceos/modules/axmm api/src/imp/task

for target in riscv64gc-unknown-none-elf loongarch64-unknown-none; do
    cargo tree --locked --offline --target "$target" -e features -i axtask --depth 1
    cargo tree --locked --offline --target "$target" -e features -i axmm --depth 1
done
```
