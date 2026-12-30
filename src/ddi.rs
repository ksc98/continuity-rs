//! The Developer Disk Image: without it the phone's RSD lists no
//! `com.apple.coredevice.*` service. The files come from the user's own Xcode
//! (`/Library/Developer/DeveloperDiskImages/iOS_DDI/`); the ticket comes from
//! Apple's TSS server.
//!
//! Two ways in. Phones whose cryptexd offers `CryptexInstall` take the
//! generic DDI cryptex (one build identity for every chip); older phones take
//! the personalized image through the image mounter, which needs a build
//! identity for their exact chip and board.

use crate::tunnel::Tunnel;
use anyhow::{Context, Result, anyhow};
use idevice::{
    cryptexd::{Cryptex1Assets, FEATURE_CRYPTEX_INSTALL, install_ddi, installed_ddi},
    mobile_image_mounter::ImageMounter,
};
use std::path::{Path, PathBuf};

/// `$XDG_DATA_HOME/continuity/ddi/iOS_DDI`, a copy of Xcode's directory.
pub fn default_dir() -> PathBuf {
    std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".local/share")
        })
        .join("continuity/ddi/iOS_DDI")
}

const CRYPTEXD: &str = "com.apple.security.cryptexd.remote";

/// Whether the phone installs the DDI as a cryptex.
pub fn cryptex_route(t: &Tunnel) -> bool {
    t.handshake
        .services
        .get(CRYPTEXD)
        .and_then(|s| s.features.as_ref())
        .is_some_and(|f| f.iter().any(|x| x == FEATURE_CRYPTEX_INSTALL))
}

/// What is mounted: the DDI cryptex's version, or "personalized image".
pub async fn mounted(t: &mut Tunnel) -> Result<Option<String>> {
    if cryptex_route(t) {
        let (handle, handshake) = t.parts();
        let c = installed_ddi(handle, handshake)
            .await
            .context("cryptexd copy-installed")?;
        return Ok(c.map(|c| format!("{} {}", c.identifier, c.version)));
    }
    let mut im: ImageMounter = t.service().await.context("image mounter")?;
    match im.lookup_image("Personalized").await {
        Ok(_) => Ok(Some("personalized image".into())),
        Err(idevice::IdeviceError::NotFound) => Ok(None),
        Err(e) => Err(e).context("LookupImage"),
    }
}

/// The phone's personalization identifiers (ChipID, BoardId, Ap,* keys).
pub async fn identifiers(t: &mut Tunnel) -> Result<plist::Dictionary> {
    let mut im: ImageMounter = t.service().await.context("image mounter")?;
    im.query_personalization_identifiers(None)
        .await
        .context("QueryPersonalizationIdentifiers")
}

fn hex(v: Option<&plist::Value>) -> Option<u64> {
    match v? {
        plist::Value::String(s) => {
            u64::from_str_radix(s.trim_start_matches("0x").trim_start_matches("0X"), 16).ok()
        }
        plist::Value::Integer(i) => i.as_unsigned(),
        _ => None,
    }
}

/// The image and trust cache the manifest names for this chip and board.
fn files_for(
    dir: &Path,
    manifest: &plist::Dictionary,
    chip: u64,
    board: u64,
) -> Result<(PathBuf, PathBuf)> {
    let ids = manifest
        .get("BuildIdentities")
        .and_then(|v| v.as_array())
        .context("BuildManifest has no BuildIdentities")?;
    let id = ids
        .iter()
        .filter_map(|v| v.as_dictionary())
        .find(|d| hex(d.get("ApChipID")) == Some(chip) && hex(d.get("ApBoardID")) == Some(board))
        .ok_or_else(|| {
            anyhow!(
                "this Developer Disk Image has no build identity for chip {chip:#x} board {board:#x}: \
                 it predates the phone; copy the image from a newer Xcode"
            )
        })?;
    let path = |key: &str| -> Result<PathBuf> {
        let p = id
            .get("Manifest")
            .and_then(|m| m.as_dictionary())
            .and_then(|m| m.get(key))
            .and_then(|e| e.as_dictionary())
            .and_then(|e| e.get("Info"))
            .and_then(|i| i.as_dictionary())
            .and_then(|i| i.get("Path"))
            .and_then(|p| p.as_string())
            .with_context(|| format!("build identity has no {key}"))?;
        Ok(dir.join(p))
    };
    Ok((path("PersonalizedDMG")?, path("LoadableTrustCache")?))
}

/// Mount the DDI unless one is mounted; returns what was mounted, or None
/// when it already was.
pub async fn mount(t: &mut Tunnel, dir: &Path) -> Result<Option<String>> {
    if mounted(t).await?.is_some() {
        return Ok(None);
    }
    let restore = dir.join("Restore");
    if cryptex_route(t) {
        let assets = Cryptex1Assets::load(&restore)
            .await
            .with_context(|| format!("DDI cryptex in {}", restore.display()))?;
        let (handle, handshake) = t.parts();
        let c = install_ddi(handle, handshake, &assets)
            .await
            .context("cryptex install")?;
        return Ok(Some(format!("{} {}", c.identifier, c.version)));
    }
    let manifest_bytes = std::fs::read(restore.join("BuildManifest.plist"))
        .with_context(|| format!("reading {}", restore.join("BuildManifest.plist").display()))?;
    let manifest: plist::Dictionary =
        plist::from_bytes(&manifest_bytes).context("parsing BuildManifest.plist")?;
    let ids = identifiers(t).await?;
    let chip = hex(ids.get("ChipID")).context("no ChipID")?;
    let board = hex(ids.get("BoardId")).context("no BoardId")?;
    let (image, trust) = files_for(&restore, &manifest, chip, board)?;
    let image = std::fs::read(&image).with_context(|| format!("reading {}", image.display()))?;
    let trust = std::fs::read(&trust).with_context(|| format!("reading {}", trust.display()))?;
    let ecid = ecid(t).context("the phone's ECID")?;
    let mut im: ImageMounter = t.service().await.context("image mounter")?;
    let (handle, handshake) = t.parts();
    im.mount_personalized_rsd(handle, handshake, image, trust, &manifest_bytes, None, ecid)
        .await
        .context("personalized mount")?;
    Ok(Some("personalized image".into()))
}

/// The ECID (`UniqueChipID`) from the RSD handshake's device properties.
pub fn ecid(t: &Tunnel) -> Option<u64> {
    match t.handshake.properties.get("UniqueChipID")? {
        plist::Value::Integer(i) => i.as_unsigned().or_else(|| i.as_signed().map(|s| s as u64)),
        _ => None,
    }
}
