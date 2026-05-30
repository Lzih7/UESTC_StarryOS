# AGENTS.md - Starry Mix OS Kernel

## Overview

Rust OS kernel based on Starry/ArceOS, targeting `riscv64` and `loongarch64`.

## Common Commands

```bash
# Build
make kernel
make rv_build
make la_build

# Run
make rv
make la

# Debug run
make MODE=debug LOG=debug rv

# Clean
make clean

# Run specific cases in Docker
docker run --rm --platform linux/amd64 \
  -v /Users/liubin/work/uestc/oscomp/qinghua_os_project:/code \
  -w /code \
  --privileged \
  zhouzhouyi/os-contest:20260510 \
  make rv CASES="bind05 getpeername01" LOG=debug
```

## Workflow

After any code change for a specific testcase, validate in Docker in this order:

- After modifying code, run `rv` first.
- Only after `rv` passes, continue to run `la`.

```bash
if [ -n "$(docker ps -q --filter ancestor=zhouzhouyi/os-contest:20260510)" ]; then
  docker stop $(docker ps -q --filter ancestor=zhouzhouyi/os-contest:20260510)
fi

docker run --rm --platform linux/amd64 \
  -v /Users/liubin/work/uestc/qinghua_os_project:/code \
  -w /code \
  --privileged \
  zhouzhouyi/os-contest:20260510 \
  make rv CASES="accept01"

if [ -n "$(docker ps -q --filter ancestor=zhouzhouyi/os-contest:20260510)" ]; then
  docker stop $(docker ps -q --filter ancestor=zhouzhouyi/os-contest:20260510)
fi

docker run --rm --platform linux/amd64 \
  -v /Users/liubin/work/uestc/qinghua_os_project:/code \
  -w /code \
  --privileged \
  zhouzhouyi/os-contest:20260510 \
  make la CASES="accept01"
```

Before each Docker run, check whether there are leftover running `zhouzhouyi/os-contest:20260510` containers and stop them first.

The testcase must pass on both `riscv64` and `loongarch64` before considering the change acceptable.

After any code change, always verify both architectures build:

```bash
docker run --rm --platform linux/amd64 \
  -v /Users/liubin/work/uestc/oscomp/qinghua_os_project:/code \
  -w /code \
  --privileged \
  zhouzhouyi/os-contest:20260510 \
  bash -c "make rv_build && make la_build && ls -lh kernel-*"
```

When fixing a bug or adding a feature:
- Always rebuild both `riscv64` and `loongarch64`
- Also spot-check one or more previously passing related cases
- If the change is architecture-sensitive, prefer checking both architectures
- For a single testcase, prefer running with `LOG=debug`, save the output to a temporary file, and analyze the issue from that log.

## Key Files

- `src/main.rs` - kernel entry, sets envs and runs `init.sh`
- `src/init.sh` - test entry script
- `src/syscall.rs` - syscall dispatcher
- `src/entry.rs` - user app launcher
- `core/` - memory/task/VFS core logic
- `api/` - syscall implementations

## Testing Notes

- Tests run through `src/init.sh`
- `CASES="..."` selects specific LTP cases
- `CASES=other` runs the non-LTP group in `init.sh`
- Testcase source code is located in `auto-test/testsuits-for-oskernel-pre-2025/`
- Current local testcase source path: `/Users/liubin/work/uestc/oscomp/uesec_716/auto-test/testsuits-for-oskernel-pre-2025`
- No unit tests in kernel crates; vendor tests are irrelevant

## Constraints

- All code is `#![no_std]`, `#![no_main]`
- Always cross-compile for target architecture, never host
- QEMU is required; kernel cannot run directly on host
- Test disks `sdcard-rv.img` and `sdcard-la.img` must exist
- Do not modify vendored dependencies or run `cargo update`

## Toolchain

- `nightly-2025-05-20`
- targets: `riscv64gc-unknown-none-elf`, `loongarch64-unknown-none`

## Common Issues

- Missing test disk: run `make get_img`
- Wrong architecture: set `ARCH=riscv64` or `ARCH=loongarch64`
