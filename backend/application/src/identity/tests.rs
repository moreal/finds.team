use std::collections::BTreeSet;
use std::sync::atomic::Ordering;

use finds_domain::identity::CredentialId;
use uuid::Uuid;

use super::*;
use crate::testing::*;

const USER: UserId = UserId(Uuid::from_u128(1));
const OTHER_USER: UserId = UserId(Uuid::from_u128(2));
const SESSION: UserSessionId = UserSessionId(Uuid::from_u128(11));
const OTHER_SESSION: UserSessionId = UserSessionId(Uuid::from_u128(12));

fn start() -> Instant {
    "2026-09-22T12:00:00Z".parse().unwrap()
}

fn after(seconds: u64) -> Instant {
    start().saturating_add(Duration::from_secs(seconds))
}

fn email() -> EmailAddress {
    EmailAddress::new("Person@Example.com").unwrap()
}

fn metadata() -> CommandMetadata {
    CommandMetadata { trace: TraceIds::random(), idempotency_key: Uuid::new_v4() }
}

fn credential(id: &str) -> CredentialId {
    CredentialId::new(id).unwrap()
}

#[derive(Clone)]
struct MaterialInput {
    id: &'static str,
    key: Vec<u8>,
    count: u32,
    transports: Vec<&'static str>,
    eligible: bool,
    backed_up: bool,
}

impl MaterialInput {
    fn new(id: &'static str) -> Self {
        Self { id, key: vec![1, 2, 3], count: 0, transports: vec!["internal"], eligible: true, backed_up: true }
    }

    fn build(&self) -> PasskeyMaterial {
        let transports = self.transports.iter().map(|value| value.to_string()).collect();
        PasskeyMaterial::new(
            credential(self.id),
            self.key.clone(),
            self.count,
            transports,
            self.eligible,
            self.backed_up,
        )
        .unwrap()
    }

    fn variations(&self) -> [Self; 5] {
        let base = || self.clone();
        [
            Self { key: vec![4], ..base() },
            Self { count: 1, ..base() },
            Self { transports: vec!["usb"], ..base() },
            Self { backed_up: false, ..base() },
            Self { eligible: false, backed_up: false, ..base() },
        ]
    }
}

fn passkey(session: &RestrictedSession, id: &'static str) -> CompletePasskeyCommand {
    CompletePasskeyCommand {
        registration: VerifiedPasskeyRegistration {
            user_id: session.user_id,
            session_id: session.id,
            material: MaterialInput::new(id).build(),
        },
        metadata: metadata(),
        label: "Passkey".into(),
    }
}

struct Fixture {
    store: InMemoryStore,
    clock: Arc<ManualClock>,
    random: Arc<PredictableRandom>,
    hashes: Arc<PublicKeyHashes>,
    notifier: Arc<InMemoryNotifier>,
    identity: Arc<Identity>,
}

impl Fixture {
    fn new() -> Self {
        Self::with_administrators([])
    }

    fn with_administrators(emails: impl IntoIterator<Item = EmailAddress>) -> Self {
        let store = InMemoryStore::default();
        let clock = Arc::new(ManualClock::new(start()));
        let random = Arc::new(PredictableRandom::default());
        let hashes = Arc::new(PublicKeyHashes::default());
        let notifier = Arc::new(InMemoryNotifier::default());
        let identity = Arc::new(Identity {
            transactions: Arc::new(store.clone()),
            clock: clock.clone(),
            random: random.clone(),
            hashes: hashes.clone(),
            notifier: notifier.clone(),
            initial_roles: Arc::new(AdministratorAllowlist::new(emails)),
        });
        Self { store, clock, random, hashes, notifier, identity }
    }

    /// An active account with two Passkeys, two sessions and a saved recovery code.
    async fn active() -> Self {
        let f = Self::new();
        let hash = f.hashes.hash(IdentityHashPurpose::RecoveryCode, &USER.0.to_string(), &saved_code());
        f.store
            .edit(|state| {
                state.users.insert(USER, account(USER, "Person@Example.com", UserStatus::Active, &["old-1", "old-2"]));
                for id in ["old-1", "old-2"] {
                    state.credentials.push(PasskeyCredential {
                        user_id: USER,
                        material: MaterialInput::new(id).build(),
                        created_at: start(),
                        label: "Passkey".into(),
                        last_used_at: None,
                    });
                }
                state.recovery_codes.insert(USER, RecoveryCodeHash { user_id: USER, hash, created_at: start() });
                state.sessions = [SESSION, OTHER_SESSION].map(session).to_vec();
            })
            .await;
        f
    }

    async fn suspend(&self) {
        self.store
            .edit(|state| {
                for user in state.users.values_mut() {
                    let credentials = user.credentials().clone();
                    let credentials = if credentials.is_empty() { [credential("any")].into() } else { credentials };
                    *user = User::restore(
                        user.id(),
                        user.email().clone(),
                        UserStatus::Suspended,
                        user.roles().clone(),
                        credentials,
                    )
                    .unwrap();
                }
            })
            .await;
    }

