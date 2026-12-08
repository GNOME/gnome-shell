//! lnome's lock screen (`lnome-shell --lock`), a separate process from the dock so a shell crash
//! can't unlock the session.
//!
//! Uses `ext-session-lock-v1`: once niri confirms the lock, nothing but these surfaces is shown
//! or gets input until we unlock, and if this process dies the session stays locked (start it
//! again from a TTY with `WAYLAND_DISPLAY=wayland-1 lnome-lock`).
//!
//! Looks like GNOME's: the wallpaper blurred and dimmed, the clock and date, the profile
//! picture (AccountsService, else `~/.face`) and name, and a password field with one dot per
//! typed character plus the count. No keyboard layout name. Every monitor shows it.
//!
//! `-f` / `--daemonize` returns only once the screen is locked (for `swayidle before-sleep`).

use std::collections::HashMap;
use std::fs;
use std::io::{Read, Write};
use std::os::fd::FromRawFd;
use std::path::PathBuf;
use std::process::Command;
use std::time::{Duration, Instant};

use smithay_client_toolkit::compositor::{CompositorHandler, CompositorState};
use smithay_client_toolkit::output::{OutputHandler, OutputState};
use smithay_client_toolkit::reexports::calloop::channel;
use smithay_client_toolkit::reexports::calloop::timer::{TimeoutAction, Timer};
use smithay_client_toolkit::reexports::calloop::EventLoop;
use smithay_client_toolkit::reexports::calloop_wayland_source::WaylandSource;
use smithay_client_toolkit::reexports::client::globals::registry_queue_init;
use smithay_client_toolkit::reexports::client::protocol::{wl_keyboard, wl_output, wl_seat, wl_shm, wl_surface};
use smithay_client_toolkit::reexports::client::{Connection, QueueHandle};
use smithay_client_toolkit::registry::{ProvidesRegistryState, RegistryState};
use smithay_client_toolkit::seat::keyboard::{KeyEvent, KeyboardHandler, Keysym, Modifiers};
use smithay_client_toolkit::seat::{Capability, SeatHandler, SeatState};
use smithay_client_toolkit::session_lock::{
    SessionLock, SessionLockHandler, SessionLockState, SessionLockSurface, SessionLockSurfaceConfigure,
};
use smithay_client_toolkit::shm::slot::SlotPool;
use smithay_client_toolkit::shm::{Shm, ShmHandler};
use smithay_client_toolkit::{
    delegate_compositor, delegate_keyboard, delegate_output, delegate_registry, delegate_seat,
    delegate_session_lock, delegate_shm, registry_handlers,
};
use tiny_skia::{
    Color, FillRule, FilterQuality, IntSize, Mask, PathBuilder, Pixmap, PixmapPaint, Rect, Transform,
};
use tracing::{debug, info, warn};

use crate::dock::{paint, rounded_rect};
use crate::text::{self, Line};
use crate::{pam, sources};

const AVATAR_R: f32 = 64.;
const FIELD_W: f32 = 320.;
const FIELD_H: f32 = 44.;
const DOT_R: f32 = 4.5;
const DOT_GAP: f32 = 15.;
const MAX_PASSWORD: usize = 1024;

#[derive(Clone, Copy, PartialEq)]
enum Status {
    Idle,
    Checking,
    Failed(Instant),
}

struct Surf {
    lock: SessionLockSurface,
    output: wl_output::WlOutput,
    width: u32,
    height: u32,
    scale: u32,
    /// Blurred, dimmed wallpaper at this size.
    bg: Option<Pixmap>,
    frame_pending: bool,
    dirty: bool,
}

