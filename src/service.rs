//! The session task is the only writer to the device. Local selection changes
//! coalesce while a device is slow. Every reconnect starts with a new baseline.
use crate::{
    clip::Clip,
    desktop::{Changes, Desktop},
    history::History,
    phone::{Connection, Phone},
};
use anyhow::{Context, Result, bail};
use std::{
    path::PathBuf,
    time::{Duration, Instant},
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{UnixListener, UnixStream},
    sync::watch,
    time::{sleep, timeout},
};
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Activity {
    Sent,
    Received,
}
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Phase {
    Searching,
    Listening,
    Upload,
    Download,
}
#[derive(Clone, Default)]
pub struct State {
    pub link: Option<Connection>,
    pub paused: bool,
    pub listening: bool,
    pub shutting_down: bool,
    pub radio: Option<String>,
    pub allowed: Vec<(String, String)>,
    pub history: History,
    pub activity: Option<(Activity, Instant)>,
    pub cancel: Option<String>,
    pub transfer: Option<(String, Phase, Instant)>,
    pub sent: usize,
    pub received: usize,
}
pub type Shared = watch::Sender<State>;
impl State {
    // Heartbeats refresh the session, but only entering a transfer starts a ripple.
    fn transfer_update(&mut self, id: &str, phase: Phase, now: Instant) {
        if !matches!(&self.transfer, Some((old, previous, _)) if old == id && *previous == phase) {
            match phase {
                Phase::Upload => self.activity = Some((Activity::Sent, now)),
                Phase::Download => self.activity = Some((Activity::Received, now)),
                Phase::Searching | Phase::Listening => {}
            }
        }
        self.transfer = Some((id.to_owned(), phase, now));
    }
    pub fn status(&self) -> String {
        format!(
            "{} · {} · {} sent · {} received",
            self.link.as_ref().map_or_else(
                || "Disconnected".into(),
                |c| format!("{} · {}", c.name, c.transport)
            ),
            if self.paused { "paused" } else { "sync on" },
            self.sent,
            self.received
        )
    }
    fn report(&self, color: bool) -> String {
        let ansi = |style: &'static str| if color { style } else { "" };
        let reset = ansi("\x1b[0m");
        let cyan = ansi("\x1b[1;36m");
        let blue = ansi("\x1b[1;34m");
        let green = ansi("\x1b[1;32m");
        let amber = ansi("\x1b[1;33m");
        let violet = ansi("\x1b[1;35m");
        let mut out = if let Some(c) = &self.link {
            let detail = if c.detail.is_empty() {
                String::new()
            } else {
                format!("\n    {}", c.detail)
            };
            let latency = c.response.map_or_else(String::new, |r| {
                format!(" · {cyan}{:.1} ms{reset}", r.as_secs_f64() * 1000.)
            });
            format!(
                "  {cyan}● {}{reset}{detail}\n\n    Connection   {violet}{}{reset}{latency}",
                c.name, c.transport
            )
        } else {
            format!("  {amber}○ Disconnected{reset}\n")
        };
        let (tone, sync) = if self.paused {
            (amber, "Paused")
        } else if self.link.is_some() {
            (green, "On")
        } else {
            (amber, "Waiting")
        };
        out.push_str(&format!(
            "\n    Clipboard    {tone}{sync}{reset}\n    {blue}↑{reset} Sent       {blue}{}{reset}\n    {green}↓{reset} Received   {green}{}{reset}",
            self.sent, self.received
        ));
        if self.listening {
            let status = if self.radio.is_some() {
                "Listening"
            } else {
                "Starting…"
            };
            out.push_str(&format!("\n    AirDrop      {cyan}{status}{reset}"));
        }
        out
    }
    fn record(&mut self, direction: Activity, clip: Clip) {
        match direction {
            Activity::Sent => self.sent += 1,
            Activity::Received => self.received += 1,
        }
        self.activity = Some((direction, Instant::now()));
        self.history.remember(clip)
    }
}
fn socket() -> Result<PathBuf> {
    Ok(
        PathBuf::from(std::env::var_os("XDG_RUNTIME_DIR").context("missing XDG_RUNTIME_DIR")?)
            .join("continuity.sock"),
    )
}
pub async fn request(line: &str) -> Result<String> {
    let mut conn = UnixStream::connect(socket()?)
        .await
        .context("start continuity first")?;
    conn.write_all(line.as_bytes()).await?;
    conn.shutdown().await?;
    let mut response = String::new();
    conn.read_to_string(&mut response).await?;
    if let Some(message) = response.strip_prefix("error ") {
        bail!("{message}")
    }
    Ok(response)
}
pub fn send(line: String) {
    tokio::spawn(async move {
        let _ = request(&line).await;
    });
}
fn action(
    cmd: &str,
    state: &Shared,
    desktop: &Desktop,
    restore: &watch::Sender<Option<Clip>>,
) -> Result<String> {
    let (verb, arg) = cmd.split_once(' ').unwrap_or((cmd, ""));
    match verb {
        "airdrop-link" => return Ok(state.borrow().radio.clone().unwrap_or_default()),
        "airdrop-toggle" => {
            let enable = !state.borrow().listening;
            let path = crate::transfer::preference();
            if enable {
                std::fs::write(path, "on")?;
            } else if path.exists() {
                std::fs::remove_file(path)?;
            }
            state.send_modify(|s| s.listening = enable);
        }
        "airdrop-forget" => {
            crate::allowlist::forget(arg)?;
            state.send_modify(|s| s.allowed = crate::allowlist::entries());
        }
        "transfer" => {
            let (id, phase) = arg.split_once(' ').unwrap_or((arg, "search"));
            let phase = match phase {
                "listen" => Phase::Listening,
                "up" => Phase::Upload,
                "down" => Phase::Download,
                _ => Phase::Searching,
            };
            if state.borrow().cancel.as_deref() == Some(id) {
                return Ok("stop".into());
            }
            state.send_modify(|s| {
                s.transfer_update(id, phase, Instant::now());
            })
        }
        "cancel" => state.send_modify(|s| s.cancel = s.transfer.take().map(|(id, _, _)| id)),
        "status" => return Ok(state.borrow().report(arg == "color")),
        "history" => {
            return Ok(state
                .borrow()
                .history
                .list()
                .filter(|e| {
                    e.clip
                        .text()
                        .is_some_and(|s| s.to_lowercase().contains(&arg.to_lowercase()))
                        || e.clip.label().to_lowercase().contains(&arg.to_lowercase())
                })
                .map(|e| {
                    format!(
                        "{} {}{}",
                        e.id,
                        if e.pinned { "* " } else { "" },
                        e.clip.label()
                    )
                })
                .collect::<Vec<_>>()
                .join("\n"));
        }
        "pause" | "resume" | "toggle" => state.send_modify(|s| {
            s.paused = match verb {
                "toggle" => !s.paused,
                _ => verb == "pause",
            };
            s.activity = None;
        }),
        "clear" => state.send_modify(|s| s.history.entries.clear()),
        "restore" | "pin" | "delete" => {
            let id = arg.parse()?;
            let clip = state
                .borrow()
                .history
                .find(id)
                .context("history entry expired")?
                .clip
                .clone();
            match verb {
                "restore" => {
                    desktop.publish(&clip)?;
                    restore.send_replace(Some(clip));
                }
                "pin" => state.send_modify(|s| {
                    if let Some(e) = s.history.entries.iter_mut().find(|e| e.id == id) {
                        e.pinned = !e.pinned
                    }
                }),
                _ => state.send_modify(|s| s.history.entries.retain(|e| e.id != id)),
            }
        }
        _ => bail!("unknown action"),
    }
    Ok("ok".into())
}
async fn serve(
    mut conn: UnixStream,
    state: Shared,
    desktop: Desktop,
    restore: watch::Sender<Option<Clip>>,
) -> Result<()> {
    let mut msg = String::new();
    (&mut conn).take(4097).read_to_string(&mut msg).await?;
    anyhow::ensure!(msg.len() <= 4096, "request too long");
    let reply = action(&msg, &state, &desktop, &restore).unwrap_or_else(|e| format!("error {e}"));
    conn.write_all(reply.as_bytes()).await?;
    Ok(())
}
pub async fn run(usb: bool) -> Result<()> {
    let path = socket()?;
    let lock = std::fs::File::create(path.with_extension("lock"))?;
    lock.try_lock().context("continuity already running")?;
    if path.exists() {
        std::fs::remove_file(&path)?
    }
    let listener = UnixListener::bind(&path)?;
    let (desktop, mut changes) = Desktop::start()?;
    let (state, rx) = watch::channel(State {
        listening: crate::transfer::preference().is_file(),
        allowed: crate::allowlist::entries(),
        ..Default::default()
    });
    let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
    let monitor = tokio::spawn(crate::transfer::monitor(state.clone()));
    let shutdown = async {
        tokio::select! {
            _=term.recv()=>{},
            _=tokio::signal::ctrl_c()=>{},
        }
    };
    tokio::pin!(shutdown);
    let (restore, mut restores) = watch::channel(None);
    let (outgoing, events) = watch::channel(None);
    tokio::spawn(crate::tray::run(rx));
    tokio::spawn(crate::proximity::monitor());
    let worker = synchronize(usb, desktop.clone(), state.clone(), events);
    tokio::pin!(worker);
    loop {
        let next = tokio::select! {
            _ = &mut worker => bail!("sync stopped"),
            _ = &mut shutdown=>{
                // Leave the persisted preference intact across service restarts.
                state.send_modify(|s|{s.listening=false;s.shutting_down=true;});
                timeout(Duration::from_secs(15),monitor).await??;
                return Ok(());
            }
            changed = changes.changed() => {
                changed.context("desktop watcher stopped")?;
                changes.borrow_and_update().clone()
            }
            changed = restores.changed() => {
                changed?;
                restores.borrow_and_update().clone()
            }
            client = listener.accept() => {
                let (conn, _) = client?;
                let future = serve(conn, state.clone(), desktop.clone(), restore.clone());
                tokio::spawn(timeout(Duration::from_secs(3), future));
                continue
            }
        };
        if state.borrow().paused {
            outgoing.send_replace(None);
            continue;
        }
        if let Some(clip) = &next {
            state.send_modify(|s| s.history.remember(clip.clone()))
        }
        outgoing.send_replace(next);
    }
}
async fn synchronize(usb: bool, desktop: Desktop, state: Shared, mut events: Changes) {
    loop {
        if let Ok(Ok(mut p)) = timeout(Duration::from_secs(120), Phone::connect(usb)).await {
            events.mark_unchanged();
            state.send_modify(|s| s.link = Some(p.connection.clone()));
            if session(&mut p, &desktop, &state, &mut events)
                .await
                .is_err()
            {
                eprintln!("Clipboard session interrupted")
            }
            state.send_modify(|s| s.link = None);
        }
        sleep(Duration::from_secs(3)).await;
    }
}
async fn session(
    p: &mut Phone,
    desktop: &Desktop,
    state: &Shared,
    events: &mut Changes,
) -> Result<()> {
    loop {
        tokio::select! {
            biased;
            changed = events.changed() => {
                changed?;
                let latest = events.borrow_and_update().clone();
                if let Some(clip) = latest && !state.borrow().paused
                    && (clip.text().is_some() || clip.get(crate::clip::PNG).is_some()) {
                    timeout(Duration::from_secs(30), p.write(&clip)).await??;
                    state.send_modify(|s| s.record(Activity::Sent, clip));
                }
                continue
            }
            event = p.events.changed() => { event?; }
            _ = sleep(Duration::from_secs(15)) => {}
        }
        if state.borrow().paused {
            timeout(Duration::from_secs(10), p.baseline()).await??;
        } else {
            let clip = timeout(Duration::from_secs(90), p.read()).await??;
            if let Some(clip) = clip
                && !events.has_changed()?
                && !state.borrow().paused
            {
                desktop.publish(&clip)?;
                state.send_modify(|s| s.record(Activity::Received, clip));
            }
        }
        // Latency only appears on demand. Avoid redrawing the tray on idle polls.
        state.send_if_modified(|s| {
            if let Some(link) = s.link.as_mut() {
                link.response = p.connection.response;
            }
            false
        });
    }
}

