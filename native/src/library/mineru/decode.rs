//! Decode in memory. Archive names are lookup keys only, never filesystem paths.
use super::*;
use base64::{engine::general_purpose::STANDARD, Engine as _};
use std::{collections::HashMap, io::Cursor};
use zip::ZipArchive;

fn invalid_archive() -> AppError {
    external("Invalid MinerU archive")
}

fn validate_name(path: &str) -> Result<()> {
    if path.is_empty()
        || path.len() > 512
        || path.starts_with('/')
        || path.contains(['\\', ':', '\0'])
        || path.split('/').any(|p| matches!(p, "." | ".."))
    {
        return Err(invalid_archive());
    }
    Ok(())
}

fn raster_ext(path: &str) -> Option<&'static str> {
    match path.rsplit_once('.')?.1.to_ascii_lowercase().as_str() {
        "png" => Some("png"),
        "jpg" | "jpeg" => Some("jpeg"),
        "webp" => Some("webp"),
        _ => None,
    }
}

fn raster_type(bytes: &[u8]) -> Option<&'static str> {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some("png")
    } else if bytes.starts_with(b"\xff\xd8\xff") {
        Some("jpeg")
    } else if bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(b"WEBP") {
        Some("webp")
    } else {
        None
    }
}

fn assets(bytes: &[u8]) -> Result<HashMap<String, Vec<u8>>> {
    // ZipArchive indexes by name and silently collapses duplicates. Compare
    // with the central-directory entry count before accepting any member.
    let footer = bytes
        .windows(22)
        .rev()
        .take(65536)
        .enumerate()
        .find(|(trailing, entry)| {
            entry.starts_with(b"PK\x05\x06")
                && u16::from_le_bytes([entry[20], entry[21]]) as usize == *trailing
        })
        .map(|(_, v)| v)
        .ok_or_else(invalid_archive)?;
    let count = u16::from_le_bytes([footer[10], footer[11]]) as usize;
    if count > 5000 {
        return Err(invalid_archive());
    }
    let mut zip = ZipArchive::new(Cursor::new(bytes)).map_err(|_| invalid_archive())?;
    if zip.len() != count {
        return Err(invalid_archive());
    }
    let mut files = HashMap::new();
    let mut remaining = MAX_RESULT;
    for i in 0..zip.len() {
        let mut file = zip.by_index(i).map_err(|_| invalid_archive())?;
        let name = file.name().to_owned();
        validate_name(&name)?;
        if file.is_symlink() || file.encrypted() {
            return Err(invalid_archive());
        }
        if !name.ends_with("content_list.json")
            && !name.ends_with("content_list_v2.json")
            && raster_ext(&name).is_none()
        {
            continue;
        }
        let size = file.size();
        if size > remaining.min(32 * MIB) {
            return Err(invalid_archive());
        }
        let mut bytes = Vec::new();
        (&mut file)
            .take(size + 1)
            .read_to_end(&mut bytes)
            .map_err(|_| invalid_archive())?;
        if bytes.len() as u64 != size {
            return Err(invalid_archive());
        }
        remaining -= size;
        files.insert(name, bytes);
    }
    Ok(files)
}

fn words(v: &Value) -> String {
    match v {
        Value::String(s) => s.trim().to_owned(),
        Value::Array(items) => items
            .iter()
            .map(words)
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join("\n"),
        Value::Object(_) => words(if v["content"].is_null() {
            &v["text"]
        } else {
            &v["content"]
        }),
        _ => String::new(),
    }
}

