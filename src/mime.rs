//! Turning a raw RFC 5322 message into what the reader shows: formatted
//! HTML (as styled text runs), plain text and attachments.

use std::path::{Path, PathBuf};
use std::sync::Arc;

#[derive(Debug, Clone)]
pub struct Attachment {
    pub name: String,
    pub mime: String,
    pub data: Arc<Vec<u8>>,
    /// Referenced from the HTML body as `cid:…` (not offered as download).
    pub content_id: Option<String>,
    pub embedded: bool,
}

impl Attachment {
    pub fn size_label(&self) -> String {
        human_size(self.data.len())
    }
}

/// One run of formatted text from an HTML body.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Run {
    pub text: String,
    pub link: Option<String>,
    pub strong: bool,
    pub em: bool,
    pub code: bool,
    pub strike: bool,
    /// Background highlight (e.g. `<mark>`, `background-color`) as RGB.
    pub mark: Option<[u8; 3]>,
    /// Foreground text colour (`color:`, `<font color>`) as RGB.
    pub text_color: Option<[u8; 3]>,
    /// `src` of an <img>; `text` holds its alt text.
    pub image: Option<String>,
    /// Width and height the HTML declares for that image (`width=`, CSS).
    pub image_size: Option<(Option<u32>, Option<u32>)>,
}

#[derive(Debug, Clone, Default)]
pub struct Parsed {
    pub html: Option<String>,
    pub rich: Vec<Run>,
    pub attachments: Vec<Attachment>,
    /// Text size the HTML mostly declares, in px (clamped to something
    /// readable). `None` when the mail does not say.
    pub body_px: Option<f32>,
    /// A meeting invitation carried by the mail (text/calendar part).
    pub invite: Option<crate::calendar::Invite>,
}

impl Parsed {
    /// Attachments the user should see: not images embedded in the HTML, and
    /// not the calendar part, which is shown as an invitation card instead.
    pub fn files(&self) -> impl Iterator<Item = (usize, &Attachment)> {
        self.attachments
            .iter()
            .enumerate()
            .filter(|(_, a)| !a.embedded && !a.mime.starts_with("text/calendar"))
    }
}

pub fn parse(raw: &[u8]) -> Parsed {
    let Some(msg) = mail_parser::MessageParser::default().parse(raw) else { return Parsed::default() };
    // body_html() also synthesises HTML from plain text; only use it when
    // the message really has an HTML part.
    let has_html = msg.html_body().any(|p| p.is_content_type("text", "html"));
    let html = if has_html { msg.body_html(0).map(|h| h.into_owned()) } else { None };
    let html_refs = html.as_deref().unwrap_or("");
    let attachments = msg
        .attachments()
        .map(|p| {
            let mime = p
                .content_type()
                .map(|c| format!("{}/{}", c.ctype(), c.subtype().unwrap_or("octet-stream")))
                .unwrap_or_else(|| "application/octet-stream".into())
                .to_lowercase();
            let content_id = p.content_id().map(|c| c.trim_matches(['<', '>']).to_string());
            let embedded = p.is_inline()
                && content_id.as_ref().is_some_and(|cid| html_refs.contains(&format!("cid:{cid}")));
            Attachment {
                name: sanitize_name(p.attachment_name().unwrap_or("attachment")),
                mime,
                data: Arc::new(p.decoded().into_owned()),
                content_id,
                embedded,
            }
        })
        .collect();
    let rich = html.as_deref().map(html_runs).unwrap_or_default();
    let body_px = html.as_deref().and_then(base_font_px);
    // Invitations arrive as a text/calendar part, sometimes inline and
    // sometimes as invite.ics.
    let invite = msg
        .parts()
        .find(|p| {
            p.content_type().is_some_and(|c| {
                c.ctype().eq_ignore_ascii_case("text") && c.subtype().is_some_and(|s| s.eq_ignore_ascii_case("calendar"))
            })
        })
        .and_then(|p| crate::calendar::parse(&String::from_utf8_lossy(&p.decoded())));
    Parsed { html, rich, attachments, body_px, invite }
}