    async fn make_administrator(&self) {
        self.store
            .edit(|state| {
                let admin = state.users[&USER].grant_role(UserRole::Admin).unwrap().unwrap();
                state.users.insert(USER, admin);
                let target = account(OTHER_USER, "target@example.com", UserStatus::Active, &["target"]);
                state.users.insert(OTHER_USER, target);
            })
            .await;
    }

    async fn code(&self) -> VerificationCode {
        self.store.state().await.mail.last().unwrap().code()
    }

    async fn verify_enrollment(&self, code: &str) -> Option<RestrictedSession> {
        self.identity.verify_enrollment_code(&email(), &VerificationCode::new(code).unwrap()).await.unwrap()
    }

    async fn enroll(&self) -> RestrictedSession {
        self.identity.request_enrollment_code(&email(), &metadata()).await.unwrap();
        self.verify_enrollment(self.code().await.as_str()).await.unwrap()
    }

    async fn complete_enrollment(&self, command: &CompletePasskeyCommand) -> Result<CompletePasskeyResult> {
        let mut tx = self.store.begin().await?;
        let result = self.identity.complete_enrollment(&mut *tx, command).await?;
        tx.commit().await?;
        Ok(result)
    }

    async fn request_recovery(&self) {
        self.identity.request_recovery_code(&email(), &metadata()).await.unwrap();
    }

    async fn verify_recovery(&self, otp: Option<&str>, code: Option<&str>) -> Option<RestrictedSession> {
        let otp = otp.map(|otp| VerificationCode::new(otp).unwrap());
        self.identity.verify_recovery_proofs(&email(), otp.as_ref(), code).await.unwrap()
    }

    async fn verify_valid_recovery(&self) -> Option<RestrictedSession> {
        self.verify_recovery(Some(self.code().await.as_str()), Some(&saved_code())).await
    }

    async fn begin_recovery(&self) -> RestrictedSession {
        self.request_recovery().await;
        self.verify_valid_recovery().await.unwrap()
    }

    async fn complete_recovery(&self, command: &CompletePasskeyCommand) -> Result<CompletePasskeyResult> {
        let mut tx = self.store.begin().await?;
        let result = self.identity.complete_recovery(&mut *tx, command).await?;
        tx.commit().await?;
        Ok(result)
    }

    async fn begin_additional(&self, principal: &SessionPrincipal) -> Option<RestrictedSession> {
        let mut tx = self.store.begin().await.unwrap();
        let session = self.identity.begin_additional_passkey(&mut *tx, principal).await.unwrap();
        tx.commit().await.unwrap();
        session
    }

    async fn register_additional(
        &self,
        principal: &SessionPrincipal,
        command: &CompletePasskeyCommand,
    ) -> Result<SecurityChange> {
        let mut tx = self.store.begin().await?;
        let result = self.identity.register_additional_passkey(&mut *tx, principal, command).await?;
        tx.commit().await?;
        Ok(result)
    }
}

fn saved_code() -> String {
    RecoveryCode::from_bytes([1; 16]).format()
}

fn account(id: UserId, email: &str, status: UserStatus, credentials: &[&str]) -> User {
    let credentials = credentials.iter().map(|id| credential(id));
    User::restore(id, EmailAddress::new(email).unwrap(), status, [UserRole::User], credentials).unwrap()
}

fn session(id: UserSessionId) -> UserSession {
    UserSession {
        id,
        user_id: USER,
        created_at: start(),
        expires_at: after(3600),
        authenticated_at: start(),
        revoked_at: None,
    }
}

fn principal() -> SessionPrincipal {
    let roles = BTreeSet::from([UserRole::User]);
    SessionPrincipal { actor: UserActor { user_id: USER, roles, authenticated_at: start() }, session_id: SESSION }
}

fn is_completed(result: &CompletePasskeyResult) -> bool {
    matches!(result, CompletePasskeyResult::Completed { .. })
}

#[tokio::test]
async fn enrollment_requests_look_the_same_for_every_account_state() {
    for status in [UserStatus::Active, UserStatus::Suspended] {
        let f = Fixture::active().await;
        if status == UserStatus::Suspended {
            f.suspend().await;
        }
        f.identity.request_enrollment_code(&email(), &metadata()).await.unwrap();
        let state = f.store.state().await;
        assert!(state.otp.is_empty() && state.mail.is_empty());
    }
    let f = Fixture::new();
    f.identity.request_enrollment_code(&email(), &metadata()).await.unwrap();
    assert!(f.store.state().await.users.is_empty(), "ownership is not verified yet");
}

