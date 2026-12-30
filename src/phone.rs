//! One serialized RemoteXPC pasteboard connection per session. The notification
//! reader owns a separate stream and is never cancelled mid-frame for a copy.
use crate::{
    clip::{self, Clip, PNG},
    ddi,
    tunnel::{self, Tunnel},
};
use anyhow::{Context, Result, ensure};
use idevice::{
    ReadWrite, RemoteXpcClient,
    notification_proxy::RemoteNotificationProxyClient,
    xpc,
    xpc::{Dictionary, XPCObject},
};
use plist::Value;
use tokio::{
    sync::watch,
    time::{Duration, timeout},
};
use tokio_util::task::AbortOnDropHandle;
const BOARD: &str = "com.apple.coredevice.pasteboardservice";
const CHANGED: &str = "com.apple.pasteboard.notify.changed";
type Proxy = RemoteNotificationProxyClient<Box<dyn ReadWrite>>;
pub struct Phone {
    _share: Option<AbortOnDropHandle<()>>,
    client: RemoteXpcClient<Box<dyn ReadWrite>>,
    seen: Option<Value>,
    pub events: watch::Receiver<()>,
    _reader: AbortOnDropHandle<()>,
    pub connection: Connection,
}
fn stamp(board: &Value) -> Option<Value> {
    let meta = board.as_dictionary()?.get("metadata")?;
    meta.as_dictionary()?.get("changeCount")?;
    Some(meta.clone())
}
impl Phone {
    pub async fn connect(usb: bool) -> Result<Self> {
        let id = tunnel::selected()?;
        let wifi = if usb {
            None
        } else {
            timeout(Duration::from_secs(12), Tunnel::wifi(&id))
                .await
                .ok()
                .and_then(Result::ok)
        };
        let (mut t, kind) = match wifi {
            Some(t) => (t, "LAN"),
            None => (
                timeout(Duration::from_secs(10), Tunnel::usb(Some(&id))).await??,
                "USB",
            ),
        };
        if !t.has(BOARD) {
            ddi::mount(&mut t, &ddi::default_dir()).await?;
            drop(t);
            t = if kind == "USB" {
                Tunnel::usb(Some(&id)).await?
            } else {
                Tunnel::wifi(&id).await?
            };
        }
        let connection = describe(&mut t, kind).await;
        let mut proxy: Proxy = t.service().await?;
        proxy.observe_notification(CHANGED).await?;
        let (tx, events) = watch::channel(());
        let reader = AbortOnDropHandle::new(tokio::spawn(async move {
            while let Ok(event) = proxy.receive_notification().await {
                if event == CHANGED && tx.send(()).is_err() {
                    break;
                }
            }
        }));
        let client = t.xpc(BOARD).await?;
        let mut phone = Self {
            _share: None,
            client,
            events,
            seen: None,
            _reader: reader,
            connection,
        };
        phone.seen = phone.pull("allPromised").await?.as_ref().and_then(stamp);
        phone._share = crate::share::start(t, kind)
            .map_err(|e| eprintln!("Tunnel sharing unavailable: {e}"))
            .ok();
        Ok(phone)
    }
    async fn pull(&mut self, policy: &str) -> Result<Option<Value>> {
        let mut data = Dictionary::new();
        data.insert(policy.into(), XPCObject::Dictionary(Dictionary::new()));
        let started = std::time::Instant::now();
        self.client.send_object(xpc!({"command":"PULL","pasteboardName":"general","dataPolicy":XPCObject::Dictionary(data)}),true).await?;
        let reply = self.client.recv().await?;
        if policy == "allPromised" {
            self.connection.response = Some(started.elapsed());
        }
        let mut dict = reply.into_dictionary().context("invalid PULL reply")?;
        // iOS can refuse a confidential, transient or already-synced copy.
        if dict.contains_key("error") {
            return Ok(None);
        }
        let board = dict.remove("pasteboard").context("missing pasteboard")?;
        ensure!(stamp(&board).is_some(), "missing clipboard revision");
        Ok(Some(board))
    }
    pub async fn baseline(&mut self) -> Result<()> {
        self.seen = self.pull("allPromised").await?.as_ref().and_then(stamp);
        Ok(())
    }
    pub async fn read(&mut self) -> Result<Option<Clip>> {
        let current = self.pull("allPromised").await?.as_ref().and_then(stamp);
        if current == self.seen {
            return Ok(None);
        }
        let Some(board) = self.pull("promiseSecondary").await? else {
            return Ok(None);
        };
        self.seen = stamp(&board);
        let Some(mut decoded) = tokio::task::spawn_blocking(move || clip::decode(&board)).await?
        else {
            return Ok(None);
        };
        if decoded.unresolved
            && let Some(full) = self.pull("allResolved").await?
        {
            if stamp(&full) != self.seen {
                return Ok(None);
            }
            let Some(all) = tokio::task::spawn_blocking(move || clip::decode(&full)).await? else {
                return Ok(None);
            };
            if all.clip.size() > 0 {
                decoded = all
            }
        }
        if decoded.clip.size() == 0 {
            return Ok(None);
        }
        if self.pull("allPromised").await?.as_ref().and_then(stamp) != self.seen {
            return Ok(None);
        }
        Ok(Some(decoded.clip))
    }
    pub async fn write(&mut self, clip: &Clip) -> Result<()> {
        let (types, bytes) = if let Some(text) = clip.text() {
            (
                vec!["public.utf8-plain-text", "public.plain-text", "public.text"],
                text.as_bytes(),
            )
        } else {
            (
                vec!["public.png"],
                clip.get(PNG).context("no phone representation")?,
            )
        };
        let mut data = Dictionary::new();
        for uti in &types {
            data.insert((*uti).into(), xpc!({"data":bytes}));
        }
        self.client.send_object(xpc!({"command":"SET","pasteboardName":"general","items":[{"types":types,"data":XPCObject::Dictionary(data)}],"sourceMetadata":XPCObject::Null}),true).await?;
        let reply = self.client.recv().await?;
        self.seen = reply
            .as_dictionary()
            .and_then(|d| d.get("pasteboard"))
            .and_then(stamp);
        ensure!(self.seen.is_some(), "phone rejected clipboard write");
        Ok(())
    }
}

