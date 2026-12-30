//! One logical copy, with all representations committed together.
use image::{DynamicImage, ImageFormat, ImageReader};
use plist::Value;
use std::{io::Cursor, sync::Arc};

pub const TEXT: &str = "text/plain";
pub const PNG: &str = "image/png";
pub const LIMIT: usize = 128 << 20;
pub const MAX_IMAGE: usize = 32 << 20;
const PIXELS: u64 = 40_000_000;
pub const OWNER: &str = "application/x-continuity-owner";
pub fn protected(m: &str) -> bool {
    matches!(
        m,
        "x-kde-passwordManagerHint"
            | "org.nspasteboard.ConcealedType"
            | "org.nspasteboard.TransientType"
            | "com.apple.is-remote-clipboard"
    )
}

#[derive(Clone, Default, PartialEq)]
pub struct Clip(Vec<(String, Arc<[u8]>)>);
impl Clip {
    pub fn iter(&self) -> impl Iterator<Item = (&str, &[u8])> {
        self.0
            .iter()
            .map(|(name, bytes)| (name.as_str(), bytes.as_ref()))
    }
    pub fn get(&self, mime: &str) -> Option<&[u8]> {
        self.iter().find(|(m, _)| *m == mime).map(|(_, b)| b)
    }
    pub fn text(&self) -> Option<&str> {
        std::str::from_utf8(self.get(TEXT)?).ok()
    }
    pub fn size(&self) -> usize {
        self.iter().map(|(_, b)| b.len()).sum()
    }
    pub fn add(&mut self, mime: &str, bytes: &[u8]) {
        if !bytes.is_empty()
            && bytes.len() <= LIMIT - self.size()
            && self.0.len() < 120
            && self.get(mime).is_none()
        {
            self.0.push((mime.into(), Arc::from(bytes)))
        }
    }
    pub fn primary(mime: &str, data: &[u8]) -> Self {
        let mut out = Self::default();
        out.add(mime, data);
        out
    }
    pub fn label(&self) -> String {
        if let Some(text) = self.text() {
            return text.chars().filter(|c| !c.is_control()).take(60).collect();
        }
        format!(
            "{} · {} KiB",
            self.iter().next().map_or("Data", |v| v.0),
            self.size().div_ceil(1024)
        )
    }
}

