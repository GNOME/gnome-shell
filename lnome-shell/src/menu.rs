//! The dock's right-click menu: a list of text rows, drawn into an xdg_popup.

use smithay_client_toolkit::shell::xdg::popup::Popup;
use tiny_skia::{Color, FillRule, Pixmap, PixmapPaint, Rect, Stroke, Transform};

use crate::dock::{paint, rounded_rect, MenuAction};
use crate::text::{self, Line};

const ROW_H: f32 = 34.;
const PAD: f32 = 6.;
const TEXT_X: f32 = 14.;
const FONT: f32 = 13.5;
const MIN_W: f32 = 180.;

pub struct Menu {
    pub popup: Popup,
    rows: Vec<(Line, MenuAction)>,
    pub width: u32,
    pub height: u32,
    pub hover: Option<usize>,
    pub configured: bool,
}

/// Lays out the rows; returns the rendered rows and the menu size in logical pixels.
pub fn layout(entries: Vec<(String, MenuAction)>, scale: u32) -> (Vec<(Line, MenuAction)>, u32, u32) {
    let rows: Vec<(Line, MenuAction)> = entries
        .into_iter()
        .filter_map(|(label, action)| {
            text::render(&label, FONT, [235, 235, 240, 255], false, scale as f32).map(|l| (l, action))
        })
        .collect();
    let text_w = rows.iter().map(|(l, _)| l.width).fold(0., f32::max);
    let width = (text_w + 2. * TEXT_X + 2. * PAD).max(MIN_W).ceil() as u32;
    let height = (rows.len() as f32 * ROW_H + 2. * PAD).ceil() as u32;
    (rows, width, height)
}

impl Menu {
    pub fn new(popup: Popup, rows: Vec<(Line, MenuAction)>, width: u32, height: u32) -> Self {
        Self {
            popup,
            rows,
            width,
            height,
            hover: None,
            configured: false,
        }
    }

    pub fn hit(&self, x: f64, y: f64) -> Option<usize> {
        if x < PAD as f64 || x > (self.width as f32 - PAD) as f64 {
            return None;
        }
        let i = ((y - PAD as f64) / ROW_H as f64).floor();
        (i >= 0. && (i as usize) < self.rows.len()).then_some(i as usize)
    }

    pub fn action(&self, row: usize) -> Option<MenuAction> {
        self.rows.get(row).map(|(_, a)| a.clone())
    }

    pub fn draw(&self, scale: u32) -> Option<Pixmap> {
        let s = scale as f32;
        let mut pm = Pixmap::new(self.width * scale, self.height * scale)?;
        let t = Transform::from_scale(s, s);
        let bg = Rect::from_xywh(0.5, 0.5, self.width as f32 - 1., self.height as f32 - 1.)?;
        let bg = rounded_rect(bg, 12.);
        pm.fill_path(&bg, &paint(Color::from_rgba8(34, 34, 38, 245)), FillRule::Winding, t, None);
        let stroke = Stroke {
            width: 1.,
            ..Default::default()
        };
        pm.stroke_path(&bg, &paint(Color::from_rgba8(255, 255, 255, 40)), &stroke, t, None);

        for (i, (line, _)) in self.rows.iter().enumerate() {
            let y = PAD + i as f32 * ROW_H;
            if self.hover == Some(i) {
                let r = Rect::from_xywh(PAD, y, self.width as f32 - 2. * PAD, ROW_H)?;
                pm.fill_path(&rounded_rect(r, 8.), &paint(Color::from_rgba8(255, 255, 255, 34)), FillRule::Winding, t, None);
            }
            let ty = y + (ROW_H - line.height) / 2.;
            pm.draw_pixmap(
                ((PAD + TEXT_X) * s).round() as i32,
                (ty * s).round() as i32,
                line.pixmap.as_ref(),
                &PixmapPaint::default(),
                Transform::identity(),
                None,
            );
        }
        Some(pm)
    }
}
