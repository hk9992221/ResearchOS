//! Marked HTML shares the existing Markdown storage. These byte ranges are for
//! text extraction and edits only. They are never a rendering trust boundary.
use quick_xml::events::BytesStart;
use regex::Regex;
use std::{borrow::Cow, sync::LazyLock};

pub(crate) const PREFIX: &str = "<!-- researchos:html:v1 -->\n";

pub(crate) fn source(body: &str) -> Option<&str> {
    let (line, html) = body
        .strip_prefix("<!-- researchos:html:v")?
        .split_once('\n')?;
    let version = line
        .strip_suffix('\r')
        .unwrap_or(line)
        .strip_suffix(" -->")?;
    (!version.is_empty() && version.bytes().all(|c| c.is_ascii_digit())).then_some(html)
}

pub(crate) fn unsupported(body: &str) -> bool {
    source(body).is_some()
        && !body.starts_with(PREFIX)
        && !body.starts_with("<!-- researchos:html:v1 -->\r\n")
}

static ENTITY: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"&(?:#[xX][0-9a-fA-F]+|#[0-9]+|[a-zA-Z][a-zA-Z0-9]*);").unwrap());
static DATA: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"(?i)(?:data:[^\s,()'"]*|base64),[^\s<>()'"]*"#).unwrap());

pub(crate) fn redact(s: &str) -> Cow<'_, str> {
    DATA.replace_all(s, "[embedded data]")
}

fn entity(s: &str) -> Cow<'_, str> {
    Cow::Borrowed(match s {
        "&nbsp;" => "\u{a0}",
        "&mdash;" => "—",
        "&ndash;" => "–",
        "&copy;" => "©",
        "&reg;" => "®",
        "&times;" => "×",
        "&hellip;" => "…",
        "&plusmn;" => "±",
        "&le;" => "≤",
        "&ge;" => "≥",
        _ => return quick_xml::escape::unescape(s).unwrap_or(Cow::Borrowed(s)),
    })
}

fn decode(raw: &str) -> Cow<'_, str> {
    ENTITY.replace_all(raw, |hit: &regex::Captures| {
        let s = &hit[0];
        entity(s).into_owned()
    })
}

pub(crate) struct Block<'a> {
    pub start: usize,
    pub raw: &'a str,
    pub heading: Option<u8>,
    pub row: Option<usize>,
}

impl Block<'_> {
    pub fn decoded(&self) -> Cow<'_, str> {
        decode(self.raw)
    }

    // Translate decoded byte positions without normalising any untouched entity.
    pub fn offset(&self, decoded: usize) -> Option<usize> {
        let mut pos = decoded;
        for hit in ENTITY.find_iter(self.raw) {
            if hit.start() >= pos {
                break;
            }
            let text = entity(hit.as_str());
            if text != hit.as_str() {
                if pos < hit.start() + text.len() {
                    return None;
                }
                pos = pos - text.len() + hit.len();
            }
        }
        self.raw.is_char_boundary(pos).then_some(self.start + pos)
    }
}

#[derive(Default)]
pub(crate) struct Page<'a> {
    pub blocks: Vec<Block<'a>>,
    pub styles: Vec<&'a str>,
    links: Vec<String>,
    head_start: Option<usize>,
    head_end: Option<usize>,
    root_start: usize,
}

fn tag_end(s: &str, start: usize) -> Option<usize> {
    let mut quote = 0;
    for (i, &c) in s.as_bytes()[start..].iter().enumerate() {
        match c {
            b'\'' | b'"' if quote == 0 => quote = c,
            b'>' if quote == 0 => return Some(start + i + 1),
            _ if c == quote => quote = 0,
            _ => {}
        }
    }
    None
}

fn link(tag: &str, name_len: usize) -> Option<String> {
    let element = BytesStart::from_content(tag, name_len);
    for attr in element.html_attributes().with_checks(false).flatten() {
        if attr.key.as_ref().eq_ignore_ascii_case("href") {
            let href = decode(&attr.value);
            let href = href.trim();
            if href.starts_with("ros://") || href.split('#').next()?.ends_with(".md") {
                return Some(format!("[]({href})"));
            }
            break;
        }
    }
    None
}

