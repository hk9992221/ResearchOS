//! UUIDv7 generation without a crate.
//!
//! Activity ids must sort by creation time the way `packages/core/src/ids.ts`
//! produces them, because the timeline orders by `created_at DESC, id DESC`
//! and uses the id as its tie-break. The layout is the RFC 9562 version 7 one:
//! 48-bit big-endian Unix milliseconds, version nibble `7`, variant `10`, and
//! the remaining 74 bits from the entropy pool below.
//!
//! RFC 9562 §6.2 method 1: `rand_a` carries a per-millisecond sequence instead
//! of random bits, so two ids from the same millisecond still compare in
//! creation order. A counter overflow borrows the next millisecond, which keeps
//! the order total instead of wrapping.

use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use crate::storage::sha256;

static LAST: Mutex<Option<(i64, u16)>> = Mutex::new(None);

/// The 12-bit monotonic sequence of this millisecond, with overflow borrowing
/// the next millisecond. Also returns the millisecond the id must encode.
fn next_stamp() -> (u64, u16) {
    let mut guard = LAST.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    let now = crate::storage::clock::now_ms().max(0) as u64;
    let (millis, sequence) = match *guard {
        Some((last_ms, last_seq)) => {
            let last_ms = last_ms.max(0) as u64;
            let base = now.max(last_ms);
            if base == last_ms {
                if last_seq >= 0x0fff {
                    (last_ms + 1, 0)
                } else {
                    (last_ms, last_seq + 1)
                }
            } else {
                (base, 0)
            }
        }
        None => (now, 0),
    };
    *guard = Some((millis as i64, sequence));
    (millis, sequence)
}

/// A lowercase UUIDv7, the only entity-id shape the shared validators accept.
pub fn new_id() -> String {
    let (millis, sequence) = next_stamp();
    let mut seed = Vec::with_capacity(40);
    seed.extend_from_slice(&millis.to_be_bytes());
    seed.extend_from_slice(&u32::from(sequence).to_be_bytes());
    seed.extend_from_slice(&std::process::id().to_be_bytes());
    // The sub-second clock read keeps distinct processes distinct even when
    // they mint ids in the same millisecond.
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.subsec_nanos())
        .unwrap_or(0);
    seed.extend_from_slice(&nanos.to_be_bytes());
    let digest = sha256::digest(&seed);

    let mut bytes = [0u8; 16];
    bytes[..6].copy_from_slice(&millis.to_be_bytes()[2..]);
    // rand_a: the 12-bit sequence, so same-millisecond ids sort by creation.
    bytes[6] = 0x70 | ((sequence >> 8) as u8 & 0x0f);
    bytes[7] = sequence as u8;
    bytes[8] = 0x80 | (digest[2] & 0x3f);
    bytes[9..].copy_from_slice(&digest[3..10]);
    format_uuid(&bytes)
}

fn format_uuid(bytes: &[u8; 16]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(36);
    for (index, byte) in bytes.iter().enumerate() {
        if index == 4 || index == 6 || index == 8 || index == 10 {
            out.push('-');
        }
        out.push(HEX[(byte >> 4) as usize] as char);
        out.push(HEX[(byte & 0x0f) as usize] as char);
    }
    out
}

/// base64url without padding, the cursor encoding of `project.activity` and
/// `project.dashboardTasks`.
pub fn base64url_encode(input: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut out = String::with_capacity((input.len() * 4 + 2) / 3);
    for chunk in input.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = *chunk.get(1).unwrap_or(&0) as u32;
        let b2 = *chunk.get(2).unwrap_or(&0) as u32;
        let triple = (b0 << 16) | (b1 << 8) | b2;
        out.push(ALPHABET[(triple >> 18) as usize & 0x3f] as char);
        out.push(ALPHABET[(triple >> 12) as usize & 0x3f] as char);
        if chunk.len() > 1 {
            out.push(ALPHABET[(triple >> 6) as usize & 0x3f] as char);
        }
        if chunk.len() > 2 {
            out.push(ALPHABET[triple as usize & 0x3f] as char);
        }
    }
    out
}

/// Inverse of [`base64url_encode`]; rejects padding and out-of-alphabet bytes.
pub fn base64url_decode(text: &str) -> Option<Vec<u8>> {
    fn value(byte: u8) -> Option<u32> {
        match byte {
            b'A'..=b'Z' => Some((byte - b'A') as u32),
            b'a'..=b'z' => Some((byte - b'a') as u32 + 26),
            b'0'..=b'9' => Some((byte - b'0') as u32 + 52),
            b'-' => Some(62),
            b'_' => Some(63),
            _ => None,
        }
    }
    let bytes = text.as_bytes();
    if bytes.len() % 4 == 1 {
        return None;
    }
    let mut out = Vec::with_capacity(bytes.len() * 3 / 4);
    for chunk in bytes.chunks(4) {
        let mut triple = 0u32;
        for (index, byte) in chunk.iter().enumerate() {
            triple |= value(*byte)? << (18 - 6 * index);
        }
        out.push((triple >> 16) as u8);
        if chunk.len() > 2 {
            out.push((triple >> 8) as u8);
        }
        if chunk.len() > 3 {
            out.push(triple as u8);
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_are_uuid_v7_shaped_and_ordered() {
        // Burst generation is the hard case: most of these land in the same
        // millisecond, and creation order must still be the sort order.
        let ids: Vec<String> = (0..256).map(|_| new_id()).collect();
        let first = &ids[0];
        assert_eq!(first.len(), 36);
        assert_eq!(first.as_bytes()[14], b'7');
        assert!(matches!(first.as_bytes()[19], b'8' | b'9' | b'a' | b'b'));
        assert!(
            ids.windows(2).all(|pair| pair[0] < pair[1]),
            "ids must be strictly increasing: {:?}",
            ids.windows(2).find(|pair| pair[0] >= pair[1])
        );
        assert_eq!(
            ids.iter().collect::<std::collections::HashSet<_>>().len(),
            ids.len(),
            "ids must be unique"
        );
    }

    #[test]
    fn base64url_round_trips() {
        for sample in [&b""[..], b"a", b"ab", b"abc", b"{\"o\":1}", b"\x00\xff\x10"] {
            let encoded = base64url_encode(sample);
            assert!(!encoded.contains('='));
            assert_eq!(base64url_decode(&encoded).as_deref(), Some(sample));
        }
        assert_eq!(base64url_decode("a"), None);
        assert_eq!(base64url_decode("ab+c"), None);
    }
}
