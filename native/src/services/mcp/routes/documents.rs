//! MCP document views and optimistic edits for both note and idea storage.
use super::*;
use crate::knowledge::html::{self, Page};
use regex::Regex;
use std::{borrow::Cow, sync::LazyLock};

pub(super) const OPTIONS: &[&str] = &[
    "bodyHtml",
    "descriptionHtml",
    "cssText",
    "edits",
    "replace",
    "targetFormat",
];

// Bound the full summary list as well as each entry, including JSON escaping.
pub(super) fn limit_summaries(args: &mut Value) {
    args["limit"] = json!(args["limit"].as_u64().unwrap_or(3).min(3));
}

pub(super) fn summary_text(text: &Value) -> Value {
    json!(text
        .as_str()
        .unwrap_or_default()
        .chars()
        .take(160)
        .collect::<String>())
}

pub(super) fn projected(p: &Value) -> bool {
    ["view", "blockId", "query", "maxChars", "cursor"]
        .iter()
        .any(|k| p.get(k).is_some())
}

pub(super) fn check_markdown(body: &str) -> Result<()> {
    if html::source(body).is_some() {
        return Err(invalid("Use the HTML field for a marked HTML document"));
    }
    Ok(())
}

fn block_number(id: &str) -> Result<usize> {
    id.strip_prefix('b')
        .filter(|s| !s.starts_with('0'))
        .and_then(|s| s.parse::<usize>().ok())
        .filter(|n| format!("b{n}") == id)
        .ok_or_else(|| invalid("Invalid block_id"))
}

fn parse(s: &str) -> Result<Page<'_>> {
    Page::parse(s).ok_or_else(|| invalid("Malformed HTML or too many elements"))
}

fn edited(old: &str, edits: &Value) -> Result<String> {
    let original = html::source(old).ok_or_else(|| invalid("Edits require an HTML document"))?;
    let page = parse(original)?;
    let edits = edits
        .as_array()
        .filter(|v| (1..=50).contains(&v.len()))
        .ok_or_else(|| invalid("Expected 1 to 50 edits"))?;
    let mut changes = Vec::with_capacity(edits.len());
    for edit in edits {
        let number = block_number(required(edit, "blockId")?)?;
        let block = page
            .blocks
            .get(number - 1)
            .ok_or_else(|| conflict("Block not found"))?;
        let decoded = block.decoded();
        if matches!(html::redact(&decoded), Cow::Owned(_)) {
            return Err(invalid("Embedded data is not editable"));
        }
        let from = edit["oldString"]
            .as_str()
            .filter(|s| !s.is_empty())
            .ok_or_else(|| invalid("old_string is required"))?;
        let to = edit["newString"]
            .as_str()
            .filter(|s| !s.contains('\0'))
            .ok_or_else(|| invalid("Invalid new_string"))?;
        let pos = decoded
            .find(from)
            .ok_or_else(|| conflict("Text does not match block"))?;
        // Count overlapping occurrences as ambiguous as well.
        if decoded[pos + from.chars().next().unwrap().len_utf8()..].contains(from) {
            return Err(conflict("Text matches more than once in block"));
        }
        let offset = |at| {
            block
                .offset(at)
                .ok_or_else(|| invalid("Cannot split an entity"))
        };
        changes.push((
            offset(pos)?,
            offset(pos + from.len())?,
            quick_xml::escape::partial_escape(to),
        ));
    }
    changes.sort_unstable_by_key(|(start, _, _)| *start);
    let mut out = old[..old.len() - original.len()].to_owned();
    let mut cursor = 0;
    for (start, end, text) in changes {
        if start < cursor {
            return Err(conflict("Overlapping edits"));
        }
        out.push_str(&original[cursor..start]);
        out.push_str(&text);
        cursor = end;
    }
    out.push_str(&original[cursor..]);
    Ok(out)
}

