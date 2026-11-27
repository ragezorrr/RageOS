# RageOS — Архитектура и план реализации (100% Rust / Arch Linux)

## 1. Принципы и ограничения
- **Язык:** 100% чистый Rust (`0` файлов `.c`/`.cpp`/`.h` в `crates/`), оригинальная реализация.
- **Целевая ОС:** Arch Linux (Wayland-first).
- **Дизайн-система:** минимализм, непрерывные скругления (superellipse), реальное размытие фона (Frosted Glass / Kawase Blur), единое переключение Light/Dark, акцент `#3385FF`, адаптивный TopBar, динамический Dock с магнификацией, Launchpad с папками и пагинацией, Control Center, единый Lock/Greeter `AuthView`.

## 2. Структура Cargo Workspace (20 крейтов)
```text
RageOS/
├── Cargo.toml
├── PLAN.md
├── crates/
│   ├── rage-theme/        # Токены темы (Light/Dark, цвета, радиусы, шрифты, анимации)
│   ├── rage-proto/        # Внутренний IPC и D-Bus контракты
│   ├── rage-compositor/   # Wayland-композитор + встроенный Shell (TopBar, Dock, Launchpad, ControlCenter, OSD, Toasts, Lock)
│   ├── rage-ui/           # Нативный Wayland UI-тулкит (superellipse SDF, pure-Rust resvg/image, fontdue)
│   ├── rage-sys/          # Клиенты системных сервисов (NM, BlueZ, UPower, PipeWire/wpctl, logind, MPRIS2, XDG, Trash, /proc)
│   ├── rage-session/      # Менеджер сессии и автозапуск
│   ├── rage-daemons/      # org.rageos.Theme, Notifications, StatusNotifierWatcher, Polkit-агент
│   ├── rage-greeter/      # Экран входа (greetd + rage-compositor --greeter)
│   └── apps/              # rage-settings, rage-files, rage-terminal, rage-editor, rage-preview,
│                          # rage-player, rage-calc, rage-calendar, rage-monitor, rage-screenshot,
│                          # rage-clock, rage-disks (+ rage-installer в Фазе 5)
├── assets/                # rage-icons, rage-wallpapers
└── packaging/arch/        # PKGBUILD-ы, сессия greetd/systemd и профиль archiso
```

## 3. Статус этапов реализации

### Фазы 1–3 — Визуальное ядро, Shell и флагманские приложения
- [x] `rage-theme`, `rage-proto`, `rage-ui` (superellipse SDF fast-path, pure-Rust `resvg`/`image`, 60 FPS throttle), `rage-sys`.
- [x] `rage-compositor`: winit + DRM/KMS/GBM/libinput/libseat (мульти-монитор), GLES2 Kawase Blur с кэшированием и damage-tracking.
- [x] Shell: адаптивный TopBar + scrim + раскладка `US/RU` + трей, динамический Dock с магнификацией/bounce/auto-hide, Control Center с живыми D-Bus/PipeWire/MPRIS контролами, Launchpad с папками, единый LockScreen (`unix_chkpwd`), уведомления-тосты и OSD-капсула.
- [x] Приложения: `rage-settings` (13 разделов), `rage-files` (Copy/Cut/Paste/Rename/New Folder/Trash), `rage-terminal` (VT100/xterm-256color сетка + alt-screen для `vim`/`htop`), `rage-editor` (Undo/Redo, поиск, синтаксис), `rage-calendar` (локальное `.ics` хранилище), `rage-monitor`, `rage-calc`, `rage-preview`, `rage-player`, `rage-screenshot`, `rage-clock`, `rage-disks`.

### Фаза 4 — Протоколы, системные демоны и производительность
- [x] Протоколы Wayland: `xdg-shell` (включая `PopupManager`), `xdg-decoration`, `wlr-layer-shell`, `wp-fractional-scale-v1`, `viewporter`, `xdg-activation`, `primary-selection`, `cursor-shape`, `idle-inhibit`, `ext-session-lock-v1`.
- [x] `rage-daemons`: `org.rageos.Theme`, `org.freedesktop.Notifications`, `org.kde.StatusNotifierWatcher`, Polkit-агент (`org.freedesktop.PolicyKit1.AuthenticationAgent`).
- [x] Нативный захват GPU-фреймбуфера (`org.rageos.Shell.CaptureScreen`) для `rage-screenshot`.
- [x] Плавные анимации открытия окон, привязка `Super+Left/Right/Up/Down`, `Alt+Tab`, переключение XKB `us,ru`, автоблокировка, меню питания `logind`.
- [x] Оптимизация производительности (60 FPS pacing, раздельные dirty-флаги, кэш blur, `--release`).

### Фаза 5 — Упаковка Arch Linux и Live ISO
- [x] `rage-installer` — нативный графический установщик ОС на `rage-ui`.
- [x] `PKGBUILD`-ы (`rage-desktop` мета-пакет и компоненты) + сборка локального репозитория `[rageos]` (`build-repo.sh`).
- [x] Профиль `archiso` + скрипты сборки Live ISO (`build-iso.sh`) и запуска в QEMU/KVM (`run-qemu.sh`).