/// HTML → formatted runs. Paragraph structure is kept; layout tables,
/// colours and remote content are dropped (privacy + readable in dark mode).
pub fn html_runs(html: &str) -> Vec<Run> {
    use html2text::render::RichAnnotation as A;
    // Huge width: we only want the structure; iced does the wrapping.
    let html = normalize_tags(html);
    // CSS support: <style> classes and inline styles/backgrounds (<mark>,
    // Word/Outlook/Google-Docs highlights) become BgColour annotations.
    let Ok(lines) = html2text::config::rich().use_doc_css().raw_mode(true).lines_from_read(html.as_bytes(), 10_000) else {
        return Vec::new();
    };
    let sizes = image_sizes(&html);
    let mut runs: Vec<Run> = Vec::new();
    let mut blank = 0;
    for line in lines {
        let mut any = false;
        let mut first = true;
        let mut heading = false;
        for ts in line.tagged_strings() {
            if ts.s.is_empty() {
                continue;
            }
            let mut text = ts.s.clone();
            if first {
                first = false;
                // Leading &nbsp; padding (e.g. left over from removed icons).
                if text.starts_with('\u{a0}') {
                    text = text.trim_start_matches([' ', '\u{a0}']).to_string();
                }
                // html2text marks headings with "# " and list items with "* ".
                let trimmed = text.trim_start_matches('#');
                if trimmed.len() < text.len() && trimmed.starts_with(' ') {
                    heading = true;
                    text = trimmed[1..].to_string();
                } else if let Some(rest) = text.strip_prefix("* ") {
                    text = format!("•  {rest}");
                } else if let Some(i) = text.find("* ").filter(|&i| text[..i].trim().is_empty() && i > 0) {
                    text = format!("{}•  {}", &text[..i], &text[i + 2..]);
                }
            }
            let mut r = Run { text, strong: heading, ..Default::default() };
            for a in &ts.tag {
                match a {
                    A::Link(url) => r.link = Some(url.clone()),
                    A::Image(src) => {
                        r.image = Some(src.clone());
                        r.image_size = sizes.get(src).copied();
                        r.text = r.text.trim().trim_matches(NO_ALT).to_string();
                    }
                    A::Strong => r.strong = true,
                    A::Emphasis => r.em = true,
                    A::Code | A::Preformat(_) => r.code = true,
                    A::Strikeout => r.strike = true,
                    A::BgColour(c) => r.mark = Some([c.r, c.g, c.b]),
                    A::Colour(c) => r.text_color = Some([c.r, c.g, c.b]),
                    _ => {}
                }
            }
            if !r.text.trim().is_empty() || r.image.is_some() {
                any = true;
            }
            // Merge with previous run when formatting is identical.
            match runs.last_mut() {
                Some(prev) if Run { text: String::new(), ..prev.clone() } == Run { text: String::new(), ..r.clone() } => {
                    prev.text.push_str(&r.text)
                }
                _ => runs.push(r),
            }
        }
        if any {
            blank = 0;
        } else {
            blank += 1;
            if blank > 1 {
                continue;
            }
        }
        match runs.last_mut() {
            Some(prev) if *prev == Run { text: prev.text.clone(), ..Default::default() } => prev.text.push('\n'),
            _ => runs.push(Run { text: "\n".into(), ..Default::default() }),
        }
    }
    while runs.last().is_some_and(|r| r.image.is_none() && r.text.trim().is_empty()) {
        runs.pop();
    }
    runs
}

impl Parsed {
    /// Bytes for images that need no network: `cid:` parts and `data:` URIs.
    pub fn local_images(&self) -> Vec<(String, Vec<u8>)> {
        use base64::Engine;
        let mut out = Vec::new();
        for r in &self.rich {
            let Some(src) = &r.image else { continue };
            if let Some(cid) = src.strip_prefix("cid:") {
                if let Some(a) = self.attachments.iter().find(|a| a.content_id.as_deref() == Some(cid)) {
                    out.push((src.clone(), a.data.as_ref().clone()));
                }
            } else if let Some(data) = src.strip_prefix("data:") {
                if let Some((meta, payload)) = data.split_once(',') {
                    if meta.ends_with(";base64") {
                        let clean: String = payload.chars().filter(|c| !c.is_whitespace()).collect();
                        if let Ok(bytes) = base64::engine::general_purpose::STANDARD.decode(clean) {
                            out.push((src.clone(), bytes));
                        }
                    }
                }
            }
        }
        out
    }

