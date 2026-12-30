mod support;

use std::sync::Arc;
use std::time::Duration;

use finds_application::Error;
use finds_application::actor::Actor;
use finds_application::audit::*;
use finds_application::command::*;
use finds_application::identity::*;
use finds_application::ports::*;
use finds_application::testing::*;
use finds_domain::identity::*;
use finds_domain::time::Instant;
use sqlx::{Executor, Row};
use support::*;
use uuid::Uuid;

const REGISTER: &str = "career_site.register";

fn request(idempotency_key: Uuid, semantics: &str) -> CommandRequest {
    CommandRequest {
        key: CommandRequestKey::new("SYSTEM:test".into(), REGISTER, idempotency_key).unwrap(),
        request_hash: Semantics::from(semantics).hash(),
        created_at: now(),
        retention: CommandRetention::Ordinary,
    }
}

fn result(id: i64) -> StoredCommandResult {
    StoredCommandResult::new(REGISTER, "CREATED").with_resource("career_site", CommandResourceId::Number(id))
}

fn event(action: AuditAction) -> AuditEvent {
    AuditEvent {
        id: Uuid::new_v4(),
        occurred_at: now(),
        actor: Actor::System,
        action,
        target: AuditTarget { kind: "career_site", id: "1".into() },
        trace: TraceIds::random(),
        details: AuditDetails::default(),
    }
}

fn mail() -> MailPayloadMetadata {
    MailPayloadMetadata {
        id: mail::MailMessageId(Uuid::new_v4()),
        purpose: VerificationPurpose::Enrollment,
        expires_at: after(600),
        correlation_id: Uuid::new_v4(),
    }
}

const EFFECTS: [&str; 4] = ["command_requests", "career_sites", "audit_events", "mail_outbox"];

async fn effects(tx: &mut dyn Transaction) -> finds_application::Result<()> {
    tx.insert_site(&new_site("effect.example", "Effect")).await?;
    tx.append_audit(&event(AuditAction::CareerSiteRegistered)).await?;
    tx.enqueue_mail(&mail(), b"secret", now()).await
}

#[tokio::test]
async fn commands_replay_their_result_and_conflict_on_other_input() {
    let database = Database::new().await;
    let request = request(Uuid::new_v4(), "one");
    let mut tx = database.begin().await;
    assert_eq!(tx.reserve_command(&request).await.unwrap(), CommandReservation::Reserved);
    effects(&mut *tx).await.unwrap();
    assert_eq!(database.counts(EFFECTS).await, [0; 4], "nothing is visible before the commit");
    tx.complete_command(&request.key, &result(7)).await.unwrap();
    tx.commit().await.unwrap();
    assert_eq!(database.counts(EFFECTS).await, [1; 4]);

    let mut tx = database.begin().await;
    assert_eq!(tx.reserve_command(&request).await.unwrap(), CommandReservation::Replay(result(7)));
    let changed = CommandRequest { request_hash: Semantics::from("two").hash(), ..request };
    assert_eq!(tx.reserve_command(&changed).await.unwrap(), CommandReservation::Conflict);
    tx.commit().await.unwrap();
    assert_eq!(database.counts(EFFECTS).await, [1; 4]);
}

#[tokio::test]
async fn a_concurrent_reservation_waits_for_the_first_one() {
    for (commit, semantics, expected) in [
        (true, "one", CommandReservation::Replay(result(7))),
        (true, "two", CommandReservation::Conflict),
        (false, "one", CommandReservation::Reserved),
    ] {
        let database = Database::new().await;
        let first = request(Uuid::new_v4(), "one");
        let second = CommandRequest { request_hash: Semantics::from(semantics).hash(), ..first.clone() };
        let mut winner = database.begin().await;
        winner.reserve_command(&first).await.unwrap();
        let mut waiter = database.begin().await;
        let waiting = tokio::spawn(async move { waiter.reserve_command(&second).await.unwrap() });
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert!(!waiting.is_finished());
        if commit {
            winner.complete_command(&first.key, &result(7)).await.unwrap();
            winner.commit().await.unwrap();
        } else {
            drop(winner);
        }
        assert_eq!(waiting.await.unwrap(), expected);
    }
}