struct Locker {
    conn: Connection,
    qh: QueueHandle<Self>,
    registry: RegistryState,
    seat: SeatState,
    outputs: OutputState,
    compositor: CompositorState,
    shm: Shm,
    pool: SlotPool,
    lock_state: SessionLockState,
    lock: Option<SessionLock>,
    locked: bool,
    surfaces: Vec<Surf>,
    keyboard: Option<wl_keyboard::WlKeyboard>,
    mods: Modifiers,
    password: String,
    status: Status,
    failures: u32,
    auth: std::sync::mpsc::Sender<Vec<u8>>,
    wallpaper: Option<Pixmap>,
    avatar: Option<Pixmap>,
    /// Avatar cropped to a circle, per scale.
    avatar_round: HashMap<u32, Pixmap>,
    name: String,
    texts: HashMap<String, Option<Line>>,
    /// Write end of the `--daemonize` pipe: one byte once locked.
    notify: Option<fs::File>,
    /// Tests: pretend this many characters were typed (display only).
    demo_len: Option<usize>,
    pictures_ready: bool,
    /// Tests: save the first frame as a PNG here (niri allows no screenshots while locked).
    snapshot: Option<PathBuf>,
    exit: bool,
}

/// Overwrites a String's bytes before freeing it.
fn wipe(s: &mut String) {
    // SAFETY: zero bytes are valid UTF-8.
    unsafe { s.as_bytes_mut().fill(0) };
    s.clear();
}

pub fn run(daemonize: bool) -> anyhow::Result<()> {
    let notify = if daemonize { Some(daemonize_now()?) } else { None };

    let conn = Connection::connect_to_env()?;
    let (globals, queue) = registry_queue_init(&conn)?;
    let qh: QueueHandle<Locker> = queue.handle();
    let mut event_loop: EventLoop<'static, Locker> = EventLoop::try_new()?;
    let handle = event_loop.handle();
    WaylandSource::new(conn.clone(), queue).insert(handle.clone()).map_err(|e| anyhow::anyhow!("{e}"))?;

    // Password checks run on a worker thread (pam_unix sleeps ~2 s after a wrong password).
    let (auth, requests) = std::sync::mpsc::channel::<Vec<u8>>();
    let (done_tx, done_rx) = channel::channel::<Result<(), String>>();
    std::thread::Builder::new().name("pam".into()).spawn(move || {
        while let Ok(pw) = requests.recv() {
            if done_tx.send(pam::authenticate(pw)).is_err() {
                break;
            }
        }
    })?;
    handle
        .insert_source(done_rx, |event, _, l: &mut Locker| {
            if let channel::Event::Msg(result) = event {
                l.auth_done(result);
            }
        })
        .map_err(|e| anyhow::anyhow!("{e}"))?;

    let shm = Shm::bind(&globals, &qh)?;
    let pool = SlotPool::new(1920 * 1080 * 4, &shm)?;
    let lock_state = SessionLockState::new(&globals, &qh);
    let mut l = Locker {
        conn: conn.clone(),
        qh: qh.clone(),
        registry: RegistryState::new(&globals),
        seat: SeatState::new(&globals, &qh),
        outputs: OutputState::new(&globals, &qh),
        compositor: CompositorState::bind(&globals, &qh)?,
        shm,
        pool,
        lock: None,
        lock_state,
        locked: false,
        surfaces: Vec::new(),
        keyboard: None,
        mods: Modifiers::default(),
        password: String::new(),
        status: Status::Idle,
        failures: 0,
        auth,
        wallpaper: None,
        avatar: None,
        avatar_round: HashMap::new(),
        name: pam::full_name().or_else(pam::user_name).unwrap_or_default(),
        texts: HashMap::new(),
        notify,
        demo_len: std::env::var("LNOME_LOCK_DEMO").ok().and_then(|v| v.parse().ok()),
        pictures_ready: false,
        snapshot: std::env::var_os("LNOME_LOCK_SNAPSHOT").map(PathBuf::from),
        exit: false,
    };
    l.lock = Some(l.lock_state.lock(&qh).map_err(|e| anyhow::anyhow!("session lock not supported: {e}"))?);
    info!("locking (PAM service: {})", pam::service());

    // Load the pictures on a thread, so locking itself isn't delayed; the lock surfaces stay
    // black (niri's default) until they're ready.
    let (pic_tx, pic_rx) = channel::channel::<(Option<Pixmap>, Option<Pixmap>)>();
    std::thread::Builder::new().name("lock-pictures".into()).spawn(move || {
        let t = Instant::now();
        let wallpaper = wallpaper_path().and_then(|p| load_image(&p));
        let avatar = avatar_path().and_then(|p| load_image(&p)).map(square);
        debug!("pictures loaded in {:?}", t.elapsed());
        let _ = pic_tx.send((wallpaper, avatar));
    })?;
    handle
        .insert_source(pic_rx, |event, _, l: &mut Locker| {
            if let channel::Event::Msg((wallpaper, avatar)) = event {
                l.wallpaper = wallpaper;
                l.avatar = avatar;
            }
            l.pictures_ready = true;
            l.redraw_all();
        })
        .map_err(|e| anyhow::anyhow!("{e}"))?;

    // Redraw when the minute changes.
    handle
        .insert_source(Timer::from_duration(Duration::from_secs(1)), |_, _, l: &mut Locker| {
            l.redraw_all();
            let (_, left) = sources::local_time("%S");
            TimeoutAction::ToDuration(Duration::from_secs(left.max(1) as u64))
        })
        .map_err(|e| anyhow::anyhow!("{e}"))?;

    while !l.exit {
        event_loop.dispatch(Duration::from_millis(500), &mut l)?;
        // A failure message goes away after a few seconds.
        if let Status::Failed(at) = l.status {
            if at.elapsed() > Duration::from_secs(4) {
                l.status = Status::Idle;
                l.redraw_all();
            }
        }
    }
    Ok(())
}

