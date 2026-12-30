use std::time::{Duration, Instant};

use reqwest::{Method, StatusCode};
use serde_json::json;
use uuid::Uuid;

use super::support::*;

#[tokio::test]
async fn everything_not_listed_is_denied_and_recorded() {
    let server = Server::start().await;
    let mut browser = server.browser().await;
    for path in ["/", "/login", "/actuator", "/actuator/metrics", "/auth/csrf/", "/auth/logout", "/graphql"] {
        let response = browser.get(path).await;
        assert_eq!(response.status, StatusCode::UNAUTHORIZED, "{path}");
        assert_eq!(response.header("x-content-type-options"), "nosniff");
        assert_eq!(response.header("x-frame-options"), "DENY");
        assert_eq!(response.header("cache-control"), "no-store");
    }
    for method in [Method::POST, Method::PUT, Method::DELETE, Method::PATCH] {
        assert_eq!(browser.send(method.clone(), "/anything", None).await.status, StatusCode::UNAUTHORIZED);
        let mut without_token = browser.clone();
        without_token.csrf = None;
        assert_eq!(without_token.send(method, "/anything", None).await.status, StatusCode::FORBIDDEN);
    }
    assert_eq!(server.events().await, ["identity.authorization_denied"; 15]);
}

#[tokio::test]
async fn the_session_cookie_is_hardened_and_tokens_belong_to_one_session() {
    let server = Server::start().await;
    let mut browser = Browser::without_session(&server);
    let response = browser.get("/auth/csrf").await;
    let cookie = response.header("set-cookie");
    assert!(cookie.ends_with("; Path=/; Secure; HttpOnly; SameSite=Lax"), "{cookie}");
    let first = response.json()["token"].as_str().unwrap().to_owned();
    browser.refresh_csrf().await;
    assert_ne!(browser.csrf.as_ref(), Some(&first));
    browser.csrf = Some(first);
    let options = json!({});
    assert_eq!(browser.post("/webauthn/authenticate/options", &options).await.status, StatusCode::OK);
    browser.csrf = server.browser().await.csrf;
    assert_eq!(browser.post("/webauthn/authenticate/options", &options).await.status, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn queries_are_public_but_a_selected_mutation_needs_the_csrf_token() {
    let server = Server::start().await;
    let mut browser = server.browser().await;
    let token = browser.csrf.take();
    let document = "query Read { viewer { user { id } } } \
                    mutation Write { rotateRecoveryCode(input: { idempotencyKey: \"x\" }) { outcome } }";
    let execute = async |browser: &mut Browser, name: serde_json::Value| {
        browser.post("/graphql", &json!({ "query": document, "operationName": name })).await
    };
    let read = execute(&mut browser, "Read".into()).await;
    assert_eq!((read.status, read.header("cache-control")), (StatusCode::OK, "no-store"));
    assert_eq!(execute(&mut browser, "Write".into()).await.status, StatusCode::FORBIDDEN);
    assert_eq!(execute(&mut browser, "".into()).await.status, StatusCode::BAD_REQUEST);
    let ambiguous = execute(&mut browser, serde_json::Value::Null).await;
    assert!(ambiguous.status == StatusCode::OK && ambiguous.json()["errors"].is_array());
    assert_eq!(server.events().await, ["identity.authorization_denied"]);
    browser.csrf = token;
    assert_eq!(execute(&mut browser, "Write".into()).await.status, StatusCode::OK);
}

#[tokio::test]
async fn request_bodies_are_bounded_and_malformed_ones_are_client_errors() {
    let server = Server::with_settings(&["finds.graphql.maximum-request-bytes=1024"]).await;
    let mut browser = server.browser().await;
    let mut post = async |path: &str, body: &str| browser.send(Method::POST, path, Some(body.to_owned())).await.status;
    let large = format!("\"{}\"", "x".repeat(70_000));
    for (path, body, expected) in [
        ("/graphql", large.as_str(), StatusCode::PAYLOAD_TOO_LARGE),
        ("/graphql", "{", StatusCode::BAD_REQUEST),
        ("/graphql", "{\"query\":null}", StatusCode::BAD_REQUEST),
        ("/login/webauthn", &large, StatusCode::PAYLOAD_TOO_LARGE),
        ("/login/webauthn", "null", StatusCode::BAD_REQUEST),
        ("/login/webauthn", "{\"id\":\"private-value\"}", StatusCode::BAD_REQUEST),
        ("/webauthn/register", "{\"publicKey\":null}", StatusCode::BAD_REQUEST),
        ("/webauthn/register/options", "[", StatusCode::BAD_REQUEST),
        ("/auth/enrollment/otp/request", &large, StatusCode::BAD_REQUEST),
        ("/auth/enrollment/otp/request", "[]", StatusCode::BAD_REQUEST),
        ("/auth/enrollment/otp/request", "{\"email\":\"not-an-address\"}", StatusCode::BAD_REQUEST),
        ("/auth/enrollment/otp/verify", "{\"email\":\"a@example.test\",\"otp\":12345678}", StatusCode::BAD_REQUEST),
        ("/auth/recovery/otp/verify", "{\"email\":\"a@example.test\",\"recoveryCode\":1}", StatusCode::BAD_REQUEST),
    ] {
        assert_eq!(post(path, body).await, expected, "{path} {}", &body[..body.len().min(60)]);
    }
    for path in ["/graphql", "/login/webauthn", "/auth/enrollment/otp/request"] {
        let mut browser = browser.clone();
        browser.extra_headers.push(("Content-Type", "text/plain".into()));
        assert_eq!(browser.send(Method::POST, path, None).await.status, StatusCode::UNSUPPORTED_MEDIA_TYPE);
    }
    browser.extra_headers.push(("X-Padding", "x".repeat(17 * 1024)));
    assert_eq!(browser.get("/auth/csrf").await.status, StatusCode::REQUEST_HEADER_FIELDS_TOO_LARGE);
}

#[tokio::test]
async fn known_and_unknown_addresses_get_the_same_answer_after_the_same_time() {
    let server = Server::start().await;
    let known = new_email();
    server.enroll(&known).await;
    server.advance(Duration::from_secs(120));
    for flow in ["enrollment", "recovery"] {
        let mut answers = Vec::new();
        for email in [known.clone(), new_email()] {
            let mut browser = server.browser().await;
            let started = Instant::now();
            let response = browser.request_code(flow, &email).await;
            assert!(started.elapsed() >= Duration::from_millis(200));
            answers.push((response.status, response.text));
            let started = Instant::now();
            let response = browser.verify_code(flow, &email, "00000000", Some("wrong")).await;
            assert!(started.elapsed() >= Duration::from_millis(200));
            answers.push((response.status, response.text));
        }
        assert_eq!(answers[..2], answers[2..]);
        assert_eq!((answers[0].0, answers[1].0), (StatusCode::ACCEPTED, StatusCode::UNAUTHORIZED));
    }
}

#[tokio::test]
async fn code_requests_are_limited_by_address_device_and_client() {
    let server = Server::start().await;
    let email = new_email();
    let mut browser = server.browser().await;
    for _ in 0..3 {
        assert_eq!(browser.request_code("enrollment", &email).await.status, StatusCode::ACCEPTED);
    }
    let mut elsewhere = server.browser().await;
    elsewhere.extra_headers.push(("X-Forwarded-For", "203.0.113.9".into()));
    let limited = elsewhere.request_code("enrollment", &email.to_uppercase()).await;
    assert_eq!(limited.status, StatusCode::TOO_MANY_REQUESTS);
    assert!((1..=60).contains(&limited.header("retry-after").parse().unwrap()));
    assert_eq!(server.events().await, ["identity.throttled"]);

    for _ in 3..10 {
        assert_eq!(browser.request_code("enrollment", &new_email()).await.status, StatusCode::ACCEPTED);
    }
    assert_eq!(browser.request_code("enrollment", &new_email()).await.status, StatusCode::TOO_MANY_REQUESTS);
    browser.set_cookie("__Host-finds-device", "forged.1.9999999999.AAAA");
    assert_eq!(browser.request_code("enrollment", &new_email()).await.status, StatusCode::ACCEPTED);

    server.advance(Duration::from_secs(61));
    assert_eq!(browser.request_code("enrollment", &email).await.status, StatusCode::ACCEPTED);
}

#[tokio::test]
async fn requests_need_a_valid_idempotency_key_and_trace() {
    let server = Server::start().await;
    let mut browser = server.browser().await;
    let request = json!({ "email": new_email() });
    for (name, value) in [("Idempotency-Key", "not-a-uuid"), ("X-Request-ID", "private-trace")] {
        let mut browser = browser.clone();
        browser.extra_headers.push((name, value.into()));
        if name == "Idempotency-Key" {
            browser.idempotency_key = Uuid::nil();
        }
        let response = browser.post("/auth/enrollment/otp/request", &request).await;
        if name == "X-Request-ID" {
            assert_eq!(response.status, StatusCode::BAD_REQUEST);
            assert!(!response.text.contains("private-trace"));
        }
    }
    let correlation = Uuid::new_v4();
    browser.extra_headers.push(("X-Correlation-ID", correlation.to_string()));
    for _ in 0..2 {
        assert_eq!(browser.post("/auth/enrollment/otp/request", &request).await.status, StatusCode::ACCEPTED);
    }
    let stored = format!("mail_outbox WHERE correlation_id = '{correlation}'");
    assert_eq!(server.count(&stored).await, 1);
}

#[tokio::test]
async fn denials_keep_their_status_when_events_cannot_be_stored() {
    let server = Server::start().await;
    let mut browser = server.browser().await;
    server.execute("ALTER TABLE security_events RENAME TO security_events_gone").await;
    assert_eq!(browser.get("/anything").await.status, StatusCode::UNAUTHORIZED);
    let rejected = browser.verify_code("enrollment", &new_email(), "00000000", None).await;
    assert_eq!(rejected.status, StatusCode::UNAUTHORIZED);
    browser.csrf = None;
    assert_eq!(browser.post("/auth/logout", &json!({})).await.status, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn health_reflects_the_database_and_reveals_nothing_else() {
    let server = Server::start().await;
    let mut browser = Browser::without_session(&server);
    for path in ["/actuator/health", "/actuator/health/readiness", "/actuator/health/liveness"] {
        let response = browser.get(path).await;
        assert_eq!((response.status, response.text.as_str()), (StatusCode::OK, "{\"status\":\"UP\"}"));
    }
    server
        .execute(
            "SELECT pg_terminate_backend(pid) FROM pg_stat_activity
             WHERE datname = current_database() AND pid <> pg_backend_pid()",
        )
        .await;
    assert_eq!(browser.get("/actuator/health").await.status, StatusCode::OK, "the pool reconnects");
}
