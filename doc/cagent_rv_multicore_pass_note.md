# CAgent 比赛说明：RISC-V 多核下如何保证稳定 Pass

本文针对 `img_decode/sdcard-rv-pub/glibc/cagent_testcode.sh` 这组比赛测例，说明我们之前为网络子系统做过哪些关键优化，以及这些优化为什么能让 `rv` 在多核下稳定通过、而不是靠单核绑定或偶然时序“碰巧过”。

## 1. 这个 case 为什么容易在多核下卡死

`cagent_testcode.sh` 的压力模型不是普通串行脚本，而是一个非常典型的本地并发 TCP 场景：

- 脚本先启动 `simple_llm_server 8080`，监听 `127.0.0.1:8080`。
- 随后并发拉起 10 个后台 `run_test` 任务。
- 每个任务都通过 `agent_lite --host 127.0.0.1 --port 8080` 发起本地 TCP 连接，再走一轮请求/响应。
- 脚本最后 `wait "${TEST_PIDS[@]}"`，只要其中某个连接长期卡在 `connect/accept/send/recv`，整组测试就会挂住。

直接看脚本就能确认这一点：

- 服务端启动：`img_decode/sdcard-rv-pub/glibc/cagent_testcode.sh:4-8`
- 客户端通过 loopback 发起请求：`img_decode/sdcard-rv-pub/glibc/cagent_testcode.sh:20-22`
- 10 个后台并发任务：`img_decode/sdcard-rv-pub/glibc/cagent_testcode.sh:43-111`
- 主脚本等待所有任务结束：`img_decode/sdcard-rv-pub/glibc/cagent_testcode.sh:113-121`

这意味着它对内核的要求不是“TCP 能用”这么简单，而是：

1. `127.0.0.1` loopback 连接在多核下不能互相卡住。
2. 阻塞式 `connect/accept/send/recv` 必须能持续推进。
3. 多 CPU 同时 poll 网络栈时，不能出现锁顺序反转和监听队列竞争。
4. 即使多个任务同时 spin/block，也不能把服务端饿死。

## 2. 我们的策略：不是回避多核，而是让多核路径本身稳定

最关键的一点是，我们最终并没有靠“绑到单核”来过这个 case。

当前 `src/2.sh` 里执行方式就是：

- `cd /glibc`
- `bash cagent_testcode.sh`

见 `src/2.sh:131-132`。

而之前为了调试临时存在过 `STARRY_PIN_CPU=0 bash cagent_testcode.sh` 这种单核绑定方式，后面已经明确去掉了。也就是说，当前通过的结论是建立在真正的多核运行之上的，而不是把问题绕开。

## 3. 多核下保证 Pass 的几个核心改动

### 3.1 为阻塞式 loopback `connect()` 加串行门，避免并发握手互相卡住

最直接的修复在 `arceos/modules/axnet/src/smoltcp_impl/tcp.rs:30-35,230-235`：

- 增加了 `LOOPBACK_CONNECT_GATE`
- 只对“阻塞式 + loopback”的 `connect()` 生效
- 建连成功后日志里会打出 `[TCP_IO] connect-gate-acquired ...`

这样做的原因是：`smoltcp` 这里只有一套共享的 loopback interface 和 socket set。多个 CPU 同时推进本地阻塞建连时，如果没有门控，容易出现“只有一个握手在推进，其余连接长时间停在 `SYN-SENT`”的情况。

我们没有把所有 TCP 都串行化，而是只收敛最危险的那一步：

- 仅限 loopback
- 仅限阻塞 connect
- 已经建立好的连接、监听端、非 loopback 流量仍然并发

这保证了稳定性，同时避免把整个网络栈做成大锁。

### 3.2 统一 poll 路径的锁顺序，并用 `NetPollGuard` 消除多 CPU poll 死锁

第二个关键点在 `arceos/modules/axnet/src/smoltcp_impl/mod.rs:80-113,242-267`：

- 新增 `NetPollGuard`
- 所有前台 `poll_interfaces()` 统一走 `poll_interfaces_blocking()`
- 只允许一个 CPU 进入完整 poll 链路
- 其他竞争者先 `yield_now()`，不带着半截锁等待

这解决的是典型的多核死锁问题：

- poll 过程会同时碰 interface、device、global socket set
- syscall 路径也会碰其中一部分锁
- 如果不同 CPU 以不同顺序拿锁，就可能出现 AB-BA 死锁

