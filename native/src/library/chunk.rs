//! Chunking, token estimation and text helpers.
//!
//! A line-by-line port of `packages/core/src/modules/search/chunk.ts`: the
//! offsets it writes into `locator_json` are what the reader jumps to, so the
//! arithmetic (rune offsets, 500-token cap, 180-rune overlap) has to match.

use crate::storage::sha256;

use super::model::{Chunk, Locator, Rect};

pub const MARKDOWN_MAX_TOKENS: u32 = 500;
pub const MARKDOWN_OVERLAP_TOKENS: u32 = 50;
pub const PDF_MAX_TOKENS: u32 = 500;
pub const SPLIT_WINDOW: usize = 1800;
pub const SPLIT_OVERLAP: usize = 180;

pub fn hash_text(text: &str) -> String {
    sha256::hex_digest(text.as_bytes())
}

pub fn chunk_id(doc_id: &str, ordinal: u32) -> String {
    format!("{doc_id}#{ordinal}")
}

/// `\p{Script=Han|Hiragana|Katakana|Hangul}` approximated by code-point ranges.
pub fn is_cjk(c: char) -> bool {
    matches!(u32::from(c),
        0x3400..=0x4DBF
        | 0x4E00..=0x9FFF
        | 0xF900..=0xFAFF
        | 0x20000..=0x2FA1F
        | 0x3040..=0x309F
        | 0x30A0..=0x30FF
        | 0x31F0..=0x31FF
        | 0x1100..=0x11FF
        | 0x3130..=0x318F
        | 0xAC00..=0xD7AF
    )
}

fn is_space(c: char) -> bool {
    c.is_whitespace()
}

/// One token per CJK rune, one per four other non-space runes.
pub fn estimate_tokens(text: &str) -> u32 {
    let mut cjk = 0u32;
    let mut other = 0u32;
    for c in text.chars() {
        if is_cjk(c) {
            cjk += 1;
        } else if !is_space(c) {
            other += 1;
        }
    }
    cjk + other.div_ceil(4)
}

#[derive(Debug, Clone)]
pub struct MarkdownSegment {
    pub start: usize,
    pub end: usize,
    pub text: String,
    pub heading: String,
    pub block: u32,
}

fn heading_path(headings: &[String; 6]) -> String {
    headings
        .iter()
        .filter(|value| !value.is_empty())
        .map(String::as_str)
        .collect::<Vec<_>>()
        .join(" > ")
}

/// `(level, rest)` where level 0 means "not a heading".
fn parse_heading_level(trimmed: &str) -> (usize, &str) {
    let bytes = trimmed.as_bytes();
    let mut level = 0;
    while level < bytes.len() && bytes[level] == b'#' {
        level += 1;
    }
    if level == 0 || level > 6 {
        return (0, trimmed);
    }
    let rest = &trimmed[level..];
    match rest.chars().next() {
        Some(' ') | Some('\t') => (level, rest),
        Some(_) => (0, trimmed),
        None => (level, rest),
    }
}

fn is_heading_line(trimmed: &str) -> bool {
    parse_heading_level(trimmed).0 > 0
}

// The fence branch flushes the open paragraph and then immediately opens the
// fence paragraph, so the flush's `None` is overwritten on that path only.
#[allow(unused_assignments)]
pub fn split_markdown_segments(runes: &[char]) -> Vec<MarkdownSegment> {
    let mut segments: Vec<MarkdownSegment> = Vec::new();
    let mut headings: [String; 6] = Default::default();
    let mut line_start = 0usize;
    let mut in_fence = false;
    let mut paragraph_start: Option<usize> = None;

    let text_of = |from: usize, to: usize| -> String { runes[from..to].iter().collect() };

    macro_rules! flush_paragraph {
        ($end:expr) => {{
            if let Some(start) = paragraph_start {
                let text = text_of(start, $end).trim().to_owned();
                if !text.is_empty() {
                    let block = segments.len() as u32;
                    segments.push(MarkdownSegment {
                        start,
                        end: $end,
                        text,
                        heading: heading_path(&headings),
                        block,
                    });
                }
                paragraph_start = None;
            }
        }};
    }

    loop {
        let mut line_end = line_start;
        while line_end < runes.len() && runes[line_end] != '\n' {
            line_end += 1;
        }
        let line = text_of(line_start, line_end);
        let trimmed = line.trim();
        let fence = trimmed.starts_with("```") || trimmed.starts_with("~~~");
        if in_fence {
            if fence {
                in_fence = false;
                flush_paragraph!(line_end);
            }
        } else if fence {
            flush_paragraph!(line_start);
            in_fence = true;
            paragraph_start = Some(line_start);
        } else if trimmed.is_empty() {
            flush_paragraph!(line_start);
        } else if is_heading_line(trimmed) {
            flush_paragraph!(line_start);
            let (level, rest) = parse_heading_level(trimmed);
            headings[level - 1] = rest.trim().to_owned();
            for slot in headings.iter_mut().skip(level) {
                slot.clear();
            }
            let block = segments.len() as u32;
            segments.push(MarkdownSegment {
                start: line_start,
                end: line_end,
                text: trimmed.to_owned(),
                heading: heading_path(&headings),
                block,
            });
        } else if paragraph_start.is_none() {
            paragraph_start = Some(line_start);
        }
        if line_end >= runes.len() {
            break;
        }
        line_start = line_end + 1;
    }
    flush_paragraph!(runes.len());
    debug_assert!(
        paragraph_start.is_none(),
        "final flush clears the paragraph"
    );
    segments
}

