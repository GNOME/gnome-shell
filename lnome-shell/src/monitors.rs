//! Monitor layout: applies the arrangement saved by GNOME (or by GNOME Settings in lnome).
//!
//! Layouts are read from `~/.config/lnome/monitors.xml` (written by the compositor when you
//! press Apply in GNOME Settings → Displays) and then from GNOME's own `~/.config/monitors.xml`,
//! both in mutter's format. The first saved configuration whose monitors are exactly the
//! connected ones is applied through niri IPC, at startup and whenever a monitor is plugged in
//! or out. Monitors are matched by model and serial, not connector name: GNOME on X11 calls the
//! same port "HDMI-0", GNOME on Wayland "HDMI-1", and the kernel/lnome "HDMI-A-1".
//!
//! Mirrored setups (two monitors in one logical monitor) are skipped: niri can't mirror yet.

use std::collections::HashMap;
use std::fs;
use std::path::PathBuf;

use niri_ipc::{
    ConfiguredMode, ConfiguredPosition, ModeToSet, Output, OutputAction, PositionToSet, Reply, Request,
    Response, ScaleToSet, Transform,
};
use tracing::{debug, info, warn};

#[derive(Debug, Clone, PartialEq)]
pub struct Spec {
    pub connector: String,
    pub product: String,
    pub serial: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct MonitorConf {
    pub spec: Spec,
    pub mode: Option<(u16, u16, f64)>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Logical {
    pub x: i32,
    pub y: i32,
    pub scale: f64,
    pub transform: Transform,
    pub monitors: Vec<MonitorConf>,
}

pub type Layout = Vec<Logical>;

fn config_home() -> PathBuf {
    std::env::var_os("XDG_CONFIG_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".config"))
}

/// Inner text of every `<name>…</name>` (these tags never nest in monitors.xml).
fn blocks<'a>(s: &'a str, name: &str) -> Vec<&'a str> {
    let (open, close) = (format!("<{name}>"), format!("</{name}>"));
    let mut out = Vec::new();
    let mut rest = s;
    while let Some(start) = rest.find(&open) {
        let after = &rest[start + open.len()..];
        let Some(end) = after.find(&close) else { break };
        out.push(&after[..end]);
        rest = &after[end + close.len()..];
    }
    out
}

fn tag<'a>(s: &'a str, name: &str) -> Option<&'a str> {
    blocks(s, name).into_iter().next().map(str::trim)
}

pub fn parse(xml: &str) -> Vec<Layout> {
    blocks(xml, "configuration")
        .into_iter()
        .filter_map(|conf| {
            blocks(conf, "logicalmonitor")
                .into_iter()
                .map(|lm| {
                    let transform = tag(lm, "transform").map_or(Transform::Normal, |t| {
                        let flipped = tag(t, "flipped") == Some("yes");
                        match (tag(t, "rotation").unwrap_or("normal"), flipped) {
                            ("left", false) => Transform::_90,
                            ("upside_down", false) => Transform::_180,
                            ("right", false) => Transform::_270,
                            ("left", true) => Transform::Flipped90,
                            ("upside_down", true) => Transform::Flipped180,
                            ("right", true) => Transform::Flipped270,
                            (_, true) => Transform::Flipped,
                            _ => Transform::Normal,
                        }
                    });
                    let monitors = blocks(lm, "monitor")
                        .into_iter()
                        .filter_map(|m| {
                            let spec = tag(m, "monitorspec")?;
                            let mode = tag(m, "mode").and_then(|md| {
                                Some((tag(md, "width")?.parse().ok()?, tag(md, "height")?.parse().ok()?, tag(md, "rate")?.parse().ok()?))
                            });
                            Some(MonitorConf {
                                spec: Spec {
                                    connector: tag(spec, "connector")?.to_owned(),
                                    product: tag(spec, "product").unwrap_or_default().to_owned(),
                                    serial: tag(spec, "serial").unwrap_or_default().to_owned(),
                                },
                                mode,
                            })
                        })
                        .collect();
                    Some(Logical {
                        x: tag(lm, "x")?.parse().ok()?,
                        y: tag(lm, "y")?.parse().ok()?,
                        scale: tag(lm, "scale").and_then(|s| s.parse().ok()).unwrap_or(1.),
                        transform,
                        monitors,
                    })
                })
                .collect::<Option<Layout>>()
        })
        .collect()
}

