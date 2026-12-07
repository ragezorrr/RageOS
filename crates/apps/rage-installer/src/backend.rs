//! Arch Linux installation script generator and privileged background runner.

use std::{
    collections::BTreeSet,
    io::{BufRead, BufReader, Write},
    path::PathBuf,
    process::{Command, Stdio},
    sync::mpsc,
};

use crate::partitioning::{
    mount_order, partition_type_code, PartitionPlan, PlannedPartition, MOUNT_BIOS_BOOT, MOUNT_SWAP,
};

pub const STAGE_PREPARE: &str = "prepare";
pub const STAGE_COPY: &str = "copy";
pub const STAGE_CONFIGURE: &str = "configure";
pub const STAGE_BOOTLOADER: &str = "bootloader";
pub const STAGE_FINISH: &str = "finish";

pub const INSTALL_LOG_PATH: &str = "/var/log/rage-installer.log";
pub const ONLINE_REPO_URL: &str =
    "https://github.com/ragezorrr/RageOS/releases/download/repo-$arch";

#[derive(Debug, Clone)]
pub struct InstallOptions {
    pub disk: String,
    pub plan: PartitionPlan,
    pub full_name: String,
    pub user_name: String,
    pub password: String,
    pub root_password: Option<String>,
    pub host_name: String,
    pub time_zone: String,
    pub locale: String,
    pub picture_path: Option<PathBuf>,
    pub uefi: bool,
}

#[derive(Debug, Clone)]
pub enum InstallEvent {
    Progress { stage: String, fraction: f32 },
    Finished(Result<(), String>),
}

fn shell_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

fn sanitize_gecos(full_name: &str) -> String {
    full_name
        .chars()
        .filter(|&c| !matches!(c, ':' | ',' | '\n' | '\r'))
        .collect()
}

fn mkfs_invocation(fs_type: &str, label: &str, device_var: &str) -> String {
    match fs_type {
        "ext4" => {
            if label.is_empty() {
                format!("mkfs.ext4 -F -q {device_var}")
            } else {
                format!("mkfs.ext4 -F -q -L {} {device_var}", shell_quote(label))
            }
        }
        "btrfs" => {
            if label.is_empty() {
                format!("mkfs.btrfs -f -q {device_var}")
            } else {
                format!("mkfs.btrfs -f -q -L {} {device_var}", shell_quote(label))
            }
        }
        "xfs" => {
            if label.is_empty() {
                format!("mkfs.xfs -f -q {device_var}")
            } else {
                format!("mkfs.xfs -f -q -L {} {device_var}", shell_quote(label))
            }
        }
        "vfat" => {
            if label.is_empty() {
                format!("mkfs.vfat -F 32 {device_var}")
            } else {
                format!("mkfs.vfat -F 32 -n {} {device_var}", shell_quote(label))
            }
        }
        "swap" => format!("mkswap {device_var}"),
        other => format!("mkfs.{other} {device_var}"),
    }
}

/// Returns tuned mount options for supported desktop filesystems.
fn mount_options_for_fs(fs_type: &str) -> Option<&'static str> {
    match fs_type {
        "btrfs" => Some("noatime,compress=zstd:3,space_cache=v2"),
        "ext4" => Some("noatime,commit=60"),
        "xfs" => Some("noatime"),
        "vfat" => Some("umask=0077"),
        _ => None,
    }
}

/// Generates a deterministic, fail-fast Arch Linux + RageOS installation script
/// supporting both whole-disk erasure and custom manual `PartitionPlan`s.
pub fn generate_install_script(opts: &InstallOptions) -> String {
    let plan = &opts.plan;
    let sector = plan.layout().sector_size.max(512);
    let mut script = String::with_capacity(4096);

    script.push_str("#!/usr/bin/env bash\n");
    script.push_str("set -euo pipefail\n");
    script.push_str(&format!("LOG_FILE={}\n", shell_quote(INSTALL_LOG_PATH)));
    script.push_str("mkdir -p \"$(dirname \"$LOG_FILE\")\"\n");
    script.push_str(": > \"$LOG_FILE\"\n");
    script.push_str("chmod 600 \"$LOG_FILE\" || true\n");
    script.push_str("exec 3>&1\n");
    script.push_str("exec >>\"$LOG_FILE\" 2>&1\n");
    script.push_str("emit_stage() { printf 'STAGE:%s:%s\\n' \"$1\" \"$2\" >&3; }\n");
    script.push_str(&format!("DISK={}\n", shell_quote(&opts.disk)));
    script.push_str(
        r#"cleanup() {
  swapoff -a 2>/dev/null || true
  umount -R /mnt 2>/dev/null || true
}
trap cleanup EXIT

emit_stage prepare 0.00

# Release any existing swap or mount on the target disk
while read -r dev _; do
  case "$dev" in
    "$DISK"|"$DISK"[0-9]*|"$DISK"p[0-9]*) swapoff "$dev" 2>/dev/null || true ;;
  esac
