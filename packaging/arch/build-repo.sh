#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ROOT_DIR="$(cd "$SCRIPT_DIR/../.." && pwd)"
REPO_DIR="$SCRIPT_DIR/repo/x86_64"
BUILD_WORK="$SCRIPT_DIR/.makepkg-work"
STAGE_DIR="$BUILD_WORK/stage"

INCREMENTAL=0
SELECTED=()
if [[ "${1:-}" == "--incremental" ]]; then
    INCREMENTAL=1
    shift
    SELECTED=("$@")
elif [[ "$#" -gt 0 ]]; then
    echo "Usage: $0 [--incremental <pkg1> [pkg2 ...]]" >&2
    exit 2
fi

mkdir -p "$REPO_DIR" "$BUILD_WORK"
rm -rf "$STAGE_DIR"
mkdir -p "$STAGE_DIR"

export RAGEOS_SRC="$ROOT_DIR"
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$ROOT_DIR/target}"
export PKGDEST="$STAGE_DIR"
export SRCDEST="$BUILD_WORK"
export BUILDDIR="$BUILD_WORK"

_run_makepkg() {
    if [[ "${RAGEOS_STRICT_DEPS:-0}" == "1" ]]; then
        makepkg -f --noconfirm
    else
        # --nodeps allows packaging locally even before all target runtime deps are installed on host.
        makepkg -f -d --noconfirm
    fi
}

RAGE_PKGS=()
BUILD_YAY=0
if [[ "$INCREMENTAL" -eq 1 ]]; then
    for pkg in "${SELECTED[@]}"; do
        if [[ "$pkg" == "yay-bin" ]]; then
            BUILD_YAY=1
        elif [[ -n "$pkg" ]]; then
            RAGE_PKGS+=("$pkg")
        fi
    done
    if [[ "${#RAGE_PKGS[@]}" -eq 0 && "$BUILD_YAY" -eq 0 ]]; then
        echo "==> No packages requested for incremental build; skipping."
        : > "$REPO_DIR/.built-pkgs.txt"
        exit 0
    fi
    echo "==> Incremental RageOS package build from $ROOT_DIR: ${SELECTED[*]}"
else
    echo "==> Building all RageOS Arch packages from $ROOT_DIR"
    rm -f "$REPO_DIR"/rage-*.pkg.tar.zst "$REPO_DIR"/rageos-*.pkg.tar.zst \
        "$REPO_DIR"/yay-bin-*.pkg.tar.zst "$REPO_DIR"/rageos.db* "$REPO_DIR"/rageos.files*
    BUILD_YAY=1
fi

cd "$SCRIPT_DIR"
if [[ "$INCREMENTAL" -eq 0 ]]; then
    unset RAGEOS_PKGS || true
    _run_makepkg
elif [[ "${#RAGE_PKGS[@]}" -gt 0 ]]; then
    RAGEOS_PKGS="${RAGE_PKGS[*]}" _run_makepkg
fi

if [[ "$BUILD_YAY" -eq 1 && -f "$SCRIPT_DIR/yay-bin/PKGBUILD" ]]; then
    echo "==> Building yay-bin AUR helper package for [rageos]"
    (
        cd "$SCRIPT_DIR/yay-bin"
        _run_makepkg
    )
fi

shopt -s nullglob
BUILT_FILES=("$STAGE_DIR"/*.pkg.tar.zst)
if [[ "${#BUILT_FILES[@]}" -eq 0 ]]; then
    echo "ERROR: No .pkg.tar.zst packages produced in $STAGE_DIR" >&2
    exit 1
fi

# Remove superseded versions only for packages rebuilt in this run, preserving untouched packages.
: > "$REPO_DIR/.built-pkgs.txt"
for pkg_path in "${BUILT_FILES[@]}"; do
    base="$(basename "$pkg_path")"
    pkg_name="$(sed -E 's/^(.+)-[^-]+-[^-]+-(x86_64|any)\.pkg\.tar\.zst$/\1/' <<< "$base")"
    for existing in "$REPO_DIR"/*.pkg.tar.zst; do
        ebase="$(basename "$existing")"
        if [[ "$ebase" =~ ^${pkg_name}-[^-]+-[^-]+-(x86_64|any)\.pkg\.tar\.zst$ && "$ebase" != "$base" ]]; then
            rm -f "$existing"
        fi
    done
    cp -f "$pkg_path" "$REPO_DIR/$base"
    printf '%s\n' "$base" >> "$REPO_DIR/.built-pkgs.txt"
done

echo "==> Indexing [rageos] pacman repository in $REPO_DIR"
repo-add -R "$REPO_DIR/rageos.db.tar.zst" "$STAGE_DIR"/*.pkg.tar.zst

echo "==> Done! Newly built packages (${#BUILT_FILES[@]}):"
cat "$REPO_DIR/.built-pkgs.txt"
