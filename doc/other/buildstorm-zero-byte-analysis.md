# BuildStorm `rc=0 / bytes=0` 故障分析

## 结论

`BUILDSTORM_COMPILE mode=multi ok=false rc=0 ... bytes=0 arch=riscv64` 并不表示编译正常完成后生成了一个 0 字节文件。

实际含义是：BuildStorm 外层脚本看到构建命令返回了成功状态 `0`，但随后没有找到 `arceos-helloworld` 或 `helloworld` 产物，因此将 `BYTES` 保持为初始值 `0`，最终按照失败分支输出结果。

本次 RV 现场中，构建进程并未真正结束。内核的多线程进程退出/等待时序使父进程过早地从 `wait4()` 返回，外层 shell 因而提前继续执行。此时后台仍有 `tg-xtask`、`cargo`、`rustc`、`cc` 和 `ld` 在工作，目标文件尚未产生。

## BuildStorm 脚本的判定方式

相关脚本为：

```text
2026/testsuits-for-oskernel/scripts/buildstorm_testcode.sh
```

核心流程如下：

```sh
{ timeout 14400 cargo xtask arceos build \
    -p arceos-helloworld --arch "$AXARCH" 2>&1; \
  echo $? > /work/.build.rc; } | tee /work/buildstorm.build.out

RC=$(cat /work/.build.rc 2>/dev/null || echo 1)
ART=$(find target -type f \
    \( -name 'arceos-helloworld' -o -name 'helloworld' \) \
    2>/dev/null | head -1)
BYTES=0
[ -n "$ART" ] && BYTES=$(wc -c <"$ART")
```

只有下面三个条件同时满足才判定成功：

1. `RC` 等于 0；
2. 找到了目标文件；
3. 目标文件大小不小于 500000 字节。

因此 `rc=0 bytes=0` 是合法的脚本输出组合：命令状态为 0，但 `ART` 为空。`bytes=0` 是脚本的默认值，不代表磁盘上存在一个 0 字节的 ELF 或 BIN 文件。

## 现场证据

### 1. 构建日志停在真正构建开始处

`/work/buildstorm.build.out` 尾部为：

```text
Compiling axbuild v0.4.20 (/work/tgoskits/scripts/axbuild)
Compiling tg-xtask v0.5.11 (/work/tgoskits/xtask)
Finished `dev` profile [unoptimized + debuginfo] target(s) in 19m 19s
Running `target/debug/tg-xtask arceos build -p arceos-helloworld --arch riscv64`
```

这里的 `Finished dev profile` 只说明预构建的 `tg-xtask` 已经生成，不代表 `arceos-helloworld` 构建完成。最后一行表明真正的内核测试项目构建刚开始运行。

### 2. 脚本输出结果后，编译进程仍然存在

现场 `ps` 中仍能看到：

```text
5930 tg-xtask
5932 timeout
6460 cargo
7737 rustc
```

更早一次采样还看到多个 `rustc`、`cc`、`collect2` 和 `ld`。这与“构建命令已经真正完成”矛盾，说明等待者已经继续运行，但被等待的构建进程树仍在执行。

`/proc/6460/stat` 还显示 `cargo` 的父进程为 `tg-xtask`（PID 5930）。现场多次采样中 PID 5930、5932、6460 持续存在，而编译子进程不断变化，说明不是僵尸条目残留，而是编译仍在推进。

### 3. 产物搜索为空

现场执行：

```sh
find /work/tgoskits/target -type f \
  \( -name '*helloworld*' -o -name '*.bin' -o -name '*.elf' \) -print
```

没有输出。同时只发现目标目录：

```text
target/riscv64gc-unknown-linux-musl
```

这说明脚本检查产物时链接阶段尚未完成，所以 `ART` 为空并得到 `BYTES=0`。

## 故障过程

完整时序可以概括为：