/// About 500-token chunks with heading/paragraph boundaries and 50-token overlap.
pub fn chunk_markdown(doc_id: &str, markdown: &str) -> Vec<Chunk> {
    let runes: Vec<char> = markdown.chars().collect();
    let segments = split_markdown_segments(&runes);
    if segments.is_empty() {
        return Vec::new();
    }
    let mut chunks: Vec<Chunk> = Vec::new();
    let slice = |start: usize, end: usize| -> String { runes[start..end].iter().collect() };

    let mut index = 0usize;
    while index < segments.len() {
        let segment = &segments[index];
        if estimate_tokens(&segment.text) > MARKDOWN_MAX_TOKENS {
            let mut start = segment.start;
            while start < segment.end {
                let end = (start + SPLIT_WINDOW).min(segment.end);
                let ordinal = chunks.len() as u32;
                let text = slice(start, end).trim().to_owned();
                chunks.push(Chunk {
                    chunk_id: chunk_id(doc_id, ordinal),
                    doc_id: doc_id.to_owned(),
                    ordinal,
                    content_hash: hash_text(&text),
                    text,
                    locator: Locator {
                        block_no: Some(segment.block),
                        char_start: Some(start as u32),
                        char_end: Some(end as u32),
                        heading: Some(segment.heading.clone()).filter(|value| !value.is_empty()),
                        ..Locator::default()
                    },
                });
                if end == segment.end {
                    break;
                }
                start = end - SPLIT_OVERLAP;
            }
            index += 1;
            continue;
        }

        let mut next = index;
        let mut tokens = 0u32;
        while next < segments.len() {
            let next_segment = &segments[next];
            if next > index && next_segment.text.trim_start().starts_with('#') {
                break;
            }
            let segment_tokens = estimate_tokens(&next_segment.text);
            if next > index && tokens + segment_tokens > MARKDOWN_MAX_TOKENS {
                break;
            }
            tokens += segment_tokens;
            next += 1;
            if tokens >= MARKDOWN_MAX_TOKENS {
                break;
            }
        }
        let last_end = segments[next - 1].end;
        let start = segment.start;
        let ordinal = chunks.len() as u32;
        let text = slice(start, last_end).trim().to_owned();
        chunks.push(Chunk {
            chunk_id: chunk_id(doc_id, ordinal),
            doc_id: doc_id.to_owned(),
            ordinal,
            content_hash: hash_text(&text),
            text,
            locator: Locator {
                block_no: Some(segment.block),
                char_start: Some(start as u32),
                char_end: Some(last_end as u32),
                heading: Some(segment.heading.clone()).filter(|value| !value.is_empty()),
                ..Locator::default()
            },
        });

        let mut advance = next;
        let next_starts_heading = segments
            .get(next)
            .map(|segment| segment.text.trim_start().starts_with('#'))
            .unwrap_or(false);
        if !next_starts_heading {
            let mut overlap = 0u32;
            let mut back = next - 1;
            while back > index {
                overlap += estimate_tokens(&segments[back].text);
                if overlap >= MARKDOWN_OVERLAP_TOKENS {
                    advance = back;
                    break;
                }
                back -= 1;
            }
        }
        index = if advance <= index { index + 1 } else { advance };
    }
    chunks
}

/// One extracted PDF text block; blocks never span pages.
#[derive(Debug, Clone, PartialEq)]
pub struct PdfBlock {
    pub page_no: u32,
    pub block_no: u32,
    pub text: String,
    pub char_start: u32,
    pub char_end: u32,
    pub rects: Option<Vec<Rect>>,
}

