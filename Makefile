DOCKER ?= zhouzhouyi/os-contest:20260510
RV_IMG_URL = https://github.com/oscomp/testsuits-for-oskernel/releases/download/pre-20250615/sdcard-rv.img.xz
LA_IMG_URL = https://github.com/oscomp/testsuits-for-oskernel/releases/download/pre-20250615/sdcard-la.img.xz
RV_LIBGCC_S_SO = /usr/riscv64-linux-gnu/lib/libgcc_s.so.1
LA_LIBGCC_S_SO = /opt/gcc-13.2.0-loongarch64-linux-gnu/loongarch64-linux-gnu/lib64/libgcc_s.so.1


ARCH ?= riscv64
MODE ?= release
LOG ?= off
CASES ?=
BOOT_MODE ?= test
RUSTUP_TOOLCHAIN ?= nightly-2025-05-20
TEST_DISK_RV ?= ./sdcard-rv.img
TEST_DISK_LA ?= ./sdcard-la.img

export A = $(PWD)
export NO_AXSTD = y
export AX_LIB = axfeat
export BLK = y
export NET = y
export BOOT_MODE
export LTP_CASES

DIR := $(notdir $(CURDIR))

ifeq ($(ARCH), riscv64)
	TEST_DISK := $(TEST_DISK_RV)
	LIBGCC_S_SO := $(RV_LIBGCC_S_SO)
	QEMU_ARGS := BUS=mmio
else ifeq ($(ARCH), loongarch64)
	TEST_DISK := $(TEST_DISK_LA)
	LIBGCC_S_SO := $(LA_LIBGCC_S_SO)
	QEMU_ARGS :=
else
	$(error Unsupported ARCH=$(ARCH), expected riscv64 or loongarch64)
endif

# 中文注释：当显式传入 `EXTRA_DISK` 时，把它直接当作唯一启动盘，
# 不再额外挂载默认测试盘，避免多块盘下根盘选择被扰乱。
EXTRA_DISK ?=
ifeq ($(strip $(EXTRA_DISK)),)
  BOOT_DISK := $(TEST_DISK)
else
  BOOT_DISK := $(EXTRA_DISK)
endif

all: kernel
	# make all 仅产出两种架构对应的内核文件：kernel-rv 和 kernel-la。