/// Forks; the parent waits until the child reports the screen locked, then exits.
fn daemonize_now() -> anyhow::Result<fs::File> {
    let mut fds = [0; 2];
    // SAFETY: pipe/fork before any threads or Wayland connection exist.
    unsafe {
        if libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC) != 0 {
            anyhow::bail!("pipe: {}", std::io::Error::last_os_error());
        }
        match libc::fork() {
            -1 => anyhow::bail!("fork: {}", std::io::Error::last_os_error()),
            0 => {
                libc::close(fds[0]);
                libc::setsid();
                Ok(fs::File::from_raw_fd(fds[1]))
            }
            _ => {
                libc::close(fds[1]);
                let mut r = fs::File::from_raw_fd(fds[0]);
                let mut b = [0u8; 1];
                let ok = matches!(r.read(&mut b), Ok(1));
                std::process::exit(if ok { 0 } else { 1 });
            }
        }
    }
}

// ---- pictures ---------------------------------------------------------------------------

fn wallpaper_path() -> Option<PathBuf> {
    let gs = |k: &str| {
        Command::new("gsettings")
            .args(["get", "org.gnome.desktop.background", k])
            .output()
            .ok()
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().trim_matches('\'').to_owned())
    };
    let dark = Command::new("gsettings")
        .args(["get", "org.gnome.desktop.interface", "color-scheme"])
        .output()
        .is_ok_and(|o| String::from_utf8_lossy(&o.stdout).contains("dark"));
    let uri = if dark { gs("picture-uri-dark").filter(|u| !u.is_empty()) } else { None }.or_else(|| gs("picture-uri"))?;
    file_uri_to_path(&uri)
}

/// `file:///a%20b.jpg` → `/a b.jpg`.
fn file_uri_to_path(uri: &str) -> Option<PathBuf> {
    let raw = uri.strip_prefix("file://")?.as_bytes();
    let mut out = Vec::with_capacity(raw.len());
    let mut i = 0;
    while i < raw.len() {
        if raw[i] == b'%' && i + 2 < raw.len() {
            if let Ok(b) = u8::from_str_radix(std::str::from_utf8(&raw[i + 1..i + 3]).ok()?, 16) {
                out.push(b);
                i += 3;
                continue;
            }
        }
        out.push(raw[i]);
        i += 1;
    }
    use std::os::unix::ffi::OsStringExt;
    Some(PathBuf::from(std::ffi::OsString::from_vec(out)))
}

/// The profile picture: AccountsService's (what GNOME shows), else `~/.face`.
fn avatar_path() -> Option<PathBuf> {
    let uid = unsafe { libc::getuid() };
    let from_accounts = Command::new("busctl")
        .args([
            "--system",
            "get-property",
            "org.freedesktop.Accounts",
            &format!("/org/freedesktop/Accounts/User{uid}"),
            "org.freedesktop.Accounts.User",
            "IconFile",
        ])
        .output()
        .ok()
        .and_then(|o| {
            let s = String::from_utf8_lossy(&o.stdout).into_owned();
            s.trim().strip_prefix("s ").map(|v| PathBuf::from(v.trim_matches('"')))
        })
        .filter(|p| p.is_file());
    from_accounts.or_else(|| {
        let face = PathBuf::from(std::env::var_os("HOME")?).join(".face");
        face.is_file().then_some(face)
    })
}

