<div align="center">

<img src="docs/logo.svg" alt="RageOS Logo" width="96" height="96" />

# RageOS

**A pure-Rust Wayland desktop environment, native application suite, and Arch Linux distribution.**

[![CI](https://github.com/ragezorrr/RageOS/actions/workflows/ci.yml/badge.svg)](https://github.com/ragezorrr/RageOS/actions/workflows/ci.yml)
[![Arch Repo](https://github.com/ragezorrr/RageOS/actions/workflows/repo.yml/badge.svg)](https://github.com/ragezorrr/RageOS/actions/workflows/repo.yml)
![Language](https://img.shields.io/badge/language-100%25%20Rust-orange?logo=rust)
![Display](https://img.shields.io/badge/display-Wayland%20%2B%20XWayland-3385FF)
![Base](https://img.shields.io/badge/base-Arch%20Linux-1793D1?logo=arch-linux&logoColor=white)
[![License: GPL-3.0](https://img.shields.io/badge/license-GPL--3.0--or--later-green)](LICENSE)

<br />

<img src="docs/screenshots/desktop.png" alt="RageOS Desktop" width="100%" />

</div>

---

## Highlights

- **Pure-Rust Wayland Compositor (`rage-compositor`)** — Built on [Smithay](https://github.com/Smithay/smithay) with DRM/KMS + libseat hardware backend, nested `--winit` development backend, full XWayland (`X11Wm`) compatibility, and custom GLSL Liquid Glass refraction & blur shaders.
- **Cohesive Desktop Shell** — Global top menu bar, floating magnifying Liquid Glass dock, Control Center, Spotlight-style global search, app launcher, interactive Notification Center, and native Polkit authentication prompt.
- **Native UI Toolkit (`rage-ui`)** — Pure-Rust Wayland client toolkit with continuous superellipse (`x³ + y³ = 1`) geometry, spring/cubic animations, pure-Rust SVG/image rasterization (`resvg`), and live Light/Dark + 7-accent D-Bus theme synchronization.
- **Complete Native App Suite** — 13 built-in applications (Settings, Files, Terminal, Text Editor, Calculator, Calendar, Clock, System Monitor, Media Player, Preview, Screenshot, Disks, and Graphical Installer) sharing one unified design system.
- **Native 9-Step System Installer (`rage-installer`)** — Clean guided Arch Linux installer featuring live language switching (English, Русский, Українська), automatic whole-disk setup, visual manual partition editor (`PartitionBar`, add/edit/delete/table dialogs), preset account avatars, full system timezone search, and Arch `pacstrap` + GRUB installation.
- **Seamless System Updates** — Background `rage-daemons` update watcher notifies you when Arch Linux or `[rageos]` packages are updated; apply everything from **Settings → General → Software Update** or `pacman -Syu`.

---

## Screenshots

<table>
  <tr>
    <td align="center" width="50%">
      <img src="docs/screenshots/settings.png" alt="RageOS Settings and Floating Dock" />
      <br /><sub><b>Settings &amp; Liquid Glass Dock</b></sub>
    </td>
    <td align="center" width="50%">
      <img src="docs/screenshots/installer-disk.png" alt="RageOS Installer Disk Selection" />
      <br /><sub><b>Graphical Installer — Disk Selection</b></sub>
    </td>
  </tr>
  <tr>
    <td align="center" width="50%">
      <img src="docs/screenshots/installer-partition.png" alt="RageOS Installer Manual Partitioning" />
      <br /><sub><b>Graphical Installer — Manual Partitioning</b></sub>
    </td>
    <td align="center" width="50%">
      <img src="docs/screenshots/installer-summary-dark.png" alt="RageOS Installer Summary Dark Mode" />
      <br /><sub><b>Graphical Installer — Summary (Dark Mode)</b></sub>
    </td>
  </tr>
</table>

---

## Architecture

RageOS is organized as a single Cargo workspace of **22 crates** with zero C/C++ source files:

### Core Platform & Shell

| Crate | Purpose |
| :--- | :--- |
| `rage-theme` | Central visual design tokens (Light/Dark palettes, 7 accent presets, corner radii, shell metrics) |
| `rage-proto` | Shared D-Bus contracts (`org.rageos.Theme`, `org.rageos.Shell`, notifications, Polkit bridge) |
| `rage-sys` | Linux system integration (PipeWire/PulseAudio, NetworkManager, BlueZ, `pacman`/`checkupdates`, sysfs, trash) |
| `rage-ui` | Native Wayland SHM client toolkit (`Canvas`, `FontCache`, SVG/image loader, widgets, animations) |
| `rage-compositor` | Smithay Wayland + XWayland compositor, Liquid Glass renderer, TopBar, Dock, Control Center, Polkit UI |
| `rage-daemons` | Session D-Bus services (theme sync, notifications, Polkit agent, background update watcher) |
| `rage-session` | Session orchestrator (`rage-session` Wayland desktop entry & service lifecycle) |
| `rage-greeter` | Lock screen and `greetd` graphical login greeter |

### Native Applications

| Crate | Application |
| :--- | :--- |
| `rage-settings` | 13-section System Settings (Appearance, Wallpaper, Dock, Menu Bar, Display, Input, Wi-Fi, Bluetooth, Sound, Software Update, etc.) |
| `rage-store` | Native App Store for official Arch (`pacman`), `[rageos]`, and AUR (`yay`) packages with search, categories, updates, and live Polkit install logs |
| `rage-files` | Split-sidebar file manager with Grid/List view, search, rename, clipboard, and Freedesktop Trash |
| `rage-terminal` | Native PTY terminal emulator with ANSI/VT escape parser and scrollback |
| `rage-editor` | Lightweight text & code editor with search and keyboard shortcuts |
| `rage-installer` | 9-step Arch Linux graphical installer with automatic and manual disk partitioning |
| `rage-disks` | Storage device inspector and partition viewer |
| `rage-monitor` | Real-time CPU, memory, and process monitor |
| `rage-calc` | Expression calculator |
| `rage-calendar` | Monthly calendar with `.ics` event storage |
| `rage-clock` | World clock, stopwatch, and countdown timer |
| `rage-preview` | Image and document previewer |
| `rage-player` | Native media player |
| `rage-screenshot` | Screen capture utility wired to compositor `org.rageos.Shell` |

---

## Installation (Arch Linux)

Add the official `[rageos]` pacman repository to `/etc/pacman.conf`:

```ini
[rageos]
SigLevel = Optional TrustAll
Server = https://github.com/ragezorrr/RageOS/releases/download/repo-$arch
```

Then refresh package databases and install the desktop meta-package:

```bash
sudo pacman -Syu rage-desktop
```

Enable the graphical display manager and reboot:

```bash
sudo systemctl enable --now greetd NetworkManager
```

---

## Building & Running from Source

### Prerequisites (Arch Linux)

```bash
sudo pacman -S --needed \
  rust base-devel pkgconf libdrm mesa libinput seatd \
  systemd-libs libxkbcommon glib2 wayland noto-fonts
```

### Build & Test

```bash
git clone https://github.com/ragezorrr/RageOS.git
cd RageOS
cargo test --workspace
cargo build --release --workspace
```

### Run Nested in a Window (`--winit`)

You can test the full RageOS compositor and apps inside your existing Wayland or X11 session without leaving your desktop:

```bash
cargo run -p rage-daemons &
cargo run -p rage-compositor -- --winit
```

### Preview the Graphical Installer Safely

To inspect every step of `rage-installer` without touching any disk:

```bash
cargo run -p rage-installer -- --preview=disk
cargo run -p rage-installer -- --preview=partition --dark
```

---

## Packaging & Bootable Live ISO

RageOS includes split Arch Linux packaging (`packaging/arch/PKGBUILD`) producing per-component packages (`rage-compositor`, `rage-session`, `rage-assets`, `rage-installer`, individual `rage-*` apps, plus `rage-apps` and `rage-desktop` meta-packages), along with an `archiso` Live ISO profile:

```bash
# 1. Build split packages and index the local [rageos] repository
./packaging/arch/build-repo.sh

# 2. Build a bootable UEFI/BIOS Live ISO (requires archiso)
sudo ./packaging/arch/build-iso.sh

# 3. Boot and test the ISO in QEMU/KVM
./packaging/arch/run-qemu.sh
```

---

## Automated Updates & Releases

Continuous delivery is powered by GitHub Actions:

- **CI ([`.github/workflows/ci.yml`](.github/workflows/ci.yml))** builds and tests the entire 22-crate workspace inside an Arch Linux container with Cargo caching on every push and pull request.
- **Arch Repository ([`.github/workflows/repo.yml`](.github/workflows/repo.yml))** runs on version tags (`v*`) or manual dispatch, detects only affected packages via `git diff` and the Cargo dependency graph (`packaging/arch/detect-changed-pkgs.py`), rebuilds them incrementally via `makepkg`, updates `rageos.db` via `repo-add -R`, and updates only changed packages in the rolling `repo-x86_64` GitHub Release.
- Every system installed via `rage-installer` is preconfigured with the online `[rageos]` repository, so pushing a new release tag automatically delivers updates to users through **Settings → General → Software Update** and `pacman -Syu`.

---

## License

RageOS source code and icon theme are licensed under the **GNU General Public License v3.0 or later** — see [LICENSE](LICENSE). Bundled photographs in `assets/wallpapers` and `assets/avatars` are distributed under the [Unsplash License](assets/wallpapers/LICENSE).
