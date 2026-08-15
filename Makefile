DOCKER ?= zhouzhouyi/os-contest:20260510

ARCH ?= riscv64
SMP ?= 8
MEM ?= 16G
MODE ?= release
LOG ?= warn
FEATURES ?= net,fs,page-alloc-64g,smp,rtc
# RUN_TYPE 预设：1=2026 初赛(SMP=1,MEM=1G)  2=2026 决赛线上(现有配置)  3=2026 决赛现场(同决赛线上，如需调整改这里)
RUN_TYPE ?= 2
ifeq ($(RUN_TYPE),1)
	RV_SMP ?= 1
	RV_MEM ?= 1G
	LA_SMP ?= 1
	LA_MEM ?= 1G
else ifeq ($(RUN_TYPE),2)
	RV_SMP ?= 8
	RV_MEM ?= 16G
	LA_SMP ?= 12
	LA_MEM ?= 36G
else ifeq ($(RUN_TYPE),3)
	RV_SMP ?= 1
	RV_MEM ?= 8G
	LA_SMP ?= 1
	LA_MEM ?= 8G
endif

CASES ?=
RUSTUP_TOOLCHAIN ?= nightly-2025-05-20

export A = $(PWD)
export NO_AXSTD = y
export AX_LIB = axfeat
export BLK = y
export NET = y
VF2_IP ?= 192.168.2.2
VF2_GW ?= 192.168.2.1
LS2K_IP ?= 192.168.100.20
LS2K_GW ?= 192.168.100.1
# 2K1000LA secondary-core startup/IPI routing is not implemented yet.
# Keep the real-board image strictly UP even when the generic feature set
# enables SMP for QEMU.
# U-Boot provides TFTP before entering the kernel. The in-kernel 2K1000 GMAC
# driver is not implemented yet, so enabling `net` would panic after probing no
# NIC. Keep only the features that have a real-board implementation.
LS2K_FEATURES ?= fs,page-alloc-64g,rtc,dyn,driver-ls2k1000-ahci
export LTP_CASES
export RUN_TYPE

DIR := $(notdir $(CURDIR))

# 启动盘按 RUN_TYPE + ARCH 直接写死（仍可用 DISK_IMG=... 覆盖）
ifeq ($(ARCH), riscv64)
	QEMU_ARGS := BUS=mmio
	ifeq ($(RUN_TYPE),1)
		DISK_IMG ?= sdcard-rv.img
	else ifeq ($(RUN_TYPE),2)
		DISK_IMG ?= sdcard-rv-pub.img
	else ifeq ($(RUN_TYPE),3)
		DISK_IMG ?= alpine-linux-riscv64-ext4fs.img
	endif
else ifeq ($(ARCH), loongarch64)
	QEMU_ARGS :=
	ifeq ($(RUN_TYPE),1)
		DISK_IMG ?= sdcard-la.img
	else ifeq ($(RUN_TYPE),2)
		DISK_IMG ?= sdcard-la-pub.img
	else ifeq ($(RUN_TYPE),3)
		DISK_IMG ?= alpine-linux-loongarch64-ext4fs.img
	endif
else
$(error Unsupported ARCH=$(ARCH), expected riscv64 or loongarch64)
endif

DISK_IMG_ARG := DISK_IMG="$(DISK_IMG)"

all: kernel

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
	@RUSTUP_TOOLCHAIN=$(RUSTUP_TOOLCHAIN) LTP_CASES="$(CASES)"  $(MAKE) ARCH=riscv64     MODE=$(MODE) LOG=$(LOG) SMP=$(RV_SMP) MEM=$(RV_MEM)  FEATURES="$(FEATURES)" qemu

la:
	@RUSTUP_TOOLCHAIN=$(RUSTUP_TOOLCHAIN) LTP_CASES="$(CASES)"  $(MAKE) ARCH=loongarch64 MODE=$(MODE) LOG=$(LOG) SMP=$(LA_SMP) MEM=$(LA_MEM)  FEATURES="$(FEATURES)" qemu

rv_build:
	@RUSTUP_TOOLCHAIN=$(RUSTUP_TOOLCHAIN) LTP_CASES="$(CASES)"  $(MAKE) ARCH=riscv64     MODE=$(MODE) LOG=$(LOG) SMP=$(RV_SMP) MEM=$(RV_MEM) FEATURES="$(FEATURES)" BUS=mmio build
	@cp $(DIR)_riscv64-qemu-virt.bin ./kernel-rv

