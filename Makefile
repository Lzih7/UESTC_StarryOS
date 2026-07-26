DOCKER ?= zhouzhouyi/os-contest:20260510
RV_LIBGCC_S_SO = /usr/riscv64-linux-gnu/lib/libgcc_s.so.1
LA_LIBGCC_S_SO = /opt/gcc-13.2.0-loongarch64-linux-gnu/loongarch64-linux-gnu/lib64/libgcc_s.so.1


ARCH ?= riscv64
SMP ?= 8
MEM ?= 16G
MODE ?= release
LOG ?= warn
FEATURES ?= net,fs,page-alloc-64g,smp
LA_SMP ?= 12
LA_MEM ?= 36G
RV_SMP ?= 8
RV_MEM ?= 16G
CASES ?=
BOOT_MODE ?= shell
INIT_SH ?= 2026-init.sh
RUSTUP_TOOLCHAIN ?= nightly-2025-05-20
TEST_DISK_RV ?= ./sdcard-rv.img
TEST_DISK_LA ?= ./sdcard-la.img
# 比赛自动测试盘（含 LTP 测试用例的完整盘）下载源；本地无 .xz 时从这里下载
RV_IMG_URL ?= https://github.com/oscomp/testsuits-for-oskernel/releases/download/pre-20250615/sdcard-rv.img.xz
LA_IMG_URL ?= https://github.com/oscomp/testsuits-for-oskernel/releases/download/pre-20250615/sdcard-la.img.xz

export A = $(PWD)
export NO_AXSTD = y
export AX_LIB = axfeat
export BLK = y
export NET = y
VF2_IP ?= 192.168.2.2
VF2_GW ?= 192.168.2.1
LS2K_IP ?= 192.168.2.2
LS2K_GW ?= 192.168.2.1
export BOOT_MODE
export INIT_SH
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

DISK_IMG_ARG := $(if $(strip $(DISK_IMG)),DISK_IMG="$(DISK_IMG)",)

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
	@RUSTUP_TOOLCHAIN=$(RUSTUP_TOOLCHAIN) LTP_CASES="$(CASES)" BOOT_MODE="$(BOOT_MODE)" INIT_SH="$(INIT_SH)"  $(MAKE) ARCH=riscv64     MODE=$(MODE) LOG=$(LOG) SMP=$(RV_SMP) MEM=$(RV_MEM)  FEATURES="$(FEATURES)" $(DISK_IMG_ARG) qemu

la:
	@RUSTUP_TOOLCHAIN=$(RUSTUP_TOOLCHAIN) LTP_CASES="$(CASES)" BOOT_MODE="$(BOOT_MODE)" INIT_SH="$(INIT_SH)"  $(MAKE) ARCH=loongarch64 MODE=$(MODE) LOG=$(LOG) SMP=$(LA_SMP) MEM=$(LA_MEM)  FEATURES="$(FEATURES)" $(DISK_IMG_ARG) qemu

rv_build:
	@RUSTUP_TOOLCHAIN=$(RUSTUP_TOOLCHAIN) LTP_CASES="$(CASES)" BOOT_MODE="$(BOOT_MODE)" INIT_SH="$(INIT_SH)"  $(MAKE) ARCH=riscv64     MODE=$(MODE) LOG=$(LOG) SMP=$(RV_SMP) MEM=$(RV_MEM) BUS=mmio FEATURES="$(FEATURES)" build
	@cp $(DIR)_riscv64-qemu-virt.bin ./kernel-rv

la_build:
	@RUSTUP_TOOLCHAIN=$(RUSTUP_TOOLCHAIN) LTP_CASES="$(CASES)" BOOT_MODE="$(BOOT_MODE)" INIT_SH="$(INIT_SH)"  $(MAKE) ARCH=loongarch64 MODE=$(MODE) LOG=$(LOG) SMP=$(LA_SMP) MEM=$(LA_MEM) FEATURES="$(FEATURES)" build
	@cp $(DIR)_loongarch64-qemu-virt.elf ./kernel-la

rv_vf2_build:
	@RUSTUP_TOOLCHAIN=$(RUSTUP_TOOLCHAIN) BOOT_MODE="shell" INIT_SH="vf2_2k1000.sh" FEATURES="$(FEATURES),driver-jh7110-sd" IP=$(VF2_IP) GW=$(VF2_GW) $(MAKE) ARCH=riscv64 PLATFORM=riscv64-starfive-vf2 SMP=1 MEM=2G BLK=y MODE=$(MODE) LOG=$(LOG) build
	@cp $(DIR)_riscv64-starfive-vf2.bin ./kernel-rv-vf2
	@mkdir -p ./tftpboot && cp $(DIR)_riscv64-starfive-vf2.bin ./tftpboot/starryos.bin

