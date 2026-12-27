# ============================================================================
# skyhawkOS B001 — Master Build & QEMU Orchestration
# Architect : Spencer (Co-developed with Gemini 4 Helium & Gemini 4 Neon)
# ============================================================================

VERSION        := B001
KERNEL_NAME    := skyhawk-kernel
KERNEL_DIR     := kernel
BUILD_DIR      := build
ISO_ROOT       := $(BUILD_DIR)/iso_root
LIMINE_DIR     := $(BUILD_DIR)/limine
ISO_FILE       := $(BUILD_DIR)/skyhawkOS-$(VERSION).iso
WIN_STAGE_DIR  := build/win-installer
MINGW_CC       := x86_64-w64-mingw32-gcc
MINGW_CFLAGS   := -O2 -Wall -Wextra -Werror -nostdlib -fno-builtin \
                  -fno-tree-loop-distribute-patterns -fno-stack-protector \
                  -mno-stack-arg-probe \
                  -Wl,--entry=mainCRTStartup -Wl,--subsystem,console -Wl,--dynamicbase
APP_CFLAGS     := $(MINGW_CFLAGS)
INITRD_DIR     := $(BUILD_DIR)/initrd
INITRD_TAR     := $(BUILD_DIR)/initrd.tar
DISK_IMG       := $(BUILD_DIR)/skyhawk-disk.img
NVME_IMG       := $(BUILD_DIR)/skyhawk-nvme.img
USB_IMG        := $(BUILD_DIR)/skyhawk-usb.img

TARGET         := x86_64-unknown-none
PROFILE        ?= release

ifeq ($(PROFILE),release)
    CARGO_FLAGS := --release
    KERNEL_BIN  := $(KERNEL_DIR)/target/$(TARGET)/release/$(KERNEL_NAME)
else
    CARGO_FLAGS :=
    KERNEL_BIN  := $(KERNEL_DIR)/target/$(TARGET)/debug/$(KERNEL_NAME)
endif

# Freestanding C++23 compiler selection for the 10% hardware shim.
# Auto-prefers x86_64-elf-g++, then clang++ (cross-compile friendly), then host g++.
CXX_TARGET := $(shell \
    if command -v x86_64-elf-g++ >/dev/null 2>&1; then echo "x86_64-elf-g++"; \
    elif command -v clang++ >/dev/null 2>&1; then echo "clang++"; \
    else echo "g++"; fi)

ifeq ($(CXX_TARGET),clang++)
    export CXXFLAGS_x86_64_unknown_none := --target=x86_64-unknown-none-elf
endif
export CXX_x86_64_unknown_none := $(CXX_TARGET)

# Auto-detect OVMF UEFI firmware across Linux distros and macOS Homebrew
OVMF_CODE := $(firstword $(wildcard \
    /usr/share/OVMF/OVMF_CODE_4M.fd \
    /usr/share/OVMF/OVMF_CODE.fd \
    /usr/share/edk2/x64/OVMF_CODE.4m.fd \
    /usr/share/edk2/x64/OVMF_CODE.fd \
    /usr/share/edk2/ovmf/OVMF_CODE.fd \
    /usr/share/qemu/ovmf-x86_64-code.bin \
    /opt/homebrew/share/qemu/edk2-x86_64-code.fd \
    /usr/local/share/qemu/edk2-x86_64-code.fd))

QEMU           := qemu-system-x86_64
QEMU_CPU       ?= qemu64,+smep,+smap,+umip
QEMU_COMMON    := -M q35 -cpu qemu64,+smep,+smap,+umip -m 512M -vga std -serial stdio \
                  -no-reboot -no-shutdown -cdrom $(ISO_FILE) -boot d \
                  -drive id=skyhawk_disk,file=$(DISK_IMG),format=raw,if=none \
                  -device ide-hd,drive=skyhawk_disk,bus=ide.0 \
                  -drive id=skyhawk_nvme,file=$(NVME_IMG),format=raw,if=none \
                  -device nvme,drive=skyhawk_nvme,serial=SKYHAWK01 \
                  -device qemu-xhci,id=xhci \
                  -device usb-kbd,bus=xhci.0 \
                  -device usb-mouse,bus=xhci.0

.PHONY: all kernel iso limine run run-uefi run-bios usb-img run-usb clean distclean check-tools installer initrd

all: iso

check-tools:
	@command -v cargo >/dev/null 2>&1 || (echo "[ERR] cargo not found. Install Rust via rustup." && exit 1)
	@command -v xorriso >/dev/null 2>&1 || (echo "[ERR] xorriso not found. Install xorriso." && exit 1)
	@command -v $(CXX_TARGET) >/dev/null 2>&1 || (echo "[ERR] C++23 compiler not found." && exit 1)

kernel: check-tools
	@echo "[BUILD] Compiling skyhawkOS $(VERSION) kernel (90% Rust + 10% C++23 via $(CXX_TARGET))..."
	cd $(KERNEL_DIR) && cargo build --target $(TARGET) $(CARGO_FLAGS)

