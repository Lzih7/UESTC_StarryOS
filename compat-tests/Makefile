ARCH ?= riscv64
ifeq ($(ARCH),riscv64)
CC ?= riscv64-linux-gnu-gcc
else ifeq ($(ARCH),loongarch64)
CC ?= loongarch64-linux-gnu-gcc
else
$(error ARCH must be riscv64 or loongarch64)
endif

CFLAGS := -O2 -Wall -Wextra
TESTS := proc_self_exe eventfd_epoll pthread_sync fork_exec multithread_exec sched_priority getcpu clone3

all: $(TESTS)

%: %.c
	$(CC) $(CFLAGS) -pthread -o $@ $<

clean:
	rm -f $(TESTS)

.PHONY: all clean