/// PNG or JPEG, by content.
fn load_image(path: &std::path::Path) -> Option<Pixmap> {
    let data = fs::read(path).ok()?;
    let img = if data.starts_with(b"\x89PNG") {
        Pixmap::decode_png(&data).ok()
    } else if data.starts_with(&[0xFF, 0xD8]) {
        use zune_jpeg::zune_core::colorspace::ColorSpace;
        use zune_jpeg::zune_core::options::DecoderOptions;
        let opts = DecoderOptions::default().jpeg_set_out_colorspace(ColorSpace::RGBA);
        let mut dec = zune_jpeg::JpegDecoder::new_with_options(&data[..], opts);
        let px = dec.decode().ok()?;
        let (w, h) = dec.dimensions()?;
        Pixmap::from_vec(px, IntSize::from_wh(w as u32, h as u32)?)
    } else {
        None
    };
    if img.is_none() {
        warn!("cannot read image {path:?}");
    }
    img
}

/// Centre square crop.
fn square(img: Pixmap) -> Pixmap {
    let (w, h) = (img.width(), img.height());
    let d = w.min(h);
    if w == h {
        return img;
    }
    let r = tiny_skia::IntRect::from_xywh(((w - d) / 2) as i32, ((h - d) / 2) as i32, d, d).unwrap();
    img.clone_rect(r).unwrap_or(img)
}

/// The wallpaper scaled to fill `w`×`h`, blurred and dimmed (GNOME's lock look). Blurring
/// happens at 1/8 size, so it's cheap even for 4K.
fn background(wallpaper: Option<&Pixmap>, w: u32, h: u32) -> Option<Pixmap> {
    let mut out = Pixmap::new(w, h)?;
    let Some(wp) = wallpaper else {
        out.fill(Color::from_rgba8(28, 28, 34, 255));
        return Some(out);
    };
    const DOWN: u32 = 8;
    let (sw, sh) = (w.div_ceil(DOWN).max(1), h.div_ceil(DOWN).max(1));
    let mut small = Pixmap::new(sw, sh)?;
    let k = (sw as f32 / wp.width() as f32).max(sh as f32 / wp.height() as f32);
    let (dx, dy) = ((sw as f32 - wp.width() as f32 * k) / 2., (sh as f32 - wp.height() as f32 * k) / 2.);
    let paint = PixmapPaint {
        quality: FilterQuality::Bilinear,
        ..PixmapPaint::default()
    };
    small.draw_pixmap(0, 0, wp.as_ref(), &paint, Transform::from_row(k, 0., 0., k, dx, dy), None);
    for _ in 0..3 {
        box_blur(&mut small, 3);
    }
    let up = w as f32 / sw as f32;
    let uph = h as f32 / sh as f32;
    out.draw_pixmap(0, 0, small.as_ref(), &paint, Transform::from_scale(up.max(uph), up.max(uph)), None);
    out.fill_rect(
        Rect::from_xywh(0., 0., w as f32, h as f32)?,
        &paint_color(Color::from_rgba8(0, 0, 0, 100)),
        Transform::identity(),
        None,
    );
    Some(out)
}

fn paint_color(c: Color) -> tiny_skia::Paint<'static> {
    paint(c)
}

/// Separable box blur, radius `r`, on premultiplied RGBA.
fn box_blur(pm: &mut Pixmap, r: usize) {
    let (w, h) = (pm.width() as usize, pm.height() as usize);
    let src = pm.data().to_vec();
    let mut tmp = vec![0u8; src.len()];
    let pass = |src: &[u8], dst: &mut [u8], horizontal: bool| {
        let (n, m) = if horizontal { (h, w) } else { (w, h) };
        for line in 0..n {
            for i in 0..m {
                let mut acc = [0u32; 4];
                let lo = i.saturating_sub(r);
                let hi = (i + r).min(m - 1);
                for j in lo..=hi {
                    let idx = if horizontal { line * w + j } else { j * w + line } * 4;
                    for c in 0..4 {
                        acc[c] += src[idx + c] as u32;
                    }
                }
                let cnt = (hi - lo + 1) as u32;
                let idx = if horizontal { line * w + i } else { i * w + line } * 4;
                for c in 0..4 {
                    dst[idx + c] = (acc[c] / cnt) as u8;
                }
            }
        }
    };
    pass(&src, &mut tmp, true);
    pass(&tmp, pm.data_mut(), false);
}

