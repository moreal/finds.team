//! In-memory adapters and deterministic secrets for tests.
//!
//! [`InMemoryStore`] serializes whole transactions, which is stronger than PostgreSQL's per-key
//! arbitration; concurrency still needs tests against a real database.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use async_trait::async_trait;
use finds_domain::career::{CareerSite, CareerSiteId};
use finds_domain::crawl::{CrawlHistory, SyncPlan};
use finds_domain::identity::{CredentialId, EmailAddress, User, UserId};
use finds_domain::posting::JobPosting;
use finds_domain::time::Instant;
use finds_domain::uri::SiteHost;
use hmac::{Hmac, Mac};
use sha2::Sha256;
use tokio::sync::OwnedMutexGuard;
use uuid::Uuid;

use crate::audit::{AuditEvent, SecurityEvent};
use crate::command::*;
use crate::crawl::{CrawlChangeCounts, CrawlFailure, CrawlLease, CrawlRunId};
use crate::ports::*;
use crate::wire::{put_utf, take_utf};
use crate::{Error, Result};

#[derive(Clone, Debug)]
pub struct StoredCommand {
    pub request: CommandRequest,
    pub result: Option<StoredCommandResult>,
}

#[derive(Clone, Debug)]
pub struct EnqueuedMail {
    pub metadata: MailPayloadMetadata,
    pub plaintext: Vec<u8>,
}

impl EnqueuedMail {
    /// The code [`InMemoryNotifier`] enqueued.
    pub fn code(&self) -> VerificationCode {
        let mut input = self.plaintext.as_slice();
        take_utf(&mut input).expect("recipient");
        VerificationCode::new(&take_utf(&mut input).expect("code")).expect("valid code")
    }
}

#[derive(Clone, Debug)]
pub struct CrawlRun {
    pub id: CrawlRunId,
    pub site_id: CareerSiteId,
    pub failure: Option<CrawlFailure>,
    pub completed: Option<(SyncPlan, usize)>,
}

#[derive(Clone, Debug, Default)]
pub struct State {
    pub sites: Vec<CareerSite>,
    pub postings: Vec<JobPosting>,
    pub histories: HashMap<CareerSiteId, CrawlHistory>,
    pub runs: Vec<CrawlRun>,
    pub leases: HashMap<CareerSiteId, String>,
    pub commands: HashMap<CommandRequestKey, StoredCommand>,
    pub audit: Vec<AuditEvent>,
    pub mail: Vec<EnqueuedMail>,
    pub users: BTreeMap<UserId, User>,
    pub handles: HashMap<UserId, Vec<u8>>,
    pub otp: Vec<OtpAccountState>,
    pub credentials: Vec<PasskeyCredential>,
    pub management_ids: HashMap<CredentialId, (UserId, Uuid)>,
    pub restricted_sessions: Vec<RestrictedSession>,
    pub recovery_codes: HashMap<UserId, RecoveryCodeHash>,
    pub sessions: Vec<UserSession>,
    pub challenges: HashMap<Uuid, (WebauthnChallenge, Option<Instant>)>,
}

/// Failures to inject into later operations.
#[derive(Clone, Copy, Debug, Default)]
pub struct Faults {
    pub audit: bool,
    pub completion: bool,
}

#[derive(Clone, Default)]
pub struct InMemoryStore {
    state: Arc<tokio::sync::Mutex<State>>,
    faults: Arc<Mutex<Faults>>,
}

impl InMemoryStore {
    pub async fn state(&self) -> State {
        self.state.lock().await.clone()
    }

    pub async fn edit<T>(&self, change: impl FnOnce(&mut State) -> T) -> T {
        change(&mut *self.state.lock().await)
    }

    /// Whether no transaction is open.
    pub fn is_idle(&self) -> bool {
        self.state.try_lock().is_ok()
    }

    pub fn inject(&self, faults: Faults) {
        *self.faults.lock().unwrap_or_else(PoisonError::into_inner) = faults;
    }

