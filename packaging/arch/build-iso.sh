#!/usr/bin/env bash
set -euo pipefail

ARCH_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
PROFILE_SRC="$ARCH_DIR/archiso"
WORK_DIR="$ARCH_DIR/.iso-work"
STAGED_PROFILE="$WORK_DIR/profile"
OUT_DIR="$ARCH_DIR/out"

echo "==> Step 1: Building local [rageos] packages & repo..."
"$ARCH_DIR/build-repo.sh"

if ! command -v mkarchiso >/dev/null 2>&1; then
    echo "ERROR: 'mkarchiso' not found on this host."
    echo "Install archiso first:  sudo pacman -S --needed archiso"
    exit 1
fi

rm -rf "$STAGED_PROFILE"
mkdir -p "$STAGED_PROFILE" "$OUT_DIR"
cp -a "$PROFILE_SRC/." "$STAGED_PROFILE/"
chmod +x "$STAGED_PROFILE/airootfs/root/customize_airootfs.sh"

# Inject local [rageos] repo both for build-time mkarchiso and inside Live ISO (/opt/rageos-repo)
mkdir -p "$STAGED_PROFILE/airootfs/opt/rageos-repo"
cp -a "$ARCH_DIR/repo/x86_64" "$STAGED_PROFILE/airootfs/opt/rageos-repo/"
sed -i "s|file:///opt/rageos-repo/\$arch|file://$ARCH_DIR/repo/\$arch|g" "$STAGED_PROFILE/pacman.conf"

echo "==> Step 2: Running mkarchiso..."
sudo mkarchiso -v -w "$WORK_DIR/mkarchiso-work" -o "$OUT_DIR" "$STAGED_PROFILE"

echo "==> Live ISO built cleanly in $OUT_DIR:"
ls -lh "$OUT_DIR"/*.iso
