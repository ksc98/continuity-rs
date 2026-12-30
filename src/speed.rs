//! Measure the paired tunnel with a disposable Apple File Conduit file.
use crate::tunnel::{self, Tunnel};
use anyhow::{Context, Result, ensure};
use idevice::afc::{AfcClient, opcode::AfcFopenMode};
use std::{
    io::Read,
    time::{Duration, Instant},
};
use tokio::time::timeout;

pub async fn run(usb: bool, mib: u32) -> Result<()> {
    let id = tunnel::selected()?;
    let mut t = timeout(Duration::from_secs(15), async {
        if usb {
            Tunnel::usb(Some(&id)).await
        } else {
            Tunnel::wifi(&id).await
        }
    })
    .await
    .context("phone connection timed out")??;
    let mut client = timeout(Duration::from_secs(8), t.service::<AfcClient>())
        .await?
        .context("iPhone file service unavailable. Unlock the phone and retry")?;
    let mut bytes = vec![0; mib as usize * 1024 * 1024];
    std::fs::File::open("/dev/urandom")?.read_exact(&mut bytes)?;
    let path = format!("/.continuity-{}.tmp", uuid::Uuid::new_v4());
    println!("{} · {mib} MiB each way", if usb { "USB" } else { "LAN" });
    let result = tokio::select! {
        r=timeout(Duration::from_secs(120),measure(&mut client,&path,&bytes))=>r.context("speed test timed out").and_then(|r|r),
        _=tokio::signal::ctrl_c()=>Err(anyhow::anyhow!("interrupted")),
    };
    // A cancelled AFC operation can leave an unread frame on the stream.
    drop(client);
    timeout(Duration::from_secs(10), async {
        t.service::<AfcClient>().await?.remove(&path).await?;
        Ok::<_, anyhow::Error>(())
    })
    .await
    .context("cleanup timed out")?
    .with_context(|| format!("could not remove test file {path}"))?;
    let (up, down) = result?;
    println!("  ↑ To iPhone    {}", rate(bytes.len(), up));
    println!("  ↓ From iPhone  {}", rate(bytes.len(), down));
    println!("  Verified byte for byte");
    Ok(())
}
fn rate(size: usize, elapsed: Duration) -> String {
    let megabytes_per_sec = size as f64 / elapsed.as_secs_f64() / 1e6;
    format!(
        "{megabytes_per_sec:.2} MB/s  ({:.1} Mbps)",
        megabytes_per_sec * 8.
    )
}
async fn measure(client: &mut AfcClient, path: &str, bytes: &[u8]) -> Result<(Duration, Duration)> {
    let mut file = client.open(path, AfcFopenMode::WrOnly).await?;
    let start = Instant::now();
    file.write_entire(bytes).await?;
    file.close().await?;
    let upload = start.elapsed();
    let mut file = client.open(path, AfcFopenMode::RdOnly).await?;
    let start = Instant::now();
    let received = file.read_n(bytes.len()).await?;
    let elapsed = start.elapsed();
    file.close().await?;
    ensure!(received == bytes, "round-trip verification failed");
    Ok((upload, elapsed))
}
#[test]
fn rates_use_decimal_network_units() {
    assert_eq!(
        rate(1_000_000, Duration::from_millis(500)),
        "2.00 MB/s  (16.0 Mbps)"
    );
}
