//! lnome-shell: lnome's desktop shell, a Wayland layer-shell client.
//!
//! For now it holds the auto-hiding side dock. It runs as its own small process (software
//! rendering, no GTK), talks to the compositor over niri's IPC, and a crash here never takes
//! the compositor down.

mod appgrid;
mod apps;
mod dock;
mod icons;
mod ipc;
mod lock;
mod menu;
mod monitors;
mod pam;
mod quick;
mod settings;
mod sources;
mod status;
mod text;

use std::sync::Arc;
use std::time::{Duration, Instant};

use smithay_client_toolkit::compositor::{CompositorHandler, CompositorState, Region};
use smithay_client_toolkit::output::{OutputHandler, OutputState};
use smithay_client_toolkit::reexports::calloop::channel::{self, Channel};
use smithay_client_toolkit::reexports::calloop::timer::{TimeoutAction, Timer};
use smithay_client_toolkit::reexports::calloop::generic::Generic;
use smithay_client_toolkit::reexports::calloop::{EventLoop, Interest, LoopHandle, Mode, PostAction, RegistrationToken};
use smithay_client_toolkit::reexports::calloop_wayland_source::WaylandSource;
use smithay_client_toolkit::reexports::client::globals::registry_queue_init;
use smithay_client_toolkit::reexports::client::protocol::{wl_keyboard, wl_output, wl_pointer, wl_seat, wl_shm, wl_surface};
use smithay_client_toolkit::reexports::client::{Connection, QueueHandle};
use smithay_client_toolkit::registry::{ProvidesRegistryState, RegistryState};
use smithay_client_toolkit::seat::pointer::{
    CursorIcon, PointerData, PointerEvent, PointerEventKind, PointerHandler, ThemeSpec, ThemedPointer,
};
use smithay_client_toolkit::seat::keyboard::{KeyEvent, KeyboardHandler, Keysym, Modifiers};
use smithay_client_toolkit::seat::{Capability, SeatHandler, SeatState};
use smithay_client_toolkit::shell::wlr_layer::{
    Anchor, KeyboardInteractivity, Layer, LayerShell, LayerShellHandler, LayerSurface, LayerSurfaceConfigure,
};
use smithay_client_toolkit::reexports::protocols::xdg::shell::client::xdg_positioner;
use smithay_client_toolkit::shell::xdg::popup::{Popup, PopupConfigure, PopupHandler};
use smithay_client_toolkit::shell::xdg::window::{Window, WindowConfigure, WindowHandler};
use smithay_client_toolkit::shell::xdg::{XdgPositioner, XdgShell};
use smithay_client_toolkit::shell::WaylandSurface;
use smithay_client_toolkit::shm::slot::SlotPool;
use smithay_client_toolkit::shm::{Shm, ShmHandler};
use smithay_client_toolkit::{
    delegate_compositor, delegate_layer, delegate_output, delegate_pointer, delegate_registry, delegate_seat,
    delegate_keyboard, delegate_shm, delegate_xdg_popup, delegate_xdg_shell, registry_handlers,
};
use tiny_skia::Pixmap;
use tracing::{debug, info, warn};

use crate::appgrid::{AppGrid, Outcome, Prepared};
use crate::dock::Dock;
use crate::icons::IconCache;
use crate::menu::Menu;
use crate::status::Status;

/// How long the slide in/out takes.
const ANIM: Duration = Duration::from_millis(160);
/// How long the dock stays after the pointer leaves it.
/// Width of the invisible strip at the screen edge that reveals the hidden dock.
const TRIGGER_W: i32 = 2;

const BTN_LEFT: u32 = 0x110;
const BTN_RIGHT: u32 = 0x111;
const BTN_MIDDLE: u32 = 0x112;

struct Shell {
    registry: RegistryState,
    seat: SeatState,
    outputs: OutputState,
    shm: Shm,
    compositor: CompositorState,
    layer: LayerSurface,
    pool: SlotPool,
    pointer: Option<ThemedPointer<PointerData>>,
    wl_seat: Option<wl_seat::WlSeat>,
    xdg_shell: XdgShell,
    /// The open right-click menu, if any.
    menu: Option<Menu>,

    layer_shell: LayerShell,
    /// Pending "apply the saved monitor layout" (debounced output hotplug).
    monitor_timer: Option<RegistrationToken>,
    keyboard: Option<wl_keyboard::WlKeyboard>,
    /// The app grid while it is open.
    app_grid: Option<AppGrid>,
    /// The app grid's apps, layout, icons and names, prepared on a worker thread so opening is
    /// instant. Refreshed in the background after each use.
    grid_data: Option<Arc<Prepared>>,
    grid_worker: std::sync::mpsc::Sender<u32>,

    // Top status widgets.
    status: Status,
    status_layer: LayerSurface,
    status_width: u32,
    status_configured: bool,
    qh: QueueHandle<Shell>,
    handle: LoopHandle<'static, Shell>,

    configured: bool,
    width: u32,
    height: u32,
    scale: u32,

    dock: Dock,
    /// 0 = hidden, 1 = shown.
    shown: f32,
    want_shown: bool,
    last_tick: Option<Instant>,
    frame_pending: bool,
    hover: Option<usize>,
    /// Pointer position over the dock surface, to keep the hover right when items change.
    pointer_pos: Option<(f64, f64)>,
    /// Connector the dock and top bar are on (the main display); `None` = niri's choice.
    placed_on: Option<String>,
    hide_timer: Option<RegistrationToken>,
    /// Input region currently set: true = whole panel, false = edge strip.
    input_is_panel: Option<bool>,
    /// `LNOME_DOCK_AUTOHIDE=0` keeps the dock always shown (until the settings app has a switch).
    autohide: bool,
    /// ~/.config/lnome/settings.ini, reloaded when it changes.
    settings: settings::Settings,
    /// Quick settings / power menu (from the status pill).
    quick: quick::Quick,
}

