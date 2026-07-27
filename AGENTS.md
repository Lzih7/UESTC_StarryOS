# AGENTS.md - Starry Mix OS Kernel

## Overview

Rust OS kernel based on Starry/ArceOS, targeting `riscv64` and `loongarch64`.

## Common Commands

```bash
# Build (both architectures)
make kernel

# Build individually
make rv_build
make la_build

# Run in QEMU
make rv          # riscv64
make la          # loongarch64

# Run with specific cases
make rv CASES="accept01 bind05"
make la CASES="access01 clock_getres01"
make rv CASES="other"          # non-LTP group
make la CASES="cyclictest-glibc"  # individual other suite

# Preferred instrumentation run
make LOG=warn rv

# Interactive Docker shell
make docker

# Download test disks
make get_img

# Clean
make clean
```

## Workflow

After any code change for a specific testcase, validate in Docker with this preferred order:

- After modifying code, run `rv` first.
- During active debugging, do not spend time on dual-architecture build verification first.
- Prefer directly running the target testcase with `rv`; if there is any build error, fix it immediately and rerun.
- Only after `rv` evidence is sufficient or the testcase is fixed, continue to run `la` when needed.

```bash
docker stop $(docker ps -q --filter ancestor=zhouzhouyi/os-contest:20260510) 2>/dev/null; true

docker run --rm --platform linux/amd64 \
  -v "$(pwd):/code" \
  -w /code --privileged \
  zhouzhouyi/os-contest:20260510 \
  make rv CASES="accept01"

docker stop $(docker ps -q --filter ancestor=zhouzhouyi/os-contest:20260510) 2>/dev/null; true

docker run --rm --platform linux/amd64 \
  -v "$(pwd):/code" \
  -w /code --privileged \
  zhouzhouyi/os-contest:20260510 \
  make la CASES="accept01"
```

Before each Docker run, stop leftover containers first.

The testcase must pass on both `riscv64` and `loongarch64` before considering the change acceptable.

Do not default to verifying both architectures build after every small code change during debugging, because it is too time-consuming. Use focused `rv` runs first, then expand verification scope when necessary:

```bash
docker run --rm --platform linux/amd64 \
  -v "$(pwd):/code" \
  -w /code --privileged \
  zhouzhouyi/os-contest:20260510 \
  bash -c "make rv_build && make la_build && ls -lh kernel-*"
```

When fixing a bug or adding a feature:
- Do not rebuild both `riscv64` and `loongarch64` on every iteration by default
- Prefer `rv` testcase runs first, and fix build errors as soon as they appear
- Also spot-check one or more previously passing related cases
- If the change is architecture-sensitive, prefer checking both architectures
- For a single testcase, prefer running with `LOG=warn` and only add targeted `warn!` instrumentation needed for the current hypothesis
- Avoid `LOG=debug` unless the user explicitly asks for it, because the log is usually too noisy for efficient analysis

## Key Files

- `src/main.rs` - kernel entry: mounts VFS, sets envs, embeds libgcc_s.so.1, caches ELFs, runs `init.sh`
- `src/init.sh` - test entry script: LTP ~200 cases + other suites (busybox, lua, iozone, cyclictest, iperf, netperf, libc, lmbench)
- `src/syscall.rs` - syscall dispatcher (full list: fs, mm, task, signal, net, shm, time)
- `src/entry.rs` - user app launcher (load ELF, create process/thread, spawn)
- `src/mm.rs` - page fault handler with stack extension, SIGSEGV delivery
- `core/` - `starry_core`: memory, task, VFS, futex resources
- `api/` - `starry_api`: syscall implementation functions
- `config/` - `starry_config`: per-arch constants (USER_STACK_TOP, etc.)
- `auto-test/` - `run-rv.sh`, `run-la.sh`, `analyze_logs.py` for CI test automation
- `.axconfig.toml` - device MMIO regions, virtio, RTC, PCI, platform address layout
- `Makefile` - top-level build orchestration: `rv`, `la`, `rv_build`, `la_build`, `kernel`, `get_img`, `docker`

## Testing Notes

- Tests run through `src/init.sh`
- `CASES="..."` selects specific LTP cases; `CASES=other` runs all non-LTP groups
- Supported non-LTP selectors: `other`, `glibc-pthread_cancel`, `cyclictest-{glibc,musl}`, `iozone-{glibc,musl}`, `iperf-{glibc,musl}`, `lmbench-{glibc,musl}`, `netperf-{glibc,musl}`
- Testcase source code is located in `auto-test/testsuits-for-oskernel-pre-2025/`
- Testcase source path (relative to project root): `../testsuits-for-oskernel-pre-2025`
- No unit tests in kernel crates; vendor tests are irrelevant
- LTP runs under both `musl` and `glibc`; some cases skipped on musl for libc compat reasons

## Constraints

- All code is `#![no_std]`, `#![no_main]`
- Always cross-compile for target architecture, never host
- QEMU is required; kernel cannot run directly on host
- Test disks `sdcard-rv.img` and `sdcard-la.img` must exist (download via `make get_img`)
- Do not modify vendored dependencies or run `cargo update`

## Toolchain

- `nightly-2025-05-20`
- targets: `riscv64gc-unknown-none-elf`, `loongarch64-unknown-none`, `x86_64-unknown-none`, `aarch64-unknown-none`, `loongarch64-unknown-none-softfloat`

## Common Issues

- Missing test disk: run `make get_img`
- Wrong architecture: set `ARCH=riscv64` or `ARCH=loongarch64`
