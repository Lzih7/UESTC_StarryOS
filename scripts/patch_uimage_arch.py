#!/usr/bin/env python3
"""Patch a legacy uImage architecture byte and refresh its header CRC."""

import argparse
import pathlib
import struct
import zlib


UIMAGE_MAGIC = 0x27051956
HEADER_SIZE = 64
HCRC_OFFSET = 4
ARCH_OFFSET = 29


def main() -> None:
    parser = argparse.ArgumentParser()
    parser.add_argument("image", type=pathlib.Path)
    parser.add_argument("--arch", type=lambda value: int(value, 0), required=True)
    args = parser.parse_args()

    data = bytearray(args.image.read_bytes())
    if len(data) < HEADER_SIZE or struct.unpack_from(">I", data, 0)[0] != UIMAGE_MAGIC:
        raise SystemExit(f"not a legacy uImage: {args.image}")
    if not 0 <= args.arch <= 0xFF:
        raise SystemExit("architecture must fit in one byte")

    data[ARCH_OFFSET] = args.arch
    data[HCRC_OFFSET : HCRC_OFFSET + 4] = b"\0\0\0\0"
    header_crc = zlib.crc32(data[:HEADER_SIZE]) & 0xFFFFFFFF
    struct.pack_into(">I", data, HCRC_OFFSET, header_crc)
    args.image.write_bytes(data)
    print(f"patched {args.image}: arch=0x{args.arch:02x} hcrc=0x{header_crc:08x}")


if __name__ == "__main__":
    main()