fn main() -> anyhow::Result<()> {
    // Before any thread exists: setlocale isn't thread-safe.
    sources::init_time_locale();

    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "lnome_shell=info".into()),
        )
        .init();

    // Dev helper: `lnome-shell --icon NAME [SIZE]` resolves and renders one icon to /tmp-ish path.
    let args: Vec<String> = std::env::args().collect();
    // `--monitor-plan`: print what the saved monitor layout would change, without applying it.
    if args.get(1).map(String::as_str) == Some("--monitor-plan") {
        monitors::apply_saved_layout(true);
        return Ok(());
    }
    // The lock screen, as its own process (`lnome-lock` runs `lnome-shell --lock -f`).
    if args.get(1).map(String::as_str) == Some("--lock") {
        let daemonize = args.iter().any(|a| a == "-f" || a == "--daemonize");
        return lock::run(daemonize);
    }
    // Dev check of the PAM setup: reads a password from stdin, prints whether it's right.
    if args.get(1).map(String::as_str) == Some("--check-password") {
        let mut pw = String::new();
        // Don't echo the password on a terminal.
        // SAFETY: termios calls on stdin; the old settings are restored right after.
        let old = unsafe {
            let mut t: libc::termios = std::mem::zeroed();
            (libc::tcgetattr(0, &mut t) == 0).then(|| {
                let mut quiet = t;
                quiet.c_lflag &= !libc::ECHO;
                libc::tcsetattr(0, libc::TCSANOW, &quiet);
                eprint!("Password: ");
                t
            })
        };
        std::io::stdin().read_line(&mut pw)?;
        if let Some(t) = old {
            unsafe { libc::tcsetattr(0, libc::TCSANOW, &t) };
            eprintln!();
        }
        let pw = pw.trim_end_matches('\n').as_bytes().to_vec();
        match pam::authenticate(pw) {
            Ok(()) => println!("ok (PAM service {})", pam::service()),
            Err(e) => println!("rejected: {e} (PAM service {})", pam::service()),
        }
        return Ok(());
    }
    // Client mode: ask the running shell to open/close the app grid (Super+D).
    // Client mode: open/close quick settings (keyboard shortcuts, tests).
    // `--toggle-quick wifi|bluetooth|output|profile|power` also opens that submenu (tests).
    if args.get(1).map(String::as_str) == Some("--toggle-quick") {
        let mut sock = std::os::unix::net::UnixStream::connect(control_socket_path())?;
        let sub = args.get(2).map_or(String::new(), |s| format!(" {s}"));
        std::io::Write::write_all(&mut sock, format!("toggle-quick{sub}\n").as_bytes())?;
        return Ok(());
    }
    if args.get(1).map(String::as_str) == Some("--toggle-apps") {
        let mut sock = std::os::unix::net::UnixStream::connect(control_socket_path())?;
        std::io::Write::write_all(&mut sock, b"toggle-apps\n")?;
        return Ok(());
    }
    if args.get(1).map(String::as_str) == Some("--icon") {
        let name = args.get(2).map(String::as_str).unwrap_or("application-x-executable");
        let size = args.get(3).and_then(|s| s.parse().ok()).unwrap_or(48);
        let mut icons = icons::IconCache::new();
        println!("path: {:?}", icons.find_path(name, size));
        let out = std::env::var("LNOME_ICON_OUT").unwrap_or_else(|_| "icon.png".into());
        match icons.get(name, size) {
            Some(pm) => {
                pm.save_png(&out)?;
                println!("rendered to {out}");
            }
            None => println!("not found / not loadable"),
        }
        return Ok(());
    }

    let conn = Connection::connect_to_env()?;
    let (globals, queue) = registry_queue_init::<Shell>(&conn)?;
    let qh = queue.handle();

    let mut event_loop: EventLoop<'static, Shell> = EventLoop::try_new()?;
    let handle = event_loop.handle();
    WaylandSource::new(conn.clone(), queue)
        .insert(handle.clone())
        .map_err(|e| anyhow::anyhow!("{e}"))?;

    let (tx, rx): (_, Channel<niri_ipc::Event>) = channel::channel();
    ipc::spawn_event_thread(tx)?;
    handle
        .insert_source(rx, |event, _, shell: &mut Shell| {
            if let channel::Event::Msg(ev) = event {
                if shell.status.on_event(&ev) {
                    shell.draw_status();
                }
                if shell.dock.on_event(ev) {
                    shell.hover = shell.pointer_pos.and_then(|(x, y)| shell.dock.hit(shell.height, x, y));
                    shell.input_is_panel = None; // panel height may have changed
                    shell.redraw_if_visible();
                }
            }
        })
        .map_err(|e| anyhow::anyhow!("{e}"))?;

    let compositor = CompositorState::bind(&globals, &qh)?;
    let layer_shell = LayerShell::bind(&globals, &qh)?;
    let shm = Shm::bind(&globals, &qh)?;
    let xdg_shell = XdgShell::bind(&globals, &qh)?;

    // On whichever output niri picks for now; moved to the main display once the outputs are
    // known (see `place_on`).
    let layer = dock_layer(&layer_shell, &compositor, &qh, None);
    // LNOME_SHELL_SAFE=1 (set by lnome-shell-run after a crash): start with the default settings,
    // in case one of them caused it. The next change in lnome Settings loads settings.ini again.
    let initial = if std::env::var("LNOME_SHELL_SAFE").is_ok_and(|v| v == "1") {
        info!("started after a crash: using default settings until settings.ini changes");
        settings::Settings::parse("")
    } else {
        settings::Settings::load()
    };
    // Quick settings: state reads and changes run on a worker thread.
    let (quick_tx, quick_rx) = channel::channel::<quick::Reply>();
    handle
        .insert_source(quick_rx, |event, _, shell: &mut Shell| {
            if let channel::Event::Msg(reply) = event {
                if shell.quick.on_reply(reply) {
                    shell.draw_quick();
                }
            }
        })
        .map_err(|e| anyhow::anyhow!("{e}"))?;
    let quick = quick::Quick::new(quick::spawn_worker(quick_tx));
    let status_layer = status_layer(&layer_shell, &compositor, &qh, None, reserve_top(&initial));

    let pool = SlotPool::new((dock::SURFACE_W * 1080 * 4) as usize, &shm)?;

    // App grid worker: prepares icons and names off the main thread.
    let (grid_worker, grid_requests) = std::sync::mpsc::channel::<u32>();
    let (grid_tx, grid_rx) = channel::channel::<Arc<Prepared>>();
    std::thread::Builder::new().name("app-grid".into()).spawn(move || {
        let mut prev: Option<Arc<Prepared>> = None;
        while let Ok(mut scale) = grid_requests.recv() {
            // Only the latest request matters.
            while let Ok(s) = grid_requests.try_recv() {
                scale = s;
            }
            let t = Instant::now();
            // A fresh icon cache each time: icons of known apps come from `prev`, so the cache
            // would only keep a second copy of them.
            let data = Arc::new(appgrid::prepare(scale, prev.as_deref(), &mut IconCache::new()));
            debug!("app grid prepared in {:?}", t.elapsed());
            prev = Some(data.clone());
            if grid_tx.send(data).is_err() {
                break;
            }
        }
    })?;
    handle
        .insert_source(grid_rx, |event, _, shell: &mut Shell| {
            if let channel::Event::Msg(data) = event {
                shell.grid_data = Some(data);
            }
        })
        .map_err(|e| anyhow::anyhow!("{e}"))?;

    let mut shell = Shell {
        registry: RegistryState::new(&globals),
        seat: SeatState::new(&globals, &qh),
        outputs: OutputState::new(&globals, &qh),
        shm,
        compositor,
        layer,
        pool,
        pointer: None,
        wl_seat: None,
        xdg_shell,
        menu: None,
        layer_shell,
        monitor_timer: None,
        keyboard: None,
        app_grid: None,
        grid_data: None,
        grid_worker,
        status: Status::new(),
        status_layer,
        status_width: 0,
        status_configured: false,
        qh: qh.clone(),
        handle,
        configured: false,
        width: dock::SURFACE_W,
        height: 0,
        scale: 1,
        dock: Dock::new(),
        shown: 0.,
        want_shown: false,
        last_tick: None,
        frame_pending: false,
        hover: None,
        pointer_pos: None,
        placed_on: None,
        hide_timer: None,
        input_is_panel: None,
        autohide: dock_autohide(&initial),
        settings: initial.clone(),
        quick,
    };
    shell.dock.show_dots = initial.dock_running_dots;
    shell.status.cfg = initial;
    if !shell.autohide {
        shell.want_shown = true;
        shell.shown = 1.;
    }

    // Status widget data: volume and network watchers, battery and clock timers.
    let (utx, urx) = channel::channel();
    sources::spawn_volume_watcher(utx.clone());
    sources::spawn_network_watcher(utx);
    shell
        .handle
        .insert_source(urx, |event, _, shell: &mut Shell| {
            if let channel::Event::Msg(update) = event {
                if shell.status.on_update(update) {
                    shell.draw_status();
                    shell.quick.set_volume(shell.status.volume());
                    shell.draw_quick();
                }
            }
        })
        .map_err(|e| anyhow::anyhow!("{e}"))?;
    let (_, secs) = sources::local_time("%S");
    shell
        .handle
        .insert_source(Timer::from_duration(Duration::from_secs(secs as u64)), |_, _, shell: &mut Shell| {
            shell.draw_status();
            let (_, secs) = sources::local_time("%S");
            let next = if shell.settings.clock_seconds && shell.settings.topbar { 1 } else { secs };
            TimeoutAction::ToDuration(Duration::from_secs(next as u64))
        })
        .map_err(|e| anyhow::anyhow!("{e}"))?;
    // CPU / RAM / disk in the status pill (when turned on in lnome Settings).
    shell
        .handle
        .insert_source(Timer::from_duration(Duration::from_secs(2)), |_, _, shell: &mut Shell| {
            if shell.status.refresh_stats() {
                shell.draw_status();
                shell.draw_quick();
            }
            TimeoutAction::ToDuration(Duration::from_secs(2))
        })
        .map_err(|e| anyhow::anyhow!("{e}"))?;
    shell
        .handle
        .insert_source(Timer::from_duration(Duration::from_secs(30)), |_, _, shell: &mut Shell| {
            if shell.status.refresh_battery() {
                shell.draw_status();
            }
            TimeoutAction::ToDuration(Duration::from_secs(30))
        })
        .map_err(|e| anyhow::anyhow!("{e}"))?;

    // Control socket for `lnome-shell --toggle-apps`.
    let path = control_socket_path();
    let _ = std::fs::remove_file(&path);
    let listener = std::os::unix::net::UnixListener::bind(&path)?;
    listener.set_nonblocking(true)?;
    shell
        .handle
        .insert_source(
            Generic::new(listener, Interest::READ, Mode::Level),
            |_, listener, shell: &mut Shell| {
                while let Ok((stream, _)) = listener.accept() {
                    let mut line = String::new();
                    let _ = stream.set_nonblocking(false);
                    let _ = stream.set_read_timeout(Some(Duration::from_millis(200)));
                    let _ = std::io::BufRead::read_line(&mut std::io::BufReader::new(stream), &mut line);
                    match line.trim() {
                        "toggle-apps" => shell.toggle_app_grid(),
                        "toggle-quick" => shell.toggle_quick(None),
                        cmd if cmd.starts_with("toggle-quick ") => {
                            if !shell.quick.is_open() {
                                shell.toggle_quick(None);
                            }
                            shell.quick.open_sub(&cmd["toggle-quick ".len()..]);
                            shell.draw_quick();
                        }
                        other => warn!("unknown control command {other:?}"),
                    }
                }
                Ok(PostAction::Continue)
            },
        )
        .map_err(|e| anyhow::anyhow!("{e}"))?;

    // GNOME Settings → Displays saves ~/.config/lnome/monitors.xml (via the compositor); a new
    // main display there moves the dock and top bar.
    if let Some(dir) = lnome_monitors::lnome_file().parent() {
        let _ = std::fs::create_dir_all(dir);
        match watch_dir(dir) {
            Ok(file) => {
                let _ = shell.handle.insert_source(
                    Generic::new(file, Interest::READ, Mode::Level),
                    |_, file, shell: &mut Shell| {
                        let mut buf = [0u8; 4096];
                        let (mut monitors, mut settings) = (false, false);
                        while let Ok(n) = std::io::Read::read(&mut &**file, &mut buf) {
                            if n == 0 {
                                break;
                            }
                            monitors |= buf[..n].windows(12).any(|w| w == b"monitors.xml");
                            settings |= buf[..n].windows(12).any(|w| w == b"settings.ini");
                        }
                        if monitors {
                            shell.schedule_monitor_layout();
                        }
                        if settings {
                            shell.reload_settings();
                        }
                        Ok(PostAction::Continue)
                    },
                );
            }
            Err(err) => warn!("cannot watch {dir:?}: {err}"),
        }
    }

    // Prepare the app grid a little after login, so the first Super+D is instant too.
    let _ = shell.handle.insert_source(Timer::from_duration(Duration::from_secs(3)), |_, _, shell: &mut Shell| {
        let _ = shell.grid_worker.send(shell.scale);
        TimeoutAction::Drop
    });

    info!("lnome-shell running");
    loop {
        event_loop.dispatch(None, &mut shell)?;
    }
}

