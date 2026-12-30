use std::collections::BTreeSet;
use std::fmt;
use std::time::Duration;

use finds_domain::Invalid;
use finds_domain::identity::{CredentialId, EmailAddress, UserId, UserRole};
use finds_domain::text::is_blank;
use finds_domain::time::Instant;
use uuid::Uuid;

use crate::require;

/// An HMAC-SHA-256 digest and the version of the key that produced it; never plaintext.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct KeyedIdentityHash {
    pub pepper_version: i32,
    pub bytes: [u8; 32],
}

impl fmt::Debug for KeyedIdentityHash {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "KeyedIdentityHash(v{}, <redacted>)", self.pepper_version)
    }
}

finds_domain::named_enum! {
    /// Names are HMAC inputs and must not change.
    pub enum IdentityHashPurpose {
        EnrollmentOtp => "ENROLLMENT_OTP",
        RecoveryOtp => "RECOVERY_OTP",
        RecoveryCode => "RECOVERY_CODE",
        CommandScope => "COMMAND_SCOPE",
        WebauthnChallenge => "WEBAUTHN_CHALLENGE",
        WebauthnSessionBinding => "WEBAUTHN_SESSION_BINDING",
    }
}

/// HMAC-SHA-256 over unambiguously framed purpose, binding and value, with a key per purpose.
///
/// `matches` selects the stored key version and compares in constant time. Command-scope keys must
/// stay stable through the command retention window, including across rotations.
pub trait IdentityHashes: Send + Sync {
    fn hash(&self, purpose: IdentityHashPurpose, binding: &str, value: &str) -> KeyedIdentityHash;

    fn matches(&self, expected: &KeyedIdentityHash, purpose: IdentityHashPurpose, binding: &str, value: &str) -> bool;
}

finds_domain::named_enum! {
    pub enum VerificationPurpose {
        Enrollment => "ENROLLMENT",
        Recovery => "RECOVERY",
    }
}

#[derive(Clone, PartialEq, Eq)]
pub struct VerificationCode(String);

