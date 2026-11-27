#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ROOT_DIR="$(cd "$SCRIPT_DIR/../.." && pwd)"
REPO_DIR="$SCRIPT_DIR/repo/x86_64"
BUILD_WORK="$SCRIPT_DIR/.makepkg-work"

mkdir -p "$REPO_DIR" "$BUILD_WORK"
export RAGEOS_SRC="$ROOT_DIR"
export CARGO_TARGET_DIR="$ROOT_DIR/target"
export PKGDEST="$REPO_DIR"
export SRCDEST="$BUILD_WORK"
export BUILDDIR="$BUILD_WORK"

echo "==> Building RageOS Arch packages from $ROOT_DIR"
rm -f "$REPO_DIR"/rage-*.pkg.tar.zst "$REPO_DIR"/rageos-*.pkg.tar.zst "$REPO_DIR"/yay-bin-*.pkg.tar.zst "$REPO_DIR"/rageos.db* "$REPO_DIR"/rageos.files*

cd "$SCRIPT_DIR"
# --nodeps allows packaging locally even before all target runtime deps (e.g. greetd/archiso) are installed on host.
if [[ "${RAGEOS_STRICT_DEPS:-0}" == "1" ]]; then
    makepkg -f --noconfirm
else
    makepkg -f -d --noconfirm
fi

if [[ -f "$SCRIPT_DIR/yay-bin/PKGBUILD" ]]; then
    echo "==> Building yay-bin AUR helper package for [rageos]"
    (
        cd "$SCRIPT_DIR/yay-bin"
        if [[ "${RAGEOS_STRICT_DEPS:-0}" == "1" ]]; then
            makepkg -f --noconfirm
        else
            makepkg -f -d --noconfirm
        fi
    )
fi

echo "==> Indexing local [rageos] pacman repository in $REPO_DIR"
repo-add -n -R "$REPO_DIR/rageos.db.tar.zst" "$REPO_DIR"/*.pkg.tar.zst

echo "==> Done! Packages available in $REPO_DIR:"
ls -lh "$REPO_DIR"
