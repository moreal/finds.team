use std::collections::BTreeMap;

use finds_domain::Invalid;
use finds_domain::career::SourceProvider;
use finds_domain::identity::{UserId, UserRole};
use finds_domain::time::Instant;
use uuid::Uuid;

use crate::actor::Actor;
use crate::command::TraceIds;
use crate::require;

finds_domain::named_enum! {
    /// Names are the persisted ledger values.
    pub enum AuditAction {
        RoleGranted => "role.granted",
        RoleRevoked => "role.revoked",
        CareerSiteRegistered => "career_site.registered",
        CareerSiteSettingsChanged => "career_site.settings_changed",
        ManualCrawlTriggered => "crawl.manually_triggered",
        PasskeyRegistered => "passkey.registered",
        PasskeyRemoved => "passkey.removed",
        PasskeyRenamed => "passkey.renamed",
        RecoveryCodeRotated => "recovery_code.rotated",
        AccountRecoveryCompleted => "recovery.completed",
        SessionRevoked => "session.revoked",
        AdminConfigurationChanged => "admin_configuration.changed",
    }
}

impl AuditAction {
    fn detail_key(self) -> Option<&'static str> {
        match self {
            Self::RoleGranted | Self::RoleRevoked => Some("role"),
            Self::CareerSiteRegistered => Some("provider"),
            Self::CareerSiteSettingsChanged => Some("enabled"),
            _ => None,
        }
    }
}

finds_domain::named_enum! {
    pub enum AuditOutcome {
        Succeeded => "succeeded",
    }
}

finds_domain::named_enum! {
    pub enum AuditActorKind {
        User => "USER",
        System => "SYSTEM",
    }
}

/// Only action-specific, categorical fields may enter the ledger.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AuditDetails(BTreeMap<String, String>);

impl AuditDetails {
    pub fn new(action: AuditAction, fields: BTreeMap<String, String>) -> Result<Self, Invalid> {
        for (key, value) in &fields {
            require(action.detail_key() == Some(key), "Unsupported audit detail key")?;
            let valid = match key.as_str() {
                "role" => UserRole::from_name(value).is_some(),
                "provider" => SourceProvider::from_name(value).is_some(),
                "enabled" => matches!(value.as_str(), "true" | "false"),
                _ => false,
            };
            require(valid, "Unsupported audit detail value")?;
        }
        Ok(Self(fields))
    }

    pub fn role(role: UserRole) -> Self {
        Self(BTreeMap::from([("role".into(), role.name().into())]))
    }

    pub fn provider(provider: SourceProvider) -> Self {
        Self(BTreeMap::from([("provider".into(), provider.name().into())]))
    }

    pub fn fields(&self) -> &BTreeMap<String, String> {
        &self.0
    }
}

fn valid_target_type(value: &str) -> bool {
    value.starts_with(|c: char| c.is_ascii_lowercase())
        && value.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
}

fn valid_target_id(value: &str) -> bool {
    (1..=128).contains(&value.len()) && value.bytes().all(|b| b.is_ascii_alphanumeric() || b":_-".contains(&b))
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AuditTarget {
    pub kind: &'static str,
    pub id: String,
}

impl AuditTarget {
    pub fn user(id: UserId) -> Self {
        Self { kind: "user", id: id.0.to_string() }
    }

    pub fn career_site(id: finds_domain::career::CareerSiteId) -> Self {
        Self { kind: "career_site", id: id.value().to_string() }
    }

    pub fn crawl_run(id: crate::crawl::CrawlRunId) -> Self {
        Self { kind: "crawl_run", id: id.value().to_string() }
    }
}

/// A successful business change to append to the ledger.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AuditEvent {
    pub id: Uuid,
    pub occurred_at: Instant,
    pub actor: Actor,
    pub action: AuditAction,
    pub target: AuditTarget,
    pub trace: TraceIds,
    pub details: AuditDetails,
}

impl AuditEvent {
    pub const SCHEMA_VERSION: i32 = 1;
}

/// Historical identity only; a ledger row cannot reconstruct live roles or session credentials.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AuditRecord {
    pub id: Uuid,
    pub occurred_at: Instant,
    pub actor_kind: AuditActorKind,
    pub actor_user_id: Option<UserId>,
    pub action: AuditAction,
    pub target_type: String,
    pub target_id: String,
    pub outcome: AuditOutcome,
    pub details: AuditDetails,
}