因此这里的目标不是“提升并行度”，而是先保证 shared socket set 的推进路径只有一种锁序，优先避免卡死。

### 3.3 `connect()` 显式修正锁顺序，避免握手阶段和 poll 路径互锁

`arceos/modules/axnet/src/smoltcp_impl/tcp.rs:258-281` 明确把 `connect()` 的加锁顺序改成了：

- 先锁 `LOOPBACK/iface`
- 再进入 `SOCKET_SET`

代码注释已经说得很清楚：这样做是为了和 `poll_interfaces()` 保持一致，避免 AB-BA 死锁。

也就是说，我们不是“猜测这里可能有问题”，而是已经把最危险的锁序做了明确约束。

### 3.4 `send()` 后立刻主动 poll，一次就把 loopback 数据真正交给对端

`arceos/modules/axnet/src/smoltcp_impl/tcp.rs:635-643` 是另一个非常关键的点。

这里修的是一个很隐蔽但很致命的问题：

- `send_slice()` 只是把数据写进本端 tx buffer
- 如果不再主动 poll，一部分数据不会马上进入对端 rx buffer
- 结果就是发送方以为自己发出去了，接收方还在阻塞 `recv()`
- 双方都在 `block_on()` 里循环，最后整组测试挂死

所以现在的逻辑是：

- `send()` 成功后立刻 `SOCKET_SET.poll_interfaces()`
- 用一次主动推进把 loopback 数据交付给对端

这对 `cagent` 特别重要，因为它本质上就是本地 client/server 的 request-response 循环，最怕“发端看起来成功、收端却一直收不到”。

### 3.5 `accept()` / `unlisten()` 重写成多核安全版本，避免监听队列竞争

`arceos/modules/axnet/src/smoltcp_impl/listen_table.rs:76-149` 解决的是服务端路径的竞争。

这里做了几件事：

- `unlisten()` 先从表里 `take()`，再在释放端口锁后 drop 队列，避免 `LISTEN_TABLE -> SOCKET_SET` 的反向锁序。
- `can_accept()` 不再长时间拿着 per-port 锁做 socket 状态查询，而是先拷贝句柄列表再判断。
- `accept()` 改成“先快照队列 -> 找到可接收 handle -> 重新加锁确认并删除”。
- 如果另一个 CPU 已经抢先 accept 了同一个 handle，本 CPU 就重试，而不是死等或读坏队列。

这一步对 `simple_llm_server` 很重要，因为服务端在本测例中会高频 accept 多个本地连接，多核下如果监听队列和 socket 状态查询仍然绑在同一把锁上，很容易出现抢占竞争甚至死锁。

### 3.6 阻塞等待从“纯自旋/yield”改成“先快让出，后短睡眠”，避免服务端被饿死

`arceos/modules/axnet/src/smoltcp_impl/tcp.rs:868-905` 的 `block_on()` 也做了关键调整：

- 前 100 次 `WouldBlock` 用 `yield_now()`
- 超过 100 次之后改为 `sleep(1ms)`

这解决的是另一个多核下很常见的问题：不是锁死，而是“大家都在忙等，真正需要跑的那一方拿不到调度时间”。

对 `cagent` 而言，这一方通常就是：

- 服务端 `simple_llm_server`
- 正在推进握手或收包的对端任务

如果所有阻塞端都高频 spin，哪怕没有严格意义上的死锁，也会表现成“看起来卡死”。  
现在这套策略的重点就是：先保低延迟，再在长等待时主动降压，让真正能推进状态的任务有机会运行。

### 3.7 纯 loopback 测试默认跳过 NIC poll，减少无意义竞争

`arceos/modules/axnet/src/smoltcp_impl/mod.rs:70-78,223-254` 里还有一个很实用的细节：

- `NEED_NIC_POLL` 只有在连接非 loopback 地址时才会置位
- 像 `cagent` 这种只访问 `127.0.0.1` 的场景，前台 poll 不会额外去碰 `ETH0`

这等于把本测例里完全无关的真实网卡轮询竞争从关键路径上拿掉了。  
对于“共享 socket set + 多 CPU 并发 poll”这种模型，少一层锁竞争就少一层不确定性。

## 4. 成功的 RISC-V 日志证据

下面用当前仓库里的成功日志 `rv.log` 作为实例说明。

### 4.1 这不是单核偶然通过，而是 `smp = 8` 下的结果

`rv.log:102-107` 明确写着：