$(LIMINE_DIR)/limine:
	@mkdir -p $(BUILD_DIR)
	@echo "[FETCH] Cloning Limine v8.x-binary bootloader..."
	git clone https://github.com/limine-bootloader/limine.git --branch=v8.x-binary --depth=1 $(LIMINE_DIR)
	$(MAKE) -C $(LIMINE_DIR)

limine: $(LIMINE_DIR)/limine

initrd: $(INITRD_TAR)

$(INITRD_TAR): apps/hello.c apps/sysinfo.c apps/sse_test.c apps/interact.c apps/filetest.c apps/README.txt
	@echo "[APPS ] Cross-compiling Ring-3 Windows x64 .exe apps (SSE2 enabled) via $(MINGW_CC)..."
	mkdir -p $(INITRD_DIR)
	$(MINGW_CC) $(MINGW_CFLAGS) apps/hello.c    -o $(INITRD_DIR)/hello.exe    -lkernel32
	$(MINGW_CC) $(MINGW_CFLAGS) apps/sysinfo.c  -o $(INITRD_DIR)/sysinfo.exe  -lkernel32
	$(MINGW_CC) $(MINGW_CFLAGS) apps/sse_test.c -o $(INITRD_DIR)/sse_test.exe -lkernel32
	$(MINGW_CC) $(MINGW_CFLAGS) apps/interact.c -o $(INITRD_DIR)/interact.exe -lkernel32
	$(MINGW_CC) $(APP_CFLAGS) apps/filetest.c -o $(BUILD_DIR)/initrd/filetest.exe -lkernel32
	cp -v apps/README.txt $(INITRD_DIR)/README.txt
	cd $(INITRD_DIR) && tar --format=ustar -cf ../initrd.tar README.txt hello.exe sysinfo.exe sse_test.exe interact.exe filetest.exe
	@echo "[OK   ] Packed $(INITRD_TAR) successfully."

iso: kernel limine $(INITRD_TAR)
	@echo "[ISO  ] Staging hybrid UEFI + BIOS image -> $(ISO_FILE)"
	rm -rf $(ISO_ROOT)
	mkdir -p $(ISO_ROOT)/boot/limine $(ISO_ROOT)/EFI/BOOT

	cp -v $(KERNEL_BIN) $(ISO_ROOT)/boot/$(KERNEL_NAME)
	cp -v $(INITRD_TAR) $(ISO_ROOT)/boot/initrd.tar
	cp -v limine.conf $(ISO_ROOT)/boot/limine/limine.conf
	cp -v $(LIMINE_DIR)/limine-bios.sys \
	      $(LIMINE_DIR)/limine-bios-cd.bin \
	      $(LIMINE_DIR)/limine-uefi-cd.bin \
	      $(ISO_ROOT)/boot/limine/
	cp -v $(LIMINE_DIR)/BOOTX64.EFI $(ISO_ROOT)/EFI/BOOT/

	xorriso -as mkisofs -R -r -J \
	    -b boot/limine/limine-bios-cd.bin \
	    -no-emul-boot -boot-load-size 4 -boot-info-table -hfsplus \
	    -apm-block-size 2048 --efi-boot boot/limine/limine-uefi-cd.bin \
	    -efi-boot-part --efi-boot-image --protective-msdos-label \
	    $(ISO_ROOT) -o $(ISO_FILE)

	$(LIMINE_DIR)/limine bios-install $(ISO_FILE)
	@echo "[OK   ] Built $(ISO_FILE) successfully."

$(DISK_IMG):
	@mkdir -p $(BUILD_DIR)
	@echo "[DISK ] Creating 32 MiB persistent SATA disk image -> $(DISK_IMG)"
	dd if=/dev/zero of=$(DISK_IMG) bs=1M count=32 status=none

$(NVME_IMG):
	@mkdir -p $(BUILD_DIR)
	@echo "[NVME ] Creating 16 MiB persistent NVMe SSD image -> $(NVME_IMG)"
	dd if=/dev/zero of=$(NVME_IMG) bs=1M count=16 status=none

run: iso $(DISK_IMG) $(NVME_IMG)
ifneq ($(OVMF_CODE),)
	@echo "[QEMU ] Booting $(ISO_FILE) in UEFI GOP mode ($(OVMF_CODE))..."
	$(QEMU) $(QEMU_COMMON) -drive if=pflash,unit=0,format=raw,readonly=on,file=$(OVMF_CODE)
else
	@echo "[QEMU ] OVMF not found; booting $(ISO_FILE) in Legacy BIOS mode..."
	$(QEMU) $(QEMU_COMMON)
endif

run-uefi: iso $(DISK_IMG) $(NVME_IMG)
ifeq ($(OVMF_CODE),)
	$(error OVMF UEFI firmware not found. Install 'ovmf' (Debian/Ubuntu) or 'edk2-ovmf' (Arch/Fedora), or pass OVMF_CODE=/path/to/OVMF_CODE.fd)
