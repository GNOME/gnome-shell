//! The side dock: which apps it shows, what clicks do, and how it is drawn.

use std::collections::HashMap;
use std::fs;
use std::path::PathBuf;
use std::process::Command;

use niri_ipc::{Action, Event, Window};
use tiny_skia::{Color, FillRule, Paint, PathBuilder, Pixmap, PixmapPaint, Rect, Stroke, Transform};
use tracing::{info, warn};

use crate::apps::{exec_to_shell, AppDb};
use crate::icons::IconCache;
use crate::ipc;

// Geometry, in logical pixels.
pub const EDGE_GAP: u32 = 8; // between the screen edge and the panel
const PANEL_PAD: u32 = 6; // between the panel border and the cells
const MAX_CELL: u32 = 64;
const ICON_RATIO: f32 = 0.75; // icon size relative to its cell
pub const PANEL_W: u32 = MAX_CELL + 2 * PANEL_PAD;
pub const SURFACE_W: u32 = EDGE_GAP + PANEL_W;
const RADIUS: f32 = 18.;

#[derive(Debug, Clone)]
pub enum MenuAction {
    Focus(u64),
    Launch(String),
    TogglePin(String),
    Close(Vec<u64>),
}

#[derive(Debug)]
pub struct Item {
    /// Desktop file ID, or `app:<app_id>` / `win:<id>` for windows without a desktop entry.
    pub key: String,
    pub icon: Option<String>,
    pub exec: Option<String>,
    pub pinned: bool,
    /// Window IDs, sorted.
    pub windows: Vec<u64>,
    pub focused: bool,
}

pub struct Dock {
    pinned: Vec<String>,
    pinned_path: PathBuf,
    windows: HashMap<u64, Window>,
    focused: Option<u64>,
    pub items: Vec<Item>,
    apps: AppDb,
    icons: IconCache,
}

/// Where the panel and its cells are, for drawing and hit-testing.
pub struct Layout {
    pub panel: Rect,
    pub cell: f32,
    pub first_cell_y: f32,
}

impl Dock {
    pub fn new() -> Self {
        let apps = AppDb::load();
        let pinned_path = config_dir().join("dock-pinned");
        let pinned = load_or_import_pinned(&pinned_path, &apps);
        info!("pinned apps: {pinned:?}");
        let mut dock = Self {
            pinned,
            pinned_path,
            windows: HashMap::new(),
            focused: None,
            items: Vec::new(),
            apps,
            icons: IconCache::new(),
        };
        dock.rebuild();
        dock
    }

    /// Applies a compositor event. Returns whether the dock changed.
    pub fn on_event(&mut self, event: Event) -> bool {
        match event {
            Event::WindowsChanged { windows } => {
                self.focused = windows.iter().find(|w| w.is_focused).map(|w| w.id);
                self.windows = windows.into_iter().map(|w| (w.id, w)).collect();
            }
            Event::WindowOpenedOrChanged { window } => {
                if window.is_focused {
                    self.focused = Some(window.id);
                }
                self.windows.insert(window.id, window);
            }
            Event::WindowClosed { id } => {
                self.windows.remove(&id);
                if self.focused == Some(id) {
                    self.focused = None;
                }
            }
            Event::WindowFocusChanged { id } => self.focused = id,
            _ => return false,
        }
        self.rebuild();
        true
    }

    fn rebuild(&mut self) {
        let mut items: Vec<Item> = Vec::new();
        for id in &self.pinned {
            let Some(entry) = self.apps.get(id) else { continue };
            items.push(Item {
                key: entry.id.clone(),
                icon: entry.icon.clone(),
                exec: entry.exec.clone(),
                pinned: true,
                windows: Vec::new(),
                focused: false,
            });
        }

        let mut ids: Vec<u64> = self.windows.keys().copied().collect();
        ids.sort_unstable();
        for id in ids {
            let win = &self.windows[&id];
            let (key, icon, exec) = match win.app_id.as_deref() {
                Some(app_id) => match self.apps.find_for_app_id(app_id) {
                    Some(e) => (e.id.clone(), e.icon.clone(), e.exec.clone()),
                    // No desktop entry: still try an icon named after the app_id.
                    None => (format!("app:{app_id}"), Some(app_id.to_owned()), None),
                },
                None => (format!("win:{id}"), None, None),
            };
            let pos = match items.iter().position(|i| i.key == key) {
                Some(pos) => pos,
                None => {
                    items.push(Item {
                        key,
                        icon,
                        exec,
                        pinned: false,
                        windows: Vec::new(),
                        focused: false,
                    });
                    items.len() - 1
                }
            };
            items[pos].windows.push(id);
            if self.focused == Some(id) {
                items[pos].focused = true;
            }
        }
        self.items = items;
    }