// ---- state ------------------------------------------------------------------------------

impl Locker {
    fn add_surface(&mut self, output: wl_output::WlOutput) {
        let Some(lock) = &self.lock else { return };
        if self.surfaces.iter().any(|s| s.output == output) {
            return;
        }
        let scale = self.outputs.info(&output).map_or(1, |i| i.scale_factor.max(1) as u32);
        let surface = self.compositor.create_surface(&self.qh);
        let lock = lock.create_lock_surface(surface, &output, &self.qh);
        self.surfaces.push(Surf {
            lock,
            output,
            width: 0,
            height: 0,
            scale,
            bg: None,
            frame_pending: false,
            dirty: false,
        });
    }

    fn auth_done(&mut self, result: Result<(), String>) {
        match result {
            Ok(()) => {
                info!("unlocked");
                if let Some(lock) = self.lock.take() {
                    lock.unlock();
                }
                let _ = self.conn.roundtrip();
                self.exit = true;
            }
            Err(msg) => {
                self.failures += 1;
                info!("wrong password ({msg}), {} so far", self.failures);
                self.status = Status::Failed(Instant::now());
                self.redraw_all();
            }
        }
    }

    fn key(&mut self, ev: &KeyEvent) {
        if self.status == Status::Checking {
            return;
        }
        if let Status::Failed(_) = self.status {
            self.status = Status::Idle;
        }
        self.demo_len = None;
        match ev.keysym {
            Keysym::Return | Keysym::KP_Enter => {
                if self.password.is_empty() {
                    return;
                }
                let pw = std::mem::take(&mut self.password).into_bytes();
                self.status = Status::Checking;
                if self.auth.send(pw).is_err() {
                    self.status = Status::Failed(Instant::now());
                }
            }
            Keysym::BackSpace => {
                if self.mods.ctrl {
                    wipe(&mut self.password);
                } else {
                    self.password.pop();
                }
            }
            Keysym::Escape => wipe(&mut self.password),
            Keysym::u | Keysym::U if self.mods.ctrl => wipe(&mut self.password),
            _ => {
                let Some(t) = ev.utf8.as_deref() else { return };
                if self.mods.ctrl || t.is_empty() || t.chars().any(char::is_control) {
                    return;
                }
                if self.password.chars().count() + t.chars().count() <= MAX_PASSWORD {
                    self.password.push_str(t);
                }
            }
        }
        self.redraw_all();
    }

    fn redraw_all(&mut self) {
        for i in 0..self.surfaces.len() {
            self.draw(i);
        }
    }

    fn text(&mut self, s: &str, size: f32, rgba: [u8; 4], bold: bool, scale: u32) -> Option<Line> {
        let key = format!("{s}|{size}|{rgba:?}|{bold}|{scale}");
        if self.texts.len() > 64 {
            self.texts.clear();
        }
        self.texts.entry(key).or_insert_with(|| text::render(s, size, rgba, bold, scale as f32)).clone()
    }

    fn round_avatar(&mut self, scale: u32) -> Option<Pixmap> {
        if let Some(p) = self.avatar_round.get(&scale) {
            return Some(p.clone());
        }
        let src = self.avatar.as_ref()?;
        let d = (AVATAR_R * 2. * scale as f32).round() as u32;
        let mut pm = Pixmap::new(d, d)?;
        let k = d as f32 / src.width() as f32;
        let paint = PixmapPaint {
            quality: FilterQuality::Bicubic,
            ..PixmapPaint::default()
        };
        pm.draw_pixmap(0, 0, src.as_ref(), &paint, Transform::from_scale(k, k), None);
        let mut mask = Mask::new(d, d)?;
        let circle = PathBuilder::from_circle(d as f32 / 2., d as f32 / 2., d as f32 / 2.)?;
        mask.fill_path(&circle, FillRule::Winding, true, Transform::identity());
        pm.apply_mask(&mask);
        self.avatar_round.insert(scale, pm.clone());
        Some(pm)
    }

