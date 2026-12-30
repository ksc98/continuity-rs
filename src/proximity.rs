//! Observe one explicitly chosen, paired BlueZ device. A missing system bus
//! is an unknown state, not evidence that the user has left.
use anyhow::{Context, Result, ensure};
use std::{
    path::PathBuf,
    time::{Duration, Instant},
};
use zbus::{Connection, Proxy};
fn path() -> PathBuf {
    crate::tunnel::home().join("proximity")
}
fn device_path(address: &str) -> Result<String> {
    ensure!(
        address.len() == 17
            && address.split(':').count() == 6
            && address
                .split(':')
                .all(|s| s.len() == 2 && s.bytes().all(|b| b.is_ascii_hexdigit())),
        "use a paired Bluetooth address from bluetoothctl devices Paired"
    );
    Ok(format!(
        "/org/bluez/hci0/dev_{}",
        address.to_ascii_uppercase().replace(':', "_")
    ))
}
async fn connected(bus: &Connection, address: &str) -> Result<bool> {
    let proxy = Proxy::new(bus, "org.bluez", device_path(address)?, "org.bluez.Device1").await?;
    ensure!(
        proxy.get_property::<bool>("Paired").await?,
        "Bluetooth device is not paired"
    );
    Ok(proxy.get_property("Connected").await?)
}
pub async fn set(address: Option<String>) -> Result<()> {
    if let Some(a) = address {
        ensure!(
            connected(&Connection::system().await?, &a).await?,
            "connect the paired phone before enabling proximity lock"
        );
        std::fs::write(path(), a).context("run continuity pair first")?;
    } else if path().exists() {
        std::fs::remove_file(path())?
    }
    Ok(())
}
#[derive(Default)]
struct Gate {
    armed: bool,
    lost: Option<Instant>,
}
impl Gate {
    fn tick(&mut self, now: Instant, connected: Option<bool>) -> bool {
        match connected {
            Some(true) => {
                self.armed = true;
                self.lost = None
            }
            Some(false) if self.armed => {
                if now.duration_since(*self.lost.get_or_insert(now)) >= Duration::from_secs(30) {
                    *self = Self::default();
                    return true;
                }
            }
            _ => self.lost = None,
        }
        false
    }
}
pub async fn monitor() {
    let mut gate = Gate::default();
    let mut current = None;
    loop {
        tokio::time::sleep(Duration::from_secs(5)).await;
        let address = std::fs::read_to_string(path()).ok();
        if address != current {
            current = address;
            gate = Gate::default()
        }
        let Some(a) = &current else { continue };
        let Ok(bus) = Connection::system().await else {
            continue;
        };
        if gate.tick(Instant::now(), connected(&bus, a).await.ok())
            && std::fs::read_to_string(path()).as_ref().ok() == Some(a)
        {
            let result = std::process::Command::new("loginctl")
                .args(["lock-session", "auto"])
                .status();
            if !result.is_ok_and(|s| s.success()) {
                eprintln!("Session lock unavailable")
            }
        }
    }
}
#[test]
fn lock_only_after_continuous_absence() {
    let mut g = Gate::default();
    let t = Instant::now();
    for (secs, on, lock) in [
        (0, Some(false), false),
        (45, Some(true), false),
        (50, Some(false), false),
        (70, None, false),
        (90, Some(false), false),
        (100, Some(true), false),
        (105, Some(false), false),
        (135, Some(false), true),
        (175, Some(false), false),
    ] {
        assert_eq!(g.tick(t + Duration::from_secs(secs), on), lock);
    }
}