/// inotify on `dir` for files written or renamed into it.
fn watch_dir(dir: &std::path::Path) -> std::io::Result<std::fs::File> {
    use std::os::fd::FromRawFd;
    use std::os::unix::ffi::OsStrExt;
    let path = std::ffi::CString::new(dir.as_os_str().as_bytes())?;
    // SAFETY: plain syscalls; the fd is owned by the returned File.
    unsafe {
        let fd = libc::inotify_init1(libc::IN_NONBLOCK | libc::IN_CLOEXEC);
        if fd < 0 {
            return Err(std::io::Error::last_os_error());
        }
        let file = std::fs::File::from_raw_fd(fd);
        if libc::inotify_add_watch(fd, path.as_ptr(), libc::IN_CLOSE_WRITE | libc::IN_MOVED_TO) < 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(file)
    }
}

/// `LNOME_DOCK_AUTOHIDE=0|1` overrides the setting (for testing).
fn dock_autohide(s: &settings::Settings) -> bool {
    std::env::var("LNOME_DOCK_AUTOHIDE").map_or(s.dock_autohide, |v| v != "0")
}

/// Whether the top bar's strip is kept free of windows (`LNOME_WIDGETS_RESERVE=0` overrides).
fn reserve_top(s: &settings::Settings) -> bool {
    s.topbar && s.topbar_reserve && std::env::var("LNOME_WIDGETS_RESERVE").map_or(true, |v| v != "0")
}

