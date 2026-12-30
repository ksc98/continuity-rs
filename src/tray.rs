use crate::service::{self, Activity, Phase, State};
use ksni::{
    Icon, MenuItem, TrayMethods,
    menu::{CheckmarkItem, StandardItem, SubMenu},
};
use tokio::{
    sync::watch,
    time::{Duration, sleep},
};
struct Tray(State, u64);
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
fn airdrop(x: f32, y: f32, paused: bool, pulse: f32) -> bool {
    let x = (x - 16.).abs();
    let y = y - 15.;
    let r2 = x * x + y * y;
    let center = 2.25 + 0.55 * pulse;
    if r2 <= center * center {
        return true;
    }
    let (sin, cos) = (0.6691, 0.7431);
    let inside_gap = x * cos < y * sin;
    for radius in [5.6, 9.75, 13.9] {
        let half = 1.12 + 0.5 * pulse;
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

const RIPPLE_MS: u64 = 3500;
const FRAME_MS: u64 = 25;
const PASS_MS: u64 = 700;

// A sharp leading edge and a longer cosine tail. The fifth, empty band
// gives the outer ring time to fade as the next pass starts at the center.
fn wave(direction: Activity, ms: u64) -> [f32; 4] {
    let position = (ms % PASS_MS) as f32 * 5. / PASS_MS as f32 - 0.45;
    std::array::from_fn(|i| {
        let band = match direction {
            Activity::Sent => i,
            Activity::Received => 3 - i,
        };
        let mut distance = position - band as f32;
        if distance < -2.5 {
            distance += 5.;
        }
        if distance > 2.5 && ms < RIPPLE_MS - PASS_MS {
            distance -= 5.;
        }
        let width = if distance < 0. { 1.2 } else { 1.9 };
        0.5 + 0.5 * (std::f32::consts::PI * (distance / width).clamp(-1., 1.)).cos()
    })
}

fn icon(s: &State, ms: u64) -> Icon {
    let mut data = vec![0; 32 * 32 * 4];
    let listening =
        (s.listening && s.radio.is_some()) || matches!(s.transfer, Some((_, Phase::Listening, _)));
    let motion = s
        .activity
        .map(|(direction, _)| (direction, wave(direction, ms)));
    let t = (RIPPLE_MS.saturating_sub(ms) as f32 / 175.).min(1.);
    let strength = t * t * (3. - 2. * t);
    for y in 0..32 {
        let idle = if s.paused {
            [255, 255, 145, 32]
        } else if listening {
            [255, 90 - y as u8, 204 - 3 * y as u8, 255]
        } else if s.link.is_none() {
            [180, 175, 190, 210]
        } else {
            [255, 242, 245, 250]
        };
        for x in 0..32 {
            let dx = (x as f32 - 15.5).abs();
            let dy = y as f32 - 14.5;
            let pointer = dy > 3. && dx < dy * 0.68;
            let mut pulse = 0.;
            let [alpha, r, g, b] = if pointer && s.paused {
                idle
            } else if let Some((direction, bands)) = motion {
                let r2 = dx * dx + dy * dy;
                let band = [4. * 4., 7.7 * 7.7, 11.8 * 11.8].partition_point(|&edge| r2 > edge);
                pulse = if pointer { 0.45 } else { bands[band] };
                let alpha = (90. + 165. * pulse) as u8;
                let crest = match direction {
                    _ if s.paused => [alpha, idle[1], idle[2], idle[3]],
                    Activity::Sent => [
                        alpha,
                        (48. + 125. * pulse) as u8,
                        (121. + 113. * pulse) as u8,
                        255,
                    ],
                    Activity::Received => [
                        alpha,
                        (37. + 117. * pulse) as u8,
                        255,
                        (140. + 81. * pulse) as u8,
                    ],
                };
                pulse *= strength;
                std::array::from_fn(|i| {
                    let base = idle[i] as f32;
                    (base + (crest[i] as f32 - base) * strength).round() as u8
                })
            } else {
                idle
            };
            let mut hits = 0u16;
            for sy in 0..4 {
                for sx in 0..4 {
                    let px = x as f32 + (sx as f32 + 0.5) / 4.;
                    let py = y as f32 + (sy as f32 + 0.5) / 4.;
                    hits += u16::from(airdrop(px, py, s.paused, pulse));
                }
            }
            if hits != 0 {
                let i = (y * 32 + x) * 4;
                data[i..i + 4].copy_from_slice(&[
                    ((u16::from(alpha) * hits + 8) / 16) as u8,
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

fn animation(s: &mut State, now: std::time::Instant) -> (u64, Option<Duration>) {
    let mut wait = None;
    if let Some((_, _, when)) = &s.transfer {
        let left = Duration::from_millis(950).saturating_sub(now.saturating_duration_since(*when));
        if left.is_zero() {
            s.transfer = None;
        } else {
            wait = Some(left);
        }
    }
    if let Some((_, start)) = s.activity {
        let elapsed = now.saturating_duration_since(start);
        if elapsed < Duration::from_millis(RIPPLE_MS) {
            let frame = elapsed.as_millis() as u64 / FRAME_MS * FRAME_MS;
            let delay = Duration::from_millis(frame + FRAME_MS) - elapsed;
            return (frame, Some(delay.min(wait.unwrap_or(delay))));
        }
        s.activity = None;
    }
    (0, wait)
}
pub async fn run(mut rx: watch::Receiver<State>) {
    let initial = rx.borrow().clone();
    let Ok(handle) = Tray(initial, 0).spawn().await else {
        eprintln!("No tray host available");
        return;
    };
    loop {
        let mut snapshot = rx.borrow_and_update().clone();
        let (frame, wait) = animation(&mut snapshot, std::time::Instant::now());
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
fn ripples_reverse_and_stop_at_3500_ms() {
    let start = std::time::Instant::now();
    let mut s = State::default();
    let idle = icon(&s, 0);
    for (direction, expected) in [
        (Activity::Sent, [0, 1, 2, 3]),
        (Activity::Received, [3, 2, 1, 0]),
    ] {
        s.activity = Some((direction, start));
        for (ms, band) in [75, 200, 350, 475].into_iter().zip(expected) {
            let img = icon(&s, ms);
            // Sample alpha along the vertical radius, center to outer arc.
            let alphas = [14, 9, 5, 1].map(|y| img.data[(y * 32 + 16) * 4]);
            assert_eq!(alphas[band], *alphas.iter().max().unwrap());
            assert!(alphas[band] > 220);
        }
        assert_eq!(icon(&s, 75).data, icon(&s, 75 + PASS_MS).data);
        assert_eq!(icon(&s, RIPPLE_MS).data, idle.data);
        assert_eq!(
            animation(&mut s, start + Duration::from_millis(3499)),
            (3475, Some(Duration::from_millis(1)))
        );
        assert_eq!(
            animation(&mut s, start + Duration::from_millis(3500)),
            (0, None)
        );
        assert_eq!(icon(&s, 0).data, idle.data);
    }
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
fn paused_icon_stays_orange_while_listening_and_rippling() {
    let mut state = State {
        paused: true,
        listening: true,
        radio: Some("ready".into()),
        ..Default::default()
    };
    let idle = icon(&state, 0);
    assert_eq!(
        idle.data,
        icon(
            &State {
                paused: true,
                ..Default::default()
            },
            0
        )
        .data
    );
    for direction in [Activity::Sent, Activity::Received] {
        state.activity = Some((direction, std::time::Instant::now()));
        let ripple = icon(&state, 200);
        assert_ne!(ripple.data, idle.data);
        for frame in [&idle, &ripple] {
            for &[alpha, r, g, b] in frame.data.as_chunks::<4>().0 {
                if alpha != 0 {
                    assert_eq!([r, g, b], [255, 145, 32]);
                }
            }
        }
    }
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
    let now = std::time::Instant::now();
    assert!(animation(&mut state, now).1.is_none());
    state.transfer = Some(("test".into(), Phase::Download, now));
    assert!(
        animation(&mut state, now + Duration::from_secs(2))
            .1
            .is_none()
    );
    assert!(state.transfer.is_none());
    assert_eq!(icon(&state, 0).data, ready.data);
    state.radio = None;
    state.transfer = Some(("test".into(), Phase::Listening, std::time::Instant::now()));
    assert_eq!(icon(&state, 0).data, ready.data);
}