    /// Remote image URLs (only fetched when the user asks).
    pub fn remote_images(&self) -> Vec<String> {
        let mut v: Vec<String> = self
            .rich
            .iter()
            .filter_map(|r| r.image.clone())
            .filter(|s| s.starts_with("https://") || s.starts_with("http://"))
            .collect();
        v.sort();
        v.dedup();
        v
    }
}

/// Formatting of a range of text in the reader.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Hl {
    Strong,
    Link,
    Code,
    /// Background highlight from the HTML, as the original RGB.
    Mark([u8; 3]),
    /// Text colour from the HTML, as the original RGB.
    Colour([u8; 3]),
    Muted,
}

/// What the reader shows: selectable text blocks with formatting, and images
/// between them.
#[derive(Debug, Clone, PartialEq)]
pub enum Block {
    Text {
        text: String,
        /// Per line: byte ranges and their formatting.
        lines: Vec<Vec<(std::ops::Range<usize>, Hl)>>,
        /// (line, byte range, url)
        links: Vec<(usize, std::ops::Range<usize>, String)>,
    },
    Image { src: String, link: Option<String>, width: Option<u32>, height: Option<u32> },
}

impl Block {
    /// Link under a cursor position in a text block.
    pub fn link_at(&self, line: usize, column: usize) -> Option<&str> {
        let Block::Text { text, links, .. } = self else { return None };
        // Editor columns count chars; ranges are bytes.
        let l = text.lines().nth(line)?;
        let byte = l.char_indices().nth(column).map(|(i, _)| i).unwrap_or(l.len());
        links.iter().find(|(ln, r, _)| *ln == line && r.start <= byte && byte < r.end.max(r.start + 1)).map(|(_, _, u)| u.as_str())
    }
}

/// Splits runs into blocks. `available(src)` says whether an image can be
/// shown; unavailable images become their alt text (or vanish if they have
/// none — typically tracking pixels).
pub fn blocks(runs: &[Run], available: impl Fn(&str) -> bool) -> Vec<Block> {
    #[derive(Default)]
    struct Cur {
        text: String,
        lines: Vec<Vec<(std::ops::Range<usize>, Hl)>>,
        links: Vec<(usize, std::ops::Range<usize>, String)>,
    }
    impl Cur {
        fn push(&mut self, s: &str, hl: Option<Hl>, link: Option<&str>) {
            if self.lines.is_empty() {
                self.lines.push(Vec::new());
            }
            for (i, part) in s.split('\n').enumerate() {
                if i > 0 {
                    self.text.push('\n');
                    self.lines.push(Vec::new());
                }
                if part.is_empty() {
                    continue;
                }
                let line = self.lines.len() - 1;
                let start = self.text.len() - self.text.rfind('\n').map(|i| i + 1).unwrap_or(0);
                self.text.push_str(part);
                let range = start..start + part.len();
                if let Some(h) = hl {
                    self.lines[line].push((range.clone(), h));
                }
                if let Some(u) = link {
                    self.links.push((line, range, u.to_string()));
                }
            }
        }
        fn flush(&mut self, out: &mut Vec<Block>) {
            let c = std::mem::take(self);
            // Drop leading/trailing blank lines.
            let lead = c.text.chars().take_while(|&ch| ch == '\n').count();
            let mut lines = c.lines;
            let mut links = c.links;
            if lead > 0 {
                lines.drain(..lead.min(lines.len()));
                links.retain(|(l, _, _)| *l >= lead);
                links.iter_mut().for_each(|(l, _, _)| *l -= lead);
            }
            let text = c.text[lead..].trim_end_matches('\n').to_string();
            lines.truncate(text.split('\n').count());
            if !text.trim().is_empty() {
                out.push(Block::Text { text, lines, links });
            }
        }
    }
    let mut out = Vec::new();
    let mut cur = Cur::default();
    for r in runs {
        if let Some(src) = &r.image {
            if available(src) {
                cur.flush(&mut out);
                let (width, height) = r.image_size.unwrap_or((None, None));
                out.push(Block::Image { src: src.clone(), link: r.link.clone(), width, height });
            } else if !r.text.is_empty() {
                cur.push(&format!("[{}]", r.text), Some(Hl::Muted), r.link.as_deref());
            }
            continue;
        }
        let hl = if r.link.is_some() {
            Some(Hl::Link)
        } else if let Some(rgb) = r.mark {
            Some(Hl::Mark(rgb))
        } else if let Some(rgb) = r.text_color {
            Some(Hl::Colour(rgb))
        } else if r.code {
            Some(Hl::Code)
        } else if r.strong {
            Some(Hl::Strong)
        } else {
            None
        };
        cur.push(&r.text, hl, r.link.as_deref());
    }
    cur.flush(&mut out);
    out
}

