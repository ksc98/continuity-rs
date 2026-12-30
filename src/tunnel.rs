//! The developer tunnel over Wi-Fi, in process: mDNS `_remotepairing._tcp` →
//! pair-verify with a stored RemotePairing record → TLS-PSK tunnel → userspace
//! TCP (jktcp) → RSD. The USB fallback also uses usbmuxd.

use anyhow::{Context, Result, anyhow};
use idevice::{
    IdeviceService, RemoteXpcClient, RsdService,
    core_device_proxy::CoreDeviceProxy,
    remote_pairing::{
        RemotePairingClient, RpPairingFile, RpPairingSocket, connect_tls_psk_tunnel_native,
    },
    rsd::RsdHandshake,
    tcp::{adapter::Adapter, handle::AdapterHandle},
    usbmuxd::{Connection, UsbmuxdConnection, UsbmuxdDevice},
};
use std::{net::IpAddr, path::PathBuf, time::Duration};

/// Name this host gives itself in the RemotePairing handshake.
const HOST: &str = "continuity";

/// Cloning shares the tunnel (the userspace TCP stack and the RSD directory).
#[derive(Clone)]
pub struct Tunnel {
    pub udid: String,
    handle: AdapterHandle,
    pub handshake: RsdHandshake,
}

pub fn home() -> PathBuf {
    std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            PathBuf::from(std::env::var_os("HOME").expect("HOME")).join(".local/share")
        })
        .join("continuity")
}
pub fn selected() -> Result<String> {
    let id = std::fs::read_to_string(home().join("device")).context("run continuity pair first")?;
    let id = id.trim();
    anyhow::ensure!(
        !id.is_empty() && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-'),
        "invalid device record"
    );
    Ok(id.to_owned())
}

async fn usb_device(want: Option<&str>) -> Result<UsbmuxdDevice> {
    let mut mux = UsbmuxdConnection::default().await?;
    let mut devices = mux.get_devices().await?.into_iter().filter(|d| {
        matches!(d.connection_type, Connection::Usb) && want.is_none_or(|id| id == d.udid)
    });
    let dev = devices.next().context("attach an unlocked iPhone by USB")?;
    anyhow::ensure!(devices.next().is_none(), "attach just one phone to pair");
    Ok(dev)
}

/// Establish USB trust without requiring external pairing utilities.
pub async fn developer_mode() -> Result<String> {
    use idevice::{
        IdeviceError, amfi::AmfiClient, lockdown::LockdownClient,
        mobile_image_mounter::ImageMounter,
    };
    let dev = usb_device(None).await?;
    let provider = dev.to_provider(Default::default(), HOST);
    let mut mux = UsbmuxdConnection::default().await?;
    let mut lockdown = LockdownClient::connect(&provider).await?;
    let trusted = match mux.get_pair_record(&dev.udid).await {
        Ok(record) => match lockdown.start_session(&record).await {
            Ok(_) => true,
            Err(IdeviceError::InvalidHostID) => false,
            Err(e) => return Err(e).context("unlock the phone to verify USB trust"),
        },
        Err(IdeviceError::UnexpectedResponse(_)) => false,
        Err(e) => return Err(e.into()),
    };
    if !trusted {
        eprintln!("Unlock your iPhone and tap Trust to continue.");
        let host_id = uuid::Uuid::new_v4().to_string().to_uppercase();
        let mut record = lockdown
            .pair(host_id, mux.get_buid().await?, Some(HOST))
            .await
            .context("confirm Trust on the phone")?;
        lockdown.start_session(&record).await?;
        record.udid = Some(dev.udid.clone());
        mux.save_pair_record(&dev.udid, record.serialize()?).await?;
    }
    drop(lockdown);
    let mut image = ImageMounter::connect(&provider)
        .await
        .context("unlock the iPhone to check Developer Mode")?;
    if !image.query_developer_mode_status().await? {
        AmfiClient::connect(&provider)
            .await?
            .reveal_developer_mode_option_in_ui()
            .await
            .context("could not reveal Developer Mode")?;
        anyhow::bail!(
            "On the iPhone, turn on Settings → Privacy & Security → Developer Mode, confirm the restart and enable it after unlocking. Then run continuity pair again."
        );
    }
    Ok(dev.udid)
}

pub async fn pair() -> Result<()> {
    use std::os::unix::fs::DirBuilderExt;
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(home())?;
    let id = developer_mode().await?;
    let mut t = Tunnel::usb(Some(&id)).await?;
    let mut conn = t
        .xpc("com.apple.internal.dt.coredevice.untrusted.tunnelservice")
        .await?;
    conn.recv_root().await?;
    let mut record = RpPairingFile::generate(HOST);
    let mut rpc = RemotePairingClient::new(conn, HOST);
    rpc.connect(&mut record, async || "000000".to_owned())
        .await
        .context("confirm Trust on the phone")?;
    let path = home().join(format!("{}.plist", t.udid));
    save(&path, &record.to_bytes())?;
    save(&home().join("device"), t.udid.as_bytes())
}
fn save(path: &std::path::Path, bytes: &[u8]) -> Result<()> {
    use std::{io::Write, os::unix::fs::OpenOptionsExt};
    let tmp = path.with_extension("tmp");
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&tmp)?;
    f.write_all(bytes)?;
    f.sync_all()?;
    std::fs::rename(tmp, path)?;
    Ok(())
}

