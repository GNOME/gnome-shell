//! Icon theme lookup (freedesktop icon theme spec, simplified) and rasterizing to pixmaps.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use resvg::usvg;
use tiny_skia::{FilterQuality, Pixmap, PixmapPaint, Transform};
use tracing::{debug, info};

struct SubDir {
    path: String,
    size: u32,
    min: u32,
    max: u32,
    scalable: bool,
}

struct Theme {
    roots: Vec<PathBuf>,
    dirs: Vec<SubDir>,
    inherits: Vec<String>,
}

pub struct IconCache {
    bases: Vec<PathBuf>,
    /// Themes to search, in order (user theme, what it inherits, hicolor).
    chain: Vec<Theme>,
    cache: HashMap<(String, u32), Option<Pixmap>>,
}

impl IconCache {
    pub fn new() -> Self {
        let mut bases = Vec::new();
        if let Some(home) = std::env::var_os("HOME") {
            bases.push(Path::new(&home).join(".icons"));
        }
        bases.extend(crate::apps::data_dirs().into_iter().map(|d| d.join("icons")));

        let user_theme = user_icon_theme().unwrap_or_else(|| "Adwaita".into());
        info!("icon theme: {user_theme}");

        let mut chain = Vec::new();
        let mut queue = vec![user_theme];
        let mut seen = Vec::new();
        while let Some(name) = queue.pop() {
            if seen.contains(&name) {
                continue;
            }
            seen.push(name.clone());
            if let Some(theme) = load_theme(&bases, &name) {
                // Inherited themes are searched after this one, in the listed order.
                queue.extend(theme.inherits.iter().rev().cloned());
                chain.push(theme);
            }
        }
        if !seen.iter().any(|n| n == "hicolor") {
            chain.extend(load_theme(&bases, "hicolor"));
        }

        Self {
            bases,
            chain,
            cache: HashMap::new(),
        }
    }

    /// A symbolic icon (`*-symbolic`) recoloured to white, for drawing on dark backgrounds.
    pub fn get_symbolic(&mut self, name: &str, size: u32) -> Option<&Pixmap> {
        let key = (format!("{name}#white"), size);
        if !self.cache.contains_key(&key) {
            let tinted = self.get(name, size).cloned().map(|mut pm| {
                for px in pm.data_mut().chunks_exact_mut(4) {
                    // Premultiplied white keeps the shape (alpha) and drops the theme's colour.
                    let a = px[3];
                    px[0] = a;
                    px[1] = a;
                    px[2] = a;
                }
                pm
            });
            self.cache.insert(key.clone(), tinted);
        }
        self.cache.get(&key).and_then(Option::as_ref)
    }

    /// Returns the icon rendered as a `size`×`size` pixmap, or `None` if it can't be found.
    pub fn get(&mut self, name: &str, size: u32) -> Option<&Pixmap> {
        let key = (name.to_owned(), size);
        if !self.cache.contains_key(&key) {
            let pixmap = self.find(name, size).and_then(|p| {
                let pm = self.rasterize(&p, size);
                if pm.is_none() {
                    debug!("could not load icon {p:?}");
                }
                pm
            });
            self.cache.insert(key.clone(), pixmap);
        }
        self.cache.get(&key).and_then(Option::as_ref)
    }

    pub fn find_path(&self, name: &str, size: u32) -> Option<PathBuf> {
        self.find(name, size)
    }

    fn find(&self, name: &str, size: u32) -> Option<PathBuf> {
        if name.starts_with('/') {
            return Path::new(name).is_file().then(|| PathBuf::from(name));
        }
        let name = name
            .strip_suffix(".png")
            .or_else(|| name.strip_suffix(".svg"))
            .unwrap_or(name);

        for theme in &self.chain {
            let mut dirs: Vec<&SubDir> = theme.dirs.iter().collect();
            dirs.sort_by_key(|d| distance(d, size));
            for dir in dirs {
                for root in &theme.roots {
                    for ext in ["svg", "png"] {
                        let p = root.join(&dir.path).join(format!("{name}.{ext}"));
                        if p.is_file() {
                            return Some(p);
                        }
                    }
                }
            }
        }
        // Unthemed fallbacks.
        let mut extra: Vec<PathBuf> = self.bases.clone();
        extra.push("/usr/share/pixmaps".into());
        for dir in extra {
            for ext in ["svg", "png"] {
                let p = dir.join(format!("{name}.{ext}"));
                if p.is_file() {
                    return Some(p);
                }
            }
        }
        None
    }
}

fn distance(d: &SubDir, size: u32) -> u32 {
    if d.scalable && (d.min..=d.max).contains(&size) {
        return 0;
    }
    // Prefer larger bitmaps (downscaling looks better than upscaling).
    if d.size >= size {
        d.size - size
    } else {
        (size - d.size) * 2
    }
}