/// Placeholder alt text for images that have none (word joiner: invisible).
pub const NO_ALT: char = '\u{2060}';

/// html2text only annotates <strong>/<em>; mail uses <b>/<i> everywhere.
/// The text size the mail declares most often, in px. Designers set it per
/// element (body, td, p), so the commonest value is the mail's own size; we
/// only use it to avoid drawing a 12px letter in 14px and vice versa.
fn base_font_px(html: &str) -> Option<f32> {
    let mut counts: std::collections::HashMap<u32, usize> = std::collections::HashMap::new();
    for (i, _) in html.to_ascii_lowercase().match_indices("font-size:") {
        let v = &html[i + 10..];
        let v = v.trim_start();
        let digits: String = v.chars().take_while(|c| c.is_ascii_digit() || *c == '.').collect();
        let rest = v[digits.len()..].trim_start();
        if !rest.starts_with("px") {
            continue;
        }
        if let Ok(px) = digits.parse::<f32>()
            && (8.0..=32.0).contains(&px)
        {
            *counts.entry(px.round() as u32).or_default() += 1;
        }
    }
    counts.into_iter().max_by_key(|&(_, n)| n).map(|(px, _)| px as f32)
}

/// A pixel length declared on a tag: an attribute (`width=`) or CSS
/// (`width:`), never `max-width` or `data-width`. Percentages are ignored.
fn tag_px(tag: &str, key: &str) -> Option<u32> {
    for (i, _) in tag.match_indices(key) {
        if tag[..i].ends_with(['-', '_']) {
            continue;
        }
        let v = tag[i + key.len()..].trim_start_matches(['=', ':', ' ', '"', '\'']);
        let digits: String = v.chars().take_while(char::is_ascii_digit).collect();
        let unit = &v[digits.len()..];
        if !digits.is_empty() && !unit.starts_with('%') {
            return digits.parse().ok();
        }
    }
    None
}

/// An `<img>` declared at most 24px wide or high.
fn tiny_image(tag: &str) -> bool {
    tag_px(tag, "width").is_some_and(|w| w <= 24) || tag_px(tag, "height").is_some_and(|h| h <= 24)
}

/// The size each `<img>` declares, keyed by src. Mails size their logos and
/// banners here; without it every image is drawn at its pixel size, which is
/// twice too big for the 2x assets mail designers ship.
fn image_sizes(html: &str) -> std::collections::HashMap<String, (Option<u32>, Option<u32>)> {
    let mut out = std::collections::HashMap::new();
    let mut rest = html;
    while let Some(i) = rest.find("<img").or_else(|| rest.find("<IMG")) {
        rest = &rest[i..];
        let end = rest.find('>').unwrap_or(rest.len());
        let tag = rest[..end].to_ascii_lowercase();
        let src = tag
            .match_indices("src=")
            .next()
            .map(|(i, _)| tag[i + 4..].trim_start_matches(['"', '\'']).split(['"', '\'', ' ', '>']).next().unwrap_or("").to_string())
            .filter(|s| !s.is_empty());
        if let Some(src) = src {
            out.insert(src, (tag_px(&tag, "width"), tag_px(&tag, "height")));
        }
        rest = &rest[(end + 1).min(rest.len())..];
    }
    out
}

