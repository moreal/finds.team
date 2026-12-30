/// The JVM's `Character.isWhitespace || isSpaceChar`. Stored content hashes were computed with it,
/// and it differs from Unicode `White_Space` for U+001C..U+001F and U+0085.
pub fn is_whitespace(c: char) -> bool {
    matches!(c, '\u{1c}'..='\u{1f}') || (c != '\u{85}' && c.is_whitespace())
}

pub fn trim(value: &str) -> &str {
    value.trim_matches(is_whitespace)
}

pub fn is_blank(value: &str) -> bool {
    value.chars().all(is_whitespace)
}

pub fn utf16_len(value: &str) -> usize {
    value.encode_utf16().count()
}

/// Splits on LF, CRLF and lone CR.
pub fn lines(value: &str) -> impl Iterator<Item = &str> {
    let mut rest = Some(value);
    std::iter::from_fn(move || {
        let current = rest?;
        match current.find(['\r', '\n']) {
            None => {
                rest = None;
                Some(current)
            }
            Some(end) => {
                let separator = if current[end..].starts_with("\r\n") { 2 } else { 1 };
                rest = Some(&current[end + separator..]);
                Some(&current[..end])
            }
        }
    })
}
