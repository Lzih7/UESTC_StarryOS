#!/usr/bin/env python3
import tftpy
import os

SCRIPT_DIR = os.path.dirname(os.path.abspath(__file__))
DIR = os.path.abspath(os.path.join(SCRIPT_DIR, "..", "tftpboot"))

os.makedirs(DIR, exist_ok=True)
server = tftpy.TftpServer(DIR)
print(f"TFTP server on port 69, root={DIR}", flush=True)
try:
    server.listen("0.0.0.0", 69)
except KeyboardInterrupt:
    print("\nShutting down")
