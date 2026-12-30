//! File transfer runs as the desktop user. The radio helper sees no file paths
//! or transfer requests and lives only as long as its stdin pipe.
use crate::receiver::{Options, Receiver, ReceiverEvent};
use crate::service::Shared;
use anyhow::{Context, Result, bail, ensure};
use owly_airdrop::{
    driver::{
        mdns::Mdns,
        sender::{Event, Payload, Sender},
        tls::Identity,
    },
    proto::{
        mdns::{BrowseEvent, Burst, RECEIVER_FLAGS, Service},
        messages::Offer,
        receiver,
        sender::{self, Outcome},
    },
};
use std::{
    io::IsTerminal,
    net::{Ipv6Addr, SocketAddrV6},
    path::PathBuf,
    process::Stdio,
    time::Duration,
};
use tokio::{
    io::{AsyncBufReadExt, BufReader},
    process::Command as Process,
    time::timeout,
};
use tokio_util::task::AbortOnDropHandle;

const HELPER: &str = "/usr/local/libexec/continuity-radio";
#[derive(clap::Subcommand)]
pub enum Command {
    /// Check the radio profile without taking the interface.
    Doctor,
    /// Pick a nearby receiver. Omit paths for a graphical file picker.
    Send { paths: Vec<PathBuf> },
    /// Advertise until one accepted transfer completes.
    Receive {
        #[arg(long)]
        directory: Option<PathBuf>,
        /// Accept the first valid offer from any nearby sender without prompting.
        #[arg(long)]
        auto_accept: bool,
    },
}
pub fn launch(send: bool) {
    tokio::spawn(async move {
        let Ok(exe) = std::env::current_exe() else {
            return;
        };
        let result = Process::new(exe)
            .args(["drop", if send { "send" } else { "receive" }])
            .stdin(Stdio::null())
            .status()
            .await;
        if !result.is_ok_and(|s| s.success()) {
            let _ = Process::new("notify-send")
                .args([
                    "Continuity",
                    "AirDrop stopped. Run continuity drop doctor to check the radio.",
                ])
                .status()
                .await;
        }
    });
}
fn safe(s: &str) -> String {
    s.chars()
        .filter(|c| !c.is_control() && !matches!(c,'\u{202a}'..='\u{202e}'|'\u{2066}'..='\u{2069}'))
        .take(100)
        .collect()
}
pub(crate) async fn confirm(question: &str) -> bool {
    if std::io::stdin().is_terminal() {
        eprintln!("{question} [y/N]");
        // A blocking Tokio stdin read would keep the runtime alive on Ctrl-C.
        let (tx, rx) = tokio::sync::oneshot::channel();
        std::thread::spawn(move || {
            let mut line = String::new();
            let ok = std::io::stdin().read_line(&mut line).is_ok()
                && line.trim().eq_ignore_ascii_case("y");
            let _ = tx.send(ok);
        });
        return rx.await.unwrap_or(false);
    }
    Process::new("zenity")
        .args([
            "--question",
            "--no-markup",
            "--title=Continuity",
            "--text",
            question,
        ])
        .kill_on_drop(true)
        .status()
        .await
        .is_ok_and(|s| s.success())
}
async fn pick() -> Result<PathBuf> {
    let picked = Process::new("zenity")
        .args(["--file-selection", "--title=Send with AirDrop"])
        .output()
        .await?;
    ensure!(picked.status.success(), "selection cancelled");
    Ok(String::from_utf8(picked.stdout)?
        .trim_end_matches('\n')
        .into())
}
struct Link {
    index: u32,
    addr: Ipv6Addr,
}
impl Link {
    fn mdns(&self) -> Mdns {
        Mdns::new(self.index).with_burst(Some(Burst {
            count: 64,
            interval: Duration::from_micros(16400),
            pause: Duration::from_secs(3),
        }))
    }
}
pub async fn run(mut command: Command) -> Result<()> {
    if matches!(command, Command::Doctor) {
        let peer = std::env::current_exe()?.with_file_name("continuity-radio");
        let status = Process::new(peer).arg("doctor").status().await?;
        ensure!(status.success(), "radio check failed");
        ensure!(
            std::path::Path::new(HELPER).is_file(),
            "run make install-radio"
        );
        return Ok(());
    }
    if let Command::Send { paths } = &mut command {
        if paths.is_empty() {
            paths.push(pick().await?)
        }
        for path in paths {
            let m = path.symlink_metadata()?;
            ensure!(m.is_file(), "only regular files are supported");
        }
    }
    if matches!(command, Command::Send { .. })
        && let Ok(Ok(line)) = timeout(
            Duration::from_millis(400),
            crate::service::request("airdrop-link"),
        )
        .await
        && !line.is_empty()
    {
        return interactive(command, &parse_link(&line)?, "").await;
    }
    radio_session(Session::Once(command)).await
}