/// Returns a complete body to pass to the normal domain create/save path.
pub(super) fn body(
    p: &Value,
    md_key: &str,
    html_key: &str,
    old: Option<&str>,
) -> Result<Option<String>> {
    let md = p.get(md_key);
    let html = p.get(html_key);
    let edits = p.get("edits");
    let css = p.get("cssText");
    let choices = [md, html, edits].iter().flatten().count();
    if choices > 1 || (css.is_some() && html.is_none()) {
        return Err(invalid(
            "Choose one of Markdown, HTML with optional CSS, or edits",
        ));
    }
    if choices == 0 {
        if p.get("targetFormat").is_some() || p.get("replace").is_some() {
            return Err(invalid("Missing document body"));
        }
        return Ok(None);
    }
    let format = if md.is_some() { "markdown" } else { "html" };
    if p.get("targetFormat").is_some_and(|f| f != format) {
        return Err(invalid("Body does not match target_format"));
    }
    if old.is_some_and(html::unsupported) {
        return Err(conflict("Unknown HTML version is read-only"));
    }
    if let Some(edits) = edits {
        if p["replace"] == true || p.get("targetFormat").is_some() {
            return Err(invalid("Edits cannot replace or convert a document"));
        }
        return edited(old.ok_or_else(|| invalid("Missing document"))?, edits).map(Some);
    }
    if let Some(old) = old {
        let was_html = html::source(old).is_some();
        if (was_html || html.is_some()) && !old.is_empty() && p["replace"] != true {
            return Err(conflict("Full replacement requires replace=true"));
        }
        if was_html && md.is_some() && p["targetFormat"] != "markdown" {
            return Err(conflict("Conversion requires target_format=markdown"));
        }
    }
    if let Some(md) = md {
        let text = md.as_str().ok_or_else(|| invalid("Expected Markdown"))?;
        check_markdown(text)?;
        return Ok(Some(text.to_owned()));
    }
    let raw = p[html_key]
        .as_str()
        .filter(|s| !s.trim().is_empty() && !s.contains('\0'))
        .ok_or_else(|| invalid("Expected HTML"))?;
    check_markdown(raw)?;
    let page = parse(raw)?;
    let mut value = html::PREFIX.to_owned();
    if let Some(css) = css.filter(|css| **css != "") {
        static CLOSE_STYLE: LazyLock<Regex> =
            LazyLock::new(|| Regex::new(r"(?i)</style[\s/>]").unwrap());
        let css = css
            .as_str()
            .filter(|s| !s.contains('\0') && !CLOSE_STYLE.is_match(s))
            .ok_or_else(|| invalid("Invalid CSS or closing style tag"))?;
        value.push_str(&page.with_css(raw, css));
    } else {
        value.push_str(raw);
    }
    Ok(Some(value))
}

const SOURCE_BYTES: usize = 32 * 1024;

fn point(p: &Value, token: &str) -> Result<(usize, usize)> {
    let Some(cursor) = p.get("cursor") else {
        return Ok((0, 0));
    };
    let error = || invalid("Invalid document cursor");
    let mut fields = cursor.as_str().ok_or_else(error)?.split('.');
    if fields.next() != Some(token) {
        return Err(conflict(
            "Document or query changed. Read the first page again",
        ));
    }
    let mut number = || {
        fields
            .next()
            .and_then(|n| n.parse::<usize>().ok())
            .ok_or_else(error)
    };
    let point = (number()?, number()?);
    if fields.next().is_some() {
        return Err(error());
    }
    Ok(point)
}

fn prefix(text: &str, chars: usize) -> &str {
    let end = text
        .char_indices()
        .nth(chars)
        .map_or(text.len(), |(i, _)| i);
    &text[..end]
}

