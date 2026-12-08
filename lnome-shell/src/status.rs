//! The status widgets at the top of the screen: a clock pill in the centre and a status pill in
//! the right corner (keyboard layout, volume, network, battery). They float over a transparent
//! strip; by default the strip's height is reserved so maximized windows (and their close
//! buttons) are not covered. `LNOME_WIDGETS_RESERVE=0` lets windows go under them instead.

use std::rc::Rc;

use niri_ipc::{Action, Event, LayoutSwitchTarget};
use tiny_skia::{Color, FillRule, Pixmap, PixmapPaint, Rect, Transform};

use crate::dock::{paint, rounded_rect};
use crate::icons::IconCache;
use crate::ipc;
use crate::sources::{self, Battery, Charge, Net, Update};
use crate::text;

pub const STRIP_H: u32 = 38;
const PILL_H: f32 = 28.;
const PILL_Y: f32 = 6.;
const PILL_PAD: f32 = 12.;
const MARGIN_R: f32 = 8.;
const SEG_GAP: f32 = 14.;
const ICON: f32 = 16.;
const FONT: f32 = 13.;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Seg {
    Clock,
    Layout,
    Volume,
    Network,
    Battery,
    Cpu,
    Ram,
    Disk,
}

/// One segment of the status pill: an icon and/or a label.
pub struct Part {
    seg: Seg,
    icon: Option<String>,
    label: Option<Rc<text::Line>>,
    /// Width kept for the label even when it's shorter (numbers that change every few seconds
    /// would otherwise make the whole pill jiggle).
    min_label_w: f32,
}

impl Part {
    fn label_w(&self) -> f32 {
        self.label.as_ref().map_or(0., |l| l.width).max(self.min_label_w)
    }

    fn width(&self) -> f32 {
        let icon = if self.icon.is_some() { ICON } else { 0. };
        let gap = if self.icon.is_some() && self.label_w() > 0. { 6. } else { 0. };
        icon + gap + self.label_w()
    }
}

pub struct Status {
    layouts: Vec<String>,
    layout_idx: usize,
    volume: Option<(u32, bool)>,
    net: Net,
    battery: Option<Battery>,
    /// CPU, RAM and disk use in percent (when shown).
    cpu: Option<u32>,
    ram: Option<u32>,
    disk: Option<u32>,
    cpu_prev: Option<(u64, u64)>,
    stats_ticks: u32,
    /// Clickable areas from the last draw, in surface coordinates.
    segs: Vec<(Rect, Seg)>,
    pub hover: Option<Seg>,
    pill_rect: Option<Rect>,
    icons: IconCache,
    /// What to show (lnome Settings → Top Bar).
    pub cfg: crate::settings::Settings,
}

impl Status {
    pub fn new() -> Self {
        Self {
            layouts: Vec::new(),
            layout_idx: 0,
            volume: None,
            net: Net::Unknown,
            battery: sources::read_battery(),
            cpu: None,
            ram: None,
            disk: None,
            cpu_prev: None,
            stats_ticks: 0,
            segs: Vec::new(),
            hover: None,
            pill_rect: None,
            icons: IconCache::new(),
            cfg: crate::settings::Settings::default(),
        }
    }

    /// Returns whether anything shown changed.
    pub fn on_event(&mut self, event: &Event) -> bool {
        match event {
            Event::KeyboardLayoutsChanged { keyboard_layouts } => {
                self.layouts = keyboard_layouts.names.clone();
                self.layout_idx = keyboard_layouts.current_idx as usize;
                true
            }
            Event::KeyboardLayoutSwitched { idx } => {
                self.layout_idx = *idx as usize;
                true
            }
            _ => false,
        }
    }

    pub fn on_update(&mut self, update: Update) -> bool {
        match update {
            Update::Volume { percent, muted } => {
                let new = Some((percent, muted));
                std::mem::replace(&mut self.volume, new) != new
            }
            Update::Net(net) => std::mem::replace(&mut self.net, net.clone()) != net,
        }
    }