#[test]
fn status_report() {
    let mut s = State::default();
    assert!(s.report(false).contains("Waiting"));
    s.link = Some(Connection {
        name: "Phone".into(),
        transport: "LAN",
        response: Some(Duration::from_millis(6)),
        ..Default::default()
    });
    assert!(s.report(false).contains("LAN · 6.0 ms"));
    assert!(!s.report(false).contains('\x1b'));
    s.paused = true;
    assert!(s.report(true).contains("\x1b[1;33mPaused"));
    assert!(s.report(true).contains("\x1b[1;34m↑"));
    assert!(s.report(true).contains("\x1b[1;32m↓"));
    assert!(s.report(true).contains('\x1b'));
}

#[test]
fn transfer_heartbeat_does_not_restart_motion() {
    let mut state = State::default();
    let start = Instant::now();
    state.transfer_update("a", Phase::Searching, start);
    assert!(state.activity.is_none());
    state.transfer_update("a", Phase::Upload, start);
    let later = start + Duration::from_millis(700);
    state.transfer_update("a", Phase::Upload, later);
    assert!(matches!(state.activity,Some((Activity::Sent,t)) if t==start));
    state.transfer_update("b", Phase::Download, later);
    assert!(matches!(state.activity,Some((Activity::Received,t)) if t==later));
}
