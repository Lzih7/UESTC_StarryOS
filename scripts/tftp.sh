#!/bin/bash
# scripts/tftp.sh — Python 3.11 TFTP 服务器一键管理脚本
#
# 用法:
#   ./scripts/tftp.sh start    启动 TFTP 服务器（后台）
#   ./scripts/tftp.sh stop     停止
#   ./scripts/tftp.sh restart  重启
#   ./scripts/tftp.sh status   查看状态
#   ./scripts/tftp.sh log      查看实时日志
#   ./scripts/tftp.sh test     自测（创建 test.txt + get）
#
# 依赖: python3.11 + tftpy (pip install tftpy)
# TFTP 目录: <项目根目录>/tftpboot
# 日志文件: /tmp/tftp.log

set -e

PYTHON=python3.11
# TFTP 根目录: 项目根目录下的 tftpboot
PROJECT_ROOT="$(cd "$(dirname "$0")/.." && pwd)"
TFTP_DIR="$PROJECT_ROOT/tftpboot"
TFTP_SCRIPT="$(dirname "$0")/tftp_server.py"
TFTP_LOG="/tmp/tftp.log"
PID_FILE="/tmp/tftp.pid"

# 生成 Python 启动脚本
ensure_script() {
    if [ ! -f "$TFTP_SCRIPT" ]; then
        cat > "$TFTP_SCRIPT" <<EOF
#!/usr/bin/env python3
import tftpy
import os
DIR = "$TFTP_DIR"
os.makedirs(DIR, exist_ok=True)
server = tftpy.TftpServer(DIR)
print(f"TFTP server on port 69, root={DIR}", flush=True)
try:
    server.listen("0.0.0.0", 69)
except KeyboardInterrupt:
    print("\\nShutting down")
EOF
        chmod +x "$TFTP_SCRIPT"
        echo "已生成 $TFTP_SCRIPT"
    fi
}

# 检查 tftpy 是否已装
check_deps() {
    if ! $PYTHON -c "import tftpy" 2>/dev/null; then
        echo "❌ tftpy 未安装，正在安装..."
        $PYTHON -m pip install tftpy
    fi
}

# 检查是否在跑
is_running() {
    if [ -f "$PID_FILE" ]; then
        local pid=$(cat "$PID_FILE" 2>/dev/null)
        if [ -n "$pid" ] && kill -0 "$pid" 2>/dev/null; then
            return 0
        fi
    fi
    # fallback: 检查 69 端口
    if sudo lsof -i :69 -t >/dev/null 2>&1; then
        return 0
    fi
    return 1
}

# 启动
start() {
    if is_running; then
        echo "⚠️  TFTP 服务器已在运行"
        status
        return 0
    fi

    check_deps
    ensure_script
    mkdir -p "$TFTP_DIR"
    chmod 777 "$TFTP_DIR"

    echo "🚀 启动 TFTP 服务器..."
    sudo nohup $PYTHON "$TFTP_SCRIPT" > "$TFTP_LOG" 2>&1 &
    local pid=$!
    echo "$pid" > "$PID_FILE"

    sleep 1

    if is_running; then
        echo "✅ 启动成功 (PID=$pid)"
        echo "   目录: $TFTP_DIR"
        echo "   日志: $TFTP_LOG"
        echo "   端口: UDP 69"
        sudo lsof -i :69 | head -3
    else
        echo "❌ 启动失败，查看日志:"
        tail -10 "$TFTP_LOG"
        return 1
    fi
}

# 停止
stop() {
    if [ -f "$PID_FILE" ]; then
        local pid=$(cat "$PID_FILE" 2>/dev/null)
        if [ -n "$pid" ] && kill -0 "$pid" 2>/dev/null; then
            sudo kill "$pid" 2>/dev/null || true
            echo "🛑 已停止 PID=$pid"
        fi
        rm -f "$PID_FILE"
    fi

    # 兜底：杀掉所有占 69 端口的进程
    local port_pids=$(sudo lsof -i :69 -t 2>/dev/null)
    if [ -n "$port_pids" ]; then
        sudo kill $port_pids 2>/dev/null || true
        echo "🛑 已清理 69 端口"
    fi

    if ! is_running; then
        echo "✅ 已完全停止"
    fi
}

# 重启
restart() {
    stop
    sleep 1
    start
}

# 状态
status() {
    echo "=== TFTP 服务器状态 ==="
    if is_running; then
        echo "✅ 运行中"
        sudo lsof -i :69 | head -3
        if [ -f "$PID_FILE" ]; then
            echo "PID: $(cat $PID_FILE)"
        fi
    else
        echo "❌ 未运行"
    fi
    echo ""
    echo "=== TFTP 目录内容 ==="
    ls -lh "$TFTP_DIR" 2>/dev/null || echo "目录不存在"
}

# 实时日志
log() {
    if [ -f "$TFTP_LOG" ]; then
        echo "=== 实时日志 (Ctrl+C 退出) ==="
        tail -f "$TFTP_LOG"
    else
        echo "日志文件不存在: $TFTP_LOG"
    fi
}

# 自测
test_tftp() {
    if ! is_running; then
        echo "❌ TFTP 服务器未运行，先 ./scripts/tftp.sh start"
        return 1
    fi

    echo "=== TFTP 自测 ==="

    # 创建测试文件
    echo "hello vf2 $(date)" > "$TFTP_DIR/test.txt"
    chmod 644 "$TFTP_DIR/test.txt"
    echo "已创建测试文件: $TFTP_DIR/test.txt"

    # Mac 本机 get
    cd /tmp
    rm -f test.txt
    tftp 127.0.0.1 <<EOF
get test.txt
quit
EOF

    if [ -f /tmp/test.txt ]; then
        echo "✅ 下载成功: $(cat /tmp/test.txt)"
        rm /tmp/test.txt
    else
        echo "❌ 下载失败"
        return 1
    fi

    echo ""
    echo "=== VF2 U-Boot 测试命令 ==="
    echo "在 VF2 串口执行:"
    echo "  StarFive # tftpboot 0x81000000 test.txt"
    echo "  StarFive # md.b 0x81000000 0x20"
}

# 帮助
help_usage() {
    cat <<EOF
TFTP 服务器管理脚本 (Python 3.11 + tftpy)

用法: ./scripts/tftp.sh <命令>

命令:
  start     启动 TFTP 服务器（后台）
  stop      停止
  restart   重启
  status    查看状态
  log       查看实时日志
  test      自测（创建 test.txt + 下载验证）

配置:
  Python:   $PYTHON
  目录:     $TFTP_DIR
  日志:     $TFTP_LOG
  端口:     UDP 69

示例:
  ./scripts/tftp.sh start
  ./scripts/tftp.sh status
  ./scripts/tftp.sh test
EOF
}

# 主入口
case "${1:-help}" in
    start)   start ;;
    stop)    stop ;;
    restart) restart ;;
    status)  status ;;
    log)     log ;;
    test)    test_tftp ;;
    help|-h|--help) help_usage ;;
    *) echo "未知命令: $1"; help_usage; exit 1 ;;
esac