fn block_text(row: &Value, table: bool) -> String {
    let find = |keys: &[&str]| {
        keys.iter()
            .find_map(|&k| row.get(k).filter(|v| !v.is_null()))
            .map(words)
            .unwrap_or_default()
    };
    let mut label = find(&[
        "text",
        "title_content",
        "paragraph_content",
        "list_items",
        "equation_content",
        "image_caption",
        "table_caption",
        "chart_caption",
        "caption",
    ]);
    if table {
        static TAG: LazyLock<regex::Regex> =
            LazyLock::new(|| regex::Regex::new(r"<[^>]*>").unwrap());
        let html = find(&["table_body", "html"]);
        let cells = TAG.replace_all(&html, |m: &regex::Captures| {
            match m[0].to_ascii_lowercase().as_str() {
                "</td>" | "</th>" => "\t",
                "</tr>" => "\n",
                _ => "",
            }
        });
        let cells =
            quick_xml::escape::unescape(cells.trim()).unwrap_or_else(|_| cells.trim().into());
        if !label.is_empty() && !cells.is_empty() {
            label.push('\n');
        }
        label.push_str(&cells);
    }
    label
}

fn rect(v: &Value) -> Option<Value> {
    let b = v.as_array().filter(|a| a.len() == 4)?;
    let coord = |i: usize| b[i].as_f64().filter(|n| (0.0..=1000.0).contains(n));
    let (x, y, right, bottom) = (coord(0)?, coord(1)?, coord(2)?, coord(3)?);
    (right >= x && bottom >= y).then(|| {
        json!({"x":x/1000.0,"y":y/1000.0,
        "width":(right-x)/1000.0,"height":(bottom-y)/1000.0})
    })
}

fn regions(row: &Value, page: Option<u64>) -> Result<Vec<Value>> {
    let mut parts = array(row, "regions");
    if parts.is_empty() {
        parts = std::slice::from_ref(row);
    }
    if parts.len() > 1000 {
        return Err(invalid_archive());
    }
    let mut out = Vec::new();
    for part in parts.iter().filter(|part| part.is_object()) {
        let field = |key: &str| {
            part.get(key)
                .filter(|v| !v.is_null())
                .or_else(|| row.get(key))
        };
        let index = match field("page_idx") {
            Some(v) if !v.is_null() => v.as_u64(),
            _ => page,
        };
        let Some(index) = index.filter(|index| *index < 1_000_000) else {
            continue;
        };
        let mut region = json!({"pageNo":index+1});
        if let Some(box_) = rect(&part["bbox"]) {
            region["rect"] = box_;
        }
        if let Some(rotation) = field("rotation").and_then(Value::as_i64) {
            region["rotation"] = json!(rotation.rem_euclid(360));
        }
        out.push(region);
    }
    Ok(out)
}

fn image(
    row: &Value,
    dir: &str,
    files: &HashMap<String, Vec<u8>>,
    remaining: &mut u64,
) -> Result<Option<String>> {
    let Some(path) = row["img_path"]
        .as_str()
        .or_else(|| row["image_source"]["path"].as_str())
        .or_else(|| row["img"]["path"].as_str())
        .filter(|s| !s.is_empty())
    else {
        return Ok(None);
    };
    let path = path.strip_prefix("./").unwrap_or(path);
    validate_name(path)?;
    let Some(bytes) = files
        .get(&format!("{dir}{path}"))
        .or_else(|| files.get(path))
    else {
        return Ok(None);
    };
    let Some(ext) = raster_ext(path) else {
        return Ok(None);
    };
    if bytes.len() as u64 > (*remaining).min(11 * MIB) || raster_type(bytes) != Some(ext) {
        return Err(invalid_archive());
    }
    *remaining -= bytes.len() as u64;
    Ok(Some(format!(
        "data:image/{ext};base64,{}",
        STANDARD.encode(bytes)
    )))
}