#[tokio::test]
async fn enrollment_requests_store_only_a_keyed_hash_and_replay_without_a_second_effect() {
    let f = Fixture::new();
    let request = metadata();
    f.identity.request_enrollment_code(&email(), &request).await.unwrap();
    let state = f.store.state().await;
    let (otp, mail) = (&state.otp[0], &state.mail[0]);
    let challenge = otp.challenge.unwrap();
    assert_eq!(mail.code().as_str(), "00000042");
    assert_eq!((challenge.expires_at, mail.metadata.expires_at), (after(600), after(600)));
    assert_eq!(mail.metadata.id.0, challenge.delivery_id);
    assert_eq!(mail.metadata.correlation_id, request.trace.correlation_id);
    assert!(f.hashes.matches(&challenge.hash, IdentityHashPurpose::EnrollmentOtp, email().normalized(), "00000042"));
    assert!(!format!("{otp:?}").contains("00000042"));

    let retry = CommandMetadata { trace: TraceIds::random(), ..request };
    f.identity.request_enrollment_code(&EmailAddress::new("person@example.COM").unwrap(), &retry).await.unwrap();
    let state = f.store.state().await;
    assert_eq!(state.otp[0].challenge, Some(challenge));
    assert_eq!((state.mail.len(), state.commands.len()), (1, 1));
    let key = state.commands.keys().next().unwrap();
    assert!(key.scope().starts_with("ENROLLMENT:v1:") && !key.scope().contains("person"));
}

#[tokio::test]
async fn enrollment_failures_survive_reissue_and_lock_for_fifteen_minutes() {
    let f = Fixture::new();
    let request = || async { f.identity.request_enrollment_code(&email(), &metadata()).await.unwrap() };
    request().await;
    for _ in 0..3 {
        assert_eq!(f.verify_enrollment("99999999").await, None);
    }
    f.random.number.store(73, Ordering::Relaxed);
    request().await;
    assert_eq!(f.store.state().await.otp[0].consecutive_failures, 3);
    assert_eq!(f.verify_enrollment("00000042").await, None, "a reissue invalidates the old code");
    assert_eq!(f.verify_enrollment("99999999").await, None);
    assert_eq!(f.verify_enrollment("00000073").await, None, "locked after five failures");
    f.clock.set(after(899));
    request().await;
    assert_eq!(f.store.state().await.mail.len(), 2);
    f.clock.set(after(900));
    request().await;
    let state = f.store.state().await;
    assert_eq!((state.mail.len(), state.otp[0].consecutive_failures), (3, 5));
    assert!(state.users.is_empty() && state.restricted_sessions.is_empty());
    assert!(f.verify_enrollment("00000073").await.is_some());
    assert_eq!(f.store.state().await.otp[0].consecutive_failures, 0);
}

#[tokio::test]
async fn enrollment_codes_expire_and_are_consumed_once_with_their_original_key() {
    let f = Fixture::new();
    assert_eq!(f.verify_enrollment("00000042").await, None);
    f.identity.request_enrollment_code(&email(), &metadata()).await.unwrap();
    f.clock.set(after(600));
    assert_eq!(f.verify_enrollment("00000042").await, None);
    f.clock.set(start());
    f.hashes.active_version.store(2, Ordering::Relaxed);
    let session = f.verify_enrollment("00000042").await.unwrap();
    assert_eq!((session.scope, session.expires_at), (RestrictedSessionScope::Enrollment, after(600)));
    let user = f.store.state().await.users.into_values().next().unwrap();
    assert_eq!((user.status(), user.roles().len()), (UserStatus::PendingPasskey, 1));
    assert_eq!(f.verify_enrollment("00000042").await, None);
    assert_eq!(f.store.state().await.restricted_sessions.len(), 1);
}

#[tokio::test]
async fn completing_enrollment_activates_the_account_and_reveals_the_recovery_code_once() {
    let f = Fixture::new();
    let session = f.enroll().await;
    let command = CompletePasskeyCommand { label: "  Private laptop  ".into(), ..passkey(&session, "one") };
    let result = f.complete_enrollment(&command).await.unwrap();
    let CompletePasskeyResult::Completed { user_id, recovery_code } = &result else { panic!("{result:?}") };
    assert!(!format!("{result:?}").contains(&recovery_code.format()));
    let state = f.store.state().await;
    let user = &state.users[user_id];
    assert_eq!((user.status(), user.credentials().len()), (UserStatus::Active, 1));
    assert_eq!(state.credentials[0].label, "Private laptop");
    assert_eq!(state.restricted_sessions[0].invalidated_at, Some(start()));
    let hash = &state.recovery_codes[user_id].hash;
    let matches = |purpose| f.hashes.matches(hash, purpose, &user_id.0.to_string(), &recovery_code.format());
    assert!(matches(IdentityHashPurpose::RecoveryCode) && !matches(IdentityHashPurpose::EnrollmentOtp));
    let [audit] = state.audit.as_slice() else { panic!("one audit event") };
    assert_eq!((audit.action, audit.trace), (AuditAction::PasskeyRegistered, command.metadata.trace));
    assert_eq!((audit.target.kind, &audit.target.id), ("user", &user_id.0.to_string()));
    assert!(audit.details.fields().is_empty());
    assert!(!format!("{:?}", state.commands).contains("Private laptop"));

    let replayed = f.complete_enrollment(&command).await.unwrap();
    assert_eq!(replayed, CompletePasskeyResult::AlreadyCompleted(*user_id));
    let changed = CompletePasskeyCommand { label: "Other".into(), ..command.clone() };
    assert_eq!(f.complete_enrollment(&changed).await.unwrap(), CompletePasskeyResult::IdempotencyConflict);
    let later = CompletePasskeyCommand { metadata: metadata(), ..command.clone() };
    assert_eq!(f.complete_enrollment(&later).await.unwrap(), CompletePasskeyResult::Rejected);
    f.clock.set(after(600 + 86_399));
    assert_eq!(f.complete_enrollment(&command).await.unwrap(), replayed);
    f.clock.set(after(600 + 86_400));
    assert_eq!(f.complete_enrollment(&command).await.unwrap(), CompletePasskeyResult::Rejected);
    assert_eq!(f.store.state().await.audit.len(), 1);
}

