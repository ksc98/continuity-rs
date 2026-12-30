use crate::service::{self, Activity, State};
use ksni::{
    Icon, MenuItem, TrayMethods,
    menu::{StandardItem, SubMenu},
};
use tokio::{
    sync::watch,
    time::{Duration, sleep},
};
struct Tray(State);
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
        vec![icon(&self.0)]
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
        if matches!(self.0.activity, Some((Activity::Transfer, _))) {
            menu.push(item("Stop AirDrop", "cancel".into()));
        } else {
            menu.extend([
                StandardItem {
                    label: "Send with AirDrop…".into(),
                    activate: Box::new(|_| crate::transfer::launch(true)),
                    ..Default::default()
                }
                .into(),
                StandardItem {
                    label: "Receive with AirDrop…".into(),
                    activate: Box::new(|_| crate::transfer::launch(false)),
                    ..Default::default()
                }
                .into(),
            ]);
        }
        menu
    }
}
fn icon(s: &State) -> Icon {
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
    let Ok(handle) = Tray(initial).spawn().await else {
        eprintln!("No tray host available");
        return;
    };
    loop {
        let mut snapshot = rx.borrow_and_update().clone();
        let mut wait = Duration::from_secs(86400);
        if let Some((_, when)) = snapshot.activity {
            wait = Duration::from_millis(950).saturating_sub(when.elapsed());
            if wait.is_zero() {
                snapshot.activity = None;
                wait = Duration::from_secs(86400)
            }
        }
        if handle.update(|t| t.0 = snapshot).await.is_none() {
            return;
        }
        tokio::select! {
            res=rx.changed()=>if res.is_err(){return},
            _=sleep(wait)=>{}
        }
    }
}
#[test]
fn icons_distinguish_direction() {
    let mut state = State::default();
    let idle = icon(&state);
    state.activity = Some((Activity::Sent, std::time::Instant::now()));
    let sent = icon(&state);
    state.activity = Some((Activity::Received, std::time::Instant::now()));
    assert_ne!(sent.data, icon(&state).data);
    assert_ne!(sent.data, idle.data);
}

#[test]
fn pause_is_visible_even_when_disconnected() {
    let mut state = State::default();
    let disconnected = icon(&state);
    state.paused = true;
    let paused = icon(&state);
    assert_ne!(paused.data, disconnected.data);
    state.link = Some("Wi-Fi");
    assert_eq!(icon(&state).data, paused.data);
}