    pub fn volume(&self) -> Option<(u32, bool)> {
        self.volume
    }

    /// The status pill's (right corner) outline from the last draw: quick settings grow out of it.
    pub fn status_pill(&self) -> Option<Rect> {
        self.pill_rect
    }

    /// Samples CPU/RAM (and every 15th call the disk) if they are shown. Returns whether
    /// anything shown changed. Called every 2 seconds.
    pub fn refresh_stats(&mut self) -> bool {
        let old = (self.cpu, self.ram, self.disk);
        if self.cfg.topbar && self.cfg.cpu {
            if let Some((idle, total)) = sources::read_cpu_times() {
                if let Some((pi, pt)) = self.cpu_prev {
                    let dt = total.saturating_sub(pt);
                    if dt > 0 {
                        let busy = dt.saturating_sub(idle.saturating_sub(pi));
                        self.cpu = Some(((busy * 100 + dt / 2) / dt).min(100) as u32);
                    }
                }
                self.cpu_prev = Some((idle, total));
            }
        } else {
            (self.cpu, self.cpu_prev) = (None, None);
        }
        self.ram = (self.cfg.topbar && self.cfg.ram).then(sources::read_ram_percent).flatten();
        if self.cfg.topbar && self.cfg.disk {
            if self.disk.is_none() || self.stats_ticks % 15 == 0 {
                self.disk = sources::read_disk_percent("/");
            }
        } else {
            self.disk = None;
        }
        self.stats_ticks = self.stats_ticks.wrapping_add(1);
        old != (self.cpu, self.ram, self.disk)
    }

    pub fn refresh_battery(&mut self) -> bool {
        let new = sources::read_battery();
        std::mem::replace(&mut self.battery, new) != new
    }

    pub fn hit(&self, x: f64, y: f64) -> Option<Seg> {
        self.segs
            .iter()
            .find(|(r, _)| x >= r.left() as f64 && x <= r.right() as f64 && y >= r.top() as f64 && y <= r.bottom() as f64)
            .map(|(_, s)| *s)
    }

    /// The pills' outlines, for the input region.
    pub fn pill_rects(&self) -> Vec<Rect> {
        let mut out: Vec<Rect> = Vec::new();
        for (r, s) in &self.segs {
            // Segments of the status pill share one outline; the clock is its own.
            match out.last_mut() {
                Some(last) if *s != Seg::Clock && (r.left() - last.right()).abs() < 2. * SEG_GAP => {
                    *last = Rect::from_ltrb(last.left(), last.top(), r.right(), last.bottom()).unwrap_or(*last);
                }
                _ => out.push(*r),
            }
        }
        out
    }

    pub fn click(&mut self, seg: Seg, button: u32) {
        match (seg, button) {
            (Seg::Layout, _) => ipc::action(Action::SwitchLayout {
                layout: LayoutSwitchTarget::Next,
            }),
            (Seg::Volume, _) => spawn("wpctl set-mute @DEFAULT_AUDIO_SINK@ toggle"),
            (Seg::Network, _) => spawn(match self.net {
                Net::Wired => "gnome-control-center network",
                _ => "gnome-control-center wifi",
            }),
            (Seg::Battery, _) => spawn("gnome-control-center power"),
            (Seg::Cpu | Seg::Ram | Seg::Disk, _) => spawn("gnome-system-monitor"),
            (Seg::Clock, _) => {}
        }
    }

    /// Scroll over the volume: 5 % steps (never above 100 %).
    pub fn scroll(&mut self, seg: Seg, up: bool) {
        if seg == Seg::Volume {
            spawn(if up {
                "wpctl set-volume -l 1.0 @DEFAULT_AUDIO_SINK@ 5%+"
            } else {
                "wpctl set-volume @DEFAULT_AUDIO_SINK@ 5%-"
            });
        }
    }

