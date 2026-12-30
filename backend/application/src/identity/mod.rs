mod enrollment;
mod management;
mod recovery;
#[cfg(test)]
mod tests;

use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::Duration;

use base64::Engine;
use base64::prelude::BASE64_STANDARD;
use finds_domain::identity::{EmailAddress, RecoveryCode, User, UserId, UserRole, UserStatus};
use finds_domain::text::{trim, utf16_len};
use finds_domain::time::Instant;
use zeroize::Zeroizing;

use crate::actor::{Actor, SessionPrincipal, UserActor};
use crate::audit::{AuditAction, AuditDetails, AuditEvent, AuditTarget};
use crate::command::*;
use crate::ports::*;
use crate::{Error, Result};

pub use management::{RotateRecoveryCodeResult, SecurityChange};

const OTP_LIFETIME: Duration = Duration::from_secs(600);
const OTP_LOCK: Duration = Duration::from_secs(900);
const OTP_FAILURES_BEFORE_LOCK: i32 = 5;

/// Accounts, Passkeys, recovery and sessions.
///
/// Methods that take a [`Transaction`] run inside a ceremony the caller owns, so that consuming a
/// challenge and its effect commit together; every other method is one complete transaction.
pub struct Identity {
    pub transactions: Arc<dyn Transactions>,
    pub clock: Arc<dyn Clock>,
    pub random: Arc<dyn SecureRandom>,
    pub hashes: Arc<dyn IdentityHashes>,
    pub notifier: Arc<dyn VerificationCodeNotifier>,
    pub initial_roles: Arc<dyn InitialRolePolicy>,
}

/// Grants ADMIN to exact verified addresses and USER to everyone.
pub struct AdministratorAllowlist(BTreeSet<String>);

impl AdministratorAllowlist {
    pub fn new(emails: impl IntoIterator<Item = EmailAddress>) -> Self {
        Self(emails.into_iter().map(|email| email.normalized().to_owned()).collect())
    }
}

impl InitialRolePolicy for AdministratorAllowlist {
    fn roles_for(&self, verified_email: &EmailAddress) -> BTreeSet<UserRole> {
        let mut roles = BTreeSet::from([UserRole::User]);
        if self.0.contains(verified_email.normalized()) {
            roles.insert(UserRole::Admin);
        }
        roles
    }
}