fn parse_link(line: &str) -> Result<Link> {
    let (index, addr) = line.split_once(' ').context("invalid radio response")?;
    Ok(Link {
        index: index.parse()?,
        addr: addr.parse()?,
    })
}

async fn interactive(command: Command, link: &Link, identity: &str) -> Result<()> {
    let mut ticker = tokio::time::interval(Duration::from_millis(700));
    let session_id = id();
    let (progress, mut phase) = tokio::sync::watch::channel("search");
    let transfer = async {
        match command {
            Command::Send { paths } => send(link, paths, progress.clone()).await,
            Command::Receive {
                directory,
                auto_accept,
            } => {
                receive(
                    link,
                    directory,
                    auto_accept,
                    identity,
                    ReceiverUi::Once(&progress),
                )
                .await
            }
            Command::Doctor => unreachable!(),
        }
    };
    tokio::pin!(transfer);
    loop {
        let done = tokio::select! {
            result = &mut transfer => Some(result),
            _ = ticker.tick() => None,
            _ = phase.changed()=>None,
        };
        // Send a final update even if a small transfer beat the first tick.
        let msg = format!("transfer {session_id} {}", *phase.borrow_and_update());
        if let Ok(Ok(response)) =
            timeout(Duration::from_millis(200), crate::service::request(&msg)).await
            && response == "stop"
        {
            return Ok(());
        }
        if let Some(result) = done {
            return result;
        }
    }
}

pub fn preference() -> PathBuf {
    crate::tunnel::home().join("airdrop-listen")
}

pub async fn monitor(state: Shared) {
    let mut changes = state.subscribe();
    loop {
        if changes
            .wait_for(|s| s.listening || s.shutting_down)
            .await
            .is_err()
            || state.borrow().shutting_down
        {
            return;
        }
        let mut failures = 0;
        loop {
            let result = radio_session(Session::Listen(&state)).await;
            if state.borrow().radio.is_some() {
                failures = 0;
            } else {
                failures += 1;
            }
            state.send_modify(|s| {
                s.radio = None;
                s.incoming = false;
            });
            if !state.borrow().listening {
                break;
            }
            if let Err(e) = result {
                eprintln!("AirDrop receiver: {e:#}");
            }
            if failures == 2 {
                let _ = Process::new("notify-send")
                    .args(["Continuity", "AirDrop unavailable. Check Wi-Fi and radio authorization. Retrying while enabled."])
                    .status().await;
            }
            if timeout(
                Duration::from_secs(if failures < 2 { 5 } else { 60 }),
                changes.wait_for(|s| !s.listening),
            )
            .await
            .is_ok()
            {
                break;
            }
        }
    }
}

enum Session<'a> {
    Once(Command),
    Listen(&'a Shared),
}

