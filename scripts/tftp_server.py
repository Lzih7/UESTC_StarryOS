#!/usr/bin/env python3
import tftpy
import os
DIR = "/Users/liubin/Desktop/T202510003996120-1441/tftpboot"
os.makedirs(DIR, exist_ok=True)
server = tftpy.TftpServer(DIR)
print(f"TFTP server on port 69, root={DIR}", flush=True)
try:
    server.listen("0.0.0.0", 69)
except KeyboardInterrupt:
    print("\nShutting down")
