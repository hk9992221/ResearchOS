//! Minimal, dependency-free PDF text extraction.
//!
//! The Electron build uses `pdfjs-dist`; this module reproduces what the index
//! needs without pulling a crate: object table, page tree, FlateDecode content
//! streams, and text-showing operators. It is deliberately tolerant — a
//! malformed page yields no blocks (reported as `no_text`) instead of failing
//! the whole document.
//!
//! Text decoding follows the font's `/Encoding`: `Identity-H`,
//! `UniGB-UTF16-H` and friends are two-byte Unicode; everything else is
//! single-byte. That is why Chinese text in the A8 fixtures is extractable
//! here while `pdfjs` (no `/ToUnicode`, no Unicode CMap) produced only the
//! Latin line.

pub(super) mod upload;

use std::collections::HashMap;

use super::chunk::PdfBlock;
use super::model::Rect;

/* ------------------------------------------------------------------ inflate */

struct Bits<'a> {
    data: &'a [u8],
    position: usize,
    buffer: u32,
    count: u32,
}

impl<'a> Bits<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self {
            data,
            position: 0,
            buffer: 0,
            count: 0,
        }
    }

    fn need(&mut self, count: u32) -> Result<(), String> {
        while self.count < count {
            let byte = *self
                .data
                .get(self.position)
                .ok_or_else(|| "inflate: unexpected end of stream".to_owned())?;
            self.position += 1;
            self.buffer |= u32::from(byte) << self.count;
            self.count += 8;
        }
        Ok(())
    }

    fn bits(&mut self, count: u32) -> Result<u32, String> {
        if count == 0 {
            return Ok(0);
        }
        self.need(count)?;
        let value = self.buffer & ((1u32 << count) - 1);
        self.buffer >>= count;
        self.count -= count;
        Ok(value)
    }

    fn align(&mut self) {
        self.buffer = 0;
        self.count = 0;
    }
}

struct Huffman {
    counts: [u16; 16],
    symbols: Vec<u16>,
}

impl Huffman {
    fn new(lengths: &[u8]) -> Result<Self, String> {
        let mut counts = [0u16; 16];
        for &length in lengths {
            if length > 15 {
                return Err("inflate: code length above 15".to_owned());
            }
            counts[usize::from(length)] += 1;
        }
        counts[0] = 0;
        let mut offsets = [0u16; 16];
        for length in 1..16 {
            offsets[length] = offsets[length - 1] + counts[length - 1];
        }
        let mut symbols = vec![0u16; lengths.len()];
        for (symbol, &length) in lengths.iter().enumerate() {
            if length == 0 {
                continue;
            }
            let slot = &mut offsets[usize::from(length)];
            symbols[usize::from(*slot)] = symbol as u16;
            *slot += 1;
        }
        Ok(Self { counts, symbols })
    }

    fn decode(&self, bits: &mut Bits<'_>) -> Result<u16, String> {
        let mut code: i32 = 0;
        let mut first: i32 = 0;
        let mut index: i32 = 0;
        for length in 1..=15 {
            code |= i32::try_from(bits.bits(1)?).unwrap_or(0);
            let count = i32::from(self.counts[length]);
            if code - first < count {
                let position = index + (code - first);
                return self
                    .symbols
                    .get(position as usize)
                    .copied()
                    .ok_or_else(|| "inflate: symbol out of range".to_owned());
            }
            index += count;
            first = (first + count) << 1;
            code <<= 1;
        }
        Err("inflate: no symbol for code".to_owned())
    }
}

const LENGTH_BASE: [u16; 29] = [
    3, 4, 5, 6, 7, 8, 9, 10, 11, 13, 15, 17, 19, 23, 27, 31, 35, 43, 51, 59, 67, 83, 99, 115, 131,
    163, 195, 227, 258,
];
const LENGTH_EXTRA: [u8; 29] = [
    0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3, 4, 4, 4, 4, 5, 5, 5, 5, 0,
];
const DIST_BASE: [u16; 30] = [
    1, 2, 3, 4, 5, 7, 9, 13, 17, 25, 33, 49, 65, 97, 129, 193, 257, 385, 513, 769, 1025, 1537,
    2049, 3073, 4097, 6145, 8193, 12289, 16385, 24577,
];
const DIST_EXTRA: [u8; 30] = [
    0, 0, 0, 0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 6, 7, 7, 8, 8, 9, 9, 10, 10, 11, 11, 12, 12, 13,
    13,
];
const CLEN_ORDER: [usize; 19] = [
    16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15,
];

/// Largest stream this decoder will produce; guards against decompression bombs.
pub const MAX_INFLATED: usize = 16 * 1024 * 1024;

