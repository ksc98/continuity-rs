//! Radio-only helper. Never processes filenames, transfer requests or clipboard
//! data. EOF on the private control pipe ends the lease even if the UI died.
#![forbid(unsafe_code)]
use anyhow::{Result, anyhow, ensure};
use owly_radio::{
    config::Config,
    injection::Injection,
    quirks::{Mode, Quirks},
    radio::Backend,
    rundir::RunDir,
    sys::System,
};
use std::{io::Write, sync::Arc, time::Duration};
use tokio::{
    signal::unix::{SignalKind, signal},
    time::sleep,
};

fn backend() -> Result<Injection> {
    let settings = Config::default()
        .settings(RunDir::new("/run/continuity-radio"))
        .map_err(|s| anyhow!(s))?;
    let mut probe = settings.clone();
    probe.allow_untested = true;
    let card = owly_radio::probe::capabilities(&System, &probe);
    // MT7922 kernels without active monitor support need a temporary AP
    // on the spare interface. Never borrow an associated interface.
    if card.device.as_deref() == Some("14c3:0616")
        && card.driver.as_deref() == Some("mt7921e")
        && card
            .card
            .as_ref()
            .is_some_and(|c| !c.active_monitor && c.ap)
    {
        probe.quirks = Quirks::parse(
            r#"
 [drivers."*"]
 status="untested"
 mode="exclusive"
 channels=[6]
 [devices."14c3:0616"]
 status="untested"
 mode="exclusive"
 channels=[6]
 mt76_pm_off=true
 "#,
        )
        .map_err(|s| anyhow!(s))?;
        probe.station = card.station;
        return Ok(Injection::new(Arc::new(System), probe));
    }
    Ok(Injection::new(Arc::new(System), settings))
}
#[tokio::main(worker_threads = 2)]
async fn main() -> Result<()> {
    let mut radio = backend()?;
    let report = radio.probe();
    if std::env::args().nth(1).as_deref() == Some("doctor") {
        println!(
            "Adapter {:?}, mode {:?}, channel {:?}",
            report.driver, report.mode, report.channel
        );
        for m in &report.missing {
            println!("{}", m.say)
        }
        for issue in &report.issues {
            println!("{issue}")
        }
        ensure!(report.missing.is_empty(), "radio unavailable");
        return Ok(());
    }
    let persistent = match std::env::args().nth(1).as_deref() {
        Some("listen") => true,
        Some("lease") => false,
        _ => anyhow::bail!("usage: continuity-radio doctor | lease | listen"),
    };
    radio.recover().await?;
    let report = radio.probe();
    if let Some(reason) = report.missing.first() {
        anyhow::bail!("{}", reason.say)
    }
    if report.mode != Some(Mode::Shared) {
        use owly_radio::sys::Ops;
        let name = report
            .station
            .as_deref()
            .ok_or_else(|| anyhow!("missing station"))?;
        ensure!(
            System.link_freq(name).is_none(),
            "exclusive AirDrop needs an idle Wi-Fi adapter"
        );
    }
    let mut term = signal(SignalKind::terminate())?;
    let mut interrupt = signal(SignalKind::interrupt())?;
    let result = async {
        let mut link = radio.up().await?;
        writeln!(std::io::stdout(), "{} {}", link.index, link.addr)?;
        let (tx, rx) = tokio::sync::oneshot::channel();
        std::thread::spawn(move || {
            use std::io::Read;
            let _ = std::io::stdin().read(&mut [0]);
            let _ = tx.send(());
        });
        tokio::select! {
            _ = rx => {},
            _ = term.recv() => {},
            _ = interrupt.recv() => {},
            _ = link.state.changed() => anyhow::bail!("wireless link lost"),
            _ = sleep(Duration::from_secs(600)), if !persistent => anyhow::bail!("radio lease expired"),
        }
        Ok(())
    }
    .await;
    radio.down().await?;
    result
}