    pub fn layout(&self, surface_h: u32) -> Layout {
        // +1: the "Show Apps" button below the apps.
        let n = (self.items.len() + 1) as f32;
        let avail = surface_h as f32 - 2. * EDGE_GAP as f32 - 2. * PANEL_PAD as f32;
        let cell = (avail / n).min(MAX_CELL as f32).max(16.);
        let panel_h = cell * n + 2. * PANEL_PAD as f32;
        let y = ((surface_h as f32 - panel_h) / 2.).max(0.);
        let panel = Rect::from_xywh(EDGE_GAP as f32, y, PANEL_W as f32, panel_h).unwrap();
        Layout {
            first_cell_y: y + PANEL_PAD as f32,
            cell,
            panel,
        }
    }

    /// Index of the item under a point (surface coordinates), if any.
    pub fn hit(&self, surface_h: u32, x: f64, y: f64) -> Option<usize> {
        let l = self.layout(surface_h);
        if x < l.panel.left() as f64 || x > l.panel.right() as f64 {
            return None;
        }
        let i = ((y - l.first_cell_y as f64) / l.cell as f64).floor();
        // `items.len()` is the "Show Apps" button (see `is_apps_button`).
        (i >= 0. && (i as usize) <= self.items.len()).then_some(i as usize)
    }

    /// Left click: launch the app, focus it, or cycle through its windows.
    pub fn activate(&self, index: usize) {
        let Some(item) = self.items.get(index) else { return };
        if item.windows.is_empty() {
            self.launch(index);
            return;
        }
        let target = match self.focused.and_then(|f| item.windows.iter().position(|&w| w == f)) {
            // Already focused: go to the app's next window.
            Some(pos) => item.windows[(pos + 1) % item.windows.len()],
            // Otherwise: the app's most recently used window.
            None => *item
                .windows
                .iter()
                .max_by_key(|id| {
                    self.windows[id].focus_timestamp.as_ref().map(|t| (t.secs, t.nanos))
                })
                .unwrap(),
        };
        if Some(target) != self.focused {
            ipc::action(Action::FocusWindow { id: target });
        }
    }

    /// Middle click (or click on a closed app): start a new instance.
    pub fn launch(&self, index: usize) {
        let Some(exec) = self.items.get(index).and_then(|i| i.exec.as_deref()) else { return };
        let command = exec_to_shell(exec);
        info!("launching: {command}");
        ipc::action(Action::SpawnSh { command });
    }

    /// Pins or unpins a desktop entry (saved to the dock-pinned file).
    fn toggle_pin(&mut self, key: &str) {
        if self.pinned.iter().any(|p| p == key) {
            self.pinned.retain(|p| p != key);
        } else {
            self.pinned.push(key.to_owned());
        }
        if let Err(err) = save_pinned(&self.pinned_path, &self.pinned) {
            warn!("could not save {:?}: {err}", self.pinned_path);
        }
        self.rebuild();
    }

    /// Right-click menu entries for an item. Each action carries what it needs, so the menu stays
    /// valid even if windows open or close while it is shown.
    pub fn menu_entries(&self, index: usize) -> Vec<(String, MenuAction)> {
        let Some(item) = self.items.get(index) else { return Vec::new() };
        let mut entries = Vec::new();
        if item.windows.len() > 1 {
            for &id in &item.windows {
                let title = self.windows[&id].title.clone().unwrap_or_else(|| "Window".into());
                let mut title: String = title.chars().take(48).collect();
                if Some(id) == self.focused {
                    title = format!("• {title}");
                }
                entries.push((title, MenuAction::Focus(id)));
            }
        }
        if let Some(exec) = &item.exec {
            entries.push(("New Window".into(), MenuAction::Launch(exec_to_shell(exec))));
        }
        if !item.key.contains(':') {
            let label = if item.pinned { "Unpin from Dock" } else { "Pin to Dock" };
            entries.push((label.into(), MenuAction::TogglePin(item.key.clone())));
        }
        match item.windows.len() {
            0 => {}
            1 => entries.push(("Close".into(), MenuAction::Close(item.windows.clone()))),
            n => entries.push((format!("Close {n} Windows"), MenuAction::Close(item.windows.clone()))),
        }
        entries
    }