    fn draw(&mut self, i: usize) {
        let (w, h, s) = {
            let surf = &mut self.surfaces[i];
            if surf.width == 0 || surf.height == 0 || !self.pictures_ready {
                return;
            }
            if surf.frame_pending {
                surf.dirty = true;
                return;
            }
            (surf.width, surf.height, surf.scale)
        };
        let (pw, ph) = (w * s, h * s);
        if self.surfaces[i].bg.as_ref().is_none_or(|b| b.width() != pw || b.height() != ph) {
            let t = Instant::now();
            self.surfaces[i].bg = background(self.wallpaper.as_ref(), pw, ph);
            debug!("lock background {pw}x{ph} in {:?}", t.elapsed());
        }
        let Some(mut pm) = self.surfaces[i].bg.clone() else { return };
        let sf = s as f32;
        let t = Transform::from_scale(sf, sf);
        let (wf, hf) = (w as f32, h as f32);
        let cx = wf / 2.;

        // Clock and date.
        let (time, _) = sources::local_time("%H:%M");
        let (date, _) = sources::local_time("%A, %e %B");
        let date = date.split_whitespace().collect::<Vec<_>>().join(" ");
        let top = (hf * 0.1).max(40.);
        let mut y = top;
        if let Some(l) = self.text(&time, 84., [255, 255, 255, 255], true, s) {
            blit(&mut pm, &l.pixmap, cx - l.width / 2., y, sf);
            y += l.height + 4.;
        }
        if let Some(l) = self.text(&date, 20., [235, 235, 240, 255], false, s) {
            blit(&mut pm, &l.pixmap, cx - l.width / 2., y, sf);
        }

        // Avatar and name.
        let ay = (hf * 0.5 - AVATAR_R - 40.).max(y + 60.);
        match self.round_avatar(s) {
            Some(a) => {
                pm.draw_pixmap(
                    ((cx - AVATAR_R) * sf).round() as i32,
                    (ay * sf).round() as i32,
                    a.as_ref(),
                    &PixmapPaint::default(),
                    Transform::identity(),
                    None,
                );
            }
            None => {
                if let Some(c) = PathBuilder::from_circle(cx, ay + AVATAR_R, AVATAR_R) {
                    pm.fill_path(&c, &paint(Color::from_rgba8(120, 120, 135, 255)), FillRule::Winding, t, None);
                }
                let initial: String = self.name.chars().next().map(|c| c.to_uppercase().collect()).unwrap_or_default();
                if let Some(l) = self.text(&initial, 56., [255, 255, 255, 255], true, s) {
                    blit(&mut pm, &l.pixmap, cx - l.width / 2., ay + AVATAR_R - l.height / 2., sf);
                }
            }
        }
        let mut y = ay + AVATAR_R * 2. + 16.;
        let name = self.name.clone();
        if let Some(l) = self.text(&name, 22., [255, 255, 255, 255], true, s) {
            blit(&mut pm, &l.pixmap, cx - l.width / 2., y, sf);
            y += l.height + 18.;
        }

        // Password field: one dot per character, and the count.
        let field = Rect::from_xywh(cx - FIELD_W / 2., y, FIELD_W, FIELD_H).unwrap();
        let failed = matches!(self.status, Status::Failed(_));
        let fill = if failed { Color::from_rgba8(224, 27, 36, 70) } else { Color::from_rgba8(255, 255, 255, 46) };
        pm.fill_path(&rounded_rect(field, FIELD_H / 2.), &paint(fill), FillRule::Winding, t, None);
        let n = self.demo_len.unwrap_or_else(|| self.password.chars().count());
        let checking = self.status == Status::Checking;
        if n == 0 && !checking {
            if let Some(l) = self.text("Password", 15., [200, 200, 210, 255], false, s) {
                blit(&mut pm, &l.pixmap, field.left() + 20., y + (FIELD_H - l.height) / 2., sf);
            }
        } else if !checking {
            let count = n.to_string();
            let cl = self.text(&count, 13., [210, 210, 220, 255], false, s);
            let count_w = cl.as_ref().map_or(0., |l| l.width + 16.);
            let room = FIELD_W - 40. - count_w;
            let fits = ((room / DOT_GAP).floor() as usize).max(1);
            let shown = n.min(fits);
            let x0 = field.left() + 20. + DOT_R;
            let dot = paint(Color::from_rgba8(255, 255, 255, 240));
            for d in 0..shown {
                if let Some(c) = PathBuilder::from_circle(x0 + d as f32 * DOT_GAP, y + FIELD_H / 2., DOT_R) {
                    pm.fill_path(&c, &dot, FillRule::Winding, t, None);
                }
            }
            if let Some(l) = cl {
                blit(&mut pm, &l.pixmap, field.right() - 18. - l.width, y + (FIELD_H - l.height) / 2., sf);
            }
        }
        y += FIELD_H + 14.;

        // Status line.
        let msg = match self.status {
            Status::Checking => Some(("Checking…", [235, 235, 240, 255])),
            Status::Failed(_) => Some(("Wrong password. Try again.", [255, 120, 120, 255])),
            Status::Idle if self.mods.caps_lock => Some(("Caps Lock is on", [248, 228, 92, 255])),
            Status::Idle => None,
        };
        if let Some((m, c)) = msg {
            if let Some(l) = self.text(m, 15., c, false, s) {
                blit(&mut pm, &l.pixmap, cx - l.width / 2., y, sf);
            }
        }

        if let Some(path) = self.snapshot.take() {
            let _ = pm.save_png(&path);
        }

        // Present.
        let Ok((buffer, canvas)) = self.pool.create_buffer(pw as i32, ph as i32, pw as i32 * 4, wl_shm::Format::Abgr8888)
        else {
            return;
        };
        // The pool rounds buffers up (to 64 bytes), so the canvas can be longer than the image.
        canvas[..pm.data().len()].copy_from_slice(pm.data());
        let surf = &mut self.surfaces[i];
        let wl = surf.lock.wl_surface().clone();
        wl.set_buffer_scale(s as i32);
        wl.damage_buffer(0, 0, pw as i32, ph as i32);
        let _ = buffer.attach_to(&wl);
        wl.frame(&self.qh, wl.clone());
        surf.frame_pending = true;
        surf.dirty = false;
        wl.commit();
    }
}