fn no_serial(s: &str) -> bool {
    s.is_empty() || s.trim_start_matches("0x").chars().all(|c| c == '0') || s == "Unknown"
}

/// "HDMI-A-1" (kernel) and "HDMI-1" (mutter) are the same port.
fn same_connector(a: &str, b: &str) -> bool {
    let norm = |s: &str| s.replace("-A-", "-");
    norm(a) == norm(b)
}

fn matches(spec: &Spec, out: &Output) -> bool {
    let serial = out.serial.as_deref().unwrap_or("");
    spec.product == out.model && (spec.serial == serial || (no_serial(&spec.serial) && no_serial(serial)))
}

/// Finds the first layout whose monitors are exactly the connected outputs; returns, for each
/// output name, its logical monitor and mode.
pub fn find<'a>(layouts: &'a [Layout], outputs: &HashMap<String, Output>) -> Option<Vec<(String, &'a Logical, &'a MonitorConf)>> {
    'layouts: for layout in layouts {
        if layout.iter().any(|l| l.monitors.len() != 1) || layout.len() != outputs.len() {
            continue;
        }
        let mut used = Vec::new();
        let mut result = Vec::new();
        for logical in layout {
            let mc = &logical.monitors[0];
            let mut candidates: Vec<&Output> =
                outputs.values().filter(|o| !used.contains(&o.name) && matches(&mc.spec, o)).collect();
            // Two identical monitors: prefer the one on the same port.
            candidates.sort_by_key(|o| !same_connector(&o.name, &mc.spec.connector));
            let Some(out) = candidates.first() else { continue 'layouts };
            used.push(out.name.clone());
            result.push((out.name.clone(), logical, mc));
        }
        return Some(result);
    }
    None
}

fn request(req: Request) -> anyhow::Result<Response> {
    let path = std::env::var_os(niri_ipc::socket::SOCKET_PATH_ENV).ok_or_else(|| anyhow::anyhow!("NIRI_SOCKET not set"))?;
    let reply: Reply = niri_ipc::socket::Socket::connect_to(path)?.send(req)?;
    reply.map_err(anyhow::Error::msg)
}