fn inflate_block(
    bits: &mut Bits<'_>,
    out: &mut Vec<u8>,
    literal: &Huffman,
    distance: &Huffman,
) -> Result<(), String> {
    loop {
        let symbol = literal.decode(bits)?;
        if symbol < 256 {
            out.push(symbol as u8);
        } else if symbol == 256 {
            return Ok(());
        } else {
            let length_index = usize::from(symbol - 257);
            if length_index >= LENGTH_BASE.len() {
                return Err("inflate: bad length symbol".to_owned());
            }
            let extra = bits.bits(u32::from(LENGTH_EXTRA[length_index]))?;
            let length = usize::from(LENGTH_BASE[length_index]) + extra as usize;
            let dist_symbol = distance.decode(bits)? as usize;
            if dist_symbol >= DIST_BASE.len() {
                return Err("inflate: bad distance symbol".to_owned());
            }
            let dist_extra = bits.bits(u32::from(DIST_EXTRA[dist_symbol]))?;
            let distance_back = usize::from(DIST_BASE[dist_symbol]) + dist_extra as usize;
            if distance_back == 0 || distance_back > out.len() {
                return Err("inflate: distance past output start".to_owned());
            }
            let start = out.len() - distance_back;
            for index in 0..length {
                let byte = out[start + index];
                out.push(byte);
            }
        }
        if out.len() > MAX_INFLATED {
            return Err("inflate: output exceeds the limit".to_owned());
        }
    }
}

fn fixed_tables() -> Result<(Huffman, Huffman), String> {
    let mut literal_lengths = [0u8; 288];
    for (index, slot) in literal_lengths.iter_mut().enumerate() {
        *slot = match index {
            0..=143 => 8,
            144..=255 => 9,
            256..=279 => 7,
            _ => 8,
        };
    }
    let distance_lengths = [5u8; 32];
    Ok((
        Huffman::new(&literal_lengths)?,
        Huffman::new(&distance_lengths)?,
    ))
}

fn dynamic_tables(bits: &mut Bits<'_>) -> Result<(Huffman, Huffman), String> {
    let literal_count = bits.bits(5)? as usize + 257;
    let distance_count = bits.bits(5)? as usize + 1;
    let code_count = bits.bits(4)? as usize + 4;
    if literal_count > 288 || distance_count > 32 {
        return Err("inflate: bad table sizes".to_owned());
    }
    let mut code_lengths = [0u8; 19];
    for &slot in CLEN_ORDER.iter().take(code_count) {
        code_lengths[slot] = bits.bits(3)? as u8;
    }
    let code_table = Huffman::new(&code_lengths)?;

    let mut lengths = vec![0u8; literal_count + distance_count];
    let mut index = 0usize;
    while index < lengths.len() {
        let symbol = code_table.decode(bits)?;
        match symbol {
            0..=15 => {
                lengths[index] = symbol as u8;
                index += 1;
            }
            16 => {
                if index == 0 {
                    return Err("inflate: repeat with no previous length".to_owned());
                }
                let previous = lengths[index - 1];
                let repeat = 3 + bits.bits(2)? as usize;
                for _ in 0..repeat {
                    if index >= lengths.len() {
                        return Err("inflate: repeat overrun".to_owned());
                    }
                    lengths[index] = previous;
                    index += 1;
                }
            }
            17 | 18 => {
                let repeat = if symbol == 17 {
                    3 + bits.bits(3)? as usize
                } else {
                    11 + bits.bits(7)? as usize
                };
                for _ in 0..repeat {
                    if index >= lengths.len() {
                        return Err("inflate: zero repeat overrun".to_owned());
                    }
                    lengths[index] = 0;
                    index += 1;
                }
            }
            _ => return Err("inflate: bad code-length symbol".to_owned()),
        }
    }
    let literal = Huffman::new(&lengths[..literal_count])?;
    let distance = Huffman::new(&lengths[literal_count..])?;
    Ok((literal, distance))
}

