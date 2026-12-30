use std::collections::BTreeMap;
use std::fmt;
use std::time::Duration;

use finds_domain::Invalid;
use finds_domain::time::Instant;
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::{Error, require};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TraceIds {
    pub request_id: Uuid,
    pub correlation_id: Uuid,
}

impl TraceIds {
    pub fn random() -> Self {
        Self { request_id: Uuid::new_v4(), correlation_id: Uuid::new_v4() }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CommandMetadata {
    pub trace: TraceIds,
    pub idempotency_key: Uuid,
}

/// Accepts only the hyphenated 8-4-4-4-12 form.
pub fn parse_uuid(value: &str) -> Option<Uuid> {
    (value.len() == 36).then(|| Uuid::try_parse(value).ok()).flatten()
}

/// The explicit semantic fields of a command. Their canonical encoding is hashed to detect an
/// idempotency key reused for different input, so it must stay stable for stored commands.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Semantics {
    Text(String),
    Integer(i64),
    Boolean(bool),
    List(Vec<Semantics>),
    Fields(BTreeMap<&'static str, Semantics>),
}

impl Semantics {
    pub fn fields<const N: usize>(fields: [(&'static str, Semantics); N]) -> Self {
        Self::Fields(fields.into())
    }

    pub fn hash(&self) -> CommandRequestHash {
        let mut encoded = String::new();
        self.encode(&mut encoded);
        CommandRequestHash(hex::encode(Sha256::digest(encoded)))
    }

    fn encode(&self, output: &mut String) {
        match self {
            Self::Text(value) => encode_text(value, output),
            Self::Integer(value) => output.push_str(&value.to_string()),
            Self::Boolean(value) => output.push_str(if *value { "true" } else { "false" }),
            Self::List(values) => {
                output.push('[');
                for (index, value) in values.iter().enumerate() {
                    if index > 0 {
                        output.push(',');
                    }
                    value.encode(output);
                }
                output.push(']');
            }
            Self::Fields(fields) => {
                output.push('{');
                for (index, (name, value)) in fields.iter().enumerate() {
                    if index > 0 {
                        output.push(',');
                    }
                    encode_text(name, output);
                    output.push(':');
                    value.encode(output);
                }
                output.push('}');
            }
        }
    }
}

fn encode_text(value: &str, output: &mut String) {
    output.push('"');
    for c in value.chars() {
        match c {
            '"' => output.push_str("\\\""),
            '\\' => output.push_str("\\\\"),
            '\n' => output.push_str("\\n"),
            '\r' => output.push_str("\\r"),
            '\t' => output.push_str("\\t"),
            '\u{8}' => output.push_str("\\b"),
            '\u{c}' => output.push_str("\\f"),
            c if c < ' ' => output.push_str(&format!("\\u{:04x}", u32::from(c))),
            c => output.push(c),
        }
    }
    output.push('"');
}

impl From<&str> for Semantics {
    fn from(value: &str) -> Self {
        Self::Text(value.to_owned())
    }
}

impl From<String> for Semantics {
    fn from(value: String) -> Self {
        Self::Text(value)
    }
}

impl From<Uuid> for Semantics {
    fn from(value: Uuid) -> Self {
        Self::Text(value.to_string())
    }
}

impl From<i64> for Semantics {
    fn from(value: i64) -> Self {
        Self::Integer(value)
    }
}

impl From<bool> for Semantics {
    fn from(value: bool) -> Self {
        Self::Boolean(value)
    }
}

/// `scope` is a user ID, a system job, or a keyed email hash; never a raw email address.
#[derive(Clone, PartialEq, Eq, Hash)]
pub struct CommandRequestKey {
    scope: String,
    operation: &'static str,
    idempotency_key: Uuid,
}

impl CommandRequestKey {
    pub fn new(scope: String, operation: &'static str, idempotency_key: Uuid) -> Result<Self, Invalid> {
        let valid =
            (1..=160).contains(&scope.len()) && scope.bytes().all(|b| b.is_ascii_alphanumeric() || b":_-".contains(&b));
        require(valid, "Invalid command scope")?;
        Ok(Self { scope, operation, idempotency_key })
    }

    pub fn scope(&self) -> &str {
        &self.scope
    }

    pub fn operation(&self) -> &'static str {
        self.operation
    }

    pub fn idempotency_key(&self) -> Uuid {
        self.idempotency_key
    }
}

impl fmt::Debug for CommandRequestKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "CommandRequestKey({}, <redacted>)", self.operation)
    }
}

