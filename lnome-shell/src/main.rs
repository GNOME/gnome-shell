//! lnome-shell: lnome's desktop shell, a Wayland layer-shell client.
//!
//! For now it holds the auto-hiding side dock. It runs as its own small process (software
//! rendering, no GTK), talks to the compositor over niri's IPC, and a crash here never takes
//! the compositor down.

mod apps;
mod dock;
mod icons;
mod ipc;

use std::time::{Duration, Instant};

use smithay_client_toolkit::compositor::{CompositorHandler, CompositorState, Region};
use smithay_client_toolkit::output::{OutputHandler, OutputState};
use smithay_client_toolkit::reexports::calloop::channel::{self, Channel};
use smithay_client_toolkit::reexports::calloop::timer::{TimeoutAction, Timer};
use smithay_client_toolkit::reexports::calloop::{EventLoop, LoopHandle, RegistrationToken};
use smithay_client_toolkit::reexports::calloop_wayland_source::WaylandSource;
use smithay_client_toolkit::reexports::client::globals::registry_queue_init;
use smithay_client_toolkit::reexports::client::protocol::{wl_output, wl_pointer, wl_seat, wl_shm, wl_surface};
use smithay_client_toolkit::reexports::client::{Connection, QueueHandle};
use smithay_client_toolkit::registry::{ProvidesRegistryState, RegistryState};
use smithay_client_toolkit::seat::pointer::{
    CursorIcon, PointerData, PointerEvent, PointerEventKind, PointerHandler, ThemeSpec, ThemedPointer,
};
use smithay_client_toolkit::seat::{Capability, SeatHandler, SeatState};
use smithay_client_toolkit::shell::wlr_layer::{
    Anchor, KeyboardInteractivity, Layer, LayerShell, LayerShellHandler, LayerSurface, LayerSurfaceConfigure,
};
use smithay_client_toolkit::shell::WaylandSurface;
use smithay_client_toolkit::shm::slot::SlotPool;
use smithay_client_toolkit::shm::{Shm, ShmHandler};
use smithay_client_toolkit::{
    delegate_compositor, delegate_layer, delegate_output, delegate_pointer, delegate_registry, delegate_seat,
    delegate_shm, registry_handlers,
};
use tiny_skia::Pixmap;
use tracing::{debug, info, warn};

use crate::dock::Dock;

/// How long the slide in/out takes.
const ANIM: Duration = Duration::from_millis(160);
/// How long the dock stays after the pointer leaves it.
const HIDE_DELAY: Duration = Duration::from_millis(350);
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
    hide_timer: Option<RegistrationToken>,
    /// Input region currently set: true = whole panel, false = edge strip.
    input_is_panel: Option<bool>,
    /// `LNOME_DOCK_AUTOHIDE=0` keeps the dock always shown (until the settings app has a switch).
    autohide: bool,
}

fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "lnome_shell=info".into()),
        )
        .init();

    // Dev helper: `lnome-shell --icon NAME [SIZE]` resolves and renders one icon to /tmp-ish path.
    let args: Vec<String> = std::env::args().collect();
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

    let surface = compositor.create_surface(&qh);
    let layer = layer_shell.create_layer_surface(&qh, surface, Layer::Top, Some("lnome-dock"), None);
    layer.set_anchor(Anchor::LEFT | Anchor::TOP | Anchor::BOTTOM);
    layer.set_size(dock::SURFACE_W, 0);
    layer.set_exclusive_zone(0); // auto-hiding: windows go under it
    layer.set_keyboard_interactivity(KeyboardInteractivity::None);
    layer.commit();

    let pool = SlotPool::new((dock::SURFACE_W * 1080 * 4) as usize, &shm)?;

    let mut shell = Shell {
        registry: RegistryState::new(&globals),
        seat: SeatState::new(&globals, &qh),
        outputs: OutputState::new(&globals, &qh),
        shm,
        compositor,
        layer,
        pool,
        pointer: None,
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
        hide_timer: None,
        input_is_panel: None,
        autohide: std::env::var("LNOME_DOCK_AUTOHIDE").map_or(true, |v| v != "0"),
    };
    if !shell.autohide {
        shell.want_shown = true;
        shell.shown = 1.;
    }

    info!("lnome-shell running");
    loop {
        event_loop.dispatch(None, &mut shell)?;
    }
}

impl Shell {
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

    fn schedule_hide(&mut self) {
        if !self.autohide {
            return;
        }
        if let Some(token) = self.hide_timer.take() {
            self.handle.remove(token);
        }
        let token = self
            .handle
            .insert_source(Timer::from_duration(HIDE_DELAY), |_, _, shell: &mut Shell| {
                shell.hide_timer = None;
                shell.set_wanted(false);
                TimeoutAction::Drop
            })
            .ok();
        self.hide_timer = token;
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
    }

    fn transform_changed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: wl_output::Transform) {}

    fn frame(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: u32) {
        self.frame_pending = false;
        self.draw();
    }

    fn surface_enter(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: &wl_output::WlOutput) {}

    fn surface_leave(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: &wl_output::WlOutput) {}
}

impl LayerShellHandler for Shell {
    fn closed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &LayerSurface) {
        info!("layer surface closed by the compositor");
        std::process::exit(0);
    }

    fn configure(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &LayerSurface, cfg: LayerSurfaceConfigure, _: u32) {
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
        if cap == Capability::Pointer && self.pointer.is_none() {
            let surface = self.compositor.create_surface(qh);
            match self.seat.get_pointer_with_theme(qh, &seat, self.shm.wl_shm(), surface, ThemeSpec::default()) {
                Ok(p) => self.pointer = Some(p),
                Err(err) => warn!("no pointer: {err}"),
            }
        }
    }

    fn remove_capability(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_seat::WlSeat, cap: Capability) {
        if cap == Capability::Pointer {
            if let Some(p) = self.pointer.take() {
                p.pointer().release();
            }
        }
    }

    fn remove_seat(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_seat::WlSeat) {}
}

impl PointerHandler for Shell {
    fn pointer_frame(&mut self, conn: &Connection, _: &QueueHandle<Self>, _: &wl_pointer::WlPointer, events: &[PointerEvent]) {
        for ev in events {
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
                PointerEventKind::Press { button, .. } => {
                    let Some(i) = self.dock.hit(self.height, x, y) else { continue };
                    match button {
                        BTN_LEFT => self.dock.activate(i),
                        BTN_MIDDLE => self.dock.launch(i),
                        BTN_RIGHT => {
                            self.dock.toggle_pin(i);
                            self.input_is_panel = None;
                            self.redraw_if_visible();
                        }
                        _ => {}
                    }
                }
                _ => {}
            }
        }
    }
}

impl OutputHandler for Shell {
    fn output_state(&mut self) -> &mut OutputState {
        &mut self.outputs
    }
    fn new_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
    fn update_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
    fn output_destroyed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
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
delegate_layer!(Shell);
delegate_registry!(Shell);
