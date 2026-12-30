use crate::service::{self, Activity, Phase, State};
use ksni::{
    Icon, MenuItem, TrayMethods,
    menu::{CheckmarkItem, StandardItem, SubMenu},
};
use tokio::{
    sync::watch,
    time::{Duration, sleep},
};
struct Tray(State, i32);
fn item(label: &str, cmd: String) -> MenuItem<Tray> {
    StandardItem {
        label: label.replace('_', "__"),
        activate: Box::new(move |_| service::send(cmd.clone())),
        ..Default::default()
    }
    .into()
}
impl ksni::Tray for Tray {
    fn activate(&mut self, _x: i32, _y: i32) {
        // Let the service toggle its current state even if the tray is still refreshing.
        service::send("toggle".into());
    }
    fn id(&self) -> String {
        "continuity".into()
    }
    fn title(&self) -> String {
        "Continuity".into()
    }
    fn tool_tip(&self) -> ksni::ToolTip {
        ksni::ToolTip {
            title: self.title(),
            description: self.0.status(),
            ..Default::default()
        }
    }
    fn icon_pixmap(&self) -> Vec<Icon> {
        vec![icon(&self.0, self.1)]
    }
    fn menu(&self) -> Vec<MenuItem<Self>> {
        let mut history = Vec::new();
        for e in self.0.history.list() {
            let label = format!("{}{}", if e.pinned { "★ " } else { "" }, e.clip.label());
            let mut entry = SubMenu {
                label: label.replace('_', "__"),
                submenu: vec![
                    item("Restore", format!("restore {}", e.id)),
                    item(
                        if e.pinned { "Unpin" } else { "Pin" },
                        format!("pin {}", e.id),
                    ),
                    item("Delete", format!("delete {}", e.id)),
                ],
                ..Default::default()
            };
            entry.icon_data = e.preview().to_vec();
            history.push(entry.into());
        }
        history.push(item("Clear all", "clear".into()));
        let mut menu = vec![
            StandardItem {
                label: self.0.status(),
                enabled: false,
                ..Default::default()
            }
            .into(),
            if self.0.paused {
                item("Resume sync", "resume".into())
            } else {
                item("Pause sync", "pause".into())
            },
            SubMenu {
                label: "Clipboard history".into(),
                submenu: history,
                ..Default::default()
            }
            .into(),
        ];
        let busy = self.0.transfer.is_some();
        menu.push(
            CheckmarkItem {
                label: "Always receive AirDrop".into(),
                checked: self.0.listening,
                enabled: self.0.listening || !busy,
                activate: Box::new(|_| service::send("airdrop-toggle".into())),
                ..Default::default()
            }
            .into(),
        );
        if self.0.listening {
            menu.push(
                StandardItem {
                    label: if self.0.radio.is_some() {
                        "AirDrop listening"
                    } else {
                        "Starting AirDrop…"
                    }
                    .into(),
                    enabled: false,
                    ..Default::default()
                }
                .into(),
            );
        }
        let allowed = self
            .0
            .allowed
            .iter()
            .map(|(id, name)| {
                item(
                    &format!("Forget {name} · {}", &id[..10]),
                    format!("airdrop-forget {id}"),
                )
            })
            .collect();
        menu.push(
            SubMenu {
                label: format!("AirDrop allowlist ({})", self.0.allowed.len()),
                enabled: !self.0.allowed.is_empty(),
                submenu: allowed,
                ..Default::default()
            }
            .into(),
        );
        if busy {
            menu.push(item("Stop AirDrop", "cancel".into()));
        } else {
            menu.push(
                StandardItem {
                    label: "Send with AirDrop…".into(),
                    enabled: !self.0.listening || self.0.radio.is_some(),
                    activate: Box::new(|_| crate::transfer::launch(true)),
                    ..Default::default()
                }
                .into(),
            );
            if !self.0.listening {
                menu.push(
                    StandardItem {
                        label: "Receive with AirDrop…".into(),
                        activate: Box::new(|_| crate::transfer::launch(false)),
                        ..Default::default()
                    }
                    .into(),
                );
            }
        }
        menu
    }
}
// Mirror one half of the AirDrop glyph around its vertical axis. The three
// arcs stop 42° from vertical, leaving room for the pointer or pause bars.
fn airdrop(x: f32, y: f32, paused: bool) -> bool {
    let x = (x - 16.).abs();
    let y = y - 15.;
    let r2 = x * x + y * y;
    if r2 <= 2.25 * 2.25 {
        return true;
    }
    let (sin, cos) = (0.6691, 0.7431);
    let inside_gap = x * cos < y * sin;
    for radius in [5.6, 9.75, 13.9] {
        let half = 1.12;
        if inside_gap {
            let dx = x - radius * sin;
            let dy = y - radius * cos;
            if dx * dx + dy * dy <= half * half {
                return true;
            }
        } else if ((radius - half) * (radius - half)..=(radius + half) * (radius + half))
            .contains(&r2)
        {
            return true;
        }
    }
    if paused {
        (1.1..=4.1).contains(&x) && (7.0..=15.5).contains(&y)
    } else {
        // Rounded triangle, with a circular cap at each corner.
        let t = ((x * 6.4 + (y - 5.6) * 9.) / (6.4 * 6.4 + 81.)).clamp(0., 1.);
        let dx = x - t * 6.4;
        let dy = y - 5.6 - t * 9.;
        (x <= 6.4 && y >= 5.6 + x * 9. / 6.4 && y <= 15.6) || dx * dx + dy * dy <= 1.
    }
}