/// Raw DEFLATE (RFC 1951) into `out`.
pub fn inflate_raw(data: &[u8], out: &mut Vec<u8>) -> Result<(), String> {
    let mut bits = Bits::new(data);
    loop {
        let last = bits.bits(1)? == 1;
        match bits.bits(2)? {
            0 => {
                bits.align();
                let start = bits.position;
                let header = data
                    .get(start..start + 4)
                    .ok_or_else(|| "inflate: truncated stored block".to_owned())?;
                let length = u16::from_le_bytes([header[0], header[1]]) as usize;
                let verify = u16::from_le_bytes([header[2], header[3]]) as usize;
                if length != (!verify & 0xFFFF) {
                    return Err("inflate: stored block length mismatch".to_owned());
                }
                let from = start + 4;
                let to = from + length;
                let bytes = data
                    .get(from..to)
                    .ok_or_else(|| "inflate: truncated stored block data".to_owned())?;
                out.extend_from_slice(bytes);
                bits.position = to;
                bits.align();
            }
            1 => {
                let (literal, distance) = fixed_tables()?;
                inflate_block(&mut bits, out, &literal, &distance)?;
            }
            2 => {
                let (literal, distance) = dynamic_tables(&mut bits)?;
                inflate_block(&mut bits, out, &literal, &distance)?;
            }
            _ => return Err("inflate: reserved block type".to_owned()),
        }
        if last {
            return Ok(());
        }
    }
}

/// `zlib` (RFC 1950) wrapper around [`inflate_raw`]; the Adler-32 trailer is not
/// checked because PDF producers routinely write zeroed checksums.
pub fn inflate_zlib(data: &[u8]) -> Result<Vec<u8>, String> {
    if data.len() < 2 {
        return Err("inflate: zlib header missing".to_owned());
    }
    let header = (u16::from(data[0]) << 8) | u16::from(data[1]);
    if header % 31 != 0 {
        return Err("inflate: bad zlib header".to_owned());
    }
    if u16::from(data[0]) & 0x0F != 8 {
        return Err("inflate: unsupported zlib method".to_owned());
    }
    let mut out = Vec::new();
    inflate_raw(&data[2..], &mut out)?;
    Ok(out)
}

/* --------------------------------------------------------------- pdf objects */

#[derive(Debug, Clone)]
struct PdfObject {
    dict: String,
    stream: Option<Vec<u8>>,
}

impl PdfObject {
    fn has(&self, needle: &str) -> bool {
        self.dict.contains(needle)
    }

    fn name(&self, key: &str) -> Option<String> {
        use hayro_syntax::{
            object::{dict::Dict, MaybeRef, Name},
            reader::{Reader, ReaderExt},
        };

        // A page's inline resources can contain hundreds of /Type entries
        // before its own /Type /Page. Only inspect the outer dictionary.
        let mut reader = Reader::new(self.dict.as_bytes());
        reader.skip_white_spaces_and_comments();
        let dict = reader.read_without_context::<Dict>()?;
        match dict.get_raw::<Name>(key.strip_prefix('/')?)? {
            MaybeRef::NotRef(name) => Some(name.as_str().to_owned()),
            MaybeRef::Ref(_) => None,
        }
    }

    /// `/Key 12 0 R` or `/Key [1 0 R 2 0 R]` – returns every reference.
    fn refs(&self, key: &str) -> Vec<u32> {
        let mut out = Vec::new();
        let Some(at) = self.dict.find(key) else {
            return out;
        };
        let rest = self.dict[at + key.len()..].trim_start();
        // A later dictionary key may refer to a font or resource, not a page stream.
        let end = if rest.starts_with('[') {
            rest.find(']').unwrap_or(rest.len())
        } else if matches!(key, "/Contents" | "/Pages") {
            rest.find('/').unwrap_or(rest.len())
        } else {
            rest.find(">>").unwrap_or(rest.len())
        };
        let tokens = tokenize(&rest[..end]);
        let mut index = 0usize;
        while index + 2 < tokens.len() {
            let number = tokens[index].parse::<u32>();
            let generation = tokens[index + 1].parse::<u32>();
            if let (Ok(number), Ok(_generation)) = (number, generation) {
                if tokens[index + 2] == "R" {
                    out.push(number);
                    index += 3;
                    continue;
                }
            }
            index += 1;
        }
        out
    }

    fn number(&self, key: &str) -> Option<f64> {
        let at = self.dict.find(key)?;
        let rest = self.dict[at + key.len()..].trim_start();
        let end = rest
            .find(|c: char| !(c.is_ascii_digit() || c == '-' || c == '+' || c == '.'))
            .unwrap_or(rest.len());
        rest[..end].parse().ok()
    }
}

/// Whitespace- and delimiter-separated tokens of a PDF dictionary slice.
fn tokenize(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut current = String::new();
    for c in text.chars() {
        if c.is_whitespace() || matches!(c, '/' | '[' | ']' | '<' | '>' | '(' | ')' | '{' | '}') {
            if !current.is_empty() {
                out.push(std::mem::take(&mut current));
            }
            continue;
        }
        current.push(c);
    }
    if !current.is_empty() {
        out.push(current);
    }
    out
}

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || haystack.len() < needle.len() {
        return None;
    }
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