endif
	$(QEMU) $(QEMU_COMMON) -drive if=pflash,unit=0,format=raw,readonly=on,file=$(OVMF_CODE)

run-bios: iso $(DISK_IMG) $(NVME_IMG)
	$(QEMU) $(QEMU_COMMON)

# Build an MBR-partitioned FAT32 EFI System Partition matching the installer layout.
usb-img: kernel $(LIMINE_DIR)/limine $(INITRD_TAR)
	@echo "[USB  ] Building 64 MiB MBR+ESP FAT32 UEFI USB image -> $(USB_IMG)"
	rm -f $(USB_IMG)
	dd if=/dev/zero of=$(USB_IMG) bs=1M count=64 status=none
	python3 -c 'import struct; f=open("$(USB_IMG)","r+b"); f.seek(446); f.write(struct.pack("<BBBBBBBBII", 0x80, 0x20, 0x21, 0x00, 0xEF, 0xFE, 0xFF, 0xFF, 2048, 129024)); f.seek(510); f.write(b"\x55\xAA"); f.close()'
	mformat -i $(USB_IMG)@@1M -F -c 1 -T 129024 -v SKYHAWKUSB ::
	mmd -i $(USB_IMG)@@1M ::/EFI ::/EFI/BOOT ::/boot ::/boot/limine
	mcopy -i $(USB_IMG)@@1M $(LIMINE_DIR)/BOOTX64.EFI ::/EFI/BOOT/BOOTX64.EFI
	mcopy -i $(USB_IMG)@@1M $(KERNEL_BIN) ::/boot/skyhawk-kernel
	mcopy -i $(USB_IMG)@@1M $(INITRD_TAR) ::/boot/initrd.tar
	mcopy -i $(USB_IMG)@@1M limine.conf ::/boot/limine/limine.conf
	@echo "[OK   ] Built partitioned FAT32 UEFI USB image $(USB_IMG) (exact skyhawk-setup.exe layout)."

run-usb: usb-img $(DISK_IMG) $(NVME_IMG)
	@test -n "$(OVMF_CODE)" || (echo "[ERR] OVMF UEFI firmware not found; set OVMF_CODE=/path/to/OVMF_CODE.fd" && exit 1)
	@echo "[QEMU ] Booting $(USB_IMG) from xHCI USB Mass Storage (no ISO CD-ROM)..."
	$(QEMU) -M q35 -cpu qemu64,+smep,+smap,+umip -m 512M -vga std -serial stdio \
		-no-reboot -no-shutdown \
		-drive id=skyhawk_disk,file=$(DISK_IMG),format=raw,if=none \
		-device ide-hd,drive=skyhawk_disk,bus=ide.0 \
		-drive id=skyhawk_nvme,file=$(NVME_IMG),format=raw,if=none \
		-device nvme,drive=skyhawk_nvme,serial=SKYHAWK01 \
		-device qemu-xhci,id=xhci \
		-drive id=skyhawk_usb,file=$(USB_IMG),format=raw,if=none \
		-device usb-storage,drive=skyhawk_usb,bus=xhci.0,bootindex=1 \
		-device usb-kbd,bus=xhci.0 \
		-device usb-mouse,bus=xhci.0 \
		-drive if=pflash,unit=0,format=raw,readonly=on,file=$(OVMF_CODE)

clean:
	cd $(KERNEL_DIR) && cargo clean
	rm -rf $(ISO_ROOT) $(ISO_FILE)

distclean: clean
	rm -rf $(BUILD_DIR)

installer: iso
	@echo "[BUILD] Cross-compiling skyhawk-setup.exe (Windows x86_64 GUI)..."
	cd installer-win32 && cargo build --target x86_64-pc-windows-gnu --release
	@echo "[STAGE] Packaging Windows installer + verified UEFI payload -> $(WIN_STAGE_DIR)/"
	rm -rf $(WIN_STAGE_DIR)
	mkdir -p $(WIN_STAGE_DIR)/payload/EFI/BOOT $(WIN_STAGE_DIR)/payload/boot/limine
	cp -v installer-win32/target/x86_64-pc-windows-gnu/release/skyhawk-setup.exe $(WIN_STAGE_DIR)/skyhawk-setup.exe
	cp -v build/iso_root/EFI/BOOT/BOOTX64.EFI $(WIN_STAGE_DIR)/payload/EFI/BOOT/
	cp -v build/iso_root/boot/skyhawk-kernel $(WIN_STAGE_DIR)/payload/boot/
	cp -v build/iso_root/boot/initrd.tar $(WIN_STAGE_DIR)/payload/boot/
	cp -v build/iso_root/boot/limine/limine.conf $(WIN_STAGE_DIR)/payload/boot/limine/
	@echo "[OK   ] Ready! Launch with: ./$(WIN_STAGE_DIR)/skyhawk-setup.exe"