#[derive(Clone, Debug)]
pub struct CompletePasskeyCommand {
    pub registration: VerifiedPasskeyRegistration,
    pub metadata: CommandMetadata,
    pub label: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CompletePasskeyResult {
    /// The only time the recovery code is available in plaintext.
    Completed {
        user_id: UserId,
        recovery_code: RecoveryCode,
    },
    AlreadyCompleted(UserId),
    Rejected,
    IdempotencyConflict,
}

struct RestrictedCeremony {
    user: User,
    session: RestrictedSession,
    label: String,
    now: Instant,
}

enum Reservation {
    New(CommandRequestKey),
    Replay(StoredCommandResult),
    Conflict,
}

/// Locks an existing account until the transaction ends.
async fn lock_account(tx: &mut dyn Transaction, id: UserId) -> Result<Option<User>> {
    match tx.user(id).await? {
        Some(user) => tx.lock_user(user.email()).await,
        None => Ok(None),
    }
}

/// Whether the principal's stored account and session still authorize it.
async fn is_authorized(
    tx: &mut dyn Transaction,
    principal: &SessionPrincipal,
    user: Option<&User>,
    now: Instant,
) -> Result<bool> {
    let Some(user) = user.filter(|user| user.status() == UserStatus::Active && user.id() == principal.actor.user_id)
    else {
        return Ok(false);
    };
    Ok(tx.session(principal.session_id).await?.is_some_and(|session| {
        session.user_id == user.id()
            && session.is_usable(now)
            && session.authenticated_at == principal.actor.authenticated_at
            && principal.actor.authenticated_at <= now
    }))
}

/// Locks the account and requires recent authentication by a current administrator.
pub(crate) async fn authorize_administrator(
    tx: &mut dyn Transaction,
    principal: &SessionPrincipal,
    clock: &dyn Clock,
) -> Result<bool> {
    if !principal.actor.is_administrator() {
        return Ok(false);
    }
    let user = lock_account(tx, principal.actor.user_id).await?;
    let now = clock.now();
    Ok(principal.actor.has_recent_authentication(now)
        && is_authorized(tx, principal, user.as_ref(), now).await?
        && user.is_some_and(|user| user.roles().contains(&UserRole::Admin)))
}

fn passkey_label(label: &str) -> Option<String> {
    let trimmed = trim(label);
    ((1..=80).contains(&utf16_len(trimmed)) && !label.contains(char::is_control)).then(|| trimmed.to_owned())
}

/// Every persisted field; the fingerprint must change when any of them does.
fn material_semantics(material: &PasskeyMaterial) -> Semantics {
    Semantics::fields([
        ("id", material.id().as_str().into()),
        ("publicKeyCose", BASE64_STANDARD.encode(material.public_key_cose()).into()),
        ("signatureCount", i64::from(material.signature_count()).into()),
        ("transports", Semantics::List(material.transports().iter().map(|value| value.as_str().into()).collect())),
        ("backupEligible", material.backup_eligible().into()),
        ("backedUp", material.backed_up().into()),
    ])
}

async fn reserve(
    tx: &mut dyn Transaction,
    scope: String,
    operation: &'static str,
    metadata: &CommandMetadata,
    semantics: &Semantics,
    now: Instant,
    retention: CommandRetention,
) -> Result<Reservation> {
    let key = CommandRequestKey::new(scope, operation, metadata.idempotency_key)?;
    let request = CommandRequest { key: key.clone(), request_hash: semantics.hash(), created_at: now, retention };
    Ok(match tx.reserve_command(&request).await? {
        CommandReservation::Reserved => Reservation::New(key),
        CommandReservation::Replay(stored) => Reservation::Replay(stored),
        CommandReservation::Conflict => Reservation::Conflict,
    })
}

impl Identity {
    /// Queues a code unless the address is ineligible or cooling down. Callers always get the same
    /// answer, so the response cannot reveal whether an account exists.
    async fn request_code(
        &self,
        email: &EmailAddress,
        purpose: VerificationPurpose,
        metadata: &CommandMetadata,
    ) -> Result<()> {
        let (operation, hash_purpose, reissue_after) = match purpose {
            VerificationPurpose::Enrollment => {
                ("enrollment.otp.request", IdentityHashPurpose::EnrollmentOtp, Duration::ZERO)
            }
            VerificationPurpose::Recovery => {
                ("recovery.otp.request", IdentityHashPurpose::RecoveryOtp, Duration::from_secs(60))
            }
        };
        let digest = self.hashes.hash(IdentityHashPurpose::CommandScope, email.normalized(), "");
        let scope = format!("{}:v{}:{}", purpose.name(), digest.pepper_version, hex::encode(digest.bytes));
        let semantics = Semantics::fields([("scope", scope.as_str().into()), ("purpose", purpose.name().into())]);

        let mut tx = self.transactions.begin().await?;
        let user = tx.lock_user(email).await?;
        let now = self.clock.now();
        let key =
            match reserve(&mut *tx, scope, operation, metadata, &semantics, now, CommandRetention::Ordinary).await? {
                Reservation::New(key) => key,
                Reservation::Conflict => return tx.commit().await,
                Reservation::Replay(stored) => {
                    if stored.outcome_of(operation)? != "ACCEPTED" {
                        return Err(Error::UnsupportedCommandResult);
                    }
                    return tx.commit().await;
                }
            };
        let eligible = match (purpose, &user) {
            (VerificationPurpose::Enrollment, user) => {
                user.as_ref().is_none_or(|user| user.status() == UserStatus::PendingPasskey)
            }
            (VerificationPurpose::Recovery, Some(user)) => {
                user.status() == UserStatus::Active && tx.recovery_code(user.id()).await?.is_some()
            }
            (VerificationPurpose::Recovery, None) => false,
        };
        if eligible {
            let state =
                tx.otp_state(email, purpose).await?.unwrap_or_else(|| OtpAccountState::new(email.clone(), purpose));
            let cooling_down = state.last_issued_at.is_some_and(|issued| now < issued.saturating_add(reissue_after));
            if !state.is_locked(now) && !cooling_down {
                let code = VerificationCode::new(&format!("{:08}", self.random.below(100_000_000)))?;
                let challenge = OtpChallenge {
                    delivery_id: self.random.uuid(),
                    hash: self.hashes.hash(hash_purpose, email.normalized(), code.as_str()),
                    expires_at: now.saturating_add(OTP_LIFETIME),
                    consumed_at: None,
                };
                tx.save_otp_state(&OtpAccountState { challenge: Some(challenge), last_issued_at: Some(now), ..state })
                    .await?;
                let delivery = VerificationDelivery {
                    id: challenge.delivery_id,
                    recipient: email,
                    purpose,
                    code: &code,
                    expires_at: challenge.expires_at,
                    correlation_id: metadata.trace.correlation_id,
                };
                self.notifier.deliver(&mut *tx, delivery).await?;
            }
        }
        tx.complete_command(&key, &StoredCommandResult::new(operation, "ACCEPTED")).await?;
        tx.commit().await
    }

