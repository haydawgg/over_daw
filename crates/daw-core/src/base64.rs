//! Minimal RFC 4648 standard-alphabet base64 (padded encode, padded or
//! unpadded decode). Kept dependency-free: `state_blob` JSON previously
//! serialized raw bytes as integer arrays, inflating sampler saves ~3x.

const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

#[must_use]
pub fn encode(data: &[u8]) -> String {
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let b = [
            chunk[0],
            *chunk.get(1).unwrap_or(&0),
            *chunk.get(2).unwrap_or(&0),
        ];
        let n = (u32::from(b[0]) << 16) | (u32::from(b[1]) << 8) | u32::from(b[2]);
        out.push(ALPHABET[(n >> 18) as usize & 63] as char);
        out.push(ALPHABET[(n >> 12) as usize & 63] as char);
        out.push(if chunk.len() > 1 {
            ALPHABET[(n >> 6) as usize & 63] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            ALPHABET[n as usize & 63] as char
        } else {
            '='
        });
    }
    out
}

fn value_of(byte: u8) -> Option<u32> {
    match byte {
        b'A'..=b'Z' => Some(u32::from(byte - b'A')),
        b'a'..=b'z' => Some(u32::from(byte - b'a') + 26),
        b'0'..=b'9' => Some(u32::from(byte - b'0') + 52),
        b'+' => Some(62),
        b'/' => Some(63),
        _ => None,
    }
}

/// Decodes standard base64, accepting correct padding or none.
/// Returns `Err(())` on invalid characters or impossible lengths.
pub fn decode(text: &str) -> Result<Vec<u8>, ()> {
    let bytes = text.as_bytes();
    let mut padding = 0usize;
    while padding < bytes.len() && bytes[bytes.len() - 1 - padding] == b'=' {
        padding += 1;
    }
    if padding > 2 {
        return Err(());
    }
    let core = &bytes[..bytes.len() - padding];
    if core.len() % 4 == 1 {
        return Err(());
    }
    if padding > 0 && !(core.len() + padding).is_multiple_of(4) {
        return Err(());
    }
    let mut out = Vec::with_capacity(core.len() * 3 / 4 + 3);
    let mut acc: u32 = 0;
    let mut acc_bits = 0u32;
    for &byte in core {
        let value = value_of(byte).ok_or(())?;
        acc = (acc << 6) | value;
        acc_bits += 6;
        if acc_bits >= 8 {
            acc_bits -= 8;
            out.push((acc >> acc_bits) as u8);
            acc &= (1 << acc_bits) - 1;
        }
    }
    // Any leftover bits must be zero for a canonical encoding.
    if acc_bits > 0 && acc != 0 {
        return Err(());
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_all_lengths_mod_3() {
        for len in [0_usize, 1, 2, 3, 4, 5, 1024] {
            let data: Vec<u8> = (0..len).map(|i| (i * 37 % 256) as u8).collect();
            assert_eq!(decode(&encode(&data)).unwrap(), data, "len {len}");
        }
        assert_eq!(encode(b"ODSL\x00\xff*"), "T0RTTAD/Kg==");
        assert_eq!(decode("T0RTTAD/Kg==").unwrap(), b"ODSL\x00\xff*");
        assert_eq!(decode("").unwrap(), Vec::<u8>::new());
        assert!(decode("!not base64!").is_err());
        assert!(decode("A").is_err());
    }

    /// Deterministic fuzz: decoding arbitrary text (as found in a shared or
    /// corrupted project's plug-in state) never panics, and anything it
    /// accepts re-encodes to the same canonical, padded form.
    #[test]
    fn decode_is_total_and_canonical_on_arbitrary_input() {
        const CHARSET: &[u8] =
            b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/=\n -_\x00\xff";
        let mut state = 0x9E37_79B9_7F4A_7C15_u64;
        let mut next = || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state
        };
        let mut accepted = 0;
        for _ in 0..20_000 {
            let len = (next() % 24) as usize;
            let bytes: Vec<u8> = (0..len)
                .map(|_| CHARSET[(next() % CHARSET.len() as u64) as usize])
                .collect();
            let text = String::from_utf8_lossy(&bytes);
            if let Ok(decoded) = decode(&text) {
                accepted += 1;
                let canonical = encode(&decoded);
                assert_eq!(decode(&canonical).unwrap(), decoded, "{text:?}");
                assert_eq!(canonical.trim_end_matches('='), text.trim_end_matches('='));
            }
        }
        assert!(accepted > 0, "the generator should hit some valid input");
    }

    #[test]
    fn rejects_misplaced_padding_and_non_canonical_tails() {
        for bad in [
            "=", "==", "===", "====", "A===", "AB=C", "ABC==", "AB=", "QR==", "QUJ=x",
        ] {
            assert!(decode(bad).is_err(), "{bad:?}");
        }
        assert_eq!(decode("QQ").unwrap(), b"A");
        assert_eq!(decode("QQ==").unwrap(), b"A");
    }
}