pub fn chunk_pdf_blocks(doc_id: &str, blocks: &[PdfBlock]) -> Vec<Chunk> {
    let mut chunks = Vec::new();
    for block in blocks {
        let runes: Vec<char> = block.text.chars().collect();
        if runes.is_empty() {
            continue;
        }
        if estimate_tokens(&block.text) <= PDF_MAX_TOKENS {
            push_pdf_chunk(doc_id, &mut chunks, &block.text, block, 0, runes.len());
            continue;
        }
        let mut start = 0usize;
        while start < runes.len() {
            let end = (start + SPLIT_WINDOW).min(runes.len());
            let text: String = runes[start..end].iter().collect();
            push_pdf_chunk(doc_id, &mut chunks, &text, block, start, end);
            if end == runes.len() {
                break;
            }
            start = end - SPLIT_OVERLAP;
        }
    }
    chunks
}

fn push_pdf_chunk(
    doc_id: &str,
    chunks: &mut Vec<Chunk>,
    text: &str,
    block: &PdfBlock,
    start: usize,
    end: usize,
) {
    let ordinal = chunks.len() as u32;
    chunks.push(Chunk {
        chunk_id: chunk_id(doc_id, ordinal),
        doc_id: doc_id.to_owned(),
        ordinal,
        text: text.trim().to_owned(),
        content_hash: hash_text(text),
        locator: Locator {
            page_no: Some(block.page_no),
            block_no: Some(block.block_no),
            char_start: Some(block.char_start + start as u32),
            char_end: Some(block.char_start + end as u32),
            rects: block.rects.clone(),
            ..Locator::default()
        },
    });
}

/// Lowercases rune by rune, preserving offsets for highlight lookup.
pub fn fold_runes(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        for lower in c.to_lowercase() {
            out.push(lower);
        }
    }
    out
}

pub fn truncate_runes(text: &str, length: usize) -> String {
    let trimmed = text.trim();
    let runes: Vec<char> = trimmed.chars().collect();
    if runes.len() <= length {
        return trimmed.to_owned();
    }
    let mut out: String = runes[..length].iter().collect();
    out.push('…');
    out
}

pub fn join_chunk_text(chunks: &[Chunk]) -> String {
    let mut out = String::new();
    for chunk in chunks {
        out.push_str(&chunk.text);
        out.push('\n');
    }
    out
}

/// Splits a search query into trigram-eligible terms (`[^\p{L}\p{N}]+`).
pub fn fts_tokens(text: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut field = String::new();
    let mut push = |field: &mut String| {
        if field.chars().count() >= 3 {
            let lower = field.to_lowercase();
            if !out.iter().any(|seen| seen == &lower) {
                out.push(lower);
            }
        }
        field.clear();
    };
    for c in text.chars() {
        if c.is_alphanumeric() {
            field.push(c);
        } else {
            push(&mut field);
        }
    }
    push(&mut field);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tokens_follow_cjk_and_latin_rules() {
        assert_eq!(estimate_tokens("量子"), 2);
        assert_eq!(estimate_tokens("abcd"), 1);
        assert_eq!(estimate_tokens("abcdefgh"), 2);
        assert_eq!(estimate_tokens("ab cd"), 1);
    }

    #[test]
    fn markdown_chunks_keep_heading_paths_and_offsets() {
        let body = "---\nid: x\n---\n\n# 标题\n\n第一段。\n\n## 小节\n\n第二段。\n";
        let chunks = chunk_markdown("note:1", body);
        assert_eq!(chunks.len(), 3);
        assert_eq!(chunks[0].locator.heading, None);
        assert_eq!(chunks[0].text, "---\nid: x\n---");
        assert_eq!(chunks[0].locator.block_no, Some(0));
        assert_eq!(chunks[1].locator.heading.as_deref(), Some("标题"));
        assert_eq!(chunks[1].text, "# 标题\n\n第一段。");
        assert_eq!(chunks[1].locator.char_start, Some(15));
        assert_eq!(chunks[1].locator.char_end, Some(26));
        assert_eq!(chunks[1].content_hash, hash_text("# 标题\n\n第一段。"));
        assert_eq!(chunks[2].locator.heading.as_deref(), Some("标题 > 小节"));
        assert_eq!(chunks[2].locator.char_start, Some(27));
        assert_eq!(chunks[2].locator.char_end, Some(39));
    }

    #[test]
    fn long_paragraphs_split_with_overlap() {
        let body = "字".repeat(2000);
        let chunks = chunk_markdown("note:2", &body);
        assert_eq!(chunks.len(), 2);
        assert_eq!(chunks[0].text.chars().count(), 1800);
        assert_eq!(chunks[0].locator.char_start, Some(0));
        assert_eq!(chunks[1].locator.char_start, Some(1620));
        assert_eq!(chunks[1].locator.char_end, Some(2000));
    }

    #[test]
    fn fts_tokens_keep_terms_at_three_runes_and_drop_short_ones() {
        assert_eq!(
            fts_tokens("sparse attention 量子"),
            vec!["sparse", "attention"]
        );
        assert_eq!(fts_tokens("ab abcd ABCD"), vec!["abcd"]);
    }
}