fn icon(s: &State, frame: i32) -> Icon {
    let mut data = vec![0; 32 * 32 * 4];
    let phase = s.transfer.as_ref().map(|(_, phase, _)| *phase);
    let listening = (s.listening && s.radio.is_some()) || phase == Some(Phase::Listening);
    let download = s.incoming || s.downloaded.is_some() || phase == Some(Phase::Download);
    let upload = phase == Some(Phase::Upload);
    let activity = if upload {
        Some(Activity::Sent)
    } else if download {
        Some(Activity::Received)
    } else {
        s.activity.map(|a| a.0)
    };
    for y in 0..32 {
        let [alpha, r, g, b] = match activity {
            _ if upload || download => [255, 76, 180 + (frame * 7) as u8, 255],
            Some(Activity::Sent) => [255, 100, 210, 255],
            Some(Activity::Received) => [255, 95, 230, 150],
            None if listening => [255, 90 - y as u8, 204 - 3 * y as u8, 255],
            None if s.paused => [255, 255, 185, 60],
            None if s.link.is_none() => [180, 175, 190, 210],
            None => [255, 242, 245, 250],
        };
        for x in 0..32 {
            let coverage = if matches!(activity, Some(Activity::Sent | Activity::Received)) {
                let row = if activity == Some(Activity::Received) {
                    31 - y
                } else {
                    y
                };
                let pos = row - 10 + frame;
                let dx = (x - 16i32).abs();
                if (0..20).contains(&pos) && (dx <= 2 || (pos - dx).abs() <= 2 && dx <= 10) {
                    16
                } else {
                    0
                }
            } else {
                // Supersample at the native tray size for smooth curves.
                let mut hits = 0;
                for sy in 0..4 {
                    for sx in 0..4 {
                        let px = x as f32 + (sx as f32 + 0.5) / 4.;
                        let py = y as f32 + (sy as f32 + 0.5) / 4.;
                        hits += u16::from(airdrop(px, py, s.paused && activity.is_none()));
                    }
                }
                hits
            };
            if coverage != 0 {
                let (r, g, b) =
                    if s.paused && activity.is_none() && y >= 22 && (11..21).contains(&x) {
                        (255, 185, 60)
                    } else {
                        (r, g, b)
                    };
                let i = (y * 32 + x) as usize * 4;
                data[i..i + 4].copy_from_slice(&[
                    ((alpha as u16 * coverage + 8) / 16) as u8,
                    r,
                    g,
                    b,
                ]);
            }
        }
    }
    Icon {
        width: 32,
        height: 32,
        data,
    }
}
// The one-shot CLI sends heartbeats every 700 ms. Expire them even if
// the process exits unexpectedly, without resetting motion on every tick.
fn animation(s: &mut State, elapsed: Duration) -> (i32, Option<Duration>) {
    let mut wait = None;
    let mut schedule = |left: Duration| {
        wait = Some(left.min(wait.unwrap_or(Duration::MAX)));
    };
    if let Some((_, _, when)) = &s.transfer {
        let left = Duration::from_millis(950).saturating_sub(when.elapsed());
        if left.is_zero() {
            s.transfer = None;
        } else {
            schedule(left);
        }
    }
    if s.activity
        .is_some_and(|(_, t)| t.elapsed() >= Duration::from_millis(1440))
    {
        s.activity = None;
    }
    if s.downloaded
        .is_some_and(|t| t.elapsed() >= Duration::from_millis(720))
    {
        s.downloaded = None;
    }
    let animate = s.incoming
        || s.downloaded.is_some()
        || matches!(s.transfer, Some((_, Phase::Upload | Phase::Download, _)));
    let time = if animate {
        Some(elapsed)
    } else {
        s.activity.map(|(_, t)| t.elapsed())
    };
    let mut frame = 0;
    if let Some(time) = time {
        let ms = time.as_millis() as u64;
        frame = ((ms / 80) % 9) as i32;
        schedule(Duration::from_millis(80 - ms % 80));
    }
    (frame, wait)
}

