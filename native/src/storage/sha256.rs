//! SHA-256 over migration bytes.
//!
//! `scripts/gen-bands.mjs` hashes the raw UTF-8 bytes of every `.sql` file and
//! the result is frozen in `schema_migrations.checksum`. The native shell must
//! produce the identical digest, so this module implements FIPS 180-4 directly
//! instead of adding a hashing dependency for one call per shipped file.
//!
//! Verified against the 32 frozen checksums in [`super::catalog`] and the
//! standard known-answer vectors below.

const K: [u32; 64] = [
    0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
    0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
    0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
    0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
    0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
    0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
    0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
    0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
];

const INITIAL: [u32; 8] = [
    0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19,
];

/// Hashes `input`, streaming the leading blocks and padding into a 128-byte tail.
pub fn digest(input: &[u8]) -> [u8; 32] {
    let mut state = INITIAL;
    let mut blocks = input.chunks_exact(64);
    for block in &mut blocks {
        compress(
            &mut state,
            block.try_into().expect("chunks_exact yields 64 bytes"),
        );
    }

    finalize(state, blocks.remainder(), input.len() as u64)
}

/// Hash arbitrary-sized files without retaining a complete PDF in memory.
pub(super) fn hex_reader(mut reader: impl std::io::Read) -> std::io::Result<String> {
    let mut state = INITIAL;
    let mut size = 0u64;
    let mut buffer = [0u8; 32 * 1024];
    let mut used = 0;
    loop {
        let count = match reader.read(&mut buffer[used..]) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        };
        used += count;
        size += count as u64;
        let consumed = used / 64 * 64;
        for block in buffer[..consumed].chunks_exact(64) {
            compress(&mut state, block.try_into().expect("full SHA-256 block"));
        }
        buffer.copy_within(consumed..used, 0);
        used -= consumed;
    }
    Ok(hex(finalize(state, &buffer[..used], size)))
}

fn finalize(mut state: [u32; 8], rest: &[u8], size: u64) -> [u8; 32] {
    let bit_len = size.wrapping_mul(8);
    let mut tail = [0u8; 128];
    tail[..rest.len()].copy_from_slice(rest);
    tail[rest.len()] = 0x80;
    let tail_len = if rest.len() < 56 { 64 } else { 128 };
    tail[tail_len - 8..tail_len].copy_from_slice(&bit_len.to_be_bytes());
    for block in tail[..tail_len].chunks_exact(64) {
        compress(
            &mut state,
            block.try_into().expect("tail is 64-byte aligned"),
        );
    }

    let mut out = [0u8; 32];
    for (chunk, word) in out.chunks_exact_mut(4).zip(state) {
        chunk.copy_from_slice(&word.to_be_bytes());
    }
    out
}

/// Lowercase hex digest, the form recorded in `schema_migrations.checksum`.
pub fn hex_digest(input: &[u8]) -> String {
    hex(digest(input))
}

fn hex(digest: [u8; 32]) -> String {
    let mut out = String::with_capacity(64);
    for byte in digest {
        out.push(char::from_digit((byte >> 4) as u32, 16).expect("nibble"));
        out.push(char::from_digit((byte & 0x0f) as u32, 16).expect("nibble"));
    }
    out
}

fn compress(state: &mut [u32; 8], block: &[u8; 64]) {
    let mut w = [0u32; 64];
    for (word, chunk) in w.iter_mut().zip(block.chunks_exact(4)) {
        *word = u32::from_be_bytes(chunk.try_into().expect("4-byte chunk"));
    }
    for i in 16..64 {
        let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
        let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
        w[i] = w[i - 16]
            .wrapping_add(s0)
            .wrapping_add(w[i - 7])
            .wrapping_add(s1);
    }

    let mut h = *state;
    for i in 0..64 {
        let s1 = h[4].rotate_right(6) ^ h[4].rotate_right(11) ^ h[4].rotate_right(25);
        let ch = (h[4] & h[5]) ^ (!h[4] & h[6]);
        let t1 = h[7]
            .wrapping_add(s1)
            .wrapping_add(ch)
            .wrapping_add(K[i])
            .wrapping_add(w[i]);
        let s0 = h[0].rotate_right(2) ^ h[0].rotate_right(13) ^ h[0].rotate_right(22);
        let maj = (h[0] & h[1]) ^ (h[0] & h[2]) ^ (h[1] & h[2]);
        let t2 = s0.wrapping_add(maj);
        h[7] = h[6];
        h[6] = h[5];
        h[5] = h[4];
        h[4] = h[3].wrapping_add(t1);
        h[3] = h[2];
        h[2] = h[1];
        h[1] = h[0];
        h[0] = t1.wrapping_add(t2);
    }
    for (slot, value) in state.iter_mut().zip(h) {
        *slot = slot.wrapping_add(value);
    }
}

#[cfg(test)]
mod tests {
    use super::hex_digest;

    #[test]
    fn streams_files_across_block_and_buffer_boundaries() {
        for size in [0, 1, 55, 56, 64, 65, 32767, 32768, 32769, 66001] {
            let bytes = vec![0x5au8; size];
            assert_eq!(
                super::hex_reader(bytes.as_slice()).unwrap(),
                hex_digest(&bytes)
            );
        }
    }

    #[test]
    fn matches_published_vectors() {
        assert_eq!(
            hex_digest(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            hex_digest(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        // Exactly one block plus padding boundary.
        assert_eq!(
            hex_digest(b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"),
            "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1"
        );
    }
}
