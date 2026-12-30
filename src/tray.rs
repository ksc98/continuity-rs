use crate::service::{self, Activity, State};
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
        let busy =
            self.0.transfer.is_some() && matches!(self.0.activity, Some((Activity::Transfer, _)));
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
fn icon(s: &State, frame: i32) -> Icon {
    let mut data = vec![0; 32 * 32 * 4];
    let color = match s.activity.map(|a| a.0) {
        Some(Activity::Transfer) => [255, 255, 170, 60],
        Some(Activity::Sent) => [255, 100, 210, 255],
        Some(Activity::Received) => [255, 95, 230, 150],
        None if s.paused => [255, 255, 185, 60],
        None if s.link.is_none() => [160, 170, 170, 170],
        _ => [255, 242, 245, 250],
    };
    for y in 0i32..32 {
        for x in 0i32..32 {
            let row = if matches!(s.activity, Some((Activity::Received, _))) {
                31 - y
            } else {
                y
            };
            if matches!(s.activity, Some((Activity::Sent | Activity::Received, _))) {
                let pos = row - 10 + frame;
                let dx = (x - 16).abs();
                if (0..20).contains(&pos) && (dx <= 2 || (pos - dx).abs() <= 2 && dx <= 10) {
                    let i = (y * 32 + x) as usize * 4;
                    data[i..i + 4].copy_from_slice(&color);
                }
                continue;
            }
            let edge = (5..27).contains(&x)
                && (5..30).contains(&y)
                && (!(8..24).contains(&x) || !(8..27).contains(&y));
            let tab = (10..22).contains(&x) && (2..10).contains(&y);
            let inside = if s.activity.is_some() {
                (12..24).contains(&row)
                    && ((14..18).contains(&x)
                        || ((row - 12) - (x - 16).abs()).abs() < 2 && row < 19)
            } else if s.paused {
                (14..23).contains(&y) && matches!(x,11..=13|18..=20)
            } else {
                (11..21).contains(&x) && matches!(y,14..=15|20..=21)
            };
            if edge || tab || inside {
                let i = (y * 32 + x) as usize * 4;
                data[i..i + 4].copy_from_slice(&color)
            }
        }
    }
    Icon {
        width: 32,
        height: 32,
        data,
    }
}
pub async fn run(mut rx: watch::Receiver<State>) {
    let initial = rx.borrow().clone();
    let Ok(handle) = Tray(initial, 0).spawn().await else {
        eprintln!("No tray host available");
        return;
    };
    loop {
        let mut snapshot = rx.borrow_and_update().clone();
        let mut frame = 0;
        let mut wait = None;
        if let Some((kind, when)) = snapshot.activity {
            let elapsed = when.elapsed();
            let next = match kind {
                Activity::Transfer => Duration::from_millis(950),
                _ => {
                    let step = (elapsed.as_millis() / 80).min(18) as u64;
                    frame = (step % 9) as i32;
                    Duration::from_millis((step + 1).min(18) * 80)
                }
            };
            if elapsed >= next {
                snapshot.activity = None;
            } else {
                wait = Some(next - elapsed);
            }
        }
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