done < /proc/swaps

mount_points=()
while read -r dev mp _; do
  case "$dev" in
    "$DISK"|"$DISK"[0-9]*|"$DISK"p[0-9]*) mount_points+=("${mp//\\040/ }") ;;
  esac
done < /proc/self/mounts
if (( ${#mount_points[@]} > 0 )); then
  printf '%s\n' "${mount_points[@]}" | awk '{ print length, $0 }' | sort -rn | cut -d' ' -f2- | while IFS= read -r mp; do
    umount "$mp" 2>/dev/null || umount -l "$mp" 2>/dev/null || true
  done
fi
"#,
    );

    if plan.has_new_table() {
        script.push_str("wipefs --all --force \"$DISK\"\n");
        script.push_str("printf 'label: gpt\\n' | sfdisk --wipe always \"$DISK\"\n");
    }

    if !plan.deleted().is_empty() {
        let nums: Vec<String> = plan.deleted().iter().map(|n| n.to_string()).collect();
        script.push_str(&format!(
            "sfdisk --delete \"$DISK\" {}\n",
            nums.join(" ")
        ));
    }

    for p in plan.partitions() {
        if !p.is_new() {
            continue;
        }
        let start_sec = p.start / sector;
        let size_sec = p.size / sector;
        let ptype = partition_type_code(&p.mount_point);
        let gpt_name = if plan.table() == "gpt" {
            match p.mount_point.as_str() {
                "/boot/efi" => ", name=\"EFI\"",
                "/" => ", name=\"RageOS\"",
                MOUNT_BIOS_BOOT => ", name=\"BIOS\"",
                _ => "",
            }
        } else {
            ""
        };
        let sfdisk_line = format!("start={start_sec}, size={size_sec}, type={ptype}{gpt_name}");
        script.push_str(&format!(
            "printf '%s\\n' {} | sfdisk --append --wipe-partitions always \"$DISK\"\n",
            shell_quote(&sfdisk_line)
        ));
    }

    script.push_str(
        r#"udevadm settle --timeout=10 || partprobe "$DISK" || sleep 1

resolve_part_by_start() {
  local want_start="$1"
  local fallback="$2"
  local found=""
  for _ in $(seq 1 30); do
    found="$(lsblk -rn -b -o PATH,START "$DISK" | awk -v s="$want_start" '$2 != "" && ($2 * 512) == s { print $1; exit }')"
    if [[ -n "$found" && -b "$found" ]]; then
      printf '%s\n' "$found"
      return 0
    fi
    sleep 0.1
  done
  if [[ -n "$fallback" && -b "$fallback" ]]; then
    printf '%s\n' "$fallback"
    return 0
  fi
  echo "Partition starting at byte $want_start did not appear on $DISK" >&2
  return 1
}
"#,
    );

    // Collect active mount targets (excluding unused and bios-boot)
    let targets: Vec<&PlannedPartition> = plan
        .partitions()
        .iter()
        .filter(|p| !p.mount_point.is_empty() && p.mount_point != MOUNT_BIOS_BOOT)
        .collect();

    let mut extra_pkgs: BTreeSet<&str> = BTreeSet::new();
    if opts.uefi {
        extra_pkgs.insert("efibootmgr");
        extra_pkgs.insert("dosfstools");
    }

    for (idx, part) in targets.iter().enumerate() {
        match part.fs_type.as_str() {
            "btrfs" => {
                extra_pkgs.insert("btrfs-progs");
            }
            "xfs" => {
                extra_pkgs.insert("xfsprogs");
            }
            "vfat" => {
                extra_pkgs.insert("dosfstools");
            }
            _ => {}
        }
        script.push_str(&format!(
            "PART_{idx}=\"$(resolve_part_by_start {} {})\"\n",
            part.start,
            shell_quote(&part.path)
        ));
        if part.format {
            let label = match part.mount_point.as_str() {
                "/" => "RageOS",
                "/boot/efi" => "EFI",
                _ => "",
            };
            script.push_str(&format!(
                "{}\n",
                mkfs_invocation(&part.fs_type, label, &format!("\"$PART_{idx}\""))
            ));
        }
    }

    let mount_points: Vec<String> = targets.iter().map(|t| t.mount_point.clone()).collect();
    for idx in mount_order(&mount_points) {
        let part = targets[idx];
        if part.mount_point == MOUNT_SWAP {
            script.push_str(&format!("swapon \"$PART_{idx}\"\n"));
        } else {
            let (mkdir_cmd, target_arg) = if part.mount_point == "/" {
                ("mkdir -p /mnt\n".to_string(), "/mnt".to_string())
            } else {
                let dst = shell_quote(&format!("/mnt{}", part.mount_point));
                (format!("mkdir -p {dst}\n"), dst)
            };
            script.push_str(&mkdir_cmd);
            if let Some(opts) = mount_options_for_fs(&part.fs_type) {
                script.push_str(&format!("mount -o {opts} \"$PART_{idx}\" {target_arg}\n"));
            } else {
                script.push_str(&format!("mount \"$PART_{idx}\" {target_arg}\n"));
            }
        }
    }

    let extra_str: String = extra_pkgs.into_iter().collect::<Vec<_>>().join(" ");
    script.push_str("emit_stage copy 0.04\n");
    script.push_str(
        r#"if [[ ! -d /etc/pacman.d/gnupg/private-keys-v1.d ]]; then
  pacman-key --init
  pacman-key --populate archlinux
fi
if [[ ! -s /etc/pacman.d/mirrorlist ]]; then
  cat > /etc/pacman.d/mirrorlist <<'MIRROR_EOF'
Server = https://geo.mirror.pkgbuild.com/$repo/os/$arch
Server = https://fastly.mirror.pkgbuild.com/$repo/os/$arch
Server = https://berlin.mirror.pkgbuild.com/$repo/os/$arch
Server = https://mirror.rackspace.com/archlinux/$repo/os/$arch
MIRROR_EOF
fi
"#,
    );
    script.push_str(&format!(
        r#"pacstrap -K /mnt base linux-zen linux-firmware mkinitcpio archlinux-keyring ca-certificates networkmanager seatd sudo grub {extra_str} rage-desktop | while IFS= read -r line; do
  printf '%s\n' "$line"
  case "$line" in
    *"downloading"*) emit_stage copy 0.22 ;;
    *"installing"*) emit_stage copy 0.48 ;;
    *"running post-transaction hooks"*) emit_stage copy 0.64 ;;
  esac
done
emit_stage configure 0.70
"#
    ));

    script.push_str("genfstab -U /mnt >> /mnt/etc/fstab\n");
    script.push_str("if [[ ! -s /mnt/etc/pacman.d/mirrorlist && -s /etc/pacman.d/mirrorlist ]]; then cp -f /etc/pacman.d/mirrorlist /mnt/etc/pacman.d/mirrorlist; fi\n");
    script.push_str("arch-chroot /mnt pacman-key --init || true\n");
    script.push_str("arch-chroot /mnt pacman-key --populate archlinux || true\n");
    script.push_str(&format!(
        r#"if ! grep -q '^\[rageos\]' /mnt/etc/pacman.conf; then
  if [[ -f /mnt/usr/share/pacman/keyrings/rageos.gpg ]]; then
    printf '\n[rageos]\nSigLevel = Required DatabaseOptional\nServer = %s\n' {url} >> /mnt/etc/pacman.conf
  else
    printf '\n[rageos]\nSigLevel = Optional TrustAll\nServer = %s\n' {url} >> /mnt/etc/pacman.conf
  fi
fi
"#,
        url = shell_quote(ONLINE_REPO_URL)
    ));

    let gecos = sanitize_gecos(opts.full_name.trim());
    let locale = if opts.locale.is_empty() {
        "en_US.UTF-8"
    } else {
        &opts.locale
    };

    script.push_str(&format!(
        "arch-chroot /mnt ln -sf {} /etc/localtime\n",
        shell_quote(&format!("/usr/share/zoneinfo/{}", opts.time_zone))
    ));
    script.push_str("arch-chroot /mnt hwclock --systohc || true\n");
    script.push_str(&format!(
        "printf '%s UTF-8\\n' {} >> /mnt/etc/locale.gen\n",
        shell_quote(locale)
    ));
    script.push_str("arch-chroot /mnt locale-gen\n");
    script.push_str(&format!(
        "printf 'LANG=%s\\n' {} > /mnt/etc/locale.conf\n",
        shell_quote(locale)
    ));
    script.push_str("printf 'KEYMAP=us\\n' > /mnt/etc/vconsole.conf\n");
    script.push_str(&format!(
        "printf '%s\\n' {} > /mnt/etc/hostname\n",
        shell_quote(&opts.host_name)
    ));
    script.push_str(&format!(
        "printf '127.0.0.1\\tlocalhost\\n127.0.1.1\\t%s\\n\\n::1\\t\\tlocalhost ip6-localhost ip6-loopback\\n' {} > /mnt/etc/hosts\n",
        shell_quote(&opts.host_name)
    ));
    script.push_str(
        r#"USER_GROUPS="wheel"
for grp in video input render audio seat; do
  if grep -q "^${grp}:" /mnt/etc/group; then
    USER_GROUPS="${USER_GROUPS},${grp}"
  fi
done
"#,
    );
    script.push_str(&format!(
        "arch-chroot /mnt useradd -m -G \"$USER_GROUPS\" -c {} {}\n",
        shell_quote(&gecos),
        shell_quote(&opts.user_name)
    ));
    script.push_str(&format!(
        "printf '%s:%s\\n' {} {} | arch-chroot /mnt chpasswd\n",
        shell_quote(&opts.user_name),
        shell_quote(&opts.password)
    ));
    if let Some(root_pw) = &opts.root_password {
        script.push_str(&format!(
            "printf 'root:%s\\n' {} | arch-chroot /mnt chpasswd\n",
            shell_quote(root_pw)
        ));
    } else {
        // Lock direct root password login by default; wheel users administer via sudo.
        script.push_str("arch-chroot /mnt passwd -l root || true\n");
    }
    script.push_str("printf '%%wheel ALL=(ALL:ALL) ALL\\n' > /mnt/etc/sudoers.d/10-wheel\n");
    script.push_str("chmod 440 /mnt/etc/sudoers.d/10-wheel\n");

    if let Some(pic) = &opts.picture_path {
        if let Some(fname) = pic.file_name().and_then(|s| s.to_str()) {
            let user_q = shell_quote(&opts.user_name);
            let src_q = shell_quote(&pic.to_string_lossy());
            let installed_q = shell_quote(&format!("/usr/share/rageos/avatars/{fname}"));
            script.push_str(&format!(
                r#"AVATAR_SRC={src_q}
if [[ ! -f "$AVATAR_SRC" && -f "/mnt"{installed_q} ]]; then AVATAR_SRC="/mnt"{installed_q}; fi
if [[ -f "$AVATAR_SRC" ]]; then
  mkdir -p /mnt/var/lib/AccountsService/icons /mnt/var/lib/AccountsService/users
  chmod 700 /mnt/var/lib/AccountsService/users
  cp -f "$AVATAR_SRC" "/mnt/var/lib/AccountsService/icons/"{user_q}
  chmod 644 "/mnt/var/lib/AccountsService/icons/"{user_q}
  printf '[User]\nIcon=/var/lib/AccountsService/icons/%s\nSystemAccount=false\n' {user_q} > "/mnt/var/lib/AccountsService/users/"{user_q}
  chmod 600 "/mnt/var/lib/AccountsService/users/"{user_q}
  cp -f "$AVATAR_SRC" "/mnt/home/"{user_q}"/.face" || true
fi
"#
            ));
        }
    }

    script.push_str("arch-chroot /mnt systemctl enable greetd seatd NetworkManager bluetooth systemd-timesyncd\n");
    script.push_str("arch-chroot /mnt systemctl mask getty@tty1.service\n");
    for unit in [
        "scx_loader.service",
        "systemd-oomd.service",
        "fstrim.timer",
        "paccache.timer",
    ] {
        script.push_str(&format!(
            "if [[ -e /mnt/usr/lib/systemd/system/{unit} ]]; then arch-chroot /mnt systemctl enable {unit} || true; fi\n"
        ));
    }
    script.push_str(
        r#"mkdir -p /mnt/etc/plymouth /mnt/etc/mkinitcpio.conf.d
printf '[Daemon]\nTheme=rageos\nShowDelay=0\nDeviceTimeout=5\nUseSimpledrmNoLuks=true\n' > /mnt/etc/plymouth/plymouthd.conf
printf 'HOOKS=(base systemd autodetect microcode modconf kms keyboard sd-vconsole plymouth block filesystems fsck)\n' > /mnt/etc/mkinitcpio.conf.d/rageos-plymouth.conf
"#,
    );
    script.push_str("arch-chroot /mnt mkinitcpio -P\n");
    script.push_str("emit_stage bootloader 0.82\n");

    if opts.uefi {
        script.push_str(
            "arch-chroot /mnt grub-install --target=x86_64-efi --efi-directory=/boot/efi --bootloader-id=RageOS --recheck\n",
        );
    } else {
        script.push_str("arch-chroot /mnt grub-install --target=i386-pc --recheck \"$DISK\"\n");
    }
    script.push_str(
        r#"if [[ -f /mnt/etc/default/grub ]]; then
  sed -i 's|^GRUB_CMDLINE_LINUX_DEFAULT=.*|GRUB_CMDLINE_LINUX_DEFAULT="quiet splash loglevel=3 rd.udev.log_level=3 udev.log_level=3 rd.systemd.show_status=false systemd.show_status=false nowatchdog nmi_watchdog=0 preempt=full split_lock_detect=off vt.global_cursor_default=0"|' /mnt/etc/default/grub
  sed -i 's|^#*GRUB_TIMEOUT=.*|GRUB_TIMEOUT=1|' /mnt/etc/default/grub
  if grep -q '^#*GRUB_TIMEOUT_STYLE=' /mnt/etc/default/grub; then
    sed -i 's|^#*GRUB_TIMEOUT_STYLE=.*|GRUB_TIMEOUT_STYLE=hidden|' /mnt/etc/default/grub
  else
    echo 'GRUB_TIMEOUT_STYLE=hidden' >> /mnt/etc/default/grub
  fi
  if grep -q '^#*GRUB_GFXPAYLOAD_LINUX=' /mnt/etc/default/grub; then
    sed -i 's|^#*GRUB_GFXPAYLOAD_LINUX=.*|GRUB_GFXPAYLOAD_LINUX=keep|' /mnt/etc/default/grub
  else
    echo 'GRUB_GFXPAYLOAD_LINUX=keep' >> /mnt/etc/default/grub
  fi
fi
"#,
    );
    script.push_str("arch-chroot /mnt grub-mkconfig -o /boot/grub/grub.cfg\n");
    script.push_str("emit_stage finish 0.92\n");
    script.push_str("mkdir -p /mnt/var/log/installer && cp -f \"$LOG_FILE\" /mnt/var/log/installer/rage-installer.log && chmod 600 /mnt/var/log/installer/rage-installer.log || true\n");
    script.push_str("sync\n");
    script.push_str("emit_stage finish 1.00\n");
    script
}