fn as_number(bytes: &[u8]) -> Option<u32> {
    let text = std::str::from_utf8(bytes).ok()?;
    if text.is_empty() || !text.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    text.parse().ok()
}

/// `/Length 1891` — a direct length only; indirect lengths fall back to scanning
/// for `endstream`.
fn direct_stream_length(dict: &str) -> Option<usize> {
    let at = dict.find("/Length")?;
    let rest = dict[at + "/Length".len()..].trim_start();
    let end = rest
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(rest.len());
    // A reference such as /Length 6 0 R is not a six-byte stream.
    let mut tail = rest[end..].split_whitespace();
    if tail
        .next()
        .is_some_and(|value| value.parse::<u32>().is_ok())
        && tail
            .next()
            .is_some_and(|value| value == "R" || value.starts_with("R>") || value.starts_with("R/"))
    {
        return None;
    }
    rest[..end].parse().ok()
}

fn find_objects(data: &[u8]) -> HashMap<u32, PdfObject> {
    scan_objects(data, false)
}

fn scan_objects(data: &[u8], page_tree_only: bool) -> HashMap<u32, PdfObject> {
    let mut objects = HashMap::new();
    let mut index = 0usize;
    while index + 3 <= data.len() {
        if &data[index..index + 3] != b"obj" {
            index += 1;
            continue;
        }
        // Walk back over the generation number, whitespace and object number.
        if index == 0 || !data[index - 1].is_ascii_whitespace() {
            index += 3;
            continue;
        }
        let mut cursor = index - 1;
        while cursor > 0 && data[cursor].is_ascii_whitespace() {
            cursor -= 1;
        }
        let generation_end = cursor + 1;
        while cursor > 0 && data[cursor].is_ascii_digit() {
            cursor -= 1;
        }
        let generation_start = cursor + 1;
        while cursor > 0 && data[cursor].is_ascii_whitespace() {
            cursor -= 1;
        }
        let number_end = cursor + 1;
        while cursor > 0 && data[cursor].is_ascii_digit() {
            cursor -= 1;
        }
        let number_start = cursor + 1;
        let Some(number) = as_number(&data[number_start..number_end]) else {
            index += 3;
            continue;
        };
        if as_number(&data[generation_start..generation_end]).is_none() {
            index += 3;
            continue;
        }
        let body_start = index + 3;
        let end = find_subslice(&data[body_start..], b"endobj")
            .map_or(data.len(), |offset| body_start + offset);
        let body = &data[body_start..end];
        let (dict, stream) = match find_subslice(body, b"stream") {
            Some(at) => {
                let dict = String::from_utf8_lossy(&body[..at]).into_owned();
                // Preflight only needs object streams. Avoid copying the PDF's
                // images, fonts and page content into a second large buffer.
                if page_tree_only && !dict.contains("/ObjStm") {
                    index = end + b"endobj".len();
                    continue;
                }
                let mut from = at + b"stream".len();
                if body.get(from) == Some(&b'\r') {
                    from += 1;
                }
                if body.get(from) == Some(&b'\n') {
                    from += 1;
                }
                let scan_end = find_subslice(&body[from..], b"endstream")
                    .map_or(body.len(), |offset| from + offset);
                let declared = direct_stream_length(&dict)
                    .filter(|length| *length > 0 && *length <= body.len().saturating_sub(from));
                let to = declared.map_or(scan_end, |length| from + length);
                let mut stop = to;
                if declared.is_none() {
                    while stop > from && matches!(body[stop - 1], b'\n' | b'\r') {
                        stop -= 1;
                    }
                }
                (dict, Some(body[from..stop].to_vec()))
            }
            None => (String::from_utf8_lossy(body).into_owned(), None),
        };
        objects.insert(number, PdfObject { dict, stream });
        // Skip the body so `obj` inside a compressed stream is never parsed.
        index = (end + b"endobj".len()).max(index + 3);
    }
    objects
}

/* ------------------------------------------------------------------- pages */

#[derive(Debug, Clone)]
struct TextItem {
    x: f64,
    y: f64,
    text: String,
}

/// Two-byte (UTF-16BE) fonts are flagged here.
fn font_is_two_byte(object: &PdfObject) -> bool {
    object
        .name("/Encoding")
        .map(|encoding| {
            let encoding = encoding.to_ascii_lowercase();
            encoding.contains("identity") || encoding.contains("utf16")
        })
        .unwrap_or(false)
}

