//! The note Markdown file format.
//!
//! A note file is optional YAML frontmatter plus a Markdown body. The body is
//! the authority for content; `project.db` is the authority for the typed
//! metadata. This is the exact contract of `packages/core/src/notefile.ts`:
//!
//! * the fence is `---` on its own line, and a file without a closed block, or
//!   with a block this parser cannot read, is treated as body-only, so a body
//!   may legitimately start with `---`;
//! * typed keys keep the fixed order `id, kind, title, description, tags,
//!   created, updated`, empty optional values are omitted, and unknown keys
//!   survive a rewrite sorted by name;
//! * `file_hash` is the lowercase hex SHA-256 of the exact bytes on disk.

use serde_json::Value;

use crate::storage::sha256;

const FENCE: &str = "---";

/// Typed frontmatter keys, in rewrite order.
pub const TYPED_KEYS: [&str; 7] = [
    "id",
    "kind",
    "title",
    "description",
    "tags",
    "created",
    "updated",
];

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Meta {
    pub id: Option<String>,
    pub kind: Option<String>,
    pub title: Option<String>,
    pub description: Option<String>,
    pub tags: Vec<String>,
    pub created: Option<String>,
    pub updated: Option<String>,
    /// Unknown keys as raw lines (`key: value` plus any indented children).
    pub extras: Vec<(String, Vec<String>)>,
}

/// A parsed note file. `meta` is `None` when the data has no readable
/// frontmatter, in which case `body` is the whole input.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Split<'a> {
    pub meta: Option<Meta>,
    pub body: &'a str,
}

/// Lowercase hex SHA-256, the `notes.file_hash` token.
pub fn hash_hex(bytes: &[u8]) -> String {
    let digest = sha256::digest(bytes);
    let mut out = String::with_capacity(64);
    for byte in digest {
        out.push_str(&format!("{byte:02x}"));
    }
    out
}

/// Splits the leading frontmatter from the body.
pub fn split(data: &str) -> Split<'_> {
    let Some((block, body)) = split_fences(data) else {
        return Split {
            meta: None,
            body: data,
        };
    };
    if block.trim().is_empty() {
        return Split { meta: None, body };
    }
    match parse_block(block) {
        Some(meta) => Split {
            meta: Some(meta),
            body,
        },
        None => Split {
            meta: None,
            body: data,
        },
    }
}

/// Renders frontmatter plus body. A meta with nothing to write returns the body
/// unchanged, matching the foundation's `joinNoteFile`.
pub fn join(meta: &Meta, body: &str) -> String {
    let mut block = String::new();
    put(&mut block, "id", meta.id.as_ref());
    put(&mut block, "kind", meta.kind.as_ref());
    put(&mut block, "title", meta.title.as_ref());
    put(&mut block, "description", meta.description.as_ref());
    if !meta.tags.is_empty() {
        block.push_str("tags:\n");
        for tag in &meta.tags {
            block.push_str("  - ");
            block.push_str(&scalar(tag));
            block.push('\n');
        }
    }
    put(&mut block, "created", meta.created.as_ref());
    put(&mut block, "updated", meta.updated.as_ref());
    if !meta.extras.is_empty() {
        let mut extras = meta.extras.clone();
        extras.sort_by(|left, right| left.0.cmp(&right.0));
        for (_, lines) in extras {
            for line in lines {
                block.push_str(&line);
                if !line.ends_with('\n') {
                    block.push('\n');
                }
            }
        }
    }
    if block.is_empty() {
        return body.to_owned();
    }
    format!("{FENCE}\n{block}{FENCE}\n{body}")
}

/// Writes one optional scalar line; empty optionals are omitted exactly like
/// `joinNoteFile`.
fn put(block: &mut String, key: &str, value: Option<&String>) {
    let Some(value) = value else { return };
    if value.is_empty() {
        return;
    }
    block.push_str(key);
    block.push_str(": ");
    block.push_str(&scalar(value));
    block.push('\n');
}

/// The typed metadata of a `notes` row, ready to join with a disk body.
pub fn meta_from_row(
    id: &str,
    kind: &str,
    title: &str,
    description: &str,
    tags: &[String],
    created_at: &str,
    updated_at: &str,
) -> Meta {
    Meta {
        id: Some(id.to_owned()),
        kind: Some(kind.to_owned()),
        title: Some(title.to_owned()),
        description: Some(description.to_owned()),
        tags: tags.to_vec(),
        created: Some(created_at.to_owned()),
        updated: Some(updated_at.to_owned()),
        extras: Vec::new(),
    }
}

