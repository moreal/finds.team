use std::time::Duration;

use reqwest::StatusCode;
use serde_json::{Value, json};
use uuid::Uuid;

use super::authenticator::*;
use super::support::*;

const MINUTE: Duration = Duration::from_secs(60);

#[tokio::test]
async fn enrollment_login_and_recovery_replace_every_old_credential_and_session() {
    let server = Server::start().await;
    let email = new_email();
    let mut browser = server.browser().await;
    let before = browser.cookie("__Host-finds-session").unwrap().to_owned();
    browser.prove_address(&server, "enrollment", &email, None).await;
    assert_ne!(browser.cookie("__Host-finds-session").unwrap(), before);
    assert_eq!(browser.get("/auth/session").await.status, StatusCode::UNAUTHORIZED);
    assert_eq!(browser.graphql("{ viewer { user { id } } }").await.status, StatusCode::FORBIDDEN);

    let options = browser.post("/webauthn/register/options", &json!({})).await.json();
    assert_eq!(options["authenticatorSelection"]["userVerification"], "required");
    assert_eq!(options["user"]["displayName"], email.as_str());
    let mut old = Authenticator::new(Key::p256());
    let first = registration(old.register(&options));
    let completed = browser.post("/webauthn/register", &first).await.json();
    let recovery_code = completed["recoveryCode"].as_str().unwrap().to_owned();
    assert_eq!(browser.post("/webauthn/register", &first).await.json(), json!({ "success": true }));
    let mut changed = first.clone();
    changed["publicKey"]["label"] = "Other".into();
    assert_eq!(browser.post("/webauthn/register", &changed).await.status, StatusCode::CONFLICT);
    browser.idempotency_key = Uuid::new_v4();
    assert_eq!(browser.post("/webauthn/register", &first).await.status, StatusCode::UNAUTHORIZED);

    let restricted = browser.cookie("__Host-finds-session").unwrap().to_owned();
    let restricted_csrf = browser.csrf.clone();
    browser.login(&mut old).await;
    assert_ne!(browser.cookie("__Host-finds-session").unwrap(), restricted);
    let session = browser.get("/auth/session").await.json();
    assert_eq!((&session["authenticated"], &session["roles"]), (&json!(true), &json!(["USER"])));
    let mut stale = browser.clone();
    stale.csrf = restricted_csrf;
    assert_eq!(stale.login_options_status().await, StatusCode::FORBIDDEN);

    server.advance(2 * MINUTE);
    let mut recovering = server.browser().await;
    recovering.prove_address(&server, "recovery", &email, Some(&recovery_code)).await;
    let options = recovering.post("/webauthn/register/options", &json!({})).await.json();
    assert_eq!(options["excludeCredentials"][0]["id"], base64(&old.id));
    let mut new = Authenticator::new(Key::rsa());
    let completed = recovering.post("/webauthn/register", &registration(new.register(&options))).await.json();
    assert_ne!(completed["recoveryCode"].as_str().unwrap(), recovery_code);
    assert_eq!(browser.get("/auth/session").await.status, StatusCode::UNAUTHORIZED);
    let options = recovering.login_options().await;
    old.count += 1;
    let refused = recovering.post("/webauthn/authenticate", &old.assert(&options)).await;
    assert_eq!(refused.status, StatusCode::UNAUTHORIZED);
    recovering.login(&mut new).await;
}

