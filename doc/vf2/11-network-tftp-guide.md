# 电脑与 VisionFive 2 网络配置指南

直连方案：Mac USB 网卡 ── 网线 ── VF2 ETH0。本文档只讲网络配置与验证，不涉及 TFTP/内核下载。

## 1. 拓扑

```
[Mac] USB 网卡 en6     ─── 网线 ───    VF2 ETH0
     192.168.100.10                      192.168.100.20
     255.255.255.0                       255.255.255.0
```

- 网段选 `192.168.100.0/24`，避开 Wi-Fi 所在网段
- 普通直通网线即可（千兆网口支持 Auto-MDI/MDIX）
- 网线插 VF2 **ETH0**（靠近 USB-C 电源口的 RJ45）

## 2. Mac 端配置

### 2.1 找网口名

```bash
networksetup -listallhardwareports
```

输出示例：
```
Hardware Port: USB 10/100/1000 LAN
Device: en6                                    ← 这是 USB 网卡
Ethernet Address: 60:7d:09:a1:ae:05

Hardware Port: Wi-Fi
Device: en0                                    ← Wi-Fi
```

### 2.2 验证物理链路 UP

```bash
ifconfig en6 | grep -E "ether|media|status"
```

期望输出：
```
ether 60:7d:09:a1:ae:05
media: autoselect (1000baseT <full-duplex>)
status: active
```

`status: active` + `media: 1000baseT` = 网线插对，物理层通了。

### 2.3 配置 IP

```bash
sudo ifconfig en6 inet 192.168.100.10 netmask 255.255.255.0
```

验证：
```bash
ifconfig en6 | grep "inet "
```

期望：
```
inet 192.168.100.10 -- 0xffffff00 broadcast 192.168.100.255
```

### 2.4 永久生效（GUI 配置）

1. 系统偏好设置 → 网络
2. 左侧选「USB 10/100/1000 LAN」
3. 「配置 IPv4」→「手动」
4. IP: `192.168.100.10`，子网掩码: `255.255.255.0`
5. 点「应用」

### 2.5 关防火墙

```bash
sudo /usr/libexec/ApplicationFirewall/socketfilterfw --setglobalstate off
sudo /usr/libexec/ApplicationFirewall/socketfilterfw --getglobalstate
```

期望：`Firewall is disabled. (State = 0)`

## 3. ⚠️ APIPA 坑

如果 `ifconfig en6` 看到的是：
```
inet 169.254.31.31 netmask 0xffff0000
```

这是 macOS 自动分配的 APIPA 地址（DHCP 检测不到时分派），**必须删掉**：

```bash
sudo ifconfig en6 delete 169.254.31.31
sudo ifconfig en6 inet 192.168.100.10 netmask 255.255.255.0
ifconfig en6 | grep "inet "
```

## 4. VF2 端配置（U-Boot）

### 4.1 找串口设备名

串口设备名是**动态**的，每次插拔可能变化，必须先查：

```bash
ls /dev/cu.* /dev/tty.* 2>/dev/null | grep -iE "usb|serial"
```

常见输出（取决于 USB-TTL 芯片型号）：

| 芯片 | 设备名示例 |
|---|---|
| CH340 | `/dev/cu.wchusbserial1420` |
| CP2102 | `/dev/cu.SLAB_USBtoUART` |
| FT232 | `/dev/cu.usbserial-A10XYPX4` |

如果没有输出，说明驱动没装或 USB-TTL 模块没插好。

> macOS 上用 `cu.*` 而不是 `tty.*`（`cu` 是 callout 设备，适合终端通信）。

### 4.2 进入 U-Boot

Mac 端打开串口（**把下面的设备名换成你查到的**）：
```bash
picocom -b 115200 /dev/cu.wchusbserial1420
```

VF2 上电，看到 `Hit any key to stop autoboot: 3` 时按回车，进入：
```
StarFive #
```

> 退出 picocom：`Ctrl+A` 然后 `Ctrl+X`

### 4.3 配置网络环境变量

```
StarFive # setenv ipaddr 192.168.100.20
StarFive # setenv serverip 192.168.100.10
StarFive # setenv netmask 255.255.255.0
StarFive # saveenv
```

期望：
```
Saving Environment to SPIFlash... Erasing SPI flash...Writing to SPI flash...done
 OK
```

### 4.4 切换网口（如果默认走 ETH1）

查看当前网口：
```
StarFive # printenv ethact
ethact=ethernet@16040000        ← ETH1
```

切到 ETH0：
```
StarFive # setenv ethact ethernet@16030000
StarFive # saveenv
```

或直接把网线换到 ETH0（靠近 USB-C 电源口）。

## 5. 验证连通性

### 5.1 VF2 ping Mac

```
StarFive # ping 192.168.100.10
Using ethernet@16030000 device
host 192.168.100.10 is alive
```

看到 `is alive` = 网络通了。

### 5.2 Mac 端查 ARP 表

```bash
arp -a | grep 192.168.100
```

期望：
```
? (192.168.100.20) at xx:xx:xx:xx:xx:xx on en6 ifscope [en6]
```

### 5.3 Mac 端抓包确认 ARP

```bash
sudo tcpdump -i en6 -n arp
```

