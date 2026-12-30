use std::fmt;
use std::hash::{Hash, Hasher};

use crate::text::is_whitespace;
use crate::uri::idna_to_ascii;
use crate::{Invalid, require};

/// ASCII dot-atom local parts and IDNA domains. SMTPUTF8 and quoted local parts are unsupported.
///
/// `value` preserves the local part's case for delivery. `normalized` treats local parts as
/// case-insensitive for account lookup and equality, but keeps dots and plus tags.
#[derive(Clone)]
pub struct EmailAddress {
    value: String,
    normalized: String,
}

impl EmailAddress {
    pub fn new(input: &str) -> Result<Self, Invalid> {
        const INVALID: Invalid = Invalid("Invalid email address");
        let (local, domain) = input.split_once('@').ok_or(INVALID)?;
        require(!domain.contains('@') && !input.contains(|c: char| is_whitespace(c) || c.is_control()), INVALID.0)?;
        let is_atom = |atom: &str| {
            !atom.is_empty() && atom.bytes().all(|b| b.is_ascii_alphanumeric() || b"!#$%&'*+/=?^_`{|}~-".contains(&b))
        };
        require(local.len() <= 64 && local.split('.').all(is_atom), INVALID.0)?;
        let domain = idna_to_ascii(domain).ok_or(INVALID)?.to_ascii_lowercase();
        let labels: Vec<_> = domain.split('.').collect();
        require(labels.len() >= 2 && labels.iter().all(|label| !label.is_empty()) && domain.len() <= 253, INVALID.0)?;
        let value = format!("{local}@{domain}");
        require(value.len() <= 254, INVALID.0)?;
        Ok(Self { normalized: value.to_ascii_lowercase(), value })
    }

    pub fn value(&self) -> &str {
        &self.value
    }

    pub fn normalized(&self) -> &str {
        &self.normalized
    }
}

impl PartialEq for EmailAddress {
    fn eq(&self, other: &Self) -> bool {
        self.normalized == other.normalized
    }
}

impl Eq for EmailAddress {}

impl Hash for EmailAddress {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.normalized.hash(state);
    }
}

impl fmt::Debug for EmailAddress {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("EmailAddress(<redacted>)")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_idna_domains_and_folds_only_the_lookup_local_part() {
        for (input, display, lookup) in [
            ("Alice@EXAMPLE.TEST", "Alice@example.test", "alice@example.test"),
            ("A.Lice+Tag@bücher.example", "A.Lice+Tag@xn--bcher-kva.example", "a.lice+tag@xn--bcher-kva.example"),
            ("Alice@XN--BCHER-KVA.example", "Alice@xn--bcher-kva.example", "alice@xn--bcher-kva.example"),
            ("Alice@채용.example", "Alice@xn--oo5bn6h.example", "alice@xn--oo5bn6h.example"),
        ] {
            let email = EmailAddress::new(input).unwrap();
            assert_eq!(email.value(), display);
            assert_eq!(email.normalized(), lookup);
            assert_eq!(email, EmailAddress::new(lookup).unwrap());
        }
    }

    #[test]
    fn dot_plus_and_confusable_variants_stay_separate_accounts() {
        let distinct: std::collections::HashSet<_> = [
            "alice@example.test",
            "a.lice@example.test",
            "alice+tag@example.test",
            "ALICE@example.test",
            "User@paypal.test",
            "User@p\u{430}ypal.test",
            "user@xn--pypal-4ve.test",
        ]
        .into_iter()
        .map(|address| EmailAddress::new(address).unwrap())
        .collect();
        assert_eq!(distinct.len(), 5);
    }

    #[test]
    fn rejects_malformed_or_unsupported_mailbox_syntax_without_disclosing_input() {
        let long_local = format!("{}@example.test", "a".repeat(65));
        let long_label = format!("a@{}.test", "b".repeat(64));
        let long_address = format!("{}@{}", "a".repeat(64), vec!["b".repeat(50); 4].join("."));
        for input in [
            "",
            "@example.test",
            "a@",
            "a@@example.test",
            "a b@example.test",
            " a@example.test",
            "a@example.test\n",
            "a\r\n@example.test",
            ".a@example.test",
            "a.@example.test",
            "a..b@example.test",
            "\"a\"@example.test",
            "한글@example.test",
            "a@-example.test",
            "a@example-.test",
            "a@example..test",
            "a@example.test.",
            "a@localhost",
            "a@[127.0.0.1]",
            "a@exa_mple.test",
            "a@\u{200b}.test",
            &long_local,
            &long_label,
            &long_address,
        ] {
            assert_eq!(EmailAddress::new(input).unwrap_err().to_string(), "Invalid email address", "{input}");
        }
        assert_eq!(format!("{:?}", EmailAddress::new("Private@example.test").unwrap()), "EmailAddress(<redacted>)");
    }
}