fn archived_text(v: &Value) -> Option<String> {
    let objects = v.as_dictionary()?.get("$objects")?.as_array()?;
    let deref = |v: &Value| objects.get(v.as_uid()?.get() as usize);
    let root = deref(
        v.as_dictionary()?
            .get("$top")?
            .as_dictionary()?
            .get("root")?,
    )?;
    let text = root.as_dictionary()?.get("NSString")?;
    Some(deref(text).unwrap_or(text).as_string()?.to_owned())
}
fn html(raw: &[u8]) -> Option<String> {
    let doc = scraper::Html::parse_fragment(std::str::from_utf8(raw).ok()?);
    let mut text = String::new();
    for node in doc.tree.nodes() {
        if node.ancestors().any(|n| {
            n.value()
                .as_element()
                .is_some_and(|e| matches!(e.name(), "style" | "script" | "head"))
        }) {
            continue;
        }
        if let Some(t) = node.value().as_text() {
            text.push_str(t)
        } else if node
            .value()
            .as_element()
            .is_some_and(|e| matches!(e.name(), "br" | "p" | "div" | "li"))
            && !text.is_empty()
        {
            text.push('\n')
        }
    }
    Some(text)
}
fn readable(raw: &[u8], mime: &str) -> Option<String> {
    if raw.starts_with(b"bplist00") {
        return archived_text(&Value::from_reader(Cursor::new(raw)).ok()?);
    }
    if raw.starts_with(b"{\\rtf") {
        return Some(rclip_rtf::Document::parse(raw).ok()?.text);
    }
    if mime == "text/html" {
        return html(raw);
    }
    if raw.starts_with(&[255, 254]) || raw.starts_with(&[254, 255]) {
        let decode = if raw[0] == 255 {
            u16::from_le_bytes
        } else {
            u16::from_be_bytes
        };
        let words = raw[2..]
            .as_chunks::<2>()
            .0
            .iter()
            .copied()
            .map(decode)
            .collect::<Vec<_>>();
        return String::from_utf16(&words).ok();
    }
    let text = std::str::from_utf8(raw).ok()?;
    (!text.chars().any(|c| c.is_control() && !c.is_whitespace()))
        .then(|| text.trim_start_matches('\u{feff}').to_owned())
}
fn heif(raw: &[u8]) -> Option<DynamicImage> {
    use libheif_rs::{ColorSpace, HeifContext, LibHeif, RgbChroma};
    let ctx = HeifContext::read_from_bytes(raw).ok()?;
    let h = ctx.primary_image_handle().ok()?;
    if u64::from(h.width()) * u64::from(h.height()) > PIXELS {
        return None;
    }
    let image = LibHeif::new()
        .decode(&h, ColorSpace::Rgb(RgbChroma::Rgba), None)
        .ok()?;
    let plane = image.planes().interleaved?;
    let mut data = Vec::new();
    for row in plane.data.chunks_exact(plane.stride) {
        data.extend_from_slice(row.get(..plane.width as usize * 4)?)
    }
    Some(DynamicImage::ImageRgba8(image::RgbaImage::from_raw(
        plane.width,
        plane.height,
        data,
    )?))
}
pub fn png(raw: &[u8]) -> Option<Vec<u8>> {
    if raw.starts_with(b"\x89PNG\r\n\x1a\n") {
        return Some(raw.to_vec());
    }
    let image = if raw.get(4..8) == Some(b"ftyp") {
        heif(raw)?
    } else {
        let reader = ImageReader::new(Cursor::new(raw))
            .with_guessed_format()
            .ok()?;
        let mut decoder = reader.into_decoder().ok()?;
        use image::ImageDecoder;
        let (w, h) = decoder.dimensions();
        if u64::from(w) * u64::from(h) > PIXELS {
            return None;
        }
        let orientation = decoder.orientation().ok();
        let mut image = DynamicImage::from_decoder(decoder).ok()?;
        if let Some(o) = orientation {
            image.apply_orientation(o)
        }
        image
    };
    let mut buf = Cursor::new(Vec::new());
    image.write_to(&mut buf, ImageFormat::Png).ok()?;
    (buf.position() <= MAX_IMAGE as u64).then(|| buf.into_inner())
}

pub struct Selection {
    pub clip: Clip,
    pub unresolved: bool,
}
pub fn decode(board: &Value) -> Option<Selection> {
    let items = board.as_dictionary()?.get("items")?.as_array()?;
    let mut originals = Clip::default();
    let mut lines = Vec::new();
    let mut image = None;
    let mut unresolved = false;
    for (index, item) in items.iter().enumerate() {
        let item = item.as_dictionary()?;
        let data = item.get("data")?.as_dictionary()?;
        let mut text = None;
        let mut picture = false;
        let mut missing = false;
        for uti in item
            .get("types")?
            .as_array()?
            .iter()
            .filter_map(Value::as_string)
        {
            if protected(uti) {
                return None;
            }
            let Some(raw) = data
                .get(uti)
                .and_then(Value::as_dictionary)
                .and_then(|d| d.get("data"))
                .and_then(Value::as_data)
                .filter(|b| !b.is_empty() && b.len() <= LIMIT)
            else {
                missing = true;
                continue;
            };
            let mime = match uti {
                "public.html" => "text/html",
                "public.rtf" => "text/rtf",
                _ => infer::get(raw).map_or("application/octet-stream", |k| k.mime_type()),
            };
            if !picture && image.is_none() {
                image = png(raw);
                if let Some(bytes) = &image {
                    picture = true;
                    if bytes == raw {
                        continue;
                    }
                }
            }
            if matches!(
                uti,
                "public.utf8-plain-text" | "public.plain-text" | "public.text"
            ) || text.is_none()
            {
                text = readable(raw, mime).or(text);
            }
            if text.as_deref().is_some_and(|t| t.as_bytes() == raw)
                && mime == "application/octet-stream"
            {
                continue;
            }
            let tag = uti
                .chars()
                .take(140)
                .map(|c| {
                    if c.is_ascii_alphanumeric() || ".-_+".contains(c) {
                        c.to_ascii_lowercase()
                    } else {
                        '-'
                    }
                })
                .collect::<String>();
            if originals.get(mime).is_some() || mime == PNG || raw.starts_with(b"bplist00") {
                originals.add(&format!("application/x-apple-{index}-{tag}"), raw)
            } else {
                originals.add(mime, raw)
            }
        }
        if missing && !picture && text.is_none() {
            unresolved = true
        }
        if let Some(s) =
            text.filter(|s| !picture || !s.trim_matches(['\u{fffc}', ' ', '\n', '\t']).is_empty())
        {
            lines.push(s)
        }
    }
    let mut clip = Clip::default();
    clip.add(TEXT, lines.join("\n").as_bytes());
    if let Some(bytes) = image {
        clip.add(PNG, &bytes)
    }
    for (name, bytes) in originals.iter() {
        clip.add(name, bytes)
    }
    Some(Selection { clip, unresolved })
}

