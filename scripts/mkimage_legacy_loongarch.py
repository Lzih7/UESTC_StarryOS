#!/usr/bin/env python3
"""Create the vendor-compatible LoongArch legacy uImage used by LS2K1000-DP."""

import argparse
import pathlib
import struct
import time
import zlib


UIMAGE_MAGIC = 0x27051956
IH_OS_LINUX = 5
IH_ARCH_LOONGARCH = 0x1B  # confirmed from the board vendor's /boot/uImage
IH_TYPE_KERNEL = 2
IH_TYPE_SCRIPT = 6
IH_COMP_NONE = 0


def main() -> None:
    parser = argparse.ArgumentParser()
    parser.add_argument("input", type=pathlib.Path)
    parser.add_argument("output", type=pathlib.Path)
    parser.add_argument("--load", type=lambda value: int(value, 0), default=0x00200000)
    parser.add_argument("--entry", type=lambda value: int(value, 0), default=0x00200000)
    parser.add_argument("--name", default="Starry-LS2K1000LA")
    parser.add_argument("--type", choices=("kernel", "script"), default="kernel")
    args = parser.parse_args()

    payload = args.input.read_bytes()
    name = args.name.encode("ascii")[:32].ljust(32, b"\0")
    data_crc = zlib.crc32(payload) & 0xFFFFFFFF
    timestamp = int(time.time()) & 0xFFFFFFFF

    header = struct.pack(
        ">7I4B32s",
        UIMAGE_MAGIC,
        0,
        timestamp,
        len(payload),
        args.load,
        args.entry,
        data_crc,
        IH_OS_LINUX,
        IH_ARCH_LOONGARCH,
        IH_TYPE_KERNEL if args.type == "kernel" else IH_TYPE_SCRIPT,
        IH_COMP_NONE,
        name,
    )
    header_crc = zlib.crc32(header) & 0xFFFFFFFF
    header = struct.pack(">I", UIMAGE_MAGIC) + struct.pack(">I", header_crc) + header[8:]

    args.output.parent.mkdir(parents=True, exist_ok=True)
    args.output.write_bytes(header + payload)
    print(
        f"legacy uImage: {args.output} payload={len(payload)} "
        f"load=0x{args.load:08x} entry=0x{args.entry:08x} "
        f"hcrc=0x{header_crc:08x} dcrc=0x{data_crc:08x}"
    )


if __name__ == "__main__":
    main()
