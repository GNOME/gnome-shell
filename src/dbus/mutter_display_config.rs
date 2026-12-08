use std::collections::HashMap;
use std::str::FromStr;
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};
use smithay::utils::Size;
use zbus::fdo::RequestNameFlags;
use zbus::object_server::SignalEmitter;
use zbus::zvariant::{self, OwnedValue, Type};
use zbus::{fdo, interface};

use super::Start;
use crate::backend::IpcOutputMap;
use crate::utils::is_laptop_panel;
use crate::utils::scale::supported_scales;

pub struct DisplayConfig {
    to_niri: calloop::channel::Sender<HashMap<String, Option<niri_config::Output>>>,
    ipc_outputs: Arc<Mutex<IpcOutputMap>>,
    /// lnome: the main display as last set from GNOME Settings (connector name). Until then it
    /// comes from the saved layouts (see `main_display`).
    primary: Arc<Mutex<Option<String>>>,
}

#[derive(Serialize, Type)]
pub struct Monitor {
    names: (String, String, String, String),
    modes: Vec<Mode>,
    properties: HashMap<String, OwnedValue>,
}

#[derive(Serialize, Type)]
pub struct Mode {
    id: String,
    width: i32,
    height: i32,
    refresh_rate: f64,
    preferred_scale: f64,
    supported_scales: Vec<f64>,
    properties: HashMap<String, OwnedValue>,
}

#[derive(Serialize, Type)]
pub struct LogicalMonitor {
    x: i32,
    y: i32,
    scale: f64,
    transform: u32,
    is_primary: bool,
    monitors: Vec<(String, String, String, String)>,
    properties: HashMap<String, OwnedValue>,
}

// ApplyMonitorsConfig
#[derive(Deserialize, Type)]
pub struct LogicalMonitorConfiguration {
    x: i32,
    y: i32,
    scale: f64,
    transform: u32,
    is_primary: bool,
    monitors: Vec<(String, String, HashMap<String, OwnedValue>)>,
}

#[interface(name = "org.gnome.Mutter.DisplayConfig")]
impl DisplayConfig {
    async fn get_current_state(
        &self,
    ) -> fdo::Result<(
        u32,
        Vec<Monitor>,
        Vec<LogicalMonitor>,
        HashMap<String, OwnedValue>,
    )> {
        // Construct the DBus response.
        let mut monitors = Vec::new();
        let mut logical_monitors = Vec::new();
        let main = self.main_display();

        for output in self.ipc_outputs.lock().unwrap().values() {
            // Loosely matches the check in Mutter.
            let c = &output.name;
            let is_laptop_panel = is_laptop_panel(c);
            let display_name = make_display_name(output, is_laptop_panel);

            let mut properties = HashMap::new();
            properties.insert(
                String::from("display-name"),
                OwnedValue::from(zvariant::Str::from(display_name)),
            );
            properties.insert(
                String::from("is-builtin"),
                OwnedValue::from(is_laptop_panel),
            );

            let mut modes: Vec<Mode> = output
                .modes
                .iter()
                .map(|m| {
                    let niri_ipc::Mode {
                        width,
                        height,
                        refresh_rate,
                        is_preferred,
                    } = *m;
                    let width = i32::from(width);
                    let height = i32::from(height);
                    let refresh_rate = refresh_rate as f64 / 1000.;

                    Mode {
                        id: format!("{width}x{height}@{refresh_rate:.3}"),
                        width,
                        height,
                        refresh_rate,
                        preferred_scale: 1.,
                        supported_scales: supported_scales(Size::from((width, height))).collect(),
                        properties: HashMap::from([(
                            String::from("is-preferred"),
                            OwnedValue::from(is_preferred),
                        )]),
                    }
                })
                .collect();
            if let Some(mode) = output.current_mode {
                modes[mode]
                    .properties
                    .insert(String::from("is-current"), OwnedValue::from(true));
            }

            let connector = c.clone();
            let model = output.model.clone();
            let make = output.make.clone();

            // Serial is used for session restore, so fall back to the connector name if it's
            // not available.
            let serial = output.serial.as_ref().unwrap_or(&connector).clone();

            let names = (connector, make, model, serial);

            if let Some(logical) = output.logical.as_ref() {
                let transform = match logical.transform {
                    niri_ipc::Transform::Normal => 0,
                    niri_ipc::Transform::_90 => 1,
                    niri_ipc::Transform::_180 => 2,
                    niri_ipc::Transform::_270 => 3,
                    niri_ipc::Transform::Flipped => 4,
                    niri_ipc::Transform::Flipped90 => 5,
                    niri_ipc::Transform::Flipped180 => 6,
                    niri_ipc::Transform::Flipped270 => 7,
                };

                logical_monitors.push(LogicalMonitor {
                    x: logical.x,
                    y: logical.y,
                    scale: logical.scale,
                    transform,
                    is_primary: main.as_deref() == Some(c.as_str()),
                    monitors: vec![names.clone()],
                    properties: HashMap::new(),
                });
            }

            monitors.push(Monitor {
                names,
                modes,
                properties,
            });
        }

        // Sort by connector.
        monitors.sort_unstable_by(|a, b| a.names.0.cmp(&b.names.0));
        logical_monitors.sort_unstable_by(|a, b| a.monitors[0].0.cmp(&b.monitors[0].0));

        let properties = HashMap::from([(String::from("layout-mode"), OwnedValue::from(1u32))]);
        Ok((0, monitors, logical_monitors, properties))
    }