#[cfg(test)]
mod tests {
    use super::*;
    use plist::{Dictionary, Uid};
    fn dict<const N: usize>(items: [(&str, Value); N]) -> Value {
        Value::Dictionary(
            items
                .into_iter()
                .map(|(k, v)| (k.to_owned(), v))
                .collect::<Dictionary>(),
        )
    }
    fn board(types: &[(&str, &[u8])]) -> Value {
        let mut data = Dictionary::new();
        for &(name, b) in types {
            data.insert(name.into(), dict([("data", Value::Data(b.to_vec()))]));
        }
        let item = dict([
            (
                "types",
                Value::Array(types.iter().map(|(k, _)| Value::from(*k)).collect()),
            ),
            ("data", Value::Dictionary(data)),
        ]);
        dict([("items", Value::Array(vec![item]))])
    }
    #[test]
    fn private_image_keeps_exact_bytes() {
        let mut out = Cursor::new(Vec::new());
        DynamicImage::new_rgb8(3, 3)
            .write_to(&mut out, ImageFormat::Png)
            .unwrap();
        for name in ["com.apple.uikit.image", "example.custom"] {
            let s = decode(&board(&[(name, out.get_ref()), ("public.png", &[])])).unwrap();
            assert_eq!(s.clip.get(PNG), Some(out.get_ref().as_slice()));
            assert!(!s.unresolved);
        }
    }
    #[test]
    fn archives_and_html_keep_originals() {
        let uid = |n| Value::Uid(Uid::new(n));
        let keyed = dict([
            (
                "$objects",
                Value::Array(vec![
                    "$null".into(),
                    dict([("NSString", uid(2))]),
                    "λ".into(),
                ]),
            ),
            ("$top", dict([("root", uid(1))])),
        ]);
        let mut bytes = Vec::new();
        keyed.to_writer_binary(&mut bytes).unwrap();
        let s = decode(&board(&[("private", &bytes)])).unwrap();
        assert_eq!(s.clip.text(), Some("λ"));
        assert!(s.clip.iter().any(|(_, data)| data == bytes));
        let s = decode(&board(&[(
            "public.html",
            b"<b>copy</b><script>ignore</script>",
        )]))
        .unwrap();
        assert_eq!(s.clip.text(), Some("copy"));
        assert!(s.clip.get("text/html").is_some());
    }
    #[test]
    fn resolve_only_when_needed() {
        assert!(
            decode(&board(&[("private", &[0, 255]), ("public.text", &[])]))
                .unwrap()
                .unresolved
        );
        assert!(
            !decode(&board(&[("unknown", b"ok"), ("public.text", &[])]))
                .unwrap()
                .unresolved
        );
        assert!(
            decode(&board(&[
                ("public.text", b"s"),
                ("org.nspasteboard.ConcealedType", &[])
            ]))
            .is_none()
        );
    }
    #[test]
    fn malformed_archive_and_unicode() {
        assert!(readable(b"bplist00bad", "").is_none());
        assert_eq!(readable(&[255, 254, 65, 0], "").as_deref(), Some("A"));
        assert_eq!(readable(br"{\rtf1 hello}", "").as_deref(), Some("hello"));
    }
}