/// Use the paired device's own labels. Missing metadata must not block sync.
async fn describe(t: &mut Tunnel, transport: &'static str) -> Connection {
    let mut name = None;
    let mut model = None;
    let _ = timeout(Duration::from_secs(2), async {
        if let Ok(mut client) = t.service::<idevice::lockdown::LockdownClient>().await {
            for (key, field) in [("MarketingName", &mut model), ("DeviceName", &mut name)] {
                if let Ok(Value::String(value)) = client.get_value(Some(key), None).await {
                    *field = Some(value);
                }
            }
        }
    })
    .await;
    let property = |key: &str| t.handshake.properties.get(key).and_then(Value::as_string);
    connection_label(
        name.as_deref().or(property("DeviceName")),
        model.as_deref().or(property("ProductType")),
        property("OSVersion"),
        transport,
    )
}

#[derive(Clone, Default)]
pub struct Connection {
    pub name: String,
    pub detail: String,
    pub transport: &'static str,
    pub response: Option<Duration>,
}

fn connection_label(
    name: Option<&str>,
    model: Option<&str>,
    version: Option<&str>,
    transport: &'static str,
) -> Connection {
    fn clean(s: &str) -> Option<String> {
        let s: String = s
            .trim()
            .chars()
            .filter(|c| !c.is_control())
            .take(80)
            .collect();
        (!s.is_empty()).then_some(s)
    }
    let model = model.and_then(clean);
    let name = name
        .and_then(clean)
        .or_else(|| model.clone())
        .unwrap_or_else(|| "iPhone".into());
    let detail = model
        .filter(|m| m != &name)
        .into_iter()
        .chain(version.and_then(clean).map(|v| format!("iOS {v}")))
        .collect::<Vec<_>>()
        .join(" · ");
    Connection {
        name,
        detail,
        transport,
        response: None,
    }
}

#[test]
fn phone_labels_are_optional_and_unique() {
    assert_eq!(connection_label(None, None, None, "USB").name, "iPhone");
    let c = connection_label(Some("Phone\n"), Some("Phone"), Some("18.1"), "LAN");
    assert_eq!(c.name, "Phone");
    assert_eq!(c.detail, "iOS 18.1");
}