/// Launches the installation script via `pkexec bash -s` (or directly if already root)
/// and streams [`InstallEvent`]s back to the UI thread.
pub fn spawn_install(opts: InstallOptions) -> mpsc::Receiver<InstallEvent> {
    let script = generate_install_script(&opts);
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let is_root = unsafe { libc::geteuid() } == 0;
        let mut cmd = if is_root {
            let mut c = Command::new("bash");
            c.arg("-s");
            c
        } else {
            let mut c = Command::new("pkexec");
            c.args(["bash", "-s"]);
            c
        };
        cmd.stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());

        let Ok(mut child) = cmd.spawn() else {
            let _ = tx.send(InstallEvent::Finished(Err(
                "Failed to start installation runner (pkexec/bash).".into(),
            )));
            return;
        };
        if let Some(mut stdin) = child.stdin.take() {
            let _ = stdin.write_all(script.as_bytes());
        }
        if let Some(stdout) = child.stdout.take() {
            let reader = BufReader::new(stdout);
            for line in reader.lines().map_while(Result::ok) {
                if let Some(rest) = line.strip_prefix("STAGE:") {
                    if let Some((stage, frac_s)) = rest.split_once(':') {
                        let fraction = frac_s.parse::<f32>().unwrap_or(0.5).clamp(0.0, 1.0);
                        let _ = tx.send(InstallEvent::Progress {
                            stage: stage.to_string(),
                            fraction,
                        });
                    }
                }
            }
        }
        match child.wait_with_output() {
            Ok(out) if out.status.success() => {
                let _ = tx.send(InstallEvent::Finished(Ok(())));
            }
            Ok(out) => {
                let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
                let tail = read_log_tail(4);
                let msg = if !tail.is_empty() {
                    tail
                } else if !stderr.is_empty() {
                    stderr
                } else {
                    format!(
                        "Installation exited with status {}.",
                        out.status.code().unwrap_or(-1)
                    )
                };
                let _ = tx.send(InstallEvent::Finished(Err(msg)));
            }
            Err(err) => {
                let _ = tx.send(InstallEvent::Finished(Err(err.to_string())));
            }
        }
    });
    rx
}

