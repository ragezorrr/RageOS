#!/usr/bin/env bash
set -euo pipefail

ARCH_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
OUT_DIR="$ARCH_DIR/out"
DISK_IMG="$ARCH_DIR/.qemu-test-disk.qcow2"
OVMF_VARS_COPY="$ARCH_DIR/.qemu-ovmf-vars.fd"

BOOT_DISK_ONLY=0
FRESH_DISK=0
ISO_FILE=""

for arg in "$@"; do
    case "$arg" in
        --disk)
            BOOT_DISK_ONLY=1
            ;;
        --fresh)
            FRESH_DISK=1
            ;;
        *)
            ISO_FILE="$arg"
            ;;
    esac
done

if [[ "$FRESH_DISK" -eq 1 ]]; then
    echo "==> Resetting virtual disk and UEFI NVRAM for a clean install test..."
    rm -f "$DISK_IMG" "$OVMF_VARS_COPY"
fi

if [[ "$BOOT_DISK_ONLY" -eq 0 && -z "$ISO_FILE" ]]; then
    ISO_FILE="$(ls -t "$OUT_DIR"/*.iso 2>/dev/null | head -n 1 || true)"
fi

if ! command -v qemu-system-x86_64 >/dev/null 2>&1; then
    echo "ERROR: qemu-system-x86_64 not installed (sudo pacman -S --needed qemu-desktop edk2-ovmf)"
    exit 1
fi

if [[ "$BOOT_DISK_ONLY" -eq 0 ]]; then
    if [[ -z "$ISO_FILE" || ! -f "$ISO_FILE" ]]; then
        echo "No ISO found in $OUT_DIR. Build one with ./packaging/arch/build-iso.sh first."
        exit 1
    fi
fi

if [[ ! -f "$DISK_IMG" ]]; then
    qemu-img create -f qcow2 "$DISK_IMG" 24G
fi

OVMF_ARGS=()
for code in /usr/share/edk2/x64/OVMF_CODE.4m.fd /usr/share/edk2-ovmf/x64/OVMF_CODE.4m.fd /usr/share/ovmf/x64/OVMF_CODE.fd; do
    vars="${code/OVMF_CODE/OVMF_VARS}"
    if [[ -f "$code" && -f "$vars" ]]; then
        if [[ ! -f "$OVMF_VARS_COPY" ]]; then
            cp "$vars" "$OVMF_VARS_COPY"
        fi
        OVMF_ARGS=(
            -drive "if=pflash,format=raw,readonly=on,file=$code"
            -drive "if=pflash,format=raw,file=$OVMF_VARS_COPY"
        )
        break
    fi
done

if [[ "${#OVMF_ARGS[@]}" -eq 0 ]]; then
    for ovmf in /usr/share/edk2/x64/OVMF.4m.fd /usr/share/edk2-ovmf/x64/OVMF.4m.fd; do
        if [[ -f "$ovmf" ]]; then
            OVMF_ARGS=(-bios "$ovmf")
            break
        fi
    done
fi

STORAGE_ARGS=()
if [[ "$BOOT_DISK_ONLY" -eq 0 ]]; then
    STORAGE_ARGS=(
        -drive "id=cdrom0,if=none,media=cdrom,readonly=on,file=$ISO_FILE"
        -device "ide-cd,drive=cdrom0,bootindex=1"
        -drive "id=disk0,if=none,format=qcow2,file=$DISK_IMG"
        -device "virtio-blk-pci,drive=disk0,bootindex=2"
    )
    echo "==> Booting RageOS Live ISO in QEMU/KVM (UEFI, CD bootindex=1): $ISO_FILE"
else
    STORAGE_ARGS=(
        -drive "id=disk0,if=none,format=qcow2,file=$DISK_IMG"
        -device "virtio-blk-pci,drive=disk0,bootindex=1"
    )
    echo "==> Booting installed RageOS disk in QEMU/KVM (UEFI): $DISK_IMG"
fi

exec qemu-system-x86_64 \
    -enable-kvm \
    -m 4096 \
    -smp 4 \
    -cpu host \
    -machine q35 \
    "${OVMF_ARGS[@]}" \
    -device virtio-vga-gl \
    -display gtk,gl=on \
    -device virtio-net-pci,netdev=net0 \
    -netdev user,id=net0 \
    "${STORAGE_ARGS[@]}"