#[tokio::test]
async fn a_failed_operation_prevents_the_commit() {
    let database = Database::new().await;
    database.execute("ALTER TABLE audit_events ADD CONSTRAINT reject_fixture CHECK (false)").await;
    let request = request(Uuid::new_v4(), "one");
    let mut tx = database.begin().await;
    tx.reserve_command(&request).await.unwrap();
    tx.enqueue_mail(&mail(), b"secret", now()).await.unwrap();
    tx.complete_command(&request.key, &result(7)).await.unwrap();
    let error = tx.append_audit(&event(AuditAction::CareerSiteRegistered)).await.unwrap_err();
    assert_eq!(error.to_string(), "Persistence failed (23514)");
    assert!(tx.site(site_id(1)).await.is_err());
    assert!(tx.commit().await.is_err());
    assert_eq!(database.counts(EFFECTS).await, [0; 4]);

    let mut tx = database.begin().await;
    let site = new_site("a.example", "A");
    let mut blocker = database.owner.begin().await.unwrap();
    blocker.execute("LOCK TABLE career_sites").await.unwrap();
    assert!(tokio::time::timeout(Duration::from_millis(100), tx.insert_site(&site)).await.is_err());
    drop(blocker);
    assert!(tx.commit().await.is_err(), "a cancelled operation leaves its outcome unknown");
    assert_eq!(database.counts(EFFECTS).await, [0; 4]);
}

#[tokio::test]
async fn reservations_must_be_completed_exactly_once() {
    let database = Database::new().await;
    let request = request(Uuid::new_v4(), "one");
    let mut pending = database.begin().await;
    pending.reserve_command(&request).await.unwrap();
    assert!(pending.commit().await.is_err());
    let mut repeated = database.begin().await;
    repeated.reserve_command(&request).await.unwrap();
    assert!(repeated.reserve_command(&request).await.is_err());
    drop(repeated);
    let mut unreserved = database.begin().await;
    assert!(unreserved.complete_command(&request.key, &result(1)).await.is_err());
    drop(unreserved);
    let mut twice = database.begin().await;
    twice.reserve_command(&request).await.unwrap();
    twice.complete_command(&request.key, &result(1)).await.unwrap();
    assert!(twice.complete_command(&request.key, &result(1)).await.is_err());
    drop(twice);
    assert_eq!(database.count("command_requests").await, 0);
}