async fn radio_session(session: Session<'_>) -> Result<()> {
    let state = match session {
        Session::Listen(s) => Some(s),
        Session::Once(_) => None,
    };
    let runtime =
        PathBuf::from(std::env::var_os("XDG_RUNTIME_DIR").context("missing XDG_RUNTIME_DIR")?);
    let (_lock, identity) = radio_identity(&runtime)?;
    let receiving = !matches!(session, Session::Once(Command::Send { .. }));
    let mode = if state.is_some() { "listen" } else { "lease" };
    let mut launcher = if state.is_some()
        && Process::new("sudo")
            .args(["-n", "/usr/bin/true"])
            .status()
            .await
            .is_ok_and(|s| s.success())
    {
        let mut cmd = Process::new("sudo");
        cmd.arg("-n");
        cmd
    } else if std::io::stdin().is_terminal() {
        Process::new("sudo")
    } else {
        Process::new("pkexec")
    };
    let mut child = launcher
        .args([HELPER, mode])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()?;
    let lease = child.stdin.take().context("missing lease pipe")?;
    let mut lines = BufReader::new(child.stdout.take().context("no radio pipe")?).lines();
    let transfer = async {
        let first = lines.next_line().await?.context("radio setup failed")?;
        let link = parse_link(&first)?;
        match session {
            Session::Listen(s) => {
                receive(&link, None, false, &identity, ReceiverUi::Continuous(s)).await
            }
            Session::Once(cmd) => interactive(cmd, &link, &identity).await,
        }
    };
    let stop = async {
        if let Some(s) = state {
            let _ = s.subscribe().wait_for(|s| !s.listening).await;
        } else {
            let _ = tokio::signal::ctrl_c().await;
        }
    };
    let result = tokio::select! {
        result=transfer=>result,
        _=stop=>Ok(()),
        status=child.wait()=>Err(anyhow::anyhow!("radio exited early: {:?}",status?)),
    };
    // Dropping the registration schedules the mDNS goodbye on another task.
    // Keep the radio alive through the withdrawal burst.
    if receiving {
        tokio::time::sleep(Duration::from_millis(550)).await;
    }
    drop(lease);
    let status = child.wait().await?;
    if matches!(status.code(), Some(126 | 127))
        && let Some(s) = state
    {
        s.send_modify(|s| s.listening = false);
        let _ = std::fs::remove_file(preference());
    }
    ensure!(status.success(), "radio helper stopped with an error");
    result
}
fn id() -> String {
    uuid::Uuid::new_v4().simple().to_string()[..12].to_owned()
}
fn radio_identity(runtime: &std::path::Path) -> Result<(std::fs::File, String)> {
    use std::io::{Read, Write};
    use std::os::unix::fs::OpenOptionsExt;
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .mode(0o600)
        .open(runtime.join("continuity-airdrop.id"))?;
    file.try_lock().context("AirDrop already running")?;
    let mut identity = String::new();
    file.read_to_string(&mut identity)?;
    if identity.is_empty() {
        identity = id();
        file.write_all(identity.as_bytes())?;
    }
    ensure!(
        identity.len() == 12 && identity.bytes().all(|b| b.is_ascii_hexdigit()),
        "invalid AirDrop identity"
    );
    Ok((file, identity))
}
fn computer_name() -> String {
    let host = std::fs::read_to_string("/proc/sys/kernel/hostname").unwrap_or_default();
    let name = safe(host.trim().split('.').next().unwrap_or_default());
    if matches!(name.as_str(), "" | "(none)" | "localhost") {
        "Continuity".into()
    } else {
        name
    }
}
fn sender() -> Result<Sender> {
    let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
    Ok(Sender::new(sender::Config::new(computer_name(), id()))?)
}
/// An anonymous advertisement wakes nearby phones in Everyone mode.
/// Retain the BlueZ handle only while choosing a receiver.
async fn advertise() -> Result<bluer::adv::AdvertisementHandle> {
    use owly_airdrop::proto::ble::{APPLE_COMPANY_ID, Advert, INTERVAL_MS};
    let adapter = bluer::Session::new().await?.default_adapter().await?;
    let mut tag = [0; 3];
    tag.copy_from_slice(&uuid::Uuid::new_v4().as_bytes()[..3]);
    let data = Advert::anonymous(tag).manufacturer_data();
    let interval = Some(Duration::from_millis(INTERVAL_MS.into()));
    let advert = bluer::adv::Advertisement {
        advertisement_type: bluer::adv::Type::Broadcast,
        manufacturer_data: [(APPLE_COMPANY_ID, data)].into(),
        min_interval: interval,
        max_interval: interval,
        ..Default::default()
    };
    Ok(adapter.advertise(advert).await?)
}
async fn send(
    link: &Link,
    paths: Vec<PathBuf>,
    phase: tokio::sync::watch::Sender<&'static str>,
) -> Result<()> {
    let sender = sender()?;
    let beacon = advertise()
        .await
        .context("Bluetooth advertisement failed")?;
    let mut browse = link.mdns().browse().await?;
    let payload = Payload::Files(paths);
    eprintln!("Looking for AirDrop receivers. Enable Everyone for 10 Minutes.");
    let mut tried = std::collections::HashSet::new();
    let addr = timeout(Duration::from_secs(90), async {
        while let Some(event) = browse.events.recv().await {
            let BrowseEvent::Found(peer) = event else {
                continue;
            };
            if !peer.addr.is_unicast_link_local()
                || peer.addr == link.addr
                || !tried.insert(peer.addr)
            {
                continue;
            }
            let addr = SocketAddrV6::new(peer.addr, peer.port, 0, link.index);
            // Discovery is lossy on a time-shared radio. Retry an announced
            // receiver before giving up on it for the remainder of this browse.
            let mut receiver = None;
            for _ in 0..3 {
                if let Ok(Some(remote)) = sender.discover(addr).await {
                    receiver = Some(remote);
                    break;
                }
                tokio::time::sleep(Duration::from_millis(300)).await;
            }
            let Some(remote) = receiver else { continue };
            if confirm(&format!(
                "Send to {}? Nearby names are unverified.",
                safe(&remote.computer_name)
            ))
            .await
            {
                return Ok((addr, peer.flags));
            }
        }
        bail!("discovery stopped")
    })
    .await
    .context("no receiver selected")??;
    drop(beacon);
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let progress = tokio::spawn(async move {
        let mut previous = 0;
        while let Some(event) = rx.recv().await {
            match event {
                Event::Accepted => {
                    phase.send_replace("up");
                    eprintln!("Accepted");
                }
                Event::Progress(p) => {
                    let percent = p.sent.saturating_mul(100) / p.total.max(1);
                    if percent >= previous + 5 {
                        eprintln!("{percent}%");
                        previous = percent
                    }
                }
            }
        }
    });
    let outcome = sender.send(addr.0, &payload, addr.1, Some(tx)).await?;
    progress.await?;
    match outcome {
        Outcome::Delivered => {
            println!("Delivered");
            Ok(())
        }
        Outcome::Declined => bail!("transfer declined"),
        Outcome::Failed(_) => bail!("transfer failed"),
    }
}
async fn bind(
    addr: SocketAddrV6,
    dir: PathBuf,
) -> Result<(Receiver, tokio::sync::mpsc::Receiver<ReceiverEvent>)> {
    let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
    let mut cfg = receiver::Config::new(computer_name());
    cfg.ask_timeout = Duration::from_secs(40);
    cfg.limits.extract.max_total = 2 << 30;
    cfg.limits.extract.max_entries = 512;
    let mut opts = Options::new(cfg, dir);
    opts.max_connections = 8;
    Ok(Receiver::bind(addr, &Identity::generate()?, opts).await?)
}
fn web_link(item: &str) -> Option<url::Url> {
    if item.chars().any(|c| c.is_control()) {
        return None;
    }
    let url = url::Url::parse(item).ok()?;
    (matches!(url.scheme(), "https" | "http")
        && url.has_host()
        && url.username().is_empty()
        && url.password().is_none())
    .then_some(url)
}