#[tokio::test]
async fn completion_fingerprints_cover_every_credential_field() {
    let f = Fixture::new();
    let session = f.enroll().await;
    let mut command = passkey(&session, "one");
    command.registration.material =
        MaterialInput { transports: vec!["usb", "internal"], ..MaterialInput::new("one") }.build();
    assert!(is_completed(&f.complete_enrollment(&command).await.unwrap()));
    let reordered = MaterialInput { transports: vec!["internal", "usb"], ..MaterialInput::new("one") };
    command.registration.material = reordered.build();
    let replayed = CompletePasskeyResult::AlreadyCompleted(session.user_id);
    assert_eq!(f.complete_enrollment(&command).await.unwrap(), replayed);
    for changed in MaterialInput::new("one").variations().into_iter().chain([MaterialInput::new("two")]) {
        command.registration.material = changed.build();
        assert_eq!(f.complete_enrollment(&command).await.unwrap(), CompletePasskeyResult::IdempotencyConflict);
    }
    assert_eq!(f.store.state().await.credentials.len(), 1);
}

#[tokio::test]
async fn rejected_enrollments_change_nothing() {
    let f = Fixture::new();
    let session = f.enroll().await;
    let rejected = |command: CompletePasskeyCommand| {
        let f = &f;
        async move { assert_eq!(f.complete_enrollment(&command).await.unwrap(), CompletePasskeyResult::Rejected) }
    };
    for label in ["", "   ", "private\nlabel", &"a".repeat(81)] {
        rejected(CompletePasskeyCommand { label: label.into(), ..passkey(&session, "one") }).await;
    }
    let mut foreign = passkey(&session, "one");
    foreign.registration.user_id = OTHER_USER;
    rejected(foreign).await;
    let mut unknown = passkey(&session, "one");
    unknown.registration.session_id = RestrictedSessionId(Uuid::new_v4());
    rejected(unknown).await;
    f.store.edit(|state| state.restricted_sessions[0].scope = RestrictedSessionScope::Recovery).await;
    rejected(passkey(&session, "one")).await;
    f.store.edit(|state| state.restricted_sessions[0].scope = RestrictedSessionScope::Enrollment).await;
    f.clock.set(session.expires_at);
    rejected(passkey(&session, "one")).await;
    f.clock.set(start());

    let state = f.store.state().await;
    assert!(state.credentials.is_empty() && state.recovery_codes.is_empty() && state.audit.is_empty());
    assert_eq!(state.restricted_sessions[0].invalidated_at, None);
    let longest = CompletePasskeyCommand { label: "a".repeat(80), ..passkey(&session, "one") };
    assert!(is_completed(&f.complete_enrollment(&longest).await.unwrap()));

    let other = EmailAddress::new("other@example.com").unwrap();
    f.identity.request_enrollment_code(&other, &metadata()).await.unwrap();
    let code = f.code().await;
    let other = f.identity.verify_enrollment_code(&other, &code).await.unwrap().unwrap();
    rejected(passkey(&other, "one")).await;
    f.suspend().await;
    rejected(passkey(&other, "two")).await;
    assert_eq!(f.store.state().await.credentials.len(), 1);
}

#[tokio::test]
async fn administrators_are_allowlisted_exactly_and_only_at_completion() {
    let f = Fixture::with_administrators([EmailAddress::new("PERSON@example.com").unwrap()]);
    let session = f.enroll().await;
    assert!(!f.store.state().await.users[&session.user_id].roles().contains(&UserRole::Admin));
    assert!(is_completed(&f.complete_enrollment(&passkey(&session, "one")).await.unwrap()));
    assert!(f.store.state().await.users[&session.user_id].roles().contains(&UserRole::Admin));
    let policy = AdministratorAllowlist::new([email()]);
    let alias = EmailAddress::new("person+other@example.com").unwrap();
    assert_eq!(policy.roles_for(&alias), BTreeSet::from([UserRole::User]));
}