    pub fn draw(&mut self, pm: &mut Pixmap, scale: u32, width: u32) {
        let s = scale as f32;
        let t = Transform::from_scale(s, s);
        self.segs.clear();
        self.pill_rect = None;
        if !self.cfg.topbar {
            return;
        }
        let white = [240, 240, 245, 255];
        let dim = [200, 200, 208, 255];

        // Centre: date and/or time, as set in lnome Settings → Top Bar.
        let date = self.cfg.date.then(|| {
            let (d, _) = sources::local_time(self.cfg.date_format);
            d.split_whitespace().collect::<Vec<_>>().join(" ")
        });
        let time = self.cfg.clock.then(|| clock_text(self.cfg.clock_24h, self.cfg.clock_seconds));
        let date = date.and_then(|d| text::cached(&d, FONT, dim, false, s));
        let time = time.and_then(|tm| text::cached(&tm, FONT, white, true, s));
        if date.is_some() || time.is_some() {
            let gap = if date.is_some() && time.is_some() { 8. } else { 0. };
            let w = PILL_PAD * 2. + date.as_ref().map_or(0., |d| d.width) + gap + time.as_ref().map_or(0., |t| t.width);
            let x = ((width as f32 - w) / 2.).round();
            let rect = Rect::from_xywh(x, PILL_Y, w, PILL_H).unwrap();
            self.pill(pm, t, rect, self.hover == Some(Seg::Clock));
            let mut tx = x + PILL_PAD;
            if let Some(d) = &date {
                blit(pm, &d.pixmap, tx, PILL_Y + (PILL_H - d.height) / 2., s);
                tx += d.width + gap;
            }
            if let Some(tm) = &time {
                blit(pm, &tm.pixmap, tx, PILL_Y + (PILL_H - tm.height) / 2., s);
            }
            self.segs.push((rect, Seg::Clock));
        }

        // Right corner: segments laid out right to left.
        let segs = self.right_segments(s);
        if segs.is_empty() {
            return;
        }
        let total = right_width(&segs);
        let x0 = width as f32 - MARGIN_R - total;
        let pill = Rect::from_xywh(x0, PILL_Y, total, PILL_H).unwrap();
        self.pill_rect = Some(pill);
        self.pill(pm, t, pill, false);
        let hover = self.hover;
        let placed = self.draw_segments(pm, s, &segs, x0, PILL_Y, hover);
        self.segs.extend(placed);
    }