la_build:
	@RUSTUP_TOOLCHAIN=$(RUSTUP_TOOLCHAIN) LTP_CASES="$(CASES)"  $(MAKE) ARCH=loongarch64 MODE=$(MODE) LOG=$(LOG) SMP=$(LA_SMP) MEM=$(LA_MEM) FEATURES="$(FEATURES)" build
	@cp $(DIR)_loongarch64-qemu-virt.elf ./kernel-la

rv_vf2_build:
	@RUSTUP_TOOLCHAIN=$(RUSTUP_TOOLCHAIN) RUN_TYPE=3 FEATURES="$(FEATURES),driver-jh7110-sd" IP=$(VF2_IP) GW=$(VF2_GW) $(MAKE) ARCH=riscv64 PLATFORM=riscv64-starfive-vf2 SMP=1 MEM=2G BLK=y MODE=$(MODE) LOG=$(LOG) build
	@cp $(DIR)_riscv64-starfive-vf2.bin ./kernel-rv-vf2
	@mkdir -p ./tftpboot && cp $(DIR)_riscv64-starfive-vf2.bin ./tftpboot/starryos.bin

la_2k_build:
	@PATH="$(CURDIR)/scripts/ls2k-toolchain:$$PATH" RUSTUP_TOOLCHAIN=$(RUSTUP_TOOLCHAIN) RUN_TYPE=3 FEATURES="$(LS2K_FEATURES)" IP=$(LS2K_IP) GW=$(LS2K_GW) $(MAKE) ARCH=loongarch64 PLATFORM=loongarch64-ls2k1000 SMP=1 BLK=y MODE=$(MODE) LOG=$(LOG) build
	@cp $(DIR)_loongarch64-ls2k1000.bin ./kernel-la-2k
	@mkdir -p ./tftpboot && cp $(DIR)_loongarch64-ls2k1000.bin ./tftpboot/kernel-la-2k.bin
	@python3 ./scripts/mkimage_legacy_loongarch.py ./kernel-la-2k ./tftpboot/kernel-la-2k.uImage

rv_vf2: rv_vf2_build
la_2k: la_2k_build

kernel:
	@$(MAKE) rv_build MODE=$(MODE)
	@$(MAKE) la_build MODE=$(MODE)

run: defconfig
	@PATH="$(PWD)/bin:$$PATH" RUSTUP_TOOLCHAIN=$(RUSTUP_TOOLCHAIN) LTP_CASES="$(CASES)" $(DISK_IMG_ARG) $(MAKE) -C arceos ARCH=$(ARCH) MODE=$(MODE) LOG=$(LOG) SMP=$(SMP) MEM=$(MEM) FEATURES="$(FEATURES)" $(QEMU_ARGS) run

qemu: defconfig
	@PATH="$(PWD)/bin:$$PATH" RUSTUP_TOOLCHAIN=$(RUSTUP_TOOLCHAIN) LTP_CASES="$(CASES)" $(DISK_IMG_ARG) $(MAKE) -C arceos ARCH=$(ARCH) MODE=$(MODE) LOG=$(LOG) SMP=$(SMP) MEM=$(MEM) FEATURES="$(FEATURES)" $(QEMU_ARGS) run

build justrun debug disasm: prepare defconfig
	@PATH="$(PWD)/bin:$$PATH" $(MAKE) -C arceos $@

defconfig: prepare
	@PATH="$(PWD)/bin:$$PATH" $(MAKE) -C arceos ARCH=$(ARCH) SMP=$(SMP) MEM=$(MEM) $@

clean:
	@rm -f ./kernel-rv ./kernel-la
	@PATH="$(PWD)/bin:$$PATH" $(MAKE) -C arceos clean

docker:
	docker run --rm -it --platform linux/amd64 -v .:/code --entrypoint bash -w /code --privileged --shm-size=16g $(DOCKER) -lc 'export PATH=/code/bin:$$PATH; exec bash'

.PHONY: all prepare rv la rv_build la_build kernel build run justrun debug disasm defconfig qemu clean docker