#[tokio::test]
async fn failed_side_effects_roll_back_everything_and_stay_retryable() {
    let f = Fixture::new();
    let request = metadata();
    f.notifier.unavailable.store(true, Ordering::Relaxed);
    assert!(f.identity.request_enrollment_code(&email(), &request).await.is_err());
    let state = f.store.state().await;
    assert!(state.otp.is_empty() && state.mail.is_empty() && state.commands.is_empty());
    f.notifier.unavailable.store(false, Ordering::Relaxed);
    f.identity.request_enrollment_code(&email(), &request).await.unwrap();

    let session = f.verify_enrollment("00000042").await.unwrap();
    let command = passkey(&session, "one");
    f.store.inject(Faults { audit: true, ..Faults::default() });
    assert!(f.complete_enrollment(&command).await.is_err());
    let state = f.store.state().await;
    assert_eq!(state.users[&session.user_id].status(), UserStatus::PendingPasskey);
    assert!(state.credentials.is_empty() && state.recovery_codes.is_empty() && state.commands.len() == 1);
    f.store.inject(Faults::default());
    assert!(is_completed(&f.complete_enrollment(&command).await.unwrap()));

    let f = Fixture::active().await;
    let session = f.begin_recovery().await;
    f.store.inject(Faults { audit: true, ..Faults::default() });
    assert!(f.complete_recovery(&passkey(&session, "new")).await.is_err());
    let state = f.store.state().await;
    assert_eq!(state.credentials.len(), 2);
    assert!(state.sessions.iter().all(|session| session.revoked_at.is_none()));
    f.store.inject(Faults::default());
    assert!(is_completed(&f.complete_recovery(&passkey(&session, "new")).await.unwrap()));
}

#[tokio::test]
async fn recovery_requests_hide_ineligible_accounts_and_cool_down() {
    let f = Fixture::active().await;
    let request = metadata();
    f.identity.request_recovery_code(&email(), &request).await.unwrap();
    f.identity.request_recovery_code(&email(), &request).await.unwrap();
    f.request_recovery().await;
    let unknown = EmailAddress::new("unknown@example.com").unwrap();
    f.identity.request_recovery_code(&unknown, &metadata()).await.unwrap();
    let state = f.store.state().await;
    assert_eq!((state.mail.len(), state.mail[0].metadata.purpose), (1, VerificationPurpose::Recovery));

    assert_eq!(f.verify_recovery(Some("99999999"), Some(&saved_code())).await, None);
    f.clock.set(after(60));
    f.random.number.store(73, Ordering::Relaxed);
    f.request_recovery().await;
    let state = f.store.state().await;
    assert_eq!((state.mail.len(), state.otp[0].consecutive_failures), (2, 1));
    assert_eq!(f.verify_recovery(Some("00000042"), Some(&saved_code())).await, None);
    f.suspend().await;
    f.clock.set(after(120));
    f.request_recovery().await;
    assert_eq!(f.store.state().await.mail.len(), 2);
}

#[tokio::test]
async fn recovery_needs_both_proofs_and_locks_after_five_failures() {
    let f = Fixture::active().await;
    f.request_recovery().await;
    let saved = saved_code();
    for (otp, code) in [
        (Some("00000042"), None),
        (None, Some(saved.as_str())),
        (Some("00000042"), Some("invalid")),
        (Some("99999999"), Some(saved.as_str())),
        (None, None),
    ] {
        assert_eq!(f.verify_recovery(otp, code).await, None);
    }
    assert_eq!(f.store.state().await.otp[0].consecutive_failures, 5);
    assert_eq!(f.verify_valid_recovery().await, None);
    f.clock.set(after(899));
    f.request_recovery().await;
    assert_eq!(f.store.state().await.mail.len(), 1);
    f.clock.set(after(900));
    let session = f.begin_recovery().await;
    assert_eq!((session.scope, session.expires_at), (RestrictedSessionScope::Recovery, after(1500)));
    let state = f.store.state().await;
    assert_eq!((state.otp[0].consecutive_failures, state.credentials.len()), (0, 2));
    assert_eq!(f.verify_valid_recovery().await, None);
}

#[tokio::test]
async fn an_expired_recovery_ceremony_does_not_burn_the_saved_code() {
    let f = Fixture::active().await;
    let expired = f.begin_recovery().await;
    f.clock.set(expired.expires_at);
    assert_eq!(f.verify_valid_recovery().await, None);
    let result = f.complete_recovery(&passkey(&expired, "new")).await.unwrap();
    assert_eq!(result, CompletePasskeyResult::Rejected);
    f.begin_recovery().await;
}