    /// The status pill's segments (icon name, rendered label), left to right.
    fn right_segments(&mut self, s: f32) -> Vec<Part> {
        let white = [240, 240, 245, 255];
        // (segment, icon, label, label kept at least as wide as this text)
        let mut parts: Vec<(Seg, Option<String>, String, &str)> = Vec::new();
        let cfg = &self.cfg;
        for (seg, on, v, name) in [(Seg::Cpu, cfg.cpu, self.cpu, "CPU"), (Seg::Ram, cfg.ram, self.ram, "RAM"), (Seg::Disk, cfg.disk, self.disk, "Disk")] {
            if on {
                let label = v.map_or(format!("{name} …"), |v| format!("{name} {v}%"));
                let widest = match seg {
                    Seg::Cpu => "CPU 100%",
                    Seg::Ram => "RAM 100%",
                    _ => "Disk 100%",
                };
                parts.push((seg, None, label, widest));
            }
        }
        if let Some(name) = self.layouts.get(self.layout_idx).filter(|_| self.cfg.layout) {
            parts.push((Seg::Layout, Some("input-keyboard-symbolic".into()), short_layout(name), ""));
        }
        if let Some((pct, muted)) = self.volume.filter(|_| self.cfg.volume) {
            let icon = match (muted, pct) {
                (true, _) | (_, 0) => "audio-volume-muted-symbolic",
                (_, 1..=33) => "audio-volume-low-symbolic",
                (_, 34..=66) => "audio-volume-medium-symbolic",
                _ => "audio-volume-high-symbolic",
            };
            let label = match (muted, cfg.volume_percent) {
                (true, true) => "muted".into(),
                (false, true) => format!("{pct}%"),
                _ => String::new(),
            };
            parts.push((Seg::Volume, Some(icon.into()), label, ""));
        }
        match &self.net {
            _ if !self.cfg.network => {}
            Net::Unknown => {}
            Net::Offline => parts.push((Seg::Network, Some("network-offline-symbolic".into()), if cfg.network_name { "Offline".into() } else { String::new() }, "")),
            Net::Wired => parts.push((Seg::Network, Some("network-wired-symbolic".into()), if cfg.network_name { "Wired".into() } else { String::new() }, "")),
            Net::Wifi { ssid, signal } => {
                let icon = match signal.unwrap_or(70) {
                    0..=19 => "network-wireless-signal-none-symbolic",
                    20..=39 => "network-wireless-signal-weak-symbolic",
                    40..=59 => "network-wireless-signal-ok-symbolic",
                    60..=79 => "network-wireless-signal-good-symbolic",
                    _ => "network-wireless-signal-excellent-symbolic",
                };
                let ssid: String = if cfg.network_name { ssid.chars().take(18).collect() } else { String::new() };
                parts.push((Seg::Network, Some(icon.into()), ssid, ""));
            }
        }
        if let Some(b) = self.battery.filter(|_| self.cfg.battery) {
            let level = ((b.percent + 5) / 10 * 10).min(100);
            let icon = match b.charge {
                Charge::Full => "battery-level-100-charged-symbolic".to_owned(),
                Charge::Charging => format!("battery-level-{level}-charging-symbolic"),
                Charge::Discharging => format!("battery-level-{level}-symbolic"),
            };
            let mut label = if cfg.battery_percent { format!("{}%", b.percent) } else { String::new() };
            if let Some(m) = b.minutes_left.filter(|_| cfg.battery_time) {
                if !label.is_empty() {
                    label.push_str(" · ");
                }
                label.push_str(&format!("{}:{:02}", m / 60, m % 60));
            }
            parts.push((Seg::Battery, Some(icon), label, ""));
        }

        parts
            .into_iter()
            .map(|(seg, icon, label, widest)| Part {
                seg,
                icon,
                label: (!label.is_empty()).then(|| text::cached(&label, FONT, white, false, s)).flatten(),
                min_label_w: if widest.is_empty() { 0. } else { text::cached(widest, FONT, white, false, s).map_or(0., |l| l.width) },
            })
            .collect()
    }

    /// Draws the segments with the pill's left edge at `x0`; returns their hit rects.
    fn draw_segments(
        &mut self,
        pm: &mut Pixmap,
        s: f32,
        segs: &[Part],
        x0: f32,
        y: f32,
        hover: Option<Seg>,
    ) -> Vec<(Rect, Seg)> {
        let t = Transform::from_scale(s, s);
        let mut out = Vec::new();
        let mut x = x0 + PILL_PAD;
        let icon_px = (ICON * s).round() as u32;
        for part in segs {
            let w = part.width();
            let r = Rect::from_xywh(x - SEG_GAP / 2., y, w + SEG_GAP, PILL_H).unwrap();
            if hover == Some(part.seg) {
                let hr = Rect::from_xywh(x - 6., y + 3., w + 12., PILL_H - 6.).unwrap();
                pm.fill_path(&rounded_rect(hr, 9.), &paint(Color::from_rgba8(255, 255, 255, 40)), FillRule::Winding, t, None);
            }
            let mut lx = x;
            if let Some(icon) = &part.icon {
                if let Some(ic) = self.icons.get_symbolic(icon, icon_px) {
                    blit(pm, ic, x, y + (PILL_H - ICON) / 2., s);
                }
                lx += ICON + 6.;
            }
            if let Some(line) = &part.label {
                blit(pm, &line.pixmap, lx, y + (PILL_H - line.height) / 2., s);
            }
            out.push((r, part.seg));
            x += w + SEG_GAP;
        }
        out
    }