async fn save_items(dir: &std::path::Path, items: &[String]) -> Result<()> {
    use tokio::io::AsyncWriteExt;
    let path = dir.join(format!("Shared-{}.txt", uuid::Uuid::new_v4()));
    let mut file = tokio::fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(&path)
        .await?;
    file.write_all(items.join("\n").as_bytes()).await?;
    file.flush().await?;
    println!("Saved shared items to {}", path.display());
    Ok(())
}

async fn deliver_items(dir: &std::path::Path, items: &[String]) -> Result<()> {
    // Preserve non-web data without invoking arbitrary protocol handlers.
    let (links, other): (Vec<_>, Vec<_>) =
        items.iter().cloned().partition(|s| web_link(s).is_some());
    if links.len() > 8 {
        return save_items(dir, items).await;
    }
    if !other.is_empty() {
        save_items(dir, &other).await?;
    }
    if links.is_empty() {
        return Ok(());
    }
    let urls: Vec<_> = links.iter().filter_map(|s| web_link(s)).collect();
    for bin in ["google-chrome-stable", "google-chrome"] {
        if let Ok(mut child) = Process::new(bin)
            .arg("--new-tab")
            .args(urls.iter().map(|url| url.as_str()))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
        {
            match timeout(Duration::from_secs(2), child.wait()).await {
                Ok(Ok(status)) if !status.success() => continue,
                Ok(Err(_)) => continue,
                _ => {
                    println!("Sent {} link(s) to Chrome", urls.len());
                    return Ok(());
                }
            }
        }
    }
    eprintln!("Chrome unavailable. Saving the links as text.");
    save_items(dir, &links).await
}

