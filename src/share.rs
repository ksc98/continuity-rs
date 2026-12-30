//! One local stream per instrument. Dropping the phone session cancels all
//! relays. A generation ID prevents old clients using a new port directory.
use crate::tunnel::Tunnel;
use anyhow::{Context, Result, ensure};
use std::{os::unix::fs::MetadataExt, path::PathBuf, time::Duration};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{UnixListener, UnixStream},
    task::JoinSet,
    time::timeout,
};
use tokio_util::task::AbortOnDropHandle;

const SERVICES: &[&str] = &[
    "com.apple.instruments.dtservicehub",
    "com.apple.mobile.lockdown.remote.trusted",
    "com.apple.mobile.diagnostics_relay.shim.remote",
    "com.apple.mobile.notification_proxy.shim.remote",
    "com.apple.mobile.notification_proxy.remote",
    "com.apple.os_trace_relay.shim.remote",
    "com.apple.crashreportcopymobile.shim.remote",
];

// RSD discovery runs once per tunnel. Pass the existing directory to
// clients so they do not need a second handshake or a pairing record.
fn directory(tunnel: &Tunnel) -> Result<Vec<u8>> {
    use plist::{Dictionary, Value};
    let h = &tunnel.handshake;
    let mut services = Dictionary::new();
    for (name, service) in &h.services {
        let mut entry = Dictionary::new();
        entry.insert("port".into(), service.port.into());
        entry.insert("entitlement".into(), service.entitlement.clone().into());
        entry.insert("uses_remote_xpc".into(), service.uses_remote_xpc.into());
        if let Some(version) = service.service_version {
            entry.insert("service_version".into(), version.into());
        }
        if let Some(features) = &service.features {
            entry.insert(
                "features".into(),
                Value::Array(features.iter().cloned().map(Value::from).collect()),
            );
        }
        services.insert(name.clone(), entry.into());
    }
    let mut dir = Dictionary::new();
    dir.insert("services".into(), services.into());
    dir.insert(
        "properties".into(),
        Value::Dictionary(h.properties.clone().into_iter().collect()),
    );
    dir.insert("uuid".into(), h.uuid.clone().into());
    dir.insert(
        "protocol_version".into(),
        (h.protocol_version as u64).into(),
    );
    let mut bytes = Vec::new();
    Value::Dictionary(dir).to_writer_binary(&mut bytes)?;
    Ok(bytes)
}

pub fn start(mut tunnel: Tunnel, transport: &'static str) -> Result<AbortOnDropHandle<()>> {
    let path =
        PathBuf::from(std::env::var_os("XDG_RUNTIME_DIR").context("missing runtime directory")?)
            .join("continuity-itop.sock");
    if path.exists() {
        ensure!(
            std::os::unix::fs::FileTypeExt::is_socket(&path.symlink_metadata()?.file_type()),
            "unexpected socket path"
        );
        std::fs::remove_file(&path)?;
    }
    let listener = UnixListener::bind(&path)?;
    let owner = path.metadata()?.uid();
    let generation = *uuid::Uuid::new_v4().as_bytes();
    let mut ports = vec![0];
    for name in SERVICES {
        if let Some(service) = tunnel.handshake.services.get(*name) {
            ports.push(service.port);
        }
    }
    let directory = std::sync::Arc::new(directory(&tunnel)?);
    let adapter = tunnel.parts().0.clone();
    Ok(AbortOnDropHandle::new(tokio::spawn(async move {
        let mut tasks = JoinSet::new();
        loop {
            tokio::select! {
                Some(_) = tasks.join_next() => {},
                client = listener.accept() => {
                    let Ok((mut socket, _)) = client else { break };
                    if tasks.len() >= 96 || socket.peer_cred().map(|c| c.uid()).ok() != Some(owner) { continue }
                    let mut adapter = adapter.clone();
                    let ports = ports.clone();
                    let directory = directory.clone();
                    tasks.spawn(async move {
                        let remote = timeout(Duration::from_secs(5), async {
                            let port = request(&mut socket, generation, transport, &ports).await?;
                            if port == 0 {
                                socket.write_u8(1).await?;
                                socket.write_all(&directory).await?;
                                return Ok(None);
                            }
                            let stream = adapter.connect(port).await?;
                            socket.write_u8(1).await?;
                            Ok::<_,anyhow::Error>(Some(stream))
                        }).await??;
                        if let Some(remote) = remote {
                            // The adapter only closes on drop. Stop both directions
                            // on EOF so an idle phone cannot keep a departed client alive.
                            let (mut rx, mut tx) = socket.split();
                            let (mut reader, mut writer) = tokio::io::split(remote);
                            tokio::select! {
                                result = tokio::io::copy(&mut rx, &mut writer) => result?,
                                result = tokio::io::copy(&mut reader, &mut tx) => result?,
                            };
                        }
                        Ok::<_,anyhow::Error>(())
                    });
                }
            }
        }
    })))
}

// v1: version, transport (1 USB / 2 LAN), generation. Client echoes the
// generation and a big-endian port (0 for the RSD directory). 1 means ready.
async fn request(
    socket: &mut UnixStream,
    generation: [u8; 16],
    transport: &str,
    ports: &[u16],
) -> Result<u16> {
    socket
        .write_all(&[1, if transport == "USB" { 1 } else { 2 }])
        .await?;
    socket.write_all(&generation).await?;
    let mut echo = [0; 16];
    socket.read_exact(&mut echo).await?;
    let port = socket.read_u16().await?;
    ensure!(
        echo == generation && ports.contains(&port),
        "stale session or unsupported service"
    );
    Ok(port)
}

#[tokio::test]
async fn restricts_services_to_the_current_session() {
    for (id, port, allowed) in [(1, 0, true), (1, 42, true), (2, 42, false), (1, 43, false)] {
        let (mut client, mut server) = UnixStream::pair().unwrap();
        client.write_all(&[id; 16]).await.unwrap();
        client.write_u16(port).await.unwrap();
        assert_eq!(
            request(&mut server, [1; 16], "LAN", &[0, 42]).await.is_ok(),
            allowed
        );
    }
}