#[tokio::test]
async fn completing_recovery_replaces_credentials_sessions_and_the_code() {
    let f = Fixture::active().await;
    let first = f.begin_recovery().await;
    f.clock.set(after(60));
    let second = f.begin_recovery().await;
    f.hashes.active_version.store(2, Ordering::Relaxed);
    let command = passkey(&first, "new");
    let result = f.complete_recovery(&command).await.unwrap();
    let CompletePasskeyResult::Completed { recovery_code, .. } = &result else { panic!("{result:?}") };
    assert_ne!(recovery_code.format(), saved_code());
    let state = f.store.state().await;
    assert_eq!(*state.users[&USER].credentials(), BTreeSet::from([credential("new")]));
    assert_eq!(state.credentials.len(), 1);
    assert!(state.sessions.iter().all(|session| session.revoked_at == Some(after(60))));
    assert!(state.restricted_sessions.iter().all(|session| session.invalidated_at == Some(after(60))));
    assert_eq!(state.recovery_codes[&USER].hash.pepper_version, 2);
    let [audit] = state.audit.as_slice() else { panic!("one audit event") };
    assert_eq!(audit.action, AuditAction::AccountRecoveryCompleted);

    f.clock.set(first.expires_at);
    let replayed = CompletePasskeyResult::AlreadyCompleted(USER);
    assert_eq!(f.complete_recovery(&command).await.unwrap(), replayed);
    let mut other_session = command.clone();
    other_session.registration.session_id = second.id;
    assert_eq!(f.complete_recovery(&other_session).await.unwrap(), CompletePasskeyResult::IdempotencyConflict);
    for changed in MaterialInput::new("new").variations() {
        let mut changed_command = command.clone();
        changed_command.registration.material = changed.build();
        let result = f.complete_recovery(&changed_command).await.unwrap();
        assert_eq!(result, CompletePasskeyResult::IdempotencyConflict);
    }
    assert_eq!(f.complete_recovery(&passkey(&second, "newer")).await.unwrap(), CompletePasskeyResult::Rejected);
    f.clock.set(first.replay_expires_at());
    assert_eq!(f.complete_recovery(&command).await.unwrap(), CompletePasskeyResult::Rejected);
    f.request_recovery().await;
    assert_eq!(f.verify_valid_recovery().await, None, "the old recovery code is gone");
    assert_eq!(f.store.state().await.audit.len(), 1);
}

#[tokio::test]
async fn recovery_rejects_existing_credentials_and_foreign_or_suspended_accounts() {
    let f = Fixture::active().await;
    let session = f.begin_recovery().await;
    let mut foreign = passkey(&session, "new");
    foreign.registration.user_id = OTHER_USER;
    for command in [passkey(&session, "old-1"), foreign] {
        assert_eq!(f.complete_recovery(&command).await.unwrap(), CompletePasskeyResult::Rejected);
    }
    f.suspend().await;
    assert_eq!(f.complete_recovery(&passkey(&session, "new")).await.unwrap(), CompletePasskeyResult::Rejected);
    let state = f.store.state().await;
    assert!(state.credentials.len() == 2 && state.audit.is_empty());
}

#[tokio::test]
async fn concurrent_completions_reveal_one_recovery_code() {
    let f = Fixture::active().await;
    let command = passkey(&f.begin_recovery().await, "new");
    let (left, right) = tokio::join!(f.complete_recovery(&command), f.complete_recovery(&command));
    let results = [left.unwrap(), right.unwrap()];
    assert_eq!(results.iter().filter(|result| is_completed(result)).count(), 1);
    assert!(results.contains(&CompletePasskeyResult::AlreadyCompleted(USER)));
    assert_eq!(f.store.state().await.audit.len(), 1);
}

#[tokio::test]
async fn logout_replays_after_revocation_but_only_for_the_same_authentication() {
    let f = Fixture::active().await;
    let request = metadata();
    let mut foreign = principal();
    foreign.session_id = UserSessionId(Uuid::new_v4());
    let mut earlier = principal();
    earlier.actor.authenticated_at = start().saturating_sub(Duration::from_secs(1));
    for invalid in [foreign, earlier] {
        assert_eq!(f.identity.logout(&invalid, &request).await.unwrap(), Forbidden);
    }
    for _ in 0..2 {
        assert_eq!(f.identity.logout(&principal(), &request).await.unwrap(), SignedOut);
    }
    let state = f.store.state().await;
    assert_eq!((state.audit.len(), state.audit[0].action), (1, AuditAction::SessionRevoked));
    assert_eq!(state.sessions.iter().filter(|session| session.revoked_at.is_some()).count(), 1);
    let other = SessionPrincipal { session_id: OTHER_SESSION, ..principal() };
    assert_eq!(f.identity.logout(&other, &request).await.unwrap(), IdempotencyConflict);
}

use SecurityChange::*;

#[tokio::test]
async fn sessions_can_be_revoked_individually_or_together() {
    let f = Fixture::active().await;
    let missing = UserSessionId(Uuid::new_v4());
    assert_eq!(f.identity.revoke_session(&principal(), missing, &metadata()).await.unwrap(), NotFound);
    assert_eq!(f.identity.revoke_other_sessions(&principal(), &metadata()).await.unwrap(), Changed);
    assert_eq!(f.identity.revoke_other_sessions(&principal(), &metadata()).await.unwrap(), Unchanged);
    assert_eq!(f.identity.revoke_session(&principal(), OTHER_SESSION, &metadata()).await.unwrap(), Unchanged);
    f.clock.set(after(301));
    assert_eq!(f.identity.revoke_session(&principal(), OTHER_SESSION, &metadata()).await.unwrap(), Forbidden);
    assert_eq!(f.identity.revoke_session(&principal(), SESSION, &metadata()).await.unwrap(), SignedOut);
    let state = f.store.state().await;
    assert!(state.audit.len() == 2 && state.sessions.iter().all(|session| session.revoked_at.is_some()));
}