    fn faults(&self) -> Faults {
        *self.faults.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

#[async_trait]
impl Transactions for InMemoryStore {
    async fn begin(&self) -> Result<Box<dyn Transaction>> {
        let committed = self.state.clone().lock_owned().await;
        let working = committed.clone();
        Ok(Box::new(InMemoryTransaction {
            committed,
            working,
            faults: self.faults(),
            locks: HashSet::new(),
            reserved: HashSet::new(),
        }))
    }
}

struct InMemoryTransaction {
    committed: OwnedMutexGuard<State>,
    working: State,
    faults: Faults,
    locks: HashSet<String>,
    reserved: HashSet<CommandRequestKey>,
}

fn ensure(condition: bool, message: &'static str) -> Result<()> {
    if condition { Ok(()) } else { Err(Error::Invariant(message)) }
}

impl InMemoryTransaction {
    fn require_lock(&self, id: UserId) -> Result<()> {
        let user = self.working.users.get(&id).ok_or(Error::Invariant("Unknown account"))?;
        self.require_email_lock(user.email())
    }

    fn require_email_lock(&self, email: &EmailAddress) -> Result<()> {
        ensure(self.locks.contains(email.normalized()), "Identity mutation requires the account lock")
    }

    fn credential_index(&self, id: &CredentialId) -> Option<usize> {
        self.working.credentials.iter().position(|credential| credential.material.id() == id)
    }
}

#[async_trait]
impl Transaction for InMemoryTransaction {
    async fn commit(mut self: Box<Self>) -> Result<()> {
        ensure(self.reserved.is_empty(), "Uncompleted command reservation")?;
        *self.committed = self.working;
        Ok(())
    }

    async fn reserve_command(&mut self, request: &CommandRequest) -> Result<CommandReservation> {
        if let Some(stored) = self.working.commands.get(&request.key) {
            let result = stored.result.clone().ok_or(Error::Invariant("Command already reserved"))?;
            let same = stored.request.request_hash == request.request_hash;
            return Ok(if same { CommandReservation::Replay(result) } else { CommandReservation::Conflict });
        }
        self.working.commands.insert(request.key.clone(), StoredCommand { request: request.clone(), result: None });
        self.reserved.insert(request.key.clone());
        Ok(CommandReservation::Reserved)
    }

    async fn complete_command(&mut self, key: &CommandRequestKey, result: &StoredCommandResult) -> Result<()> {
        ensure(self.reserved.remove(key), "Command was not reserved by this transaction")?;
        self.working.commands.get_mut(key).expect("reserved command").result = Some(result.clone());
        Ok(())
    }

    async fn append_audit(&mut self, event: &AuditEvent) -> Result<()> {
        if self.faults.audit {
            return Err(Error::Infrastructure("audit unavailable".into()));
        }
        self.working.audit.push(event.clone());
        Ok(())
    }

    async fn enqueue_mail(&mut self, metadata: &MailPayloadMetadata, plaintext: &[u8], now: Instant) -> Result<()> {
        ensure(metadata.expires_at > now, "Mail payload must expire in the future")?;
        self.working.mail.push(EnqueuedMail { metadata: metadata.clone(), plaintext: plaintext.to_vec() });
        Ok(())
    }

    async fn site(&mut self, id: CareerSiteId) -> Result<Option<CareerSite>> {
        Ok(self.working.sites.iter().find(|site| site.id == id).cloned())
    }

    async fn site_by_host(&mut self, host: &SiteHost) -> Result<Option<CareerSite>> {
        Ok(self.working.sites.iter().find(|site| site.canonical_base_url.host() == host).cloned())
    }

    async fn insert_site(&mut self, site: &NewCareerSite) -> Result<SiteInsertion> {
        if let Some(existing) = self.site_by_host(site.canonical_base_url.host()).await? {
            return Ok(SiteInsertion::Duplicate(existing));
        }
        let id = CareerSiteId::new(self.working.sites.len() as i64 + 1)?;
        let inserted = CareerSite::new(
            id,
            site.canonical_base_url.clone(),
            site.provider,
            site.display_name.clone(),
            site.crawl_settings,
            None,
        )?;
        self.working.sites.push(inserted.clone());
        Ok(SiteInsertion::Inserted(inserted))
    }

    async fn latest_crawl_history(&mut self, site_id: CareerSiteId) -> Result<Option<CrawlHistory>> {
        Ok(self.working.histories.get(&site_id).copied())
    }

    async fn acquire_crawl_lease(
        &mut self,
        site_id: CareerSiteId,
        owner: &str,
        _now: Instant,
        _ttl: Duration,
    ) -> Result<bool> {
        if self.working.leases.contains_key(&site_id) {
            return Ok(false);
        }
        self.working.leases.insert(site_id, owner.to_owned());
        Ok(true)
    }

    async fn start_crawl(&mut self, site_id: CareerSiteId, _started_at: Instant) -> Result<CrawlRunId> {
        let id = CrawlRunId::new(self.working.runs.len() as i64 + 1)?;
        self.working.runs.push(CrawlRun { id, site_id, failure: None, completed: None });
        Ok(id)
    }

    async fn lock_user(&mut self, email: &EmailAddress) -> Result<Option<User>> {
        self.locks.insert(email.normalized().to_owned());
        Ok(self.working.users.values().find(|user| user.email().normalized() == email.normalized()).cloned())
    }

    async fn user(&mut self, id: UserId) -> Result<Option<User>> {
        Ok(self.working.users.get(&id).cloned())
    }

    async fn user_handle(&mut self, id: UserId) -> Result<Option<Vec<u8>>> {
        Ok(self.working.handles.get(&id).cloned())
    }

    async fn save_user(&mut self, user: &User) -> Result<()> {
        self.require_email_lock(user.email())?;
        self.working.users.insert(user.id(), user.clone());
        self.working.handles.entry(user.id()).or_insert_with(|| Uuid::new_v4().as_bytes().to_vec());
        Ok(())
    }

    async fn otp_state(
        &mut self,
        email: &EmailAddress,
        purpose: VerificationPurpose,
    ) -> Result<Option<OtpAccountState>> {
        let normalized = email.normalized();
        let matching = |state: &&OtpAccountState| state.email.normalized() == normalized && state.purpose == purpose;
        Ok(self.working.otp.iter().find(matching).cloned())
    }

    async fn save_otp_state(&mut self, state: &OtpAccountState) -> Result<()> {
        self.require_email_lock(&state.email)?;
        let normalized = state.email.normalized();
        self.working.otp.retain(|old| old.email.normalized() != normalized || old.purpose != state.purpose);
        self.working.otp.push(state.clone());
        Ok(())
    }

    async fn credential(&mut self, id: &CredentialId) -> Result<Option<PasskeyCredential>> {
        Ok(self.credential_index(id).map(|index| self.working.credentials[index].clone()))
    }

    async fn credentials(&mut self, user_id: UserId) -> Result<Vec<PasskeyCredential>> {
        Ok(self.working.credentials.iter().filter(|credential| credential.user_id == user_id).cloned().collect())
    }

    async fn insert_credential(&mut self, credential: &PasskeyCredential) -> Result<bool> {
        self.require_lock(credential.user_id)?;
        if self.credential_index(credential.material.id()).is_some() {
            return Ok(false);
        }
        self.working.credentials.push(credential.clone());
        let id = credential.material.id().clone();
        self.working.management_ids.insert(id, (credential.user_id, Uuid::new_v4()));
        Ok(true)
    }

    async fn remove_credential(&mut self, id: &CredentialId) -> Result<()> {
        if let Some(index) = self.credential_index(id) {
            self.require_lock(self.working.credentials[index].user_id)?;
            self.working.credentials.remove(index);
        }
        Ok(())
    }

    async fn rename_credential(&mut self, id: &CredentialId, label: &str) -> Result<()> {
        let index = self.credential_index(id).ok_or(Error::Invariant("Unknown credential"))?;
        self.require_lock(self.working.credentials[index].user_id)?;
        self.working.credentials[index].label = label.to_owned();
        Ok(())
    }

    async fn record_credential_use(&mut self, id: &CredentialId, usage: CredentialUse) -> Result<bool> {
        let Some(index) = self.credential_index(id) else { return Ok(false) };
        let credential = &self.working.credentials[index];
        self.require_lock(credential.user_id)?;
        let old = &credential.material;
        let expected = usage.expected_signature_count;
        let advances = usage.signature_count > expected || (usage.signature_count == 0 && expected == 0);
        if old.signature_count() != expected
            || !advances
            || usage.used_at < credential.last_used_at.unwrap_or(credential.created_at)
        {
            return Ok(false);
        }
        let Ok(material) = PasskeyMaterial::new(
            id.clone(),
            old.public_key_cose().to_vec(),
            usage.signature_count,
            old.transports().clone(),
            old.backup_eligible(),
            usage.backed_up,
        ) else {
            return Ok(false);
        };
        let credential = &mut self.working.credentials[index];
        credential.material = material;
        credential.last_used_at = Some(usage.used_at);
        Ok(true)
    }

    async fn credential_management_id(&mut self, user_id: UserId, id: &CredentialId) -> Result<Option<Uuid>> {
        let owned = self.working.management_ids.get(id).filter(|(owner, _)| *owner == user_id);
        Ok(owned.map(|(_, management_id)| *management_id))
    }

    async fn restricted_session(&mut self, id: RestrictedSessionId) -> Result<Option<RestrictedSession>> {
        Ok(self.working.restricted_sessions.iter().find(|session| session.id == id).cloned())
    }

    async fn save_restricted_session(&mut self, session: &RestrictedSession) -> Result<()> {
        self.require_lock(session.user_id)?;
        self.working.restricted_sessions.retain(|old| old.id != session.id);
        self.working.restricted_sessions.push(session.clone());
        Ok(())
    }

    async fn invalidate_restricted_sessions(
        &mut self,
        user_id: UserId,
        scope: RestrictedSessionScope,
        now: Instant,
    ) -> Result<()> {
        self.require_lock(user_id)?;
        for session in &mut self.working.restricted_sessions {
            if session.user_id == user_id && session.scope == scope {
                session.invalidated_at.get_or_insert(now);
            }
        }
        Ok(())
    }

    async fn purge_restricted_sessions(&mut self, now: Instant, limit: u32) -> Result<u64> {
        let sessions = &self.working.restricted_sessions;
        let expired: Vec<_> = sessions
            .iter()
            .filter(|session| now >= session.replay_expires_at())
            .map(|session| session.id)
            .take(limit as usize)
            .collect();
        self.working.restricted_sessions.retain(|session| !expired.contains(&session.id));
        self.working
            .challenges
            .retain(|_, (challenge, _)| !challenge.restricted_session.is_some_and(|(_, id)| expired.contains(&id)));
        Ok(expired.len() as u64)
    }

    async fn recovery_code(&mut self, user_id: UserId) -> Result<Option<RecoveryCodeHash>> {
        Ok(self.working.recovery_codes.get(&user_id).cloned())
    }

    async fn save_recovery_code(&mut self, code: &RecoveryCodeHash) -> Result<()> {
        self.require_lock(code.user_id)?;
        self.working.recovery_codes.insert(code.user_id, code.clone());
        Ok(())
    }

    async fn session(&mut self, id: UserSessionId) -> Result<Option<UserSession>> {
        Ok(self.working.sessions.iter().find(|session| session.id == id).cloned())
    }

    async fn sessions(&mut self, user_id: UserId) -> Result<Vec<UserSession>> {
        Ok(self.working.sessions.iter().filter(|session| session.user_id == user_id).cloned().collect())
    }

    async fn save_session(&mut self, session: &UserSession) -> Result<()> {
        self.require_lock(session.user_id)?;
        self.working.sessions.retain(|old| old.id != session.id);
        self.working.sessions.push(session.clone());
        Ok(())
    }

    async fn revoke_session(&mut self, id: UserSessionId, now: Instant) -> Result<()> {
        if let Some(session) = self.session(id).await? {
            self.require_lock(session.user_id)?;
        }
        for session in self.working.sessions.iter_mut().filter(|session| session.id == id) {
            session.revoked_at.get_or_insert(now);
        }
        Ok(())
    }

    async fn revoke_sessions(&mut self, user_id: UserId, now: Instant, except: Option<UserSessionId>) -> Result<()> {
        self.require_lock(user_id)?;
        for session in &mut self.working.sessions {
            if session.user_id == user_id && Some(session.id) != except {
                session.revoked_at.get_or_insert(now);
            }
        }
        Ok(())
    }

    async fn save_challenge(&mut self, challenge: &WebauthnChallenge) -> Result<()> {
        if let Some((user_id, _)) = challenge.restricted_session {
            self.require_lock(user_id)?;
        }
        ensure(!self.working.challenges.contains_key(&challenge.id), "Ceremony already exists")?;
        self.working.challenges.insert(challenge.id, (challenge.clone(), None));
        Ok(())
    }

    async fn consume_challenge(&mut self, expected: &WebauthnChallenge, now: Instant) -> Result<bool> {
        let bound_session_usable = match expected.restricted_session {
            Some((_, id)) => self.restricted_session(id).await?.is_some_and(|session| session.is_usable(now)),
            None => true,
        };
        match self.working.challenges.get_mut(&expected.id) {
            Some((actual, consumed @ None))
                if actual == expected
                    && bound_session_usable
                    && (actual.created_at..actual.expires_at).contains(&now) =>
            {
                *consumed = Some(now);
                Ok(true)
            }
            _ => Ok(false),
        }
    }

    async fn purge_challenges(&mut self, now: Instant, _limit: u32) -> Result<u64> {
        let before = self.working.challenges.len();
        let retained_since = now.saturating_sub(Duration::from_secs(86_400));
        self.working.challenges.retain(|_, (challenge, _)| {
            challenge.restricted_session.is_some() || challenge.expires_at > retained_since
        });
        Ok((before - self.working.challenges.len()) as u64)
    }
}

#[async_trait]
impl CrawlStore for InMemoryStore {
    async fn enabled_sites(&self) -> Result<Vec<CareerSite>> {
        Ok(self.state().await.sites.into_iter().filter(|site| site.crawl_settings.enabled()).collect())
    }

    async fn latest_history(&self, site_id: CareerSiteId) -> Result<Option<CrawlHistory>> {
        Ok(self.state().await.histories.get(&site_id).copied())
    }

    async fn site_postings(&self, site_id: CareerSiteId) -> Result<Vec<JobPosting>> {
        let postings = self.state().await.postings;
        Ok(postings.into_iter().filter(|posting| posting.career_site_id == site_id).collect())
    }

    async fn fail_run(&self, run_id: CrawlRunId, failure: &CrawlFailure, _finished_at: Instant) -> Result<()> {
        self.edit(|state| {
            for run in state.runs.iter_mut().filter(|run| run.id == run_id) {
                run.failure = Some(failure.clone());
            }
        })
        .await;
        Ok(())
    }

    async fn complete_run(
        &self,
        run_id: CrawlRunId,
        lease: &CrawlLease,
        plan: &SyncPlan,
        fetched: usize,
        _finished_at: Instant,
    ) -> Result<CrawlChangeCounts> {
        if self.faults().completion {
            return Err(Error::Infrastructure("database\nunavailable".into()));
        }
        self.edit(|state| {
            ensure(state.leases.get(&lease.site_id) == Some(&lease.owner), "Crawl lease was lost")?;
            for run in state.runs.iter_mut().filter(|run| run.id == run_id) {
                run.completed = Some((plan.clone(), fetched));
            }
            Ok(CrawlChangeCounts { fetched: fetched as i32, ..CrawlChangeCounts::default() })
        })
        .await
    }

    async fn release_lease(&self, lease: &CrawlLease) -> Result<()> {
        self.edit(|state| {
            if state.leases.get(&lease.site_id) == Some(&lease.owner) {
                state.leases.remove(&lease.site_id);
            }
        })
        .await;
        Ok(())
    }
}

/// Records events, or fails when [`RecordingSecurityEvents::unavailable`].
#[derive(Default)]
pub struct RecordingSecurityEvents {
    unavailable: bool,
    events: Mutex<Vec<SecurityEvent>>,
}

impl RecordingSecurityEvents {
    pub fn unavailable() -> Self {
        Self { unavailable: true, ..Self::default() }
    }

    pub fn events(&self) -> Vec<SecurityEvent> {
        self.events.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }
}

#[async_trait]
impl SecurityEventLog for RecordingSecurityEvents {
    async fn append(&self, event: &SecurityEvent) -> Result<()> {
        if self.unavailable {
            return Err(Error::Infrastructure("Security event storage unavailable".into()));
        }
        self.events.lock().unwrap_or_else(PoisonError::into_inner).push(event.clone());
        Ok(())
    }
}

pub struct ManualClock(Mutex<Instant>);

impl ManualClock {
    pub fn new(now: Instant) -> Self {
        Self(Mutex::new(now))
    }

    pub fn set(&self, now: Instant) {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner) = now;
    }
}

impl Clock for ManualClock {
    fn now(&self) -> Instant {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Zero bytes, a chosen number and sequential identifiers.
pub struct PredictableRandom {
    pub number: AtomicU32,
    next_id: AtomicU64,
}

impl Default for PredictableRandom {
    fn default() -> Self {
        Self { number: AtomicU32::new(42), next_id: AtomicU64::new(100) }
    }
}

impl SecureRandom for PredictableRandom {
    fn fill(&self, bytes: &mut [u8]) {
        bytes.fill(0);
    }

    fn below(&self, bound: u32) -> u32 {
        self.number.load(Ordering::Relaxed) % bound
    }

    fn uuid(&self) -> Uuid {
        Uuid::from_u128(self.next_id.fetch_add(1, Ordering::Relaxed).into())
    }
}

/// Real HMACs with public keys, including version selection and purpose separation.
pub struct PublicKeyHashes {
    pub active_version: AtomicU32,
}

impl Default for PublicKeyHashes {
    fn default() -> Self {
        Self { active_version: AtomicU32::new(1) }
    }
}

impl PublicKeyHashes {
    fn digest(version: i32, purpose: IdentityHashPurpose, binding: &str, value: &str) -> KeyedIdentityHash {
        let key = format!("public-test-key-{}-{version}", purpose.name());
        let mut framed = Vec::new();
        for part in [binding, value] {
            put_utf(&mut framed, part).expect("short test input");
        }
        let mut mac = Hmac::<Sha256>::new_from_slice(key.as_bytes()).expect("any key length");
        mac.update(&framed);
        KeyedIdentityHash { pepper_version: version, bytes: mac.finalize().into_bytes().into() }
    }
}

impl IdentityHashes for PublicKeyHashes {
    fn hash(&self, purpose: IdentityHashPurpose, binding: &str, value: &str) -> KeyedIdentityHash {
        let active = self.active_version.load(Ordering::Relaxed) as i32;
        Self::digest(if purpose == IdentityHashPurpose::CommandScope { 1 } else { active }, purpose, binding, value)
    }

    fn matches(&self, expected: &KeyedIdentityHash, purpose: IdentityHashPurpose, binding: &str, value: &str) -> bool {
        *expected == Self::digest(expected.pepper_version, purpose, binding, value)
    }
}

/// Enqueues the recipient and code as plaintext, then fails when `unavailable` is set.
#[derive(Default)]
pub struct InMemoryNotifier {
    pub unavailable: std::sync::atomic::AtomicBool,
}

#[async_trait]
impl VerificationCodeNotifier for InMemoryNotifier {
    async fn deliver(&self, transaction: &mut dyn Transaction, delivery: VerificationDelivery<'_>) -> Result<()> {
        let metadata = MailPayloadMetadata {
            id: mail::MailMessageId(delivery.id),
            purpose: delivery.purpose,
            expires_at: delivery.expires_at,
            correlation_id: delivery.correlation_id,
        };
        let mut payload = Vec::new();
        put_utf(&mut payload, delivery.recipient.value())?;
        put_utf(&mut payload, delivery.code.as_str())?;
        let issued_at = delivery.expires_at.saturating_sub(Duration::from_secs(600));
        transaction.enqueue_mail(&metadata, &payload, issued_at).await?;
        ensure(!self.unavailable.load(Ordering::Relaxed), "Simulated notification failure")
    }
}
