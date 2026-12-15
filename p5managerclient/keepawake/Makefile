# Prefer the vendored in-tree SDK at p5managerclient/sdk so `make` works
# straight from a fresh clone (after the user has run the SDK bootstrapper
# once). Falls back to $PS5_PAYLOAD_SDK if the user keeps an external SDK.
ifndef PS5_PAYLOAD_SDK
    LOCAL_SDK := $(abspath $(dir $(lastword $(MAKEFILE_LIST)))../sdk)
    ifneq ($(wildcard $(LOCAL_SDK)/toolchain/prospero.mk),)
        PS5_PAYLOAD_SDK := $(LOCAL_SDK)
    endif
endif

ifdef PS5_PAYLOAD_SDK
    include $(PS5_PAYLOAD_SDK)/toolchain/prospero.mk
else
    $(error PS5_PAYLOAD_SDK is undefined and no in-tree SDK found at p5managerclient/sdk)
endif

ELF := keepawake.elf

# sceSystemServicePowerTick comes from the SDK's own stub. It is NOT resolved
# at runtime the way pkg-install resolves its module: on FW 13.60
# sceKernelLoadStartModule("libSceSystemService.sprx") never returns and takes
# the payload with it, before it has opened its port.
CFLAGS := -O2 -Wl,-s -lSceSystemService

all: $(ELF)

$(ELF): main.c
	$(CC) $(CFLAGS) -o $@ $^

clean:
	rm -f $(ELF)

# Quick smoke-send to a PS5 on the LAN once the file is built.
# Override PS5 with the right IP first: `make send PS5=10.0.0.50`.
PS5 ?= 192.168.137.2
send: $(ELF)
	socat -t 99999999 - TCP:$(PS5):9021 < $(ELF)
