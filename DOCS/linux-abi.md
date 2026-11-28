# Linux ABI 支持现状

本文按子系统列出内核当前对 Linux 用户态 ABI 的支持程度，并给出值得扩展的方向。

依据：系统调用分发表 [src/syscall.rs](../src/syscall.rs)，以及 `api/src/imp/`、`core/src/vfs/` 下的实现。只统计 riscv64 / loongarch64 实际编译的分支，`#[cfg(target_arch = "x86_64")]` 的旧式调用（`open`、`stat`、`fork`、`pipe` 等）不计入。

“支持”指已接入分发表并有实际逻辑；“桩”指固定返回成功或固定值；未接入的调用统一落到默认分支，返回 `ENOSYS` 并打印 `Unimplemented syscall`。

## 1. 总体情况

| 项目 | 现状 |
| --- | --- |
| 架构 | riscv64、loongarch64（generic 系统调用号表） |
| 用户态 | 静态与动态链接的 musl、glibc 程序；BusyBox；`#!` 脚本 |
| ELF 装载 | 支持解释器（`PT_INTERP`），会压入 auxv；无 vDSO，`/proc/self/maps` 中的 `[vdso]` 行只是伪造的文本 |
| 系统调用 | 约 190 个已接入，其中十余个是桩 |
| `uname` | `sysname=Linux`，`release=10.0.0` |
| 身份 | 默认 uid/gid 为 0；`capget` 返回全部能力 |

## 2. 分子系统支持情况

### 2.1 进程与线程

- **创建** `clone`、`execve`

  clone 支持 `VM`、`FS`、`FILES`、`SIGHAND`、`THREAD`、`VFORK`、`PARENT`、`SETTLS`、`PARENT_SETTID`、`CHILD_SETTID`、`CHILD_CLEARTID`、`SYSVSEM`。`CLONE_NEW*` 只做权限检查，不会真正创建命名空间

- **vfork 行为** riscv64 和 loongarch64 的系统调用表没有独立的 `vfork` 号。通过 `clone(CLONE_VFORK)` 创建子进程时，调用线程会等待该子进程成功执行 `execve` 或退出。

  非线程路径即使同时设置 `CLONE_VM`，也会给子进程创建独立的地址空间副本，以免子进程执行 `execve` 时替换父进程的地址空间。相关代码见 [clone.rs](../api/src/imp/task/clone.rs)。

- **退出与回收** `exit`、`exit_group`、`wait4`

  wait4 支持 `WNOHANG`、`WUNTRACED`、`WCONTINUED`、`WALL`、`WCLONE`、`WNOTHREAD`，能上报停止状态
- **进程信息** `getpid`、`getppid`、`gettid`、`getrusage`、`set_tid_address`
- **会话与进程组** `setsid`、`getsid`、`setpgid`、`getpgid`
- **身份** `get[e]uid`、`get[e]gid`、`setuid`、`setgid`、`setreuid`、`setregid`、`setresuid`、`setresgid`、`getgroups`、`setgroups`、`capget`、`capset`、`umask`

  没有 `getresuid/getresgid`
- **资源** `prlimit64`

  只处理 `RLIMIT_STACK`、`RLIMIT_NOFILE`、`RLIMIT_FSIZE`、`RLIMIT_CORE`
- **其他** `prctl`、`membarrier`

  prctl 只实现 `PR_GET/SET_DUMPABLE`

**未接入** `clone3`（显式返回 `ENOSYS`，libc 会回退到 clone）、`waitid`、`execveat`、`unshare`、`setns`、`ptrace`、`pidfd_*`、`personality`、`rseq`（显式返回 `ENOSYS`）

### 2.2 调度

- `sched_yield`、`nanosleep`、`clock_nanosleep`
- `sched_get/setaffinity`

  配合 SMP 迁移，见 [smp.md](smp.md)
- `sched_get/setscheduler`、`sched_getparam`、`sched_get/setattr`

  策略取值为 `SCHED_OTHER/FIFO/RR`
- `getpriority`、`setpriority`

  支持 `PRIO_PROCESS/PGRP/USER`，有权限检查（`EPERM`、`EACCES`），fork 时继承 nice 值，`/proc/<pid>/stat` 能看到该值。当前的 round-robin 调度器不使用它，所以不影响 CPU 份额

