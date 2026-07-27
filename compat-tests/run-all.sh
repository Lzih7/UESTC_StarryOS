#!/bin/sh
set -e
cd "$(dirname "$0")"
for test in proc_self_exe eventfd_epoll pthread_sync fork_exec multithread_exec sched_priority getcpu clone3; do
    echo "RUN $test"
    "./$test"
done
echo "PASS all compatibility tests"