fn decode_hex_text(hex: &str) -> String {
    let digits: Vec<u8> = hex
        .bytes()
        .filter(|byte| byte.is_ascii_hexdigit())
        .map(|byte| match byte {
            b'0'..=b'9' => byte - b'0',
            b'a'..=b'f' => byte - b'a' + 10,
            _ => byte - b'A' + 10,
        })
        .collect();
    let mut bytes = Vec::with_capacity(digits.len() / 2);
    for pair in digits.chunks(2) {
        if pair.len() == 2 {
            bytes.push((pair[0] << 4) | pair[1]);
        }
    }
    String::from_utf8(bytes).unwrap_or_default()
}

fn decode_two_byte(hex: &str) -> String {
    let digits: Vec<u8> = hex
        .bytes()
        .filter(|byte| byte.is_ascii_hexdigit())
        .map(|byte| match byte {
            b'0'..=b'9' => byte - b'0',
            b'a'..=b'f' => byte - b'a' + 10,
            _ => byte - b'A' + 10,
        })
        .collect();
    let mut units = Vec::new();
    for pair in digits.chunks(4) {
        if pair.len() < 4 {
            continue;
        }
        let code = (u16::from(pair[0]) << 12)
            | (u16::from(pair[1]) << 8)
            | (u16::from(pair[2]) << 4)
            | u16::from(pair[3]);
        units.push(code);
    }
    String::from_utf16_lossy(&units)
}

fn decode_literal_text(raw: &str) -> String {
    let mut out = String::new();
    let mut chars = raw.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('n') => out.push('\n'),
            Some('r') => out.push('\r'),
            Some('t') => out.push('\t'),
            Some('b') => out.push('\u{8}'),
            Some('f') => out.push('\u{c}'),
            Some('(') => out.push('('),
            Some(')') => out.push(')'),
            Some('\\') => out.push('\\'),
            Some(digit @ '0'..='7') => {
                let mut value = u32::from(digit) - u32::from('0');
                for _ in 0..2 {
                    match chars.clone().next() {
                        Some(next @ '0'..='7') => {
                            value = value * 8 + (u32::from(next) - u32::from('0'));
                            chars.next();
                        }
                        _ => break,
                    }
                }
                if let Some(c) = char::from_u32(value) {
                    out.push(c);
                }
            }
            Some(other) => out.push(other),
            None => break,
        }
    }
    out
}

/// Decodes a string operand for the active font.
fn decode_show_operand(operand: &str, two_byte: bool) -> String {
    let operand = operand.trim();
    if let Some(hex) = operand.strip_prefix('<').and_then(|v| v.strip_suffix('>')) {
        return if two_byte {
            decode_two_byte(hex)
        } else {
            decode_hex_text(hex)
        };
    }
    if let Some(literal) = operand.strip_prefix('(').and_then(|v| v.strip_suffix(')')) {
        if two_byte {
            let bytes = literal.as_bytes();
            let units = bytes
                .chunks_exact(2)
                .map(|pair| u16::from_be_bytes([pair[0], pair[1]]))
                .collect::<Vec<_>>();
            return String::from_utf16_lossy(&units);
        }
        return decode_literal_text(literal);
    }
    String::new()
}

