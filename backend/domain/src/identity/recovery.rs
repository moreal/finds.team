use std::fmt;

const ALPHABET: &[u8; 32] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";
const GROUP_ENDS: [usize; 4] = [5, 10, 15, 20];

/// A plaintext 128-bit recovery secret. Only [`RecoveryCode::format`] reveals it; never persist it.
///
/// Encoded as RFC 4648 Base32 without padding, grouped 5-5-5-5-6 for manual entry.
#[derive(Clone, PartialEq, Eq)]
pub struct RecoveryCode(String);

impl RecoveryCode {
    pub fn from_bytes(bytes: [u8; 16]) -> Self {
        let bits = u128::from_be_bytes(bytes);
        let digits = (0..26).map(|index| {
            let digit = if index < 25 { bits >> (123 - 5 * index) } else { bits << 2 };
            char::from(ALPHABET[(digit & 31) as usize])
        });
        Self(digits.collect())
    }

    pub fn parse(input: &str) -> Option<Self> {
        if !input.is_ascii() {
            return None;
        }
        let mut encoded = input.to_ascii_uppercase();
        if encoded.len() == 30 {
            for end in GROUP_ENDS {
                if encoded.remove(end) != '-' {
                    return None;
                }
            }
        }
        let digits: Option<Vec<_>> =
            encoded.bytes().map(|byte| ALPHABET.iter().position(|digit| *digit == byte)).collect();
        let digits = digits.filter(|digits| digits.len() == 26)?;
        (digits[25] & 3 == 0).then_some(Self(encoded))
    }

    pub fn format(&self) -> String {
        let code = &self.0;
        format!("{}-{}-{}-{}-{}", &code[..5], &code[5..10], &code[10..15], &code[15..20], &code[20..])
    }
}

impl fmt::Debug for RecoveryCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("RecoveryCode(<redacted>)")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_and_parses_grouped_and_compact_codes() {
        for (bytes, expected) in [
            ([0; 16], "AAAAA-AAAAA-AAAAA-AAAAA-AAAAAA"),
            ([0xff; 16], "77777-77777-77777-77777-777774"),
            (std::array::from_fn(|index| index as u8), "AAAQE-AYEAU-DAOCA-JBIFQ-YDIOB4"),
        ] {
            let code = RecoveryCode::from_bytes(bytes);
            assert_eq!(code.format(), expected);
            assert_eq!(RecoveryCode::parse(expected), Some(code.clone()));
            assert_eq!(RecoveryCode::parse(&expected.to_lowercase().replace('-', "")), Some(code.clone()));
            assert_eq!(format!("{code:?}"), "RecoveryCode(<redacted>)");
        }
    }

    #[test]
    fn rejects_invalid_lengths_alphabet_grouping_and_noncanonical_trailing_bits() {
        for input in [
            "",
            "AAAAA-AAAAA-AAAAA-AAAAA-AAAAA",
            "AAAAA-AAAAA-AAAAA-AAAAA-AAAAAAA",
            "AAAAA-AAAAA-AAAAA-AAAAA-AAAAAB",
            "AAAAA-AAAAA-AAAAA-AAAAA-AAAAA0",
            "AAAAA-AAAAA-AAAAA-AAAAA-AAAAA1",
            "AAAAA-AAAAA-AAAAA-AAAAA-AAAAA=",
            "AAAA-AAAAAA-AAAAA-AAAAA-AAAAAA",
            " AAAAA-AAAAA-AAAAA-AAAAA-AAAAAA",
            "AAAAA-AAAAA-AAAAA-AAAAA-AAAAAA\n",
            "AAAAA-AAAAA-AAAAA-AAAAA-AAAAAſ",
        ] {
            assert_eq!(RecoveryCode::parse(input), None, "{input}");
        }
    }
}