- `arch = riscv64`
- `platform = riscv64-qemu-virt`
- `smp = 8`

对应日志位置可见 `rv.log:102-107`。

这说明后面的 `cagent` 通过，发生在 8 核 RISC-V 配置下，而不是单核串行环境。

### 4.2 日志里能直接看到 loopback 建连门控和收发推进

`rv.log:120-166` 开始就出现多轮：

- `[TCP_IO] connect-gate-acquired addr=127.0.0.1:8080`
- `[TCP_IO] connect-handshake-exit addr=127.0.0.1:8080 result=Ok(())`
- `[TCP_IO] send-enter ...`
- `[TCP_IO] send-exit ...`
- `[TCP_IO] recv-enter ...`
- `[TCP_IO] recv-exit ...`

这些日志正好对应我们上面提到的几个关键保障：

1. 建连不是任由多个 CPU 无序并发，而是带 gate 推进。
2. 握手最终都退出为 `Ok(())`，不是卡在 `SynSent/SynReceived`。
3. 发送后能看到接收端拿到结果，说明数据确实被推进到了对端，而不是留在本端 tx buffer 里。

### 4.3 该 case 最终 10 项全部通过，并且返回到后续阶段

`rv.log:460-471` 显示：

- `testcase cagent fs-usage pass 1023`
- `testcase cagent cpu pass 1116`
- `testcase cagent fs-create pass 1111`
- `testcase cagent fs-readwrite pass 1164`
- `testcase cagent kernel pass 1208`
- `testcase cagent date pass 1324`
- `testcase cagent factorial pass 1300`
- `testcase cagent network pass 1376`
- `testcase cagent fs-search pass 1374`
- `testcase cagent fs-directory pass 1390`

随后 `rv.log:473-476` 又显示：

- `Shutting down server...`
- `#### OS COMP TEST GROUP END cagent-glibc ####`
- 脚本继续进入后续 BuildStorm 阶段

这点很重要，因为它证明的不是“部分请求成功”，而是：

- 10 个后台任务全部结束
- `wait "${TEST_PIDS[@]}"` 没有挂死
- 服务端正常收尾
- 整个自动化流程成功返回后续测试

这正是比赛视角下最关键的“稳定 Pass”定义。

### 4.4 成功日志里还能看到明显的并发痕迹

例如 `rv.log:138-182`、`rv.log:211-333`、`rv.log:348-458` 可以看到：

- 多个 `Request: POST /v1/chat/completions HTTP/1.1`
- 多个 handle 的 `send-enter/send-exit/recv-enter/recv-exit` 交错出现
- 推理输出和网络日志混在一起

这说明运行状态并不是“单连接串行跑完一个再跑下一个”，而是真正有多条 loopback TCP 会话在交错推进。  
在这种情况下还能全部 pass，说明我们修的正是并发路径，而不是只修了一个串行 happy path。

## 5. 这份保证为什么对比赛有说服力

如果只从“测试过了”来讲，说明力其实不够。  
这份 case 的关键在于，我们能把“为什么过”解释成清晰的工程闭环：

1. 我们知道这个脚本本质上是 `本地 server + 10 个并发 loopback client`。
2. 我们知道多核下真正危险的是共享 socket set、监听队列和 poll 路径的竞争。
3. 我们针对这些点逐项做了约束：
   - 建连门控
   - 锁顺序统一
   - poll 串行化
   - send 后主动交付
   - accept 队列重写
   - 长等待降压避免饥饿
   - 纯 loopback 跳过 NIC 竞争
4. 成功 `rv.log` 又能直接看到：
   - `smp = 8`
   - 握手/收发日志完整推进
   - 10 项全部 pass
   - 脚本没有挂住并顺利进入后续阶段

所以，针对比赛可以把这条结论概括为：

> 我们不是通过关闭并发、绑定单核来规避问题，而是把 loopback TCP 在多核下最容易卡死的共享状态推进路径做了系统性修正；因此 `cagent` 这类“本地并发 client/server”测例可以在 `rv` 的 8 核环境下稳定通过。

## 6. 一句话总结

对 `cagent_testcode.sh` 这个 case，我们的核心做法不是“让网络能通”，而是：

> 在多核下把 loopback TCP 的建连、轮询、监听队列和阻塞等待全部改成可推进、可退让、无反向锁序的实现，因此脚本中的 10 路并发本地请求不会把内核拖进死锁或伪卡死，最终能够稳定 pass。