```text
buildstorm_testcode.sh
  -> timeout 14400 cargo xtask ...
     -> tg-xtask 启动内部 cargo
        -> cargo 并行启动 rustc/cc/ld
           -> 某个多线程进程执行 exit_group
              -> 内核过早发布进程退出/唤醒父进程
  <- 外层等待路径提前返回成功状态 0
  -> shell 写入 /work/.build.rc
  -> find 立即搜索目标文件，但编译仍未完成
  -> ART=""，BYTES=0
  -> 输出 BUILDSTORM_COMPILE ... ok=false rc=0 bytes=0
```

关键问题不是 shell、`find` 或 `tee`，而是父进程观察到的“子进程已退出”与该进程的所有执行线程/相关构建活动真正结束之间出现了时间差。

## 与 `exit.rs` 修改的关系

问题集中在 `api/src/imp/task/exit.rs` 的进程组退出路径。

有风险的顺序是：调用线程进入 `exit_group()` 后，进程级清理、僵尸状态发布或父进程通知发生得过早；父进程可能在其他线程尚未离开时就从 `wait4()` 返回。

RV 所需的处理原则是：

1. 当前线程先执行线程退出登记；
2. `exit_group` 启动组退出，向兄弟线程发送终止信号；
3. 显式唤醒可能阻塞在私有 futex 上的线程；
4. 只有最后一个线程真正退出时，才执行进程级清理、发布退出状态并通知父进程。

这里显式唤醒 futex 很重要。glibc 的工作线程可能阻塞在 `pthread_cond_wait()` 对应的 futex 上，仅排队一个 `SIGKILL` 不保证它立即回到可观察组退出的内核路径。

## RV 与 LA 必须分开处理

提交 `275cd4234e2a9948fde5cb5ed08baa6be4feb540` 被确认在 RV 和 LA 上均可运行。后续提交 `da5f83002cfeb65d87d22097a7d0e7c6ebbc1e2b` 调整了 `exit.rs` 的退出顺序，目的是避免父进程过早回收，但该顺序在 LA BuildStorm 场景出现回归。

当前修复策略要求使用明确的架构条件，不能使用 `cfg(not(...))`：

```rust
#[cfg(target_arch = "riscv64")]
// RV：保留等待所有线程退出后再发布进程退出的修复。

#[cfg(target_arch = "loongarch64")]
// LA：保持 275cd423 中的退出顺序。
```

这样 RV 的 `rc=0 / bytes=0` 修复不会改变 LA 已验证过的退出行为。

## 与 LA TLB shootdown 故障的区别

后续 LA 日志中还出现过：

```text
[LA_SHOOTDOWN_TIMEOUT] ... pending_mask=0x2
[LA_SHOOTDOWN_LOCK_TIMEOUT] ...
[LA_SHOOTDOWN_FORCE_RESET] ...
```

该现象发生在 cagent 并发执行期间，表示 CPU1 没有确认 TLB shootdown，并最终导致 QEMU 被终止。它与 RV 本文所述的 `wait4()` 提前返回、`rc=0 / bytes=0` 不是同一个故障，分析和验证时不能混为一谈。

## 验证方法

修复后不能只看 `RC=0`，应同时确认：

- 输出为 `BUILDSTORM_COMPILE mode=multi ok=true`；
- `bytes` 大于等于 500000；
- `find target` 能找到实际的 `helloworld` 产物；
- 输出结果时不再残留对应的 `tg-xtask/cargo/rustc/cc/ld` 构建进程；
- RV 和 LA 分别运行，确认架构专用退出逻辑没有互相影响。

如果再次出现 `rc=0 bytes=0`，应立即在 guest shell 中保存以下证据：

```sh
ps
tail -100 /work/buildstorm.build.out
find /work/tgoskits/target -type f \
  \( -name '*helloworld*' -o -name '*.bin' -o -name '*.elf' \) \
  -exec ls -l {} \;
for p in $(pidof tg-xtask timeout cargo rustc cc ld 2>/dev/null); do
    echo "===== PID $p ====="
    cat /proc/$p/stat 2>/dev/null
done
```

这些信息可以区分“编译真的结束但没有产物”“编译失败”和“等待路径提前返回”三种情况。

