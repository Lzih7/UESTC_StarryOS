#!/bin/sh
set -eu

if [ "$#" -ne 2 ]; then
    echo "usage: $0 <riscv64|loongarch64> <output-image>" >&2
    exit 2
fi

arch=$1
output=$2
root=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
tests="$root/compat-tests"

case "$arch" in
    riscv64)
        source_image="$root/sdcard-rv.img"
        compiler=riscv64-linux-gnu-gcc
        ;;
    loongarch64)
        source_image="$root/sdcard-la.img"
        compiler=loongarch64-linux-gnu-gcc
        ;;
    *)
        echo "unsupported architecture: $arch" >&2
        exit 2
        ;;
esac

test -f "$source_image"
command -v "$compiler" >/dev/null
command -v debugfs >/dev/null

make -C "$tests" clean
make -C "$tests" ARCH="$arch" CC="$compiler"
cp "$source_image" "$output"
debugfs -w -R "mkdir /compat-tests" "$output" >/dev/null 2>&1 || true
for file in proc_self_exe eventfd_epoll pthread_sync fork_exec multithread_exec sched_priority getcpu clone3 run-all.sh; do
    debugfs -w -R "rm /compat-tests/$file" "$output" >/dev/null 2>&1 || true
    debugfs -w -R "write $tests/$file /compat-tests/$file" "$output" >/dev/null
done
make -C "$tests" clean
echo "created $output"
