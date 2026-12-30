//! Java `DataOutput` string framing. Published cursors and stored encrypted mail payloads use it.

use finds_domain::Invalid;

/// Appends a big-endian `u16` byte length and the value in modified UTF-8.
pub fn put_utf(output: &mut Vec<u8>, value: &str) -> Result<(), Invalid> {
    let start = output.len();
    output.extend([0, 0]);
    for unit in value.encode_utf16() {
        match unit {
            0x01..=0x7f => output.push(unit as u8),
            0 | 0x80..=0x7ff => output.extend([0xc0 | (unit >> 6) as u8, 0x80 | (unit & 0x3f) as u8]),
            _ => {
                output.extend([0xe0 | (unit >> 12) as u8, 0x80 | (unit >> 6 & 0x3f) as u8, 0x80 | (unit & 0x3f) as u8])
            }
        }
    }
    let length = u16::try_from(output.len() - start - 2).map_err(|_| Invalid("Framed string is too long"))?;
    output[start..start + 2].copy_from_slice(&length.to_be_bytes());
    Ok(())
}

/// Reads one framed string and advances `input` past it.
pub fn take_utf(input: &mut &[u8]) -> Option<String> {
    let (length, rest) = input.split_first_chunk::<2>()?;
    let (mut bytes, rest) = rest.split_at_checked(usize::from(u16::from_be_bytes(*length)))?;
    let mut units = Vec::with_capacity(bytes.len());
    while let [first, tail @ ..] = bytes {
        let continuation = |byte: &u8| (byte & 0xc0 == 0x80).then_some(u16::from(byte & 0x3f));
        let first = u16::from(*first);
        let unit;
        (unit, bytes) = match (first, tail) {
            (0x00..=0x7f, _) => (first, tail),
            (0xc0..=0xdf, [second, tail @ ..]) => ((first & 0x1f) << 6 | continuation(second)?, tail),
            (0xe0..=0xef, [second, third, tail @ ..]) => {
                ((first & 0x0f) << 12 | continuation(second)? << 6 | continuation(third)?, tail)
            }
            _ => return None,
        };
        units.push(unit);
    }
    *input = rest;
    String::from_utf16(&units).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strings_round_trip_in_modified_utf8() {
        for (value, encoded) in [
            ("", vec![0, 0]),
            ("a\0", vec![0, 3, b'a', 0xc0, 0x80]),
            ("é한", vec![0, 5, 0xc3, 0xa9, 0xed, 0x95, 0x9c]),
            ("😀", vec![0, 6, 0xed, 0xa0, 0xbd, 0xed, 0xb8, 0x80]),
        ] {
            let mut output = Vec::new();
            put_utf(&mut output, value).unwrap();
            assert_eq!(output, encoded);
            output.push(9);
            let mut input = output.as_slice();
            assert_eq!(take_utf(&mut input).as_deref(), Some(value));
            assert_eq!(input, [9]);
        }
        assert!(put_utf(&mut Vec::new(), &"a".repeat(65_536)).is_err());
        for malformed in [&[0][..], &[0, 2, b'a'], &[0, 1, 0xc3], &[0, 3, 0xed, 0xa0, 0xbd], &[0, 1, 0xff]] {
            assert_eq!(take_utf(&mut &malformed[..]), None);
        }
    }
}
