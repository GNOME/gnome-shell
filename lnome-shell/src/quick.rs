//! Quick settings and the power menu. Clicking the status pill (top right) makes the pill grow
//! into this panel: the pill's own contents stay where they were as the panel's header, so
//! nothing is shown twice. Drawn into an xdg_popup with a grab (a click anywhere else closes it).
//!
//! - Volume (with an output-device submenu) and brightness sliders, continuous while dragging.
//! - Tiles: Wi-Fi (network list, password entry), Bluetooth (paired devices), Airplane Mode,
//!   Dark Style, Power Mode (profiles), Do Not Disturb.
//! - Settings, Lock, and Power (Suspend, Restart…, Power Off…, Log Out… — the last three open
//!   lnome-dialogs' End Session dialog).
//!
//! Everything slow happens on worker threads: the state is read over D-Bus/sysfs (a few ms per
//! source) when the shell starts and whenever the panel opens, and the last known state is shown
//! immediately. Changes are shown at once and applied in the background; a burst of slider
//! changes is coalesced so commands never pile up.

use std::collections::{HashMap, HashSet};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use smithay_client_toolkit::reexports::calloop::channel;
use smithay_client_toolkit::seat::keyboard::Keysym;
use smithay_client_toolkit::shell::xdg::popup::Popup;
use tiny_skia::{Color, FillRule, IntRect, Mask, Pixmap, PixmapPaint, Rect, Stroke, Transform};
use tracing::{info, warn};

use crate::dock::{paint, rounded_rect};
use crate::icons::IconCache;
use crate::status::Seg;
use crate::text;

const WIDTH: f32 = 384.;
const PAD: f32 = 14.;
/// The status pill's height: the header row is the pill itself.
const HEADER_H: f32 = 28.;
const TOP: f32 = HEADER_H + 12.;
const SLIDER_H: f32 = 42.;
const TILE_H: f32 = 56.;
const GAP: f32 = 10.;
const BUTTON: f32 = 38.;
const ROW_H: f32 = 38.;
const SUB_TITLE_H: f32 = 42.;
const SUB_PAD: f32 = 8.;
const MAX_ROWS: usize = 6;
const ARROW_W: f32 = 44.;
const ACCENT: (u8, u8, u8) = (53, 132, 228);

const OPEN_SECS: f32 = 0.22;
const HOVER_SECS: f32 = 0.09;
const TOGGLE_SECS: f32 = 0.15;

// ---- state ------------------------------------------------------------------------------------