impl<'a> Page<'a> {
    // Skip raw-text elements as units, including markup embedded in scripts.
    // A truncated tag or unterminated raw region never becomes editable text.
    pub fn parse(s: &'a str) -> Option<Self> {
        static TAG: LazyLock<Regex> =
            LazyLock::new(|| Regex::new(r"^<(/?)([a-zA-Z][^\s/>]*)[\s/>]").unwrap());
        static END: LazyLock<Regex> =
            LazyLock::new(|| Regex::new(r"</([a-zA-Z0-9]+)\s*>").unwrap());
        let mut page = Self::default();
        let mut at = 0;
        let mut head = false;
        let mut heading = None;
        let mut row = None;
        let mut count = 0;
        while at < s.len() {
            count += 1;
            if count > 120_000 {
                return None;
            }
            let start = at;
            let rest = &s[start..];
            if let Some(comment) = rest.strip_prefix("<!--") {
                at = comment.find("-->").map_or(s.len(), |i| start + 4 + i + 3);
                continue;
            }
            if rest.starts_with("<!") || rest.starts_with("<?") {
                at = tag_end(s, start + 2).unwrap_or(s.len());
                if rest
                    .get(..9)
                    .is_some_and(|d| d.eq_ignore_ascii_case("<!doctype"))
                {
                    page.root_start = at;
                }
                continue;
            }
            let Some(parts) = TAG.captures(rest) else {
                at = rest.as_bytes()[1..]
                    .iter()
                    .position(|&b| b == b'<')
                    .map_or(s.len(), |i| start + 1 + i);
                let raw = &s[start..at];
                if !head && !raw.trim().is_empty() && !decode(raw).trim().is_empty() {
                    page.blocks.push(Block {
                        start,
                        raw,
                        heading,
                        row,
                    });
                }
                continue;
            };
            let name = parts[2].to_ascii_lowercase();
            let closing = !parts[1].is_empty();
            at = tag_end(s, start + parts.get(2)?.end())?;
            match name.as_str() {
                "html" if !closing => page.root_start = at,
                "head" => {
                    head = !closing;
                    if closing {
                        page.head_end.get_or_insert(start);
                    } else {
                        page.head_start.get_or_insert(at);
                    }
                }
                "body" => head = false,
                "tr" => row = (!closing).then_some(start),
                "table" => row = None,
                "style" | "script" | "title" | "iframe" | "object" | "svg" | "math"
                | "noscript" | "textarea" | "template" | "xmp" | "canvas" | "noembed"
                | "noframes" | "plaintext"
                    if !closing =>
                {
                    if name == "plaintext" {
                        break;
                    }
                    let end = END
                        .captures_iter(&s[at..])
                        .find(|cap| cap[1].eq_ignore_ascii_case(&name));
                    let Some(close) = end.and_then(|cap| cap.get(0)) else {
                        break;
                    };
                    if name == "style" {
                        page.styles.push(&s[at..at + close.start()]);
                    }
                    at += close.end();
                }
                "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => {
                    heading = (!closing).then(|| name.as_bytes()[1] - b'0');
                }
                "a" | "area" if !head && !closing => {
                    if let Some(href) = link(&s[start + 1..at - 1], name.len()) {
                        page.links.push(href);
                    }
                }
                _ => {}
            }
        }
        Some(page)
    }

    pub fn with_css(&self, s: &str, css: &str) -> String {
        let style = format!("<style>{css}</style>\n");
        let (at, insert) = match self.head_end.or(self.head_start) {
            Some(pos) => (pos, style),
            None => (self.root_start, format!("<head>{style}</head>")),
        };
        format!("{}{}{}", &s[..at], insert, &s[at..])
    }

    fn text(&self, links: bool) -> String {
        let mut text = String::new();
        for block in &self.blocks {
            if !text.is_empty() {
                text.push('\n');
            }
            text.push_str(&redact(block.decoded().trim()));
        }
        if links {
            for href in &self.links {
                text.push('\n');
                text.push_str(href);
            }
        }
        text
    }
}

fn extract(body: &str, links: bool) -> Cow<'_, str> {
    match source(body) {
        None => Cow::Borrowed(body),
        Some(_) if unsupported(body) => Cow::Borrowed(""),
        Some(s) => Cow::Owned(Page::parse(s).map(|p| p.text(links)).unwrap_or_default()),
    }
}

pub(crate) fn text(body: &str) -> Cow<'_, str> {
    extract(body, false)
}

pub(crate) fn references(body: &str) -> Cow<'_, str> {
    extract(body, true)
}

/// The visible text budget is applied by the caller, after ignoring
/// large style blocks and image attributes. Keep the old Markdown read cap.
pub(crate) fn read_for_context(
    mut reader: impl std::io::Read,
    body_limit: usize,
) -> std::io::Result<String> {
    use std::io::Read;
    const HEAD: usize = 65_536;
    let mut bytes = Vec::new();
    reader.by_ref().take(HEAD as u64).read_to_end(&mut bytes)?;
    let raw = String::from_utf8_lossy(&bytes);
    let body = super::markdown::split(&raw).body;
    if source(body).is_none() {
        return Ok(raw.into_owned());
    }
    let remaining = body_limit.saturating_sub(body.len());
    reader.take(remaining as u64).read_to_end(&mut bytes)?;
    let raw = String::from_utf8_lossy(&bytes);
    Ok(text(super::markdown::split(&raw).body).into_owned())
}

pub(crate) fn preview(body: &str) -> String {
    text(body).chars().take(240).collect()
}
