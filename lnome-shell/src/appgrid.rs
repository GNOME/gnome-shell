//! The app grid ("Show Apps"): a full-screen overlay with a search field and a grid of installed
//! apps. Created when opened and destroyed when closed, so it costs nothing while hidden.
//!
//! Keys: type to search, arrows + Enter to launch, Escape to close.
//! Mouse: click an app to launch it, click empty space to close, scroll for more rows.

use std::collections::HashMap;

use smithay_client_toolkit::seat::keyboard::Keysym;
use smithay_client_toolkit::shell::wlr_layer::LayerSurface;
use tiny_skia::{Color, FillRule, Pixmap, PixmapPaint, Rect, Transform};

use crate::dock::{paint, rounded_rect};
use crate::icons::IconCache;
use crate::text::{self, Line};

const CELL_W: f32 = 132.;
const CELL_H: f32 = 124.;
const ICON: f32 = 64.;
const MAX_COLS: usize = 8;
const SEARCH_W: f32 = 440.;
const SEARCH_H: f32 = 40.;
const SEARCH_Y: f32 = 64.;
const GRID_Y: f32 = 140.;
const LABEL_CHARS: usize = 18;

pub struct App {
    pub id: String,
    pub name: String,
    pub icon: Option<String>,
    pub exec: String,
}

pub enum Outcome {
    Nothing,
    Redraw,
    Close,
    Launch(String),
}

pub struct AppGrid {
    pub layer: LayerSurface,
    pub configured: bool,
    pub width: u32,
    pub height: u32,
    apps: Vec<App>,
    query: String,
    /// Indices into `apps` that match the query, in display order.
    shown: Vec<usize>,
    /// Index into `shown`.
    selected: usize,
    /// Index into `shown`.
    pub hover: Option<usize>,
    /// First visible row.
    scroll: usize,
    labels: HashMap<(usize, u32), Line>,
    /// Cells from the last draw: (rect, index into `shown`).
    cells: Vec<(Rect, usize)>,
}

impl AppGrid {
    pub fn new(layer: LayerSurface, mut apps: Vec<App>) -> Self {
        apps.sort_by_key(|a| a.name.to_lowercase());
        let shown = (0..apps.len()).collect();
        Self {
            layer,
            configured: false,
            width: 0,
            height: 0,
            apps,
            query: String::new(),
            shown,
            selected: 0,
            hover: None,
            scroll: 0,
            labels: HashMap::new(),
            cells: Vec::new(),
        }
    }

    fn cols(&self) -> usize {
        (((self.width as f32 - 80.) / CELL_W).floor() as usize).clamp(1, MAX_COLS)
    }

    fn visible_rows(&self) -> usize {
        (((self.height as f32 - GRID_Y - 40.) / CELL_H).floor() as usize).max(1)
    }

    fn total_rows(&self) -> usize {
        self.shown.len().div_ceil(self.cols())
    }

    fn refilter(&mut self) {
        self.shown = filter(&self.apps, &self.query);
        self.selected = 0;
        self.scroll = 0;
        self.hover = None;
    }

    fn keep_selected_visible(&mut self) {
        let row = self.selected / self.cols();
        let rows = self.visible_rows();
        if row < self.scroll {
            self.scroll = row;
        } else if row >= self.scroll + rows {
            self.scroll = row + 1 - rows;
        }
    }

    pub fn key(&mut self, keysym: Keysym, utf8: Option<&str>) -> Outcome {
        let cols = self.cols();
        let n = self.shown.len();
        match keysym {
            Keysym::Escape => return Outcome::Close,
            Keysym::Return | Keysym::KP_Enter => return self.launch(self.selected),
            Keysym::BackSpace => {
                if self.query.pop().is_none() {
                    return Outcome::Nothing;
                }
                self.refilter();
            }
            Keysym::Right if n > 0 => self.selected = (self.selected + 1).min(n - 1),
            Keysym::Left => self.selected = self.selected.saturating_sub(1),
            Keysym::Down if n > 0 => self.selected = (self.selected + cols).min(n - 1),
            Keysym::Up => self.selected = self.selected.saturating_sub(cols),
            Keysym::Page_Down if n > 0 => self.selected = (self.selected + cols * self.visible_rows()).min(n - 1),
            Keysym::Page_Up => self.selected = self.selected.saturating_sub(cols * self.visible_rows()),
            _ => {
                let Some(t) = utf8.filter(|t| !t.is_empty() && t.chars().all(|c| !c.is_control())) else {
                    return Outcome::Nothing;
                };
                self.query.push_str(t);
                self.refilter();
            }
        }
        self.keep_selected_visible();
        Outcome::Redraw
    }