#[tokio::test]
async fn failed_logins_change_nothing_and_are_recorded() {
    let server = Server::start().await;
    let (mut browser, mut authenticator, _) = server.enroll(&new_email()).await;
    authenticator.count = 5;
    let forgeries: [fn(&mut Value); 6] = [
        |credential| credential["response"]["signature"] = base64(&[0; 64]).into(),
        |credential| credential["response"]["userHandle"] = base64(&[0; 16]).into(),
        |credential| credential["response"]["userHandle"] = Value::Null,
        |credential| credential["type"] = "password".into(),
        |credential| credential["id"] = "AAAA".into(),
        |credential| (credential["id"], credential["rawId"]) = (base64(&[9; 16]).into(), base64(&[9; 16]).into()),
    ];
    let options = browser.login_options().await;
    for forge in forgeries {
        let mut credential = authenticator.assert(&options);
        forge(&mut credential);
        let response = browser.post("/webauthn/authenticate", &credential).await;
        assert_eq!(response.status, StatusCode::UNAUTHORIZED);
        assert_eq!(response.json()["detail"], "Passkey ceremony rejected");
    }
    let mut other = server.browser().await;
    other.login_options().await;
    assert_eq!(
        other.post("/webauthn/authenticate", &authenticator.assert(&options)).await.status,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(server.events().await, ["identity.webauthn_failed"; 7]);
    assert_eq!(server.scalar::<i64>("SELECT signature_count FROM passkey_credentials").await, 0);
    assert_eq!(server.count("user_sessions").await, 0);

    let accepted = authenticator.assert(&options);
    assert_eq!(browser.post("/webauthn/authenticate", &accepted).await.status, StatusCode::OK);
    assert_eq!(server.scalar::<i64>("SELECT signature_count FROM passkey_credentials").await, 5);
    browser.refresh_csrf().await;
    assert_eq!(browser.post("/webauthn/authenticate", &accepted).await.status, StatusCode::UNAUTHORIZED);
    assert_eq!(server.events().await.last().unwrap(), "identity.challenge_replay");
}

#[tokio::test]
async fn challenges_expire_after_five_minutes() {
    let server = Server::start().await;
    let (mut browser, authenticator, _) = server.enroll(&new_email()).await;
    let options = browser.login_options().await;
    server.advance(5 * MINUTE);
    assert_eq!(
        browser.post("/webauthn/authenticate", &authenticator.assert(&options)).await.status,
        StatusCode::UNAUTHORIZED
    );
}

#[tokio::test]
async fn parallel_submissions_of_one_assertion_have_one_winner() {
    let server = Server::start().await;
    let (mut browser, authenticator, _) = server.enroll(&new_email()).await;
    let options = browser.login_options().await;
    let credential = authenticator.assert(&options);
    let submissions = std::array::from_fn::<_, 8, _>(|_| {
        let (mut browser, credential) = (browser.clone(), credential.clone());
        tokio::spawn(async move { browser.post("/webauthn/authenticate", &credential).await.status })
    });
    let mut accepted = 0;
    for submission in submissions {
        accepted += usize::from(submission.await.unwrap() == StatusCode::OK);
    }
    assert_eq!(accepted, 1);
    assert_eq!(server.count("user_sessions").await, 1);
}

#[tokio::test]
async fn sessions_follow_the_stored_account_and_not_the_login() {
    let server = Server::start().await;
    let (mut browser, _) = server.sign_in(ADMIN).await;
    assert_eq!(browser.get("/auth/session").await.json()["roles"], json!(["ADMIN", "USER"]));
    server.execute("DELETE FROM user_roles WHERE role = 'ADMIN'").await;
    assert_eq!(browser.get("/auth/session").await.json()["roles"], json!(["USER"]));
    server.execute("UPDATE users SET status = 'SUSPENDED'").await;
    assert_eq!(browser.get("/auth/session").await.status, StatusCode::UNAUTHORIZED);
    server.execute("UPDATE users SET status = 'ACTIVE'").await;
    assert_eq!(browser.get("/auth/session").await.status, StatusCode::OK);
    server.advance(12 * 60 * MINUTE);
    assert_eq!(browser.get("/auth/session").await.status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn logout_revokes_once_and_can_be_retried_after_a_failure() {
    let server = Server::start().await;
    let (mut browser, _) = server.sign_in(&new_email()).await;
    server.execute("ALTER TABLE audit_events RENAME TO audit_events_gone").await;
    let failed = browser.post("/auth/logout", &json!({})).await;
    assert_eq!(failed.status, StatusCode::INTERNAL_SERVER_ERROR);
    assert!(!failed.text.contains("audit_events"));
    server.execute("ALTER TABLE audit_events_gone RENAME TO audit_events").await;
    assert_eq!(browser.get("/auth/session").await.status, StatusCode::OK);

    let mut other_tab = browser.clone();
    assert_eq!(browser.post("/auth/logout", &json!({})).await.status, StatusCode::NO_CONTENT);
    assert_eq!(browser.cookie("__Host-finds-session"), Some(""));
    assert_eq!(server.count("user_sessions WHERE revoked_at IS NOT NULL").await, 1);
    assert_eq!(other_tab.get("/auth/session").await.status, StatusCode::UNAUTHORIZED);
    assert_eq!(other_tab.post("/auth/logout", &json!({})).await.status, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn a_failed_registration_commits_nothing_and_can_be_retried() {
    let server = Server::start().await;
    let mut browser = server.browser().await;
    browser.prove_address(&server, "enrollment", &new_email(), None).await;
    let options = browser.post("/webauthn/register/options", &json!({})).await.json();
    let body = registration(Authenticator::new(Key::ed25519()).register(&options));
    server.execute("ALTER TABLE audit_events RENAME TO audit_events_gone").await;
    assert_eq!(browser.post("/webauthn/register", &body).await.status, StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(server.count("passkey_credentials").await, 0);
    assert_eq!(server.count("users WHERE status = 'PENDING_PASSKEY'").await, 1);
    server.execute("ALTER TABLE audit_events_gone RENAME TO audit_events").await;
    assert!(browser.post("/webauthn/register", &body).await.json()["recoveryCode"].is_string());
}

#[tokio::test]
async fn an_additional_passkey_keeps_the_login_and_every_retry_is_harmless() {
    let server = Server::start().await;
    let (mut browser, _) = server.sign_in(&new_email()).await;
    let session = browser.cookie("__Host-finds-session").unwrap().to_owned();
    let key = Uuid::new_v4();
    assert_eq!(browser.begin(key).await, StatusCode::OK);
    assert_eq!(browser.begin(key).await, StatusCode::OK);
    assert_eq!(server.count("restricted_sessions WHERE scope = 'ADDITIONAL_PASSKEY'").await, 1);
    assert_eq!(browser.graphql("{ viewer { user { id } } }").await.status, StatusCode::FORBIDDEN);
    assert_eq!(browser.post("/webauthn/register/options", &json!({})).await.status, StatusCode::UNAUTHORIZED);
    assert_eq!(browser.additional_options(Uuid::new_v4()).await.status, StatusCode::UNAUTHORIZED);

    let options = browser.additional_options(key).await.json();
    let mut second = Authenticator::new(Key::ed25519());
    let body = registration(second.register(&options));
    browser.idempotency_key = Uuid::new_v4();
    let completed = browser.post("/webauthn/register", &body).await.json();
    assert!(completed["passkeyId"].is_string() && completed.get("recoveryCode").is_none());
    assert_eq!(browser.post("/webauthn/register", &body).await.json(), completed);
    assert_eq!(browser.cookie("__Host-finds-session").unwrap(), session);
    assert_eq!(browser.graphql("{ viewer { user { id } } }").await.status, StatusCode::OK);
    assert_eq!(browser.begin(key).await, StatusCode::FORBIDDEN);
    assert_eq!(server.count("passkey_credentials").await, 2);
    browser.login(&mut second).await;
}

#[tokio::test]
async fn canceling_ends_only_the_pending_registration() {
    let server = Server::start().await;
    let (mut browser, _) = server.sign_in(&new_email()).await;
    let (first, second) = (Uuid::new_v4(), Uuid::new_v4());
    assert_eq!(browser.begin(first).await, StatusCode::OK);
    assert_eq!(browser.begin(second).await, StatusCode::OK);
    assert_eq!(browser.begin(first).await, StatusCode::FORBIDDEN, "superseded");
    let options = browser.additional_options(second).await.json();

    let cancel = async |browser: &mut Browser, key| {
        browser.idempotency_key = key;
        browser.post("/webauthn/register/cancel", &json!({})).await.status
    };
    assert_eq!(cancel(&mut browser, first).await, StatusCode::FORBIDDEN);
    assert_eq!(cancel(&mut browser, second).await, StatusCode::OK);
    assert_eq!(cancel(&mut browser, second).await, StatusCode::OK);
    assert_eq!(browser.begin(second).await, StatusCode::FORBIDDEN, "canceled");
    let late = registration(Authenticator::new(Key::ed25519()).register(&options));
    assert_eq!(browser.post("/webauthn/register", &late).await.status, StatusCode::UNAUTHORIZED);
    assert_eq!(browser.graphql("{ viewer { user { id } } }").await.status, StatusCode::OK);
    assert_eq!(browser.begin(Uuid::new_v4()).await, StatusCode::OK);
    assert_eq!(cancel(&mut browser, second).await, StatusCode::FORBIDDEN, "cannot cancel a later registration");
    assert_eq!(server.count("passkey_credentials").await, 1);
}

#[tokio::test]
async fn an_additional_passkey_requires_a_recent_login_of_the_expected_user() {
    let server = Server::start().await;
    let (mut other, _) = server.sign_in(&new_email()).await;
    let (mut browser, _) = server.sign_in(&new_email()).await;
    let other_id = other.global_id().await;
    let begin = async |browser: &mut Browser, body: Value| {
        browser.idempotency_key = Uuid::new_v4();
        browser.post("/webauthn/register/begin", &body).await.status
    };
    assert_eq!(begin(&mut browser, json!({ "expectedUserId": other_id })).await, StatusCode::FORBIDDEN);
    assert_eq!(begin(&mut browser, json!({})).await, StatusCode::FORBIDDEN);
    let mut anonymous = server.browser().await;
    assert_eq!(begin(&mut anonymous, json!({ "expectedUserId": other_id })).await, StatusCode::UNAUTHORIZED);
    server.advance(6 * MINUTE);
    assert_eq!(browser.begin(Uuid::new_v4()).await, StatusCode::FORBIDDEN);
    assert_eq!(server.count("restricted_sessions WHERE scope = 'ADDITIONAL_PASSKEY'").await, 0);
}

#[tokio::test]
async fn begin_commands_are_limited_per_session_without_forgetting_old_ones() {
    let server = Server::start().await;
    let (mut browser, _) = server.sign_in(&new_email()).await;
    let first = Uuid::new_v4();
    assert_eq!(browser.begin(first).await, StatusCode::OK);
    for _ in 1..64 {
        assert_eq!(browser.begin(Uuid::new_v4()).await, StatusCode::OK);
    }
    assert_eq!(browser.begin(Uuid::new_v4()).await, StatusCode::FORBIDDEN);
    assert_eq!(browser.begin(first).await, StatusCode::FORBIDDEN);
}

impl Browser {
    async fn login_options_status(&mut self) -> StatusCode {
        self.post("/webauthn/authenticate/options", &json!({})).await.status
    }
}
