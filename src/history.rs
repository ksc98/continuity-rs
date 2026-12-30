//! Bounded session-only history. Stable ids keep a menu click from selecting
//! a different entry if a copy arrives while the menu is open.
use crate::clip::Clip;
use std::collections::VecDeque;
#[derive(Clone)]
pub struct Entry {
    pub id: u64,
    pub clip: Clip,
    pub pinned: bool,
    preview: std::sync::Arc<std::sync::OnceLock<Vec<u8>>>,
}
#[derive(Clone, Default)]
pub struct History {
    pub entries: VecDeque<Entry>,
    next: u64,
}
impl History {
    const COUNT: usize = 50;
    const BYTES: usize = 64 << 20;
    pub fn remember(&mut self, clip: Clip) {
        let size = clip.size();
        if size == 0 || size > Self::BYTES {
            return;
        }
        let entry = if let Some(i) = self.entries.iter().position(|e| e.clip == clip) {
            self.entries.remove(i).expect("position belongs to history")
        } else {
            self.next += 1;
            Entry {
                id: self.next,
                clip,
                pinned: false,
                preview: Default::default(),
            }
        };
        self.entries.push_front(entry);
        let mut total: usize = self.entries.iter().map(|e| e.clip.size()).sum();
        while total > Self::BYTES || self.entries.len() > Self::COUNT {
            let Some(i) = self.entries.iter().rposition(|e| !e.pinned) else {
                break;
            };
            if let Some(e) = self.entries.remove(i) {
                total -= e.clip.size()
            }
        }
    }
    pub fn find(&self, id: u64) -> Option<&Entry> {
        self.entries.iter().find(|e| e.id == id)
    }
    pub fn list(&self) -> impl Iterator<Item = &Entry> {
        self.entries
            .iter()
            .filter(|e| e.pinned)
            .chain(self.entries.iter().filter(|e| !e.pinned))
    }
}

impl Entry {
    pub fn preview(&self) -> &[u8] {
        self.preview
            .get_or_init(|| self.thumbnail().unwrap_or_default())
    }
    fn thumbnail(&self) -> Option<Vec<u8>> {
        let data = self.clip.get(crate::clip::PNG)?;
        let (w, h) =
            image::ImageReader::with_format(std::io::Cursor::new(data), image::ImageFormat::Png)
                .into_dimensions()
                .ok()?;
        if u64::from(w) * u64::from(h) > 8_000_000 {
            return None;
        }
        let mut out = std::io::Cursor::new(Vec::new());
        image::load_from_memory(data)
            .ok()?
            .thumbnail(48, 48)
            .write_to(&mut out, image::ImageFormat::Png)
            .ok()?;
        Some(out.into_inner())
    }
}
#[test]
fn stable_pin_survives_eviction_and_recopies() {
    let mut h = History::default();
    let clip = |n: u8| Clip::primary("text/plain", &[n]);
    h.remember(clip(1));
    h.entries[0].pinned = true;
    for n in 2..=80 {
        h.remember(clip(n))
    }
    h.remember(clip(1));
    assert_eq!(h.entries.len(), 50);
    assert_eq!(h.list().next().unwrap().id, 1);
    assert!(h.find(2).is_none());
    assert!(h.find(1).unwrap().pinned);
}
