//! Quick settings and the power menu: the panel that opens from the status pill (top right),
//! like GNOME's system menu. Drawn into an xdg_popup with a grab, so a click anywhere else
//! closes it.
//!
//! Volume and brightness sliders; tiles for Wi-Fi, Bluetooth, Airplane mode, Dark style, Power
//! profile and Do Not Disturb; battery; buttons for lnome Settings, Lock and Power (Suspend,
//! Restart, Power Off, Log Out — the last three ask for a second click).
//!
//! State comes from the usual tools (nmcli, bluetoothctl, brightnessctl, powerprofilesctl,
//! makoctl, gsettings), read on a worker thread when the panel opens and after each change.

use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use smithay_client_toolkit::shell::xdg::popup::Popup;
use tiny_skia::{Color, FillRule, Pixmap, PixmapPaint, Rect, Transform};

use crate::dock::{paint, rounded_rect};
use crate::icons::IconCache;
use crate::sources::{Battery, Charge};
use crate::text::{self, Line};

pub const WIDTH: u32 = 372;
const PAD: f32 = 16.;
const SLIDER_H: f32 = 40.;
const TILE_H: f32 = 58.;
const TILE_GAP: f32 = 10.;
const TILE_ROWS: usize = 3;
const BUTTON: f32 = 38.;
const ACCENT: [u8; 4] = [53, 132, 228, 255];