fn blit(pm: &mut Pixmap, src: &Pixmap, x: f32, y: f32, s: f32) {
    let (x, y) = ((x * s).round() as i32, (y * s).round() as i32);
    pm.draw_pixmap(x, y, src.as_ref(), &PixmapPaint::default(), Transform::identity(), None);
}

// ---- protocol handlers ------------------------------------------------------------------

impl SessionLockHandler for Locker {
    fn locked(&mut self, _: &Connection, _: &QueueHandle<Self>, _: SessionLock) {
        info!("screen locked");
        self.locked = true;
        for output in self.outputs.outputs().collect::<Vec<_>>() {
            self.add_surface(output);
        }
        if let Some(mut f) = self.notify.take() {
            let _ = f.write_all(b"1");
        }
    }

    fn finished(&mut self, _: &Connection, _: &QueueHandle<Self>, _: SessionLock) {
        // Refused (another locker is running) or ended by the compositor.
        warn!("the compositor ended the lock (already locked?)");
        self.exit = true;
    }

    fn configure(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        surface: SessionLockSurface,
        cfg: SessionLockSurfaceConfigure,
        _: u32,
    ) {
        let Some(i) = self.surfaces.iter().position(|s| s.lock.wl_surface() == surface.wl_surface()) else {
            return;
        };
        (self.surfaces[i].width, self.surfaces[i].height) = cfg.new_size;
        self.surfaces[i].frame_pending = false;
        self.draw(i);
    }
}

impl CompositorHandler for Locker {
    fn scale_factor_changed(&mut self, _: &Connection, _: &QueueHandle<Self>, surface: &wl_surface::WlSurface, f: i32) {
        if let Some(i) = self.surfaces.iter().position(|s| s.lock.wl_surface() == surface) {
            self.surfaces[i].scale = f.max(1) as u32;
            self.surfaces[i].frame_pending = false;
            self.draw(i);
        }
    }

