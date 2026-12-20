//! Validate the page tree for external uploads. Indexing intentionally tolerates
//! damaged files, but guessing here can send an ineligible PDF to a provider.
use super::{scan_objects, PdfObject};
use std::{
    collections::{HashMap, HashSet},
    io::Read,
    sync::LazyLock,
};

fn objects_in_stream(stream: &PdfObject, budget: &mut usize) -> Option<Vec<(u32, PdfObject)>> {
    let source = stream.stream.as_deref()?;
    let n = stream.number("/N")? as usize;
    let first = stream.number("/First")? as usize;
    if n == 0 || n > 100_000 {
        return None;
    }
    let bytes = if stream.has("/FlateDecode") {
        let mut buf = Vec::new();
        flate2::read::ZlibDecoder::new(source)
            .take(*budget as u64 + 1)
            .read_to_end(&mut buf)
            .ok()?;
        buf
    } else if !stream.has("/Filter") && source.len() <= *budget {
        source.to_vec()
    } else {
        return None;
    };
    *budget = budget.checked_sub(bytes.len())?;
    let mut header = std::str::from_utf8(bytes.get(..first)?)
        .ok()?
        .split_ascii_whitespace();
    let body = bytes.get(first..)?;
    let mut offsets = Vec::with_capacity(n + 1);
    for _ in 0..n {
        offsets.push((
            header.next()?.parse::<u32>().ok()?,
            header.next()?.parse::<usize>().ok()?,
        ));
    }
    offsets.push((0, body.len()));
    offsets
        .windows(2)
        .map(|w| {
            let (number, begin) = w[0];
            let raw = body.get(begin..w[1].1)?;
            Some((
                number,
                PdfObject {
                    dict: String::from_utf8_lossy(raw).into_owned(),
                    stream: None,
                },
            ))
        })
        .collect()
}

fn visit(
    objects: &HashMap<u32, PdfObject>,
    id: u32,
    seen: &mut HashSet<u32>,
    depth: u32,
) -> Option<u32> {
    if depth > 64 || !seen.insert(id) {
        return None;
    }
    let node = objects.get(&id)?;
    match node.name("/Type")?.as_str() {
        "Page" if depth > 0 => Some(1),
        "Pages" => {
            let stated = node.number("/Count")?;
            let mut pages = 0u32;
            let mut children = node.refs("/Kids");
            if let [id] = children.as_slice() {
                let kids = objects.get(id)?;
                if kids.dict.trim_start().starts_with('[') {
                    children = kids.refs("");
                }
            }
            if children.is_empty() {
                return None;
            }
            for kid in children {
                pages = pages.checked_add(visit(objects, kid, seen, depth + 1)?)?;
            }
            (stated == f64::from(pages)).then_some(pages)
        }
        _ => None,
    }
}

pub(in crate::library) fn pages(data: &[u8]) -> Result<u32, &'static str> {
    static ENCRYPT: LazyLock<regex::bytes::Regex> =
        LazyLock::new(|| regex::bytes::Regex::new(r"/Encrypt\s*(?:\d+\s+\d+\s+R|<<)").unwrap());
    if !data.starts_with(b"%PDF-")
        || !data[data.len().saturating_sub(1024)..]
            .windows(5)
            .any(|s| s == b"%%EOF")
    {
        return Err("invalid");
    }
    if ENCRYPT.is_match(data) {
        return Err("encrypted");
    }
    let mut objects = scan_objects(data, true);
    let mut budget = 32 * 1024 * 1024;
    let mut packed = Vec::new();
    for stream in objects
        .values()
        .filter(|o| o.name("/Type").as_deref() == Some("ObjStm"))
    {
        packed.extend(objects_in_stream(stream, &mut budget).ok_or("invalid")?);
    }
    for (id, object) in packed {
        objects.entry(id).or_insert(object);
    }
    let mut roots = objects
        .values()
        .filter(|o| o.name("/Type").as_deref() == Some("Catalog"))
        .filter_map(|o| o.refs("/Pages").first().copied());
    let id = roots.next().ok_or("invalid")?;
    if roots.any(|root| root != id) {
        return Err("invalid");
    }
    visit(&objects, id, &mut HashSet::new(), 0)
        .filter(|p| *p > 0)
        .ok_or("invalid")
}