    /// The status pill's contents without its background, for quick settings' header (the pill
    /// grows into the panel). Returns the pixmap and the segments' rects inside it.
    pub fn render_header(&mut self, scale: u32, hover: Option<Seg>) -> Option<(Pixmap, Vec<(Rect, Seg)>)> {
        let s = scale as f32;
        let segs = self.right_segments(s);
        if segs.is_empty() {
            return None;
        }
        let w = right_width(&segs);
        let mut pm = Pixmap::new((w * s).ceil() as u32, (PILL_H * s).ceil() as u32)?;
        let placed = self.draw_segments(&mut pm, s, &segs, 0., 0., hover);
        Some((pm, placed))
    }

    fn pill(&self, pm: &mut Pixmap, t: Transform, r: Rect, hover: bool) {
        let path = rounded_rect(r, PILL_H / 2.);
        let a = if hover { 225 } else { 200 };
        pm.fill_path(&path, &paint(Color::from_rgba8(24, 24, 28, a)), FillRule::Winding, t, None);
    }
}

fn right_width(segs: &[Part]) -> f32 {
    PILL_PAD * 2. + segs.iter().map(Part::width).sum::<f32>() + SEG_GAP * (segs.len() - 1) as f32
}

/// The clock's text: 24-hour or 12-hour (with AM/PM even where the locale has none).
fn clock_text(h24: bool, seconds: bool) -> String {
    if h24 {
        return sources::local_time(if seconds { "%H:%M:%S" } else { "%H:%M" }).0;
    }
    let (t, _) = sources::local_time(if seconds { "%l:%M:%S" } else { "%l:%M" });
    let hour: u32 = sources::local_time("%H").0.trim().parse().unwrap_or(0);
    format!("{} {}", t.trim(), if hour < 12 { "AM" } else { "PM" })
}

fn blit(pm: &mut Pixmap, src: &Pixmap, x: f32, y: f32, s: f32) {
    pm.draw_pixmap((x * s).round() as i32, (y * s).round() as i32, src.as_ref(), &PixmapPaint::default(), Transform::identity(), None);
}

fn spawn(command: &str) {
    ipc::action(Action::SpawnSh { command: command.into() });
}

/// "Romanian" -> "RO", "English (US)" -> "US", "Polish (British keyboard)" -> "PL".
fn short_layout(name: &str) -> String {
    if let Some(code) = name
        .split(['(', ')'])
        .nth(1)
        .filter(|c| (2..=3).contains(&c.len()) && c.chars().all(|ch| ch.is_ascii_uppercase()))
    {
        return code.to_owned();
    }
    let lang = name.split_whitespace().next().unwrap_or(name);
    let known = [
        ("Romanian", "RO"), ("Polish", "PL"), ("English", "EN"), ("German", "DE"), ("French", "FR"),
        ("Spanish", "ES"), ("Italian", "IT"), ("Russian", "RU"), ("Ukrainian", "UA"), ("Hungarian", "HU"),
        ("Portuguese", "PT"), ("Czech", "CZ"), ("Swedish", "SE"), ("Turkish", "TR"), ("Greek", "GR"),
    ];
    known
        .iter()
        .find(|(n, _)| *n == lang)
        .map(|(_, c)| c.to_string())
        .unwrap_or_else(|| lang.chars().take(2).collect::<String>().to_uppercase())
}

#[cfg(test)]
mod tests {
    use super::short_layout;

    #[test]
    fn layout_codes() {
        assert_eq!(short_layout("Romanian"), "RO");
        assert_eq!(short_layout("English (US)"), "US");
        assert_eq!(short_layout("Polish (British keyboard)"), "PL");
    }
}
