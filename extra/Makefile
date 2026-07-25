# 在 Docker 工具链镜像内把 hello.c 编译成 RISC-V / LoongArch64 静态二进制。
#
#   make              # 同时编译 hello-rv 和 hello-la
#   make rv           # 只编译 riscv64
#   make la           # 只编译 loongarch64
#   make LIBC=musl    # 改用 musl 工具链（默认 glibc）
#   make DYN=1        # 改为动态链接（默认静态 -static，静态可不依赖 rootfs 里的 loader/libc）
#   make clean

DOCKER ?= zhouzhouyi/os-contest:20260510
LIBC   ?= glibc        # glibc | musl

# 工具链选择：glibc 工具链在 PATH 中（loongarch 需补 /opt）；musl 工具链在 /opt/*-musl-cross/bin。
ifeq ($(LIBC),musl)
  CC_RV := riscv64-linux-musl-gcc
  CC_LA := loongarch64-linux-musl-gcc
  EXTRA_PATH := /opt/riscv64-linux-musl-cross/bin:/opt/loongarch64-linux-musl-cross/bin
else
  CC_RV := riscv64-linux-gnu-gcc
  CC_LA := loongarch64-linux-gnu-gcc
  EXTRA_PATH := /opt/gcc-13.2.0-loongarch64-linux-gnu/bin
endif

CFLAGS  ?= -O2 -Wall
LDFLAGS ?= $(if $(DYN),,-static)   # 默认静态；DYN=1 时留空走动态链接

.PHONY: all rv la clean

all: rv la

rv: hello-rv
la: hello-la

hello-rv: hello.c
	docker run --rm --platform linux/amd64 \
	  -v $(CURDIR):/work -w /work --entrypoint sh \
	  -e PATH=$(EXTRA_PATH):/usr/bin:/bin \
	  $(DOCKER) -c '$(CC_RV) $(CFLAGS) $(LDFLAGS) -o $@ hello.c'
	@file $@

hello-la: hello.c
	docker run --rm --platform linux/amd64 \
	  -v $(CURDIR):/work -w /work --entrypoint sh \
	  -e PATH=$(EXTRA_PATH):/usr/bin:/bin \
	  $(DOCKER) -c '$(CC_LA) $(CFLAGS) $(LDFLAGS) -o $@ hello.c'
	@file $@

clean:
	rm -f hello-rv hello-la
