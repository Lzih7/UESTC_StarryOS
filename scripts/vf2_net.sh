#!/bin/bash
# scripts/vf2_net.sh
#
# Mac 主机端 VF2 直连网络一键配置
#
# 用法:
#   ./scripts/vf2_net.sh        # 配置 + 验证
#   ./scripts/vf2_net.sh status  # 查看当前状态

set -e

NET_IF="${VF2_NET_IF:-en6}"           # USB 千兆网卡
MAC_IP="192.168.100.10"
BOARD_IP="192.168.100.20"
NETMASK="255.255.255.0"

case "${1:-setup}" in
    setup)
        echo "==[1/3] 配置 ${NET_IF} IP=${MAC_IP}/${NETMASK} =="
        sudo ifconfig "$NET_IF" inet "$MAC_IP" netmask "$NETMASK"

        echo "==[2/3] 验证接口 =="
        ifconfig "$NET_IF" | grep -E "inet |status"

        echo "==[3/3] ping 板子 ${BOARD_IP} =="
        ping -c 3 -t 2 "$BOARD_IP" || echo "  (ping 失败: 检查网线/U-Boot ipaddr)"
        ;;

    status)
        echo "== ${NET_IF} 状态 =="
        ifconfig "$NET_IF" 2>/dev/null | grep -E "inet |ether|status" || echo "接口不存在"
        echo
        echo "== ARP 表 (192.168.100.*) =="
        arp -a | grep "192.168.100" || echo "(空)"
        echo
        echo "== TFTP 69 端口 =="
        lsof -iUDP:69 -n -P 2>/dev/null || echo "(TFTP 未启动)"
        ;;

    *)
        echo "用法: $0 [setup|status]"
        echo "  setup  (默认): 配置 Mac 端 IP + ping 板子"
        echo "  status: 查看接口/ARP/TFTP 状态"
        ;;
esac