#[tokio::test]
async fn a_replayed_self_revocation_cannot_sign_out_another_session() {
    let f = Fixture::active().await;
    let request = metadata();
    assert_eq!(f.identity.revoke_session(&principal(), SESSION, &request).await.unwrap(), SignedOut);
    let other = SessionPrincipal { session_id: OTHER_SESSION, ..principal() };
    assert_eq!(f.identity.revoke_session(&other, SESSION, &request).await.unwrap(), IdempotencyConflict);
    assert_eq!(f.identity.revoke_session(&other, SESSION, &metadata()).await.unwrap(), Unchanged);
}

#[tokio::test]
async fn passkeys_are_renamed_and_removed_with_one_audit_event_per_change() {
    let f = Fixture::active().await;
    let id = credential("old-1");
    let request = metadata();
    let rename = |id: CredentialId, label: &'static str, request: CommandMetadata| {
        let identity = f.identity.clone();
        async move { identity.rename_passkey(&principal(), &id, label, &request).await.unwrap() }
    };
    for _ in 0..2 {
        assert_eq!(rename(id.clone(), " Laptop ", request).await, Changed);
    }
    assert_eq!(rename(id.clone(), "Laptop", metadata()).await, Unchanged);
    assert_eq!(rename(id.clone(), "Other", request).await, IdempotencyConflict);
    assert_eq!(rename(id.clone(), "Laptop\n", metadata()).await, InvalidLabel);
    assert_eq!(rename(credential("missing"), "Laptop", metadata()).await, NotFound);
    let remove = |id: &'static str| {
        let identity = f.identity.clone();
        async move { identity.remove_passkey(&principal(), &credential(id), &metadata()).await.unwrap() }
    };
    assert_eq!(remove("missing").await, NotFound);
    assert_eq!(remove("old-1").await, Changed);
    assert_eq!(remove("old-2").await, LastCredential);
    let actions: Vec<_> = f.store.state().await.audit.iter().map(|event| event.action).collect();
    assert_eq!(actions, [AuditAction::PasskeyRenamed, AuditAction::PasskeyRemoved]);
}

#[tokio::test]
async fn recent_authentication_lasts_exactly_five_minutes() {
    for (now, expected) in
        [(after(300), Changed), (after(301), Forbidden), (start().saturating_sub(Duration::from_secs(1)), Forbidden)]
    {
        let f = Fixture::active().await;
        f.clock.set(now);
        let result = f.identity.remove_passkey(&principal(), &credential("old-1"), &metadata()).await.unwrap();
        assert_eq!(result, expected);
    }
}

#[tokio::test]
async fn suspended_revoked_and_expired_sessions_manage_nothing() {
    for condition in ["suspended", "revoked", "expired"] {
        let f = Fixture::active().await;
        match condition {
            "suspended" => f.suspend().await,
            "revoked" => f.store.edit(|state| state.sessions[0].revoked_at = Some(start())).await,
            _ => f.store.edit(|state| state.sessions[0].expires_at = start()).await,
        }
        let identity = &f.identity;
        assert_eq!(identity.revoke_session(&principal(), SESSION, &metadata()).await.unwrap(), Forbidden);
        let rotated = identity.rotate_recovery_code(&principal(), &metadata()).await.unwrap();
        assert_eq!(rotated, RotateRecoveryCodeResult::Forbidden);
        assert_eq!(f.begin_additional(&principal()).await, None);
        assert!(f.store.state().await.commands.is_empty());
    }
}

#[tokio::test]
async fn additional_passkeys_need_a_matching_ceremony_and_replay_once_registered() {
    let f = Fixture::active().await;
    let superseded = f.begin_additional(&principal()).await.unwrap();
    let session = f.begin_additional(&principal()).await.unwrap();
    assert_eq!(session.scope, RestrictedSessionScope::AdditionalPasskey);
    let register = |command: CompletePasskeyCommand| {
        let f = &f;
        async move { f.register_additional(&principal(), &command).await.unwrap() }
    };
    assert_eq!(register(passkey(&superseded, "new")).await, Forbidden);
    assert_eq!(register(passkey(&session, "old-1")).await, CredentialAlreadyExists);
    let mut foreign = passkey(&session, "new");
    foreign.registration.user_id = OTHER_USER;
    assert_eq!(register(foreign).await, Forbidden);
    assert_eq!(register(CompletePasskeyCommand { label: " ".into(), ..passkey(&session, "new") }).await, InvalidLabel);
    let recovery = f.begin_recovery().await;
    assert_eq!(register(passkey(&recovery, "new")).await, Forbidden);

    let command = CompletePasskeyCommand { label: "Laptop".into(), ..passkey(&session, "new") };
    for _ in 0..2 {
        assert_eq!(register(command.clone()).await, Changed);
    }
    assert_eq!(
        register(CompletePasskeyCommand { label: "Changed".into(), ..command.clone() }).await,
        IdempotencyConflict
    );
    let state = f.store.state().await;
    assert_eq!((state.credentials.len(), state.users[&USER].credentials().len()), (3, 3));
    assert_eq!((state.credentials[2].label.as_str(), state.audit.len()), ("Laptop", 1));
    f.clock.set(after(301));
    assert_eq!(register(command).await, Forbidden);
}