**未接入** `sched_get_priority_max`、`sched_get_priority_min`、`sched_rr_get_interval`、`getcpu`

### 2.3 内存管理

- `brk`、`mmap`、`munmap`、`mremap`、`mprotect`

  mmap 支持匿名、私有、共享、`MAP_FIXED[_NOREPLACE]`、`POPULATE`、`STACK`、`NORESERVE`、`HUGETLB` 等标志，细节见 [mm/sys_mmap.md](mm/sys_mmap.md)
- `madvise`、`msync`、`mincore`、`mlock`、`munlock`

  madvise 能识别全部 `MADV_*`，多数只校验参数
- `get_mempolicy`

  `set_mempolicy`、`mbind` 是桩

**未接入** `mlockall/munlockall`、`mlock2`、`memfd_create`（显式返回 `ENOSYS`）、`userfaultfd`、`process_vm_readv/writev`、`pkey_*`

### 2.4 文件系统

- **打开与描述符** `openat`、`close`、`dup`、`dup3`、`fcntl`、`flock`
- **fcntl 命令** `F_DUPFD[_CLOEXEC]`、`F_GET/SETFD`、`F_GET/SETFL`、`F_GETLK/SETLK/SETLKW`、`F_GET/SETOWN`、`F_GET/SETPIPE_SZ`、`F_SETLEASE`
- **读写** `read`、`write`、`readv`、`writev`、`pread64`、`pwrite64`、`preadv`、`pwritev`、`preadv2`、`pwritev2`、`lseek`
- **零拷贝** `sendfile`、`copy_file_range`、`splice`
- **截断与同步** `truncate`、`ftruncate`、`fallocate`、`fsync`、`fdatasync`、`sync`、`syncfs`、`fadvise64`
- **目录与路径** `mkdirat`、`mknodat`、`getdents64`、`linkat`、`unlinkat`、`symlinkat`、`readlinkat`、`renameat`、`renameat2`、`chdir`、`fchdir`、`getcwd`
- **元数据** `fstat`、`fstatat`、`statx`、`statfs`、`fstatfs`、`faccessat`、`faccessat2`、`utimensat`、`fchmod`、`fchmodat`、`fchmodat2`、`fchown`、`fchownat`
- **扩展属性** 12 个 `*xattr` 都已接入，但都是桩：list 返回空，get 返回无数据
- **挂载** `mount/umount2`：支持 `MS_BIND`、`MS_MOVE`、`MS_REMOUNT`、`MS_RDONLY`、`MS_REC` 和 shared/private/slave/unbindable 传播标志。新挂载只接受 `tmpfs` 和 `vfat` 类型
- **ioctl**
  - **终端** `TCGETS/TCSETS[W/F]`、`TIOCGWINSZ/TIOCSWINSZ`、`TIOCGPGRP/TIOCSPGRP`、`TIOCINQ`
  - **通用** `FIONBIO/FIONREAD`
  - **块设备** `BLKGETSIZE/BLKRO*/BLKRA*`
  - **loop 设备** `LOOP_SET_FD/LOOP_CLR_FD`、`LOOP_GET_STATUS`、`LOOP_SET_STATUS`

**未接入** `openat2`、`close_range`、`chroot`、`pivot_root`、`sync_file_range`、`inotify_*`、`fanotify_*`、`name_to_handle_at`、`io_setup` 等 AIO 调用、`io_uring_*`（显式返回 `ENOSYS`）

文件系统类型：根盘是 ext4（lwext4），另有 vfat、tmpfs、devfs、procfs。各自的实现细节见 [vfs.md](vfs.md)。

### 2.5 伪文件系统

- `/dev`

  `null`、`zero`、`full`、`random`、`urandom`、`rtc0`、`kmsg`、`shm/`、`loop0..N`
- `/proc`

  `mounts`、`modules`、`meminfo`、`uptime`、`sysvipc/shm`。其中 `sys/kernel/` 下有 `pid_max`、`shmmax`、`shmmni`、`shmall`、`core_pattern`、`domainname`。还有 `sys/fs/*`、`sys/vm/drop_caches`
