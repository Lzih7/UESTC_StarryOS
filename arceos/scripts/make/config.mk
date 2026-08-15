# Config generation

# 将 MEM (如 8G / 1G) 转换为字节数的十六进制，用于 phys-memory-size
MEM_STRIPPED := $(subst G,,$(MEM))
MEM_BYTES := $(shell printf '0x%x' $$(( $(MEM_STRIPPED) * 1024 * 1024 * 1024 )))
# LA64 QEMU: 256MB lowmem + 余量 highmem，内核只管理 highmem。
# 2K1000 是离散 DDR bank，不能套用 QEMU 的减 256MB 规则；
# 在多 bank allocator 接入前只使用连续的 Bank0。
ifeq ($(PLAT_NAME),loongarch64-qemu-virt)
  LA_MEM_MB := $(shell echo $$(( $(MEM_STRIPPED) * 1024 - 256 )))
  PHYS_MEM_BYTES := $(shell printf '0x%x' $$(( $(LA_MEM_MB) * 1024 * 1024 )))
else ifeq ($(PLAT_NAME),loongarch64-ls2k1000)
  PHYS_MEM_BYTES := 0x06e00000
else
  PHYS_MEM_BYTES := $(MEM_BYTES)
endif

config_args := \
  configs/defconfig.toml $(PLAT_CONFIG) $(EXTRA_CONFIG) \
  -w 'smp=$(SMP)' \
  -w 'plat.phys-memory-size=$(PHYS_MEM_BYTES)' \
  -w 'arch="$(ARCH)"' \
  -w 'platform="$(PLAT_NAME)"' \
  -o "$(OUT_CONFIG)"

define defconfig
  $(call run_cmd,axconfig-gen,$(config_args))
endef

ifeq ($(wildcard $(OUT_CONFIG)),)
  define oldconfig
    $(call defconfig)
  endef
else
  define oldconfig
    $(if $(filter "$(PLAT_NAME)",$(shell axconfig-gen "$(OUT_CONFIG)" -r platform)),\
         $(call run_cmd,axconfig-gen,$(config_args) -c "$(OUT_CONFIG)"),\
         $(error "ARCH" or "PLATFORM" has been changed, please run "make defconfig" again))
  endef
endif

_axconfig-gen:
ifeq ($(shell axconfig-gen --version 2>/dev/null),)
	$(call run_cmd,RUSTFLAGS="" cargo,install axconfig-gen)
endif

.PHONY: _axconfig-gen
