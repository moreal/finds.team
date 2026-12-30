use std::time::Duration;

use async_trait::async_trait;
use finds_domain::career::{CareerSite, CareerSiteId, CrawlSettings, SiteUrl, SourceProvider};
use finds_domain::crawl::CrawlHistory;
use finds_domain::identity::{CredentialId, EmailAddress, User, UserId};
use finds_domain::time::Instant;
use finds_domain::uri::SiteHost;
use uuid::Uuid;

use super::*;
use crate::Result;
use crate::audit::AuditEvent;
use crate::command::{CommandRequest, CommandRequestKey, CommandReservation, StoredCommandResult};
use crate::crawl::CrawlRunId;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NewCareerSite {
    pub canonical_base_url: SiteUrl,
    pub provider: SourceProvider,
    pub display_name: String,
    pub crawl_settings: CrawlSettings,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SiteInsertion {
    Inserted(CareerSite),
    Duplicate(CareerSite),
}

#[async_trait]
pub trait Transactions: Send + Sync {
    async fn begin(&self) -> Result<Box<dyn Transaction>>;
}

/// One short atomic unit of work. Dropping it rolls everything back, and a failed operation makes
/// a later [`Transaction::commit`] fail. Provider discovery, WebAuthn verification, DNS and mail
/// delivery happen outside.
///
/// Every identity mutation requires the account's [`Transaction::lock_user`] to be held. The lock
/// also covers addresses without an account, so concurrent enrollment, one-time-code consumption
/// and completion serialize.
#[async_trait]
pub trait Transaction: Send {
    /// Fails when a reserved command was not completed.
    async fn commit(self: Box<Self>) -> Result<()>;

    /// Atomically reserves the key. A concurrent loser waits for the winner, then replays its
    /// result or reserves after its rollback. A different hash conflicts.
    async fn reserve_command(&mut self, request: &CommandRequest) -> Result<CommandReservation>;

    /// Completes a key reserved by this transaction exactly once.
    async fn complete_command(&mut self, key: &CommandRequestKey, result: &StoredCommandResult) -> Result<()>;

    async fn append_audit(&mut self, event: &AuditEvent) -> Result<()>;

    async fn enqueue_mail(&mut self, metadata: &MailPayloadMetadata, plaintext: &[u8], now: Instant) -> Result<()>;

    async fn site(&mut self, id: CareerSiteId) -> Result<Option<CareerSite>>;

    async fn site_by_host(&mut self, host: &SiteHost) -> Result<Option<CareerSite>>;

    async fn insert_site(&mut self, site: &NewCareerSite) -> Result<SiteInsertion>;

    async fn latest_crawl_history(&mut self, site_id: CareerSiteId) -> Result<Option<CrawlHistory>>;

    async fn acquire_crawl_lease(
        &mut self,
        site_id: CareerSiteId,
        owner: &str,
        now: Instant,
        ttl: Duration,
    ) -> Result<bool>;

    async fn start_crawl(&mut self, site_id: CareerSiteId, started_at: Instant) -> Result<CrawlRunId>;

    async fn lock_user(&mut self, email: &EmailAddress) -> Result<Option<User>>;

    async fn user(&mut self, id: UserId) -> Result<Option<User>>;

    /// A stable random public WebAuthn handle, unrelated to the email address and account ID.
    async fn user_handle(&mut self, id: UserId) -> Result<Option<Vec<u8>>>;

    async fn save_user(&mut self, user: &User) -> Result<()>;

    async fn otp_state(
        &mut self,
        email: &EmailAddress,
        purpose: VerificationPurpose,
    ) -> Result<Option<OtpAccountState>>;

    async fn save_otp_state(&mut self, state: &OtpAccountState) -> Result<()>;

    async fn credential(&mut self, id: &CredentialId) -> Result<Option<PasskeyCredential>>;

    async fn credentials(&mut self, user_id: UserId) -> Result<Vec<PasskeyCredential>>;

    /// `false` when the globally unique credential already exists; existing data stays intact.
    async fn insert_credential(&mut self, credential: &PasskeyCredential) -> Result<bool>;

    async fn remove_credential(&mut self, id: &CredentialId) -> Result<()>;

    async fn rename_credential(&mut self, id: &CredentialId, label: &str) -> Result<()>;

    /// Compare-and-update after cryptographic verification. Counters that stay zero are permitted.
    async fn record_credential_use(&mut self, id: &CredentialId, usage: CredentialUse) -> Result<bool>;

    /// The opaque management identity of a credential the user owns or owned.
    async fn credential_management_id(&mut self, user_id: UserId, id: &CredentialId) -> Result<Option<Uuid>>;

    async fn restricted_session(&mut self, id: RestrictedSessionId) -> Result<Option<RestrictedSession>>;

    async fn save_restricted_session(&mut self, session: &RestrictedSession) -> Result<()>;

    async fn invalidate_restricted_sessions(
        &mut self,
        user_id: UserId,
        scope: RestrictedSessionScope,
        now: Instant,
    ) -> Result<()>;

    /// Bounded deletion after the replay window, skipping locked rows.
    async fn purge_restricted_sessions(&mut self, now: Instant, limit: u32) -> Result<u64>;

    async fn recovery_code(&mut self, user_id: UserId) -> Result<Option<RecoveryCodeHash>>;

    async fn save_recovery_code(&mut self, code: &RecoveryCodeHash) -> Result<()>;

    async fn session(&mut self, id: UserSessionId) -> Result<Option<UserSession>>;

    async fn sessions(&mut self, user_id: UserId) -> Result<Vec<UserSession>>;

    async fn save_session(&mut self, session: &UserSession) -> Result<()>;

    async fn revoke_session(&mut self, id: UserSessionId, now: Instant) -> Result<()>;

    async fn revoke_sessions(&mut self, user_id: UserId, now: Instant, except: Option<UserSessionId>) -> Result<()>;

    async fn save_challenge(&mut self, challenge: &WebauthnChallenge) -> Result<()>;

    /// Consumes once, matching every trusted binding and the expiry.
    async fn consume_challenge(&mut self, expected: &WebauthnChallenge, now: Instant) -> Result<bool>;

    /// Bounded maintenance; registration rows are removed with their restricted session.
    async fn purge_challenges(&mut self, now: Instant, limit: u32) -> Result<u64>;
}