然后在 VF2 端 `ping 192.168.100.10`，Mac 端应看到：
```
ARP, Request who-has 192.168.100.10 tell 192.168.100.20, length 28
ARP, Reply 192.168.100.10 is-at 60:7d:09:a1:ae:05, length 28
```

只看到 Request 没有 Reply = Mac 没响应 ARP，检查：
1. Mac 防火墙是否关了
2. en6 IP 是否正确（不是 169.254.x.x）
3. 网线是否插在 ETH0

## 6. 故障排查

### 6.1 现象对照表

| 现象 | 原因 | 解决 |
|---|---|---|
| Mac `media: inactive` | 网线没插好 | 检查网线两头 |
| Mac `media: autoselect (none)` | PHY 协商失败 | 重启 VF2 |
| VF2 `EQOS_DMA_MODE_SWR stuckFAILED` | PHY 复位失败 | 重启 VF2 |
| VF2 `ARP Retry count exceeded` | Mac 没响应 ARP | 检查 Mac IP 和防火墙 |
| Mac `inet 169.254.x.x` | APIPA 自动地址 | 删除后重新配 IP |
| VF2 `ping failed; host not alive` | IP/网口/防火墙 | 按下面顺序排查 |

### 6.2 Mac 端排查顺序

```bash
# 1. 确认 IP 正确（不是 169.254）
ifconfig en6 | grep "inet "

# 2. 确认防火墙关闭
sudo /usr/libexec/ApplicationFirewall/socketfilterfw --getglobalstate

# 3. 确认物理链路 UP
ifconfig en6 | grep "status"

# 4. 看 ARP 表
arp -a | grep 192.168.100
```

### 6.3 VF2 端排查顺序

```
StarFive # printenv ipaddr         ← 应为 192.168.100.20
StarFive # printenv serverip       ← 应为 192.168.100.10
StarFive # printenv netmask        ← 应为 255.255.255.0
StarFive # printenv ethact         ← 应为 ethernet@16030000 (ETH0)
StarFive # mii device              ← 看可用网口列表
```

## 7. 一键诊断脚本

存为 `~/vf2-net-check.sh`：

```bash
#!/bin/bash
set +e

NET_IF="${NET_IF:-en6}"
HOST_IP="${HOST_IP:-192.168.100.10}"
VF2_IP="${VF2_IP:-192.168.100.20}"

echo "== [1] 网口 $NET_IF 状态 =="
ifconfig $NET_IF | grep -E "ether|inet |media|status"
echo

echo "== [2] IP 检查 =="
ip=$(ifconfig $NET_IF | grep "inet " | awk '{print $2}')
if echo "$ip" | grep -q "^169.254"; then
    echo "  ❌ APIPA 地址: $ip"
    echo "  修复: sudo ifconfig $NET_IF delete $ip && sudo ifconfig $NET_IF inet $HOST_IP netmask 255.255.255.0"
elif [ "$ip" = "$HOST_IP" ]; then
    echo "  ✅ IP 正确: $ip"
else
    echo "  ❌ IP 不对 (实际: $ip, 期望: $HOST_IP)"
fi
echo

echo "== [3] 防火墙 =="
sudo /usr/libexec/ApplicationFirewall/socketfilterfw --getglobalstate
echo

echo "== [4] ping VF2 ($VF2_IP) =="
ping -c 3 -t 2 $VF2_IP 2>&1 | tail -4
echo

echo "== [5] ARP 表 =="
arp -a | grep "192.168.100"
echo

echo "== 诊断完成 =="
```

使用：
```bash
chmod +x ~/vf2-net-check.sh
sudo ~/vf2-net-check.sh

# 自定义参数
NET_IF=en7 HOST_IP=192.168.1.10 VF2_IP=192.168.1.20 sudo -E ~/vf2-net-check.sh
```

## 8. 关键信息速查

| 项目 | 值 |
|---|---|
| Mac USB 网卡接口名 | `en6`（用 `networksetup -listallhardwareports` 查）|
| Mac IP | `192.168.100.10` |
| VF2 IP | `192.168.100.20` |
| 子网掩码 | `255.255.255.0` |
| VF2 网口 | ETH0 (`ethernet@16030000`，靠近 USB-C) |
| 串口波特率 | 115200, 8N1 |
| 串口设备 | `/dev/cu.wchusbserial*`（CH340）|

## 9. 完整命令速查

### Mac 端首次配置

```bash
# 1. 配 IP
sudo ifconfig en6 inet 192.168.100.10 netmask 255.255.255.0

# 2. 关防火墙
sudo /usr/libexec/ApplicationFirewall/socketfilterfw --setglobalstate off

# 3. 验证
ifconfig en6 | grep "inet "
sudo lsof -i :69 2>/dev/null  # 可选
```

### VF2 U-Boot 首次配置

```
StarFive # setenv ipaddr 192.168.100.20
StarFive # setenv serverip 192.168.100.10
StarFive # setenv netmask 255.255.255.0
StarFive # setenv ethact ethernet@16030000
StarFive # saveenv
StarFive # ping 192.168.100.10
```

### 日常验证

```bash
# Mac 端
ifconfig en6 | grep "inet "
arp -a | grep 192.168.100

# VF2 端
StarFive # ping 192.168.100.10
```
