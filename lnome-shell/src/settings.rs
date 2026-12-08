//! The shell's part of `~/.config/lnome/settings.ini` (written by lnome Settings, C/GTK4 in
//! `lnome-settings/`; its options table is the reference for keys and defaults). Reloaded when
//! the file changes.

use std::collections::HashMap;
use std::time::Duration;

#[derive(Debug, Clone, PartialEq)]
pub struct Settings {
    pub dock_autohide: bool,
    pub dock_hide_delay: Duration,
    pub dock_running_dots: bool,
    pub topbar: bool,
    pub topbar_reserve: bool,
    pub clock: bool,
    pub clock_seconds: bool,
    pub layout: bool,
    pub volume: bool,
    pub network: bool,
    pub battery: bool,
    pub battery_percent: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self::parse("")
    }
}

pub fn path() -> std::path::PathBuf {
    lnome_monitors::config_home().join("lnome/settings.ini")
}

impl Settings {
    pub fn load() -> Self {
        Self::parse(&std::fs::read_to_string(path()).unwrap_or_default())
    }

    pub fn parse(text: &str) -> Self {
        let mut kv: HashMap<String, String> = HashMap::new();
        let mut group = String::new();
        for line in text.lines() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
                continue;
            }
            if let Some(g) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
                group = g.trim().to_owned();
            } else if let Some((k, v)) = line.split_once('=') {
                kv.insert(format!("{group}.{}", k.trim()), v.trim().to_owned());
            }
        }
        let b = |k: &str, def: bool| kv.get(k).map_or(def, |v| v == "true");
        let n = |k: &str, def: u64, max: u64| kv.get(k).and_then(|v| v.parse().ok()).filter(|v| *v <= max).unwrap_or(def);
        Self {
            dock_autohide: b("dock.autohide", true),
            dock_hide_delay: Duration::from_millis(n("dock.hide-delay", 350, 3000)),
            dock_running_dots: b("dock.running-dots", true),
            topbar: b("topbar.enabled", true),
            topbar_reserve: b("topbar.reserve-space", true),
            clock: b("topbar.clock", true),
            clock_seconds: b("topbar.clock-seconds", false),
            layout: b("topbar.layout", true),
            volume: b("topbar.volume", true),
            network: b("topbar.network", true),
            battery: b("topbar.battery", true),
            battery_percent: b("topbar.battery-percent", true),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_and_defaults() {
        let s = Settings::parse("# c\n[dock]\nautohide=false\nhide-delay=9999\n[topbar]\nclock-seconds = true\n");
        assert!(!s.dock_autohide);
        assert_eq!(s.dock_hide_delay, Duration::from_millis(350)); // out of range → default
        assert!(s.clock_seconds && s.clock && s.topbar);
        assert_eq!(Settings::default(), Settings::parse("[other]\nx=1"));
    }
}
