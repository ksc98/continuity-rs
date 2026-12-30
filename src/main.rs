#![forbid(unsafe_code)]
mod allowlist;
mod clip;
mod ddi;
mod desktop;
mod discovery;
mod history;
mod phone;
mod proximity;
mod receiver;
mod service;
mod speed;
mod transfer;
mod tray;
mod tunnel;
use anyhow::{Result, ensure};
use clap::{Parser, Subcommand};
use std::io::IsTerminal;
#[derive(Parser)]
#[command(version, about)]
struct Cli {
    #[command(subcommand)]
    command: Action,
}
#[derive(Subcommand)]
enum Action {
    /// Check USB trust and reveal the Developer Mode switch in Settings.
    DeveloperMode,
    /// Establish USB trust, check Developer Mode and pair for LAN sync.
    Pair,
    /// Run the clipboard and tray in the foreground.
    Run {
        #[arg(long)]
        usb: bool,
    },
    /// Install a systemd user service and start it now.
    Enable,
    /// Stop clipboard sync and disable its user service.
    Disable,
    /// Send or receive files via an experimental AWDL session.
    Drop {
        #[command(subcommand)]
        command: transfer::Command,
    },
    Status,
    /// Measure verified file throughput to the paired phone over LAN or USB.
    SpeedTest {
        #[arg(long)]
        usb: bool,
        /// Payload size in MiB.
        #[arg(long,default_value_t=4,value_parser=clap::value_parser!(u32).range(1..=64))]
        mib: u32,
    },
    Pause,
    Resume,
    /// List or search the local, in-memory history.
    History {
        search: Option<String>,
    },
    Restore {
        id: u64,
    },
    Pin {
        id: u64,
    },
    Delete {
        id: u64,
    },
    Clear,
    /// Enable with a connected Bluetooth address, disable with "off".
    Proximity {
        device: String,
    },
}
fn systemctl(args: &[&str]) -> Result<()> {
    ensure!(
        std::process::Command::new("systemctl")
            .arg("--user")
            .args(args)
            .status()?
            .success(),
        "systemd request failed"
    );
    Ok(())
}
fn enable() -> Result<()> {
    tunnel::selected()?;
    let dir = std::env::var_os("XDG_CONFIG_HOME")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| {
            std::path::PathBuf::from(std::env::var_os("HOME").expect("HOME")).join(".config")
        })
        .join("systemd/user");
    std::fs::create_dir_all(&dir)?;
    let exe = std::env::current_exe()?;
    let path = exe
        .to_str()
        .ok_or_else(|| anyhow::anyhow!("executable path must be UTF-8"))?;
    ensure!(
        !path.contains(['\n', '\r', '"', '\\', '%', '$']),
        "unsupported executable path"
    );
    std::fs::write(
        dir.join("continuity.service"),
        include_str!("../continuity.service").replace("@BIN@", path),
    )?;
    systemctl(&["daemon-reload"])?;
    systemctl(&["enable", "--now", "continuity.service"])
}
#[tokio::main(worker_threads = 3)]
async fn main() -> Result<()> {
    use Action::*;
    let action = match Cli::parse().command {
        DeveloperMode => {
            tunnel::developer_mode().await?;
            println!("USB trusted · Developer Mode enabled");
            return Ok(());
        }
        Pair => {
            tunnel::pair().await?;
            println!("Paired. Run continuity enable.");
            return Ok(());
        }
        Run { usb } => return service::run(usb).await,
        Enable => return enable(),
        Disable => return systemctl(&["disable", "--now", "continuity.service"]),
        Drop { command } => return transfer::run(command).await,
        SpeedTest { usb, mib } => return speed::run(usb, mib).await,
        Status
            if std::io::stdout().is_terminal()
                && std::env::var_os("NO_COLOR").is_none()
                && std::env::var("TERM").is_ok_and(|v| v != "dumb") =>
        {
            "status color".into()
        }
        Status => "status".into(),
        Pause => "pause".into(),
        Resume => "resume".into(),
        Clear => "clear".into(),
        History { search } => format!("history {}", search.unwrap_or_default()),
        Restore { id } => format!("restore {id}"),
        Pin { id } => format!("pin {id}"),
        Delete { id } => format!("delete {id}"),
        Proximity { device } => return proximity::set((device != "off").then_some(device)).await,
    };
    println!("{}", service::request(&action).await?);
    Ok(())
}