#[derive(Clone, Copy)]
enum ReceiverUi<'a> {
    Once(&'a tokio::sync::watch::Sender<&'static str>),
    Continuous(&'a Shared),
}
async fn receive(
    link: &Link,
    dir: Option<PathBuf>,
    auto_accept: bool,
    identity: &str,
    ui: ReceiverUi<'_>,
) -> Result<()> {
    let dir = match dir {
        Some(d) => d,
        None => PathBuf::from(std::env::var_os("HOME").context("missing HOME")?)
            .join("Downloads/Continuity"),
    };
    std::fs::create_dir_all(&dir)?;
    let (rx, mut events) =
        bind(SocketAddrV6::new(link.addr, 0, 0, link.index), dir.clone()).await?;
    let service = Service {
        instance: identity.to_owned(),
        host: identity.to_owned(),
        port: rx.local_addr()?.port(),
        addr: link.addr,
        flags: RECEIVER_FLAGS,
    };
    let _server = AbortOnDropHandle::new(tokio::spawn(rx.run()));
    let mut advert = crate::discovery::advertise(link.index, service)?;
    eprintln!("Select {} in the AirDrop share sheet.", computer_name());
    if auto_accept {
        eprintln!("Auto-accepting one offer from any nearby sender.");
    }
    match ui {
        ReceiverUi::Continuous(state) => {
            state.send_modify(|s| s.radio = Some(format!("{} {}", link.index, link.addr)))
        }
        ReceiverUi::Once(tx) => {
            tx.send_replace("listen");
        }
    }
    loop {
        let result = tokio::select! {
            r=receive_one(&mut events,&dir,auto_accept,ui)=>r,
            _=advert.closed()=>bail!("AirDrop discovery stopped"),
        };
        let ReceiverUi::Continuous(state) = ui else {
            return result;
        };
        state.send_modify(|s| {
            s.incoming = false;
            if result.is_ok() {
                s.downloaded = Some(std::time::Instant::now());
            }
        });
        if events.is_closed() {
            return result;
        }
        if let Err(e) = result {
            eprintln!("AirDrop: {e}");
        }
    }
}
async fn receive_one(
    events: &mut tokio::sync::mpsc::Receiver<ReceiverEvent>,
    dir: &std::path::Path,
    auto_accept: bool,
    ui: ReceiverUi<'_>,
) -> Result<()> {
    let mut accepted = None;
    while let Some(event) = events.recv().await {
        match event {
            ReceiverEvent::Request(req) => {
                let (count, preview) = match &req.ask.offer {
                    Offer::Files(files) => (
                        files.len(),
                        files
                            .iter()
                            .take(5)
                            .map(|f| safe(&f.name))
                            .collect::<Vec<_>>()
                            .join("\n"),
                    ),
                    Offer::Urls(items) => (
                        items.len(),
                        items
                            .iter()
                            .take(5)
                            .map(|item| {
                                web_link(item).map_or_else(
                                    || "Save as text".into(),
                                    |url| {
                                        format!("Chrome · {}", url.origin().ascii_serialization())
                                    },
                                )
                            })
                            .collect::<Vec<_>>()
                            .join("\n"),
                    ),
                };
                if accepted.is_some() || !(1..=128).contains(&count) {
                    req.decline();
                    continue;
                }
                eprintln!("Incoming offer · {count} item(s)");
                let question = format!(
                    "Accept {count} item(s) from {} (unverified)?\n{preview}",
                    safe(&req.ask.sender_computer_name)
                );
                if auto_accept
                    || timeout(
                        Duration::from_secs(38),
                        crate::allowlist::approve(
                            &question,
                            &safe(&req.ask.sender_computer_name),
                            req.fingerprint.as_deref(),
                        ),
                    )
                    .await
                    .unwrap_or(false)
                {
                    match ui {
                        ReceiverUi::Continuous(state) => state.send_modify(|s| {
                            s.allowed = crate::allowlist::entries();
                            s.incoming = true;
                        }),
                        ReceiverUi::Once(tx) => {
                            tx.send_replace("down");
                        }
                    }
                    accepted = Some(req.id);
                    req.accept()
                } else {
                    req.decline()
                }
            }
            ReceiverEvent::Discovered => eprintln!("AirDrop discovery received"),
            ReceiverEvent::Urls { id, urls } if Some(id) == accepted => {
                return deliver_items(dir, &urls).await;
            }
            ReceiverEvent::Received { id, paths } if Some(id) == accepted => {
                println!("Received {} files", paths.len());
                return Ok(());
            }
            ReceiverEvent::Failed { id, reason } if Some(id) == accepted => {
                bail!("file transfer failed: {reason}")
            }
            ReceiverEvent::Withdrawn { id } if Some(id) == accepted => {
                bail!("sender withdrew the request")
            }
            _ => {}
        }
    }
    bail!("receiver stopped")
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn one_radio_identity_per_login() -> Result<()> {
        let runtime = tempfile::tempdir()?;
        let (lease, first) = radio_identity(runtime.path())?;
        assert!(radio_identity(runtime.path()).is_err());
        drop(lease);
        assert_eq!(radio_identity(runtime.path())?.1, first);
        Ok(())
    }
    #[tokio::test]
    async fn preserves_non_web_shares() -> Result<()> {
        let dir = tempfile::tempdir()?;
        assert!(web_link("https://example.org/a?b=c#d").is_some());
        let data = [
            "file:///tmp/foo",
            "javascript:alert(1)",
            "--help",
            "mailto:someone@example.org",
            "shared text",
            "https://foo@example.org",
        ]
        .map(String::from);
        assert!(data.iter().all(|s| web_link(s).is_none()));
        deliver_items(dir.path(), &data).await?;
        let path = std::fs::read_dir(dir.path())?.next().unwrap()?.path();
        assert_eq!(std::fs::read_to_string(path)?, data.join("\n"));
        Ok(())
    }
    #[tokio::test]
    async fn transfer_round_trip() -> Result<()> {
        let root = tempfile::tempdir()?;
        let dst = root.path().join("received");
        std::fs::create_dir(&dst)?;
        let src = root.path().join("sample.bin");
        let bytes: Vec<_> = (0..500_000).map(|i| i as u8).collect();
        std::fs::write(&src, &bytes)?;
        let (rx, mut events) =
            bind(SocketAddrV6::new(Ipv6Addr::LOCALHOST, 0, 0, 0), dst.clone()).await?;
        let addr = rx.local_addr()?;
        let _task = AbortOnDropHandle::new(tokio::spawn(rx.run()));
        let s = sender()?;
        let remote = s.discover(addr).await?.context("discovery failed")?;
        assert_eq!(remote.computer_name, computer_name());
        let urls = vec!["https://example.org/".to_string()];
        let cert = Identity::generate()?;
        let expected = crate::allowlist::fingerprint(cert.cert.as_ref());
        let certified =
            Sender::with_client_identity(sender::Config::new("Test", id()), Some(&cert))?;
        let payload = Payload::Urls(urls.clone());
        let accept_urls = async {
            let mut accepted = None;
            while let Some(event) = events.recv().await {
                match event {
                    ReceiverEvent::Request(req) => {
                        assert_eq!(req.fingerprint.as_ref(), Some(&expected));
                        accepted = Some(req.id);
                        req.accept();
                    }
                    ReceiverEvent::Urls { id, urls: received } => {
                        assert_eq!(Some(id), accepted);
                        assert_eq!(received, urls);
                        return;
                    }
                    _ => {}
                }
            }
            panic!("missing URL event");
        };
        let (outcome, ()) = timeout(Duration::from_secs(10), async {
            tokio::join!(
                certified.send(addr, &payload, RECEIVER_FLAGS, None),
                accept_urls
            )
        })
        .await?;
        assert_eq!(outcome?, Outcome::Delivered);
        for accept in [false, true] {
            let payload = Payload::Files(vec![src.clone()]);
            let transfer = s.send(addr, &payload, RECEIVER_FLAGS, None);
            let control = async {
                while let Some(ev) = events.recv().await {
                    if let ReceiverEvent::Request(req) = ev {
                        assert!(req.fingerprint.is_none());
                        if accept {
                            req.accept()
                        } else {
                            req.decline()
                        }
                        return;
                    }
                }
                panic!("no request")
            };
            let (outcome, ()) = timeout(Duration::from_secs(10), async {
                tokio::join!(transfer, control)
            })
            .await?;
            if accept {
                assert_eq!(outcome?, Outcome::Delivered);
                assert!(std::fs::read(dst.join("sample.bin"))? == bytes);
            } else {
                assert!(!matches!(outcome, Ok(Outcome::Delivered)));
                assert!(!dst.join("sample.bin").exists());
            }
        }
        Ok(())
    }
}