/// Splits a content stream into text items with approximate device positions.
fn page_text_items(content: &str, two_byte_fonts: &[String]) -> Vec<TextItem> {
    let mut items = Vec::new();
    let mut operands: Vec<String> = Vec::new();
    let mut two_byte = false;
    let mut x = 0.0f64;
    let mut y = 0.0f64;
    let mut leading = 0.0f64;
    let mut chars = content.char_indices().peekable();

    let read_string =
        |chars: &mut std::iter::Peekable<std::str::CharIndices<'_>>, open: char| -> String {
            let close = if open == '(' { ')' } else { '>' };
            let mut depth = 0usize;
            let mut out = String::new();
            out.push(open);
            while let Some((_, c)) = chars.next() {
                out.push(c);
                if c == '\\' {
                    if let Some((_, escaped)) = chars.next() {
                        out.push(escaped);
                    }
                    continue;
                }
                if open == '(' {
                    if c == '(' {
                        depth += 1;
                    } else if c == close {
                        if depth == 0 {
                            break;
                        }
                        depth -= 1;
                    }
                } else if c == close {
                    break;
                }
            }
            out
        };

    while let Some((_, c)) = chars.next() {
        match c {
            '%' => {
                while let Some((_, next)) = chars.peek() {
                    if *next == '\n' || *next == '\r' {
                        break;
                    }
                    chars.next();
                }
            }
            '(' | '<' => {
                operands.push(read_string(&mut chars, c));
            }
            '[' | ']' => {}
            '/' => {
                let mut name = String::from("/");
                while let Some((_, next)) = chars.peek() {
                    if next.is_whitespace()
                        || matches!(next, '/' | '[' | ']' | '<' | '>' | '(' | ')')
                    {
                        break;
                    }
                    name.push(*next);
                    chars.next();
                }
                operands.push(name);
            }
            c if c.is_whitespace() => {}
            _ => {
                let mut token = String::new();
                token.push(c);
                while let Some((_, next)) = chars.peek() {
                    if next.is_whitespace()
                        || matches!(next, '/' | '[' | ']' | '<' | '>' | '(' | ')')
                    {
                        break;
                    }
                    token.push(*next);
                    chars.next();
                }
                let numeric = token.parse::<f64>().is_ok();
                if numeric {
                    operands.push(token);
                    continue;
                }
                match token.as_str() {
                    "Tf" => {
                        if let Some(name) = operands.iter().rev().nth(1) {
                            two_byte = two_byte_fonts.iter().any(|font| font == name);
                        }
                    }
                    "Tm" => {
                        let numbers: Vec<f64> = operands
                            .iter()
                            .filter_map(|value| value.parse::<f64>().ok())
                            .collect();
                        if numbers.len() >= 6 {
                            let tail = &numbers[numbers.len() - 6..];
                            x = tail[4];
                            y = tail[5];
                        }
                    }
                    "Td" | "TD" => {
                        let numbers: Vec<f64> = operands
                            .iter()
                            .filter_map(|value| value.parse::<f64>().ok())
                            .collect();
                        if numbers.len() >= 2 {
                            let tail = &numbers[numbers.len() - 2..];
                            x += tail[0];
                            y += tail[1];
                            if token == "TD" {
                                leading = -tail[1];
                            }
                        }
                    }
                    "TL" => {
                        if let Some(value) = operands.last().and_then(|v| v.parse::<f64>().ok()) {
                            leading = value;
                        }
                    }
                    "T*" => {
                        y -= leading.max(12.0);
                    }
                    "Tj" => {
                        if let Some(operand) = operands.last() {
                            let text = decode_show_operand(operand, two_byte);
                            if !text.trim().is_empty() {
                                items.push(TextItem { x, y, text });
                            }
                        }
                    }
                    "TJ" => {
                        let mut text = String::new();
                        for operand in &operands {
                            if operand.starts_with('(') || operand.starts_with('<') {
                                text.push_str(&decode_show_operand(operand, two_byte));
                            }
                        }
                        if !text.trim().is_empty() {
                            items.push(TextItem { x, y, text });
                        }
                    }
                    _ => {}
                }
                operands.clear();
            }
        }
    }
    items
}

fn composite_content(objects: &HashMap<u32, PdfObject>, page: &PdfObject) -> Option<String> {
    let refs = page.refs("/Contents");
    if refs.is_empty() {
        return None;
    }
    let mut out = String::new();
    for reference in refs {
        let object = objects.get(&reference)?;
        let stream = object.stream.as_ref()?;
        let decoded = if object.has("/FlateDecode") {
            match inflate_zlib(stream) {
                Ok(bytes) => bytes,
                Err(_) => return None,
            }
        } else {
            stream.clone()
        };
        out.push_str(&String::from_utf8_lossy(&decoded));
        out.push('\n');
    }
    Some(out)
}

fn page_two_byte_fonts(objects: &HashMap<u32, PdfObject>, page: &PdfObject) -> Vec<String> {
    let mut names = Vec::new();
    let mut resources = page.refs("/Resources");
    if resources.is_empty() {
        // Inherited /Resources sits on the /Pages node; search every object.
        for object in objects.values() {
            if object.has("/Font") {
                resources.extend(object.refs("/Font"));
            }
        }
    }
    // Inline page resources contain the font bindings themselves. Follow
    // indirect resources as well, without treating font numbers as names.
    let inline = page
        .dict
        .split_once("/Resources")
        .is_some_and(|(_, dict)| dict.trim_start().starts_with("<<"));
    let dictionaries = inline
        .then_some(page)
        .into_iter()
        .chain(resources.iter().filter_map(|id| objects.get(id)));
    for object in dictionaries {
        let region_start = object.dict.find("/Font").unwrap_or(0);
        let region = &object.dict[region_start..];
        let region = &region[..region.find(">>").map_or(region.len(), |v| v)];
        let chars: Vec<char> = region.chars().collect();
        let mut index = 0usize;
        while index < chars.len() {
            if chars[index] == '/' {
                let start = index + 1;
                let mut end = start;
                while end < chars.len()
                    && (chars[end].is_ascii_alphanumeric()
                        || matches!(chars[end], '-' | '_' | '+' | '.'))
                {
                    end += 1;
                }
                let name: String = chars[start..end].iter().collect();
                let mut probe = end;
                while probe < chars.len() && chars[probe].is_whitespace() {
                    probe += 1;
                }
                let mut digits_end = probe;
                while digits_end < chars.len() && chars[digits_end].is_ascii_digit() {
                    digits_end += 1;
                }
                if digits_end > probe {
                    let number: String = chars[probe..digits_end].iter().collect();
                    if let Ok(number) = number.parse::<u32>() {
                        if let Some(font) = objects.get(&number) {
                            if font_is_two_byte(font) {
                                names.push(format!("/{name}"));
                            }
                        }
                    }
                }
                index = end.max(index + 1);
                continue;
            }
            index += 1;
        }
    }
    names
}