fn read_log_tail(max_lines: usize) -> String {
    let Ok(raw) = std::fs::read_to_string(INSTALL_LOG_PATH) else {
        return String::new();
    };
    let lines: Vec<&str> = raw.lines().filter(|l| !l.trim().is_empty()).collect();
    let start = lines.len().saturating_sub(max_lines);
    lines[start..].join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::partitioning::{DiskLayout, ExistingPartition, MIB};

    #[test]
    fn generates_auto_and_manual_install_scripts() {
        let layout = DiskLayout {
            disk: "/dev/nvme0n1".into(),
            size: 128_000_000_000,
            sector_size: 512,
            table: "gpt".into(),
            partitions: vec![ExistingPartition {
                number: 1,
                path: "/dev/nvme0n1p1".into(),
                start: MIB,
                size: 512 * MIB,
                part_type: "c12a7328-f81f-11d2-ba4b-00a0c93ec93b".into(),
                fs_type: "vfat".into(),
                label: "EFI".into(),
            }],
        };
        let plan = PartitionPlan::erase_disk(layout, true);
        let opts = InstallOptions {
            disk: "/dev/nvme0n1".into(),
            plan,
            full_name: "Alex User".into(),
            user_name: "alex".into(),
            password: "secret".into(),
            root_password: None,
            host_name: "alex-pc".into(),
            time_zone: "Europe/Kyiv".into(),
            locale: "ru_RU.UTF-8".into(),
            picture_path: Some(PathBuf::from("/usr/share/rageos/avatars/mountain-peak.jpg")),
            uefi: true,
        };
        let script = generate_install_script(&opts);
        assert!(script.contains("sfdisk --wipe always \"$DISK\""));
        assert!(script.contains("mkfs.vfat -F 32 -n 'EFI'"));
        assert!(script.contains("mkfs.ext4 -F -q -L 'RageOS'"));
        assert!(script.contains("mount -o noatime,commit=60 \"$PART_"));
        assert!(script.contains("mount -o umask=0077 \"$PART_"));
        assert!(script.contains("pacstrap -K /mnt base linux-zen "));
        assert!(script.contains("archlinux-keyring"));
        assert!(script.contains("arch-chroot /mnt pacman-key --populate archlinux"));
        assert!(script.contains("arch-chroot /mnt passwd -l root"));
        assert!(script.contains(ONLINE_REPO_URL));
        assert!(script.contains("--efi-directory=/boot/efi --bootloader-id=RageOS"));
        assert!(script.contains("useradd -m -G \"$USER_GROUPS\" -c 'Alex User' 'alex'"));
        assert!(script.contains("systemctl enable greetd seatd NetworkManager bluetooth systemd-timesyncd"));
        assert!(script.contains("systemctl mask getty@tty1.service"));
        assert!(script.contains("systemctl enable scx_loader.service"));
        assert!(script.contains("systemctl enable systemd-oomd.service"));
        assert!(script.contains("systemctl enable fstrim.timer"));
        assert!(script.contains("systemctl enable paccache.timer"));
        assert!(script.contains("Theme=rageos"));
        assert!(script.contains("UseSimpledrmNoLuks=true"));
        assert!(script.contains("sd-vconsole plymouth block filesystems fsck"));
        assert!(script.contains("quiet splash loglevel=3 rd.udev.log_level=3 udev.log_level=3 rd.systemd.show_status=false systemd.show_status=false nowatchdog nmi_watchdog=0 preempt=full split_lock_detect=off vt.global_cursor_default=0"));
        assert!(script.contains("GRUB_TIMEOUT_STYLE=hidden"));
        assert!(script.contains("GRUB_GFXPAYLOAD_LINUX=keep"));
        assert!(script.contains("emit_stage finish 1.00"));
    }

    #[test]
    fn selects_expected_fs_mount_options() {
        assert_eq!(
            mount_options_for_fs("btrfs"),
            Some("noatime,compress=zstd:3,space_cache=v2")
        );
        assert_eq!(mount_options_for_fs("ext4"), Some("noatime,commit=60"));
        assert_eq!(mount_options_for_fs("xfs"), Some("noatime"));
        assert_eq!(mount_options_for_fs("vfat"), Some("umask=0077"));
        assert_eq!(mount_options_for_fs("unknown"), None);
    }
}