    async fn apply_monitors_config(
        &self,
        _serial: u32,
        method: u32,
        logical_monitor_configs: Vec<LogicalMonitorConfiguration>,
        _properties: HashMap<String, OwnedValue>,
    ) -> fdo::Result<()> {
        let current_conf = self.ipc_outputs.lock().unwrap();
        let mut new_conf = HashMap::new();
        let mut primary = None;
        for requested_config in logical_monitor_configs {
            if requested_config.is_primary {
                primary = requested_config.monitors.first().map(|m| m.0.clone());
            }
            if requested_config.monitors.len() > 1 {
                return Err(zbus::fdo::Error::Failed(
                    "Mirroring is not yet supported".to_owned(),
                ));
            }
            for (connector, mode, _props) in requested_config.monitors {
                if !current_conf.values().any(|o| o.name == connector) {
                    return Err(zbus::fdo::Error::Failed(format!(
                        "Connector '{connector}' not found",
                    )));
                }
                new_conf.insert(
                    connector.clone(),
                    Some(niri_config::Output {
                        off: false,
                        name: connector,
                        scale: Some(niri_config::FloatOrInt(requested_config.scale)),
                        transform: match requested_config.transform {
                            0 => niri_ipc::Transform::Normal,
                            1 => niri_ipc::Transform::_90,
                            2 => niri_ipc::Transform::_180,
                            3 => niri_ipc::Transform::_270,
                            4 => niri_ipc::Transform::Flipped,
                            5 => niri_ipc::Transform::Flipped90,
                            6 => niri_ipc::Transform::Flipped180,
                            7 => niri_ipc::Transform::Flipped270,
                            x => {
                                return Err(zbus::fdo::Error::Failed(format!(
                                    "Unknown transform {x}",
                                )))
                            }
                        },
                        position: Some(niri_config::Position {
                            x: requested_config.x,
                            y: requested_config.y,
                        }),
                        mode: Some(niri_config::output::Mode {
                            custom: false,
                            mode: niri_ipc::ConfiguredMode::from_str(&mode).map_err(|e| {
                                zbus::fdo::Error::Failed(format!(
                                    "Could not parse mode '{mode}': {e}"
                                ))
                            })?,
                        }),
                        // FIXME: VRR
                        ..Default::default()
                    }),
                );
            }
        }
        if new_conf.is_empty() {
            return Err(zbus::fdo::Error::Failed(
                "At least one output must be enabled".to_owned(),
            ));
        }
        for output in current_conf.values() {
            if !new_conf.contains_key(&output.name) {
                new_conf.insert(output.name.clone(), None);
            }
        }
        if method == 0 {
            // 0 means "verify", so don't actually apply here
            return Ok(());
        }
        // lnome: method 2 is "persistent" (Settings → Displays → Keep Changes). Save it in
        // mutter's format; lnome-shell re-applies it at login and on hotplug (lnome-shell
        // src/monitors.rs).
        *self.primary.lock().unwrap() = primary.clone();
        if method == 2 {
            if let Err(err) = save_lnome_monitors_xml(&current_conf, &new_conf, primary.as_deref()) {
                warn!("error saving ~/.config/lnome/monitors.xml: {err:?}");
            }
        }
        if let Err(err) = self.to_niri.send(new_conf) {
            warn!("error sending message to niri: {err:?}");
            return Err(fdo::Error::Failed("internal error".to_owned()));
        }
        Ok(())
    }