- `/proc/<pid>`、`/proc/self`

  `stat`、`status`、`maps`、`mounts`、`exe`、`task/`、`oom_score_adj`、`coredump_filter`
- `/etc/passwd`

  内核启动时生成一行 `nobody:x:0:0::/musl:/bin/sh`；交互模式（`RUN_TYPE=4`）下改写为 root 条目

**缺失** `/proc/cpuinfo`、`/proc/loadavg`、`/proc/version`、`/proc/<pid>/` 下的 `cmdline`、`environ`、`fd/`、`cwd`、`/dev/pts` 与 `/dev/ptmx`、`/sys`

### 2.6 I/O 多路复用与事件

- `ppoll`、`pselect6`
- `epoll_create1`、`epoll_ctl`、`epoll_pwait`、`epoll_pwait2`

  只实现水平触发的 `EPOLLIN`、`EPOLLOUT`、`EPOLLERR`。可监听的对象限于 pipe、socket、Unix socket、标准输入输出和 eventfd。**普通文件、timerfd 等会返回 `EPERM`**
- `eventfd2`

  支持 `EFD_NONBLOCK`、`EFD_SEMAPHORE`、`EFD_CLOEXEC`
- `pipe2`

  管道容量可通过 `F_SETPIPE_SZ` 调整

**未完成** `timerfd_create` 校验参数后返回 `ENOSYS`，`timerfd_settime/gettime` 未接入；`signalfd4` 显式返回 `ENOSYS`；没有 `EPOLLET`、`EPOLLONESHOT`、`EPOLLHUP`、`EPOLLRDHUP`

### 2.7 信号

- `rt_sigaction`、`rt_sigprocmask`、`rt_sigpending`、`rt_sigreturn`、`rt_sigsuspend`、`rt_sigtimedwait`、`sigaltstack`

  sa_flags 支持 `SA_SIGINFO`、`SA_RESTART`、`SA_NODEFER`、`SA_RESETHAND`、`SA_ONSTACK`、`SA_RESTORER`
- `kill`、`tkill`、`tgkill`、`rt_sigqueueinfo`、`rt_tgsigqueueinfo`

  支持 `SIGSTOP/SIGCONT/SIGTSTP` 的停止与继续语义
- **缺页** 非法访问时投递 `SIGSEGV`，并支持栈自动扩展（[src/mm.rs](../src/mm.rs)）

**缺失** 没有 core dump；终端驱动不产生 `SIGINT`/`SIGTSTP`，所以交互 shell 里按 Ctrl-C 无法中断前台程序

### 2.8 同步

- `futex`

  只有 `WAIT`、`WAKE`、`WAIT_BITSET`、`WAKE_BITSET`、`REQUEUE/CMP_REQUEUE`，其余操作返回 `ENOSYS`
- `get/set_robust_list`

**缺失** `FUTEX_WAKE_OP`、`FUTEX_LOCK_PI`、`FUTEX_UNLOCK_PI`、`FUTEX_TRYLOCK_PI`、`FUTEX_WAIT_REQUEUE_PI`、`futex_waitv`

### 2.9 进程间通信

- **System V 共享内存** `shmget`、`shmat`、`shmdt`、`shmctl`

  支持 `IPC_STAT`、`IPC_SET`、`IPC_RMID`、`IPC_INFO`、`SHM_STAT`、`SHM_INFO`、`SHM_LOCK`、`SHM_UNLOCK`、`SHM_RDONLY`、`SHM_RND`、`SHM_REMAP`

**缺失** System V 消息队列 `msg*`、信号量 `sem*`；POSIX 消息队列 `mq_*`

### 2.10 网络

- **套接字族与类型** `AF_INET/AF_INET6` 的 `SOCK_STREAM`、`SOCK_DGRAM`。`AF_UNIX` 的 `STREAM`、`DGRAM`，以及 socketpair 的 `SEQPACKET`。Unix socket 支持抽象地址
- **调用** `socket`、`socketpair`、`bind`、`connect`、`listen`、`accept`、`accept4`、`getsockname`、`getpeername`、`sendto`、`recvfrom`、`sendmsg`、`recvmsg`、`sendmmsg`、`recvmmsg`、`getsockopt`、`setsockopt`、`shutdown`
- **套接字选项** `SO_REUSEADDR`、`SO_ERROR`、`SO_TYPE`、`SO_BROADCAST`、`SO_RCVBUF`、`SO_SNDBUF`、`SO_RCVTIMEO`、`SO_PEERCRED`、`SO_BINDTODEVICE`、`TCP_NODELAY`、`IP_TTL`、`IP_ADD/DROP_MEMBERSHIP`