/// `from` is inclusive and `until` is exclusive.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct AuditFilter {
    pub actor_user_id: Option<UserId>,
    pub actor_kind: Option<AuditActorKind>,
    pub action: Option<AuditAction>,
    pub target_type: Option<String>,
    pub target_id: Option<String>,
    pub from: Option<Instant>,
    pub until: Option<Instant>,
}

impl AuditFilter {
    pub fn validated(self) -> Result<Self, Invalid> {
        let ordered = self.from.zip(self.until).is_none_or(|(from, until)| from < until);
        require(ordered, "Audit range must not be empty")?;
        require(self.target_id.is_none() || self.target_type.is_some(), "Audit target ID requires its type")?;
        require(self.target_type.as_deref().is_none_or(valid_target_type), "Audit target type must be a stable name")?;
        require(self.target_id.as_deref().is_none_or(valid_target_id), "Audit target ID must be a stable opaque ID")?;
        Ok(self)
    }
}

/// Denied or suspicious requests, recorded separately from successful business changes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SecurityEventAction {
    RegistrationDenied,
    CrawlDenied,
    AuthorizationDenied,
    OtpFailed,
    WebauthnFailed,
    ChallengeReplay,
    AuthThrottled,
}

impl SecurityEventAction {
    pub fn name(self) -> &'static str {
        match self {
            Self::RegistrationDenied => "career_site.registration_denied",
            Self::CrawlDenied => "crawl.trigger_denied",
            Self::AuthorizationDenied => "identity.authorization_denied",
            Self::OtpFailed => "identity.otp_failed",
            Self::WebauthnFailed => "identity.webauthn_failed",
            Self::ChallengeReplay => "identity.challenge_replay",
            Self::AuthThrottled => "identity.throttled",
        }
    }

    pub fn reason(self) -> &'static str {
        match self {
            Self::RegistrationDenied | Self::CrawlDenied | Self::AuthorizationDenied => "FORBIDDEN",
            Self::OtpFailed => "INVALID_OTP",
            Self::WebauthnFailed => "AUTHENTICATION_FAILED",
            Self::ChallengeReplay => "CHALLENGE_REPLAY",
            Self::AuthThrottled => "THROTTLED",
        }
    }
}

/// Categorical data only: no request bodies, contact addresses or authentication material.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SecurityEvent {
    pub id: Uuid,
    pub occurred_at: Instant,
    pub action: SecurityEventAction,
    pub actor_user_id: Option<UserId>,
    pub trace: TraceIds,
    pub career_site_id: Option<finds_domain::career::CareerSiteId>,
}

impl SecurityEvent {
    pub fn anonymous(action: SecurityEventAction, occurred_at: Instant, trace: TraceIds) -> Self {
        Self { id: Uuid::new_v4(), occurred_at, action, actor_user_id: None, trace, career_site_id: None }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn details_accept_only_the_actions_categorical_fields() {
        let details = |action, key: &str, value: &str| {
            AuditDetails::new(action, BTreeMap::from([(key.to_owned(), value.to_owned())]))
        };
        assert_eq!(details(AuditAction::RoleGranted, "role", "ADMIN").unwrap(), AuditDetails::role(UserRole::Admin));
        assert!(details(AuditAction::CareerSiteSettingsChanged, "enabled", "true").is_ok());
        for (action, key, value) in [
            (AuditAction::RoleGranted, "role", "root"),
            (AuditAction::RoleGranted, "email", "a@example.test"),
            (AuditAction::PasskeyRemoved, "role", "ADMIN"),
            (AuditAction::CareerSiteRegistered, "provider", "OTHER"),
            (AuditAction::CareerSiteSettingsChanged, "enabled", "yes"),
        ] {
            assert!(details(action, key, value).is_err());
        }
    }

    #[test]
    fn filters_reject_empty_ranges_and_unstable_targets() {
        let at = Instant::from_epoch_seconds;
        let target = |kind: Option<&str>, id: Option<&str>| AuditFilter {
            target_type: kind.map(str::to_owned),
            target_id: id.map(str::to_owned),
            ..AuditFilter::default()
        };
        assert!(target(Some("career_site"), Some("1")).validated().is_ok());
        assert!(target(None, Some("1")).validated().is_err());
        assert!(target(Some("Career"), None).validated().is_err());
        assert!(target(Some("user"), Some("a b")).validated().is_err());
        let range = AuditFilter { from: Some(at(2)), until: Some(at(2)), ..AuditFilter::default() };
        assert!(range.validated().is_err());
    }
}