/// The icon theme GNOME uses; falls back to GTK's settings.ini.
fn user_icon_theme() -> Option<String> {
    if let Ok(out) = Command::new("gsettings")
        .args(["get", "org.gnome.desktop.interface", "icon-theme"])
        .output()
    {
        let s = String::from_utf8_lossy(&out.stdout).trim().trim_matches('\'').to_owned();
        if out.status.success() && !s.is_empty() {
            return Some(s);
        }
    }
    let home = std::env::var_os("HOME")?;
    let ini = fs::read_to_string(Path::new(&home).join(".config/gtk-3.0/settings.ini")).ok()?;
    ini.lines()
        .find_map(|l| l.trim().strip_prefix("gtk-icon-theme-name="))
        .map(|v| v.trim().to_owned())
}

fn load_theme(bases: &[PathBuf], name: &str) -> Option<Theme> {
    let roots: Vec<PathBuf> = bases.iter().map(|b| b.join(name)).filter(|p| p.is_dir()).collect();
    let index = roots.iter().find_map(|r| fs::read_to_string(r.join("index.theme")).ok())?;

    let mut sections: HashMap<String, HashMap<String, String>> = HashMap::new();
    let mut current = String::new();
    for line in index.lines() {
        let line = line.trim();
        if let Some(sec) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
            current = sec.to_owned();
        } else if let Some((k, v)) = line.split_once('=') {
            sections
                .entry(current.clone())
                .or_default()
                .insert(k.trim().to_owned(), v.trim().to_owned());
        }
    }
    let main = sections.get("Icon Theme")?;
    let list = |k: &str| -> Vec<String> {
        main.get(k)
            .map(|v| v.split(',').map(|s| s.trim().to_owned()).filter(|s| !s.is_empty()).collect())
            .unwrap_or_default()
    };
    let mut dir_names = list("Directories");
    dir_names.extend(list("ScaledDirectories"));

    let dirs = dir_names
        .into_iter()
        .filter_map(|path| {
            let sec = sections.get(&path)?;
            let num = |k: &str| sec.get(k).and_then(|v| v.parse::<u32>().ok());
            let size = num("Size")?;
            let scale = num("Scale").unwrap_or(1);
            let kind = sec.get("Type").map(String::as_str).unwrap_or("Threshold");
            Some(SubDir {
                size: size * scale,
                min: num("MinSize").unwrap_or(size) * scale,
                max: num("MaxSize").unwrap_or(size) * scale,
                scalable: kind == "Scalable",
                path,
            })
        })
        .collect();

    Some(Theme {
        roots,
        dirs,
        inherits: list("Inherits"),
    })
}

impl IconCache {
    fn rasterize(&self, path: &Path, size: u32) -> Option<Pixmap> {
        let data = fs::read(path).ok()?;
        let mut opt = usvg::Options::default();
        // Only icons drawn with <text> (rare, e.g. xterm's) need the font database.
        if data.windows(5).any(|w| w == b"<text") {
            opt.fontdb = crate::text::fonts();
        }
        let pm = rasterize(path, &data, &opt, size)?;
        // An icon that draws nothing counts as missing, so the fallback icon is used.
        pm.pixels().iter().any(|p| p.alpha() > 0).then_some(pm)
    }
}

fn rasterize(path: &Path, data: &[u8], opt: &usvg::Options, size: u32) -> Option<Pixmap> {
    let mut out = Pixmap::new(size, size)?;
    let is_svg = path
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("svg") || e.eq_ignore_ascii_case("svgz"));
    if is_svg {
        let tree = usvg::Tree::from_data(data, opt).ok()?;
        let (w, h) = (tree.size().width(), tree.size().height());
        let scale = size as f32 / w.max(h);
        let tx = (size as f32 - w * scale) / 2.;
        let ty = (size as f32 - h * scale) / 2.;
        resvg::render(&tree, Transform::from_row(scale, 0., 0., scale, tx, ty), &mut out.as_mut());
    } else {
        let src = Pixmap::decode_png(data).ok()?;
        let (w, h) = (src.width() as f32, src.height() as f32);
        let scale = size as f32 / w.max(h);
        let paint = PixmapPaint {
            quality: FilterQuality::Bicubic,
            ..Default::default()
        };
        let tx = (size as f32 - w * scale) / 2.;
        let ty = (size as f32 - h * scale) / 2.;
        out.draw_pixmap(0, 0, src.as_ref(), &paint, Transform::from_row(scale, 0., 0., scale, tx, ty), None);
    }
    Some(out)
}