#[derive(Debug, Clone, Default, PartialEq)]
pub struct QState {
    /// 0..1; `None` without a backlight.
    pub brightness: Option<f32>,
    /// `None` without a Wi-Fi device.
    pub wifi: Option<bool>,
    /// `None` without a Bluetooth adapter.
    pub bluetooth: Option<bool>,
    pub bt_adapter: Option<String>,
    pub bt_devices: Vec<BtDev>,
    pub dark: bool,
    pub profile: Option<String>,
    pub profiles: Vec<String>,
    pub dnd: Option<bool>,
    pub sinks: Vec<Sink>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct BtDev {
    pub path: String,
    pub name: String,
    pub icon: String,
    pub connected: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Sink {
    pub id: u32,
    pub name: String,
    pub default: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct WifiNet {
    pub ssid: String,
    pub signal: u8,
    pub secure: bool,
    pub active: bool,
    pub saved: bool,
}

// ---- worker -------------------------------------------------------------------------------------

pub enum Job {
    /// Runs a command. Queued runs with the same key are coalesced (only the last one runs).
    Run { key: &'static str, args: Vec<String>, gen: u64, refresh: bool },
    Refresh { gen: u64, full: bool },
    ScanWifi,
    WifiConnect { net: WifiNet, password: Option<String> },
    BtConnect { path: String, connect: bool },
}

pub enum Reply {
    State { state: QState, gen: u64, full: bool },
    Wifi(Vec<WifiNet>),
    WifiDone { ssid: String, error: Option<String>, need_password: bool },
    BtDone { error: Option<String> },
}

/// Starts the worker thread; replies arrive on `tx` (a calloop channel).
pub fn spawn_worker(tx: channel::Sender<Reply>) -> mpsc::Sender<Job> {
    let (jtx, jrx) = mpsc::channel::<Job>();
    std::thread::Builder::new()
        .name("quick-settings".into())
        .spawn(move || worker(jrx, tx))
        .expect("spawn quick settings worker");
    jtx
}

fn worker(rx: mpsc::Receiver<Job>, tx: channel::Sender<Reply>) {
    while let Ok(first) = rx.recv() {
        let mut queue: Vec<Job> = Vec::new();
        let mut refresh: Option<(u64, bool)> = None;
        for job in std::iter::once(first).chain(rx.try_iter()) {
            match job {
                Job::Refresh { gen, full } => {
                    let (g, f) = refresh.unwrap_or((0, false));
                    refresh = Some((g.max(gen), f || full));
                }
                Job::Run { key, .. } => {
                    queue.retain(|q| !matches!(q, Job::Run { key: k, .. } if *k == key));
                    queue.push(job);
                }
                other => queue.push(other),
            }
        }
        for job in queue {
            match job {
                Job::Run { args, gen, refresh: r, .. } => {
                    run_quiet(&args);
                    if r {
                        let (g, f) = refresh.unwrap_or((0, false));
                        refresh = Some((g.max(gen), f));
                    }
                }
                Job::ScanWifi => {
                    let tx = tx.clone();
                    std::thread::spawn(move || {
                        let _ = tx.send(Reply::Wifi(wifi_list()));
                        // A fresh scan takes a few seconds; show the cached list meanwhile.
                        run_quiet(&["nmcli", "device", "wifi", "rescan"].map(String::from));
                        std::thread::sleep(Duration::from_millis(2500));
                        let _ = tx.send(Reply::Wifi(wifi_list()));
                    });
                }
                Job::WifiConnect { net, password } => {
                    let tx = tx.clone();
                    std::thread::spawn(move || {
                        let _ = tx.send(wifi_connect(net, password));
                        let _ = tx.send(Reply::Wifi(wifi_list()));
                    });
                }
                Job::BtConnect { path, connect } => {
                    let tx = tx.clone();
                    std::thread::spawn(move || {
                        let method = if connect { "Connect" } else { "Disconnect" };
                        let error = run_capture(&["busctl", "--system", "--timeout=25", "call", "org.bluez", &path, "org.bluez.Device1", method])
                            .err();
                        let _ = tx.send(Reply::BtDone { error });
                    });
                }
                Job::Refresh { .. } => unreachable!(),
            }
        }
        if let Some((gen, full)) = refresh {
            let state = read_state(full);
            let wifi = state.wifi == Some(true);
            if tx.send(Reply::State { state, gen, full }).is_err() {
                return;
            }
            if full && wifi {
                // The last scan's results (no rescan), for the Wi-Fi tile's "Connected".
                let _ = tx.send(Reply::Wifi(wifi_list()));
            }
        }
    }
}

// ---- the panel ----------------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Sub {
    Output,
    Wifi,
    Bluetooth,
    Profile,
    Power,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Tile {
    Wifi,
    Bluetooth,
    Airplane,
    Dark,
    Profile,
    Dnd,
}

const TILES: [Tile; 6] = [Tile::Wifi, Tile::Bluetooth, Tile::Airplane, Tile::Dark, Tile::Profile, Tile::Dnd];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Slider {
    Volume,
    Brightness,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Hit {
    Header(Seg),
    Mute,
    Slider(Slider),
    Arrow(Sub),
    Tile(Tile),
    Row(Sub, usize),
    Link(Sub),
    Entry,
    EntryCancel,
    EntryConnect,
    Settings,
    Lock,
    Power,
}

/// What the shell should do after an input event.
pub enum Act {
    None,
    Redraw,
    /// Close with the collapse animation.
    Close,
    /// Run through the compositor (so it isn't the shell's child), then close.
    Spawn(String),
    SwitchLayout,
}

struct Entry {
    net: WifiNet,
    text: String,
    error: Option<String>,
}

pub struct Open {
    pub popup: Popup,
    pub configured: bool,
    pub frame_pending: bool,
    /// A redraw was asked for while waiting for the frame callback.
    pub dirty: bool,
    /// The status pill's width (the header).
    pill_w: f32,
}

pub struct Quick {
    pub open: Option<Open>,
    epoch: u64,
    jobs: mpsc::Sender<Job>,
    /// Bumped on every local change; older state reads are ignored.
    gen: u64,
    state: QState,
    have_state: bool,
    muted: bool,
    vol_target: Option<f32>,
    vol_shown: f32,
    bright_shown: f32,
    /// Ignore outside updates of the sliders until then (ours are still arriving).
    hold_until: Instant,
    wifi_nets: Vec<WifiNet>,
    wifi_busy: Option<String>,
    bt_busy: Option<String>,
    sub_error: Option<String>,
    entry: Option<Entry>,

    // Animation.
    open_p: f32,
    open_target: f32,
    sub: Option<Sub>,
    /// The submenu being drawn (stays set while it collapses).
    sub_shown: Option<Sub>,
    sub_h: f32,
    hover: Option<Hit>,
    hover_amt: HashMap<Hit, f32>,
    tile_on: HashMap<Tile, f32>,
    drag: Option<(Slider, Rect)>,
    /// What the button went down on. A click counts only if it is released on the same thing:
    /// the click on the pill that opens the panel is released over the header, which must not
    /// close it again.
    pressed: Option<Hit>,
    /// Knob centre minus the pointer when the drag started on the knob.
    drag_offset: f32,
    last_tick: Option<Instant>,

    hits: Vec<(Rect, Hit)>,
    /// Each slider's track from the last draw (what a drag position maps onto).
    tracks: HashMap<Slider, Rect>,
    icons: IconCache,
}

impl Quick {
    pub fn new(jobs: mpsc::Sender<Job>) -> Self {
        let q = Self {
            open: None,
            epoch: 0,
            jobs,
            gen: 0,
            state: QState::default(),
            have_state: false,
            muted: false,
            vol_target: None,
            vol_shown: 0.,
            bright_shown: 0.,
            hold_until: Instant::now(),
            wifi_nets: Vec::new(),
            wifi_busy: None,
            bt_busy: None,
            sub_error: None,
            entry: None,
            open_p: 0.,
            open_target: 0.,
            sub: None,
            sub_shown: None,
            sub_h: 0.,
            hover: None,
            hover_amt: HashMap::new(),
            tile_on: HashMap::new(),
            drag: None,
            pressed: None,
            drag_offset: 0.,
            last_tick: None,
            hits: Vec::new(),
            tracks: HashMap::new(),
            icons: IconCache::new(),
        };
        // Read once at startup, so the first open already shows everything.
        let _ = q.jobs.send(Job::Refresh { gen: 0, full: true });
        q
    }

    pub fn is_open(&self) -> bool {
        self.open.is_some()
    }

    /// Whether it is open and not on its way out.
    pub fn is_shown(&self) -> bool {
        self.open.is_some() && self.open_target > 0.
    }

    /// The popup's size for a status pill `pill_w` wide (fixed; the panel animates inside it).
    pub fn popup_size(&self, pill_w: f32) -> (i32, i32) {
        let base = TOP + 2. * SLIDER_H + 8. + 3. * TILE_H + 2. * GAP + 14. + BUTTON + PAD;
        let sub = GAP + 2. * SUB_PAD + SUB_TITLE_H + (MAX_ROWS + 2) as f32 * ROW_H;
        (WIDTH.max(pill_w).ceil() as i32, (base + sub).ceil() as i32)
    }

    /// Changes every time the panel opens (timers from an earlier opening are ignored).
    pub fn epoch(&self) -> u64 {
        self.epoch
    }

    pub fn begin(&mut self, popup: Popup, pill_w: f32) {
        self.epoch += 1;
        self.open = Some(Open { popup, configured: false, frame_pending: false, dirty: false, pill_w });
        self.open_p = 0.;
        self.open_target = 1.;
        self.sub = None;
        self.sub_shown = None;
        self.sub_h = 0.;
        self.entry = None;
        self.sub_error = None;
        self.hover = None;
        self.hover_amt.clear();
        self.drag = None;
        self.pressed = None;
        self.last_tick = None;
        for t in TILES {
            let on = self.tile_state(t).0;
            self.tile_on.insert(t, if on { 1. } else { 0. });
        }
        self.vol_shown = self.vol_target.unwrap_or(0.);
        self.bright_shown = self.state.brightness.unwrap_or(0.);
        self.refresh(true);
    }

    /// Starts the collapse animation; [`Self::tick`] reports when it's done.
    pub fn close(&mut self) {
        self.open_target = 0.;
        self.drag = None;
        self.hover = None;
    }

    /// Forgets the popup (after the collapse, or when the compositor dismissed it).
    pub fn destroyed(&mut self) {
        self.open = None;
        self.open_p = 0.;
        self.entry = None;
    }

    fn refresh(&mut self, full: bool) {
        let _ = self.jobs.send(Job::Refresh { gen: self.gen, full });
    }

    fn run(&mut self, key: &'static str, args: &[&str], refresh: bool) {
        if refresh {
            self.gen += 1;
        }
        let _ = self.jobs.send(Job::Run { key, args: args.iter().map(|s| s.to_string()).collect(), gen: self.gen, refresh });
    }

    fn holding(&self) -> bool {
        self.drag.is_some() || Instant::now() < self.hold_until
    }

    /// Volume from the status widget's watcher.
    pub fn set_volume(&mut self, v: Option<(u32, bool)>) {
        match v {
            Some((pct, muted)) => {
                if !self.holding() || self.vol_target.is_none() {
                    self.muted = muted;
                    self.vol_target = Some(pct as f32 / 100.);
                }
            }
            None => self.vol_target = None,
        }
    }

    pub fn on_reply(&mut self, reply: Reply) -> bool {
        match reply {
            Reply::State { mut state, gen, full } => {
                if gen < self.gen {
                    return false; // read before our latest change
                }
                if !full {
                    state.dnd = self.state.dnd;
                }
                if self.holding() {
                    state.brightness = self.state.brightness.or(state.brightness);
                }
                if !self.have_state {
                    self.bright_shown = state.brightness.unwrap_or(0.);
                }
                self.have_state = true;
                let changed = state != self.state;
                self.state = state;
                changed && self.open.is_some()
            }
            Reply::Wifi(list) => {
                self.wifi_nets = list;
                self.open.is_some()
            }
            Reply::WifiDone { ssid, error, need_password } => {
                self.wifi_busy = None;
                if need_password {
                    if let Some(net) = self.wifi_nets.iter().find(|n| n.ssid == ssid).cloned() {
                        self.entry = Some(Entry { net, text: String::new(), error });
                    }
                } else {
                    self.sub_error = error;
                    self.entry = None;
                }
                self.refresh(false);
                self.open.is_some()
            }
            Reply::BtDone { error } => {
                self.bt_busy = None;
                self.sub_error = error.map(|e| format!("Couldn't connect: {}", e.lines().last().unwrap_or("")));
                self.refresh(false);
                self.open.is_some()
            }
        }
    }

    // ---- animation ----

    pub fn animating(&self) -> bool {
        if (self.open_p - self.open_target).abs() > f32::EPSILON {
            return true;
        }
        if (self.sub_h - self.sub_target_h()).abs() > 0.3 || (self.sub.is_none() && self.sub_shown.is_some()) {
            return true;
        }
        if self.hover_amt.iter().any(|(h, v)| (*v - if Some(*h) == self.hover { 1. } else { 0. }).abs() > 0.001) {
            return true;
        }
        if TILES.iter().any(|t| (self.tile_on.get(t).copied().unwrap_or(0.) - if self.tile_state(*t).0 { 1. } else { 0. }).abs() > 0.001) {
            return true;
        }
        if self.drag.is_none() {
            if self.vol_target.is_some_and(|v| (self.vol_shown - v).abs() > 0.001) {
                return true;
            }
            if self.state.brightness.is_some_and(|b| (self.bright_shown - b).abs() > 0.001) {
                return true;
            }
        }
        false
    }

    /// Advances the animations to now. Returns true once the panel has finished collapsing.
    pub fn tick(&mut self) -> bool {
        let now = Instant::now();
        let dt = self.last_tick.map_or(1. / 60., |t| (now - t).as_secs_f32()).clamp(0.001, 0.05);
        self.last_tick = Some(now);

        self.open_p = approach(self.open_p, self.open_target, dt / OPEN_SECS);
        let target_h = self.sub_target_h();
        self.sub_h = smooth(self.sub_h, target_h, dt, 0.045);
        if self.sub.is_none() && self.sub_h < 0.5 {
            self.sub_shown = None;
            self.sub_h = 0.;
        }
        let hover = self.hover;
        if let Some(h) = hover {
            self.hover_amt.entry(h).or_insert(0.);
        }
        for (h, v) in self.hover_amt.iter_mut() {
            *v = approach(*v, if Some(*h) == hover { 1. } else { 0. }, dt / HOVER_SECS);
        }
        self.hover_amt.retain(|h, v| *v > 0. || Some(*h) == hover);
        for t in TILES {
            let target = if self.tile_state(t).0 { 1. } else { 0. };
            let v = self.tile_on.entry(t).or_insert(target);
            *v = approach(*v, target, dt / TOGGLE_SECS);
        }
        if self.drag.is_none() {
            if let Some(v) = self.vol_target {
                self.vol_shown = smooth(self.vol_shown, v, dt, 0.05);
            }
            if let Some(b) = self.state.brightness {
                self.bright_shown = smooth(self.bright_shown, b, dt, 0.05);
            }
        }
        if !self.animating() {
            self.last_tick = None;
        }
        self.open_target == 0. && self.open_p == 0.
    }

    fn sub_target_h(&self) -> f32 {
        self.sub.map_or(0., |s| self.sub_height(s))
    }

    // ---- input ----

    fn hit(&self, x: f64, y: f64) -> Option<(Rect, Hit)> {
        let (x, y) = (x as f32, y as f32);
        self.hits
            .iter()
            .rev()
            .find(|(r, _)| x >= r.left() && x < r.right() && y >= r.top() && y < r.bottom())
            .copied()
    }

    /// The header segment under the pointer (for the pill's hover highlight).
    pub fn header_hover(&self) -> Option<Seg> {
        match self.hover {
            Some(Hit::Header(s)) => Some(s),
            _ => None,
        }
    }

    pub fn motion(&mut self, x: f64, y: f64) -> Act {
        if let Some((slider, track)) = self.drag {
            self.set_slider(slider, track, x);
            return Act::Redraw;
        }
        let hover = self.hit(x, y).map(|(_, h)| h);
        if hover != self.hover {
            self.hover = hover;
            return Act::Redraw;
        }
        Act::None
    }

    pub fn leave(&mut self) -> Act {
        // The button release may never reach us once the pointer is elsewhere: end a drag here
        // (the slider keeps its last value) instead of sticking to the pointer afterwards.
        let ended = self.end_drag();
        if self.hover.take().is_some() || ended {
            return Act::Redraw;
        }
        Act::None
    }

    /// Whether a slider is being dragged (the whole popup then takes pointer input).
    pub fn dragging(&self) -> bool {
        self.drag.is_some()
    }

    /// Ends a slider drag without moving it (button released outside the panel).
    pub fn end_drag(&mut self) -> bool {
        self.pressed = None;
        self.drag.take().is_some()
    }

    pub fn press(&mut self, x: f64, y: f64) -> Act {
        let hit = self.hit(x, y);
        self.pressed = hit.map(|(_, h)| h);
        if let Some((rect, Hit::Slider(s))) = hit {
            self.drag_offset = 0.;
            if let Some(track) = self.tracks.get(&s) {
                let value = match s {
                    Slider::Volume => if self.muted { 0. } else { self.vol_shown },
                    Slider::Brightness => self.bright_shown,
                };
                let knob_x = track.left() + track.width() * value;
                if (knob_x - x as f32).abs() <= 14. {
                    self.drag_offset = knob_x - x as f32;
                }
            }
            self.drag = Some((s, rect));
            self.set_slider(s, rect, x);
            return Act::Redraw;
        }
        Act::None
    }

    pub fn release(&mut self, x: f64, y: f64) -> Act {
        if let Some((slider, track)) = self.drag.take() {
            self.set_slider(slider, track, x);
            return Act::Redraw;
        }
        let pressed = self.pressed.take();
        let Some((_, hit)) = self.hit(x, y) else { return Act::None };
        if pressed != Some(hit) {
            return Act::None;
        }
        self.click(hit)
    }

    pub fn scroll(&mut self, x: f64, y: f64, discrete: i32, absolute: f64) -> Act {
        let Some((_, hit)) = self.hit(x, y) else { return Act::None };
        let slider = match hit {
            Hit::Slider(s) => s,
            Hit::Mute => Slider::Volume,
            _ => return Act::None,
        };
        // Wheel clicks: 3 %; touchpads: continuous.
        let delta = if discrete != 0 { -discrete as f32 * 0.03 } else { -absolute as f32 * 0.004 };
        let cur = match slider {
            Slider::Volume => self.vol_target.unwrap_or(0.),
            Slider::Brightness => self.state.brightness.unwrap_or(0.),
        };
        self.apply_slider(slider, (cur + delta).clamp(0., 1.), true);
        Act::Redraw
    }

    pub fn key(&mut self, keysym: Keysym, utf8: Option<&str>) -> Act {
        if let Some(entry) = &mut self.entry {
            match keysym {
                Keysym::Escape => self.entry = None,
                Keysym::Return | Keysym::KP_Enter => return self.click(Hit::EntryConnect),
                Keysym::BackSpace => {
                    entry.text.pop();
                }
                _ => match utf8 {
                    Some(s) if !s.is_empty() && !s.chars().any(char::is_control) => entry.text.push_str(s),
                    _ => return Act::None,
                },
            }
            return Act::Redraw;
        }
        if keysym == Keysym::Escape {
            if self.sub.is_some() {
                self.sub = None;
                return Act::Redraw;
            }
            return Act::Close;
        }
        Act::None
    }

    fn set_slider(&mut self, slider: Slider, _grab: Rect, x: f64) {
        let Some(inner) = self.tracks.get(&slider).copied() else { return };
        let v = ((x as f32 + self.drag_offset - inner.left()) / inner.width()).clamp(0., 1.);
        self.apply_slider(slider, v, false);
    }

    fn apply_slider(&mut self, slider: Slider, v: f32, animate: bool) {
        self.hold_until = Instant::now() + Duration::from_millis(800);
        match slider {
            Slider::Volume => {
                self.vol_target = Some(v);
                if !animate {
                    self.vol_shown = v;
                }
                if self.muted {
                    self.muted = false;
                    self.run("mute", &["wpctl", "set-mute", "@DEFAULT_AUDIO_SINK@", "0"], false);
                }
                let arg = format!("{v:.3}");
                self.run("volume", &["wpctl", "set-volume", "@DEFAULT_AUDIO_SINK@", &arg], false);
            }
            Slider::Brightness => {
                let v = v.max(0.01);
                self.state.brightness = Some(v);
                if !animate {
                    self.bright_shown = v;
                }
                let arg = format!("{}%", (v * 100.).round() as u32);
                self.run("brightness", &["brightnessctl", "-q", "set", &arg], false);
            }
        }
    }

    /// Opens a submenu by name (tests and the command line).
    pub fn open_sub(&mut self, name: &str) {
        let sub = match name.trim() {
            "wifi" => Sub::Wifi,
            "bluetooth" => Sub::Bluetooth,
            "output" => Sub::Output,
            "profile" => Sub::Profile,
            "power" => Sub::Power,
            _ => return,
        };
        if self.sub != Some(sub) {
            self.toggle_sub(sub);
        }
    }

    fn toggle_sub(&mut self, sub: Sub) -> Act {
        self.sub_error = None;
        if self.sub == Some(sub) {
            self.sub = None;
        } else {
            if self.sub_shown != Some(sub) {
                self.sub_h = 0.; // a different submenu grows from nothing
            }
            self.sub = Some(sub);
            self.sub_shown = Some(sub);
            if sub != Sub::Wifi {
                self.entry = None;
            }
            match sub {
                Sub::Wifi => {
                    let _ = self.jobs.send(Job::ScanWifi);
                }
                Sub::Bluetooth | Sub::Output | Sub::Profile => self.refresh(false),
                Sub::Power => {}
            }
        }
        Act::Redraw
    }

    fn click(&mut self, hit: Hit) -> Act {
        match hit {
            Hit::Header(Seg::Layout) => Act::SwitchLayout,
            Hit::Header(_) => Act::Close,
            Hit::Mute => {
                self.muted = !self.muted;
                self.hold_until = Instant::now() + Duration::from_millis(800);
                self.run("mute", &["wpctl", "set-mute", "@DEFAULT_AUDIO_SINK@", if self.muted { "1" } else { "0" }], false);
                Act::Redraw
            }
            Hit::Slider(_) | Hit::Entry => Act::None,
            Hit::Arrow(sub) => self.toggle_sub(sub),
            Hit::Tile(Tile::Profile) => self.toggle_sub(Sub::Profile),
            Hit::Tile(t) => self.toggle(t),
            Hit::Row(sub, i) => self.row_click(sub, i),
            Hit::Link(sub) => Act::Spawn(
                match sub {
                    Sub::Output => "gnome-control-center sound",
                    Sub::Wifi => "gnome-control-center wifi",
                    Sub::Bluetooth => "gnome-control-center bluetooth",
                    Sub::Profile => "gnome-control-center power",
                    Sub::Power => "gnome-control-center",
                }
                .into(),
            ),
            Hit::EntryCancel => {
                self.entry = None;
                Act::Redraw
            }
            Hit::EntryConnect => {
                let Some(entry) = self.entry.take() else { return Act::None };
                if entry.text.is_empty() {
                    self.entry = Some(entry);
                    return Act::None;
                }
                self.wifi_busy = Some(entry.net.ssid.clone());
                let _ = self.jobs.send(Job::WifiConnect { net: entry.net, password: Some(entry.text) });
                Act::Redraw
            }
            Hit::Settings => Act::Spawn("lnome-settings".into()),
            Hit::Lock => Act::Spawn("lnome-lock".into()),
            Hit::Power => self.toggle_sub(Sub::Power),
        }
    }

    fn row_click(&mut self, sub: Sub, i: usize) -> Act {
        self.sub_error = None;
        match sub {
            Sub::Wifi => {
                let Some(net) = self.wifi_nets.get(i).cloned() else { return Act::None };
                if net.active || self.wifi_busy.is_some() {
                    return Act::None;
                }
                if net.secure && !net.saved {
                    self.entry = Some(Entry { net, text: String::new(), error: None });
                } else {
                    self.wifi_busy = Some(net.ssid.clone());
                    let _ = self.jobs.send(Job::WifiConnect { net, password: None });
                }
                Act::Redraw
            }
            Sub::Bluetooth => {
                let Some(dev) = self.state.bt_devices.get(i).cloned() else { return Act::None };
                if self.bt_busy.is_some() {
                    return Act::None;
                }
                self.bt_busy = Some(dev.path.clone());
                let _ = self.jobs.send(Job::BtConnect { path: dev.path, connect: !dev.connected });
                Act::Redraw
            }
            Sub::Profile => {
                let Some(p) = self.state.profiles.get(i).cloned() else { return Act::None };
                self.state.profile = Some(p.clone());
                self.run(
                    "profile",
                    &["busctl", "--system", "set-property", "net.hadess.PowerProfiles", "/net/hadess/PowerProfiles", "net.hadess.PowerProfiles", "ActiveProfile", "s", &p],
                    true,
                );
                Act::Redraw
            }
            Sub::Output => {
                let Some(sink) = self.state.sinks.get(i).cloned() else { return Act::None };
                for s in &mut self.state.sinks {
                    s.default = s.id == sink.id;
                }
                self.run("sink", &["wpctl", "set-default", &sink.id.to_string()], true);
                Act::Redraw
            }
            Sub::Power => {
                // Suspend at once; the others open lnome-dialogs' End Session dialog (60 s
                // countdown, apps with unsaved work).
                Act::Spawn(
                    match i {
                        0 => "systemctl suspend",
                        1 => "lnome-dialogs --end-session restart",
                        2 => "lnome-dialogs --end-session power-off",
                        _ => "lnome-dialogs --end-session log-out",
                    }
                    .into(),
                )
            }
        }
    }

    fn toggle(&mut self, t: Tile) -> Act {
        let adapter = self.state.bt_adapter.clone().unwrap_or_else(|| "/org/bluez/hci0".into());
        let bt = |on: bool| -> Vec<String> {
            ["busctl", "--system", "set-property", "org.bluez", &adapter, "org.bluez.Adapter1", "Powered", "b", if on { "true" } else { "false" }]
                .iter()
                .map(|s| s.to_string())
                .collect()
        };
        match t {
            Tile::Wifi => {
                let on = !self.state.wifi.unwrap_or(false);
                self.state.wifi = Some(on);
                self.run("wifi", &["nmcli", "radio", "wifi", if on { "on" } else { "off" }], true);
            }
            Tile::Bluetooth => {
                let on = !self.state.bluetooth.unwrap_or(false);
                self.state.bluetooth = Some(on);
                let args = bt(on);
                self.run("bluetooth", &args.iter().map(String::as_str).collect::<Vec<_>>(), true);
            }
            Tile::Airplane => {
                // On = every radio off.
                let on = !airplane(&self.state);
                self.state.wifi = self.state.wifi.map(|_| !on);
                self.state.bluetooth = self.state.bluetooth.map(|_| !on);
                self.run("wifi", &["nmcli", "radio", "all", if on { "off" } else { "on" }], true);
                if self.state.bluetooth.is_some() {
                    let args = bt(!on);
                    self.run("bluetooth", &args.iter().map(String::as_str).collect::<Vec<_>>(), true);
                }
            }
            Tile::Dark => {
                self.state.dark = !self.state.dark;
                let v = if self.state.dark { "prefer-dark" } else { "default" };
                self.run("dark", &["gsettings", "set", "org.gnome.desktop.interface", "color-scheme", v], true);
            }
            Tile::Dnd => {
                let on = !self.state.dnd.unwrap_or(false);
                self.state.dnd = Some(on);
                self.run("dnd", &["makoctl", "mode", if on { "-a" } else { "-r" }, "do-not-disturb"], false);
            }
            Tile::Profile => {}
        }
        Act::Redraw
    }

    // ---- what to show ----

    /// (on, enabled, title, subtitle, icon)
    fn tile_state(&self, t: Tile) -> (bool, bool, &'static str, String, String) {
        let st = &self.state;
        let onoff = |v: Option<bool>| match v {
            Some(true) => "On",
            Some(false) => "Off",
            None => "Unavailable",
        };
        match t {
            Tile::Wifi => {
                let connected = self.wifi_nets.iter().any(|n| n.active);
                let sub = match st.wifi {
                    None => "Unavailable",
                    Some(false) => "Off",
                    Some(true) if self.wifi_busy.is_some() => "Connecting…",
                    Some(true) if connected => "Connected",
                    Some(true) => "On",
                };
                (st.wifi == Some(true), st.wifi.is_some(), "Wi-Fi", sub.into(), "network-wireless-symbolic".into())
            }
            Tile::Bluetooth => {
                let n = st.bt_devices.iter().filter(|d| d.connected).count();
                let sub = match (st.bluetooth, n) {
                    (Some(true), 1) => "1 Connected".to_owned(),
                    (Some(true), n) if n > 1 => format!("{n} Connected"),
                    (v, _) => onoff(v).to_owned(),
                };
                (st.bluetooth == Some(true), st.bluetooth.is_some(), "Bluetooth", sub, "bluetooth-active-symbolic".into())
            }
            Tile::Airplane => {
                let on = airplane(st);
                (on, st.wifi.is_some() || st.bluetooth.is_some(), "Airplane Mode", if on { "On" } else { "Off" }.into(), "airplane-mode-symbolic".into())
            }
            Tile::Dark => (st.dark, true, "Dark Style", if st.dark { "On" } else { "Off" }.into(), "weather-clear-night-symbolic".into()),
            Tile::Profile => {
                let p = st.profile.as_deref();
                (
                    p.is_some_and(|p| p != "balanced"),
                    p.is_some(),
                    "Power Mode",
                    p.map_or("Unavailable".into(), |p| profile_name(p).into()),
                    profile_icon(p.unwrap_or("balanced")).into(),
                )
            }
            Tile::Dnd => (st.dnd == Some(true), st.dnd.is_some(), "Do Not Disturb", onoff(st.dnd).into(), "notifications-disabled-symbolic".into()),
        }
    }

    fn has_arrow(&self, slider: Slider) -> bool {
        slider == Slider::Volume && self.state.sinks.len() > 1
    }

    /// A submenu's title, icon and rows.
    fn sub_rows(&self, sub: Sub) -> (&'static str, String, Vec<Row>) {
        let mut rows = Vec::new();
        let item = |icon: &str, label: String, check: bool, hit: Hit| Row::Item { icon: icon.into(), label, check, lock: false, right: None, hit, danger: false };
        match sub {
            Sub::Output => {
                for (i, s) in self.state.sinks.iter().enumerate().take(MAX_ROWS) {
                    let icon = if s.name.contains("Headphone") || s.name.contains("Headset") { "audio-headphones-symbolic" } else { "audio-speakers-symbolic" };
                    rows.push(item(icon, s.name.clone(), s.default, Hit::Row(sub, i)));
                }
                rows.push(Row::Link("Sound Settings".into(), Hit::Link(sub)));
                ("Sound Output", "audio-speakers-symbolic".into(), rows)
            }
            Sub::Wifi => {
                if let Some(e) = &self.entry {
                    rows.push(Row::Note(format!("Password for “{}”", e.net.ssid), false));
                    rows.push(Row::Entry);
                    rows.push(Row::EntryButtons);
                    return ("Wi-Fi", "network-wireless-symbolic".into(), rows);
                }
                if self.state.wifi == Some(false) {
                    rows.push(Row::Note("Wi-Fi is off".into(), false));
                } else {
                    if self.wifi_nets.is_empty() {
                        rows.push(Row::Note("Looking for networks…".into(), false));
                    }
                    for (i, n) in self.wifi_nets.iter().enumerate().take(MAX_ROWS) {
                        let busy = self.wifi_busy.as_deref() == Some(n.ssid.as_str());
                        rows.push(Row::Item {
                            icon: signal_icon(n.signal).into(),
                            label: n.ssid.clone(),
                            check: n.active,
                            lock: n.secure,
                            right: busy.then(|| "Connecting…".into()),
                            hit: Hit::Row(sub, i),
                            danger: false,
                        });
                    }
                }
                if let Some(e) = &self.sub_error {
                    rows.push(Row::Note(e.clone(), true));
                }
                rows.push(Row::Link("All Networks / Wi-Fi Settings".into(), Hit::Link(sub)));
                ("Wi-Fi", "network-wireless-symbolic".into(), rows)
            }
            Sub::Bluetooth => {
                if self.state.bluetooth == Some(false) {
                    rows.push(Row::Note("Bluetooth is off".into(), false));
                } else if self.state.bt_devices.is_empty() {
                    rows.push(Row::Note("No paired devices".into(), false));
                } else {
                    for (i, d) in self.state.bt_devices.iter().enumerate().take(MAX_ROWS) {
                        let busy = self.bt_busy.as_deref() == Some(d.path.as_str());
                        let right = if busy {
                            Some(if d.connected { "Disconnecting…" } else { "Connecting…" }.into())
                        } else if d.connected {
                            Some("Connected".into())
                        } else {
                            None
                        };
                        rows.push(Row::Item {
                            icon: format!("{}-symbolic", if d.icon.is_empty() { "bluetooth-active" } else { &d.icon }),
                            label: d.name.clone(),
                            check: false,
                            lock: false,
                            right,
                            hit: Hit::Row(sub, i),
                            danger: false,
                        });
                    }
                }
                if let Some(e) = &self.sub_error {
                    rows.push(Row::Note(e.clone(), true));
                }
                rows.push(Row::Link("Bluetooth Settings".into(), Hit::Link(sub)));
                ("Bluetooth", "bluetooth-active-symbolic".into(), rows)
            }
            Sub::Profile => {
                for (i, p) in self.state.profiles.iter().enumerate() {
                    rows.push(item(profile_icon(p), profile_name(p).into(), self.state.profile.as_deref() == Some(p), Hit::Row(sub, i)));
                }
                rows.push(Row::Link("Power Settings".into(), Hit::Link(sub)));
                ("Power Mode", profile_icon(self.state.profile.as_deref().unwrap_or("balanced")).into(), rows)
            }
            Sub::Power => {
                let items = [
                    ("media-playback-pause-symbolic", "Suspend"),
                    ("system-reboot-symbolic", "Restart…"),
                    ("system-shutdown-symbolic", "Power Off…"),
                    ("system-log-out-symbolic", "Log Out…"),
                ];
                for (i, (icon, label)) in items.into_iter().enumerate() {
                    rows.push(Row::Item {
                        icon: icon.into(),
                        label: label.into(),
                        check: false,
                        lock: false,
                        right: None,
                        hit: Hit::Row(sub, i),
                        danger: false,
                    });
                }
                ("Power Off / Log Out", "system-shutdown-symbolic".into(), rows)
            }
        }
    }

    fn sub_height(&self, sub: Sub) -> f32 {
        let (_, _, rows) = self.sub_rows(sub);
        GAP + 2. * SUB_PAD + SUB_TITLE_H + rows.iter().map(Row::height).sum::<f32>()
    }

    // ---- drawing ----

    /// Draws the panel; `header` is the status pill's contents (see `Status::render_header`).
    /// Returns the pixmap and the panel's current outline (for the input region).
    pub fn draw(&mut self, scale: u32, header: Option<(Pixmap, Vec<(Rect, Seg)>)>) -> Option<(Pixmap, Rect)> {
        let pill_w = self.open.as_ref()?.pill_w;
        let s = scale as f32;
        let (pw, ph) = self.popup_size(pill_w);
        let (pw, ph) = (pw as f32, ph as f32);
        let mut pm = Pixmap::new((pw * s) as u32, (ph * s) as u32)?;
        let t = Transform::from_scale(s, s);
        let e = ease_out_cubic(self.open_p);

        let full_h = self.body_height().min(ph);
        let pill = rect(pw - pill_w, 0., pill_w, HEADER_H);
        let full = rect(0., 0., pw, full_h);
        let panel = lerp_rect(pill, full, e);
        let radius = HEADER_H / 2. + (22. - HEADER_H / 2.) * e;
        let path = rounded_rect(panel, radius);
        pm.fill_path(&path, &paint(Color::from_rgba8(38, 38, 44, 250)), FillRule::Winding, t, None);
        self.hits.clear();
        let alpha = ((e - 0.35) / 0.65).clamp(0., 1.);
        if e >= 1. {
            // Fully open: the body fits the panel, no clipping needed.
            self.draw_body(&mut pm, s, pw);
        } else if alpha > 0. {
            // Growing or shrinking: body into its own pixmap, clipped to the panel, faded.
            let mut body = Pixmap::new((pw * s) as u32, (ph * s) as u32)?;
            self.draw_body(&mut body, s, pw);
            if let Some(mut mask) = Mask::new(pm.width(), pm.height()) {
                mask.fill_path(&path, FillRule::Winding, true, t);
                let dy = ((1. - e) * -10. * s).round() as i32;
                pm.draw_pixmap(0, dy, body.as_ref(), &PixmapPaint { opacity: alpha, ..Default::default() }, Transform::identity(), Some(&mask));
            }
        }
        if alpha > 0. {
            let stroke = Stroke { width: 1., ..Default::default() };
            pm.stroke_path(&path, &paint(Color::from_rgba8(255, 255, 255, (18. * alpha) as u8)), &stroke, t, None);
        }
        if alpha < 0.3 || self.open_target == 0. {
            self.hits.clear(); // nothing clickable until it's visible, or once it's closing
        }

        // The pill's contents stay put: they are the header.
        if let Some((hpm, segs)) = header {
            let x = pw - hpm.width() as f32 / s;
            blit(&mut pm, &hpm, x, 0., s, 1.);
            for (r, seg) in segs {
                self.hits.push((rect(r.left() + x, r.top(), r.width(), r.height()), Hit::Header(seg)));
            }
        }
        Some((pm, panel))
    }

    /// The panel's height as `draw_body` lays it out.
    fn body_height(&self) -> f32 {
        let sliders = if self.state.brightness.is_some() { 2. } else { 1. };
        let sub = match self.sub_shown {
            Some(sub) if self.sub_h >= 0.5 => self.sub_h.min(self.sub_height(sub)),
            _ => 0.,
        };
        TOP + sliders * SLIDER_H + 8. + 3. * TILE_H + 2. * GAP + 14. + BUTTON + sub + PAD
    }

    fn hov(&self, h: Hit) -> f32 {
        smoothstep(self.hover_amt.get(&h).copied().unwrap_or(0.))
    }

    /// Draws everything below the header; returns the panel's current height.
    fn draw_body(&mut self, pm: &mut Pixmap, s: f32, pw: f32) -> f32 {
        let mut y = TOP;
        let sub_pos = self.sub_shown;
        let sub_h = self.sub_h;

        // Sliders.
        let vol_enabled = self.vol_target.is_some();
        let vicon = match (self.muted, self.vol_shown) {
            (true, _) => "audio-volume-muted-symbolic",
            (_, v) if v <= 0.005 => "audio-volume-muted-symbolic",
            (_, v) if v < 0.34 => "audio-volume-low-symbolic",
            (_, v) if v < 0.67 => "audio-volume-medium-symbolic",
            _ => "audio-volume-high-symbolic",
        };
        let vol = if self.muted { 0. } else { self.vol_shown };
        self.slider(pm, s, pw, y, vicon, vol, Slider::Volume, vol_enabled);
        y += SLIDER_H;
        if sub_pos == Some(Sub::Output) {
            y = self.draw_sub(pm, s, pw, y, Sub::Output, sub_h);
        }
        if self.state.brightness.is_some() {
            self.slider(pm, s, pw, y, "display-brightness-symbolic", self.bright_shown, Slider::Brightness, true);
            y += SLIDER_H;
        }
        y += 8.;

        // Tiles, two per row; a tile's submenu opens below its row.
        let tw = (pw - 2. * PAD - GAP) / 2.;
        for row in 0..3 {
            for col in 0..2 {
                let tile = TILES[row * 2 + col];
                let r = rect(PAD + col as f32 * (tw + GAP), y, tw, TILE_H);
                self.draw_tile(pm, s, r, tile);
            }
            y += TILE_H;
            let below = match row {
                0 => sub_pos.filter(|s| matches!(s, Sub::Wifi | Sub::Bluetooth)),
                2 => sub_pos.filter(|s| *s == Sub::Profile),
                _ => None,
            };
            if let Some(sub) = below {
                y = self.draw_sub(pm, s, pw, y, sub, sub_h);
            }
            if row < 2 {
                y += GAP;
            }
        }
        y += 14.;

        // Bottom row: Settings, Lock, Power (right aligned).
        let t = Transform::from_scale(s, s);
        let mut x = pw - PAD - BUTTON;
        for (hit, icon) in [(Hit::Power, "system-shutdown-symbolic"), (Hit::Lock, "system-lock-screen-symbolic"), (Hit::Settings, "emblem-system-symbolic")] {
            let r = rect(x, y, BUTTON, BUTTON);
            let on = hit == Hit::Power && self.sub == Some(Sub::Power);
            let c = if on { accent(255) } else { Color::from_rgba8(255, 255, 255, (26. + 34. * self.hov(hit)) as u8) };
            pm.fill_path(&rounded_rect(r, BUTTON / 2.), &paint(c), FillRule::Winding, t, None);
            icon_at(pm, &mut self.icons, icon, x + (BUTTON - 16.) / 2., y + (BUTTON - 16.) / 2., 16., s, 1.);
            self.hits.push((r, hit));
            x -= BUTTON + 8.;
        }
        y += BUTTON;
        if sub_pos == Some(Sub::Power) {
            y = self.draw_sub(pm, s, pw, y, Sub::Power, sub_h);
        }
        y + PAD
    }

    #[allow(clippy::too_many_arguments)]
    fn slider(&mut self, pm: &mut Pixmap, s: f32, pw: f32, y: f32, icon: &str, value: f32, which: Slider, enabled: bool) {
        let t = Transform::from_scale(s, s);
        let arrow = self.has_arrow(which);
        let row = rect(PAD, y, pw - 2. * PAD, SLIDER_H);
        // The icon is a button for the volume (mute).
        let ib = rect(PAD, y + (SLIDER_H - 34.) / 2., 34., 34.);
        if which == Slider::Volume && enabled {
            let h = self.hov(Hit::Mute);
            if h > 0. {
                pm.fill_path(&rounded_rect(ib, 17.), &paint(Color::from_rgba8(255, 255, 255, (30. * h) as u8)), FillRule::Winding, t, None);
            }
            self.hits.push((ib, Hit::Mute));
        }
        icon_at(pm, &mut self.icons, icon, ib.left() + 9., ib.top() + 9., 16., s, if enabled { 1. } else { 0.5 });

        let inner = slider_track(row, arrow);
        self.tracks.insert(which, inner);
        let dragging = self.drag.is_some_and(|(d, _)| d == which);
        let hover = self.hov(Hit::Slider(which)).max(if dragging { 1. } else { 0. });
        let bar_h = 6. + 2. * hover;
        let bar = rect(inner.left(), y + (SLIDER_H - bar_h) / 2., inner.width(), bar_h);
        pm.fill_path(&rounded_rect(bar, bar_h / 2.), &paint(Color::from_rgba8(255, 255, 255, 40)), FillRule::Winding, t, None);
        let fx = inner.left() + inner.width() * value.clamp(0., 1.);
        let fill = rect(inner.left(), bar.top(), (fx - inner.left()).max(bar_h), bar_h);
        let c = if enabled && !(which == Slider::Volume && self.muted) { accent(255) } else { Color::from_rgba8(255, 255, 255, 70) };
        pm.fill_path(&rounded_rect(fill, bar_h / 2.), &paint(c), FillRule::Winding, t, None);
        if enabled {
            let kr = 9. + 1.5 * hover;
            if hover > 0. {
                if let Some(halo) = tiny_skia::PathBuilder::from_circle(fx, y + SLIDER_H / 2., kr + 5.) {
                    pm.fill_path(&halo, &paint(Color::from_rgba8(255, 255, 255, (28. * hover) as u8)), FillRule::Winding, t, None);
                }
            }
            if let Some(knob) = tiny_skia::PathBuilder::from_circle(fx, y + SLIDER_H / 2., kr) {
                pm.fill_path(&knob, &paint(Color::from_rgba8(250, 250, 252, 255)), FillRule::Winding, t, None);
            }
            // The whole row right of the icon drags (the track is what set_slider maps to).
            let grab = Rect::from_ltrb(ib.right() + 2., y, inner.right() + 12., y + SLIDER_H).unwrap();
            self.hits.push((grab, Hit::Slider(which)));
        }
        if arrow {
            let ar = rect(row.right() - 34., y + (SLIDER_H - 34.) / 2., 34., 34.);
            let open = self.sub == Some(Sub::Output);
            let h = self.hov(Hit::Arrow(Sub::Output));
            let c = if open { Color::from_rgba8(255, 255, 255, (40. + 30. * h) as u8) } else { Color::from_rgba8(255, 255, 255, (30. * h) as u8) };
            pm.fill_path(&rounded_rect(ar, 17.), &paint(c), FillRule::Winding, t, None);
            icon_at(pm, &mut self.icons, if open { "go-down-symbolic" } else { "go-next-symbolic" }, ar.left() + 9., ar.top() + 9., 16., s, 1.);
            self.hits.push((ar, Hit::Arrow(Sub::Output)));
        }
    }

    fn draw_tile(&mut self, pm: &mut Pixmap, s: f32, r: Rect, tile: Tile) {
        let t = Transform::from_scale(s, s);
        let (_, enabled, title, subtitle, icon) = self.tile_state(tile);
        let on = smoothstep(self.tile_on.get(&tile).copied().unwrap_or(0.));
        let sub = match tile {
            Tile::Wifi => Some(Sub::Wifi),
            Tile::Bluetooth => Some(Sub::Bluetooth),
            _ => None,
        };
        let h = self.hov(Hit::Tile(tile));
        // Off: translucent white; on: the accent colour (lighter under the pointer).
        let off_a = if enabled { 26. + 26. * h } else { 12. };
        let lighten = 22. * h;
        let mix = |a: f32, b: f32| a + (b - a) * on;
        let c = Color::from_rgba8(
            mix(255., (ACCENT.0 as f32 + lighten).min(255.)) as u8,
            mix(255., (ACCENT.1 as f32 + lighten).min(255.)) as u8,
            mix(255., (ACCENT.2 as f32 + lighten).min(255.)) as u8,
            mix(off_a, 255.) as u8,
        );
        pm.fill_path(&rounded_rect(r, TILE_H / 2.), &paint(c), FillRule::Winding, t, None);

        let main_right = if sub.is_some() { r.right() - ARROW_W } else { r.right() };
        let main = Rect::from_ltrb(r.left(), r.top(), main_right, r.bottom()).unwrap();
        let alpha = if enabled { 1. } else { 0.45 };
        icon_at(pm, &mut self.icons, &icon, r.left() + 18., r.top() + (TILE_H - 18.) / 2., 18., s, alpha);
        let tx = r.left() + 48.;
        let max_w = main_right - tx - 6.;
        let a = (255. * alpha) as u8;
        text_at(pm, title, 13.5, [250, 250, 252, a], true, tx, r.top() + 9., max_w, s);
        text_at(pm, &subtitle, 12., [232, 232, 238, (a as f32 * 0.85) as u8], false, tx, r.top() + 29., max_w, s);
        if enabled {
            self.hits.push((main, Hit::Tile(tile)));
        }
        if let (Some(sub), true) = (sub, enabled) {
            let arrow = Rect::from_ltrb(main_right, r.top(), r.right(), r.bottom()).unwrap();
            let ha = self.hov(Hit::Arrow(sub));
            let open = self.sub == Some(sub);
            // A darker shade marks the arrow as its own button (as in GNOME); clipped to the tile.
            let shade = (30. * on + 24. * ha + if open { 22. } else { 0. }) as u8;
            if shade > 0 {
                let c = if on > 0.5 { Color::from_rgba8(0, 0, 0, shade) } else { Color::from_rgba8(255, 255, 255, shade) };
                pm.fill_path(&right_rounded(arrow, TILE_H / 2.), &paint(c), FillRule::Winding, t, None);
            }
            icon_at(pm, &mut self.icons, if open { "go-down-symbolic" } else { "go-next-symbolic" }, arrow.left() + (ARROW_W - 16.) / 2. - 3., r.top() + (TILE_H - 16.) / 2., 16., s, 1.);
            self.hits.push((arrow, Hit::Arrow(sub)));
        }
    }

    /// Draws submenu `sub` at `y`, `h` tall (animated); returns the y below it.
    fn draw_sub(&mut self, pm: &mut Pixmap, s: f32, pw: f32, y: f32, sub: Sub, h: f32) -> f32 {
        if h < 0.5 {
            return y;
        }
        let full = self.sub_height(sub);
        let (title, icon, rows) = self.sub_rows(sub);
        let Some(mut spm) = Pixmap::new((pw * s).ceil() as u32, (full * s).ceil() as u32) else { return y + h };
        let t = Transform::from_scale(s, s);
        let mut hits = Vec::new();
        let card = rect(PAD, GAP, pw - 2. * PAD, full - GAP);
        spm.fill_path(&rounded_rect(card, 18.), &paint(Color::from_rgba8(255, 255, 255, 14)), FillRule::Winding, t, None);

        // Title: icon in an accent circle, bold name.
        let cy = GAP + SUB_PAD + SUB_TITLE_H / 2.;
        if let Some(c) = tiny_skia::PathBuilder::from_circle(PAD + 26., cy, 15.) {
            spm.fill_path(&c, &paint(accent(255)), FillRule::Winding, t, None);
        }
        icon_at(&mut spm, &mut self.icons, &icon, PAD + 18., cy - 8., 16., s, 1.);
        text_at(&mut spm, title, 15., [250, 250, 252, 255], true, PAD + 50., cy - 11., pw - 2. * PAD - 60., s);

        let mut ry = GAP + SUB_PAD + SUB_TITLE_H;
        let row_x = PAD + 6.;
        let row_w = pw - 2. * PAD - 12.;
        for row in &rows {
            let rh = row.height();
            match row {
                Row::Item { icon, label, check, lock, right, hit, danger } => {
                    let r = rect(row_x, ry, row_w, rh);
                    let hv = self.hov(*hit);
                    if *danger {
                        spm.fill_path(&rounded_rect(r, 12.), &paint(Color::from_rgba8(192, 28, 40, 255)), FillRule::Winding, t, None);
                    } else if hv > 0. {
                        spm.fill_path(&rounded_rect(r, 12.), &paint(Color::from_rgba8(255, 255, 255, (30. * hv) as u8)), FillRule::Winding, t, None);
                    }
                    icon_at(&mut spm, &mut self.icons, icon, r.left() + 12., ry + (rh - 16.) / 2., 16., s, 1.);
                    let mut right_x = r.right() - 10.;
                    if *check {
                        right_x -= 16.;
                        icon_at(&mut spm, &mut self.icons, "object-select-symbolic", right_x, ry + (rh - 16.) / 2., 16., s, 1.);
                        right_x -= 8.;
                    }
                    if let Some(txt) = right {
                        if let Some(l) = text::cached(txt, 12., [210, 210, 218, 255], false, s) {
                            right_x -= l.width;
                            blit(&mut spm, &l.pixmap, right_x, ry + (rh - l.height) / 2., s, 1.);
                            right_x -= 8.;
                        }
                    }
                    if *lock {
                        right_x -= 14.;
                        icon_at(&mut spm, &mut self.icons, "network-wireless-encrypted-symbolic", right_x, ry + (rh - 14.) / 2., 14., s, 0.7);
                        right_x -= 6.;
                    }
                    text_at(&mut spm, label, 13.5, [245, 245, 248, 255], *check || *danger, r.left() + 40., ry + (rh - 20.) / 2., right_x - r.left() - 44., s);
                    hits.push((r, *hit));
                }
                Row::Note(txt, err) => {
                    let c = if *err { [255, 140, 140, 255] } else { [200, 200, 208, 255] };
                    text_at(&mut spm, txt, 13., c, false, row_x + 12., ry + (rh - 20.) / 2., row_w - 24., s);
                }
                Row::Link(txt, hit) => {
                    let r = rect(row_x, ry, row_w, rh);
                    let hv = self.hov(*hit);
                    if hv > 0. {
                        spm.fill_path(&rounded_rect(r, 12.), &paint(Color::from_rgba8(255, 255, 255, (30. * hv) as u8)), FillRule::Winding, t, None);
                    }
                    text_at(&mut spm, txt, 13., [220, 220, 228, 255], false, r.left() + 12., ry + (rh - 20.) / 2., row_w - 24., s);
                    hits.push((r, *hit));
                }
                Row::Entry => {
                    let r = rect(row_x + 6., ry + 3., row_w - 12., rh - 6.);
                    spm.fill_path(&rounded_rect(r, 10.), &paint(Color::from_rgba8(0, 0, 0, 90)), FillRule::Winding, t, None);
                    let stroke = Stroke { width: 2., ..Default::default() };
                    spm.stroke_path(&rounded_rect(r, 10.), &paint(accent(200)), &stroke, t, None);
                    let n = self.entry.as_ref().map_or(0, |e| e.text.chars().count());
                    let mut cx = r.left() + 12.;
                    if n > 0 {
                        let dots: String = "●".repeat(n.min(40));
                        if let Some(l) = text::cached(&dots, 11., [245, 245, 248, 255], false, s) {
                            blit(&mut spm, &l.pixmap, cx, r.top() + (r.height() - l.height) / 2., s, 1.);
                            cx += l.width + 2.;
                        }
                    }
                    let caret = rect(cx, r.top() + 9., 1.5, r.height() - 18.);
                    spm.fill_rect(caret, &paint(Color::from_rgba8(245, 245, 248, 255)), t, None);
                    if let Some(err) = self.entry.as_ref().and_then(|e| e.error.as_ref()) {
                        if let Some(l) = text::cached(err, 11.5, [255, 140, 140, 255], false, s) {
                            blit(&mut spm, &l.pixmap, r.right() - l.width - 10., r.top() + (r.height() - l.height) / 2., s, 1.);
                        }
                    }
                    hits.push((r, Hit::Entry));
                }
                Row::EntryButtons => {
                    let bw = (row_w - 12. - 8.) / 2.;
                    for (i, (label, hit)) in [("Cancel", Hit::EntryCancel), ("Connect", Hit::EntryConnect)].into_iter().enumerate() {
                        let r = rect(row_x + 6. + i as f32 * (bw + 8.), ry + 4., bw, rh - 8.);
                        let hv = self.hov(hit);
                        let c = if hit == Hit::EntryConnect { accent(255) } else { Color::from_rgba8(255, 255, 255, (30. + 30. * hv) as u8) };
                        spm.fill_path(&rounded_rect(r, r.height() / 2.), &paint(c), FillRule::Winding, t, None);
                        if let Some(l) = text::cached(label, 13., [250, 250, 252, 255], true, s) {
                            blit(&mut spm, &l.pixmap, r.left() + (r.width() - l.width) / 2., r.top() + (r.height() - l.height) / 2., s, 1.);
                        }
                        hits.push((r, hit));
                    }
                }
            }
            ry += rh;
        }

        // Only the part that has grown so far is shown (and clickable).
        let visible = h.min(full);
        if let Some(part) = IntRect::from_xywh(0, 0, spm.width(), ((visible * s).ceil() as u32).clamp(1, spm.height())).and_then(|r| spm.clone_rect(r)) {
            let fade = (visible / full).clamp(0., 1.);
            blit(pm, &part, 0., y, s, fade);
        }
        for (r, hit) in hits {
            if r.bottom() <= visible {
                self.hits.push((rect(r.left(), r.top() + y, r.width(), r.height()), hit));
            }
        }
        y + visible
    }
}

enum Row {
    Item { icon: String, label: String, check: bool, lock: bool, right: Option<String>, hit: Hit, danger: bool },
    Note(String, bool),
    Link(String, Hit),
    Entry,
    EntryButtons,
}

impl Row {
    fn height(&self) -> f32 {
        match self {
            Row::Note(..) => 32.,
            Row::Entry | Row::EntryButtons => 44.,
            _ => ROW_H,
        }
    }
}

// ---- small helpers ------------------------------------------------------------------------------

fn airplane(s: &QState) -> bool {
    (s.wifi.is_some() || s.bluetooth.is_some()) && s.wifi != Some(true) && s.bluetooth != Some(true)
}

fn profile_name(p: &str) -> &'static str {
    match p {
        "power-saver" => "Power Saver",
        "performance" => "Performance",
        _ => "Balanced",
    }
}

fn profile_icon(p: &str) -> &'static str {
    match p {
        "power-saver" => "power-profile-power-saver-symbolic",
        "performance" => "power-profile-performance-symbolic",
        _ => "power-profile-balanced-symbolic",
    }
}

fn signal_icon(signal: u8) -> &'static str {
    match signal {
        0..=19 => "network-wireless-signal-none-symbolic",
        20..=39 => "network-wireless-signal-weak-symbolic",
        40..=59 => "network-wireless-signal-ok-symbolic",
        60..=79 => "network-wireless-signal-good-symbolic",
        _ => "network-wireless-signal-excellent-symbolic",
    }
}

/// A rect with only its right corners rounded (the arrow half of a tile).
fn right_rounded(r: Rect, radius: f32) -> tiny_skia::Path {
    let rad = radius.min(r.width()).min(r.height() / 2.);
    let k = rad * 0.552_284_8;
    let (l, t, rt, b) = (r.left(), r.top(), r.right(), r.bottom());
    let mut pb = tiny_skia::PathBuilder::new();
    pb.move_to(l, t);
    pb.line_to(rt - rad, t);
    pb.cubic_to(rt - rad + k, t, rt, t + rad - k, rt, t + rad);
    pb.line_to(rt, b - rad);
    pb.cubic_to(rt, b - rad + k, rt - rad + k, b, rt - rad, b);
    pb.line_to(l, b);
    pb.close();
    pb.finish().unwrap()
}

/// The draggable track of a slider row.
fn slider_track(row: Rect, arrow: bool) -> Rect {
    let right = row.right() - if arrow { 46. } else { 12. };
    Rect::from_ltrb(row.left() + 46., row.top(), right, row.bottom()).unwrap()
}

fn rect(x: f32, y: f32, w: f32, h: f32) -> Rect {
    Rect::from_xywh(x, y, w.max(0.01), h.max(0.01)).unwrap()
}

fn lerp_rect(a: Rect, b: Rect, t: f32) -> Rect {
    let l = |x: f32, y: f32| x + (y - x) * t;
    Rect::from_ltrb(l(a.left(), b.left()), l(a.top(), b.top()), l(a.right(), b.right()), l(a.bottom(), b.bottom())).unwrap_or(b)
}

fn accent(a: u8) -> Color {
    Color::from_rgba8(ACCENT.0, ACCENT.1, ACCENT.2, a)
}

/// Linear approach of `v` to `target` by at most `step`.
fn approach(v: f32, target: f32, step: f32) -> f32 {
    if v < target {
        (v + step).min(target)
    } else {
        (v - step).max(target)
    }
}

/// Exponential approach (time constant `tau` seconds), snapping when close.
fn smooth(v: f32, target: f32, dt: f32, tau: f32) -> f32 {
    let n = v + (target - v) * (1. - (-dt / tau).exp());
    if (n - target).abs() < 0.002 * target.abs().max(1.) {
        target
    } else {
        n
    }
}

fn ease_out_cubic(p: f32) -> f32 {
    1. - (1. - p).powi(3)
}

fn smoothstep(x: f32) -> f32 {
    let x = x.clamp(0., 1.);
    x * x * (3. - 2. * x)
}

fn blit(pm: &mut Pixmap, src: &Pixmap, x: f32, y: f32, s: f32, opacity: f32) {
    pm.draw_pixmap(
        (x * s).round() as i32,
        (y * s).round() as i32,
        src.as_ref(),
        &PixmapPaint { opacity, ..Default::default() },
        Transform::identity(),
        None,
    );
}

#[allow(clippy::too_many_arguments)]
fn icon_at(pm: &mut Pixmap, icons: &mut IconCache, name: &str, x: f32, y: f32, size: f32, s: f32, alpha: f32) {
    let px = (size * s).round() as u32;
    if icons.get_symbolic(name, px).is_none() {
        // Unknown device icons and the like.
        if let Some(ic) = icons.get_symbolic("bluetooth-active-symbolic", px) {
            blit(pm, ic, x, y, s, alpha);
        }
        return;
    }
    if let Some(ic) = icons.get_symbolic(name, px) {
        blit(pm, ic, x, y, s, alpha);
    }
}

/// Text clipped to `max_w`.
#[allow(clippy::too_many_arguments)]
fn text_at(pm: &mut Pixmap, txt: &str, size: f32, rgba: [u8; 4], bold: bool, x: f32, y: f32, max_w: f32, s: f32) {
    let Some(l) = text::cached(txt, size, rgba, bold, s) else { return };
    let max = (max_w.max(1.) * s) as u32;
    if l.pixmap.width() <= max {
        blit(pm, &l.pixmap, x, y, s, 1.);
    } else if let Some(c) = IntRect::from_xywh(0, 0, max, l.pixmap.height()).and_then(|r| l.pixmap.clone_rect(r)) {
        blit(pm, &c, x, y, s, 1.);
    }
}

// ---- reading and changing the system (worker threads) ------------------------------------------

fn run_quiet(args: &[String]) {
    if let Err(e) = run_capture(&args.iter().map(String::as_str).collect::<Vec<_>>()) {
        warn!("quick settings: {}: {e}", args.first().map_or("", String::as_str));
    }
}

/// Runs a command; Ok(stdout) on success, Err(stderr or why it couldn't start).
fn run_capture(args: &[&str]) -> Result<String, String> {
    let out = Command::new(args[0])
        .args(&args[1..])
        .stdin(Stdio::null())
        .output()
        .map_err(|e| e.to_string())?;
    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    } else {
        let err = String::from_utf8_lossy(&out.stderr).trim().to_owned();
        Err(if err.is_empty() { format!("exit status {}", out.status) } else { err })
    }
}

fn read_state(full: bool) -> QState {
    let mut st = QState::default();

    // Backlight, straight from sysfs.
    if let Ok(mut dir) = std::fs::read_dir("/sys/class/backlight") {
        if let Some(Ok(d)) = dir.next() {
            let read = |f: &str| std::fs::read_to_string(d.path().join(f)).ok().and_then(|s| s.trim().parse::<f32>().ok());
            if let (Some(b), Some(m)) = (read("brightness"), read("max_brightness")) {
                if m > 0. {
                    st.brightness = Some((b / m).clamp(0., 1.));
                }
            }
        }
    }

    // Wi-Fi: is there a device at all, and is the radio on.
    let has_wifi = std::fs::read_dir("/sys/class/net").is_ok_and(|d| d.flatten().any(|e| e.path().join("wireless").exists()));
    if has_wifi {
        st.wifi = run_capture(&[
            "busctl", "--system", "get-property", "org.freedesktop.NetworkManager", "/org/freedesktop/NetworkManager", "org.freedesktop.NetworkManager", "WirelessEnabled",
        ])
        .ok()
        .map(|o| o.trim() == "b true");
    }

    // Bluetooth: adapter and paired devices in one call.
    if let Ok(out) = run_capture(&["busctl", "--system", "--json=short", "call", "org.bluez", "/", "org.freedesktop.DBus.ObjectManager", "GetManagedObjects"]) {
        if let Ok(v) = serde_json::from_str::<serde_json::Value>(&out) {
            if let Some(objs) = v["data"][0].as_object() {
                for (path, ifaces) in objs {
                    let prop = |iface: &str, name: &str| ifaces[iface][name]["data"].clone();
                    if ifaces.get("org.bluez.Adapter1").is_some() && st.bt_adapter.is_none() {
                        st.bt_adapter = Some(path.clone());
                        st.bluetooth = prop("org.bluez.Adapter1", "Powered").as_bool();
                    }
                    if ifaces.get("org.bluez.Device1").is_some() {
                        let paired = prop("org.bluez.Device1", "Paired").as_bool().unwrap_or(false);
                        let connected = prop("org.bluez.Device1", "Connected").as_bool().unwrap_or(false);
                        if paired || connected {
                            st.bt_devices.push(BtDev {
                                path: path.clone(),
                                name: prop("org.bluez.Device1", "Alias").as_str().unwrap_or("Device").to_owned(),
                                icon: prop("org.bluez.Device1", "Icon").as_str().unwrap_or("").to_owned(),
                                connected,
                            });
                        }
                    }
                }
                st.bt_devices.sort_by(|a, b| b.connected.cmp(&a.connected).then(a.name.cmp(&b.name)));
            }
        }
    }

    st.dark = run_capture(&["gsettings", "get", "org.gnome.desktop.interface", "color-scheme"]).is_ok_and(|o| o.contains("dark"));

    // power-profiles-daemon over D-Bus (powerprofilesctl is a ~300 ms Python start).
    if let Ok(out) = run_capture(&[
        "busctl", "--system", "--json=short", "get-property", "net.hadess.PowerProfiles", "/net/hadess/PowerProfiles", "net.hadess.PowerProfiles", "ActiveProfile", "Profiles",
    ]) {
        let mut lines = out.lines().filter_map(|l| serde_json::from_str::<serde_json::Value>(l).ok());
        st.profile = lines.next().and_then(|v| v["data"].as_str().map(str::to_owned));
        if let Some(v) = lines.next() {
            st.profiles = v["data"].as_array().into_iter().flatten().filter_map(|p| p["Profile"]["data"].as_str().map(str::to_owned)).collect();
        }
        st.profiles.sort_by_key(|p| ["power-saver", "balanced", "performance"].iter().position(|x| x == p).unwrap_or(9));
        if st.profiles.is_empty() && st.profile.is_some() {
            st.profiles = vec!["power-saver".into(), "balanced".into(), "performance".into()];
        }
    }

    if full {
        st.dnd = run_capture(&["makoctl", "mode"]).ok().map(|o| o.lines().any(|l| l.trim() == "do-not-disturb"));
    }

    if let Ok(out) = run_capture(&["wpctl", "status"]) {
        st.sinks = parse_sinks(&out);
    }
    st
}

/// The audio sinks from `wpctl status` (the "Sinks:" list of the Audio section).
fn parse_sinks(out: &str) -> Vec<Sink> {
    let mut sinks = Vec::new();
    let mut in_audio = false;
    let mut in_sinks = false;
    for line in out.lines() {
        if !line.is_empty() && !line.starts_with([' ', '│', '├', '└']) {
            in_audio = line.trim() == "Audio";
            in_sinks = false;
            continue;
        }
        if !in_audio {
            continue;
        }
        let clean = line.trim_start_matches([' ', '│', '├', '└', '─']).trim_end();
        if clean.ends_with(':') {
            in_sinks = clean == "Sinks:";
            continue;
        }
        if !in_sinks || clean.is_empty() {
            continue;
        }
        let default = clean.starts_with('*');
        let rest = clean.trim_start_matches(['*', ' ']);
        let Some((id, name)) = rest.split_once(". ") else { continue };
        let Ok(id) = id.trim().parse() else { continue };
        let name = name.split(" [").next().unwrap_or(name).trim().to_owned();
        sinks.push(Sink { id, name, default });
    }
    sinks
}

/// Splits an `nmcli -t` line on unescaped ':'.
fn nm_fields(line: &str) -> Vec<String> {
    let mut out = vec![String::new()];
    let mut chars = line.chars();
    while let Some(c) = chars.next() {
        match c {
            '\\' => {
                if let Some(n) = chars.next() {
                    out.last_mut().unwrap().push(n);
                }
            }
            ':' => out.push(String::new()),
            c => out.last_mut().unwrap().push(c),
        }
    }
    out
}

fn wifi_list() -> Vec<WifiNet> {
    let saved: HashSet<String> = run_capture(&["nmcli", "-t", "-f", "NAME,TYPE", "connection", "show"])
        .unwrap_or_default()
        .lines()
        .map(nm_fields)
        .filter(|f| f.get(1).is_some_and(|t| t == "802-11-wireless"))
        .map(|f| f[0].clone())
        .collect();
    let mut nets: Vec<WifiNet> = Vec::new();
    for f in run_capture(&["nmcli", "-t", "-f", "IN-USE,SSID,SIGNAL,SECURITY", "device", "wifi", "list", "--rescan", "no"])
        .unwrap_or_default()
        .lines()
        .map(nm_fields)
    {
        if f.len() < 4 || f[1].is_empty() {
            continue;
        }
        let net = WifiNet {
            active: f[0] == "*",
            ssid: f[1].clone(),
            signal: f[2].parse().unwrap_or(0),
            secure: !f[3].is_empty() && f[3] != "--",
            saved: saved.contains(&f[1]),
        };
        match nets.iter_mut().find(|n| n.ssid == net.ssid) {
            Some(n) => {
                n.active |= net.active;
                n.signal = n.signal.max(net.signal);
            }
            None => nets.push(net),
        }
    }
    nets.sort_by(|a, b| b.active.cmp(&a.active).then(b.saved.cmp(&a.saved)).then(b.signal.cmp(&a.signal)));
    nets
}

fn wifi_connect(net: WifiNet, password: Option<String>) -> Reply {
    let ssid = net.ssid.clone();
    info!("quick settings: connecting to {ssid:?}");
    let result = match (&password, net.saved) {
        (None, true) => run_capture(&["nmcli", "--wait", "30", "connection", "up", "id", &ssid]),
        // The password is on nmcli's command line while it runs, as with `nmcli device wifi
        // connect … password …` typed in a terminal.
        (Some(pw), _) => run_capture(&["nmcli", "--wait", "30", "device", "wifi", "connect", &ssid, "password", pw]),
        (None, false) => run_capture(&["nmcli", "--wait", "30", "device", "wifi", "connect", &ssid]),
    };
    match result {
        Ok(_) => Reply::WifiDone { ssid, error: None, need_password: false },
        Err(e) => {
            let secrets = e.contains("Secrets were required") || e.contains("802-11-wireless-security") || e.contains("password");
            if password.is_some() && !net.saved {
                // Don't keep a profile with a wrong password.
                let _ = run_capture(&["nmcli", "connection", "delete", "id", &ssid]);
            }
            if secrets || (password.is_some() && e.contains("activation failed")) {
                Reply::WifiDone { ssid, error: password.is_some().then(|| "Wrong password?".into()), need_password: true }
            } else {
                Reply::WifiDone { ssid, error: Some(format!("Couldn't connect: {}", e.lines().last().unwrap_or(""))), need_password: false }
            }
        }
    }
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
        assert!(!airplane(&QState::default()));
    }

    #[test]
    fn sinks() {
        let out = "PipeWire 'pipewire-0' [0.3.65]\n\nAudio\n ├─ Devices:\n │      43. HDA NVidia  [alsa]\n │  \n ├─ Sinks:\n │  *   51. Built-in Audio Analog Stereo        [vol: 0.98]\n │      60. HDMI Out [vol: 1.00]\n │  \n ├─ Sources:\n │  *   52. Mic [vol: 1.00]\n\nVideo\n ├─ Sinks:\n │      70. Nope\n";
        let s = parse_sinks(out);
        assert_eq!(s.len(), 2);
        assert_eq!((s[0].id, s[0].name.as_str(), s[0].default), (51, "Built-in Audio Analog Stereo", true));
        assert_eq!((s[1].id, s[1].default), (60, false));
    }

    #[test]
    fn animation_helpers() {
        assert_eq!(approach(0., 1., 0.3), 0.3);
        assert_eq!(approach(0.9, 1., 0.3), 1.);
        assert_eq!(smooth(0.999, 1., 0.016, 0.05), 1.);
    }
}