pub async fn run(mut rx: watch::Receiver<State>) {
    let initial = rx.borrow().clone();
    let Ok(handle) = Tray(initial, 0).spawn().await else {
        eprintln!("No tray host available");
        return;
    };
    let epoch = std::time::Instant::now();
    loop {
        let mut snapshot = rx.borrow_and_update().clone();
        let (frame, wait) = animation(&mut snapshot, epoch.elapsed());
        if handle
            .update(|t| *t = Tray(snapshot, frame))
            .await
            .is_none()
        {
            return;
        }
        tokio::select! {
            res=rx.changed()=>if res.is_err(){return},
            _=sleep(wait.unwrap_or_default()), if wait.is_some()=>{}
        }
    }
}
#[test]
fn icons_distinguish_direction() {
    let mut state = State::default();
    let idle = icon(&state, 0);
    state.activity = Some((Activity::Sent, std::time::Instant::now()));
    let sent = icon(&state, 0);
    state.activity = Some((Activity::Received, std::time::Instant::now()));
    assert_ne!(sent.data, icon(&state, 0).data);
    assert_ne!(sent.data, idle.data);
    let top = |i: Icon| {
        i.data
            .as_chunks::<128>()
            .0
            .iter()
            .position(|row| row.iter().any(|b| *b != 0))
            .unwrap()
    };
    assert_eq!(top(icon(&state, 8)), top(icon(&state, 0)) + 8);
    state.activity = Some((Activity::Sent, std::time::Instant::now()));
    assert_eq!(top(icon(&state, 8)) + 8, top(sent));
}

#[test]
fn pause_is_visible_even_when_disconnected() {
    let mut state = State::default();
    let disconnected = icon(&state, 0);
    state.paused = true;
    let paused = icon(&state, 0);
    assert_ne!(paused.data, disconnected.data);
    state.link = Some(Default::default());
    assert_eq!(icon(&state, 0).data, paused.data);
}

#[test]
fn always_receive_is_independent_of_clipboard_pause() {
    use ksni::Tray as _;
    for listening in [false, true] {
        let tray = Tray(
            State {
                paused: true,
                listening,
                ..Default::default()
            },
            0,
        );
        let menu = tray.menu();
        assert!(menu.iter().any(|m|matches!(m,MenuItem::Checkmark(c) if c.label=="Always receive AirDrop" && c.enabled && c.checked==listening)));
        assert_eq!(
            menu.iter()
                .any(|m| matches!(m,MenuItem::Standard(s) if s.label=="Receive with AirDrop…")),
            !listening
        );
    }
}

#[test]
fn blue_requires_a_live_receiver_and_transfers_expire() {
    let mut state = State {
        listening: true,
        link: Some(Default::default()),
        ..Default::default()
    };
    let starting = icon(&state, 0);
    state.radio = Some("ready".into());
    let ready = icon(&state, 0);
    assert_ne!(starting.data, ready.data);
    assert!(
        ready
            .data
            .as_chunks::<4>()
            .0
            .iter()
            .any(|&[a, r, g, b]| a == 255 && b > g && g > r)
    );
    assert!(animation(&mut state, Duration::ZERO).1.is_none());
    state.transfer = Some(("test".into(), Phase::Upload, std::time::Instant::now()));
    let (frame, wait) = animation(&mut state, Duration::from_millis(320));
    assert_eq!(frame, 4);
    assert!(wait.is_some());
    let up = icon(&state, frame);
    assert_ne!(up.data, icon(&state, 0).data);
    state.transfer = None;
    state.incoming = true;
    assert_ne!(up.data, icon(&state, frame).data);
    state.incoming = false;
    state.transfer = Some((
        "test".into(),
        Phase::Download,
        std::time::Instant::now() - Duration::from_secs(2),
    ));
    assert!(animation(&mut state, Duration::ZERO).1.is_none());
    assert_eq!(icon(&state, 0).data, ready.data);
    state.radio = None;
    state.transfer = Some(("test".into(), Phase::Listening, std::time::Instant::now()));
    assert_eq!(icon(&state, 0).data, ready.data);
}