/// A parsed document: page count plus text blocks in reading order.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ParsedPdf {
    pub page_count: u32,
    pub blocks: Vec<PdfBlock>,
}

impl ParsedPdf {
    pub fn text(&self) -> String {
        let mut out = String::new();
        for block in &self.blocks {
            out.push_str(&block.text);
            out.push('\n');
        }
        out
    }
}

/// Counts pages without extracting text (`/Type /Pages /Count`).
pub fn page_count(data: &[u8]) -> u32 {
    count_pages(&find_objects(data))
}
fn count_pages(objects: &HashMap<u32, PdfObject>) -> u32 {
    objects
        .values()
        .filter(|object| object.name("/Type").as_deref() == Some("Pages"))
        .filter_map(|object| object.number("/Count"))
        .map(|value| value as u32)
        .max()
        .unwrap_or_else(|| {
            objects
                .values()
                .filter(|object| object.name("/Type").as_deref() == Some("Page"))
                .count() as u32
        })
}

fn page_order(objects: &HashMap<u32, PdfObject>) -> Vec<u32> {
    let mut root = None;
    for (number, object) in objects {
        if object.name("/Type").as_deref() == Some("Catalog") {
            let pages = object.refs("/Pages");
            if let Some(first) = pages.first() {
                root = Some(*first);
            }
            if root.is_some() {
                break;
            }
            let _ = number;
        }
    }
    let Some(root) = root else {
        let mut pages: Vec<u32> = objects
            .iter()
            .filter(|(_, object)| object.name("/Type").as_deref() == Some("Page"))
            .map(|(number, _)| *number)
            .collect();
        pages.sort_unstable();
        return pages;
    };
    let mut out = Vec::new();
    let mut stack = vec![root];
    let mut guard = 0usize;
    while let Some(number) = stack.pop() {
        guard += 1;
        if guard > 10_000 {
            break;
        }
        let Some(object) = objects.get(&number) else {
            continue;
        };
        if object.name("/Type").as_deref() == Some("Page") {
            out.push(number);
            continue;
        }
        let kids = object.refs("/Kids");
        for kid in kids.into_iter().rev() {
            stack.push(kid);
        }
    }
    out
}

/// Groups positioned text items into line/paragraph blocks.
fn blocks_for_page(page_no: u32, items: &[TextItem]) -> Vec<PdfBlock> {
    if items.is_empty() {
        return Vec::new();
    }
    let mut sorted: Vec<&TextItem> = items.iter().collect();
    sorted.sort_by(|left, right| {
        right
            .y
            .partial_cmp(&left.y)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then(
                left.x
                    .partial_cmp(&right.x)
                    .unwrap_or(std::cmp::Ordering::Equal),
            )
    });

    let mut lines: Vec<(f64, String)> = Vec::new();
    for item in sorted {
        match lines.last_mut() {
            Some((y, text)) if (item.y - *y).abs() <= 2.0 => {
                if !text.is_empty() && !text.ends_with(' ') {
                    text.push(' ');
                }
                text.push_str(item.text.trim());
            }
            _ => lines.push((item.y, item.text.trim().to_owned())),
        }
    }

    let gaps: Vec<f64> = lines
        .windows(2)
        .map(|pair| (pair[0].0 - pair[1].0).abs())
        .filter(|gap| *gap > 0.0)
        .collect();
    let mut median = 12.0f64;
    if !gaps.is_empty() {
        let mut sorted_gaps = gaps.clone();
        sorted_gaps
            .sort_by(|left, right| left.partial_cmp(right).unwrap_or(std::cmp::Ordering::Equal));
        median = sorted_gaps[sorted_gaps.len() / 2];
    }
    let threshold = (median * 1.8).max(12.0);

    let mut blocks: Vec<PdfBlock> = Vec::new();
    let mut current = String::new();
    let mut previous_y: Option<f64> = None;
    for (y, text) in &lines {
        if let Some(previous) = previous_y {
            if (previous - y).abs() > threshold && !current.is_empty() {
                push_block(page_no, &mut blocks, &current);
                current.clear();
            }
        }
        if !current.is_empty() {
            current.push('\n');
        }
        current.push_str(text);
        previous_y = Some(*y);
    }
    if !current.is_empty() {
        push_block(page_no, &mut blocks, &current);
    }
    blocks
}