fn dock_layer(
    layer_shell: &LayerShell,
    compositor: &CompositorState,
    qh: &QueueHandle<Shell>,
    output: Option<&wl_output::WlOutput>,
) -> LayerSurface {
    let surface = compositor.create_surface(qh);
    let layer = layer_shell.create_layer_surface(qh, surface, Layer::Top, Some("lnome-dock"), output);
    layer.set_anchor(Anchor::LEFT | Anchor::TOP | Anchor::BOTTOM);
    layer.set_size(dock::SURFACE_W, 0);
    layer.set_exclusive_zone(0); // auto-hiding: windows go under it
    layer.set_keyboard_interactivity(KeyboardInteractivity::None);
    layer.commit();
    layer
}

fn status_layer(
    layer_shell: &LayerShell,
    compositor: &CompositorState,
    qh: &QueueHandle<Shell>,
    output: Option<&wl_output::WlOutput>,
    reserve: bool,
) -> LayerSurface {
    let surface = compositor.create_surface(qh);
    let layer = layer_shell.create_layer_surface(qh, surface, Layer::Top, Some("lnome-status"), output);
    layer.set_anchor(Anchor::TOP | Anchor::LEFT | Anchor::RIGHT);
    layer.set_size(0, status::STRIP_H);
    layer.set_exclusive_zone(if reserve { status::STRIP_H as i32 } else { 0 });
    layer.set_keyboard_interactivity(KeyboardInteractivity::None);
    layer.commit();
    layer
}

/// `$XDG_RUNTIME_DIR/lnome-shell-<wayland display>.sock`
fn control_socket_path() -> std::path::PathBuf {
    let dir = std::env::var_os("XDG_RUNTIME_DIR").unwrap_or_else(|| "/tmp".into());
    let display = std::env::var("WAYLAND_DISPLAY").unwrap_or_else(|_| "wayland-0".into());
    std::path::Path::new(&dir).join(format!("lnome-shell-{display}.sock"))
}

impl Shell {
    fn schedule_monitor_layout(&mut self) {
        if std::env::var_os("LNOME_MONITOR_LAYOUT").is_some_and(|v| v == "0") {
            return;
        }
        if let Some(t) = self.monitor_timer.take() {
            self.handle.remove(t);
        }
        self.monitor_timer = self
            .handle
            .insert_source(Timer::from_duration(Duration::from_secs(1)), |_, _, shell: &mut Shell| {
                shell.monitor_timer = None;
                let main = monitors::apply_saved_layout(false);
                shell.place_on(main, false);
                TimeoutAction::Drop
            })
            .ok();
    }

    /// Puts the dock and top bar on the output named `name` (like GNOME, they live on the main
    /// display only), re-creating them if they're elsewhere. `None`: let niri choose.
    fn place_on(&mut self, name: Option<String>, force: bool) {
        if name == self.placed_on && !force {
            return;
        }
        let output = match &name {
            Some(n) => {
                let found = self
                    .outputs
                    .outputs()
                    .find(|o| self.outputs.info(o).and_then(|i| i.name).as_deref() == Some(n.as_str()));
                if found.is_none() {
                    debug!("main display {n} not announced yet");
                    return; // try again on the next output event
                }
                found
            }
            None => None,
        };
        info!("dock and top bar on {}", name.as_deref().unwrap_or("niri's choice"));
        self.menu = None;
        self.layer = dock_layer(&self.layer_shell, &self.compositor, &self.qh, output.as_ref());
        self.status_layer =
            status_layer(&self.layer_shell, &self.compositor, &self.qh, output.as_ref(), reserve_top(&self.settings));
        self.configured = false;
        self.status_configured = false;
        self.input_is_panel = None;
        self.frame_pending = false;
        self.hover = None;
        self.pointer_pos = None;
        self.placed_on = name;
    }

    fn toggle_app_grid(&mut self) {
        if self.app_grid.is_some() {
            self.close_app_grid(); // dropping it destroys the surface
            return;
        }
        self.menu = None;
        let layer = self.layer_shell.create_layer_surface(
            &self.qh,
            self.compositor.create_surface(&self.qh),
            Layer::Overlay,
            Some("lnome-apps"),
            None,
        );
        layer.set_anchor(Anchor::TOP | Anchor::BOTTOM | Anchor::LEFT | Anchor::RIGHT);
        layer.set_size(0, 0);
        layer.set_exclusive_zone(-1); // cover the whole screen, including the status strip
        layer.set_keyboard_interactivity(KeyboardInteractivity::Exclusive);
        layer.commit();
        let data = match &self.grid_data {
            Some(d) if d.scale == self.scale => d.clone(),
            // Not prepared yet (just after login): do it here, once.
            _ => {
                let d = Arc::new(appgrid::prepare(self.scale, None, &mut IconCache::new()));
                self.grid_data = Some(d.clone());
                d
            }
        };
        self.app_grid = Some(AppGrid::new(layer, data));
    }

    /// Closes the grid and refreshes its data in the background (new apps, changed layout).
    fn close_app_grid(&mut self) {
        if self.app_grid.take().is_some() {
            let _ = self.grid_worker.send(self.scale);
        }
    }

    /// Sends the grid's frame to the compositor, at most once per display refresh.
    fn present_app_grid(&mut self) {
        let Some(grid) = &mut self.app_grid else { return };
        if !grid.configured {
            return;
        }
        if grid.frame_pending {
            grid.needs_present = true;
            return;
        }
        grid.needs_present = false;
        let scale = grid.scale();
        let Some(pm) = grid.frame() else { return };
        let (pw, ph) = (pm.width() as i32, pm.height() as i32);
        // ABGR8888 is tiny-skia's RGBA byte order: a plain copy.
        let Ok((buffer, canvas)) = self.pool.create_buffer(pw, ph, pw * 4, wl_shm::Format::Abgr8888) else {
            return;
        };
        // The pool rounds buffers up (to 64 bytes), so the canvas can be longer than the image.
        canvas[..pm.data().len()].copy_from_slice(pm.data());
        let surface = grid.layer.wl_surface().clone();
        surface.set_buffer_scale(scale as i32);
        for r in grid.take_damage() {
            surface.damage_buffer(r.x(), r.y(), r.width() as i32, r.height() as i32);
        }
        let _ = buffer.attach_to(&surface);
        surface.frame(&self.qh, surface.clone());
        grid.frame_pending = true;
        grid.layer.commit();
    }

    fn grid_outcome(&mut self, outcome: Outcome) {
        match outcome {
            Outcome::Nothing => {}
            Outcome::Redraw => self.present_app_grid(),
            Outcome::Close => self.close_app_grid(),
            Outcome::Launch(command) => {
                self.close_app_grid();
                info!("launching: {command}");
                ipc::action(niri_ipc::Action::SpawnSh { command });
            }
        }
    }