impl Tunnel {
    pub async fn xpc(
        &mut self,
        name: &str,
    ) -> Result<RemoteXpcClient<Box<dyn idevice::ReadWrite>>> {
        let port = self
            .handshake
            .services
            .get(name)
            .context("missing service")?
            .port;
        let stream = self.handle.connect(port).await?;
        let mut conn =
            RemoteXpcClient::new(Box::new(stream) as Box<dyn idevice::ReadWrite>).await?;
        conn.do_handshake().await?;
        Ok(conn)
    }
    pub async fn usb(want: Option<&str>) -> Result<Self> {
        let dev = usb_device(want).await?;
        let proxy = CoreDeviceProxy::connect(&dev.to_provider(Default::default(), HOST)).await?;
        let port = proxy.tunnel_info().server_rsd_port;
        let mut handle = proxy.create_software_tunnel()?.to_async_handle();
        let handshake = RsdHandshake::new(handle.connect(port).await?).await?;
        Ok(Self {
            udid: dev.udid,
            handle,
            handshake,
        })
    }
    pub async fn wifi(id: &str) -> Result<Self> {
        let record = RpPairingFile::read_from_file(home().join(format!("{id}.plist"))).await?;
        let mut rx = browse("_remotepairing._tcp.local.", Duration::from_secs(4))?;
        let mut last = anyhow!("no RemotePairing advertisement");
        while let Some((ip, port)) = rx.recv().await {
            match Self::connect(id, record.clone(), ip, port).await {
                Ok(t) => return Ok(t),
                Err(e) => last = e,
            }
        }
        Err(last)
    }
    async fn connect(id: &str, mut rpf: RpPairingFile, ip: IpAddr, port: u16) -> Result<Self> {
        let stream = tokio::time::timeout(
            Duration::from_secs(4),
            tokio::net::TcpStream::connect((ip, port)),
        )
        .await
        .context("RemotePairing connect: timed out")??;
        let mut rpc = RemotePairingClient::new(RpPairingSocket::new(stream), HOST);
        tokio::time::timeout(Duration::from_secs(6), async {
            rpc.attempt_pair_verify().await?;
            rpc.validate_pairing(&mut rpf).await
        })
        .await
        .context("pair-verify: timed out")?
        .context("pair-verify")?;
        let listener = rpc.create_tcp_listener().await.context("tunnel listener")?;
        let ts = tokio::net::TcpStream::connect((ip, listener))
            .await
            .context("tunnel connect")?;
        let tunnel = connect_tls_psk_tunnel_native(ts, rpc.encryption_key())
            .await
            .context("TLS-PSK tunnel")?;
        let client = tunnel
            .info
            .client_address
            .parse()
            .context("tunnel client address")?;
        let server = tunnel
            .info
            .server_address
            .parse()
            .context("tunnel server address")?;
        let rsd_port = tunnel.info.server_rsd_port;
        let mut handle =
            Adapter::new(Box::new(tunnel.into_inner()), client, server).to_async_handle();
        let rsd = handle.connect(rsd_port).await.context("RSD connect")?;
        let handshake = RsdHandshake::new(rsd).await.context("RSD handshake")?;
        anyhow::ensure!(
            handshake
                .properties
                .get("UniqueDeviceID")
                .and_then(plist::Value::as_string)
                == Some(id),
            "unexpected device"
        );
        Ok(Tunnel {
            udid: id.to_owned(),
            handle,
            handshake,
        })
    }

    pub fn has(&self, service: &str) -> bool {
        self.handshake.services.contains_key(service)
    }

    pub async fn service<T: RsdService>(&mut self) -> Result<T> {
        Ok(T::connect_rsd(&mut self.handle, &mut self.handshake).await?)
    }

    /// The adapter and directory together, for idevice calls that take both.
    pub fn parts(&mut self) -> (&mut AdapterHandle, &mut RsdHandshake) {
        (&mut self.handle, &mut self.handshake)
    }
}

/// Resolved `(address, port)` pairs of an mDNS service as they arrive. IPv4
/// first; link-local IPv6 is skipped (the resolver gives no scope).
fn browse(
    service: &'static str,
    timeout: Duration,
) -> Result<tokio::sync::mpsc::UnboundedReceiver<(IpAddr, u16)>> {
    use mdns_sd::{ServiceDaemon, ServiceEvent};
    let mdns = ServiceDaemon::new().context("starting mDNS")?;
    let rx = mdns.browse(service).context("mDNS browse")?;
    let (tx, out) = tokio::sync::mpsc::unbounded_channel();
    std::thread::spawn(move || {
        let deadline = std::time::Instant::now() + timeout;
        let mut seen = Vec::new();
        while let Some(left) = deadline.checked_duration_since(std::time::Instant::now()) {
            match rx.recv_timeout(left) {
                Ok(ServiceEvent::ServiceResolved(info)) => {
                    let port = info.get_port();
                    let mut ips: Vec<IpAddr> = info
                        .get_addresses()
                        .iter()
                        .map(|a| a.to_ip_addr())
                        .collect();
                    ips.sort_by_key(|a| !a.is_ipv4());
                    for ip in ips {
                        let link_local_v6 =
                            matches!(ip, IpAddr::V6(v6) if (v6.segments()[0] & 0xffc0) == 0xfe80);
                        if !link_local_v6 && !seen.contains(&(ip, port)) {
                            seen.push((ip, port));
                            if tx.send((ip, port)).is_err() {
                                break;
                            }
                        }
                    }
                }
                Ok(_) => {}
                Err(_) => break,
            }
            if tx.is_closed() {
                break;
            }
        }
        let _ = mdns.shutdown();
    });
    Ok(out)
}