**缺失** `SOCK_RAW`（返回 `EPROTONOSUPPORT`）、`AF_NETLINK`、`AF_PACKET`；Unix socket 传递描述符（`SCM_RIGHTS`）；`SO_KEEPALIVE`、`SO_LINGER`、`SO_SNDTIMEO` 等常用选项

### 2.11 时间

- `clock_gettime`、`clock_getres`、`gettimeofday/times`

  时钟：`REALTIME[_COARSE]`、`MONOTONIC[_RAW/_COARSE]`、`BOOTTIME`、`PROCESS_CPUTIME_ID`、`THREAD_CPUTIME_ID`
- **POSIX 定时器** `timer_create`、`timer_settime`、`timer_gettime`、`timer_delete`、`timer_getoverrun`
- `getitimer/setitimer`

**缺失** `clock_settime`、`settimeofday`、`adjtimex`；timerfd（见 2.6）

### 2.12 系统信息与其他

- `uname`、`sysinfo`、`syslog`、`getrandom`、`reboot`

  reboot 会校验 magic，支持 `RESTART/POWER_OFF/HALT`
- **riscv 专有** `riscv_flush_icache`（会刷新所有 hart 的 icache）；`riscv_hwprobe` 是桩

**缺失** `sethostname`、`setdomainname`、`seccomp`（显式返回 `ENOSYS`）、`landlock_*`、`bpf`、`perf_event_open`、`init_module`

## 3. 值得扩展的功能

以下按收益和成本粗略分为三级。“收益”指能让哪些常见软件或测试跑起来。

### 高优先级

#### 伪终端与终端行规程

提供 `/dev/ptmx` 和 `/dev/pts`，实现 `ICANON`、回显、`^C` 触发 `SIGINT`、`^Z` 触发 `SIGTSTP`。

- **收益** 交互式 shell 可以 Ctrl-C 中断程序、做作业控制；能跑 `script`、`expect`、`tmux` 和 sshd 会话。shell 启动时的 “can't access tty; job control turned off” 也会消失
- **工作量与要点** 中到大。需要实现 tty 层、会话与控制终端的关联、`TIOCSCTTY`/`TIOCNOTTY` 等 ioctl。现在的 `TCGETS/TCSETS` 已经是一个起点

#### timerfd 与 signalfd

- **收益** systemd、libuv（Node.js）、nginx、QEMU 等事件循环都依赖它们；LTP 中有 `timerfd*`、`signalfd*` 用例
- **工作量与要点** 小到中。已有 eventfd 和 POSIX 定时器可以复用。要同时把它们加入 epoll 可监听对象的白名单

#### epoll 完整化

补齐 `EPOLLET`、`EPOLLONESHOT`、`EPOLLHUP`、`EPOLLRDHUP`、`EPOLLEXCLUSIVE`，允许监听普通文件和更多 fd 类型。

- **收益** 高性能网络程序（nginx、redis、libevent）默认使用边沿触发
- **工作量与要点** 中。当前 `poll_all` 每次都全量轮询，可以顺带改为基于唤醒回调的就绪队列

#### `memfd_create` + 文件封印（`F_ADD_SEALS`）

- **收益** glibc 和 Wayland 工具链、JIT（V8、LuaJIT）、Python multiprocessing 会用到
- **工作量与要点** 小。底层直接用 tmpfs 的匿名 inode 即可

### 中优先级

#### `waitid`、`pidfd_open`、`pidfd_send_signal`、`clone3`

- **收益** 新版 glibc 的 `posix_spawn`、Python 3.9+ 的 subprocess、systemd 会优先使用这些调用；现在依赖 libc 回退
- **工作量与要点** 小到中。clone3 只需把 `struct clone_args` 映射到现有 clone 路径