    fn set_wanted(&mut self, show: bool) {
        if let Some(token) = self.hide_timer.take() {
            self.handle.remove(token);
        }
        if self.want_shown != show {
            self.want_shown = show;
            self.last_tick = Some(Instant::now());
            self.draw();
        }
    }

    /// Applies a changed settings.ini (lnome Settings writes it on every change).
    fn reload_settings(&mut self) {
        let new = settings::Settings::load();
        if new == self.settings {
            return;
        }
        info!("settings changed");
        self.settings = new.clone();
        self.dock.show_dots = new.dock_running_dots;
        self.status.cfg = new.clone();
        let autohide = dock_autohide(&new);
        if autohide != self.autohide {
            self.autohide = autohide;
            if autohide {
                self.schedule_hide();
            } else {
                if let Some(token) = self.hide_timer.take() {
                    self.handle.remove(token);
                }
                self.set_wanted(true);
            }
        }
        self.status_layer.set_exclusive_zone(if reserve_top(&new) { status::STRIP_H as i32 } else { 0 });
        self.status_layer.commit();
        self.draw_status();
        self.input_is_panel = None;
        self.redraw_if_visible();
    }

    fn schedule_hide(&mut self) {
        if !self.autohide || self.menu.is_some() {
            return;
        }
        if let Some(token) = self.hide_timer.take() {
            self.handle.remove(token);
        }
        let token = self
            .handle
            .insert_source(Timer::from_duration(self.settings.dock_hide_delay), |_, _, shell: &mut Shell| {
                shell.hide_timer = None;
                shell.set_wanted(false);
                TimeoutAction::Drop
            })
            .ok();
        self.hide_timer = token;
    }

    /// Opens the right-click menu for dock item `index` next to it, grabbing the pointer so a
    /// click anywhere else closes it.
    fn open_menu(&mut self, index: usize, serial: u32) {
        self.menu = None;
        let entries = self.dock.menu_entries(index);
        if entries.is_empty() {
            return;
        }
        let (Some(seat), Ok(positioner)) = (self.wl_seat.clone(), XdgPositioner::new(&self.xdg_shell)) else {
            return;
        };
        let (rows, w, h) = menu::layout(entries, self.scale);
        let cell = self.dock.cell_rect(self.height, index);
        positioner.set_size(w as i32, h as i32);
        positioner.set_anchor_rect(
            cell.left() as i32,
            cell.top() as i32,
            cell.width().max(1.) as i32,
            cell.height().max(1.) as i32,
        );
        positioner.set_anchor(xdg_positioner::Anchor::Right);
        positioner.set_gravity(xdg_positioner::Gravity::Right);
        positioner.set_offset(8, 0);
        positioner.set_constraint_adjustment(
            xdg_positioner::ConstraintAdjustment::SlideY | xdg_positioner::ConstraintAdjustment::FlipX,
        );
        let surface = self.compositor.create_surface(&self.qh);
        let Ok(popup) = Popup::from_surface(None, &positioner, &self.qh, surface, &self.xdg_shell) else {
            warn!("could not create the menu popup");
            return;
        };
        self.layer.get_popup(popup.xdg_popup());
        popup.xdg_popup().grab(&seat, serial);
        popup.wl_surface().commit();
        self.menu = Some(Menu::new(popup, rows, w, h));
    }

    /// Opens quick settings by growing the status pill into the panel, or closes it.
    /// `serial`: of the click that opened it, for the grab that closes it on an outside click.
    /// Without one (opened from the command line) it stays until toggled again.
    fn toggle_quick(&mut self, serial: Option<u32>) {
        if self.quick.is_open() {
            self.quick.close();
            self.draw_quick();
            return;
        }
        self.menu = None;
        let (Some(seat), Ok(positioner), Some(pill)) =
            (self.wl_seat.clone(), XdgPositioner::new(&self.xdg_shell), self.status.status_pill())
        else {
            return;
        };
        self.quick.set_volume(self.status.volume());
        let (w, h) = self.quick.popup_size(pill.width());
        positioner.set_size(w, h);
        // The popup's top-right corner sits on the pill's: the pill is the panel's header.
        let (right, top) = (pill.right().round() as i32, pill.top().round() as i32);
        positioner.set_anchor_rect(right - 1, top, 1, 1);
        positioner.set_anchor(xdg_positioner::Anchor::TopRight);
        positioner.set_gravity(xdg_positioner::Gravity::BottomLeft);
        positioner.set_constraint_adjustment(xdg_positioner::ConstraintAdjustment::SlideX);
        // Keyboard focus for Esc and the Wi-Fi password while it's open.
        self.status_layer.set_keyboard_interactivity(KeyboardInteractivity::OnDemand);
        self.status_layer.commit();
        let surface = self.compositor.create_surface(&self.qh);
        let Ok(popup) = Popup::from_surface(None, &positioner, &self.qh, surface, &self.xdg_shell) else {
            warn!("could not create the quick settings popup");
            return;
        };
        self.status_layer.get_popup(popup.xdg_popup());
        if let Some(serial) = serial {
            popup.xdg_popup().grab(&seat, serial);
        }
        popup.wl_surface().commit();
        self.quick.begin(popup, pill.width());
    }

    /// The popup is gone (collapsed, or dismissed by the compositor).
    fn quick_gone(&mut self) {
        self.quick.destroyed();
        self.status_layer.set_keyboard_interactivity(KeyboardInteractivity::None);
        self.status_layer.commit();
        self.draw_status();
    }

    fn quick_act(&mut self, act: quick::Act) {
        match act {
            quick::Act::None => {}
            quick::Act::Redraw => self.draw_quick(),
            quick::Act::Close => {
                self.quick.close();
                self.draw_quick();
            }
            quick::Act::Spawn(command) => {
                info!("quick settings: {command}");
                ipc::action(niri_ipc::Action::SpawnSh { command });
                self.quick.close();
                self.draw_quick();
            }
            quick::Act::SwitchLayout => {
                self.status.click(status::Seg::Layout, BTN_LEFT);
            }
        }
    }