prepare:
	@if [ -f cargo_config.toml ]; then \
		mkdir -p .cargo; \
		cp cargo_config.toml .cargo/config.toml; \
	fi
	@if [ -f bin/axconfig-gen ]; then \
		chmod +x bin/axconfig-gen; \
	fi
	@if [ -d bin ]; then \
		mkdir -p ~/.cargo/bin; \
		cp bin/* ~/.cargo/bin; \
	fi

rv:
	# 使用 riscv64 测试盘直接进入 QEMU；CASES=other 时只跑 non-LTP 测试组。
	# 当 BOOT_MODE=shell 时，启动后不跑测试，直接进入交互 shell。
	# 当传入 EXTRA_DISK=... 时，改为使用该镜像作为唯一启动盘。
	@RUSTUP_TOOLCHAIN=$(RUSTUP_TOOLCHAIN) LTP_CASES="$(CASES)" BOOT_MODE="$(BOOT_MODE)" $(MAKE) ARCH=riscv64 MODE=$(MODE) LOG=$(LOG) qemu

la:
	# 使用 loongarch64 测试盘直接进入 QEMU；CASES=other 时只跑 non-LTP 测试组。
	# 当 BOOT_MODE=shell 时，启动后不跑测试，直接进入交互 shell。
	# 当传入 EXTRA_DISK=... 时，改为使用该镜像作为唯一启动盘。
	@RUSTUP_TOOLCHAIN=$(RUSTUP_TOOLCHAIN) LTP_CASES="$(CASES)" BOOT_MODE="$(BOOT_MODE)" $(MAKE) ARCH=loongarch64 MODE=$(MODE) LOG=$(LOG) qemu

rv_build:
	# 构建 riscv64 内核，并导出内核镜像
	@RUSTUP_TOOLCHAIN=$(RUSTUP_TOOLCHAIN) LTP_CASES="$(CASES)" BOOT_MODE="$(BOOT_MODE)" $(MAKE) ARCH=riscv64 MODE=$(MODE) LOG=$(LOG) BUS=mmio build
	@cp $(DIR)_riscv64-qemu-virt.bin ./kernel-rv

la_build:
	# 构建 loongarch64 内核，并导出内核镜像
	@RUSTUP_TOOLCHAIN=$(RUSTUP_TOOLCHAIN) LTP_CASES="$(CASES)" BOOT_MODE="$(BOOT_MODE)" $(MAKE) ARCH=loongarch64 MODE=$(MODE) LOG=$(LOG) build
	@cp $(DIR)_loongarch64-qemu-virt.elf ./kernel-la

# ====== 真实开发板构建 ======

rv_vf2_build:
	# 构建 VisionFive 2 真实板卡内核 (JH7110, riscv64)
	@RUSTUP_TOOLCHAIN=$(RUSTUP_TOOLCHAIN) BOOT_MODE="shell" $(MAKE) ARCH=riscv64 PLATFORM=riscv64-starfive-vf2 BLK=y MODE=$(MODE) LOG=$(LOG) build
	@cp $(DIR)_riscv64-starfive-vf2.bin ./kernel-rv-vf2

la_2k_build:
	# 构建龙芯 2K1000LA 星云板内核 (LoongArch64)
	@RUSTUP_TOOLCHAIN=$(RUSTUP_TOOLCHAIN) BOOT_MODE="shell" $(MAKE) ARCH=loongarch64 PLATFORM=loongarch64-ls2k1000 BLK=y MODE=$(MODE) LOG=$(LOG) build
	@cp $(DIR)_loongarch64-ls2k1000.bin ./kernel-la-2k

rv_vf2: rv_vf2_build
	# 构建 VisionFive 2 内核完毕
	# 上板: SD 卡 boot 分区放入 kernel-rv-vf2, U-Boot 中执行:
	#   fatload mmc 0:1 0x40200000 code_riscv64-starfive-vf2.bin; go 0x40200000

la_2k: la_2k_build
	# 构建龙芯 2K1000LA 星云板内核完毕
	# 上板: U 盘放入 kernel-la-2k, PMON 中执行:
	#   load -r -o 0x00200000 /dev/fs/fat@usb0/code_loongarch64-ls2k1000.bin; flush -di; g -e 0x00200000

kernel:
	# 同时生成两种架构的内核文件
	@$(MAKE) rv_build MODE=$(MODE)
	@$(MAKE) la_build MODE=$(MODE)

prepare_disk:
	@if [ -f "$(BOOT_DISK)" ]; then \
		cp "$(BOOT_DISK)" arceos/disk.img; \
	else \
		echo "Missing boot disk: $(BOOT_DISK)"; \
		exit 1; \
	fi

extra_imgs:
	# 中文注释：一键生成 extra_rv.img / extra_la.img，默认输出到仓库根目录。
	@bash ./gen_extra_imgs.sh

run: prepare_disk defconfig
	# 按当前 ARCH / MODE 调用原有 ArceOS 运行流程
	@PATH="$(PWD)/bin:$$PATH" RUSTUP_TOOLCHAIN=$(RUSTUP_TOOLCHAIN) LTP_CASES="$(CASES)" BOOT_MODE="$(BOOT_MODE)" $(MAKE) -C arceos ARCH=$(ARCH) MODE=$(MODE) LOG=$(LOG) $(QEMU_ARGS) run

qemu: prepare_disk defconfig
	# 准备测试盘后，按当前 ARCH 启动 QEMU
	@PATH="$(PWD)/bin:$$PATH" RUSTUP_TOOLCHAIN=$(RUSTUP_TOOLCHAIN) LTP_CASES="$(CASES)" BOOT_MODE="$(BOOT_MODE)" $(MAKE) -C arceos ARCH=$(ARCH) MODE=$(MODE) LOG=$(LOG) $(QEMU_ARGS) run

build justrun debug disasm: prepare defconfig
	@PATH="$(PWD)/bin:$$PATH" BOOT_MODE="$(BOOT_MODE)" $(MAKE) -C arceos $@

defconfig: prepare
	@PATH="$(PWD)/bin:$$PATH" $(MAKE) -C arceos $@

clean:
	# 清理顶层生成产物，并调用原有清理流程
	@rm -f ./kernel-rv ./kernel-la
	@PATH="$(PWD)/bin:$$PATH" $(MAKE) -C arceos clean

docker:
	# 中文注释：进入容器后把 /code/bin 前置到 PATH，同时保留镜像自带的 cargo 等工具路径。
	docker run --rm -it --platform linux/amd64 -v .:/code --entrypoint bash -w /code --privileged $(DOCKER) -lc 'export PATH=/code/bin:$$PATH; exec bash'

get_img:
	@if [ ! -f sdcard-rv.img ]; then \
		echo "Downloading sdcard-rv.img.xz"; \
		curl -L "$(RV_IMG_URL)" -o sdcard-rv.img.xz; \
		xz -dk sdcard-rv.img.xz; \
	fi
	@if [ ! -f sdcard-la.img ]; then \
		echo "Downloading sdcard-la.img.xz"; \
		curl -L "$(LA_IMG_URL)" -o sdcard-la.img.xz; \
		xz -dk sdcard-la.img.xz; \
	fi
	
.PHONY: all prepare rv la rv_build la_build kernel prepare_disk extra_imgs build run justrun debug disasm defconfig qemu clean docker