    fn transform_changed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: wl_output::Transform) {}

    fn frame(&mut self, _: &Connection, _: &QueueHandle<Self>, surface: &wl_surface::WlSurface, _: u32) {
        if let Some(i) = self.surfaces.iter().position(|s| s.lock.wl_surface() == surface) {
            self.surfaces[i].frame_pending = false;
            if self.surfaces[i].dirty {
                self.draw(i);
            }
        }
    }

    fn surface_enter(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: &wl_output::WlOutput) {}

    fn surface_leave(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: &wl_output::WlOutput) {}
}

impl OutputHandler for Locker {
    fn output_state(&mut self) -> &mut OutputState {
        &mut self.outputs
    }

    fn new_output(&mut self, _: &Connection, _: &QueueHandle<Self>, output: wl_output::WlOutput) {
        // A monitor plugged in while locked gets the lock screen too.
        if self.locked {
            self.add_surface(output);
        }
    }

    fn update_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}

    fn output_destroyed(&mut self, _: &Connection, _: &QueueHandle<Self>, output: wl_output::WlOutput) {
        self.surfaces.retain(|s| s.output != output);
    }
}

impl SeatHandler for Locker {
    fn seat_state(&mut self) -> &mut SeatState {
        &mut self.seat
    }

    fn new_seat(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_seat::WlSeat) {}

    fn new_capability(&mut self, _: &Connection, qh: &QueueHandle<Self>, seat: wl_seat::WlSeat, cap: Capability) {
        if cap == Capability::Keyboard && self.keyboard.is_none() {
            match self.seat.get_keyboard(qh, &seat, None) {
                Ok(k) => self.keyboard = Some(k),
                Err(err) => warn!("no keyboard: {err}"),
            }
        }
    }

    fn remove_capability(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_seat::WlSeat, cap: Capability) {
        if cap == Capability::Keyboard {
            if let Some(k) = self.keyboard.take() {
                k.release();
            }
        }
    }

    fn remove_seat(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_seat::WlSeat) {}
}

impl KeyboardHandler for Locker {
    fn enter(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_keyboard::WlKeyboard,
        _: &wl_surface::WlSurface,
        _: u32,
        _: &[u32],
        _: &[Keysym],
    ) {
    }

    fn leave(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_keyboard::WlKeyboard, _: &wl_surface::WlSurface, _: u32) {}

    fn press_key(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_keyboard::WlKeyboard, _: u32, event: KeyEvent) {
        self.key(&event);
    }

    fn release_key(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_keyboard::WlKeyboard, _: u32, _: KeyEvent) {}

    fn update_modifiers(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_keyboard::WlKeyboard,
        _: u32,
        mods: Modifiers,
        _: u32,
    ) {
        let caps_changed = mods.caps_lock != self.mods.caps_lock;
        self.mods = mods;
        if caps_changed {
            self.redraw_all();
        }
    }
}

impl ShmHandler for Locker {
    fn shm_state(&mut self) -> &mut Shm {
        &mut self.shm
    }
}

impl ProvidesRegistryState for Locker {
    fn registry(&mut self) -> &mut RegistryState {
        &mut self.registry
    }
    registry_handlers![OutputState, SeatState];
}

delegate_compositor!(Locker);
delegate_output!(Locker);
delegate_shm!(Locker);
delegate_seat!(Locker);
delegate_keyboard!(Locker);
delegate_session_lock!(Locker);
delegate_registry!(Locker);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uri_decoding() {
        assert_eq!(
            file_uri_to_path("file:///home/u/a%20(copy).jpg"),
            Some(PathBuf::from("/home/u/a (copy).jpg"))
        );
        assert_eq!(file_uri_to_path("file:///x%2"), Some(PathBuf::from("/x%2")));
        assert_eq!(file_uri_to_path("https://x"), None);
    }

    #[test]
    fn wipe_clears() {
        let mut s = String::from("hunter2");
        wipe(&mut s);
        assert!(s.is_empty());
    }
}
