use base64::Engine;
use base64::prelude::BASE64_URL_SAFE_NO_PAD;
use finds_domain::time::Instant;
use sha2::{Digest, Sha256};

use crate::wire::{put_utf, take_utf};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, thiserror::Error)]
pub enum ConnectionError {
    #[error("First must be between 1 and 100")]
    InvalidPage,
    #[error("Invalid connection cursor")]
    InvalidCursor,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Cursor(pub String);

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ConnectionRequest {
    first: u32,
    after: Option<Cursor>,
}

impl ConnectionRequest {
    pub fn new(first: Option<i32>, after: Option<String>) -> Result<Self, ConnectionError> {
        let first = first.unwrap_or(20);
        if !(1..=100).contains(&first) {
            return Err(ConnectionError::InvalidPage);
        }
        Ok(Self { first: first.unsigned_abs(), after: after.map(Cursor) })
    }

    pub fn first(&self) -> u32 {
        self.first
    }

    pub fn after(&self) -> Option<&Cursor> {
        self.after.as_ref()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Edge<T> {
    pub node: T,
    pub cursor: Cursor,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConnectionPage<T> {
    pub edges: Vec<Edge<T>>,
    pub has_next_page: bool,
    pub has_previous_page: bool,
    pub total_count: i64,
}

pub type PageResult<T> = Result<ConnectionPage<T>, ConnectionError>;

/// Identifies a collection, its ordering and its filters, but deliberately not the page size.
pub fn cursor_scope(parts: &[&str]) -> String {
    let mut digest = Sha256::new();
    for part in parts {
        digest.update((part.len() as i32).to_be_bytes());
        digest.update(part);
    }
    BASE64_URL_SAFE_NO_PAD.encode(digest.finalize())
}

impl Cursor {
    const VERSION: &str = "v1";
    const MAX_LENGTH: usize = 2048;

    /// Encodes the ordering values of one row. The checksum detects corruption; it is neither a
    /// signature nor an authorization boundary.
    pub fn encode(scope: &str, values: &[String]) -> Result<Self, crate::Error> {
        let payload = pack(scope, values)?;
        let token = BASE64_URL_SAFE_NO_PAD.encode([payload.as_slice(), &Sha256::digest(&payload)].concat());
        crate::require(token.len() <= Self::MAX_LENGTH, "Cursor is too large")?;
        Ok(Self(token))
    }

    pub fn decode<const N: usize>(&self, scope: &str) -> Result<[String; N], ConnectionError> {
        self.try_decode(scope).ok_or(ConnectionError::InvalidCursor)
    }

    fn try_decode<const N: usize>(&self, scope: &str) -> Option<[String; N]> {
        if self.0.len() > Self::MAX_LENGTH {
            return None;
        }
        let bytes = BASE64_URL_SAFE_NO_PAD.decode(&self.0).ok()?;
        let (payload, checksum) = bytes.split_at_checked(bytes.len().checked_sub(32)?)?;
        if Sha256::digest(payload).as_slice() != checksum {
            return None;
        }
        let mut input = payload;
        if take_utf(&mut input)? != Self::VERSION || take_utf(&mut input)? != scope {
            return None;
        }
        let values = (0..N).map(|_| take_utf(&mut input)).collect::<Option<Vec<_>>>()?;
        (pack(scope, &values).ok()? == payload).then(|| values.try_into().ok()).flatten()
    }
}

fn pack(scope: &str, values: &[String]) -> Result<Vec<u8>, finds_domain::Invalid> {
    let mut payload = Vec::new();
    put_utf(&mut payload, Cursor::VERSION)?;
    put_utf(&mut payload, scope)?;
    for value in values {
        put_utf(&mut payload, value)?;
    }
    Ok(payload)
}

/// Whether PostgreSQL `timestamptz` can store the value exactly.
/// <https://github.com/postgres/postgres/blob/REL_17_STABLE/src/include/datatype/timestamp.h>
pub fn is_storable_timestamp(value: Instant) -> bool {
    const MINIMUM_SECONDS: i64 = -210_866_803_200;
    const END_SECONDS: i64 = 9_224_318_016_000;
    (MINIMUM_SECONDS..END_SECONDS).contains(&value.epoch_seconds()) && value.truncated_to_micros() == value
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cursors_round_trip_only_within_their_scope() {
        let scope = cursor_scope(&["postings", "updated_at desc", "{}"]);
        let values = ["2026-09-22T00:00:00Z".to_owned(), "한글\0😀".to_owned()];
        let cursor = Cursor::encode(&scope, &values).unwrap();
        assert_eq!(cursor.decode::<2>(&scope).unwrap(), values);
        assert!(cursor.decode::<1>(&scope).is_err());
        assert!(cursor.decode::<3>(&scope).is_err());
        assert!(cursor.decode::<2>(&cursor_scope(&["postings", "updated_at desc{}"])).is_err());
        assert_ne!(cursor_scope(&["ab", "c"]), cursor_scope(&["a", "bc"]));

        let mut corrupted = cursor.0.clone().into_bytes();
        corrupted[5] = if corrupted[5] == b'A' { b'B' } else { b'A' };
        for token in [String::from_utf8(corrupted).unwrap(), cursor.0.clone() + "=", String::new(), "A".repeat(2049)] {
            assert_eq!(Cursor(token).decode::<2>(&scope), Err(ConnectionError::InvalidCursor));
        }
        assert!(Cursor::encode(&scope, &["a".repeat(2048)]).is_err());
    }

    #[test]
    fn page_sizes_are_bounded() {
        assert_eq!(ConnectionRequest::new(None, None).unwrap().first(), 20);
        for first in [0, -1, 101] {
            assert_eq!(ConnectionRequest::new(Some(first), None), Err(ConnectionError::InvalidPage));
        }
    }

    #[test]
    fn storable_timestamps_match_postgres_bounds_and_precision() {
        let storable = |text: &str| is_storable_timestamp(text.parse().unwrap());
        assert!(storable("-4713-11-24T00:00:00Z"));
        assert!(!storable("-4713-11-23T23:59:59.999999Z"));
        assert!(storable("+294276-12-31T23:59:59.999999Z"));
        assert!(!storable("+294277-01-01T00:00:00Z"));
        assert!(!storable("2026-09-22T00:00:00.000000001Z"));
    }
}