la_2k_build:
	@RUSTUP_TOOLCHAIN=$(RUSTUP_TOOLCHAIN) BOOT_MODE="shell" INIT_SH="vf2_2k1000.sh" FEATURES="$(FEATURES)" IP=$(LS2K_IP) GW=$(LS2K_GW) $(MAKE) ARCH=loongarch64 PLATFORM=loongarch64-ls2k1000 BLK=y MODE=$(MODE) LOG=$(LOG) build
	@cp $(DIR)_loongarch64-ls2k1000.bin ./kernel-la-2k
	@mkdir -p ./tftpboot && cp $(DIR)_loongarch64-ls2k1000.bin ./tftpboot/kernel-la-2k.bin

rv_vf2: rv_vf2_build
la_2k: la_2k_build

kernel:
	@$(MAKE) rv_build MODE=$(MODE)
	@$(MAKE) la_build MODE=$(MODE)

prepare_disk:
	@if [ -n "$(strip $(DISK_IMG))" ]; then \
		if [ ! -f "$(DISK_IMG)" ] && [ ! -f "arceos/$(DISK_IMG)" ]; then \
			echo "Missing DISK_IMG: $(DISK_IMG)"; \
			exit 1; \
		fi; \
	else \
		src="$(TEST_DISK)"; \
		if [ ! -f "$$src" ]; then \
			echo "Missing test disk image: $$src"; \
			exit 1; \
		fi; \
		case "$$src" in \
			*.gz) echo "Decompressing $$src -> arceos/disk.img"; \
			      gzip -dc "$$src" > arceos/disk.img ;; \
			*)    echo "Copying $$src -> arceos/disk.img"; \
			      cp "$$src" arceos/disk.img ;; \
		esac; \
	fi

extra_imgs:
	@bash ./gen_extra_imgs.sh

run: prepare_disk defconfig
	@PATH="$(PWD)/bin:$$PATH" RUSTUP_TOOLCHAIN=$(RUSTUP_TOOLCHAIN) LTP_CASES="$(CASES)" BOOT_MODE="$(BOOT_MODE)" INIT_SH="$(INIT_SH)" $(DISK_IMG_ARG) $(MAKE) -C arceos ARCH=$(ARCH) MODE=$(MODE) LOG=$(LOG) SMP=$(SMP) MEM=$(MEM) FEATURES="$(FEATURES)" $(QEMU_ARGS) run

qemu: prepare_disk defconfig
	@PATH="$(PWD)/bin:$$PATH" RUSTUP_TOOLCHAIN=$(RUSTUP_TOOLCHAIN) LTP_CASES="$(CASES)" BOOT_MODE="$(BOOT_MODE)" INIT_SH="$(INIT_SH)" $(DISK_IMG_ARG) $(MAKE) -C arceos ARCH=$(ARCH) MODE=$(MODE) LOG=$(LOG) SMP=$(SMP) MEM=$(MEM) FEATURES="$(FEATURES)" $(QEMU_ARGS) run

build justrun debug disasm: prepare defconfig
	@PATH="$(PWD)/bin:$$PATH" BOOT_MODE="$(BOOT_MODE)" INIT_SH="$(INIT_SH)" $(MAKE) -C arceos $@

defconfig: prepare
	@PATH="$(PWD)/bin:$$PATH" $(MAKE) -C arceos ARCH=$(ARCH) SMP=$(SMP) MEM=$(MEM) $@

clean:
	@rm -f ./kernel-rv ./kernel-la
	@PATH="$(PWD)/bin:$$PATH" $(MAKE) -C arceos clean

docker:
	docker run --rm -it --platform linux/amd64 -v .:/code --entrypoint bash -w /code --privileged --shm-size=16g $(DOCKER) -lc 'export PATH=/code/bin:$$PATH; exec bash'

get_auto_test_img:
	@for arch in rv la; do \
		dst="sdcard-$$arch.img"; \
		xz="sdcard-$$arch.img.xz"; \
		if [ ! -f "$$dst" ]; then \
			if [ ! -f "$$xz" ]; then \
				case "$$arch" in \
					rv) url="$(RV_IMG_URL)" ;; \
					la) url="$(LA_IMG_URL)" ;; \
				esac; \
				echo "Downloading $$xz from $$url"; \
				curl -L "$$url" -o "$$xz" || { rm -f "$$xz"; echo "Download failed: $$url" >&2; exit 1; }; \
			else \
				echo "Using existing $$xz"; \
			fi; \
			echo "Decompressing $$xz -> $$dst"; \
			xz -dk "$$xz"; \
		else \
			echo "$$dst already exists, skip"; \
		fi; \
	done

.PHONY: all prepare rv la rv_build la_build kernel prepare_disk extra_imgs build run justrun debug disasm defconfig qemu clean docker get_auto_test_img
