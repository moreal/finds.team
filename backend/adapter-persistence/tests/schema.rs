mod support;

use adapter_persistence::{MigrationError, migrate, migrate_to};
use finds_application::connection::ConnectionRequest;
use finds_application::ports::*;
use finds_domain::posting::{EmploymentType, SkillRequirementLevel};
use finds_domain::search::{CanonicalSkill, Filter};
use sqlx::{Connection, PgConnection};
use support::*;

#[tokio::test]
async fn migrations_apply_once_and_leave_flyways_history() {
    let database = Database::at_version(0).await;
    let mut first = PgConnection::connect_with(&database.options).await.unwrap();
    let mut second = PgConnection::connect_with(&database.options).await.unwrap();
    let (first, second) = tokio::join!(migrate(&mut first), migrate(&mut second));
    assert_eq!(first.unwrap() + second.unwrap(), 9, "concurrent starts share the work");
    // The checksums Flyway 13 records for the same files.
    let history =
        "SELECT string_agg(concat_ws(':', installed_rank, version, description, type, script, checksum), E'\\n'
                     ORDER BY installed_rank) FROM flyway_schema_history WHERE success";
    assert_eq!(database.text(history).await.unwrap(), include_str!("fixtures/flyway-history.txt").trim_end());
}

#[tokio::test]
async fn an_unexpected_history_is_refused_without_changes() {
    for (change, refused) in [
        ("UPDATE flyway_schema_history SET checksum = 1 WHERE version = '2'", true),
        ("UPDATE flyway_schema_history SET success = false WHERE version = '3'", true),
        ("DELETE FROM flyway_schema_history WHERE version = '2'", true),
        ("UPDATE flyway_schema_history SET version = '1.5' WHERE version = '2'", true),
        ("UPDATE flyway_schema_history SET version = '99' WHERE version = '3'", true),
        (
            "INSERT INTO flyway_schema_history VALUES (10, '10', 'later', 'SQL', 'V10__later.sql', 7, 'x', now(), 1, true)",
            false,
        ),
        (
            "INSERT INTO flyway_schema_history VALUES (10, NULL, 'view', 'SQL', 'R__view.sql', 7, 'x', now(), 1, true)",
            false,
        ),
    ] {
        let database = Database::at_version(if refused { 3 } else { i32::MAX }).await;
        database.execute(change).await;
        let result = migrate(&mut PgConnection::connect_with(&database.options).await.unwrap()).await;
        assert_eq!(matches!(result, Err(MigrationError::History(_))), refused, "{change}");
        assert_eq!(database.count("pg_tables WHERE tablename = 'users'").await, i64::from(!refused));
    }
    let baseline = Database::at_version(3).await;
    baseline.execute("DELETE FROM flyway_schema_history WHERE version <> '3'").await;
    baseline.execute("UPDATE flyway_schema_history SET type = 'BASELINE', checksum = NULL").await;
    assert_eq!(migrate(&mut PgConnection::connect_with(&baseline.options).await.unwrap()).await.unwrap(), 6);
}

#[tokio::test]
async fn existing_mail_and_identity_data_survive_the_upgrade() {
    let database = Database::at_version(3).await;
    database
        .execute(
            "INSERT INTO mail_outbox
               (message_id, purpose, expires_at, created_at, payload_ciphertext, payload_nonce, key_version, next_attempt_at)
             VALUES ('00000000-0000-0000-0000-000000000007', 'ENROLLMENT', now() + interval '1 day', now(),
               decode(repeat('ab', 32), 'hex'), decode(repeat('cd', 12), 'hex'), 1, now())",
        )
        .await;
    let before =
        "SELECT concat(message_id, encode(payload_ciphertext, 'hex'), encode(payload_nonce, 'hex')) FROM mail_outbox";
    let stored = database.text(before).await;
    migrate(&mut PgConnection::connect_with(&database.options).await.unwrap()).await.unwrap();
    assert_eq!(database.text(before).await, stored);
    assert_eq!(database.count("mail_outbox WHERE correlation_id = message_id").await, 1);
}

#[tokio::test]
async fn enrichment_backfills_slugs_and_legacy_skills() {
    for descending in [false, true] {
        let database = Database::at_version(7).await;
        let mut sites = vec![(10, "Acme"), (20, "ACME!"), (30, "한글회사"), (40, "Café Labs"), (50, "Acme-10")];
        if descending {
            sites.reverse();
        }
        for (id, name) in sites {
            let host = format!("site{id}.example");
            database
                .execute(format!(
                    "INSERT INTO career_sites (id, canonical_base_url, host, provider, display_name)
                     VALUES ({id}, 'https://{host}', '{host}', 'FLEX', '{name}')"
                ))
                .await;
        }
        database
            .execute(
                "INSERT INTO job_postings (career_site_id, external_key, title, description_text, canonical_url,
                   employment_hint, content_hash, status, first_seen_at, last_seen_at, updated_at)
                 VALUES (10, 'old', 'Legacy', 'Original', 'https://jobs.example/old', 'Legacy unknown',
                   repeat('0', 64), 'OPEN', now(), now(), now());",
            )
            .await;
        database
            .execute(
                "INSERT INTO posting_skills (job_posting_id, skill)
                 SELECT id, unnest(ARRAY['Kotlin', '코틀린', 'unknown-tool']) FROM job_postings",
            )
            .await;
        migrate_to(&mut PgConnection::connect_with(&database.options).await.unwrap(), i32::MAX).await.unwrap();
        assert_eq!(
            database.text("SELECT string_agg(slug, ' ' ORDER BY id) FROM career_sites").await.unwrap(),
            "acme-10 acme-20 company-30 caf-labs-40 acme-10-50"
        );
        assert_eq!(database.count("posting_skills WHERE requirement_level = 'MENTIONED'").await, 3);
        let postings = database.store.site_postings(site_id(10)).await.unwrap();
        let classification = postings[0].classification.as_ref().unwrap();
        let kotlin: Vec<_> =
            classification.skills.iter().filter(|skill| skill.slug.as_deref() == Some("kotlin")).collect();
        assert_eq!((kotlin.len(), kotlin[0].level), (1, SkillRequirementLevel::Mentioned));
        assert_eq!(classification.employment.value, EmploymentType::Unknown);
        assert_eq!(postings[0].raw.employment_hint.as_deref(), Some("Legacy unknown"));
        let filter = Filter::HasSkill { skill: CanonicalSkill::new("kotlin").unwrap(), level: None };
        let page = ConnectionRequest::new(None, None).unwrap();
        let pages = database.store.posting_pages(&[(filter, page)]).await.unwrap();
        assert_eq!(pages[0].as_ref().unwrap().total_count, 1);
    }
}