#[tokio::test]
async fn unreadable_stored_results_fail_closed() {
    let database = Database::new().await;
    database.execute("ALTER TABLE command_requests DROP CONSTRAINT command_requests_result_check").await;
    let request = request(Uuid::new_v4(), "one");
    let mut tx = database.begin().await;
    tx.reserve_command(&request).await.unwrap();
    tx.complete_command(&request.key, &result(7)).await.unwrap();
    tx.commit().await.unwrap();
    let valid = r#"{"version":1,"kind":"k","outcome":"O","resourceIds":{"r":{"type":"number","value":7}}}"#;
    for invalid in [
        "[]".to_owned(),
        valid.replace(r#""kind":"k","#, ""),
        valid.replace(r#""kind""#, r#""token":"secret","kind""#),
        valid.replace(r#""version":1"#, r#""version":"1""#),
        valid.replace(r#""number""#, r#""text""#),
        valid.replace("7", "7.5"),
        valid.replace("7", r#"7,"extra":1"#),
        valid.replace(r#""number","value":7"#, r#""uuid","value":"7""#),
    ] {
        database.execute(format!("UPDATE command_requests SET result = '{invalid}'")).await;
        let replay = database.begin().await.reserve_command(&request).await;
        assert!(matches!(replay, Err(Error::UnsupportedCommandResult)), "{invalid}");
    }
}

#[tokio::test]
async fn a_duplicate_host_keeps_the_transaction_usable() {
    let database = Database::new().await;
    let existing = database.site("jobs.example", "Acme").await;
    let mut tx = database.begin().await;
    let duplicate = tx.insert_site(&new_site("jobs.example", "Other")).await.unwrap();
    assert_eq!(duplicate, SiteInsertion::Duplicate(existing.clone()));
    assert_eq!(tx.site(existing.id).await.unwrap(), Some(existing.clone()));
    assert_eq!(tx.site_by_host(existing.canonical_base_url.host()).await.unwrap(), Some(existing));
    assert_eq!(tx.site(site_id(999)).await.unwrap(), None);
    tx.append_audit(&event(AuditAction::CareerSiteRegistered)).await.unwrap();
    tx.commit().await.unwrap();
    assert_eq!(database.count("audit_events").await, 1);
}

#[tokio::test]
async fn expired_commands_are_purged_in_batches_but_audited_ones_stay() {
    let database = Database::new().await;
    for retention in [CommandRetention::Ordinary, CommandRetention::Ordinary, CommandRetention::Audit] {
        let request = CommandRequest { retention, ..request(Uuid::new_v4(), "one") };
        let mut tx = database.begin().await;
        tx.reserve_command(&request).await.unwrap();
        tx.complete_command(&request.key, &result(1)).await.unwrap();
        tx.commit().await.unwrap();
    }
    assert!(database.store.purge_expired_commands(now(), 0).await.is_err());
    assert!(database.store.purge_expired_commands(now(), 1001).await.is_err());
    assert_eq!(database.store.purge_expired_commands(after(86_399), 10).await.unwrap(), 0);
    assert_eq!(database.store.purge_expired_commands(after(86_400), 1).await.unwrap(), 1);
    assert_eq!(database.store.purge_expired_commands(after(86_400), 10).await.unwrap(), 1);
    assert_eq!(database.count("command_requests").await, 1);
}

#[tokio::test]
async fn accounts_and_passkeys_round_trip() {
    let database = Database::new().await;
    let email = EmailAddress::new(EMAIL).unwrap();
    let stored_session = database.account(&["a", "b"]).await;
    let mut tx = database.begin().await;
    let user = tx.lock_user(&EmailAddress::new("private@example.TEST").unwrap()).await.unwrap().unwrap();
    assert_eq!(user.email().value(), email.value());
    assert_eq!(user.roles(), &[UserRole::User, UserRole::Admin].into());
    assert_eq!(tx.user(USER).await.unwrap().as_ref(), Some(&user));
    assert_eq!(tx.credentials(USER).await.unwrap(), [passkey(USER, "a"), passkey(USER, "b")]);
    assert_eq!(tx.session(stored_session.id).await.unwrap(), Some(stored_session));
    let handle = tx.user_handle(USER).await.unwrap().unwrap();
    assert_eq!(handle.len(), 16);
    assert_ne!(handle, USER.0.as_bytes());
    let id = CredentialId::new("a").unwrap();
    let management_id = tx.credential_management_id(USER, &id).await.unwrap().unwrap();
    assert_eq!(tx.credential_management_id(UserId(Uuid::from_u128(2)), &id).await.unwrap(), None);

    assert!(!tx.insert_credential(&passkey(USER, "a")).await.unwrap());
    tx.rename_credential(&id, "Laptop").await.unwrap();
    assert_eq!(tx.credential(&id).await.unwrap().unwrap().label, "Laptop");
    tx.remove_credential(&id).await.unwrap();
    tx.save_user(&user.remove_credential(&id).unwrap()).await.unwrap();
    tx.commit().await.unwrap();
    assert_eq!(database.store.credential_id(USER, management_id).await.unwrap(), Some(id), "removals stay replayable");
}

#[tokio::test]
async fn identity_changes_require_the_account_lock_and_a_consistent_aggregate() {
    let database = Database::new().await;
    let session = database.account(&["a"]).await;
    let email = EmailAddress::new(EMAIL).unwrap();
    macro_rules! rejected {
        ($tx:ident => $operation:expr) => {{
            let mut $tx = database.begin().await;
            assert!($operation.await.is_err(), stringify!($operation));
        }};
    }
    let id = CredentialId::new("a").unwrap();
    let other = EmailAddress::new("other@example.test").unwrap();
    let code = RecoveryCodeHash { user_id: USER, hash: hash(1), created_at: now() };
    rejected!(tx => tx.save_user(&User::pending(USER, email.clone())));
    rejected!(tx => tx.insert_credential(&passkey(USER, "b")));
    rejected!(tx => tx.remove_credential(&id));
    rejected!(tx => tx.rename_credential(&id, "Laptop"));
    rejected!(tx => tx.save_session(&support::session(Uuid::new_v4())));
    rejected!(tx => tx.revoke_session(session.id, now()));
    rejected!(tx => tx.revoke_sessions(USER, now(), None));
    rejected!(tx => tx.save_recovery_code(&code));
    rejected!(tx => tx.save_otp_state(&OtpAccountState::new(email.clone(), VerificationPurpose::Enrollment)));
    rejected!(tx => tx.save_restricted_session(&restricted(RestrictedSessionScope::Recovery)));

    let mut tx = database.begin().await;
    tx.lock_user(&other).await.unwrap();
    assert!(tx.insert_credential(&passkey(USER, "b")).await.is_err(), "another account's lock");
    drop(tx);
    let mut tx = database.begin().await;
    tx.lock_user(&other).await.unwrap();
    assert!(tx.save_user(&User::pending(USER, other)).await.is_err(), "the address is immutable");
    drop(tx);
    let mut tx = database.begin().await;
    tx.lock_user(&email).await.unwrap();
    assert!(tx.save_user(&User::pending(USER, email)).await.is_err(), "the stored credentials differ");
}

fn hash(byte: u8) -> KeyedIdentityHash {
    KeyedIdentityHash { pepper_version: 1, bytes: [byte; 32] }
}

fn restricted(scope: RestrictedSessionScope) -> RestrictedSession {
    RestrictedSession::begin(RestrictedSessionId(Uuid::new_v4()), USER, scope, now())
}

#[tokio::test]
async fn a_credential_belongs_to_one_account_even_under_concurrency() {
    let database = Database::new().await;
    let mut attempts = Vec::new();
    for index in 1..=2 {
        let mut tx = database.begin().await;
        attempts.push(tokio::spawn(async move {
            let user_id = UserId(Uuid::from_u128(index));
            let email = EmailAddress::new(&format!("user{index}@example.test")).unwrap();
            tx.lock_user(&email).await.unwrap();
            tx.save_user(&User::pending(user_id, email)).await.unwrap();
            let inserted = tx.insert_credential(&passkey(user_id, "same")).await.unwrap();
            tx.commit().await.unwrap();
            inserted
        }));
    }
    let mut winners = 0;
    for attempt in attempts {
        winners += u32::from(attempt.await.unwrap());
    }
    assert_eq!((winners, database.count("passkey_credentials").await), (1, 1));
}

#[tokio::test]
async fn a_passkey_use_needs_an_advancing_counter() {
    let database = Database::new().await;
    database.account(&["a"]).await;
    let id = CredentialId::new("a").unwrap();
    let usage = |expected, count, seconds| CredentialUse {
        expected_signature_count: expected,
        signature_count: count,
        backed_up: true,
        used_at: after(seconds),
    };
    let mut tx = database.begin().await;
    tx.lock_user(&EmailAddress::new(EMAIL).unwrap()).await.unwrap();
    for (attempt, accepted) in [
        (usage(7, 7, 1), false),
        (usage(6, 8, 1), false),
        (usage(7, 8, 1), true),
        (usage(7, 9, 2), false),
        (usage(8, 0, 2), false),
        (usage(8, 9, 0), false),
        (usage(8, u32::MAX, 2), true),
    ] {
        assert_eq!(tx.record_credential_use(&id, attempt).await.unwrap(), accepted, "{attempt:?}");
    }
    let stored = tx.credential(&id).await.unwrap().unwrap();
    assert_eq!((stored.material.signature_count(), stored.material.backed_up()), (u32::MAX, true));
    assert_eq!(stored.last_used_at, Some(after(2)));
    let unknown = CredentialId::new("unknown").unwrap();
    assert!(!tx.record_credential_use(&unknown, usage(0, 0, 3)).await.unwrap());
    tx.commit().await.unwrap();
    database.execute("UPDATE passkey_credentials SET signature_count = 0").await;
    let mut tx = database.begin().await;
    tx.lock_user(&EmailAddress::new(EMAIL).unwrap()).await.unwrap();
    assert!(tx.record_credential_use(&id, usage(0, 0, 3)).await.unwrap(), "authenticators may not count");
}

#[tokio::test]
async fn sessions_are_immutable_apart_from_revocation() {
    let database = Database::new().await;
    let first = database.account(&["a"]).await;
    let second = support::session(Uuid::new_v4());
    let mut tx = database.begin().await;
    tx.lock_user(&EmailAddress::new(EMAIL).unwrap()).await.unwrap();
    tx.save_session(&second).await.unwrap();
    tx.save_session(&second).await.unwrap();
    tx.revoke_sessions(USER, after(1), Some(first.id)).await.unwrap();
    tx.revoke_session(second.id, after(2)).await.unwrap();
    let revoked: Vec<Option<Instant>> =
        tx.sessions(USER).await.unwrap().iter().map(|session| session.revoked_at).collect();
    assert!(revoked.contains(&None) && revoked.contains(&Some(after(1))), "{revoked:?}");
    tx.revoke_session(first.id, after(3)).await.unwrap();
    assert_eq!(tx.session(first.id).await.unwrap().unwrap().revoked_at, Some(after(3)));
    assert!(tx.save_session(&first).await.is_err(), "a revoked session cannot come back");
}

#[tokio::test]
async fn restricted_sessions_expire_and_stay_replayable_for_a_day() {
    let database = Database::new().await;
    database.account(&["a"]).await;
    let mut tx = database.begin().await;
    tx.lock_user(&EmailAddress::new(EMAIL).unwrap()).await.unwrap();
    let sessions = [RestrictedSessionScope::Recovery, RestrictedSessionScope::AdditionalPasskey].map(restricted);
    for session in &sessions {
        tx.save_restricted_session(session).await.unwrap();
        assert_eq!(tx.restricted_session(session.id).await.unwrap().as_ref(), Some(session));
    }
    tx.invalidate_restricted_sessions(USER, RestrictedSessionScope::Recovery, after(5)).await.unwrap();
    assert_eq!(tx.restricted_session(sessions[0].id).await.unwrap().unwrap().invalidated_at, Some(after(5)));
    assert_eq!(tx.restricted_session(sessions[1].id).await.unwrap().unwrap().invalidated_at, None);
    let expired = sessions[0].replay_expires_at();
    assert_eq!(tx.purge_restricted_sessions(expired.saturating_sub(Duration::from_secs(1)), 10).await.unwrap(), 0);
    assert_eq!(tx.purge_restricted_sessions(expired, 1).await.unwrap(), 1);
    assert_eq!(tx.purge_restricted_sessions(expired, 10).await.unwrap(), 1);
    assert!(tx.purge_restricted_sessions(expired, 1001).await.is_err());
}

fn challenge(restricted_session: Option<(UserId, RestrictedSessionId)>) -> WebauthnChallenge {
    WebauthnChallenge {
        id: Uuid::new_v4(),
        purpose: match restricted_session {
            Some(_) => WebauthnChallengePurpose::Registration,
            None => WebauthnChallengePurpose::Authentication,
        },
        rp_id: "finds.team".into(),
        hash: hash(1),
        session_binding: hash(2),
        restricted_session,
        created_at: now(),
        expires_at: after(300),
    }
}

#[tokio::test]
async fn a_challenge_is_consumed_once_by_exactly_its_ceremony() {
    let database = Database::new().await;
    database.account(&["a"]).await;
    let session = restricted(RestrictedSessionScope::AdditionalPasskey);
    let stored = challenge(Some((USER, session.id)));
    let mut tx = database.begin().await;
    tx.lock_user(&EmailAddress::new(EMAIL).unwrap()).await.unwrap();
    tx.save_restricted_session(&session).await.unwrap();
    tx.save_challenge(&stored).await.unwrap();
    let other = |change: fn(&mut WebauthnChallenge)| {
        let mut changed = stored.clone();
        change(&mut changed);
        changed
    };
    for changed in [
        other(|challenge| challenge.id = Uuid::new_v4()),
        other(|challenge| challenge.purpose = WebauthnChallengePurpose::Authentication),
        other(|challenge| challenge.rp_id = "other.example".into()),
        other(|challenge| challenge.hash.bytes[0] = 9),
        other(|challenge| challenge.hash.pepper_version = 2),
        other(|challenge| challenge.session_binding.bytes[0] = 9),
        other(|challenge| challenge.restricted_session = None),
        other(|challenge| challenge.expires_at = after(301)),
    ] {
        assert!(!tx.consume_challenge(&changed, after(1)).await.unwrap());
    }
    assert!(!tx.consume_challenge(&stored, after(300)).await.unwrap());
    tx.commit().await.unwrap();

    let mut rolled_back = database.begin().await;
    rolled_back.lock_user(&EmailAddress::new(EMAIL).unwrap()).await.unwrap();
    assert!(rolled_back.consume_challenge(&stored, after(1)).await.unwrap());
    drop(rolled_back);
    let mut tx = database.begin().await;
    tx.lock_user(&EmailAddress::new(EMAIL).unwrap()).await.unwrap();
    assert!(tx.consume_challenge(&stored, after(1)).await.unwrap());
    assert!(!tx.consume_challenge(&stored, after(1)).await.unwrap());
    let next = challenge(Some((USER, session.id)));
    tx.save_challenge(&next).await.unwrap();
    tx.invalidate_restricted_sessions(USER, RestrictedSessionScope::AdditionalPasskey, after(1)).await.unwrap();
    assert!(!tx.consume_challenge(&next, after(1)).await.unwrap(), "its restricted session ended");
    assert!(tx.save_challenge(&challenge(Some((USER, session.id)))).await.is_err());
}

#[tokio::test]
async fn old_sign_in_challenges_are_purged() {
    let database = Database::new().await;
    let mut tx = database.begin().await;
    for _ in 0..3 {
        tx.save_challenge(&challenge(None)).await.unwrap();
    }
    assert_eq!(tx.purge_challenges(after(300 + 86_399), 10).await.unwrap(), 0);
    assert_eq!(tx.purge_challenges(after(300 + 86_400), 2).await.unwrap(), 2);
    assert!(tx.purge_challenges(after(0), 0).await.is_err());
}

struct Fixture {
    database: Arc<Database>,
    clock: Arc<ManualClock>,
    hashes: Arc<FixedKeyHashes>,
    notifier: Arc<InMemoryNotifier>,
    identity: Arc<Identity>,
}

impl Fixture {
    async fn new() -> Self {
        let database = Arc::new(Database::new().await);
        let clock = Arc::new(ManualClock::new(now()));
        let hashes = Arc::new(FixedKeyHashes::default());
        let notifier = Arc::new(InMemoryNotifier::default());
        let identity = Arc::new(Identity {
            transactions: Arc::new(database.store.clone()),
            clock: clock.clone(),
            random: Arc::new(PredictableRandom::default()),
            hashes: hashes.clone(),
            notifier: notifier.clone(),
            initial_roles: Arc::new(AdministratorAllowlist::new([])),
        });
        Self { database, clock, hashes, notifier, identity }
    }

    async fn recovering() -> (Self, [RestrictedSession; 2]) {
        let f = Self::new().await;
        f.database.account(&["old-a", "old-b"]).await;
        let sessions = [(); 2].map(|()| restricted(RestrictedSessionScope::Recovery));
        let mut tx = f.database.begin().await;
        tx.lock_user(&email()).await.unwrap();
        let hash = f.hashes.hash(IdentityHashPurpose::RecoveryCode, &USER.0.to_string(), &saved_code());
        tx.save_recovery_code(&RecoveryCodeHash { user_id: USER, hash, created_at: now() }).await.unwrap();
        for session in &sessions {
            tx.save_restricted_session(session).await.unwrap();
        }
        tx.commit().await.unwrap();
        (f, sessions)
    }

    async fn recover(&self, command: &CompletePasskeyCommand) -> finds_application::Result<CompletePasskeyResult> {
        let mut tx = self.database.begin().await;
        let result = self.identity.complete_recovery(&mut *tx, command).await?;
        tx.commit().await?;
        Ok(result)
    }

    async fn otp(&self) -> (i64, i32) {
        let failures = self.database.scalar("SELECT consecutive_failures FROM otp_challenges").await;
        (self.database.count("mail_outbox").await, failures)
    }
}

fn email() -> EmailAddress {
    EmailAddress::new(EMAIL).unwrap()
}

fn saved_code() -> String {
    RecoveryCode::from_bytes([1; 16]).format()
}

fn code(value: &str) -> VerificationCode {
    VerificationCode::new(value).unwrap()
}

fn complete(session: &RestrictedSession, id: &str) -> CompletePasskeyCommand {
    CompletePasskeyCommand {
        registration: VerifiedPasskeyRegistration {
            user_id: USER,
            session_id: session.id,
            material: passkey(USER, id).material,
        },
        metadata: metadata(),
        label: "Passkey".into(),
    }
}

#[tokio::test]
async fn a_verification_code_is_stored_with_its_mail_and_never_in_plaintext() {
    const TABLES: [&str; 3] = ["otp_challenges", "command_requests", "mail_outbox"];
    let f = Fixture::new().await;
    f.notifier.unavailable.store(true, std::sync::atomic::Ordering::Relaxed);
    assert!(f.identity.request_enrollment_code(&email(), &metadata()).await.is_err());
    assert_eq!(f.database.counts(TABLES).await, [0; 3]);
    f.notifier.unavailable.store(false, std::sync::atomic::Ordering::Relaxed);
    let request = metadata();
    f.identity.request_enrollment_code(&email(), &request).await.unwrap();
    assert_eq!(f.database.counts(TABLES).await, [1; 3]);
    for table in TABLES {
        let row = f.database.text(format!("SELECT row_to_json(t)::text FROM {table} t")).await.unwrap();
        assert!(!row.contains("00000042"));
    }
    let row = f.database.row("SELECT correlation_id, payload_ciphertext FROM mail_outbox").await;
    assert_eq!(row.get::<Uuid, _>(0), request.trace.correlation_id);
    assert!(!row.get::<Vec<u8>, _>(1).windows(8).any(|bytes| bytes == b"00000042"));

    f.database.execute("ALTER TABLE otp_challenges ADD CONSTRAINT reject_fixture CHECK (false) NOT VALID").await;
    f.clock.set(after(60));
    let error = f.identity.request_enrollment_code(&email(), &metadata()).await.unwrap_err();
    assert_eq!(format!("{error:?}"), r#"Infrastructure("Persistence failed (23514)")"#);
}

#[tokio::test]
async fn concurrent_guesses_stop_at_five_and_one_of_two_correct_answers_wins() {
    let f = Fixture::new().await;
    f.identity.request_enrollment_code(&email(), &metadata()).await.unwrap();
    let guess = |value: &'static str| {
        let identity = f.identity.clone();
        tokio::spawn(async move { identity.verify_enrollment_code(&email(), &code(value)).await.unwrap() })
    };
    for attempt in [(); 8].map(|()| guess("99999999")) {
        assert!(attempt.await.unwrap().is_none());
    }
    assert_eq!(f.otp().await, (1, 5));
    for (seconds, mails) in [(899, 1), (900, 2)] {
        f.clock.set(after(seconds));
        f.identity.request_enrollment_code(&email(), &metadata()).await.unwrap();
        assert_eq!(f.otp().await, (mails, 5));
    }
    let (first, second) = (guess("00000042"), guess("00000042"));
    let verified = [first.await.unwrap(), second.await.unwrap()].into_iter().flatten().count();
    assert_eq!(verified, 1);
    assert_eq!(f.database.count("restricted_sessions").await, 1);
    assert_eq!(f.otp().await, (2, 0));
    let revived = f.database.rejects("UPDATE otp_challenges SET consumed_at = NULL").await;
    assert_eq!(revived, "23514", "consumption is final");
}

#[tokio::test]
async fn concurrent_recoveries_have_one_winner() {
    let (f, sessions) = Fixture::recovering().await;
    let commands = [complete(&sessions[0], "new-a"), complete(&sessions[1], "new-b")];
    let (a, b) = tokio::join!(f.recover(&commands[0]), f.recover(&commands[1]));
    let results = [a.unwrap(), b.unwrap()];
    let winner = results.iter().position(|result| matches!(result, CompletePasskeyResult::Completed { .. })).unwrap();
    assert_eq!(results[1 - winner], CompletePasskeyResult::Rejected);
    let CompletePasskeyResult::Completed { recovery_code, .. } = &results[winner] else { unreachable!() };

    assert_eq!(f.recover(&commands[winner]).await.unwrap(), CompletePasskeyResult::AlreadyCompleted(USER));
    let changed = CompletePasskeyCommand {
        registration: complete(&sessions[winner], "different").registration,
        ..commands[winner].clone()
    };
    assert_eq!(f.recover(&changed).await.unwrap(), CompletePasskeyResult::IdempotencyConflict);
    let retried = CompletePasskeyCommand { metadata: metadata(), ..commands[winner].clone() };
    assert_eq!(f.recover(&retried).await.unwrap(), CompletePasskeyResult::Rejected);

    let mut tx = f.database.begin().await;
    let user = tx.lock_user(&email()).await.unwrap().unwrap();
    let expected = commands[winner].registration.material.id().clone();
    assert_eq!(user.credentials(), &[expected].into());
    assert!(tx.sessions(USER).await.unwrap().iter().all(|session| session.revoked_at == Some(now())));
    for session in &sessions {
        assert_eq!(tx.restricted_session(session.id).await.unwrap().unwrap().invalidated_at, Some(now()));
    }
    let stored = tx.recovery_code(USER).await.unwrap().unwrap();
    let matches =
        |code: &str| f.hashes.matches(&stored.hash, IdentityHashPurpose::RecoveryCode, &USER.0.to_string(), code);
    assert!(matches(&recovery_code.format()) && !matches(&saved_code()));
    drop(tx);
    let audited: Uuid = f.database.scalar("SELECT request_id FROM audit_events").await;
    assert_eq!(audited, commands[winner].metadata.trace.request_id);
    for table in ["recovery_codes", "command_requests", "audit_events"] {
        let rows = f.database.text(format!("SELECT string_agg(row_to_json(t)::text, ' ') FROM {table} t")).await;
        assert!(!rows.unwrap().contains(&recovery_code.format()));
    }
}

#[tokio::test]
async fn an_audit_failure_rolls_the_whole_recovery_back() {
    let (f, sessions) = Fixture::recovering().await;
    f.database.execute("ALTER TABLE audit_events ADD CONSTRAINT reject_fixture CHECK (false)").await;
    assert!(f.recover(&complete(&sessions[0], "new")).await.is_err());
    let tables = [
        "passkey_credentials WHERE credential_id LIKE 'old-%'",
        "user_sessions WHERE revoked_at IS NULL",
        "restricted_sessions WHERE invalidated_at IS NULL",
        "command_requests",
    ];
    assert_eq!(f.database.counts(tables).await, [2, 1, 2, 0]);
}

#[tokio::test]
async fn budgets_are_shared_and_count_blocked_attempts() {
    let database = Database::new().await;
    let bucket = |byte, limit| AuthRateBucket { key: hash(byte), limit };
    let mut attempts = Vec::new();
    for _ in 0..20 {
        let store = database.store.clone();
        let buckets = [bucket(1, 5), bucket(2, 100)];
        attempts.push(tokio::spawn(async move { store.consume(&buckets, now()).await.unwrap() }));
    }
    let mut allowed = 0;
    for attempt in attempts {
        allowed += u32::from(attempt.await.unwrap() == AuthRateDecision::Allowed);
    }
    assert_eq!(allowed, 5);
    assert_eq!(database.scalar::<i64>("SELECT sum(attempts) FROM auth_rate_buckets").await, 40);
    let limited = |seconds| AuthRateDecision::Limited { retry_after: Duration::from_secs(seconds) };
    assert_eq!(database.store.consume(&[bucket(1, 5)], after(59)).await.unwrap(), limited(1));
    let almost = after(1).saturating_add(Duration::from_millis(1));
    assert_eq!(database.store.consume(&[bucket(1, 5)], almost).await.unwrap(), limited(59));
    assert_eq!(database.store.consume(&[bucket(1, 5)], after(60)).await.unwrap(), AuthRateDecision::Allowed);
    assert!(database.store.consume(&[], now()).await.is_err());
    assert!(database.store.consume(&[bucket(1, 1), bucket(1, 1)], now()).await.is_err());
    assert_eq!(database.store.purge_expired(after(60), 10).await.unwrap(), 1);
    assert_eq!(database.count("auth_rate_buckets").await, 1);
}