    pub fn launch(&self, shown_idx: usize) -> Outcome {
        match self.shown.get(shown_idx) {
            Some(&i) => Outcome::Launch(self.apps[i].exec.clone()),
            None => Outcome::Nothing,
        }
    }

    pub fn hit(&self, x: f64, y: f64) -> Option<usize> {
        self.cells
            .iter()
            .find(|(r, _)| x >= r.left() as f64 && x < r.right() as f64 && y >= r.top() as f64 && y < r.bottom() as f64)
            .map(|(_, i)| *i)
    }

    /// Scrolls by whole rows. Returns whether anything moved.
    pub fn scroll_rows(&mut self, down: bool) -> bool {
        let max = self.total_rows().saturating_sub(self.visible_rows());
        let new = if down { (self.scroll + 1).min(max) } else { self.scroll.saturating_sub(1) };
        std::mem::replace(&mut self.scroll, new) != new
    }

    pub fn draw(&mut self, scale: u32, icons: &mut IconCache) -> Option<Pixmap> {
        let s = scale as f32;
        let (w, h) = (self.width as f32, self.height as f32);
        let mut pm = Pixmap::new(self.width * scale, self.height * scale)?;
        let t = Transform::from_scale(s, s);
        pm.fill_rect(Rect::from_xywh(0., 0., w, h)?, &paint(Color::from_rgba8(12, 12, 16, 215)), t, None);

        // Search field.
        let sx = ((w - SEARCH_W) / 2.).round();
        let field = Rect::from_xywh(sx, SEARCH_Y, SEARCH_W, SEARCH_H)?;
        pm.fill_path(&rounded_rect(field, SEARCH_H / 2.), &paint(Color::from_rgba8(255, 255, 255, 30)), FillRule::Winding, t, None);
        let (label, color) = if self.query.is_empty() {
            ("Type to search apps".to_owned(), [170, 170, 180, 255])
        } else {
            (self.query.clone(), [245, 245, 250, 255])
        };
        if let Some(line) = text::render(&label, 15., color, false, s) {
            let tx = sx + 20.;
            let ty = SEARCH_Y + (SEARCH_H - line.height) / 2.;
            blit(&mut pm, &line.pixmap, tx, ty, s);
            // Caret after the typed text.
            let cx = if self.query.is_empty() { tx } else { tx + line.width + 2. };
            if let Some(caret) = Rect::from_xywh(cx, SEARCH_Y + 10., 1.5, SEARCH_H - 20.) {
                pm.fill_rect(caret, &paint(Color::from_rgba8(245, 245, 250, 220)), t, None);
            }
        }

        // Grid.
        self.cells.clear();
        let cols = self.cols();
        let rows = self.visible_rows();
        let gx = ((w - cols as f32 * CELL_W) / 2.).round();
        let icon_px = (ICON * s).round() as u32;
        let first = self.scroll * cols;
        let last = (first + rows * cols).min(self.shown.len());
        for k in first..last {
            let i = self.shown[k];
            let (row, col) = ((k - first) / cols, (k - first) % cols);
            let cell = Rect::from_xywh(gx + col as f32 * CELL_W, GRID_Y + row as f32 * CELL_H, CELL_W, CELL_H)?;
            let highlight = if Some(k) == self.hover {
                Some(36)
            } else if k == self.selected && !self.query.is_empty() {
                Some(28)
            } else {
                None
            };
            if let Some(a) = highlight {
                let r = Rect::from_xywh(cell.left() + 6., cell.top() + 4., CELL_W - 12., CELL_H - 8.)?;
                pm.fill_path(&rounded_rect(r, 16.), &paint(Color::from_rgba8(255, 255, 255, a)), FillRule::Winding, t, None);
            }
            let app = &self.apps[i];
            let icon = app
                .icon
                .as_deref()
                .and_then(|n| icons.get(n, icon_px).cloned())
                .or_else(|| icons.get("application-x-executable", icon_px).cloned());
            let ix = cell.left() + (CELL_W - ICON) / 2.;
            let iy = cell.top() + 14.;
            if let Some(icon) = icon {
                blit(&mut pm, &icon, ix, iy, s);
            }
            let key = (i, scale);
            if !self.labels.contains_key(&key) {
                let mut name: String = app.name.chars().take(LABEL_CHARS).collect();
                if app.name.chars().count() > LABEL_CHARS {
                    name.push('…');
                }
                if let Some(l) = text::render(&name, 12.5, [235, 235, 240, 255], false, s) {
                    self.labels.insert(key, l);
                }
            }
            if let Some(l) = self.labels.get(&key) {
                let lx = cell.left() + ((CELL_W - l.width) / 2.).max(4.);
                blit(&mut pm, &l.pixmap, lx, iy + ICON + 10., s);
            }
            self.cells.push((cell, k));
        }

        // Scroll position, when there is more than one screenful.
        let total = self.total_rows();
        if total > rows {
            let track_h = rows as f32 * CELL_H;
            let thumb_h = (track_h * rows as f32 / total as f32).max(24.);
            let y = GRID_Y + (track_h - thumb_h) * self.scroll as f32 / (total - rows) as f32;
            if let Some(r) = Rect::from_xywh(w - 18., y, 5., thumb_h) {
                pm.fill_path(&rounded_rect(r, 2.5), &paint(Color::from_rgba8(255, 255, 255, 90)), FillRule::Winding, t, None);
            }
        }
        if self.shown.is_empty() {
            if let Some(l) = text::render("No apps found", 15., [170, 170, 180, 255], false, s) {
                blit(&mut pm, &l.pixmap, (w - l.width) / 2., GRID_Y + 20., s);
            }
        }
        Some(pm)
    }
}