    fn draw_quick(&mut self) {
        let scale = self.scale;
        let Some(open) = &mut self.quick.open else { return };
        if !open.configured {
            return;
        }
        if open.frame_pending {
            // At most one draw per frame: pointer motion can come far faster than that.
            open.dirty = true;
            return;
        }
        let started = Instant::now();
        let header = self.status.render_header(scale, self.quick.header_hover());
        let Some((pm, panel)) = self.quick.draw(scale, header) else { return };
        debug!("quick settings drawn in {:?}", started.elapsed());
        let (pw, ph) = (pm.width() as i32, pm.height() as i32);
        let Ok((buffer, canvas)) = self.pool.create_buffer(pw, ph, pw * 4, wl_shm::Format::Abgr8888) else {
            return;
        };
        // The pool rounds buffers up (to 64 bytes), so the canvas can be longer than the image.
        canvas[..pm.data().len()].copy_from_slice(pm.data());
        let dragging = self.quick.dragging();
        let Some(open) = &mut self.quick.open else { return };
        let surface = open.popup.wl_surface().clone();
        // Clicks outside the visible panel fall through (and close it, through the grab).
        if let Ok(region) = Region::new(&self.compositor) {
            if dragging {
                // Dragging a slider: keep the pointer even when it overshoots the panel.
                region.add(0, 0, (pw as u32).div_ceil(scale) as i32, (ph as u32).div_ceil(scale) as i32);
            } else {
                region.add(panel.left() as i32, panel.top() as i32, panel.width().ceil() as i32, panel.height().ceil() as i32);
            }
            surface.set_input_region(Some(region.wl_region()));
        }
        surface.set_buffer_scale(scale as i32);
        surface.damage_buffer(0, 0, pw, ph);
        // The next draw waits one display frame (60 Hz). Paced by a timer rather than frame
        // callbacks: niri sends layer-shell popups frame callbacks only about once a second.
        open.frame_pending = true;
        open.dirty = false;
        let epoch = self.quick.epoch();
        let _ = self.handle.insert_source(Timer::from_duration(Duration::from_millis(16)), move |_, _, shell: &mut Shell| {
            if shell.quick.epoch() == epoch {
                shell.quick_frame();
            }
            TimeoutAction::Drop
        });
        let _ = buffer.attach_to(&surface);
        surface.commit();
    }

    /// One display frame after a draw: advance the animations, draw again if needed.
    fn quick_frame(&mut self) {
        let Some(open) = &mut self.quick.open else { return };
        open.frame_pending = false;
        let dirty = open.dirty;
        let animating = self.quick.animating();
        if animating && self.quick.tick() {
            self.quick_gone();
        } else if animating || dirty {
            self.draw_quick();
        }
    }

    fn close_menu(&mut self) {
        if self.menu.take().is_some() && self.pointer_pos.is_none() {
            self.schedule_hide();
        }
    }

    fn draw_menu(&mut self) {
        let scale = self.scale;
        let Some(menu) = &self.menu else { return };
        if !menu.configured {
            return;
        }
        let Some(pm) = menu.draw(scale) else { return };
        let (pw, ph) = (pm.width(), pm.height());
        let Ok((buffer, canvas)) =
            self.pool.create_buffer(pw as i32, ph as i32, pw as i32 * 4, wl_shm::Format::Argb8888)
        else {
            return;
        };
        for (dst, src) in canvas.chunks_exact_mut(4).zip(pm.data().chunks_exact(4)) {
            dst.copy_from_slice(&[src[2], src[1], src[0], src[3]]);
        }
        let surface = menu.popup.wl_surface();
        surface.set_buffer_scale(scale as i32);
        surface.damage_buffer(0, 0, pw as i32, ph as i32);
        let _ = buffer.attach_to(surface);
        surface.commit();
    }

    fn draw_status(&mut self) {
        if !self.status_configured || self.status_width == 0 {
            return;
        }
        let s = self.scale;
        let (w, h) = (self.status_width, status::STRIP_H);
        let Some(mut pm) = Pixmap::new(w * s, h * s) else { return };
        self.status.draw(&mut pm, s, w);
        let (pw, ph) = (pm.width(), pm.height());
        let Ok((buffer, canvas)) =
            self.pool.create_buffer(pw as i32, ph as i32, pw as i32 * 4, wl_shm::Format::Argb8888)
        else {
            return;
        };
        for (dst, src) in canvas.chunks_exact_mut(4).zip(pm.data().chunks_exact(4)) {
            dst.copy_from_slice(&[src[2], src[1], src[0], src[3]]);
        }
        let surface = self.status_layer.wl_surface();
        // Only the pills take input; clicks elsewhere on the strip go through.
        if let Ok(region) = Region::new(&self.compositor) {
            for r in self.status.pill_rects() {
                region.add(r.left() as i32, r.top() as i32, r.width().ceil() as i32, r.height().ceil() as i32);
            }
            surface.set_input_region(Some(region.wl_region()));
        }
        surface.set_buffer_scale(s as i32);
        surface.damage_buffer(0, 0, pw as i32, ph as i32);
        let _ = buffer.attach_to(surface);
        self.status_layer.commit();
    }

    fn redraw_if_visible(&mut self) {
        if self.shown > 0. && !self.frame_pending {
            self.draw();
        }
    }

    fn update_input_region(&mut self) {
        let panel = self.want_shown;
        if self.input_is_panel == Some(panel) {
            return;
        }
        let Ok(region) = Region::new(&self.compositor) else { return };
        if panel {
            let l = self.dock.layout(self.height);
            // From the screen edge (so the gap doesn't count as leaving) to the panel's right side.
            region.add(
                0,
                l.panel.top().floor() as i32,
                l.panel.right().ceil() as i32,
                l.panel.height().ceil() as i32,
            );
        } else {
            region.add(0, 0, TRIGGER_W, self.height as i32);
        }
        self.layer.wl_surface().set_input_region(Some(region.wl_region()));
        self.input_is_panel = Some(panel);
    }

    fn draw(&mut self) {
        if !self.configured || self.height == 0 {
            return;
        }
        let qh = self.qh.clone();

        // Advance the slide animation.
        let now = Instant::now();
        let dt = self.last_tick.map_or(0., |t| (now - t).as_secs_f32());
        self.last_tick = Some(now);
        let step = dt / ANIM.as_secs_f32();
        let target = if self.want_shown { 1. } else { 0. };
        self.shown = if self.shown < target {
            (self.shown + step).min(target)
        } else {
            (self.shown - step).max(target)
        };
        let animating = self.shown != target;

        // The panel layout depends on the item count, so refresh the input region on changes.
        self.input_is_panel = self.input_is_panel.filter(|_| !animating);
        self.update_input_region();

        let s = self.scale;
        let (pw, ph) = (self.width * s, self.height * s);
        let Some(mut pm) = Pixmap::new(pw, ph) else { return };
        if self.shown > 0. {
            // Ease out cubic.
            let e = 1. - (1. - self.shown).powi(3);
            let offset = (1. - e) * dock::SURFACE_W as f32;
            self.dock.draw(&mut pm, s, self.height, offset, self.hover);
        }

        let stride = pw as i32 * 4;
        let Ok((buffer, canvas)) =
            self.pool.create_buffer(pw as i32, ph as i32, stride, wl_shm::Format::Argb8888)
        else {
            warn!("could not allocate a buffer");
            return;
        };
        // tiny-skia is premultiplied RGBA; wl_shm ARGB8888 is premultiplied BGRA in memory.
        for (dst, src) in canvas.chunks_exact_mut(4).zip(pm.data().chunks_exact(4)) {
            dst.copy_from_slice(&[src[2], src[1], src[0], src[3]]);
        }

        let surface = self.layer.wl_surface();
        surface.set_buffer_scale(s as i32);
        surface.damage_buffer(0, 0, pw as i32, ph as i32);
        if animating {
            surface.frame(&qh, surface.clone());
            self.frame_pending = true;
        }
        let _ = buffer.attach_to(surface);
        self.layer.commit();
    }

}