pub(super) fn document(bytes: Vec<u8>, revision: &str) -> Result {
    let mut files = assets(&bytes)?;
    drop(bytes);
    let name = ["content_list.json", "content_list_v2.json"]
        .iter()
        .find_map(|&suffix| files.keys().filter(|name| name.ends_with(suffix)).min())
        .cloned()
        .ok_or_else(|| external("MinerU content list is missing"))?;
    let dir = name.rfind('/').map(|pos| &name[..=pos]).unwrap_or_default();
    let pages: Vec<Value> =
        serde_json::from_slice(&files.remove(&name).ok_or_else(invalid_archive)?)
            .map_err(|_| invalid_archive())?;
    let mut blocks = Vec::new();
    let mut remaining = 64 * MIB;
    for (index, page) in pages.into_iter().enumerate() {
        let (index, rows) = match page {
            Value::Array(rows) => (Some(index as u64), rows),
            row => (None, vec![row]),
        };
        for mut row in rows {
            let Some(map) = row.as_object_mut() else {
                continue;
            };
            if let Some(Value::Object(content)) = map.remove("content") {
                map.extend(content);
            }
            let kind = match text(&row, "type") {
                "header" | "footer" | "page_number" | "page_aside" | "discarded"
                | "page_footnote" => continue,
                "title" => "heading",
                _ if row["text_level"].as_u64().unwrap_or(0) > 0 => "heading",
                "equation" | "interline_equation" => "formula",
                "image" | "chart" => "figure",
                "table" => "table",
                "ref_text" | "reference" => "reference",
                _ => "text",
            };
            let text = block_text(&row, kind == "table");
            let image = image(&row, dir, &files, &mut remaining)?;
            if text.is_empty() && image.is_none() {
                continue;
            }
            if blocks.len() >= 100_000 || text.encode_utf16().count() > 1_000_000 {
                return Err(invalid_archive());
            }
            let mut block = json!({"id":format!("b{}",blocks.len()+1),"kind":kind,"regions":regions(&row,index)?});
            block["text"] = Value::String(text);
            if let Some(data) = image {
                block["image"] = Value::String(data);
            }
            if kind == "heading" {
                if let Some(level) = row["text_level"]
                    .as_u64()
                    .or_else(|| row["title_level"].as_u64())
                    .filter(|n| (1..=6).contains(n))
                {
                    block["level"] = json!(level);
                }
            }
            blocks.push(block);
        }
    }
    if blocks.is_empty() {
        return Err(external("MinerU returned no readable blocks"));
    }
    let mut document = json!({"version":1,"parser":"mineru-v4/vlm","sourceRevision":revision});
    document["blocks"] = Value::Array(blocks);
    Ok(document)
}

