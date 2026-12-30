use base64::Engine;
use base64::prelude::BASE64_URL_SAFE_NO_PAD;
use finds_application::crawl::CrawlRunId;
use finds_domain::career::CareerSiteId;
use finds_domain::identity::UserId;
use finds_domain::posting::JobPostingId;
use necrassrs::Id;
use uuid::Uuid;

use crate::error::Rejection;

const MAX_ENCODED_LENGTH: usize = 128;

fn encode(kind: &str, value: impl std::fmt::Display) -> String {
    BASE64_URL_SAFE_NO_PAD.encode(format!("v1:{kind}:{value}"))
}

fn decode(id: &str) -> Option<(String, String)> {
    if id.len() > MAX_ENCODED_LENGTH {
        return None;
    }
    let text = String::from_utf8(BASE64_URL_SAFE_NO_PAD.decode(id).ok()?).ok()?;
    let (kind, value) = text.strip_prefix("v1:")?.split_once(':')?;
    Some((kind.to_owned(), value.to_owned()))
}

/// Opaque Relay node identities. Each identity has exactly one accepted encoding.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NodeId {
    JobPosting(JobPostingId),
    CareerSite(CareerSiteId),
    User(UserId),
    Skill(u32),
    CrawlRun(CrawlRunId),
    AuditEvent(Uuid),
}

impl NodeId {
    pub fn encode(self) -> String {
        match self {
            Self::JobPosting(id) => encode("JobPosting", id.value()),
            Self::CareerSite(id) => encode("CareerSite", id.value()),
            Self::User(id) => encode("User", id.0),
            Self::Skill(id) => encode("Skill", id),
            Self::CrawlRun(id) => encode("CrawlRun", id.value()),
            Self::AuditEvent(id) => encode("AuditEvent", id),
        }
    }

    pub fn decode(id: &str) -> Result<Self, Rejection> {
        Self::parse(id).filter(|node| node.encode() == id).ok_or(Rejection::INVALID_ID)
    }

    fn parse(id: &str) -> Option<Self> {
        let (kind, value) = decode(id)?;
        Some(match kind.as_str() {
            "JobPosting" => Self::JobPosting(JobPostingId::new(value.parse().ok()?).ok()?),
            "CareerSite" => Self::CareerSite(CareerSiteId::new(value.parse().ok()?).ok()?),
            "User" => Self::User(UserId(value.parse().ok()?)),
            "Skill" => Self::Skill(value.parse().ok().filter(|id| *id > 0)?),
            "CrawlRun" => Self::CrawlRun(CrawlRunId::new(value.parse().ok()?).ok()?),
            "AuditEvent" => Self::AuditEvent(value.parse().ok()?),
            _ => return None,
        })
    }
}

impl From<NodeId> for Id {
    fn from(id: NodeId) -> Self {
        id.encode().into()
    }
}

pub fn career_site_id(id: &str) -> Result<CareerSiteId, Rejection> {
    match NodeId::decode(id)? {
        NodeId::CareerSite(id) => Ok(id),
        _ => Err(Rejection::INVALID_ID),
    }
}

/// Things an account manages. Their references are opaque but are neither nodes nor credentials.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ManagedKind {
    Passkey,
    Session,
}

impl ManagedKind {
    fn name(self) -> &'static str {
        match self {
            Self::Passkey => "Passkey",
            Self::Session => "Session",
        }
    }
}

pub fn encode_management_id(kind: ManagedKind, id: Uuid) -> String {
    encode(kind.name(), id)
}

pub fn decode_management_id(kind: ManagedKind, id: &str) -> Option<Uuid> {
    let (actual, value) = decode(id)?;
    let uuid = value.parse().ok()?;
    (actual == kind.name() && encode_management_id(kind, uuid) == id).then_some(uuid)
}

#[cfg(test)]
mod tests {
    use super::*;

    const UUID: Uuid = Uuid::from_u128(0xa6c5b651_4c67_4c17_aa5c_6476f3a1c111);

    fn raw(text: &str) -> String {
        BASE64_URL_SAFE_NO_PAD.encode(text)
    }

    #[test]
    fn node_ids_have_fixed_round_tripping_encodings() {
        let nodes = [
            (NodeId::JobPosting(JobPostingId::new(123).unwrap()), "v1:JobPosting:123"),
            (NodeId::CareerSite(CareerSiteId::new(i64::MAX).unwrap()), "v1:CareerSite:9223372036854775807"),
            (NodeId::User(UserId(UUID)), "v1:User:a6c5b651-4c67-4c17-aa5c-6476f3a1c111"),
            (NodeId::Skill(1), "v1:Skill:1"),
            (NodeId::CrawlRun(CrawlRunId::new(9).unwrap()), "v1:CrawlRun:9"),
            (NodeId::AuditEvent(UUID), "v1:AuditEvent:a6c5b651-4c67-4c17-aa5c-6476f3a1c111"),
        ];
        for (node, text) in nodes {
            assert_eq!(node.encode(), raw(text));
            assert_eq!(NodeId::decode(&raw(text)), Ok(node));
        }
        assert_eq!(NodeId::CareerSite(CareerSiteId::new(1).unwrap()).encode(), "djE6Q2FyZWVyU2l0ZTox");
    }

    #[test]
    fn malformed_noncanonical_and_out_of_range_ids_are_rejected() {
        let invalid = [
            "v2:CareerSite:1",
            "v1:Unknown:1",
            "v1:careersite:1",
            "v1:CareerSite",
            "v1:CareerSite:1:2",
            "v1:CareerSite:0",
            "v1:CareerSite:-1",
            "v1:CareerSite:+1",
            "v1:CareerSite:01",
            "v1:CareerSite: 1",
            "v1:CareerSite:9223372036854775808",
            "v1:Skill:0",
            "v1:User:123",
            "v1:User:A6C5B651-4C67-4C17-AA5C-6476F3A1C111",
            "v1:User:a6c5b6514c674c17aa5c6476f3a1c111",
        ];
        for text in invalid {
            assert_eq!(NodeId::decode(&raw(text)), Err(Rejection::INVALID_ID), "{text}");
        }
        let aliases = [
            "",
            "1",
            "djE6Q2FyZWVyU2l0ZTox=",
            " djE6Q2FyZWVyU2l0ZTox",
            "djE6Q2FyZWVyU2l0ZTo+",
            "djE6Q2FyZWVyU2l0ZToxMh",
        ];
        for id in aliases {
            assert_eq!(NodeId::decode(id), Err(Rejection::INVALID_ID), "{id}");
        }
        assert!(NodeId::decode(&"A".repeat(10_000)).is_err());
    }

    #[test]
    fn management_ids_are_typed_and_separate_from_nodes() {
        let passkey = encode_management_id(ManagedKind::Passkey, UUID);
        assert_eq!(passkey, raw("v1:Passkey:a6c5b651-4c67-4c17-aa5c-6476f3a1c111"));
        assert_eq!(decode_management_id(ManagedKind::Passkey, &passkey), Some(UUID));
        assert_eq!(decode_management_id(ManagedKind::Session, &passkey), None);
        assert_eq!(decode_management_id(ManagedKind::Passkey, &passkey.to_lowercase()), None);
        assert!(NodeId::decode(&passkey).is_err());
        assert!(career_site_id(&NodeId::User(UserId(UUID)).encode()).is_err());
    }
}
