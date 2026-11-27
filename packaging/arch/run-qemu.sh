#!/usr/bin/env bash
set -euo pipefail

ARCH_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
OUT_DIR="$ARCH_DIR/out"
ISO_FILE="${1:-$(ls -t "$OUT_DIR"/*.iso 2>/dev/null | head -n 1 || true)}"
DISK_IMG="$ARCH_DIR/.qemu-test-disk.qcow2"

if [[ -z "$ISO_FILE" || ! -f "$ISO_FILE" ]]; then
    echo "No ISO found in $OUT_DIR. Build one with ./build-iso.sh first."
    exit 1
fi

if ! command -v qemu-system-x86_64 >/dev/null 2>&1; then
    echo "ERROR: qemu-system-x86_64 not installed (sudo pacman -S --needed qemu-desktop edk2-ovmf)"
    exit 1
fi

if [[ ! -f "$DISK_IMG" ]]; then
    qemu-img create -f qcow2 "$DISK_IMG" 24G
fi

OVMF_ARGS=()
for ovmf in /usr/share/edk2/x64/OVMF.4m.fd /usr/share/edk2-ovmf/x64/OVMF_CODE.4m.fd /usr/share/ovmf/x64/OVMF_CODE.fd; do
    if [[ -f "$ovmf" ]]; then
        OVMF_ARGS=(-bios "$ovmf")
        break
    fi
done

echo "==> Booting RageOS ISO in QEMU/KVM: $ISO_FILE"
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
    -drive file="$DISK_IMG",if=virtio,format=qcow2 \
    -cdrom "$ISO_FILE" \
    -boot d