/// Applies the saved layout for the connected monitors, if there is one.
pub fn apply_saved_layout(dry_run: bool) {
    let outputs = match request(Request::Outputs) {
        Ok(Response::Outputs(o)) => o,
        Ok(_) => return,
        Err(err) => return warn!("monitors: cannot list outputs: {err:#}"),
    };
    let home = config_home();
    let mut layouts = Vec::new();
    for file in [home.join("lnome/monitors.xml"), home.join("monitors.xml")] {
        if let Ok(xml) = fs::read_to_string(&file) {
            layouts.extend(parse(&xml));
        }
    }
    let Some(plan) = find(&layouts, &outputs) else {
        if dry_run {
            println!("no saved layout for the connected monitors");
        }
        debug!("monitors: no saved layout for the connected monitors");
        return;
    };
    for (name, logical, mc) in plan {
        let out = &outputs[&name];
        let mut actions = Vec::new();
        if let Some((width, height, rate)) = mc.mode {
            let current = out.current_mode.and_then(|i| out.modes.get(i));
            let same = current.is_some_and(|m| {
                m.width == width && m.height == height && (m.refresh_rate as f64 / 1000. - rate).abs() < 0.01
            });
            if !same {
                actions.push(OutputAction::Mode {
                    mode: ModeToSet::Specific(ConfiguredMode {
                        width,
                        height,
                        refresh: Some(rate),
                    }),
                });
            }
        }
        let cur = out.logical.as_ref();
        if cur.is_none_or(|l| (l.scale - logical.scale).abs() > 1e-6) {
            actions.push(OutputAction::Scale {
                scale: ScaleToSet::Specific(logical.scale),
            });
        }
        if cur.is_none_or(|l| l.transform != logical.transform) {
            actions.push(OutputAction::Transform {
                transform: logical.transform,
            });
        }
        if cur.is_none_or(|l| l.x != logical.x || l.y != logical.y) {
            actions.push(OutputAction::Position {
                position: PositionToSet::Specific(ConfiguredPosition {
                    x: logical.x,
                    y: logical.y,
                }),
            });
        }
        if dry_run {
            println!("{name}: {actions:?}");
            continue;
        }
        if !actions.is_empty() {
            info!("monitors: applying saved layout to {name}: {actions:?}");
        }
        for action in actions {
            if let Err(err) = request(Request::Output {
                output: name.clone(),
                action,
            }) {
                warn!("monitors: {name}: {err:#}");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const GNOME: &str = r#"<monitors version="2">
  <configuration>
    <logicalmonitor><x>0</x><y>0</y><scale>1</scale><primary>yes</primary>
      <monitor><monitorspec><connector>HDMI-1</connector><vendor>SAM</vendor><product>LF24T35</product><serial>H4ZN904635</serial></monitorspec>
        <mode><width>1920</width><height>1080</height><rate>60.000</rate></mode></monitor></logicalmonitor>
    <logicalmonitor><x>1920</x><y>0</y><scale>1</scale>
      <monitor><monitorspec><connector>eDP-1</connector><vendor>BOE</vendor><product>0x0838</product><serial>0x00000000</serial></monitorspec>
        <mode><width>1920</width><height>1080</height><rate>59.998</rate></mode></monitor></logicalmonitor>
  </configuration>
  <configuration>
    <logicalmonitor><x>0</x><y>0</y><scale>1</scale>
      <transform><rotation>left</rotation><flipped>no</flipped></transform>
      <monitor><monitorspec><connector>eDP-1</connector><vendor>BOE</vendor><product>0x0838</product><serial>0x00000000</serial></monitorspec>
        <mode><width>1920</width><height>1080</height><rate>59.998</rate></mode></monitor></logicalmonitor>
  </configuration>
</monitors>"#;

    fn output(name: &str, model: &str, serial: Option<&str>) -> Output {
        Output {
            name: name.into(),
            make: String::new(),
            model: model.into(),
            serial: serial.map(Into::into),
            physical_size: None,
            modes: Vec::new(),
            current_mode: None,
            is_custom_mode: false,
            vrr_supported: false,
            vrr_enabled: false,
            logical: None,
        }
    }

    #[test]
    fn parses_and_matches_by_model_and_serial() {
        let layouts = parse(GNOME);
        assert_eq!(layouts.len(), 2);
        assert_eq!(layouts[1][0].transform, Transform::_90);

        // Both monitors connected, with kernel connector names: first configuration.
        let outputs = HashMap::from([
            ("HDMI-A-1".to_owned(), output("HDMI-A-1", "LF24T35", Some("H4ZN904635"))),
            ("eDP-1".to_owned(), output("eDP-1", "0x0838", None)),
        ]);
        let plan = find(&layouts, &outputs).unwrap();
        let samsung = plan.iter().find(|(n, _, _)| n == "HDMI-A-1").unwrap();
        assert_eq!((samsung.1.x, samsung.1.y), (0, 0));
        let laptop = plan.iter().find(|(n, _, _)| n == "eDP-1").unwrap();
        assert_eq!(laptop.1.x, 1920);

        // Laptop alone: the second configuration.
        let outputs = HashMap::from([("eDP-1".to_owned(), output("eDP-1", "0x0838", None))]);
        let plan = find(&layouts, &outputs).unwrap();
        assert_eq!(plan[0].1.transform, Transform::_90);

        // An unknown monitor: no saved layout.
        let outputs = HashMap::from([("DP-1".to_owned(), output("DP-1", "OTHER", Some("1")))]);
        assert!(find(&layouts, &outputs).is_none());
    }
}