impl CompositorHandler for Shell {
    fn scale_factor_changed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, factor: i32) {
        self.scale = factor.max(1) as u32;
        self.draw();
        self.draw_status();
    }

    fn transform_changed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: wl_output::Transform) {}

    fn frame(&mut self, _: &Connection, _: &QueueHandle<Self>, surface: &wl_surface::WlSurface, _: u32) {
        if let Some(grid) = &mut self.app_grid {
            if grid.layer.wl_surface() == surface {
                grid.frame_pending = false;
                if grid.needs_present {
                    self.present_app_grid();
                }
                return;
            }
        }
        self.frame_pending = false;
        self.draw();
    }

    fn surface_enter(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: &wl_output::WlOutput) {}

    fn surface_leave(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: &wl_output::WlOutput) {}
}

impl LayerShellHandler for Shell {
    fn closed(&mut self, _: &Connection, _: &QueueHandle<Self>, layer: &LayerSurface) {
        if self.app_grid.as_ref().is_some_and(|g| g.layer.wl_surface() == layer.wl_surface()) {
            self.close_app_grid();
            return;
        }
        // The dock or top bar's output went away: put them back right away (niri's choice) and
        // on the main display once the new layout is applied.
        info!("layer surface closed by the compositor; re-creating");
        self.place_on(None, true);
        self.schedule_monitor_layout();
    }

    fn configure(&mut self, _: &Connection, _: &QueueHandle<Self>, layer: &LayerSurface, cfg: LayerSurfaceConfigure, _: u32) {
        if let Some(grid) = &mut self.app_grid {
            if grid.layer.wl_surface() == layer.wl_surface() {
                (grid.width, grid.height) = cfg.new_size;
                grid.configured = true;
                grid.full();
                self.present_app_grid();
                return;
            }
        }
        if layer.wl_surface() == self.status_layer.wl_surface() {
            self.status_width = cfg.new_size.0;
            self.status_configured = true;
            self.draw_status();
            return;
        }
        let (w, h) = cfg.new_size;
        if w > 0 {
            self.width = w;
        }
        if h > 0 && h != self.height {
            self.height = h;
            self.input_is_panel = None;
        }
        self.configured = true;
        self.draw();
    }
}

impl SeatHandler for Shell {
    fn seat_state(&mut self) -> &mut SeatState {
        &mut self.seat
    }

    fn new_seat(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_seat::WlSeat) {}

    fn new_capability(&mut self, _: &Connection, qh: &QueueHandle<Self>, seat: wl_seat::WlSeat, cap: Capability) {
        self.wl_seat.get_or_insert_with(|| seat.clone());
        if cap == Capability::Keyboard && self.keyboard.is_none() {
            match self.seat.get_keyboard(qh, &seat, None) {
                Ok(k) => self.keyboard = Some(k),
                Err(err) => warn!("no keyboard: {err}"),
            }
        }
        if cap == Capability::Pointer && self.pointer.is_none() {
            let surface = self.compositor.create_surface(qh);
            match self.seat.get_pointer_with_theme(qh, &seat, self.shm.wl_shm(), surface, ThemeSpec::default()) {
                Ok(p) => self.pointer = Some(p),
                Err(err) => warn!("no pointer: {err}"),
            }
        }
    }

    fn remove_capability(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_seat::WlSeat, cap: Capability) {
        if cap == Capability::Keyboard {
            if let Some(k) = self.keyboard.take() {
                k.release();
            }
        }
        if cap == Capability::Pointer {
            if let Some(p) = self.pointer.take() {
                p.pointer().release();
            }
        }
    }

    fn remove_seat(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_seat::WlSeat) {}
}

impl KeyboardHandler for Shell {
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

    fn leave(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_keyboard::WlKeyboard, surface: &wl_surface::WlSurface, _: u32) {
        // Focus moved elsewhere (e.g. another window was activated): close the grid.
        if self.app_grid.as_ref().is_some_and(|g| g.layer.wl_surface() == surface) {
            self.close_app_grid();
        }
    }

    fn press_key(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_keyboard::WlKeyboard, _: u32, event: KeyEvent) {
        if self.quick.is_shown() {
            let act = self.quick.key(event.keysym, event.utf8.as_deref());
            self.quick_act(act);
            return;
        }
        let Some(grid) = &mut self.app_grid else { return };
        let outcome = grid.key(event.keysym, event.utf8.as_deref());
        self.grid_outcome(outcome);
    }

    fn release_key(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_keyboard::WlKeyboard, _: u32, _: KeyEvent) {}

    fn update_modifiers(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_keyboard::WlKeyboard, _: u32, _: Modifiers, _: u32) {}
}