impl VerificationCode {
    pub fn new(value: &str) -> Result<Self, Invalid> {
        require(
            value.len() == 8 && value.bytes().all(|b| b.is_ascii_digit()),
            "Verification code must contain eight digits",
        )?;
        Ok(Self(value.to_owned()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for VerificationCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("VerificationCode(<redacted>)")
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OtpChallenge {
    pub delivery_id: Uuid,
    pub hash: KeyedIdentityHash,
    pub expires_at: Instant,
    pub consumed_at: Option<Instant>,
}

/// Failures survive challenge replacement and expiry; only a successful verification resets them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OtpAccountState {
    pub email: EmailAddress,
    pub purpose: VerificationPurpose,
    pub consecutive_failures: i32,
    pub challenge: Option<OtpChallenge>,
    /// Expiry permits another attempt without resetting `consecutive_failures`.
    pub locked_until: Option<Instant>,
    pub last_issued_at: Option<Instant>,
}

impl OtpAccountState {
    pub fn new(email: EmailAddress, purpose: VerificationPurpose) -> Self {
        Self { email, purpose, consecutive_failures: 0, challenge: None, locked_until: None, last_issued_at: None }
    }

    pub fn is_locked(&self, now: Instant) -> bool {
        self.locked_until.is_some_and(|until| now < until)
    }
}

macro_rules! redacted_id {
    ($(#[$meta:meta])* $name:ident) => {
        $(#[$meta])*
        #[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
        pub struct $name(pub Uuid);

        impl fmt::Debug for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(concat!(stringify!($name), "(<redacted>)"))
            }
        }
    };
}

redacted_id!(
    /// A server-side binding reference, never the HTTP session cookie or a bearer credential.
    RestrictedSessionId
);
redacted_id!(
    /// A stable management reference, never an HTTP session cookie or bearer secret.
    UserSessionId
);

finds_domain::named_enum! {
    pub enum RestrictedSessionScope {
        Enrollment => "ENROLLMENT",
        Recovery => "RECOVERY",
        AdditionalPasskey => "ADDITIONAL_PASSKEY",
    }
}

/// Permission to register one Passkey. This is never an ordinary authenticated session.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RestrictedSession {
    pub id: RestrictedSessionId,
    pub user_id: UserId,
    pub scope: RestrictedSessionScope,
    pub created_at: Instant,
    pub expires_at: Instant,
    pub invalidated_at: Option<Instant>,
}

impl RestrictedSession {
    const LIFETIME: Duration = Duration::from_secs(600);
    const REPLAY_RETENTION: Duration = Duration::from_secs(86_400);

    pub fn begin(id: RestrictedSessionId, user_id: UserId, scope: RestrictedSessionScope, now: Instant) -> Self {
        let expires_at = now.saturating_add(Self::LIFETIME);
        Self { id, user_id, scope, created_at: now, expires_at, invalidated_at: None }
    }

    pub fn is_usable(&self, now: Instant) -> bool {
        self.invalidated_at.is_none() && (self.created_at..self.expires_at).contains(&now)
    }

    /// Until then a completed command may be replayed, though the session authorizes nothing new.
    pub fn replay_expires_at(&self) -> Instant {
        self.expires_at.saturating_add(Self::REPLAY_RETENTION)
    }
}

/// Public credential data. The application does not interpret the COSE key or transports.
#[derive(Clone, PartialEq, Eq)]
pub struct PasskeyMaterial {
    id: CredentialId,
    public_key_cose: Vec<u8>,
    signature_count: u32,
    transports: BTreeSet<String>,
    backup_eligible: bool,
    backed_up: bool,
}

impl PasskeyMaterial {
    pub fn new(
        id: CredentialId,
        public_key_cose: Vec<u8>,
        signature_count: u32,
        transports: BTreeSet<String>,
        backup_eligible: bool,
        backed_up: bool,
    ) -> Result<Self, Invalid> {
        require(!public_key_cose.is_empty(), "Invalid credential material")?;
        require(!backed_up || backup_eligible, "Invalid credential backup state")?;
        Ok(Self { id, public_key_cose, signature_count, transports, backup_eligible, backed_up })
    }

    pub fn id(&self) -> &CredentialId {
        &self.id
    }

    pub fn public_key_cose(&self) -> &[u8] {
        &self.public_key_cose
    }

    pub fn signature_count(&self) -> u32 {
        self.signature_count
    }

    pub fn transports(&self) -> &BTreeSet<String> {
        &self.transports
    }

    pub fn backup_eligible(&self) -> bool {
        self.backup_eligible
    }

    pub fn backed_up(&self) -> bool {
        self.backed_up
    }
}

impl fmt::Debug for PasskeyMaterial {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("PasskeyMaterial(<redacted>)")
    }
}

/// The outcome of a ceremony whose RP ID, origin, challenge, session binding and user verification
/// already passed cryptographic verification. Never build this directly from a request.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VerifiedPasskeyRegistration {
    pub user_id: UserId,
    pub session_id: RestrictedSessionId,
    pub material: PasskeyMaterial,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PasskeyCredential {
    pub user_id: UserId,
    pub material: PasskeyMaterial,
    pub created_at: Instant,
    pub label: String,
    pub last_used_at: Option<Instant>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CredentialUse {
    pub expected_signature_count: u32,
    pub signature_count: u32,
    pub backed_up: bool,
    pub used_at: Instant,
}

/// A normal Passkey-authenticated session.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UserSession {
    pub id: UserSessionId,
    pub user_id: UserId,
    pub created_at: Instant,
    pub expires_at: Instant,
    pub authenticated_at: Instant,
    pub revoked_at: Option<Instant>,
}

impl UserSession {
    pub fn is_usable(&self, now: Instant) -> bool {
        self.revoked_at.is_none() && (self.created_at..self.expires_at).contains(&now)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RecoveryCodeHash {
    pub user_id: UserId,
    pub hash: KeyedIdentityHash,
    pub created_at: Instant,
}

/// Roles for an address whose ownership was verified. USER is always included.
pub trait InitialRolePolicy: Send + Sync {
    fn roles_for(&self, verified_email: &EmailAddress) -> BTreeSet<UserRole>;
}

finds_domain::named_enum! {
    pub enum WebauthnChallengePurpose {
        Registration => "REGISTRATION",
        Authentication => "AUTHENTICATION",
    }
}

/// Neither the raw challenge nor the HTTP session token is persisted.
#[derive(Clone, PartialEq, Eq)]
pub struct WebauthnChallenge {
    pub id: Uuid,
    pub purpose: WebauthnChallengePurpose,
    pub rp_id: String,
    pub hash: KeyedIdentityHash,
    pub session_binding: KeyedIdentityHash,
    /// The restricted session that authorizes a registration; absent for authentication.
    pub restricted_session: Option<(UserId, RestrictedSessionId)>,
    pub created_at: Instant,
    pub expires_at: Instant,
}

impl WebauthnChallenge {
    pub fn validated(self) -> Result<Self, Invalid> {
        require(self.expires_at > self.created_at && !is_blank(&self.rp_id), "Invalid ceremony lifetime or RP")?;
        Ok(self)
    }
}

impl fmt::Debug for WebauthnChallenge {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("WebauthnChallenge(<redacted>)")
    }
}