    #[zbus(signal)]
    pub async fn monitors_changed(ctxt: &SignalEmitter<'_>) -> zbus::Result<()>;

    #[zbus(property)]
    fn power_save_mode(&self) -> i32 {
        -1
    }

    #[zbus(property)]
    fn set_power_save_mode(&self, _mode: i32) -> zbus::Result<()> {
        Err(zbus::Error::Unsupported)
    }

    #[zbus(property)]
    fn panel_orientation_managed(&self) -> bool {
        false
    }

    #[zbus(property)]
    fn apply_monitors_config_allowed(&self) -> bool {
        true
    }

    #[zbus(property)]
    fn night_light_supported(&self) -> bool {
        false
    }
}

impl DisplayConfig {
    pub fn new(
        to_niri: calloop::channel::Sender<HashMap<String, Option<niri_config::Output>>>,
        ipc_outputs: Arc<Mutex<IpcOutputMap>>,
    ) -> Self {
        Self {
            to_niri,
            ipc_outputs,
            primary: Arc::new(Mutex::new(None)),
        }
    }

    /// lnome: the main display: as set from Settings in this session if it's still connected,
    /// else as saved for the connected monitors (lnome's or GNOME's monitors.xml), else the
    /// laptop panel. lnome-shell puts the dock and top bar there.
    fn main_display(&self) -> Option<String> {
        let outputs: HashMap<String, niri_ipc::Output> = self
            .ipc_outputs
            .lock()
            .unwrap()
            .values()
            .map(|o| (o.name.clone(), o.clone()))
            .collect();
        let set = self.primary.lock().unwrap().clone();
        set.filter(|p| outputs.contains_key(p))
            .or_else(|| lnome_monitors::primary(&lnome_monitors::load_layouts(), &outputs))
    }
}

impl Start for DisplayConfig {
    fn start(self) -> anyhow::Result<zbus::blocking::Connection> {
        let conn = zbus::blocking::Connection::session()?;
        let flags = RequestNameFlags::AllowReplacement
            | RequestNameFlags::ReplaceExisting
            | RequestNameFlags::DoNotQueue;

        conn.object_server()
            .at("/org/gnome/Mutter/DisplayConfig", self)?;
        conn.request_name_with_flags("org.gnome.Mutter.DisplayConfig", flags)?;

        Ok(conn)
    }
}

// Adapted from Mutter.
fn make_display_name(output: &niri_ipc::Output, is_laptop_panel: bool) -> String {
    if is_laptop_panel {
        return String::from("Built-in display");
    }

    let make = &output.make;
    let model = &output.model;
    if let Some(diagonal) = output.physical_size.map(|(width_mm, height_mm)| {
        let diagonal = f64::hypot(f64::from(width_mm), f64::from(height_mm)) / 25.4;
        format_diagonal(diagonal)
    }) {
        format!("{make} {diagonal}")
    } else if model != "Unknown" {
        format!("{make} {model}")
    } else {
        make.clone()
    }
}

fn format_diagonal(diagonal_inches: f64) -> String {
    let known = [12.1, 13.3, 15.6];
    if let Some(d) = known.iter().find(|d| (*d - diagonal_inches).abs() < 0.1) {
        format!("{d:.1}″")
    } else {
        format!("{}″", diagonal_inches.round() as u32)
    }
}

// lnome: persistence for Settings → Displays, in mutter's monitors.xml format, so the same file
// shape works for GNOME's own ~/.config/monitors.xml. Only the fields lnome-shell reads are
// written (monitors are matched by product + serial).
fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

/// Sorted "product|serial" of every monitor in one `<configuration>` block.
fn configuration_key(conf: &str) -> Vec<String> {
    let inner = |s: &str, tag: &str| -> String {
        let (open, close) = (format!("<{tag}>"), format!("</{tag}>"));
        s.find(&open)
            .and_then(|a| {
                let rest = &s[a + open.len()..];
                rest.find(&close).map(|b| rest[..b].trim().to_owned())
            })
            .unwrap_or_default()
    };
    let mut key: Vec<String> = conf
        .split("<monitorspec>")
        .skip(1)
        .map(|spec| format!("{}|{}", inner(spec, "product"), inner(spec, "serial")))
        .collect();
    key.sort();
    key
}

fn save_lnome_monitors_xml(
    current: &IpcOutputMap,
    new_conf: &HashMap<String, Option<niri_config::Output>>,
    primary: Option<&str>,
) -> anyhow::Result<()> {
    use std::fmt::Write as _;

    let mut conf = String::from("  <configuration>\n");
    let mut enabled: Vec<_> = new_conf.values().flatten().collect();
    enabled.sort_by_key(|o| o.position.map(|p| (p.x, p.y)));
    for o in enabled {
        let Some(out) = current.values().find(|c| c.name == o.name) else {
            continue;
        };
        let pos = o.position.unwrap_or(niri_config::Position { x: 0, y: 0 });
        let scale = o.scale.map_or(1., |s| s.0);
        let _ = writeln!(conf, "    <logicalmonitor>");
        let _ = writeln!(conf, "      <x>{}</x>\n      <y>{}</y>\n      <scale>{scale}</scale>", pos.x, pos.y);
        if primary == Some(o.name.as_str()) {
            let _ = writeln!(conf, "      <primary>yes</primary>");
        }
        let (rotation, flipped) = match o.transform {
            niri_ipc::Transform::Normal => ("normal", false),
            niri_ipc::Transform::_90 => ("left", false),
            niri_ipc::Transform::_180 => ("upside_down", false),
            niri_ipc::Transform::_270 => ("right", false),
            niri_ipc::Transform::Flipped => ("normal", true),
            niri_ipc::Transform::Flipped90 => ("left", true),
            niri_ipc::Transform::Flipped180 => ("upside_down", true),
            niri_ipc::Transform::Flipped270 => ("right", true),
        };
        if rotation != "normal" || flipped {
            let _ = writeln!(
                conf,
                "      <transform>\n        <rotation>{rotation}</rotation>\n        <flipped>{}</flipped>\n      </transform>",
                if flipped { "yes" } else { "no" }
            );
        }
        let _ = writeln!(conf, "      <monitor>\n        <monitorspec>");
        let _ = writeln!(conf, "          <connector>{}</connector>", xml_escape(&out.name));
        let _ = writeln!(conf, "          <vendor>{}</vendor>", xml_escape(&out.make));
        let _ = writeln!(conf, "          <product>{}</product>", xml_escape(&out.model));
        let serial = out.serial.as_deref().unwrap_or("0x00000000");
        let _ = writeln!(conf, "          <serial>{}</serial>", xml_escape(serial));
        let _ = writeln!(conf, "        </monitorspec>");
        if let Some(mode) = &o.mode {
            let current_rate = out
                .current_mode
                .and_then(|i| out.modes.get(i))
                .map(|m| m.refresh_rate as f64 / 1000.);
            if let Some(rate) = mode.mode.refresh.or(current_rate) {
                let _ = writeln!(
                    conf,
                    "        <mode>\n          <width>{}</width>\n          <height>{}</height>\n          <rate>{rate:.3}</rate>\n        </mode>",
                    mode.mode.width, mode.mode.height
                );
            }
        }
        let _ = writeln!(conf, "      </monitor>\n    </logicalmonitor>");
    }
    conf.push_str("  </configuration>\n");

    let path = lnome_monitors::lnome_file();
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }

    // Keep saved configurations for other sets of monitors.
    let key = configuration_key(&conf);
    let old = std::fs::read_to_string(&path).unwrap_or_default();
    let mut out = String::from("<monitors version=\"2\">\n");
    out.push_str(&conf);
    for block in old.split("<configuration>").skip(1) {
        let Some(end) = block.find("</configuration>") else {
            continue;
        };
        let block = &block[..end];
        if configuration_key(block) != key {
            let _ = write!(out, "  <configuration>{block}</configuration>\n");
        }
    }
    out.push_str("</monitors>\n");

    let tmp = path.with_extension("xml.tmp");
    std::fs::write(&tmp, out)?;
    std::fs::rename(&tmp, &path)?;
    info!("saved the monitor layout to {path:?}");
    Ok(())
}

#[cfg(test)]
mod tests {
    use insta::assert_snapshot;

    use super::*;

    #[test]
    fn test_format_diagonal() {
        assert_snapshot!(format_diagonal(12.11), @"12.1″");
        assert_snapshot!(format_diagonal(13.28), @"13.3″");
        assert_snapshot!(format_diagonal(15.6), @"15.6″");
        assert_snapshot!(format_diagonal(23.2), @"23″");
        assert_snapshot!(format_diagonal(24.8), @"25″");
    }

    #[test]
    fn lnome_configuration_key_ignores_order_and_connector() {
        let a = "<monitorspec><connector>HDMI-1</connector><product>LF24T35</product><serial>H4</serial></monitorspec>\
                 <monitorspec><connector>eDP-1</connector><product>0x0838</product><serial>0x0</serial></monitorspec>";
        let b = "<monitorspec><connector>eDP-1</connector><product>0x0838</product><serial>0x0</serial></monitorspec>\
                 <monitorspec><connector>HDMI-A-1</connector><product>LF24T35</product><serial>H4</serial></monitorspec>";
        assert_eq!(super::configuration_key(a), super::configuration_key(b));
        assert_eq!(super::configuration_key(a).len(), 2);
    }
}
