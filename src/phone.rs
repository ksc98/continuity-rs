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
    client: RemoteXpcClient<Box<dyn ReadWrite>>,
    seen: Option<Value>,
    pub events: watch::Receiver<()>,
    _reader: AbortOnDropHandle<()>,
    pub kind: &'static str,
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
            Some(t) => (t, "Wi-Fi"),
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
            client,
            events,
            seen: None,
            _reader: reader,
            kind,
        };
        phone.seen = phone.pull("allPromised").await?.as_ref().and_then(stamp);
        Ok(phone)
    }
    async fn pull(&mut self, policy: &str) -> Result<Option<Value>> {
        let mut data = Dictionary::new();
        data.insert(policy.into(), XPCObject::Dictionary(Dictionary::new()));
        self.client.send_object(xpc!({"command":"PULL","pasteboardName":"general","dataPolicy":XPCObject::Dictionary(data)}),true).await?;
        let reply = self.client.recv().await?;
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
