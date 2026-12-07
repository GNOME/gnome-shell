//! Talking to the compositor over niri's IPC socket ($NIRI_SOCKET).

use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::thread;
use std::time::Duration;

use anyhow::Context;
use niri_ipc::{Action, Event, Reply, Request};
use smithay_client_toolkit::reexports::calloop::channel::Sender;
use tracing::{debug, warn};

fn socket_path() -> anyhow::Result<PathBuf> {
    std::env::var_os(niri_ipc::socket::SOCKET_PATH_ENV)
        .map(PathBuf::from)
        .context("NIRI_SOCKET is not set: lnome-shell must run inside lnome")
}

/// Sends one action and waits for the compositor's answer.
pub fn action(action: Action) {
    let result = (|| -> anyhow::Result<()> {
        let mut socket = niri_ipc::socket::Socket::connect_to(socket_path()?)?;
        match socket.send(Request::Action(action))? {
            Ok(_) => Ok(()),
            Err(msg) => anyhow::bail!(msg),
        }
    })();
    if let Err(err) = result {
        warn!("IPC action failed: {err:#}");
    }
}

/// Streams compositor events into the main loop from a background thread.
///
/// Lines that don't parse (e.g. events from a newer compositor) are skipped. If the stream ends,
/// it reconnects after a second; when the compositor is really gone, the Wayland connection
/// dies as well and the whole process exits.
pub fn spawn_event_thread(tx: Sender<Event>) -> anyhow::Result<()> {
    let path = socket_path()?;
    thread::Builder::new().name("niri-events".into()).spawn(move || loop {
        if let Err(err) = stream_events(&path, &tx) {
            if err.is::<std::sync::mpsc::SendError<Event>>() {
                return; // Main loop is gone.
            }
            warn!("event stream: {err:#}");
        }
        thread::sleep(Duration::from_secs(1));
    })?;
    Ok(())
}

fn stream_events(path: &PathBuf, tx: &Sender<Event>) -> anyhow::Result<()> {
    let mut stream = UnixStream::connect(path)?;
    let mut req = serde_json::to_string(&Request::EventStream)?;
    req.push('\n');
    stream.write_all(req.as_bytes())?;
    stream.shutdown(std::net::Shutdown::Write)?;

    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    reader.read_line(&mut line)?;
    let reply: Reply = serde_json::from_str(&line).context("bad EventStream reply")?;
    reply.map_err(anyhow::Error::msg)?;

    loop {
        line.clear();
        if reader.read_line(&mut line)? == 0 {
            anyhow::bail!("compositor closed the event stream");
        }
        match serde_json::from_str::<Event>(&line) {
            Ok(event) => tx.send(event)?,
            Err(err) => debug!("skipping unknown event: {err}"),
        }
    }
}