fn push_block(page_no: u32, blocks: &mut Vec<PdfBlock>, text: &str) {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return;
    }
    let runes = trimmed.chars().count() as u32;
    let block_no = blocks.len() as u32;
    blocks.push(PdfBlock {
        page_no,
        block_no,
        text: trimmed.to_owned(),
        char_start: 0,
        char_end: runes,
        rects: None,
    });
}

/// Preserve display order and distinguish a failed stream from a valid blank page.
/// Synthetic line breaks between text runs never occupy a selection offset.
pub(crate) struct ReaderPage {
    pub number: u32,
    pub lines: Option<Vec<String>>,
}
pub(crate) fn reader_pages(
    data: &[u8],
    start: u32,
    count: u32,
) -> Result<(u32, Vec<ReaderPage>), String> {
    if !data.starts_with(b"%PDF-") {
        return Err("not a PDF file".into());
    }
    let objects = find_objects(data);
    if objects.is_empty() {
        return Err("no readable objects".into());
    }
    let order = page_order(&objects);
    let total = count_pages(&objects).max(order.len() as u32);
    let mut pages = Vec::new();
    let end = start.saturating_add(count).min(total.saturating_add(1));
    for number in start..end {
        let lines = order
            .get(number.saturating_sub(1) as usize)
            .and_then(|id| objects.get(id))
            .and_then(|page| {
                if !page.has("/Contents") {
                    return Some(Vec::new());
                }
                let content = composite_content(&objects, page)?;
                let fonts = page_two_byte_fonts(&objects, page);
                let mut previous_y = None::<f64>;
                let mut lines = Vec::<String>::new();
                for item in page_text_items(&content, &fonts) {
                    if previous_y.is_some_and(|y| (y - item.y).abs() <= 2.) {
                        if let Some(line) = lines.last_mut() {
                            line.push_str(&item.text);
                        }
                    } else {
                        lines.push(item.text);
                    }
                    previous_y = Some(item.y);
                }
                Some(lines)
            });
        pages.push(ReaderPage { number, lines });
    }
    Ok((total, pages))
}

/// Extracts text blocks from a PDF. `Err` means "not a PDF this build can read".
pub fn parse(data: &[u8]) -> Result<ParsedPdf, String> {
    if !data.starts_with(b"%PDF-") {
        return Err("not a PDF file".to_owned());
    }
    let objects = find_objects(data);
    if objects.is_empty() {
        return Err("no readable objects".to_owned());
    }
    let pages = page_order(&objects);
    let mut blocks = Vec::new();
    let page_count = count_pages(&objects).max(pages.len() as u32);
    for (index, number) in pages.iter().enumerate() {
        let Some(page) = objects.get(number) else {
            continue;
        };
        let page_no = index as u32 + 1;
        let Some(content) = composite_content(&objects, page) else {
            continue;
        };
        let fonts = page_two_byte_fonts(&objects, page);
        let items = page_text_items(&content, &fonts);
        blocks.extend(blocks_for_page(page_no, &items));
    }
    Ok(ParsedPdf { page_count, blocks })
}

/// Page rectangles are not extracted by this build; `rects` stays `None`.
pub fn no_rects() -> Option<Vec<Rect>> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inflate_decodes_stored_and_fixed_blocks() {
        // zlib.compress(b"hello hello hello", 9): RFC 1950 header + one fixed
        // Huffman block + Adler-32 trailer.
        let raw: [u8; 16] = [
            0x78, 0xda, 0xcb, 0x48, 0xcd, 0xc9, 0xc9, 0x57, 0xc8, 0x40, 0x90, 0x00, 0x3a, 0x2e,
            0x06, 0x7d,
        ];
        assert_eq!(
            inflate_zlib(&raw).expect("valid zlib stream"),
            b"hello hello hello"
        );
        // A header with no deflate body is a broken stream, not an empty one.
        assert!(inflate_zlib(&raw[..2]).is_err());
        assert!(inflate_zlib(&[0x00, 0x00]).is_err());
    }

    #[test]
    fn hex_text_decodes_utf16be_pairs() {
        assert_eq!(decode_two_byte("7b2c4e007ae0"), "第一章");
        assert_eq!(decode_hex_text("4142"), "AB");
    }
}