## 从 `d765c66` 到 `275cd423` 的回归定位

用户提供的新基线信息是：

- `d765c66f8285e87115b8235112ffb8f4fe547bda`：RV 可以运行，LA 会失败，严重时不能开机；
- 后续版本：LA 可以开机，但 RV BuildStorm 出现 `rc=0 / bytes=0`。

Git 祖先关系确认 `d765c66` 是 `275cd423` 的祖先。两者之间依次有以下提交：

| 提交 | 主要内容 | 与本问题的关系 |
|---|---|---|
| `d714302` | 修改 `src/2.sh`，RV 使用 8 个 Cargo job、LA 使用 1 个，并自动运行 cagent/BuildStorm | 增大 RV 并发压力并让问题稳定暴露，但没有修改内核等待语义 |
| `dd91566` | 重构 `do_exit()` | **RV `wait4()` 提前返回的首要回归提交** |
| `95519af` | 默认日志级别改为 warn | 与退出语义无关 |
| `d5ffc67` | 大规模完善 LA trap、ASID、TLB、SMP、页表和 ELF 映射 | **LA 从不能开机/不能稳定进入用户态到可以开机的主要候选修复** |
| `4336505` | 文档整理 | 无关 |
| `f61ac31` | 注释 cagent 启动间隔补丁 | 会增加 LA 并发压力，但不解释 RV 的等待返回语义 |
| `92d1c68` | Makefile 默认参数调整 | 与退出语义无直接关系 |
| `275cd423` | 网络并发修复；停止在 RV `do_exit()` 中主动 unmap 用户地址空间 | 修复另一类 RV QEMU 静默退出风险，但没有恢复 `d765c66` 的最后线程退出语义 |

### RV 回归点：`dd915660`

`d765c66` 中的关键逻辑是：

```rust
let is_last = thread.exit(exit_code);

if group_exit && !process.is_group_exited() {
    process.group_exit();
    // 向兄弟线程发送 SIGKILL，并唤醒私有 futex waiter
}

if is_last {
    // 进程级资源清理
    process.exit();
    // 通知父进程和 child_exit_wq
}
```

这保证只有最后一个线程离开时，进程才变成父进程可回收的退出状态。

`dd91566` 将它改成：

```rust
if thread.exit(exit_code) || group_exit {
    // 进程级资源清理
    process.exit();
    // 通知父进程和 child_exit_wq
}

if group_exit && !process.is_group_exited() {
    // 此时才终止兄弟线程
}
```

这里的 `|| group_exit` 是决定性变化。只要当前调用来自 `exit_group()`，即使 `thread.exit()` 明确返回“当前线程不是最后一个线程”，代码仍立即执行 `process.exit()` 并通知父进程。

而且执行顺序也被反转：

```text
d765c66：先让兄弟线程退出 -> 最后线程发布进程退出
dd91566：先发布进程退出 -> 再要求兄弟线程退出
```

因此父进程的 `wait4()` 或 `child_exit_wq` 可以先被唤醒，而目标进程的其他线程仍在运行。这正好解释 BuildStorm 现场中外层 shell 已得到 `RC=0`，但 `cargo/rustc/cc/ld` 活动仍未结束、目标文件仍不存在。

基于提交差异和现场进程证据，`dd91566` 是 RV `rc=0 / bytes=0` 的高置信度首个语义回归点。

### `d714302` 是触发条件，不是根因

`d714302` 为 RV 设置：

```sh
CARGO_BUILD_JOBS=8
```

同时在测试入口中自动启动 BuildStorm。高并发 Cargo/rustc 会产生更多线程和子进程，因此显著放大退出、futex 和父子等待竞争窗口。

它可能让故障从“很难碰到”变成“稳定出现”，但该提交没有修改 `wait4()`、进程状态或 `do_exit()`。所以应把它视为触发器/压力条件，不能视为内核根因。

### LA 能开机的主要变化：`d5ffc675`

`d5ffc675` 是 RV 良好基线之后唯一一笔大规模 LA bring-up 提交，包含多项足以决定 LA 能否启动和进入用户态的修改：

