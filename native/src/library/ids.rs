//! Identifiers used by the literature commands.
//!
//! `new_id` produces a UUIDv7 (48-bit millisecond prefix, version/variant bits,
//! 74 random bits) so ids sort by creation time like the Electron build's
//! `newId(clock)`. Randomness comes from `RandomState`, which is seeded from
//! the OS by the standard library.

use std::collections::hash_map::RandomState;
use std::hash::{BuildHasher, Hasher};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

fn random_bits() -> u128 {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let sequence = COUNTER.fetch_add(1, Ordering::Relaxed);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_nanos())
        .unwrap_or_default();
    let state = RandomState::new();
    let mut first = state.build_hasher();
    first.write_u64(sequence);
    first.write_u128(nanos);
    let high = first.finish();
    let mut second = state.build_hasher();
    second.write_u64(high);
    second.write_u64(sequence ^ 0x9e37_79b9_7f4a_7c15);
    let low = second.finish();
    (u128::from(high) << 64) | u128::from(low)
}

/// UUIDv7, lowercase, hyphenated.
pub fn new_id() -> String {
    let millis = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis() as u64)
        .unwrap_or_default();
    let random = random_bits();
    let mut bytes = [0u8; 16];
    bytes[..6].copy_from_slice(&millis.to_be_bytes()[2..]);
    let tail = random.to_be_bytes();
    bytes[6..].copy_from_slice(&tail[..10]);
    // Version 7 and the RFC 4122 variant.
    bytes[6] = (bytes[6] & 0x0f) | 0x70;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    format!(
        "{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        bytes[0],
        bytes[1],
        bytes[2],
        bytes[3],
        bytes[4],
        bytes[5],
        bytes[6],
        bytes[7],
        bytes[8],
        bytes[9],
        bytes[10],
        bytes[11],
        bytes[12],
        bytes[13],
        bytes[14],
        bytes[15]
    )
}

/// The Electron `isValidId` shape: 8-4-4-4-12 lowercase hex.
pub fn is_valid_id(value: &str) -> bool {
    let bytes = value.as_bytes();
    if bytes.len() != 36 {
        return false;
    }
    for (index, byte) in bytes.iter().enumerate() {
        match index {
            8 | 13 | 18 | 23 => {
                if *byte != b'-' {
                    return false;
                }
            }
            _ => {
                if !byte.is_ascii_hexdigit() || byte.is_ascii_uppercase() {
                    return false;
                }
            }
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_are_valid_and_monotonic_by_prefix() {
        let first = new_id();
        let second = new_id();
        assert!(is_valid_id(&first), "{first}");
        assert!(is_valid_id(&second), "{second}");
        assert_eq!(first.as_bytes()[14], b'7');
        assert!(first[..13] <= second[..13]);
        assert_ne!(first, second);
    }

    #[test]
    fn rejects_malformed_ids() {
        assert!(!is_valid_id(""));
        assert!(!is_valid_id("019b8d66-7220-75a8-ac94-bd6262fa4c0"));
        assert!(!is_valid_id("019B8D66-7220-75A8-AC94-BD6262FA4C0B"));
    }
}