    pub fn perform(&mut self, action: MenuAction) {
        match action {
            MenuAction::Focus(id) => ipc::action(Action::FocusWindow { id }),
            MenuAction::Launch(command) => {
                info!("launching: {command}");
                ipc::action(Action::SpawnSh { command });
            }
            MenuAction::TogglePin(key) => self.toggle_pin(&key),
            MenuAction::Close(ids) => {
                for id in ids {
                    ipc::action(Action::CloseWindow { id: Some(id) });
                }
            }
        }
    }

    /// Where an item's cell is, in surface coordinates (for placing its menu).
    pub fn cell_rect(&self, surface_h: u32, index: usize) -> Rect {
        let l = self.layout(surface_h);
        let y = l.first_cell_y + index as f32 * l.cell;
        Rect::from_xywh(l.panel.left(), y, l.panel.width(), l.cell).unwrap()
    }

    /// Draws the panel into `pm` (physical pixels), shifted left by `offset` logical pixels.
    pub fn draw(&mut self, pm: &mut Pixmap, scale: u32, surface_h: u32, offset: f32, hover: Option<usize>) {
        let s = scale as f32;
        let l = self.layout(surface_h);
        let t = Transform::from_scale(s, s).pre_translate(-offset, 0.);

        // Panel.
        let panel = rounded_rect(l.panel, RADIUS);
        pm.fill_path(&panel, &paint(Color::from_rgba8(24, 24, 28, 200)), FillRule::Winding, t, None);
        let stroke = Stroke {
            width: 1.,
            ..Default::default()
        };
        pm.stroke_path(&panel, &paint(Color::from_rgba8(255, 255, 255, 36)), &stroke, t, None);

        let icon_px = ((l.cell * ICON_RATIO) * s).round() as u32;
        for (i, item) in self.items.iter().enumerate() {
            let y = l.first_cell_y + i as f32 * l.cell;
            let cell = Rect::from_xywh(l.panel.left() + PANEL_PAD as f32, y, l.cell, l.cell).unwrap();

            let highlight = match (hover == Some(i), item.focused) {
                (true, _) => Some(56),
                (false, true) => Some(38),
                _ => None,
            };
            if let Some(a) = highlight {
                let r = cell.width() * 0.22;
                let bg = rounded_rect(inset(cell, 2.), r);
                pm.fill_path(&bg, &paint(Color::from_rgba8(255, 255, 255, a)), FillRule::Winding, t, None);
            }

            // Icon, centred in the cell, drawn at device resolution.
            let icon = item
                .icon
                .as_deref()
                .and_then(|n| self.icons.get(n, icon_px))
                .cloned()
                .or_else(|| self.icons.get("application-x-executable", icon_px).cloned());
            let ix = (l.panel.left() + PANEL_PAD as f32 + (l.cell - l.cell * ICON_RATIO) / 2. - offset) * s;
            let iy = (y + (l.cell - l.cell * ICON_RATIO) / 2.) * s;
            match icon {
                Some(icon) => pm.draw_pixmap(
                    ix.round() as i32,
                    iy.round() as i32,
                    icon.as_ref(),
                    &PixmapPaint::default(),
                    Transform::identity(),
                    None,
                ),
                None => {
                    let r = Rect::from_xywh(ix / s, iy / s, l.cell * ICON_RATIO, l.cell * ICON_RATIO).unwrap();
                    let p = rounded_rect(r, 8.);
                    let ts = Transform::from_scale(s, s);
                    pm.fill_path(&p, &paint(Color::from_rgba8(120, 120, 130, 255)), FillRule::Winding, ts, None);
                }
            }

            // One dot per open window (max 3), on the screen-edge side of the cell.
            let dots = item.windows.len().min(3);
            let dot_x = l.panel.left() + PANEL_PAD as f32 / 2.;
            let cy = y + l.cell / 2.;
            for d in 0..dots {
                let dy = (d as f32 - (dots as f32 - 1.) / 2.) * 7.;
                let color = if item.focused {
                    Color::from_rgba8(255, 255, 255, 255)
                } else {
                    Color::from_rgba8(255, 255, 255, 150)
                };
                if let Some(c) = PathBuilder::from_circle(dot_x, cy + dy, 2.) {
                    pm.fill_path(&c, &paint(color), FillRule::Winding, t, None);
                }
            }
        }

        // "Show Apps": a 3×3 grid of dots, like GNOME's.
        let i = self.items.len();
        let y = l.first_cell_y + i as f32 * l.cell;
        let cell = Rect::from_xywh(l.panel.left() + PANEL_PAD as f32, y, l.cell, l.cell).unwrap();
        if hover == Some(i) {
            let bg = rounded_rect(inset(cell, 2.), cell.width() * 0.22);
            pm.fill_path(&bg, &paint(Color::from_rgba8(255, 255, 255, 56)), FillRule::Winding, t, None);
        }
        let step = l.cell * 0.16;
        let (cx, cy) = (cell.left() + l.cell / 2., cell.top() + l.cell / 2.);
        for dx in [-1., 0., 1.] {
            for dy in [-1., 0., 1.] {
                if let Some(c) = PathBuilder::from_circle(cx + dx * step, cy + dy * step, l.cell * 0.045) {
                    pm.fill_path(&c, &paint(Color::from_rgba8(235, 235, 240, 230)), FillRule::Winding, t, None);
                }
            }
        }
    }

