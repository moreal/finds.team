use std::fmt;

use crate::{Invalid, require};

/// A public DNS name in lowercase ASCII (IDNA-encoded) form.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct SiteHost(String);

impl SiteHost {
    pub fn new(value: impl Into<String>) -> Result<Self, Invalid> {
        let value = value.into();
        require(
            idna_to_ascii(&value.to_lowercase()).as_deref() == Some(&value),
            "Site host must be a normalized ASCII DNS name",
        )?;
        require(value.contains('.'), "Site host must be a public DNS name")?;
        let labels: Vec<_> = value.split('.').collect();
        let numeric = |label: &&str| (1..=3).contains(&label.len()) && label.bytes().all(|b| b.is_ascii_digit());
        require(!(labels.len() == 4 && labels.iter().all(numeric)), "Site host must not be an IP address")?;
        Ok(Self(value))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for SiteHost {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Lowercase IDNA2003-compatible ASCII form under STD3 rules, or `None` when the name is invalid.
pub fn idna_to_ascii(domain: &str) -> Option<String> {
    let mapped: String = domain
        .chars()
        .filter(|c| !matches!(c, '\u{200c}' | '\u{200d}'))
        .flat_map(|c| match c {
            'ß' | 'ẞ' => ['s', 's'].map(Some),
            'ς' => [Some('σ'), None],
            other => [Some(other), None],
        })
        .flatten()
        .collect();
    let ascii = idna::uts46::Uts46::new()
        .to_ascii(
            mapped.as_bytes(),
            idna::AsciiDenyList::STD3,
            idna::uts46::Hyphens::CheckFirstLast,
            idna::uts46::DnsLength::Ignore,
        )
        .ok()?
        .into_owned();
    let without_root = ascii.strip_suffix('.').unwrap_or(&ascii);
    without_root.split('.').all(|label| (1..=63).contains(&label.len())).then_some(ascii)
}

/// An absolute HTTPS URL on a public DNS host, without user info, port or fragment.
///
/// The text is a stored unique key. Percent escapes are therefore decoded and re-encoded the way
/// existing rows were: escaped non-ASCII characters are kept literally, and other characters that
/// are illegal in their component are escaped.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct HttpsUrl {
    text: String,
    host: SiteHost,
    path: String,
}

impl HttpsUrl {
    pub(crate) fn parse(value: &str, trim_trailing_slash: bool) -> Result<Self, Invalid> {
        let (scheme, rest) = split_scheme(value).ok_or(Invalid("URL must be absolute"))?;
        require(scheme.eq_ignore_ascii_case("https"), "URL scheme must be HTTPS")?;
        let (rest, fragment) = split_once(rest, '#');
        require(fragment.is_none(), "URL must not contain a fragment")?;
        let hierarchical = rest.strip_prefix("//").ok_or(Invalid("URL must contain a host"))?;
        let authority_end = hierarchical.find(['/', '?']).unwrap_or(hierarchical.len());
        let (authority, rest) = hierarchical.split_at(authority_end);
        require(!authority.is_empty(), "URL must contain a host")?;
        require(!authority.contains('@'), "URL must not contain user information")?;
        require(!authority.contains([':', '%']), "URL host must be a DNS name without a port")?;
        let ascii = idna_to_ascii(&authority.to_lowercase()).ok_or(Invalid("Invalid URL host"))?;
        let top_label = ascii.trim_end_matches('.').rsplit('.').next().unwrap_or_default();
        let host = SiteHost::new(ascii.clone())?;
        require(top_label.starts_with(|c: char| c.is_ascii_alphabetic()), "Invalid URL host")?;

        let (path, query) = split_once(rest, '?');
        require(is_legal(path, is_path_char), "Illegal character in URL path")?;
        require(query.is_none_or(|query| is_legal(query, is_query_char)), "Illegal character in URL query")?;
        let mut path = quote(&percent_decode(path), is_path_char);
        if trim_trailing_slash && path.len() > 1 {
            path.truncate(path.trim_end_matches('/').len());
        }
        let mut text = format!("https://{host}{path}");
        if let Some(query) = query {
            text.push('?');
            text.push_str(&quote(&percent_decode(query), is_query_char));
        }
        Ok(Self { text, host, path })
    }

    pub fn as_str(&self) -> &str {
        &self.text
    }

    pub fn host(&self) -> &SiteHost {
        &self.host
    }

    pub fn path(&self) -> &str {
        &self.path
    }
}

fn split_scheme(value: &str) -> Option<(&str, &str)> {
    let (scheme, rest) = value.split_once(':')?;
    let mut bytes = scheme.bytes();
    (bytes.next()?.is_ascii_alphabetic() && bytes.all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.')))
        .then_some((scheme, rest))
}

fn split_once(value: &str, separator: char) -> (&str, Option<&str>) {
    value.split_once(separator).map_or((value, None), |(left, right)| (left, Some(right)))
}

fn is_unreserved(c: char) -> bool {
    c.is_ascii_alphanumeric() || "-_.!~*'()".contains(c)
}

fn is_path_char(c: char) -> bool {
    is_unreserved(c) || ":@&=+$,;/".contains(c)
}

fn is_query_char(c: char) -> bool {
    is_unreserved(c) || ";/?:@&=+$,[]".contains(c)
}

fn is_legal_non_ascii(c: char) -> bool {
    !c.is_ascii() && !c.is_whitespace() && !c.is_control()
}

fn is_legal(value: &str, allowed: fn(char) -> bool) -> bool {
    let mut rest = value;
    while let Some(c) = rest.chars().next() {
        if c == '%' {
            if !rest.as_bytes().get(1..3).is_some_and(|hex| hex.iter().all(u8::is_ascii_hexdigit)) {
                return false;
            }
            rest = &rest[3..];
        } else if allowed(c) || is_legal_non_ascii(c) {
            rest = &rest[c.len_utf8()..];
        } else {
            return false;
        }
    }
    true
}

/// Decodes `%XX` sequences as UTF-8, replacing malformed sequences.
pub fn percent_decode(value: &str) -> String {
    let bytes = value.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        let escape = (bytes[index] == b'%')
            .then(|| bytes.get(index + 1..index + 3))
            .flatten()
            .and_then(|hex| hex::decode(hex).ok());
        match escape {
            Some(byte) => {
                decoded.extend(byte);
                index += 3;
            }
            None => {
                decoded.push(bytes[index]);
                index += 1;
            }
        }
    }
    String::from_utf8_lossy(&decoded).into_owned()
}

fn quote(value: &str, allowed: fn(char) -> bool) -> String {
    let mut quoted = String::with_capacity(value.len());
    for c in value.chars() {
        if allowed(c) || is_legal_non_ascii(c) {
            quoted.push(c);
        } else {
            for byte in c.encode_utf8(&mut [0; 4]).bytes() {
                quoted.push_str(&format!("%{byte:02X}"));
            }
        }
    }
    quoted
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn site_host_only_accepts_normalized_public_dns_names() {
        assert_eq!(SiteHost::new("jobs.example").unwrap().as_str(), "jobs.example");
        for host in ["JOBS.EXAMPLE", "127.0.0.1", "localhost", "", "jobs..example", "jobs.example:1", "-a.example"] {
            assert!(SiteHost::new(host).is_err(), "{host}");
        }
    }

    #[test]
    fn percent_escapes_keep_the_stored_canonical_form() {
        for (input, expected) in [
            ("https://jobs.example/%EC%B1%84%EC%9A%A9?q=%ED%95%9C%20x", "https://jobs.example/채용?q=한%20x"),
            ("https://jobs.example/a%2Fb%25", "https://jobs.example/a/b%25"),
            ("https://jobs.example?x=[1]", "https://jobs.example?x=[1]"),
        ] {
            assert_eq!(HttpsUrl::parse(input, false).unwrap().as_str(), expected);
        }
        for input in [
            "https://jobs.example/a b",
            "https://jobs.example/%zz",
            "https://jobs.example/[x]",
            "https://jobs.example/%",
        ] {
            assert!(HttpsUrl::parse(input, false).is_err(), "{input}");
        }
    }
}