fn command(key: u32, change: &[(&str, &str)]) -> String {
    let hash = format!("'{}'", "a".repeat(64));
    let mut values = [
        ("scope", "'SYSTEM:job'"),
        ("operation", "'career_site.register'"),
        ("hash", hash.as_str()),
        ("retention", "'ORDINARY'"),
        ("expiry", "'2026-09-24T01:00:00Z'"),
    ];
    for (name, value) in change {
        values.iter_mut().find(|(key, _)| key == name).unwrap().1 = value;
    }
    let [scope, operation, hash, retention, expiry] = values.map(|(_, value)| value);
    format!(
        "INSERT INTO command_requests (scope, operation, idempotency_key, request_hash, created_at, retention, expires_at)
         VALUES ({scope}, {operation}, '00000000-0000-0000-0000-{key:012}', {hash}, '2026-09-23T01:00:00Z', {retention}, {expiry})"
    )
}

#[tokio::test]
async fn command_requests_are_unique_hashed_and_retained_as_declared() {
    let database = Database::new().await;
    database.execute(command(1, &[])).await;
    assert_eq!(database.rejects(command(1, &[])).await, "23505");
    database.execute(command(1, &[("scope", "'SYSTEM:other'")])).await;
    database.execute(command(1, &[("operation", "'other.command'")])).await;
    database.execute(command(2, &[("retention", "'AUDIT'"), ("expiry", "NULL")])).await;
    assert_eq!(database.rejects(command(3, &[("hash", "NULL")])).await, "23502");
    for change in [
        ("hash", "'invalid'"),
        ("scope", "'raw@example.test'"),
        ("retention", "'AUDIT'"),
        ("expiry", "NULL"),
        ("expiry", "'2026-09-24T02:00:00Z'"),
    ] {
        assert_eq!(database.rejects(command(3, &[change])).await, "23514", "{change:?}");
    }
    let valid = r#"{"version":1,"kind":"career_site.register","outcome":"CREATED","resourceIds":{"career_site":{"type":"number","value":7}}}"#;
    let complete = |result: &str| {
        format!(
            "UPDATE command_requests SET result = '{result}', completed_at = '2026-09-23T02:00:00Z' WHERE scope = 'SYSTEM:job'"
        )
    };
    database.execute(complete(valid)).await;
    for invalid in [
        "[]".to_owned(),
        "{}".to_owned(),
        valid.replace(r#""version":1"#, r#""version":0"#),
        valid.replace(r#""version""#, r#""token":"secret","version""#),
        valid.replace(r#"{"type":"number","value":7}"#, r#""raw-response""#),
        valid.replace(r#""career_site":"#, r#""session_token":"#),
    ] {
        assert_eq!(database.rejects(complete(&invalid)).await, "23514", "{invalid}");
    }
}

fn audit(actor: &str, outcome: &str, details: &str) -> String {
    format!(
        "INSERT INTO audit_events (event_id, schema_version, occurred_at, actor_kind, action, target_type, target_id,
           request_id, correlation_id, outcome, details)
         VALUES (gen_random_uuid(), 1, now(), '{actor}', 'career_site.registered', 'career_site', '1',
           gen_random_uuid(), gen_random_uuid(), '{outcome}', '{details}')"
    )
}

#[tokio::test]
async fn audit_events_are_categorical_and_immutable_even_for_the_owner() {
    let database = Database::new().await;
    database.execute(audit("SYSTEM", "succeeded", r#"{"provider":"FLEX"}"#)).await;
    for (actor, outcome, details) in [
        ("SYSTEM", "succeeded", "[]"),
        ("SYSTEM", "succeeded", r#"{"token":"secret"}"#),
        ("SYSTEM", "succeeded", r#"{"provider":"raw@example.test"}"#),
        ("USER", "succeeded", "{}"),
        ("SYSTEM", "failed", "{}"),
    ] {
        assert_eq!(database.rejects(audit(actor, outcome, details)).await, "23514", "{actor} {outcome} {details}");
    }
    for change in ["UPDATE audit_events SET details = '{}'", "DELETE FROM audit_events", "TRUNCATE audit_events"] {
        assert_eq!(database.rejects(change).await, "55000");
        assert_eq!(database.runtime_rejects(change).await, "42501");
    }
}

#[tokio::test]
async fn the_runtime_role_cannot_change_the_schema_or_history() {
    let database = Database::new().await;
    for statement in [
        "ALTER TABLE audit_events DISABLE TRIGGER ALL",
        "DROP TABLE audit_events",
        "CREATE TABLE public.bypass (id int)",
        "UPDATE security_events SET details = '{}'",
        "DELETE FROM security_events",
        "UPDATE flyway_schema_history SET success = false",
        "TRUNCATE users",
    ] {
        assert_eq!(database.runtime_rejects(statement).await, "42501", "{statement}");
    }
}