fn blit(pm: &mut Pixmap, src: &Pixmap, x: f32, y: f32, s: f32) {
    pm.draw_pixmap((x * s).round() as i32, (y * s).round() as i32, src.as_ref(), &PixmapPaint::default(), Transform::identity(), None);
}

/// Indices of the apps matching `query`: names starting with it (or with a word starting with
/// it) first, then names containing it, then matches on the desktop ID or command.
fn filter(apps: &[App], query: &str) -> Vec<usize> {
    let q = query.to_lowercase();
    let mut starts = Vec::new();
    let mut contains = Vec::new();
    let mut other = Vec::new();
    for (i, a) in apps.iter().enumerate() {
        let name = a.name.to_lowercase();
        if q.is_empty() || name.starts_with(&q) || name.split_whitespace().any(|w| w.starts_with(&q)) {
            starts.push(i);
        } else if name.contains(&q) {
            contains.push(i);
        } else if a.id.to_lowercase().contains(&q) || a.exec.to_lowercase().contains(&q) {
            other.push(i);
        }
    }
    starts.extend(contains);
    starts.extend(other);
    starts
}

#[cfg(test)]
mod tests {
    use super::*;

    fn app(id: &str, name: &str, exec: &str) -> App {
        App {
            id: id.into(),
            name: name.into(),
            icon: None,
            exec: exec.into(),
        }
    }

    #[test]
    fn search_order() {
        let apps = [
            app("org.gnome.Nautilus", "Files", "nautilus"),
            app("dev.forcedev.myterm", "FHI Terminal", "FHI"),
            app("firefox-esr", "Firefox ESR", "firefox-esr"),
            app("org.gnome.Terminal", "Terminal", "gnome-terminal"),
        ];
        // A word starting with the query counts as "starts with".
        assert_eq!(filter(&apps, "term"), [1, 3]);
        // Case-insensitive.
        assert_eq!(filter(&apps, "FI"), [0, 2]);
        // Only the command matches.
        assert_eq!(filter(&apps, "nautilus"), [0]);
        assert_eq!(filter(&apps, ""), [0, 1, 2, 3]);
    }
}