/// `base` with the unknown keys of `disk` preserved; typed fields come from
/// `base` because the database is the metadata authority.
pub fn merge_meta(base: Meta, disk: Option<Meta>) -> Meta {
    match disk {
        Some(disk) if !disk.extras.is_empty() => Meta {
            extras: disk.extras,
            ..base
        },
        _ => base,
    }
}

/// A JSON description of one parsed meta, for diagnostics and evidence.
pub fn meta_json(meta: &Meta) -> Value {
    serde_json::json!({
        "id": meta.id,
        "kind": meta.kind,
        "title": meta.title,
        "description": meta.description,
        "tags": meta.tags,
        "created": meta.created,
        "updated": meta.updated,
        "extras": meta.extras.iter().map(|(key, _)| key.clone()).collect::<Vec<_>>(),
    })
}

fn split_fences(data: &str) -> Option<(&str, &str)> {
    let first_break = data.find('\n')?;
    if strip_cr(&data[..first_break]) != FENCE {
        return None;
    }
    let mut cursor = first_break + 1;
    while cursor <= data.len() {
        let next = data[cursor..].find('\n').map(|index| cursor + index);
        let line_end = next.unwrap_or(data.len());
        if strip_cr(&data[cursor..line_end]) == FENCE {
            let body = match next {
                Some(index) => &data[index + 1..],
                None => "",
            };
            return Some((&data[first_break + 1..cursor], body));
        }
        match next {
            Some(index) => cursor = index + 1,
            None => return None,
        }
    }
    None
}

fn strip_cr(line: &str) -> &str {
    line.strip_suffix('\r').unwrap_or(line)
}

fn parse_block(block: &str) -> Option<Meta> {
    let lines: Vec<&str> = block.lines().collect();
    let mut meta = Meta::default();
    let mut index = 0;
    while index < lines.len() {
        let line = lines[index];
        if line.trim().is_empty() {
            index += 1;
            continue;
        }
        if line.starts_with(' ') || line.starts_with('\t') {
            // A continuation without an owning key is not valid frontmatter.
            return None;
        }
        let (key, value) = split_key(line)?;
        match key {
            "id" | "kind" | "title" | "description" | "created" | "updated" => {
                let text = unquote(value.trim());
                let slot = match key {
                    "id" => &mut meta.id,
                    "kind" => &mut meta.kind,
                    "title" => &mut meta.title,
                    "description" => &mut meta.description,
                    "created" => &mut meta.created,
                    _ => &mut meta.updated,
                };
                *slot = if text.is_empty() { None } else { Some(text) };
            }
            "tags" => {
                let inline = value.trim();
                if inline.is_empty() {
                    let mut tags = Vec::new();
                    while index + 1 < lines.len() {
                        let next = lines[index + 1];
                        if !(next.starts_with(' ') || next.starts_with('\t')) {
                            break;
                        }
                        let item = next.trim_start();
                        let item = item.strip_prefix("- ").or_else(|| item.strip_prefix('-'))?;
                        tags.push(unquote(item.trim()));
                        index += 1;
                    }
                    meta.tags = tags;
                } else if inline.starts_with('[') && inline.ends_with(']') {
                    meta.tags = parse_inline_list(inline);
                } else {
                    return None;
                }
            }
            _ => {
                let mut raw = vec![line.to_owned()];
                while index + 1 < lines.len() {
                    let next = lines[index + 1];
                    if !(next.starts_with(' ') || next.starts_with('\t')) {
                        break;
                    }
                    index += 1;
                    raw.push(next.to_owned());
                }
                meta.extras.push((key.to_owned(), raw));
            }
        }
        index += 1;
    }
    Some(meta)
}

fn split_key(line: &str) -> Option<(&str, &str)> {
    let colon = line.find(':')?;
    let key = line[..colon].trim();
    if key.is_empty() || key.contains(' ') || key.contains('\t') {
        return None;
    }
    Some((key, &line[colon + 1..]))
}

fn parse_inline_list(text: &str) -> Vec<String> {
    let inner = &text[1..text.len() - 1];
    let mut items = Vec::new();
    let mut current = String::new();
    let mut quote: Option<char> = None;
    for character in inner.chars() {
        match quote {
            Some(active) => {
                current.push(character);
                if character == active {
                    quote = None;
                }
            }
            None => match character {
                '\'' | '"' => {
                    quote = Some(character);
                    current.push(character);
                }
                ',' => {
                    items.push(unquote(current.trim()));
                    current.clear();
                }
                _ => current.push(character),
            },
        }
    }
    let tail = unquote(current.trim());
    if !tail.is_empty() || !items.is_empty() {
        items.push(tail);
    }
    items.retain(|item| !item.is_empty());
    items
}

