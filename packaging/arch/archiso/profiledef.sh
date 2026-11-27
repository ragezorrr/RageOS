#!/usr/bin/env bash
# shellcheck disable=SC2034

iso_name="rageos"
iso_label="RAGEOS_$(date --date="@${SOURCE_DATE_EPOCH:-$(date +%s)}" +%Y%m)"
iso_publisher="RageOS <https://github.com/ragezorrr/RageOS>"
iso_application="RageOS Live & Install Media"
iso_version="0.1.1"
install_dir="arch"
buildmodes=('iso')
bootmodes=(
    'bios.syslinux'
    'uefi.systemd-boot'
)
arch="x86_64"
pacman_conf="pacman.conf"
airootfs_image_type="squashfs"
airootfs_image_tool_options=('-comp' 'zstd' '-Xcompression-level' '12' '-b' '1M')
bootstrap_tarball_compression=('zstd' '-c' '-T0' '--auto-threads=logical' '--long' '-15')
file_permissions=(
    ["/etc/sudoers.d/live"]="0:0:440"
    ["/root"]="0:0:750"
)