fn normalize_tags(html: &str) -> String {
    // Outlook marks words with `mso-highlight:yellow` and no background-color.
    // html2text's CSS pass only understands real background colours.
    let html = html.replace(
        "mso-highlight:yellow",
        "mso-highlight:yellow;background-color:#ffff00",
    );
    let mut out = String::with_capacity(html.len() + 64);
    let mut rest = html.as_str();
    while let Some(i) = rest.find('<') {
        out.push_str(&rest[..i]);
        rest = &rest[i..];
        let (close, name_start) = if rest.as_bytes().get(1) == Some(&b'/') { (true, 2) } else { (false, 1) };
        let tag = rest.as_bytes().get(name_start).map(|c| c.to_ascii_lowercase());
        let after = rest.as_bytes().get(name_start + 1).copied();
        let ends = matches!(after, Some(b'>' | b' ' | b'\t' | b'\n' | b'\r' | b'/'));
        let repl = match tag {
            Some(b'b') if ends => Some("strong"),
            Some(b'i') if ends => Some("em"),
            _ => None,
        };
        // <img> without alt text produces no text at all in html2text, so the
        // image would vanish. Give it an invisible placeholder alt.
        if !close && rest.len() > 4 && rest[1..4].eq_ignore_ascii_case("img") {
            let end = rest.find('>').unwrap_or(rest.len());
            let tag_l = rest[..end].to_ascii_lowercase();
            // Tiny decorations (phone/mail icons in signatures, spacers,
            // tracking pixels) would each take a line of their own.
            if tiny_image(&tag_l) {
                rest = &rest[(end + 1).min(rest.len())..];
                continue;
            }
            let has_alt = tag_l
                .match_indices("alt=")
                .any(|(i, _)| !matches!(tag_l.as_bytes().get(i + 4..i + 6), Some(b"\"\"") | Some(b"''")));
            if !has_alt {
                out.push_str("<img alt=\"");
                out.push(NO_ALT);
                out.push('"');
                rest = &rest[4..];
                continue;
            }
        }
        // A bare <mark> has its yellow only as a browser CSS default, which
        // html2text does not know — make it a concrete background colour.
        if !close && name_eq(&rest, "mark") {
            let end = rest.find('>').unwrap_or(rest.len());
            if !rest[..end].to_ascii_lowercase().contains("style=") {
                out.push_str("<mark style=\"background-color:#ffff00\"");
                rest = &rest[5..];
                continue;
            }
        }
        match repl {
            Some(r) => {
                out.push_str(if close { "</" } else { "<" });
                out.push_str(r);
                rest = &rest[name_start + 1..];
            }
            None => {
                out.push('<');
                rest = &rest[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

/// The tag at `rest` (always an opening `<`) has exactly this name.
fn name_eq(rest: &str, name: &str) -> bool {
    let Some(body) = rest.get(1..) else { return false };
    let end = body
        .find(|c: char| c.is_ascii_whitespace() || matches!(c, '>' | '/'))
        .unwrap_or(body.len());
    body[..end].eq_ignore_ascii_case(name)
}

/// Writes the HTML body to a file for viewing in the browser. Embedded
/// images are inlined; scripts are always blocked and remote content
/// (tracking pixels) only loads when `remote` is set.
pub fn html_file(dir: &Path, id: i64, parsed: &Parsed, remote: bool) -> std::io::Result<PathBuf> {
    use base64::Engine;
    let mut html = parsed.html.clone().unwrap_or_default();
    for a in parsed.attachments.iter() {
        if let Some(cid) = &a.content_id {
            let uri = format!(
                "data:{};base64,{}",
                a.mime,
                base64::engine::general_purpose::STANDARD.encode(a.data.as_slice())
            );
            html = html.replace(&format!("cid:{cid}"), &uri);
        }
    }
    let img = if remote { "data: https: http:" } else { "data:" };
    let csp = format!(
        "<meta http-equiv=\"Content-Security-Policy\" content=\"default-src 'none'; img-src {img}; \
         style-src 'unsafe-inline'{}; font-src data:\">\n<meta charset=\"utf-8\">\n",
        if remote { " https:" } else { "" }
    );
    // CSP must come before anything else in the document.
    let doc = format!("<!doctype html>\n{csp}{html}");
    std::fs::create_dir_all(dir)?;
    let path = dir.join(format!("message-{id}{}.html", if remote { "-remote" } else { "" }));
    std::fs::write(&path, doc)?;
    Ok(path)
}

pub fn sanitize_name(name: &str) -> String {
    let n: String = name
        .chars()
        .map(|c| if matches!(c, '/' | '\\' | ':' | '\0' | '<' | '>' | '"' | '|' | '?' | '*') { '_' } else { c })
        .collect();
    let n = n.trim().trim_start_matches('.').to_string();
    if n.is_empty() { "attachment".into() } else { n }
}

pub fn human_size(n: usize) -> String {
    match n {
        n if n < 1024 => format!("{n} B"),
        n if n < 1024 * 1024 => format!("{:.0} KB", n as f64 / 1024.0),
        n => format!("{:.1} MB", n as f64 / (1024.0 * 1024.0)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MAIL: &[u8] = b"From: a@x\r\nTo: b@x\r\nSubject: s\r\nMIME-Version: 1.0\r\n\
Content-Type: multipart/mixed; boundary=\"B\"\r\n\r\n\
--B\r\nContent-Type: multipart/related; boundary=\"R\"\r\n\r\n\
--R\r\nContent-Type: text/html\r\n\r\n<p>Hello <b>bold</b> <a href=\"https://ex.com\">link</a></p><img src=\"cid:logo\">\r\n\
--R\r\nContent-Type: image/png\r\nContent-ID: <logo>\r\nContent-Disposition: inline\r\nContent-Transfer-Encoding: base64\r\n\r\naGVsbG8=\r\n\
--R--\r\n\
--B\r\nContent-Type: application/pdf; name=\"../../etc/passwd.pdf\"\r\nContent-Disposition: attachment; filename=\"../../etc/passwd.pdf\"\r\nContent-Transfer-Encoding: base64\r\n\r\nJVBERg==\r\n\
--B--\r\n";

    #[test]
    fn parses_html_and_attachments() {
        let p = parse(MAIL);
        assert!(p.html.as_deref().unwrap().contains("<b>bold</b>"));
        let files: Vec<_> = p.files().collect();
        assert_eq!(files.len(), 1, "{:?}", p.attachments);
        assert_eq!(files[0].1.name, "_.._etc_passwd.pdf");
        assert_eq!(files[0].1.data.as_slice(), b"%PDF");
        assert!(p.attachments.iter().any(|a| a.embedded && a.content_id.as_deref() == Some("logo")));
        assert_eq!(p.local_images(), vec![("cid:logo".to_string(), b"hello".to_vec())]);
        assert!(p.remote_images().is_empty());
        assert!(p.rich.iter().any(|r| r.strong && r.text.contains("bold")));
        assert!(p.rich.iter().any(|r| r.link.as_deref() == Some("https://ex.com")));
        assert!(parse(b"From: a@x\r\nSubject: s\r\n\r\nplain only").html.is_none());
        let runs = html_runs("<h2>Title</h2><ul><li>one</li></ul><img src=x alt=logo>");
        let all: String = runs.iter().map(|r| r.text.as_str()).collect();
        assert!(all.starts_with("Title\n"), "{all:?}");
        assert!(runs[0].strong);
        assert!(all.contains("•  one"), "{all:?}");
        assert!(runs.iter().any(|r| r.image.as_deref() == Some("x") && r.text == "logo"), "{runs:?}");
    }

    #[test]
    fn builds_selectable_blocks() {
        let runs = html_runs("<p>Hi <b>Bob</b></p><p>see <a href=\"https://x.y\">site</a></p><img src=\"cid:a\"><p>end</p><img src=\"https://t/p\">");
        let b = blocks(&runs, |s| s == "cid:a");
        assert_eq!(b.len(), 3, "{b:#?}");
        let Block::Text { text, lines, links } = &b[0] else { panic!() };
        assert_eq!(text, "Hi Bob\n\nsee site");
        assert_eq!(lines[0], vec![(3..6, Hl::Strong)]);
        assert_eq!(links, &vec![(2, 4..8, "https://x.y".to_string())]);
        assert_eq!(b[0].link_at(2, 5), Some("https://x.y"));
        assert_eq!(b[0].link_at(2, 1), None);
        assert_eq!(b[1], Block::Image { src: "cid:a".into(), link: None, width: None, height: None });
        // Remote image without alt is hidden while blocked.
        let Block::Text { text, .. } = &b[2] else { panic!() };
        assert_eq!(text, "end");
    }

    #[test]
    fn images_without_alt_survive() {
        let runs = html_runs("<p>a</p><img src=\"cid:x\"><p>b</p><img src=\"https://t/p.gif\" alt=\"\">");
        let imgs: Vec<_> = runs.iter().filter_map(|r| r.image.clone()).collect();
        assert_eq!(imgs, vec!["cid:x", "https://t/p.gif"], "{runs:?}");
        assert!(runs.iter().filter(|r| r.image.is_some()).all(|r| r.text.is_empty()));
    }

    #[test]
    fn the_body_size_is_the_one_the_mail_uses_most() {
        // A typical marketing mail: body 13px, a 11px footer, one 24px heading.
        let html = "<body style=\"font-size: 13px\"><p style=\"font-size:13px\">a</p><div style=\"font-size: 11px\">footer</div><h1 style=\"font-size:24px\">t</h1><span style=\"font-size:13px\">b</span></body>";
        assert_eq!(base_font_px(html), Some(13.0));
        assert_eq!(base_font_px("<p>no sizes</p>"), None);
        assert_eq!(base_font_px("<p style=\"font-size:120%\">relative</p>"), None, "percentages are ignored");
        assert_eq!(base_font_px("<p style=\"font-size:2px\">nonsense</p>"), None, "unreadable sizes are ignored");
    }

    #[test]
    fn images_keep_the_size_the_mail_declares() {
        let html = "<p>a</p><img src=\"https://x/logo.png\" width=\"200\" height=\"60\" alt=\"logo\"><img src=\"https://x/banner.png\" style=\"width: 400px; height: 90px\" alt=\"banner\"><img src=\"https://x/full.png\" style=\"width: 100%\" alt=\"full\">";
        let runs = html_runs(html);
        let sizes: Vec<Option<(Option<u32>, Option<u32>)>> =
            runs.iter().filter(|r| r.image.is_some()).map(|r| r.image_size).collect();
        assert_eq!(sizes.len(), 3, "all three images survive: {runs:?}");
        assert_eq!(sizes[0], Some((Some(200), Some(60))), "attributes");
        assert_eq!(sizes[1], Some((Some(400), Some(90))), "inline CSS");
        assert_eq!(sizes[2], Some((None, None)), "percentages are ignored");

        let blocks = blocks(&runs, |_| true);
        let image = blocks.iter().find_map(|b| match b {
            Block::Image { width, height, .. } => Some((*width, *height)),
            _ => None,
        });
        assert_eq!(image, Some((Some(200), Some(60))), "the first image keeps its size");
    }

    #[test]
    fn normalizes_b_and_i() {
        assert_eq!(normalize_tags("<B>x</b> <i class=a>y</I> <br><img src=x>"), "<strong>x</strong> <em class=a>y</em> <br><img alt=\"\u{2060}\" src=x>");
    }

    #[test]
    fn parses_marked_html() {
        // <mark> carries its yellow only as browser CSS default; Outlook uses
        // mso-highlight. Both must end up as a concrete background colour.
        let runs = html_runs(
            "<style>.hi { background-color: #ff00ff; }</style>\
             <p>a <mark>b</mark> <span style=\"background-color:yellow\">c</span>\u{a0}\
             <span style=\"background-color:#00ff00\">d</span> <span class=\"hi\">e</span>\
             <span style=\"mso-highlight:yellow\">f</span></p>",
        );
        let marked = |needle: &str| {
            runs.iter()
                .find(|r| r.text.contains(needle))
                .and_then(|r| r.mark)
        };
        let yellow = Some([0xff, 0xff, 0x00]);
        assert_eq!(marked("b"), yellow, "{runs:?}");
        assert_eq!(marked("c"), yellow, "{runs:?}");
        assert_eq!(marked("d"), Some([0x00, 0xff, 0x00]), "{runs:?}");
        assert_eq!(marked("e"), Some([0xff, 0x00, 0xff]), "{runs:?}");
        assert_eq!(marked("f"), yellow, "{runs:?}");
        assert_eq!(runs.iter().filter(|r| r.mark.is_some()).count(), 5, "{runs:?}");
    }

    #[test]
    fn marks_block_ranges() {
        let runs = html_runs("<p>Hi <mark>Bob</mark> and <a href=\"https://x.y\">site</a></p>");
        let b = blocks(&runs, |_| true);
        let Block::Text { text, lines, .. } = &b[0] else { panic!("{b:?}") };
        let bob = text.find("Bob").unwrap()..text.find("Bob").unwrap() + 3;
        assert!(
            lines.iter().flatten().any(|(r, h)| *r == bob && *h == Hl::Mark([0xff, 0xff, 0x00])),
            "{lines:?}"
        );
    }

    #[test]
    fn html_file_inlines_cid_and_blocks_remote() {
        let dir = std::env::temp_dir().join("mailix-test-html");
        let path = html_file(&dir, 1, &parse(MAIL), false).unwrap();
        let s = std::fs::read_to_string(path).unwrap();
        assert!(s.contains("data:image/png;base64,aGVsbG8="));
        assert!(s.starts_with("<!doctype html>\n<meta http-equiv=\"Content-Security-Policy\""));
        assert!(s.contains("img-src data:;"));
    }

    #[test]
    fn drops_tiny_images_and_linearizes_tables() {
        let html = "<table><tr><td><b>Hubert</b><br>Developer</td><td><img width=\"110\" src=\"cid:logo\"></td></tr>\
                    <tr><td><img width=\"13\" height=\"13\" style=\"width: 13px\" src=\"cid:phone\">&nbsp; +48 661</td></tr></table>";
        let runs = html_runs(html);
        let text: String = runs.iter().map(|r| r.text.as_str()).collect();
        assert!(!text.contains('|'), "{text:?}");
        assert!(text.contains("Hubert"));
        assert!(text.contains("\n+48 661") || text.starts_with("+48 661"), "{text:?}");
        let imgs: Vec<_> = runs.iter().filter_map(|r| r.image.as_deref()).collect();
        assert_eq!(imgs, ["cid:logo"]);
        assert!(tiny_image("<img style=\"width:14px;height:14px\" src=x"));
        assert!(!tiny_image("<img style=\"max-width:20px\" width=\"200\" src=x"));
        assert!(!tiny_image("<img width=\"100%\" src=x"));
    }

    /// `MAILIX_HTML=/path/message.html cargo test render_file -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn render_file() {
        let html = std::fs::read_to_string(std::env::var("MAILIX_HTML").unwrap()).unwrap();
        for b in blocks(&html_runs(&html), |_| true) {
            match b {
                Block::Text { text, .. } => println!("{text}"),
                Block::Image { src, .. } => println!("[IMAGE {}]", &src[..src.len().min(30)]),
            }
        }
    }
}