impl PointerHandler for Shell {
    fn pointer_frame(&mut self, conn: &Connection, _: &QueueHandle<Self>, _: &wl_pointer::WlPointer, events: &[PointerEvent]) {
        for ev in events {
            if let Some(grid) = &mut self.app_grid {
                if &ev.surface == grid.layer.wl_surface() {
                    let (x, y) = ev.position;
                    let outcome = match ev.kind {
                        PointerEventKind::Enter { .. } => {
                            if let Some(p) = &self.pointer {
                                let _ = p.set_cursor(conn, CursorIcon::Default);
                            }
                            grid.pointer_motion(x, y)
                        }
                        PointerEventKind::Motion { .. } => grid.pointer_motion(x, y),
                        PointerEventKind::Press { button: BTN_LEFT, .. } => grid.click(x, y),
                        PointerEventKind::Axis { vertical, horizontal, .. } => {
                            // Either direction turns pages; wheels report notches.
                            let (v, h) = (vertical, horizontal);
                            let a = if v.absolute.abs() >= h.absolute.abs() { v } else { h };
                            if a.discrete != 0 {
                                grid.scroll(a.absolute.signum() * 1., true)
                            } else if a.absolute != 0. {
                                grid.scroll(a.absolute, false)
                            } else {
                                Outcome::Nothing
                            }
                        }
                        _ => Outcome::Nothing,
                    };
                    self.grid_outcome(outcome);
                    continue;
                }
            }
            if let Some(menu) = &mut self.menu {
                if &ev.surface == menu.popup.wl_surface() {
                    let (x, y) = ev.position;
                    match ev.kind {
                        PointerEventKind::Enter { .. } | PointerEventKind::Motion { .. } => {
                            if let Some(p) = &self.pointer {
                                let _ = p.set_cursor(conn, CursorIcon::Default);
                            }
                            let hover = menu.hit(x, y);
                            if hover != menu.hover {
                                menu.hover = hover;
                                self.draw_menu();
                            }
                        }
                        PointerEventKind::Leave { .. } => {
                            menu.hover = None;
                            self.draw_menu();
                        }
                        PointerEventKind::Release { button: BTN_LEFT | BTN_RIGHT, .. } => {
                            if let Some(action) = menu.hit(x, y).and_then(|row| menu.action(row)) {
                                self.close_menu();
                                self.dock.perform(action);
                                self.input_is_panel = None;
                                self.redraw_if_visible();
                            }
                        }
                        _ => {}
                    }
                    continue;
                }
            }
            if self.quick.open.as_ref().is_some_and(|o| &ev.surface == o.popup.wl_surface()) {
                let (x, y) = ev.position;
                let q = &mut self.quick;
                let act = match ev.kind {
                    PointerEventKind::Enter { .. } => {
                        if let Some(p) = &self.pointer {
                            let _ = p.set_cursor(conn, CursorIcon::Default);
                        }
                        q.motion(x, y)
                    }
                    PointerEventKind::Motion { .. } => q.motion(x, y),
                    PointerEventKind::Leave { .. } => q.leave(),
                    PointerEventKind::Press { button: BTN_LEFT, .. } => q.press(x, y),
                    PointerEventKind::Release { button: BTN_LEFT, .. } => q.release(x, y),
                    PointerEventKind::Axis { vertical, .. } if vertical.discrete != 0 || vertical.absolute != 0. => {
                        q.scroll(x, y, vertical.discrete, vertical.absolute)
                    }
                    _ => quick::Act::None,
                };
                self.quick_act(act);
                continue;
            }
            if matches!(ev.kind, PointerEventKind::Release { button: BTN_LEFT, .. }) && self.quick.end_drag() {
                // A slider drag that ended outside the panel.
                self.draw_quick();
            }
            if &ev.surface == self.status_layer.wl_surface() {
                let (x, y) = ev.position;
                let hover = match ev.kind {
                    PointerEventKind::Leave { .. } => None,
                    _ => self.status.hit(x, y),
                };
                match ev.kind {
                    PointerEventKind::Enter { .. } => {
                        if let Some(p) = &self.pointer {
                            let _ = p.set_cursor(conn, CursorIcon::Default);
                        }
                    }
                    PointerEventKind::Press { button, serial, .. } => match hover {
                        Some(seg) if button == BTN_LEFT && !matches!(seg, status::Seg::Layout | status::Seg::Clock) => {
                            self.toggle_quick(Some(serial));
                        }
                        Some(seg) => self.status.click(seg, button),
                        None => {}
                    },
                    PointerEventKind::Axis { vertical, .. } => {
                        if let Some(seg) = hover {
                            if vertical.discrete != 0 || vertical.absolute.abs() > 0.5 {
                                self.status.scroll(seg, vertical.discrete < 0 || vertical.absolute < 0.);
                            }
                        }
                    }
                    _ => {}
                }
                if hover != self.status.hover {
                    self.status.hover = hover;
                    self.draw_status();
                }
                continue;
            }
            if &ev.surface != self.layer.wl_surface() {
                continue;
            }
            let (x, y) = ev.position;
            self.pointer_pos = Some((x, y));
            match ev.kind {
                PointerEventKind::Enter { .. } => {
                    debug!("pointer entered at {x:.0},{y:.0}");
                    if let Some(p) = &self.pointer {
                        let _ = p.set_cursor(conn, CursorIcon::Default);
                    }
                    self.set_wanted(true);
                    self.hover = self.dock.hit(self.height, x, y);
                }
                PointerEventKind::Leave { .. } => {
                    debug!("pointer left");
                    self.hover = None;
                    self.pointer_pos = None;
                    self.schedule_hide();
                    self.redraw_if_visible();
                }
                PointerEventKind::Motion { .. } => {
                    let hover = self.dock.hit(self.height, x, y);
                    if hover != self.hover {
                        self.hover = hover;
                        self.redraw_if_visible();
                    }
                }
                PointerEventKind::Press { button, serial, .. } => {
                    let Some(i) = self.dock.hit(self.height, x, y) else { continue };
                    match button {
                        BTN_LEFT if self.dock.is_apps_button(i) => self.toggle_app_grid(),
                        BTN_LEFT => self.dock.activate(i),
                        BTN_MIDDLE => self.dock.launch(i),
                        BTN_RIGHT => self.open_menu(i, serial),
                        _ => {}
                    }
                }
                _ => {}
            }
        }
    }
}

// lnome-shell has no toplevel windows; sctk's xdg-shell plumbing still wants the handler.
impl WindowHandler for Shell {
    fn request_close(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &Window) {}
    fn configure(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &Window, _: WindowConfigure, _: u32) {}
}

impl PopupHandler for Shell {
    fn configure(&mut self, _: &Connection, _: &QueueHandle<Self>, popup: &Popup, _: PopupConfigure) {
        if let Some(open) = &mut self.quick.open {
            if open.popup.wl_surface() == popup.wl_surface() {
                open.configured = true;
                self.draw_quick();
                return;
            }
        }
        if let Some(menu) = &mut self.menu {
            if menu.popup.wl_surface() == popup.wl_surface() {
                menu.configured = true;
                self.draw_menu();
            }
        }
    }

    fn done(&mut self, _: &Connection, _: &QueueHandle<Self>, popup: &Popup) {
        if self.quick.open.as_ref().is_some_and(|o| o.popup.wl_surface() == popup.wl_surface()) {
            self.quick_gone();
            return;
        }
        if self.menu.as_ref().is_some_and(|m| m.popup.wl_surface() == popup.wl_surface()) {
            self.close_menu();
        }
    }
}

impl OutputHandler for Shell {
    fn output_state(&mut self) -> &mut OutputState {
        &mut self.outputs
    }
    // Startup and hotplug both come through here: wait for the burst of events to settle, then
    // apply the layout saved for this set of monitors.
    fn new_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {
        self.schedule_monitor_layout();
    }
    fn update_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
    fn output_destroyed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {
        self.schedule_monitor_layout();
    }
}

impl ShmHandler for Shell {
    fn shm_state(&mut self) -> &mut Shm {
        &mut self.shm
    }
}

impl ProvidesRegistryState for Shell {
    fn registry(&mut self) -> &mut RegistryState {
        &mut self.registry
    }
    registry_handlers![OutputState, SeatState];
}

delegate_compositor!(Shell);
delegate_output!(Shell);
delegate_shm!(Shell);
delegate_seat!(Shell);
delegate_pointer!(Shell);
delegate_keyboard!(Shell);
delegate_layer!(Shell);
delegate_registry!(Shell);
delegate_xdg_shell!(Shell);
delegate_xdg_popup!(Shell);