#[derive(Clone, PartialEq, Eq)]
pub struct CommandRequestHash(String);

impl CommandRequestHash {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for CommandRequestHash {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("CommandRequestHash(<redacted>)")
    }
}

finds_domain::named_enum! {
    /// Ordinary results expire after a day; audit results are kept.
    pub enum CommandRetention {
        Ordinary => "ORDINARY",
        Audit => "AUDIT",
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CommandRequest {
    pub key: CommandRequestKey,
    pub request_hash: CommandRequestHash,
    pub created_at: Instant,
    pub retention: CommandRetention,
}

impl CommandRequest {
    pub fn expires_at(&self) -> Option<Instant> {
        (self.retention == CommandRetention::Ordinary)
            .then(|| self.created_at.saturating_add(Duration::from_secs(24 * 3600)))
    }
}

/// Stable, non-secret resource identifiers; never session IDs, challenges or credential material.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CommandResourceId {
    Number(i64),
    Uuid(Uuid),
}

/// A versioned semantic result rather than an HTTP response.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StoredCommandResult {
    pub version: i32,
    pub kind: String,
    pub outcome: String,
    pub resource_ids: BTreeMap<String, CommandResourceId>,
}

impl StoredCommandResult {
    const VERSION: i32 = 1;

    pub fn new(operation: &'static str, outcome: &str) -> Self {
        Self {
            version: Self::VERSION,
            kind: operation.to_owned(),
            outcome: outcome.to_owned(),
            resource_ids: BTreeMap::new(),
        }
    }

    pub fn with_resource(mut self, name: &str, id: CommandResourceId) -> Self {
        self.resource_ids.insert(name.to_owned(), id);
        self
    }

    /// The outcome of a supported result that references no resources.
    pub fn outcome_of(&self, operation: &str) -> Result<&str, Error> {
        self.require_supported(operation)?;
        if !self.resource_ids.is_empty() {
            return Err(Error::UnsupportedCommandResult);
        }
        Ok(&self.outcome)
    }

    /// The outcome and only resource of a supported result.
    pub fn resource_of(&self, operation: &str, name: &str) -> Result<(&str, CommandResourceId), Error> {
        self.require_supported(operation)?;
        match self.resource_ids.get(name) {
            Some(id) if self.resource_ids.len() == 1 => Ok((&self.outcome, *id)),
            _ => Err(Error::UnsupportedCommandResult),
        }
    }

    fn require_supported(&self, operation: &str) -> Result<(), Error> {
        if self.kind != operation || self.version != Self::VERSION {
            return Err(Error::UnsupportedCommandResult);
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CommandReservation {
    Reserved,
    Replay(StoredCommandResult),
    Conflict,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn canonical_encoding_is_sorted_escaped_and_stable() {
        let semantics = Semantics::fields([
            ("url", "a\"\\\n\r\t\u{8}\u{c}\u{1}한".into()),
            ("list", Semantics::List(vec![1i64.into(), true.into()])),
            ("nested", Semantics::fields([("b", false.into()), ("a", "x".into())])),
        ]);
        let mut encoded = String::new();
        semantics.encode(&mut encoded);
        let expected = r#"{"list":[1,true],"nested":{"a":"x","b":false},"url":"a\"\\\n\r\t\b\f\u0001한"}"#;
        assert_eq!(encoded, expected);
        assert_eq!(semantics.hash().as_str(), hex::encode(Sha256::digest(expected)));
    }

    #[test]
    fn only_hyphenated_uuids_are_accepted() {
        let text = "0198c0de-0000-7000-8000-00000000000A";
        assert_eq!(parse_uuid(text), Uuid::try_parse(text).ok());
        for value in ["", "0198c0de0000700080000000000000aa", "{0198c0de-0000-7000-8000-00000000000A}", "x"] {
            assert_eq!(parse_uuid(value), None);
        }
    }

    #[test]
    fn unsupported_stored_results_are_never_interpreted() {
        let result = StoredCommandResult::new("role.grant", "CHANGED");
        assert_eq!(result.outcome_of("role.grant").unwrap(), "CHANGED");
        assert!(result.outcome_of("role.revoke").is_err());
        assert!(StoredCommandResult { version: 2, ..result.clone() }.outcome_of("role.grant").is_err());
        let with_resource = result.with_resource("user", CommandResourceId::Number(1));
        assert!(with_resource.outcome_of("role.grant").is_err());
        assert!(with_resource.resource_of("role.grant", "user").is_ok());
        assert!(with_resource.resource_of("role.grant", "site").is_err());
    }
}