- 在异常返回和进入用户态前增加 `ibar 0`，同步后续取指；
- 显式把 LoongArch ASID 固定为 0，避免在尚无 ASID 分配器时使用残留 ASID；
- 页级 TLB invalidation 改为使用当前 ASID；
- LA 可执行 ELF 段暂时绕开共享 FileCache 映射，使用更保守的私有复制路径；
- 为地址错误增加 linker 注册段和 trap handler，用户态 ADE 不再简单跳过坏指令；
- 大幅调整 LA SMP TLB shootdown、IPI ACK、超时和诊断逻辑；
- 修改 LA 页表、mmap、execve、clone 和 lazy mapping 相关路径。

所以“LA 后来可以开机”不能归因于 `dd91566` 的退出重构。更合理的演进关系是：

```text
d765c66
  RV：退出顺序正确，BuildStorm 可工作
  LA：底层 trap/TLB/ASID/取指同步不完整，可能无法开机

dd91566
  RV：引入 exit_group 提前发布进程退出的回归
  LA：底层启动问题仍未解决

d5ffc675
  RV：保留 dd91566 的退出回归
  LA：通过架构 bring-up 修改后可以开机/进入用户态

275cd423
  RV：停止在退出时主动 unmap 用户地址空间，规避一类 QEMU 静默退出
      但仍保留 dd91566 的提前发布退出问题
  LA：继续使用 d5ffc675 的启动和 SMP/TLB 修改，可以开机
```

### 为什么 `275cd423` 看起来一度 RV/LA 都正常

`275cd423` 只对 `exit.rs` 做了一行架构条件修改：从退出时主动 unmap 的架构列表中删除 `riscv64`。这能避免 RV 在共享用户/内核页表条件下，于进程上下文中过早拆除仍可能使用的映射，从而修复 QEMU 静默退出或异常缺页。

但是它没有撤销 `dd91566` 的：

```rust
thread.exit(exit_code) || group_exit
```

因此 `275cd423` 可能消除一种更早、更明显的 RV 崩溃，使普通测试或某次 BuildStorm 看起来通过；在高并发、特定线程退出顺序下，`wait4()` 提前返回问题仍然存在。这类竞态是否出现取决于线程调度，不保证每次复现。

### LA 后续 shootdown 失败属于 `d5ffc675` 风险面

LA 后续日志中的 `LA_SHOOTDOWN_TIMEOUT`、`LA_SHOOTDOWN_LOCK_TIMEOUT` 和持续 `pending_mask=0x2`，与 `d5ffc675` 引入的大规模 LA shootdown 重构直接位于同一代码区域。

这说明 `d5ffc675` 同时具有两面性：它包含使 LA 能启动的必要修复，但新增的强制 full flush、超时释放、锁强制复位等机制也可能在 cagent 高并发下造成新的 TLB 一致性风险。不能为了恢复 `d765c66` 的 RV 行为而整体撤销该提交，否则 LA 很可能重新回到不能启动；应当只恢复 RV 的退出语义，并单独审计 LA shootdown。

## 最终判断

目前证据支持两条相互独立的回归/修复链：

1. **RV BuildStorm `rc=0 / bytes=0`**：首要根因是 `dd915660cebe0327dbda395c7d1ef87b9f446726` 改变 `exit_group()` 顺序，让非最后线程提前执行 `process.exit()` 和父进程通知；`d714302` 的 8 路并发负责放大和触发该竞态。
2. **LA 从不能开机到可以开机**：主要来自 `d5ffc675f2cff743b49eed1beccff94388b026ed` 的 LA trap、ASID、取指屏障、ELF 映射和 TLB/SMP 修改，与 RV 的 `wait4()` 根因不同。

最合理的修复方向不是在 `d765c66` 和后续 LA 支持之间二选一，而是：保留 LA bring-up 所需修改，RV 恢复 `d765c66` 的“最后线程才发布进程退出”语义；所有架构差异使用明确的 `riscv64`/`loongarch64` `cfg` 隔离。
