//! Trust is opt-in per TLS client certificate. Never use a name, address,
//! or unsigned AirDrop request field as a credential.
use anyhow::{Result, ensure};
use sha2::{Digest, Sha256};
use std::{fs, path::PathBuf};
use tokio::process::Command;

pub fn fingerprint(cert: &[u8]) -> String {
    format!("{:x}", Sha256::digest(cert))
}

#[cfg(test)]
fn dir() -> PathBuf {
    thread_local! {static ROOT:tempfile::TempDir=tempfile::tempdir().unwrap();}
    ROOT.with(|root| root.path().join("airdrop-allowed"))
}

#[cfg(not(test))]
fn dir() -> PathBuf {
    crate::tunnel::home().join("airdrop-allowed")
}
fn valid(id: &str) -> bool {
    id.len() == 64 && id.bytes().all(|c| c.is_ascii_hexdigit())
}
pub fn entries() -> Vec<(String, String)> {
    let mut values: Vec<_> = dir()
        .read_dir()
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|f| {
            let id = f.file_name().into_string().ok()?;
            if !valid(&id) {
                return None;
            }
            let name = fs::read_to_string(f.path()).ok()?;
            Some((id, name))
        })
        .collect();
    values.sort();
    values
}
pub(crate) fn remember(id: &str, name: &str) -> Result<()> {
    ensure!(valid(id), "invalid fingerprint");
    fs::create_dir_all(dir())?;
    fs::write(dir().join(id), name)?;
    Ok(())
}
pub fn forget(id: &str) -> Result<()> {
    ensure!(valid(id), "invalid fingerprint");
    fs::remove_file(dir().join(id))?;
    Ok(())
}
pub(crate) fn allowed(id: &str) -> bool {
    valid(id) && dir().join(id).is_file()
}
pub async fn approve(question: &str, name: &str, id: Option<&str>) -> bool {
    let Some(id) = id.filter(|s| valid(s)) else {
        return crate::transfer::confirm(question).await;
    };
    if allowed(id) {
        return true;
    }
    let text = format!(
        "{question}\n\nCertificate SHA-256\n{}\n{}\n\nAlways allow skips future prompts for files and web links from this certificate.",
        &id[..32],
        &id[32..]
    );
    let Ok(output) = Command::new("zenity")
        .args([
            "--question",
            "--no-markup",
            "--title=AirDrop",
            "--ok-label=Accept once",
            "--cancel-label=Decline",
            "--extra-button=Always allow",
            "--text",
            &text,
        ])
        .kill_on_drop(true)
        .output()
        .await
    else {
        return false;
    };
    if output.stdout == b"Always allow\n" || output.stdout == b"Always allow" {
        if let Err(e) = remember(id, name) {
            eprintln!("Could not save AirDrop permission: {e}");
        }
        return true;
    }
    output.status.success()
}

#[test]
fn fingerprints_are_specific_to_the_certificate() {
    let first = fingerprint(b"first");
    assert!(valid(&first));
    assert_ne!(first, fingerprint(b"second"));
    assert!(!valid("../device"));
    assert!(!valid(&".".repeat(64)));
}