#[derive(Debug, Clone, Default, PartialEq)]
pub struct QState {
    pub brightness: Option<u32>,
    pub wifi: Option<bool>,
    pub bluetooth: Option<bool>,
    pub dark: bool,
    /// Current profile and the ones available.
    pub profile: Option<(String, Vec<String>)>,
    pub dnd: Option<bool>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Slider {
    Volume,
    Brightness,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Tile {
    Wifi,
    Bluetooth,
    Airplane,
    Dark,
    Profile,
    Dnd,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum PowerAct {
    Suspend,
    Restart,
    PowerOff,
    LogOut,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Hit {
    Slider(Slider),
    Tile(Tile),
    Settings,
    Lock,
    Power,
    PowerItem(PowerAct),
}

/// What the shell should do after an input event.
pub enum Effect {
    None,
    Redraw,
    /// Run a shell command, then re-read the state.
    Run(String),
    /// Run a command and close (power actions, Settings, Lock).
    RunAndClose(String),
}

pub struct Quick {
    pub popup: Popup,
    pub configured: bool,
    pub state: QState,
    /// Volume (percent, muted), from the status widget's watcher.
    pub volume: Option<(u32, bool)>,
    pub wifi_name: Option<String>,
    pub battery: Option<Battery>,
    hits: Vec<(Rect, Hit)>,
    hover: Option<Hit>,
    drag: Option<(Slider, Rect)>,
    power_open: bool,
    confirm: Option<(PowerAct, Instant)>,
    last_set: Instant,
    icons: IconCache,
}

pub fn height() -> u32 {
    let tiles = TILE_ROWS as f32 * TILE_H + (TILE_ROWS - 1) as f32 * TILE_GAP;
    (PAD + 2. * SLIDER_H + 12. + tiles + 16. + BUTTON + PAD).ceil() as u32
}

impl Quick {
    pub fn new(popup: Popup) -> Self {
        Self {
            popup,
            configured: false,
            state: QState::default(),
            volume: None,
            wifi_name: None,
            battery: None,
            hits: Vec::new(),
            hover: None,
            drag: None,
            power_open: false,
            confirm: None,
            last_set: Instant::now() - Duration::from_secs(1),
            icons: IconCache::new(),
        }
    }

    fn hit(&self, x: f64, y: f64) -> Option<(Rect, Hit)> {
        let (x, y) = (x as f32, y as f32);
        self.hits
            .iter()
            .find(|(r, _)| x >= r.left() && x < r.right() && y >= r.top() && y < r.bottom())
            .copied()
    }

    pub fn motion(&mut self, x: f64, y: f64) -> Effect {
        if let Some((slider, track)) = self.drag {
            return self.set_slider(slider, track, x, false);
        }
        let hover = self.hit(x, y).map(|(_, h)| h);
        if hover != self.hover {
            self.hover = hover;
            return Effect::Redraw;
        }
        Effect::None
    }

    pub fn leave(&mut self) -> Effect {
        if self.hover.take().is_some() {
            Effect::Redraw
        } else {
            Effect::None
        }
    }

    pub fn press(&mut self, x: f64, y: f64) -> Effect {
        let Some((rect, hit)) = self.hit(x, y) else { return Effect::None };
        match hit {
            Hit::Slider(s) => {
                self.drag = Some((s, rect));
                self.set_slider(s, rect, x, true)
            }
            _ => Effect::None,
        }
    }

    pub fn release(&mut self, x: f64, y: f64) -> Effect {
        if let Some((slider, track)) = self.drag.take() {
            return self.set_slider(slider, track, x, true);
        }
        let Some((_, hit)) = self.hit(x, y) else { return Effect::None };
        match hit {
            Hit::Slider(_) => Effect::None,
            Hit::Tile(t) => self.toggle(t),
            Hit::Settings => Effect::RunAndClose("lnome-settings".into()),
            Hit::Lock => Effect::RunAndClose("lnome-lock".into()),
            Hit::Power => {
                self.power_open = !self.power_open;
                self.confirm = None;
                Effect::Redraw
            }
            Hit::PowerItem(act) => {
                let needs_confirm = act != PowerAct::Suspend;
                let confirmed = self.confirm.is_some_and(|(a, t)| a == act && t.elapsed() < Duration::from_secs(6));
                if needs_confirm && !confirmed {
                    self.confirm = Some((act, Instant::now()));
                    return Effect::Redraw;
                }
                Effect::RunAndClose(
                    match act {
                        PowerAct::Suspend => "systemctl suspend",
                        PowerAct::Restart => "systemctl reboot",
                        PowerAct::PowerOff => "systemctl poweroff",
                        PowerAct::LogOut => "niri msg action quit --skip-confirmation",
                    }
                    .into(),
                )
            }
        }
    }

    pub fn scroll(&mut self, x: f64, y: f64, up: bool) -> Effect {
        match self.hit(x, y) {
            Some((_, Hit::Slider(Slider::Volume))) => {
                Effect::Run(if up { "wpctl set-volume -l 1.0 @DEFAULT_AUDIO_SINK@ 5%+" } else { "wpctl set-volume @DEFAULT_AUDIO_SINK@ 5%-" }.into())
            }
            Some((_, Hit::Slider(Slider::Brightness))) => {
                let b = self.state.brightness.unwrap_or(50);
                let nb = if up { (b + 5).min(100) } else { b.saturating_sub(5).max(1) };
                self.state.brightness = Some(nb);
                Effect::Run(format!("brightnessctl -q set {nb}%"))
            }
            _ => Effect::None,
        }
    }

    /// Moves a slider to the pointer; sends the value at most every 60 ms while dragging.
    fn set_slider(&mut self, slider: Slider, track: Rect, x: f64, finish: bool) -> Effect {
        let inner = track_area(track);
        let v = (((x as f32 - inner.left()) / inner.width()).clamp(0., 1.) * 100.).round() as u32;
        match slider {
            Slider::Volume => self.volume = Some((v, false)),
            Slider::Brightness => self.state.brightness = Some(v.max(1)),
        }
        if !finish && self.last_set.elapsed() < Duration::from_millis(60) {
            return Effect::Redraw;
        }
        self.last_set = Instant::now();
        Effect::Run(match slider {
            Slider::Volume => format!("wpctl set-mute @DEFAULT_AUDIO_SINK@ 0; wpctl set-volume @DEFAULT_AUDIO_SINK@ {v}%"),
            Slider::Brightness => format!("brightnessctl -q set {}%", v.max(1)),
        })
    }

    fn toggle(&mut self, t: Tile) -> Effect {
        let s = &mut self.state;
        let cmd = match t {
            Tile::Wifi => {
                let on = !s.wifi.unwrap_or(false);
                s.wifi = Some(on);
                format!("nmcli radio wifi {}", if on { "on" } else { "off" })
            }
            Tile::Bluetooth => {
                let on = !s.bluetooth.unwrap_or(false);
                s.bluetooth = Some(on);
                format!("bluetoothctl power {}", if on { "on" } else { "off" })
            }
            Tile::Airplane => {
                // On = every radio off (like GNOME).
                if airplane(s) {
                    s.wifi = Some(true);
                    s.bluetooth = s.bluetooth.map(|_| true);
                    "nmcli radio all on; bluetoothctl power on".into()
                } else {
                    s.wifi = Some(false);
                    s.bluetooth = s.bluetooth.map(|_| false);
                    "nmcli radio all off; bluetoothctl power off".into()
                }
            }
            Tile::Dark => {
                s.dark = !s.dark;
                format!("gsettings set org.gnome.desktop.interface color-scheme {}", if s.dark { "prefer-dark" } else { "default" })
            }
            Tile::Profile => {
                let Some((cur, all)) = &mut s.profile else { return Effect::None };
                let i = all.iter().position(|p| p == cur).unwrap_or(0);
                *cur = all[(i + 1) % all.len()].clone();
                format!("powerprofilesctl set {cur}")
            }
            Tile::Dnd => {
                let on = !s.dnd.unwrap_or(false);
                s.dnd = Some(on);
                format!("makoctl mode {} do-not-disturb", if on { "-a" } else { "-r" })
            }
        };
        Effect::Run(cmd)
    }

    // ---- drawing ----

    pub fn draw(&mut self, scale: u32) -> Option<Pixmap> {
        let s = scale as f32;
        let (w, h) = (WIDTH as f32, height() as f32);
        let mut pm = Pixmap::new((w * s) as u32, (h * s) as u32)?;
        let t = Transform::from_scale(s, s);
        self.hits.clear();
        let bg = rounded_rect(Rect::from_xywh(0., 0., w, h)?, 22.);
        pm.fill_path(&bg, &paint(Color::from_rgba8(30, 30, 36, 248)), FillRule::Winding, t, None);

        // Sliders.
        let mut y = PAD;
        let (vol, muted) = self.volume.unwrap_or((0, true));
        let vicon = match (muted, vol) {
            (true, _) | (_, 0) => "audio-volume-muted-symbolic",
            (_, 1..=33) => "audio-volume-low-symbolic",
            (_, 34..=66) => "audio-volume-medium-symbolic",
            _ => "audio-volume-high-symbolic",
        };
        self.slider(&mut pm, s, y, vicon, if muted { 0 } else { vol }, Slider::Volume, self.volume.is_some());
        y += SLIDER_H;
        if let Some(b) = self.state.brightness {
            self.slider(&mut pm, s, y, "display-brightness-symbolic", b, Slider::Brightness, true);
        }
        y += SLIDER_H + 12.;

        // Tiles, or the power menu in their place.
        let area_h = TILE_ROWS as f32 * TILE_H + (TILE_ROWS - 1) as f32 * TILE_GAP;
        if self.power_open {
            self.power_menu(&mut pm, s, y, area_h);
        } else {
            self.tiles(&mut pm, s, y);
        }
        y += area_h + 16.;

        // Bottom row: battery, then Settings, Lock, Power.
        if let Some(b) = self.battery {
            let mut label = format!("{} %", b.percent);
            match (b.charge, b.minutes_left) {
                (Charge::Charging, Some(m)) => label.push_str(&format!(" · full in {}:{:02}", m / 60, m % 60)),
                (Charge::Discharging, Some(m)) => label.push_str(&format!(" · {}:{:02} left", m / 60, m % 60)),
                (Charge::Full, _) => label.push_str(" · charged"),
                _ => {}
            }
            let icon = format!("battery-level-{}-symbolic", ((b.percent + 5) / 10 * 10).min(100));
            self.icon(&mut pm, &icon, PAD, y + (BUTTON - 16.) / 2., 16., s);
            if let Some(l) = text::render(&label, 13., [225, 225, 232, 255], false, s) {
                blit(&mut pm, &l.pixmap, PAD + 24., y + (BUTTON - l.height) / 2., s);
            }
        }
        let buttons = [
            (Hit::Settings, "emblem-system-symbolic"),
            (Hit::Lock, "system-lock-screen-symbolic"),
            (Hit::Power, "system-shutdown-symbolic"),
        ];
        let mut x = w - PAD - BUTTON;
        for (hit, icon) in buttons.into_iter().rev() {
            let r = Rect::from_xywh(x, y, BUTTON, BUTTON)?;
            let on = hit == Hit::Power && self.power_open;
            let a = if on { 255 } else if self.hover == Some(hit) { 60 } else { 30 };
            let c = if on { rgba(ACCENT) } else { Color::from_rgba8(255, 255, 255, a) };
            pm.fill_path(&rounded_rect(r, BUTTON / 2.), &paint(c), FillRule::Winding, t, None);
            self.icon(&mut pm, icon, x + (BUTTON - 16.) / 2., y + (BUTTON - 16.) / 2., 16., s);
            self.hits.push((r, hit));
            x -= BUTTON + 8.;
        }
        Some(pm)
    }

    #[allow(clippy::too_many_arguments)]
    fn slider(&mut self, pm: &mut Pixmap, s: f32, y: f32, icon: &str, value: u32, which: Slider, enabled: bool) {
        let t = Transform::from_scale(s, s);
        let track = Rect::from_xywh(PAD, y, WIDTH as f32 - 2. * PAD, SLIDER_H).unwrap();
        self.icon(pm, icon, PAD + 4., y + (SLIDER_H - 16.) / 2., 16., s);
        let inner = track_area(track);
        let bar = Rect::from_xywh(inner.left(), y + SLIDER_H / 2. - 3., inner.width(), 6.).unwrap();
        pm.fill_path(&rounded_rect(bar, 3.), &paint(Color::from_rgba8(255, 255, 255, 45)), FillRule::Winding, t, None);
        let fx = inner.left() + inner.width() * value.min(100) as f32 / 100.;
        if let Some(fill) = Rect::from_xywh(inner.left(), bar.top(), (fx - inner.left()).max(6.), 6.) {
            let c = if enabled { rgba(ACCENT) } else { Color::from_rgba8(255, 255, 255, 60) };
            pm.fill_path(&rounded_rect(fill, 3.), &paint(c), FillRule::Winding, t, None);
        }
        if let Some(knob) = tiny_skia::PathBuilder::from_circle(fx, y + SLIDER_H / 2., 9.) {
            pm.fill_path(&knob, &paint(Color::from_rgba8(250, 250, 252, 255)), FillRule::Winding, t, None);
        }
        if enabled {
            self.hits.push((track, Hit::Slider(which)));
        }
    }

    fn tiles(&mut self, pm: &mut Pixmap, s: f32, y0: f32) {
        let st = self.state.clone();
        let wifi_sub = match (st.wifi, &self.wifi_name) {
            (Some(false), _) => "Off".to_owned(),
            (_, Some(n)) => n.clone(),
            (Some(true), None) => "Not connected".into(),
            (None, _) => "Unavailable".into(),
        };
        let onoff = |v: Option<bool>| match v {
            Some(true) => "On",
            Some(false) => "Off",
            None => "Unavailable",
        };
        let profile_name = |p: &str| match p {
            "power-saver" => "Power Saver",
            "performance" => "Performance",
            _ => "Balanced",
        };
        let tiles: [(Tile, &str, String, String, bool, bool); 6] = [
            (Tile::Wifi, "network-wireless-symbolic", "Wi-Fi".into(), wifi_sub, st.wifi == Some(true), st.wifi.is_some()),
            (
                Tile::Bluetooth,
                "bluetooth-active-symbolic",
                "Bluetooth".into(),
                onoff(st.bluetooth).into(),
                st.bluetooth == Some(true),
                st.bluetooth.is_some(),
            ),
            (Tile::Airplane, "airplane-mode-symbolic", "Airplane Mode".into(), if airplane(&st) { "On" } else { "Off" }.into(), airplane(&st), st.wifi.is_some()),
            (Tile::Dark, "weather-clear-night-symbolic", "Dark Style".into(), if st.dark { "On" } else { "Off" }.into(), st.dark, true),
            (
                Tile::Profile,
                match st.profile.as_ref().map(|p| p.0.as_str()) {
                    Some("power-saver") => "power-profile-power-saver-symbolic",
                    Some("performance") => "power-profile-performance-symbolic",
                    _ => "power-profile-balanced-symbolic",
                },
                "Power Mode".into(),
                st.profile.as_ref().map_or("Unavailable".into(), |p| profile_name(&p.0).into()),
                st.profile.as_ref().is_some_and(|p| p.0 != "balanced"),
                st.profile.is_some(),
            ),
            (
                Tile::Dnd,
                "notifications-disabled-symbolic",
                "Do Not Disturb".into(),
                onoff(st.dnd).into(),
                st.dnd == Some(true),
                st.dnd.is_some(),
            ),
        ];
        let tw = (WIDTH as f32 - 2. * PAD - TILE_GAP) / 2.;
        let t = Transform::from_scale(s, s);
        for (i, (tile, icon, title, sub, on, enabled)) in tiles.into_iter().enumerate() {
            let (r, c) = ((i / 2) as f32, (i % 2) as f32);
            let rect = Rect::from_xywh(PAD + c * (tw + TILE_GAP), y0 + r * (TILE_H + TILE_GAP), tw, TILE_H).unwrap();
            let hover = self.hover == Some(Hit::Tile(tile));
            let color = match (on, hover, enabled) {
                (true, false, _) => rgba(ACCENT),
                (true, true, _) => Color::from_rgba8(80, 150, 235, 255),
                (false, _, false) => Color::from_rgba8(255, 255, 255, 14),
                (false, true, true) => Color::from_rgba8(255, 255, 255, 50),
                (false, false, true) => Color::from_rgba8(255, 255, 255, 28),
            };
            pm.fill_path(&rounded_rect(rect, 16.), &paint(color), FillRule::Winding, t, None);
            self.icon(pm, icon, rect.left() + 14., rect.top() + (TILE_H - 18.) / 2., 18., s);
            let alpha = if enabled { 255 } else { 120 };
            let tx = rect.left() + 44.;
            let max_w = rect.right() - tx - 10.;
            if let Some(l) = text::render(&title, 13.5, [250, 250, 252, alpha], true, s) {
                blit_clipped(pm, &l, tx, rect.top() + 11., max_w, s);
            }
            if let Some(l) = text::render(&sub, 12., [225, 225, 232, alpha.min(210)], false, s) {
                blit_clipped(pm, &l, tx, rect.top() + 31., max_w, s);
            }
            if enabled {
                self.hits.push((rect, Hit::Tile(tile)));
            }
        }
    }

    fn power_menu(&mut self, pm: &mut Pixmap, s: f32, y0: f32, area_h: f32) {
        let t = Transform::from_scale(s, s);
        let items = [
            (PowerAct::Suspend, "media-playback-pause-symbolic", "Suspend", ""),
            (PowerAct::Restart, "system-reboot-symbolic", "Restart…", "Click again to restart"),
            (PowerAct::PowerOff, "system-shutdown-symbolic", "Power Off…", "Click again to power off"),
            (PowerAct::LogOut, "system-log-out-symbolic", "Log Out…", "Click again to log out"),
        ];
        let row_h = (area_h - 3. * 6.) / 4.;
        for (i, (act, icon, label, confirm_text)) in items.into_iter().enumerate() {
            let rect = Rect::from_xywh(PAD, y0 + i as f32 * (row_h + 6.), WIDTH as f32 - 2. * PAD, row_h).unwrap();
            let confirming = self.confirm.is_some_and(|(a, at)| a == act && at.elapsed() < Duration::from_secs(6));
            let hover = self.hover == Some(Hit::PowerItem(act));
            let c = if confirming {
                Color::from_rgba8(192, 28, 40, 255)
            } else if hover {
                Color::from_rgba8(255, 255, 255, 50)
            } else {
                Color::from_rgba8(255, 255, 255, 22)
            };
            pm.fill_path(&rounded_rect(rect, 14.), &paint(c), FillRule::Winding, t, None);
            self.icon(pm, icon, rect.left() + 16., rect.top() + (row_h - 16.) / 2., 16., s);
            let text_ = if confirming { confirm_text } else { label };
            if let Some(l) = text::render(text_, 14., [250, 250, 252, 255], confirming, s) {
                blit(pm, &l.pixmap, rect.left() + 46., rect.top() + (row_h - l.height) / 2., s);
            }
            self.hits.push((rect, Hit::PowerItem(act)));
        }
    }

    fn icon(&mut self, pm: &mut Pixmap, name: &str, x: f32, y: f32, size: f32, s: f32) {
        let px = (size * s).round() as u32;
        if let Some(ic) = self.icons.get_symbolic(name, px) {
            blit(pm, ic, x, y, s);
        }
    }
}

fn airplane(s: &QState) -> bool {
    s.wifi == Some(false) && s.bluetooth != Some(true)
}

/// The draggable part of a slider row (right of its icon).
fn track_area(track: Rect) -> Rect {
    Rect::from_ltrb(track.left() + 40., track.top(), track.right() - 12., track.bottom()).unwrap()
}

fn rgba(c: [u8; 4]) -> Color {
    Color::from_rgba8(c[0], c[1], c[2], c[3])
}

fn blit(pm: &mut Pixmap, src: &Pixmap, x: f32, y: f32, s: f32) {
    pm.draw_pixmap((x * s).round() as i32, (y * s).round() as i32, src.as_ref(), &PixmapPaint::default(), Transform::identity(), None);
}

fn blit_clipped(pm: &mut Pixmap, l: &Line, x: f32, y: f32, max_w: f32, s: f32) {
    let max = (max_w * s).max(1.) as u32;
    if l.pixmap.width() <= max {
        blit(pm, &l.pixmap, x, y, s);
    } else if let Some(c) = tiny_skia::IntRect::from_xywh(0, 0, max, l.pixmap.height()).and_then(|r| l.pixmap.clone_rect(r)) {
        blit(pm, &c, x, y, s);
    }
}

// ---- reading the state (worker thread) ------------------------------------------------------

fn run(cmd: &str, args: &[&str]) -> Option<String> {
    let out = Command::new(cmd).args(args).stdin(Stdio::null()).stderr(Stdio::null()).output().ok()?;
    out.status.success().then(|| String::from_utf8_lossy(&out.stdout).into_owned())
}

pub fn read_state() -> QState {
    let brightness = run("brightnessctl", &["-m", "-c", "backlight"])
        .and_then(|o| o.lines().next()?.split(',').nth(3)?.trim_end_matches('%').parse().ok());
    let wifi = run("nmcli", &["-t", "radio", "wifi"]).map(|o| o.trim() == "enabled");
    let bluetooth = run("timeout", &["2", "bluetoothctl", "show"]).and_then(|o| {
        o.lines()
            .find_map(|l| l.trim().strip_prefix("Powered:"))
            .map(|v| v.trim() == "yes")
    });
    let dark = run("gsettings", &["get", "org.gnome.desktop.interface", "color-scheme"]).is_some_and(|o| o.contains("dark"));
    let profile = run("powerprofilesctl", &["list"]).and_then(|o| {
        let mut all = Vec::new();
        let mut cur = None;
        for l in o.lines() {
            let t = l.trim_start_matches(['*', ' ']);
            if let Some(name) = t.strip_suffix(':').filter(|n| !n.contains(' ') && !l.starts_with("    ")) {
                if l.starts_with('*') {
                    cur = Some(name.to_owned());
                }
                all.push(name.to_owned());
            }
        }
        // Low to high, like GNOME's menu.
        all.sort_by_key(|p| ["power-saver", "balanced", "performance"].iter().position(|x| x == p).unwrap_or(9));
        Some((cur?, all))
    });
    let dnd = run("makoctl", &["mode"]).map(|o| o.lines().any(|l| l.trim() == "do-not-disturb"));
    QState { brightness, wifi, bluetooth, dark, profile, dnd }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn airplane_mode() {
        let mut s = QState { wifi: Some(false), bluetooth: Some(false), ..Default::default() };
        assert!(airplane(&s));
        s.bluetooth = None; // no adapter
        assert!(airplane(&s));
        s.bluetooth = Some(true);
        assert!(!airplane(&s));
    }
}
