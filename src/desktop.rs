//! Clipboard ownership lives for the lifetime of the service. Never read an
//! offer marked private or one that we published ourselves.
use crate::clip::{self, Clip, MAX_IMAGE, OWNER, PNG, TEXT};
use anyhow::{Result, anyhow};
use clipboard_rs::{
    Clipboard, ClipboardContent, ClipboardContext, ClipboardHandler, ClipboardWatcher,
    ClipboardWatcherContext,
};
use std::{
    io::Read,
    sync::{Arc, Mutex},
    thread,
};
use tokio::sync::watch;
use wl_clipboard_rs::{
    copy::{MimeSource, MimeType, Options, Source},
    paste::Seat,
    watch::{ClipboardEvent, ClipboardType, Watcher},
};

const TEXT_TYPES: [&str; 6] = [
    "text/plain;charset=utf-8",
    "text/plain;charset=UTF-8",
    "UTF8_STRING",
    TEXT,
    "TEXT",
    "STRING",
];
pub type Changes = watch::Receiver<Option<Clip>>;
#[derive(Clone)]
pub struct Desktop(Option<Arc<Mutex<ClipboardContext>>>);

fn preferred(types: &[String]) -> Option<&str> {
    if types.iter().any(|t| clip::protected(t) || t == OWNER) {
        return None;
    }
    TEXT_TYPES
        .into_iter()
        .chain([PNG])
        .find(|t| types.iter().any(|m| m == t))
        .or_else(|| {
            types
                .iter()
                .find(|m| m.starts_with("image/"))
                .map(String::as_str)
        })
}

fn read(mime: &str, bytes: Vec<u8>) -> Option<Clip> {
    if bytes.is_empty() || bytes.len() > MAX_IMAGE {
        return None;
    }
    if mime.starts_with("image/") {
        Some(Clip::primary(PNG, &clip::png(&bytes)?))
    } else {
        std::str::from_utf8(&bytes).ok()?;
        Some(Clip::primary(TEXT, &bytes))
    }
}

fn wayland(mut watcher: Watcher, tx: watch::Sender<Option<Clip>>) -> Result<()> {
    // Do not replay a copy made before startup.
    watcher.next_event()?;
    while let Some(event) = watcher.next_event()? {
        let selection = match event {
            ClipboardEvent::Changed {
                mime_types,
                mut offer,
                ..
            } => preferred(&mime_types).and_then(|mime| {
                let mut bytes = Vec::new();
                offer
                    .receive(mime)
                    .ok()?
                    .take(MAX_IMAGE as u64 + 1)
                    .read_to_end(&mut bytes)
                    .ok()?;
                read(mime, bytes)
            }),
            ClipboardEvent::Cleared { .. } => None,
        };
        if tx.send(selection).is_err() {
            break;
        }
    }
    Ok(())
}
struct XEvents(ClipboardContext, watch::Sender<Option<Clip>>);
impl ClipboardHandler for XEvents {
    fn on_clipboard_change(&mut self) {
        let clip = self.0.available_formats().ok().and_then(|types| {
            let mime = preferred(&types)?;
            read(mime, self.0.get_buffer(mime).ok()?)
        });
        self.1.send_replace(clip);
    }
}
impl Desktop {
    pub fn start() -> Result<(Self, Changes)> {
        let (tx, rx) = watch::channel(None);
        if std::env::var_os("WAYLAND_DISPLAY").is_some() {
            let watcher = Watcher::new(ClipboardType::Regular, Seat::Unspecified)?;
            thread::spawn(move || {
                let _ = wayland(watcher, tx);
            });
            return Ok((Self(None), rx));
        }
        let context = || ClipboardContext::new().map_err(|_| anyhow!("X11 clipboard unavailable"));
        let events = XEvents(context()?, tx);
        let mut watcher =
            ClipboardWatcherContext::new().map_err(|_| anyhow!("XFixes unavailable"))?;
        thread::spawn(move || watcher.add_handler(events).start_watch());
        Ok((Self(Some(Arc::new(Mutex::new(context()?)))), rx))
    }
    pub fn publish(&self, clip: &Clip) -> Result<()> {
        let types = clip.iter().chain([(OWNER, b"1".as_slice())]);
        if let Some(x) = &self.0 {
            let mut values = types
                .map(|(m, b)| ClipboardContent::Other(m.into(), b.to_vec()))
                .collect::<Vec<_>>();
            if let Some(s) = clip.text() {
                values.push(ClipboardContent::Text(s.into()))
            }
            x.lock()
                .map_err(|_| anyhow!("X11 clipboard stopped"))?
                .set(values)
                .map_err(|_| anyhow!("X11 write failed"))?;
        } else {
            let sources = types
                .map(|(m, b)| MimeSource {
                    mime_type: if m == TEXT {
                        MimeType::Text
                    } else {
                        MimeType::Specific(m.to_owned())
                    },
                    source: Source::Bytes(b.into()),
                })
                .collect();
            Options::new().copy_multi(sources)?;
        }
        Ok(())
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn never_read_protected_or_owned_data() {
        for hint in [OWNER, "x-kde-passwordManagerHint"] {
            assert!(preferred(&[TEXT.into(), hint.into()]).is_none());
        }
    }
    #[test]
    #[ignore = "needs an isolated X server"]
    fn x11_roundtrip() {
        let (d, _) = Desktop::start().unwrap();
        let mut c = Clip::primary(TEXT, b"copy");
        c.add("text/html", b"<i>copy</i>");
        d.publish(&c).unwrap();
        let reader = ClipboardContext::new().unwrap();
        assert_eq!(reader.get_text().unwrap(), "copy");
        assert_eq!(reader.get_buffer("text/html").unwrap(), b"<i>copy</i>");
    }
}
