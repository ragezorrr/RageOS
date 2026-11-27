#!/usr/bin/env bash
# Bootstrapped on Live ISO before multi-user target if greetd / seatd services need creation.
set -euo pipefail

if ! id -u live >/dev/null 2>&1; then
    useradd -m -u 1000 -G wheel,video,input,render,audio -s /bin/bash live
    echo "live:live" | chpasswd
fi
mkdir -p /home/live
chown -R 1000:1000 /home/live

systemctl enable greetd NetworkManager seatd bluetooth 2>/dev/null || true
