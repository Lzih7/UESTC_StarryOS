# Linux compatibility smoke tests

These small dynamically linked programs cover `/proc/self/exe`, eventfd with
epoll, pthread mutex/condition variables, fork/exec, and exec from a
multithreaded process.

Build inside the project Docker image:

```sh
make -C compat-tests ARCH=riscv64 CC=riscv64-linux-gnu-gcc
make -C compat-tests clean
make -C compat-tests ARCH=loongarch64 CC=loongarch64-linux-gnu-gcc
```

Copy the matching binaries plus `run-all.sh` into `/compat-tests` on the test
root filesystem, boot the kernel, and run `/compat-tests/run-all.sh`.

The helper below builds and injects them into a copy of an official test disk:

```sh
compat-tests/build-test-image.sh riscv64 compat-rv.img
make LOG=warn rv EXTRA_DISK=compat-rv.img BOOT_MODE=shell
# In the guest: /bin/sh /compat-tests/run-all.sh
```