// Uses a private data directory so the test cannot enroll a real device.
#[cfg(test)]
#[tokio::test]
async fn repeated_approved_transfers() {
    let dst = tempfile::tempdir().unwrap();
    let (rx, mut events) = bind(
        SocketAddrV6::new(Ipv6Addr::LOCALHOST, 0, 0, 0),
        dst.path().into(),
    )
    .await
    .unwrap();
    let addr = rx.local_addr().unwrap();
    let _server = AbortOnDropHandle::new(tokio::spawn(rx.run()));
    let client = Identity::generate().unwrap();
    let pin = crate::allowlist::fingerprint(client.cert.as_ref());
    crate::allowlist::remember(&pin, "Sender").unwrap();
    assert!(crate::allowlist::allowed(&pin));
    let other = Identity::generate().unwrap();
    assert!(!crate::allowlist::allowed(&crate::allowlist::fingerprint(
        other.cert.as_ref()
    )));
    let sender =
        Sender::with_client_identity(sender::Config::new("Sender", id()), Some(&client)).unwrap();
    let payload = Payload::Urls(vec!["test string".into()]);
    let (phase, _) = tokio::sync::watch::channel("listen");
    for _ in 0..2 {
        let (sent, received) = timeout(Duration::from_secs(4), async {
            tokio::join!(
                sender.send(addr, &payload, RECEIVER_FLAGS, None),
                receive_one(&mut events, dst.path(), false, ReceiverUi::Once(&phase))
            )
        })
        .await
        .unwrap();
        received.unwrap();
        assert_eq!(*phase.borrow(), "down");
        assert_eq!(sent.unwrap(), Outcome::Delivered);
    }
    assert_eq!(dst.path().read_dir().unwrap().count(), 2);
    crate::allowlist::forget(&pin).unwrap();
    assert!(crate::allowlist::entries().is_empty());
    assert!(!crate::allowlist::allowed(&pin));
}