    pub fn is_apps_button(&self, index: usize) -> bool {
        index == self.items.len()
    }

    /// Apps for the app grid: everything shown in menus that can be launched.
    pub fn launchable_apps(&self) -> Vec<crate::appgrid::App> {
        self.apps
            .launchable()
            .map(|e| crate::appgrid::App {
                id: e.id.clone(),
                name: e.name.clone(),
                icon: e.icon.clone(),
                exec: exec_to_shell(e.exec.as_deref().unwrap_or_default()),
            })
            .collect()
    }
}

pub(crate) fn paint(color: Color) -> Paint<'static> {
    let mut p = Paint::default();
    p.set_color(color);
    p.anti_alias = true;
    p
}

fn inset(r: Rect, d: f32) -> Rect {
    Rect::from_ltrb(r.left() + d, r.top() + d, r.right() - d, r.bottom() - d).unwrap_or(r)
}

pub(crate) fn rounded_rect(r: Rect, radius: f32) -> tiny_skia::Path {
    let rad = radius.min(r.width() / 2.).min(r.height() / 2.);
    let (l, t, rt, b) = (r.left(), r.top(), r.right(), r.bottom());
    // Circle approximation constant for cubic Béziers.
    let k = rad * 0.552_284_8;
    let mut pb = PathBuilder::new();
    pb.move_to(l + rad, t);
    pb.line_to(rt - rad, t);
    pb.cubic_to(rt - rad + k, t, rt, t + rad - k, rt, t + rad);
    pb.line_to(rt, b - rad);
    pb.cubic_to(rt, b - rad + k, rt - rad + k, b, rt - rad, b);
    pb.line_to(l + rad, b);
    pb.cubic_to(l + rad - k, b, l, b - rad + k, l, b - rad);
    pb.line_to(l, t + rad);
    pb.cubic_to(l, t + rad - k, l + rad - k, t, l + rad, t);
    pb.close();
    pb.finish().unwrap()
}

fn config_dir() -> PathBuf {
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".config"));
    base.join("lnome")
}

/// Reads `~/.config/lnome/dock-pinned`; on first start, imports GNOME's dash favourites into it.
fn load_or_import_pinned(path: &PathBuf, apps: &AppDb) -> Vec<String> {
    if let Ok(text) = fs::read_to_string(path) {
        return text
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty() && !l.starts_with('#'))
            .map(|l| l.strip_suffix(".desktop").unwrap_or(l).to_owned())
            .collect();
    }
    let pinned: Vec<String> = Command::new("gsettings")
        .args(["get", "org.gnome.shell", "favorite-apps"])
        .output()
        .ok()
        .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
        .unwrap_or_default()
        .split('\'')
        .skip(1)
        .step_by(2)
        .map(|s| s.strip_suffix(".desktop").unwrap_or(s).to_owned())
        .filter(|id| apps.get(id).is_some())
        .collect();
    info!("first start: imported {} pinned apps from GNOME's favourites", pinned.len());
    if let Err(err) = save_pinned(path, &pinned) {
        warn!("could not write {path:?}: {err}");
    }
    pinned
}

fn save_pinned(path: &PathBuf, pinned: &[String]) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
    }
    let mut text = String::from(
        "# lnome dock: pinned apps, top to bottom, one desktop file ID per line.\n\
         # Right-click an app in the dock and choose Pin/Unpin to change it.\n",
    );
    for p in pinned {
        text.push_str(p);
        text.push('\n');
    }
    fs::write(path, text)
}
