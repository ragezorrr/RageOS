//! PipeWire / WirePlumber (`wpctl`) and PulseAudio (`pactl`) volume & mute control in pure Rust.

use std::process::Command;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AudioStatus {
    pub volume: f32,
    pub muted: bool,
}

/// Parses `wpctl get-volume @DEFAULT_AUDIO_SINK@` output (e.g. `"Volume: 0.65 [MUTED]"`).
pub fn parse_wpctl_volume(output: &str) -> Option<AudioStatus> {
    let line = output.lines().find(|l| l.contains("Volume:"))?;
    let rest = line.split("Volume:").nth(1)?.trim();
    let muted = rest.contains("[MUTED]");
    let num_str = rest.split_whitespace().next()?;
    let vol = num_str.parse::<f32>().ok()?.clamp(0.0, 1.5);
    Some(AudioStatus { volume: vol, muted })
}

/// Parses `pactl get-sink-volume @DEFAULT_SINK@` percentage (e.g. `"/  65% /"`).
pub fn parse_pactl_volume(output: &str) -> Option<f32> {
    for tok in output.split_whitespace() {
        if let Some(pct) = tok.strip_suffix('%') {
            if let Ok(v) = pct.parse::<f32>() {
                return Some((v / 100.0).clamp(0.0, 1.5));
            }
        }
    }
    None
}

fn wpctl_get(target: &str) -> Option<AudioStatus> {
    let out = Command::new("wpctl")
        .args(["get-volume", target])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    parse_wpctl_volume(&String::from_utf8_lossy(&out.stdout))
}

fn wpctl_set_volume(target: &str, ratio: f32) -> bool {
    let pct = format!("{:.2}", ratio.clamp(0.0, 1.0));
    Command::new("wpctl")
        .args(["set-volume", target, &pct])
        .status()
        .is_ok_and(|s| s.success())
}

fn wpctl_set_mute(target: &str, muted: bool) -> bool {
    let flag = if muted { "1" } else { "0" };
    Command::new("wpctl")
        .args(["set-mute", target, flag])
        .status()
        .is_ok_and(|s| s.success())
}

pub fn get_sink_volume() -> Option<AudioStatus> {
    if let Some(st) = wpctl_get("@DEFAULT_AUDIO_SINK@") {
        return Some(st);
    }
    let out = Command::new("pactl")
        .args(["get-sink-volume", "@DEFAULT_SINK@"])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let vol = parse_pactl_volume(&String::from_utf8_lossy(&out.stdout))?;
    let mute_out = Command::new("pactl")
        .args(["get-sink-mute", "@DEFAULT_SINK@"])
        .output()
        .ok();
    let muted = mute_out
        .map(|o| String::from_utf8_lossy(&o.stdout).contains("yes"))
        .unwrap_or(false);
    Some(AudioStatus { volume: vol, muted })
}

pub fn set_sink_volume(ratio: f32) -> bool {
    if wpctl_set_volume("@DEFAULT_AUDIO_SINK@", ratio) {
        return true;
    }
    let pct = format!("{}%", (ratio.clamp(0.0, 1.0) * 100.0).round() as u32);
    Command::new("pactl")
        .args(["set-sink-volume", "@DEFAULT_SINK@", &pct])
        .status()
        .is_ok_and(|s| s.success())
}

pub fn set_sink_mute(muted: bool) -> bool {
    if wpctl_set_mute("@DEFAULT_AUDIO_SINK@", muted) {
        return true;
    }
    let flag = if muted { "1" } else { "0" };
    Command::new("pactl")
        .args(["set-sink-mute", "@DEFAULT_SINK@", flag])
        .status()
        .is_ok_and(|s| s.success())
}

pub fn get_source_volume() -> Option<AudioStatus> {
    wpctl_get("@DEFAULT_AUDIO_SOURCE@")
}

pub fn set_source_volume(ratio: f32) -> bool {
    if wpctl_set_volume("@DEFAULT_AUDIO_SOURCE@", ratio) {
        return true;
    }
    let pct = format!("{}%", (ratio.clamp(0.0, 1.0) * 100.0).round() as u32);
    Command::new("pactl")
        .args(["set-source-volume", "@DEFAULT_SOURCE@", &pct])
        .status()
        .is_ok_and(|s| s.success())
}

pub fn set_source_mute(muted: bool) -> bool {
    if wpctl_set_mute("@DEFAULT_AUDIO_SOURCE@", muted) {
        return true;
    }
    let flag = if muted { "1" } else { "0" };
    Command::new("pactl")
        .args(["set-source-mute", "@DEFAULT_SOURCE@", flag])
        .status()
        .is_ok_and(|s| s.success())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_wpctl_and_pactl_outputs() {
        let a = parse_wpctl_volume("Volume: 0.65\n").unwrap();
        assert!((a.volume - 0.65).abs() < 0.001);
        assert!(!a.muted);

        let b = parse_wpctl_volume("Volume: 0.42 [MUTED]\n").unwrap();
        assert!((b.volume - 0.42).abs() < 0.001);
        assert!(b.muted);

        let p = parse_pactl_volume("Volume: front-left: 42598 /  65% / -11.22 dB").unwrap();
        assert!((p - 0.65).abs() < 0.001);
    }
}