#### System V 信号量和消息队列；POSIX `mq_*`

- **收益** 很多 LTP ipc 用例、PostgreSQL、传统服务器程序需要
- **工作量与要点** 中。可以复用 shm 的 IPC key 和权限框架

#### `/proc` 补全：`cpuinfo`、`loadavg`、`version`、`<pid>/cmdline`、`environ`、`fd/`、`cwd`

- **收益** `ps`、`top`、`free`、`htop`、`lsof` 以及 Python、Rust 运行时启动时会读取
- **工作量与要点** 小。框架已经存在，主要是生成文本

#### Unix socket 的 `SCM_RIGHTS`/`SCM_CREDENTIALS`

- **收益** D-Bus、Wayland、systemd 的 socket 激活、容器运行时
- **工作量与要点** 中。需要在 sendmsg/recvmsg 中解析 cmsg 并在进程之间传递 fd

#### `inotify`

- **收益** 构建工具、编辑器、`tail -f` 的高效实现、文件同步工具
- **工作量与要点** 中。需要在 VFS 的写、创建、删除路径上插入通知钩子

#### futex PI 系列与 `FUTEX_WAKE_OP`

- **收益** glibc 的 `pthread_mutex` 带 `PTHREAD_PRIO_INHERIT` 时、cyclictest 的 `-p` 模式需要；glibc 的条件变量在某些版本会用到 WAKE_OP
- **工作量与要点** 中。需要实现优先级继承，或者先做一个不带继承的语义近似版本

#### 真正的 vDSO

- **收益** `clock_gettime`、`gettimeofday` 不再陷入内核，lmbench 和 cyclictest 的时间开销会明显下降
- **工作量与要点** 中。需要把一个小 ELF 映射到用户地址空间，并在 auxv 中设置 `AT_SYSINFO_EHDR`，还要维护共享的时间页

### 低优先级

#### 命名空间：`unshare/setns` + `CLONE_NEW*` 的真实语义（先做 UTS、mount、PID）

- **收益** 容器（runc、bubblewrap）、隔离测试
- **工作量与要点** 大。mount 命名空间可以建立在现有挂载传播实现之上

#### `chroot`、`pivot_root`、`openat2`、`close_range`

- **收益** 容器启动流程，以及新版 libc、Rust std 的 fd 清理
- **工作量与要点** 小。`close_range` 只需几十行

#### `ptrace`

- **收益** 让 gdb、strace 在系统内部可用，对调试本内核本身很有价值
- **工作量与要点** 大。需要停止态、寄存器读写、单步执行，涉及双架构的差异

#### 真实的 xattr 存储

- **收益** ext4 本身支持 xattr；`cp -a`、ACL、SELinux 标签会用到
- **工作量与要点** 小到中。lwext4 提供了相应接口，主要工作是打通调用路径

#### 网络：`SOCK_RAW`/`AF_PACKET`、`AF_NETLINK`（至少 `RTM_GETLINK/GETADDR`）

- **收益** `ping`、`ip addr`、`ifconfig`，以及 glibc 的 `getifaddrs`
- **工作量与要点** 中到大

### 建议的落地顺序

1. **先补齐小件**：`memfd_create`、`close_range`、`waitid`、`clone3`、`/proc` 的几个文件。改动量小，能直接减少 libc 回退路径和 `Unimplemented syscall` 告警。
2. **再做事件三件套**：timerfd、signalfd、epoll 完整化。三者共享就绪通知机制，适合放在一起设计。
3. **最后做终端子系统**：pty 加行规程，显著改善 `RUN_TYPE=4` 交互模式的体验（Ctrl-C、作业控制）。
4. 其余项目按目标测例或目标软件按需推进。

## 4. 如何确认某个调用的现状

- 查分发表：`grep -n "Sysno::<name>" src/syscall.rs`。
- 运行时观察：用 `make LOG=warn rv RUN_TYPE=...` 启动，未实现的调用会打印 `Unimplemented syscall: <name>`。
- 本文是按代码梳理的静态结果，不代表对应的 LTP 用例一定能通过。测试通过情况以 `auto-test/` 的运行结果为准。
