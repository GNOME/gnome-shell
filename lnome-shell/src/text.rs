//! Text rendering for menus and widgets.
//!
//! Uses resvg's text layout (rustybuzz shaping + system fonts) by rendering a tiny SVG, so
//! lnome-shell needs no separate font stack. Fonts are indexed once, on first use.

use std::process::Command;
use std::sync::{Arc, OnceLock};

use resvg::usvg;
use tiny_skia::{Pixmap, Transform};

static FONTS: OnceLock<Arc<usvg::fontdb::Database>> = OnceLock::new();

/// The system font database (font files are memory-mapped, not read in full).
pub fn fonts() -> Arc<usvg::fontdb::Database> {
    FONTS
        .get_or_init(|| {
            let mut db = usvg::fontdb::Database::new();
            db.load_system_fonts();
            db.set_sans_serif_family(ui_font_family());
            Arc::new(db)
        })
        .clone()
}

/// GNOME's interface font family (`org.gnome.desktop.interface font-name`, e.g. "Noto Sans 10").
fn ui_font_family() -> String {
    let out = Command::new("gsettings")
        .args(["get", "org.gnome.desktop.interface", "font-name"])
        .output()
        .ok()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().trim_matches('\'').to_owned())
        .unwrap_or_default();
    // Drop the trailing size and any separator before it.
    let family = out
        .trim_end_matches(|c: char| c.is_ascii_digit() || c == '.')
        .trim_end_matches([' ', ','])
        .to_owned();
    if family.is_empty() {
        "Cantarell".into()
    } else {
        family
    }
}

fn escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

/// A rendered line of text.
#[derive(Clone)]
pub struct Line {
    pub pixmap: Pixmap,
    /// Width in logical pixels.
    pub width: f32,
    /// Height in logical pixels (the same for every line of a given size).
    pub height: f32,
}

/// Renders one line of text at `size` logical px, `scale` device pixels per logical pixel.
pub fn render(text: &str, size: f32, rgba: [u8; 4], bold: bool, scale: f32) -> Option<Line> {
    let height = (size * 1.5).ceil();
    let baseline = size * 1.1;
    let svg = format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="4000" height="{height}"><text x="0" y="{baseline}" font-family="sans-serif" font-size="{size}" font-weight="{w}" fill="rgb({r},{g},{b})" fill-opacity="{a}">{t}</text></svg>"#,
        w = if bold { 700 } else { 400 },
        r = rgba[0],
        g = rgba[1],
        b = rgba[2],
        a = rgba[3] as f32 / 255.,
        t = escape(text),
    );
    let opt = usvg::Options {
        fontdb: fonts(),
        ..Default::default()
    };
    let tree = usvg::Tree::from_str(&svg, &opt).ok()?;
    let width = tree.root().abs_bounding_box().right().max(1.).ceil();
    let mut pixmap = Pixmap::new((width * scale).ceil() as u32, (height * scale).ceil() as u32)?;
    resvg::render(&tree, Transform::from_scale(scale, scale), &mut pixmap.as_mut());
    Some(Line { pixmap, width, height })
}

type Key = (String, u32, [u8; 4], bool, u32);

thread_local! {
    static CACHE: std::cell::RefCell<std::collections::HashMap<Key, Option<std::rc::Rc<Line>>>> =
        Default::default();
}

/// Like [`render`], but remembers the result: laying out text costs about a millisecond per
/// line, too much to redo on every frame of an animation or slider drag.
pub fn cached(text: &str, size: f32, rgba: [u8; 4], bold: bool, scale: f32) -> Option<std::rc::Rc<Line>> {
    let key = (text.to_owned(), size.to_bits(), rgba, bold, scale.to_bits());
    CACHE.with(|c| {
        let mut c = c.borrow_mut();
        if let Some(hit) = c.get(&key) {
            return hit.clone();
        }
        if c.len() > 1500 {
            c.clear(); // clocks and percentages keep producing new strings
        }
        let line = render(text, size, rgba, bold, scale).map(std::rc::Rc::new);
        c.insert(key, line.clone());
        line
    })
}