pub(super) fn read(
    p: &Value,
    row: &Value,
    body: &str,
    version_key: &str,
    version: &Value,
) -> Result {
    let source = html::source(body);
    let query = p["query"].as_str().map(str::trim).filter(|s| !s.is_empty());
    let target = p["blockId"].as_str().map(block_number).transpose()?;
    let view = p["view"]
        .as_str()
        .unwrap_or(if target.is_some() || query.is_some() {
            "text"
        } else {
            "summary"
        });
    if (target.is_some() && (query.is_some() || view != "text"))
        || (query.is_some() && !matches!(view, "text" | "css"))
        || (p.get("query").is_some() && query.is_none())
    {
        return Err(invalid(
            "Choose text with query or block_id, or CSS with query",
        ));
    }
    let mut doc = json!({
        "id":row["id"],"title":row["title"],"content_format":if source.is_some(){"html"}else{"markdown"},
        version_key:version, "blocks":[], "truncated":false,"next_cursor":null
    });
    if html::unsupported(body) && view != "source" {
        doc["editable"] = json!(false);
        return Ok(json!({"document":doc}));
    }
    if p["includeBody"] == false {
        return Ok(json!({"document":doc}));
    }
    let token = crate::storage::sha256::hex_digest(
        json!([
            p["projectId"],
            row["id"],
            version,
            view,
            query,
            target,
            p["maxChars"]
        ])
        .to_string()
        .as_bytes(),
    );
    let (skip, offset) = point(p, &token)?;
    let max = p["maxChars"].as_u64().map(|n| n.clamp(1, 4000) as usize);
    let mut next = None;
    if view == "source" {
        if target.is_some() || query.is_some() || skip != 0 {
            return Err(invalid("Source only supports cursor and max_chars"));
        }
        let raw = if html::unsupported(body) {
            body
        } else {
            source.unwrap_or(body)
        };
        let tail = raw
            .get(offset..)
            .ok_or_else(|| invalid("Invalid source cursor"))?;
        let bytes = tail.floor_char_boundary(tail.len().min(SOURCE_BYTES));
        let part = prefix(&tail[..bytes], max.unwrap_or(SOURCE_BYTES));
        doc["source"] = json!(part);
        if part.len() < tail.len() {
            next = Some((0, offset + part.len()));
        }
    } else {
        let page = source.map(parse).transpose()?;
        let outline = view == "outline";
        let css = view == "css";
        let limit = if query.is_some() { 3 } else { 20 };
        let mut budget = max.unwrap_or(if query.is_some() || target.is_some() || css {
            800
        } else {
            1200
        });
        let mut bytes = if view == "summary" {
            budget = budget.min(240);
            2048usize
        } else {
            8192
        };
        // Reserve room for the outer object, the cursor and separators.
        bytes = bytes.saturating_sub(doc.to_string().len() + 128);
        let pattern = query
            .map(|q| {
                regex::RegexBuilder::new(&regex::escape(q))
                    .case_insensitive(true)
                    .build()
            })
            .transpose()
            .map_err(internal)?;
        let mut items = Vec::new();
        let mut seen = 0;
        let mut visit = |number: usize,
                         text: &str,
                         heading: Option<u8>,
                         editable: bool,
                         row_context: bool|
         -> Result<bool> {
            if (outline && heading.is_none()) || target.is_some_and(|t| t != number) {
                return Ok(true);
            }
            let clean = html::redact(text);
            let hit = if let Some(re) = &pattern {
                match re.find(&clean) {
                    Some(found) => Some(found.start()),
                    None if row_context => None,
                    None => return Ok(true),
                }
            } else {
                None
            };
            if seen < skip {
                seen += 1;
                return Ok(true);
            }
            if budget == 0 || items.len() >= limit {
                next = Some((seen, 0));
                return Ok(false);
            }
            let start = if seen == skip && offset != 0 {
                offset
            } else if let Some(pos) = hit {
                clean[..pos]
                    .char_indices()
                    .rev()
                    .nth((budget / 4).min(80))
                    .map_or(0, |(i, c)| i + c.len_utf8())
            } else {
                0
            };
            let tail = clean
                .get(start..)
                .ok_or_else(|| invalid("Invalid block cursor"))?;
            let id = if css {
                format!("s{number}")
            } else {
                format!("b{number}")
            };
            let mut item = json!({"block_id":id,"text":"","editable":editable&&view=="text"&&matches!(clean,Cow::Borrowed(_))});
            if let Some(level) = heading {
                item["level"] = json!(level)
            }
            let overhead = item.to_string().len() + 1;
            let mut take = if query.is_some() {
                (budget / (3 - items.len())).max(1)
            } else {
                budget
            };
            let mut part = prefix(tail, take);
            while take > 0 && overhead + json!(part).to_string().len() > bytes {
                take /= 2;
                part = prefix(tail, take);
            }
            if take == 0 {
                if items.is_empty() {
                    return Err(invalid("Cannot fit document page"));
                }
                next = Some((seen, start));
                return Ok(false);
            }
            item["text"] = json!(part);
            bytes -= item.to_string().len() + 1;
            items.push(item);
            budget -= part.chars().count();
            if part.len() < tail.len() {
                next = Some((seen, start + part.len()));
                return Ok(false);
            }
            seen += 1;
            Ok(true)
        };
        if let Some(page) = page {
            if css {
                for (i, s) in page
                    .styles
                    .iter()
                    .filter(|s| !s.trim().is_empty())
                    .enumerate()
                {
                    if !visit(i + 1, s, None, false, false)? {
                        break;
                    }
                }
            } else {
                // Keep table values addressable by their own original block IDs.
                // Start with the match, then its following cells and any row labels.
                let mut start = 0;
                'rows: while start < page.blocks.len() {
                    let row = page.blocks[start].row;
                    let mut end = start + 1;
                    let mut first = start;
                    if let Some(re) = pattern.as_ref().filter(|_| row.is_some()) {
                        while end < page.blocks.len() && page.blocks[end].row == row {
                            end += 1;
                        }
                        let Some(hit) = (start..end)
                            .find(|&i| re.is_match(&html::redact(&page.blocks[i].decoded())))
                        else {
                            start = end;
                            continue;
                        };
                        first = hit;
                    }
                    for i in (first..end).chain(start..first) {
                        let b = &page.blocks[i];
                        if !visit(i + 1, &b.decoded(), b.heading, true, row.is_some())? {
                            break 'rows;
                        }
                    }
                    start = end;
                }
            }
        } else if !css {
            for (i, line) in body
                .lines()
                .map(str::trim)
                .filter(|line| !line.is_empty())
                .enumerate()
            {
                let n = line.bytes().take_while(|b| *b == b'#').count();
                let level = ((1..=6).contains(&n) && line[n..].starts_with(char::is_whitespace))
                    .then_some(n as u8);
                if !visit(i + 1, line, level, false, false)? {
                    break;
                }
            }
        }
        doc["blocks"] = Value::Array(items);
    }
    if let Some((index, offset)) = next {
        doc["truncated"] = json!(true);
        doc["next_cursor"] = json!(format!("{token}.{index}.{offset}"));
    }
    Ok(json!({"document":doc}))
}