// The agent returns plain Markdown without reliable page geometry. Preserve
// block order and text, never fetch embedded links or invent PDF coordinates.
pub(super) fn markdown(bytes: Vec<u8>, revision: &str) -> Result {
    let md = String::from_utf8(bytes).map_err(|_| external("Invalid MinerU Markdown"))?;
    if md.contains('\0') {
        return Err(external("Invalid MinerU Markdown"));
    }
    let mut blocks = Vec::new();
    let mut buffer = String::new();
    let mut fence: Option<&str> = None;
    let mut flush = |buf: &mut String| -> Result<()> {
        let part = buf.trim();
        if !part.is_empty() {
            if part.encode_utf16().count() > 1_000_000 || blocks.len() >= 100_000 {
                return Err(external("MinerU result too large"));
            }
            let level = part.bytes().take_while(|c| *c == b'#').count();
            let heading = (1..=6).contains(&level) && part[level..].starts_with(' ');
            let kind = if heading {
                "heading"
            } else if part.len() >= 4 && part.starts_with("$$") && part.ends_with("$$") {
                "formula"
            } else if part.starts_with('|') && part.lines().count() >= 2 {
                "table"
            } else if part.starts_with("![") && part.ends_with(')') {
                "figure"
            } else {
                "text"
            };
            let body = if heading { part[level..].trim() } else { part };
            let mut b =
                json!({"id":format!("b{}",blocks.len()+1),"kind":kind,"text":body,"regions":[]});
            if heading {
                b["level"] = json!(level);
            }
            blocks.push(b);
        }
        buf.clear();
        Ok(())
    };
    for line in md.trim_start_matches('\u{feff}').lines() {
        let trimmed = line.trim();
        if let Some(end) = fence {
            buffer.push_str(line);
            buffer.push('\n');
            if trimmed.ends_with(end) {
                fence = None;
                flush(&mut buffer)?;
            }
            continue;
        }
        if trimmed.is_empty() {
            flush(&mut buffer)?;
            continue;
        }
        let boundary = ["$$", "```", "~~~"]
            .into_iter()
            .find(|s| trimmed.starts_with(s));
        let heading = trimmed.starts_with('#') && trimmed.trim_start_matches('#').starts_with(' ');
        if boundary.is_some() || heading {
            flush(&mut buffer)?;
        }
        buffer.push_str(line);
        buffer.push('\n');
        if let Some(s) = boundary {
            if trimmed[s.len()..].ends_with(s) {
                flush(&mut buffer)?;
            } else {
                fence = Some(s);
            }
        } else if heading {
            flush(&mut buffer)?;
        }
    }
    flush(&mut buffer)?;
    if blocks.is_empty() {
        return Err(external("MinerU returned no readable blocks"));
    }
    Ok(
        json!({"version":1,"parser":"mineru-agent/pipeline","sourceRevision":revision,"blocks":blocks}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    fn zip(files: &[(&str, &[u8])]) -> Vec<u8> {
        let mut archive = zip::ZipWriter::new(Cursor::new(Vec::new()));
        for &(path, data) in files {
            archive
                .start_file(path, zip::write::SimpleFileOptions::default())
                .unwrap();
            archive.write_all(data).unwrap();
        }
        archive.finish().unwrap().into_inner()
    }

    #[test]
    fn reads_scans_tables_and_multicolumn_layout_without_guessing_regions() {
        let data = json!([
           {"type":"header","text":"ignored"},
           {"type":"text","text":"No page"},
           {"type":"table","table_body":"<tr><td>8</td><td>9</td></tr>","page_idx":1},
           {"type":"equation","text":"x=1","bbox":[0,-5,1,1],"page_idx":2},
           {"type":"image","img_path":"./images/a.png","image_caption":["Fig. 1"]},
        ]);
        let v = document(
            zip(&[
                ("pdf/scan_content_list.json", data.to_string().as_bytes()),
                ("pdf/images/a.png", b"\x89PNG\r\n\x1a\n"),
            ]),
            "r",
        )
        .unwrap();
        let b = &v["blocks"];
        assert_eq!(b[0]["regions"], json!([]));
        assert_eq!(b[1]["text"], "8\t9");
        assert_eq!(b[2]["kind"], "formula");
        assert!(b[2]["regions"][0].get("rect").is_none());
        assert!(text(&b[3], "image").starts_with("data:image/png;base64,"));

        let data = json!([
            [{"type":"title","content":{"title_content":[{"content":"Study"}],"title_level":1}},
             {"type":"paragraph","content":{"paragraph_content":[{"content":"Cross-page text"}]},
                "regions":[{"page_idx":0,"bbox":[10,600,470,900],"rotation":-270},
                    {"page_idx":1,"bbox":[500,100,900,220]}]}],
            [{"type":"paragraph","content":{"paragraph_content":[{"content":"More"}]}}]
        ]);
        let v = document(
            zip(&[("doc_content_list_v2.json", data.to_string().as_bytes())]),
            "r",
        )
        .unwrap();
        let b = &v["blocks"];
        assert_eq!(b[0]["kind"], "heading");
        assert_eq!(b[0]["level"], 1);
        assert_eq!(b[1]["regions"][0]["rotation"], 90);
        assert_eq!(b[1]["regions"][1]["rect"]["x"], 0.5);
        assert_eq!(b[2]["regions"][0]["pageNo"], 2);
    }

    #[test]
    fn rejects_unsafe_archives_and_fake_images() {
        assert!(document(zip(&[("../content_list.json", b"[]")]), "r").is_err());
        assert!(document(
            zip(&[
                (
                    "x_content_list.json",
                    br#"[{"type":"image","img_path":"a.png"}]"#
                ),
                ("a.png", b"<svg></svg>")
            ]),
            "r"
        )
        .is_err());
    }
}