fn unquote(text: &str) -> String {
    let bytes = text.as_bytes();
    if bytes.len() >= 2 && bytes[0] == b'\'' && bytes[bytes.len() - 1] == b'\'' {
        return text[1..text.len() - 1].replace("''", "'");
    }
    if bytes.len() >= 2 && bytes[0] == b'"' && bytes[bytes.len() - 1] == b'"' {
        let inner = &text[1..text.len() - 1];
        let mut out = String::with_capacity(inner.len());
        let mut escaped = false;
        for character in inner.chars() {
            if escaped {
                match character {
                    'n' => out.push('\n'),
                    't' => out.push('\t'),
                    other => out.push(other),
                }
                escaped = false;
            } else if character == '\\' {
                escaped = true;
            } else {
                out.push(character);
            }
        }
        return out;
    }
    text.to_owned()
}

/// A YAML scalar for one string value: plain when it round-trips, otherwise
/// single-quoted with `''` escaping (YAML 1.2, the shape the JS writer emits
/// for these cases).
fn scalar(value: &str) -> String {
    if needs_quotes(value) {
        format!("'{}'", value.replace('\'', "''"))
    } else {
        value.to_owned()
    }
}

fn needs_quotes(value: &str) -> bool {
    if value.is_empty() {
        return true;
    }
    if value.trim() != value {
        return true;
    }
    if value.contains('\n') || value.contains('\t') || value.contains(": ") || value.contains(" #")
    {
        return true;
    }
    if value.ends_with(':') {
        return true;
    }
    let first = value.chars().next().unwrap_or(' ');
    if "-?:,[]{}#&*!|>'\"%@`".contains(first) {
        return true;
    }
    let lowered = value.to_lowercase();
    if matches!(
        lowered.as_str(),
        "null" | "~" | "true" | "false" | "yes" | "no" | "on" | "off"
    ) {
        return true;
    }
    looks_numeric(value)
}

fn looks_numeric(value: &str) -> bool {
    let mut seen_digit = false;
    let mut seen_dot = false;
    for character in value.chars() {
        match character {
            '0'..='9' => seen_digit = true,
            '.' if !seen_dot => seen_dot = true,
            '-' | '+' if !seen_digit => {}
            _ => return false,
        }
    }
    seen_digit
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_body_without_frontmatter_is_untouched() {
        let data = "---\nnot: yaml\nnever closed\n";
        let split = split(data);
        assert_eq!(split.meta, None);
        assert_eq!(split.body, data);
    }

    #[test]
    fn typed_keys_keep_their_order_and_extras_sort() {
        let meta = Meta {
            id: Some("id-1".into()),
            kind: Some("scratchpad".into()),
            title: Some("标题".into()),
            description: None,
            tags: vec!["a".into(), "b".into()],
            created: Some("2026-01-05T09:00:00.000Z".into()),
            updated: Some("2026-01-05T09:00:00.000Z".into()),
            extras: vec![
                ("zeta".into(), vec!["zeta: 1".into()]),
                ("alpha".into(), vec!["alpha: 2".into()]),
            ],
        };
        let rendered = join(&meta, "body\n");
        assert_eq!(
            rendered,
            "---\nid: id-1\nkind: scratchpad\ntitle: 标题\ntags:\n  - a\n  - b\n\
             created: 2026-01-05T09:00:00.000Z\nupdated: 2026-01-05T09:00:00.000Z\n\
             alpha: 2\nzeta: 1\n---\nbody\n"
        );
        let again = split(&rendered);
        assert_eq!(again.body, "body\n");
        let parsed = again.meta.expect("frontmatter");
        assert_eq!(parsed.tags, vec!["a".to_string(), "b".to_string()]);
        assert_eq!(parsed.extras.len(), 2);
    }

    #[test]
    fn empty_meta_returns_the_body() {
        assert_eq!(join(&Meta::default(), "plain\n"), "plain\n");
    }

    #[test]
    fn values_that_need_quotes_are_quoted() {
        let meta = Meta {
            title: Some("a: b".into()),
            ..Meta::default()
        };
        assert!(join(&meta, "").contains("title: 'a: b'"));
    }
}