#[tokio::test]
async fn rotating_the_recovery_code_invalidates_pending_recoveries() {
    let f = Fixture::active().await;
    let pending = f.begin_recovery().await;
    let request = metadata();
    let result = f.identity.rotate_recovery_code(&principal(), &request).await.unwrap();
    let RotateRecoveryCodeResult::Rotated(code) = result else { panic!("{result:?}") };
    assert_ne!(code.format(), saved_code());
    let replayed = f.identity.rotate_recovery_code(&principal(), &request).await.unwrap();
    assert_eq!(replayed, RotateRecoveryCodeResult::AlreadyRotated);
    assert_eq!(f.complete_recovery(&passkey(&pending, "new")).await.unwrap(), CompletePasskeyResult::Rejected);
    assert_eq!(f.store.state().await.audit[0].action, AuditAction::RecoveryCodeRotated);
}

#[tokio::test]
async fn roles_change_only_for_current_administrators_and_are_idempotent() {
    let f = Fixture::active().await;
    let admin = UserRole::Admin;
    let grant = |target, request: CommandMetadata| {
        let identity = f.identity.clone();
        async move { identity.grant_role(&principal(), target, admin, &request).await }
    };
    assert_eq!(grant(OTHER_USER, metadata()).await.unwrap(), Forbidden);
    f.make_administrator().await;
    let request = metadata();
    let (left, right) = tokio::join!(grant(OTHER_USER, request), grant(OTHER_USER, request));
    assert_eq!((left.unwrap(), right.unwrap()), (Changed, Changed));
    assert_eq!(grant(USER, request).await.unwrap(), IdempotencyConflict);
    assert_eq!(grant(OTHER_USER, metadata()).await.unwrap(), Unchanged);
    assert_eq!(grant(UserId(Uuid::new_v4()), metadata()).await.unwrap(), NotFound);
    let revoke = |role| {
        let identity = f.identity.clone();
        async move { identity.revoke_role(&principal(), OTHER_USER, role, &metadata()).await.unwrap() }
    };
    assert_eq!(revoke(UserRole::User).await, RequiredUserRole);
    assert_eq!(revoke(admin).await, Changed);
    assert_eq!(revoke(admin).await, Unchanged);
    let state = f.store.state().await;
    let actions: Vec<_> = state.audit.iter().map(|event| event.action).collect();
    assert_eq!(actions, [AuditAction::RoleGranted, AuditAction::RoleRevoked]);
    assert_eq!(state.audit[0].details, AuditDetails::role(admin));
    assert_eq!(state.audit[0].target, AuditTarget::user(OTHER_USER));

    f.store
        .edit(|state| {
            for command in state.commands.values_mut().filter(|command| command.request.key.operation() == "role.grant")
            {
                command.result.as_mut().unwrap().outcome = "SIGNED_OUT".into();
            }
        })
        .await;
    assert!(matches!(grant(OTHER_USER, request).await, Err(Error::UnsupportedCommandResult)));
    f.clock.set(after(301));
    assert_eq!(grant(OTHER_USER, metadata()).await.unwrap(), Forbidden);
}

#[tokio::test]
async fn audit_failures_roll_back_every_security_change() {
    let f = Fixture::active().await;
    f.make_administrator().await;
    f.store.inject(Faults { audit: true, ..Faults::default() });
    let identity = &f.identity;
    assert!(identity.remove_passkey(&principal(), &credential("old-1"), &metadata()).await.is_err());
    assert!(identity.rename_passkey(&principal(), &credential("old-1"), "Laptop", &metadata()).await.is_err());
    assert!(identity.revoke_other_sessions(&principal(), &metadata()).await.is_err());
    assert!(identity.logout(&principal(), &metadata()).await.is_err());
    assert!(identity.rotate_recovery_code(&principal(), &metadata()).await.is_err());
    assert!(identity.grant_role(&principal(), OTHER_USER, UserRole::Admin, &metadata()).await.is_err());
    let state = f.store.state().await;
    assert_eq!(state.credentials.len(), 2);
    assert!(state.credentials.iter().all(|credential| credential.label == "Passkey"));
    assert!(state.sessions.iter().all(|session| session.revoked_at.is_none()));
    assert!(state.commands.is_empty() && state.users[&OTHER_USER].roles().len() == 1);
}

#[tokio::test]
async fn an_uncompleted_reservation_cannot_commit() {
    let f = Fixture::new();
    let mut tx = f.store.begin().await.unwrap();
    let semantics = Semantics::fields([]);
    let retention = CommandRetention::Audit;
    let reserved =
        reserve(&mut *tx, "SYSTEM:test".into(), "test", &metadata(), &semantics, start(), retention).await.unwrap();
    assert!(matches!(reserved, Reservation::New(_)));
    assert!(tx.commit().await.is_err());
    assert!(f.store.state().await.commands.is_empty());
}