    /// Loads the restricted session a verified registration is bound to and locks its account.
    async fn restricted_ceremony(
        &self,
        tx: &mut dyn Transaction,
        command: &CompletePasskeyCommand,
        scope: RestrictedSessionScope,
    ) -> Result<Option<RestrictedCeremony>> {
        let registration = &command.registration;
        let Some(label) = passkey_label(&command.label) else { return Ok(None) };
        let Some(initial) = tx.restricted_session(registration.session_id).await? else { return Ok(None) };
        if initial.user_id != registration.user_id {
            return Ok(None);
        }
        let Some(user) = lock_account(tx, initial.user_id).await? else { return Ok(None) };
        let Some(session) = tx.restricted_session(registration.session_id).await? else { return Ok(None) };
        let now = self.clock.now();
        let bound = session.user_id == user.id() && session.scope == scope && now < session.replay_expires_at();
        Ok(bound.then_some(RestrictedCeremony { user, session, label, now }))
    }

    async fn issue_recovery_code(
        &self,
        tx: &mut dyn Transaction,
        user_id: UserId,
        now: Instant,
    ) -> Result<RecoveryCode> {
        let mut entropy = Zeroizing::new([0; 16]);
        self.random.fill(&mut *entropy);
        let code = RecoveryCode::from_bytes(*entropy);
        let hash = self.hashes.hash(IdentityHashPurpose::RecoveryCode, &user_id.0.to_string(), &code.format());
        tx.save_recovery_code(&RecoveryCodeHash { user_id, hash, created_at: now }).await?;
        Ok(code)
    }

    async fn begin_restricted_session(
        &self,
        tx: &mut dyn Transaction,
        user_id: UserId,
        scope: RestrictedSessionScope,
        now: Instant,
    ) -> Result<RestrictedSession> {
        let session = RestrictedSession::begin(RestrictedSessionId(self.random.uuid()), user_id, scope, now);
        tx.save_restricted_session(&session).await?;
        Ok(session)
    }

    /// A change the actor made to its own account.
    fn own_change(
        &self,
        actor: UserActor,
        action: AuditAction,
        metadata: &CommandMetadata,
        now: Instant,
    ) -> AuditEvent {
        AuditEvent {
            id: self.random.uuid(),
            occurred_at: now,
            target: AuditTarget::user(actor.user_id),
            actor: Actor::User(actor),
            action,
            trace: metadata.trace,
            details: AuditDetails::default(),
        }
    }
}

fn usable_challenge(state: &OtpAccountState, now: Instant) -> Option<OtpChallenge> {
    state
        .challenge
        .filter(|challenge| !state.is_locked(now) && challenge.consumed_at.is_none() && now < challenge.expires_at)
}

fn failed_attempt(state: OtpAccountState, now: Instant) -> OtpAccountState {
    let consecutive_failures = state.consecutive_failures.saturating_add(1);
    let locked_until = if consecutive_failures >= OTP_FAILURES_BEFORE_LOCK {
        Some(now.saturating_add(OTP_LOCK))
    } else {
        state.locked_until
    };
    OtpAccountState { consecutive_failures, locked_until, ..state }
}

fn consumed(state: OtpAccountState, challenge: OtpChallenge, now: Instant) -> OtpAccountState {
    let challenge = Some(OtpChallenge { consumed_at: Some(now), ..challenge });
    OtpAccountState { consecutive_failures: 0, locked_until: None, challenge, ..state }
}
