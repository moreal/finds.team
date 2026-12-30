use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use adapter_persistence::PgConnectOptions;
use async_trait::async_trait;
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use finds_application::testing::ManualClock;
use finds_domain::time::Instant;
use mail::{DeliveryContext, DeliveryResult, MailMessage, MailProvider, MailTransport};
use reqwest::{Method, StatusCode};
use serde_json::{Value, json};
use sqlx::{AssertSqlSafe, Connection, Executor, PgConnection, PgPool};
use tokio::net::TcpListener;
use uuid::Uuid;

use super::authenticator::{Authenticator, Key};
use crate::Application;
use crate::settings::{Properties, Settings};

#[derive(Clone, Default)]
pub struct Inbox(Arc<Mutex<Vec<MailMessage>>>);

#[async_trait]
impl MailTransport for Inbox {
    fn provider(&self) -> MailProvider {
        MailProvider::new("inbox").unwrap()
    }

    async fn send(&self, message: &MailMessage, _: &DeliveryContext) -> DeliveryResult {
        self.0.lock().unwrap().push(message.clone());
        DeliveryResult::Accepted { provider: self.provider(), message_id: "accepted".into() }
    }
}

/// The whole application on its own database and port.
pub struct Server {
    pub url: String,
    pub clock: Arc<ManualClock>,
    /// Connected as the owner of the schema.
    pub database: PgPool,
    inbox: Inbox,
}

static NEXT_EMAIL: AtomicU64 = AtomicU64::new(0);

/// An address no other test uses, because rate limits count per address.
pub fn new_email() -> String {
    format!("private-{}@example.test", NEXT_EMAIL.fetch_add(1, Ordering::Relaxed))
}

pub const ADMIN: &str = "admin@example.test";

pub async fn new_database() -> PgConnectOptions {
    let server: PgConnectOptions = std::env::var("FINDS_TEST_DATABASE_URL")
        .expect("Set FINDS_TEST_DATABASE_URL to a PostgreSQL superuser URL")
        .parse()
        .unwrap();
    let name = format!("finds_test_{}_{}", Instant::now().epoch_seconds(), Uuid::new_v4().simple());
    let mut admin = PgConnection::connect_with(&server).await.unwrap();
    admin
        .execute(
            "SELECT pg_advisory_lock(1);
             DO $$ BEGIN
               IF NOT EXISTS (SELECT FROM pg_roles WHERE rolname = 'finds_app') THEN CREATE ROLE finds_app; END IF;
             END $$;
             SELECT pg_advisory_unlock(1)",
        )
        .await
        .unwrap();
    admin.execute(AssertSqlSafe(format!("CREATE DATABASE {name}"))).await.unwrap();
    server.database(&name)
}

impl Server {
    pub async fn start() -> Self {
        Self::with_settings(&[]).await
    }

    pub async fn with_settings(changes: &[&str]) -> Self {
        let defaults = [
            "spring.profiles.active=test",
            "finds.mail.recording=true",
            "finds.mail.scan-interval=100ms",
            "finds.crawl.scan-interval=1h",
            "finds.security.trusted-proxy-cidrs=127.0.0.0/8",
            &format!("finds.security.admin-emails={ADMIN}"),
            &format!("finds.security.hash-keys.1={}", STANDARD.encode([1; 32])),
        ];
        let arguments = defaults.iter().chain(changes).map(|argument| format!("--{argument}"));
        let mut settings = Settings::load(&Properties::new(arguments, []).unwrap()).unwrap();
        let database = new_database().await;
        settings.runtime_database = database.clone().options([("role", "finds_app")]);
        settings.migration_database = database.clone();
        let clock = Arc::new(ManualClock::new(Instant::now().truncated_to_micros()));
        let inbox = Inbox::default();
        let application = Application::start(settings, Arc::new(inbox.clone()), clock.clone()).await.unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(application.serve(listener, std::future::pending()));
        Self { url, clock, database: PgPool::connect_with(database).await.unwrap(), inbox }
    }

    pub fn advance(&self, duration: Duration) {
        use finds_application::ports::Clock;
        self.clock.set(self.clock.now().saturating_add(duration));
    }

    pub async fn scalar<T>(&self, sql: impl Into<String>) -> T
    where
        T: for<'r> sqlx::Decode<'r, sqlx::Postgres> + sqlx::Type<sqlx::Postgres> + Send + Unpin,
    {
        sqlx::query_scalar(AssertSqlSafe(sql.into())).fetch_one(&self.database).await.unwrap()
    }

    pub async fn count(&self, from: &str) -> i64 {
        self.scalar(format!("SELECT count(*) FROM {from}")).await
    }

    pub async fn execute(&self, sql: impl Into<String>) {
        self.database.execute(AssertSqlSafe(sql.into())).await.unwrap();
    }

    pub async fn events(&self) -> Vec<String> {
        sqlx::query_scalar("SELECT action FROM security_events ORDER BY ctid").fetch_all(&self.database).await.unwrap()
    }

    /// Waits for the next code delivered to an address.
    pub async fn code(&self, email: &str) -> String {
        for _ in 0..100 {
            let found = {
                let mut messages = self.inbox.0.lock().unwrap();
                let index = messages
                    .iter()
                    .position(|message| message.recipients.all().any(|recipient| recipient.address() == email));
                index.map(|index| messages.remove(index))
            };
            if let Some(message) = found {
                let text = message.content.text().unwrap().to_owned();
                let digits = text.split(|character: char| !character.is_ascii_digit());
                return digits.into_iter().find(|digits| digits.len() == 8).unwrap().to_owned();
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("no code was delivered");
    }

    pub async fn browser(&self) -> Browser {
        let mut browser = Browser::without_session(self);
        browser.refresh_csrf().await;
        browser
    }

    /// A new account with one Passkey, in a restricted session that has just finished enrollment.
    pub async fn enroll(&self, email: &str) -> (Browser, Authenticator, Value) {
        let mut browser = self.browser().await;
        browser.prove_address(self, "enrollment", email, None).await;
        let options = browser.post("/webauthn/register/options", &json!({})).await.json();
        let mut authenticator = Authenticator::new(Key::ed25519());
        let registration = registration(authenticator.register(&options));
        let response = browser.post("/webauthn/register", &registration).await;
        assert_eq!(response.status, StatusCode::OK);
        (browser, authenticator, response.json())
    }

    pub async fn sign_in(&self, email: &str) -> (Browser, Authenticator) {
        let (mut browser, mut authenticator, _) = self.enroll(email).await;
        browser.login(&mut authenticator).await;
        (browser, authenticator)
    }
}

pub fn registration(credential: Value) -> Value {
    json!({ "publicKey": { "credential": credential, "label": "My key" } })
}

pub struct Reply {
    pub status: StatusCode,
    pub headers: reqwest::header::HeaderMap,
    pub text: String,
}

impl Reply {
    pub fn json(&self) -> Value {
        serde_json::from_str(&self.text).unwrap_or_else(|_| panic!("{} {}", self.status, self.text))
    }

    pub fn header(&self, name: &str) -> &str {
        self.headers.get(name).map_or("", |value| value.to_str().unwrap())
    }
}

#[derive(Clone)]
pub struct Browser {
    client: reqwest::Client,
    url: String,
    cookies: Vec<(String, String)>,
    pub csrf: Option<String>,
    pub idempotency_key: Uuid,
    pub extra_headers: Vec<(&'static str, String)>,
}

impl Browser {
    pub fn without_session(server: &Server) -> Self {
        let _ = rustls_provider();
        Self {
            client: reqwest::Client::builder().no_proxy().build().unwrap(),
            url: server.url.clone(),
            cookies: Vec::new(),
            csrf: None,
            idempotency_key: Uuid::new_v4(),
            extra_headers: Vec::new(),
        }
    }

    pub fn cookie(&self, name: &str) -> Option<&str> {
        self.cookies.iter().find(|(key, _)| key == name).map(|(_, value)| value.as_str())
    }

    pub fn set_cookie(&mut self, name: &str, value: &str) {
        self.cookies.retain(|(key, _)| key != name);
        self.cookies.push((name.to_owned(), value.to_owned()));
    }

    pub async fn send(&mut self, method: Method, path: &str, body: Option<String>) -> Reply {
        let cookies: Vec<_> = self.cookies.iter().map(|(name, value)| format!("{name}={value}")).collect();
        let mut request = self
            .client
            .request(method, format!("{}{path}", self.url))
            .header("Idempotency-Key", self.idempotency_key.to_string());
        if !cookies.is_empty() {
            request = request.header("Cookie", cookies.join("; "));
        }
        if let Some(token) = &self.csrf {
            request = request.header("X-CSRF-TOKEN", token);
        }
        if let Some(body) = body {
            request = request.header("Content-Type", "application/json").body(body);
        }
        for (name, value) in &self.extra_headers {
            request = request.header(*name, value);
        }
        let response = request.send().await.unwrap();
        let (status, headers) = (response.status(), response.headers().clone());
        for cookie in headers.get_all("set-cookie") {
            let (name, value) = cookie.to_str().unwrap().split(';').next().unwrap().split_once('=').unwrap();
            self.set_cookie(name, value);
        }
        Reply { status, headers, text: response.text().await.unwrap() }
    }

    pub async fn get(&mut self, path: &str) -> Reply {
        self.send(Method::GET, path, None).await
    }

    pub async fn post(&mut self, path: &str, body: &Value) -> Reply {
        self.send(Method::POST, path, Some(body.to_string())).await
    }

    pub async fn graphql(&mut self, query: &str) -> Reply {
        self.post("/graphql", &json!({ "query": query })).await
    }

    pub async fn refresh_csrf(&mut self) {
        self.csrf = Some(self.get("/auth/csrf").await.json()["token"].as_str().unwrap().to_owned());
    }

    pub async fn request_code(&mut self, flow: &str, email: &str) -> Reply {
        self.idempotency_key = Uuid::new_v4();
        self.post(&format!("/auth/{flow}/otp/request"), &json!({ "email": email })).await
    }

    pub async fn verify_code(&mut self, flow: &str, email: &str, code: &str, recovery: Option<&str>) -> Reply {
        let body = json!({ "email": email, "otp": code, "recoveryCode": recovery });
        self.post(&format!("/auth/{flow}/otp/verify"), &body).await
    }

    pub async fn prove_address(&mut self, server: &Server, flow: &str, email: &str, recovery: Option<&str>) {
        assert_eq!(self.request_code(flow, email).await.status, StatusCode::ACCEPTED);
        let code = server.code(email).await;
        assert_eq!(self.verify_code(flow, email, &code, recovery).await.status, StatusCode::OK);
        self.refresh_csrf().await;
    }

    pub async fn login_options(&mut self) -> Value {
        self.post("/webauthn/authenticate/options", &json!({})).await.json()
    }

    pub async fn login(&mut self, authenticator: &mut Authenticator) {
        let options = self.login_options().await;
        authenticator.count += 1;
        let response = self.post("/login/webauthn", &authenticator.assert(&options)).await;
        assert_eq!(response.status, StatusCode::OK, "{}", response.text);
        self.refresh_csrf().await;
    }

    pub async fn global_id(&mut self) -> String {
        self.get("/auth/session").await.json()["userGlobalId"].as_str().unwrap().to_owned()
    }

    pub async fn begin(&mut self, key: Uuid) -> StatusCode {
        let user = self.global_id().await;
        self.idempotency_key = key;
        self.post("/webauthn/register/begin", &json!({ "expectedUserId": user })).await.status
    }

    pub async fn additional_options(&mut self, key: Uuid) -> Reply {
        let user = self.global_id().await;
        self.post("/webauthn/register/options", &json!({ "expectedUserId": user, "beginKey": key.to_string() })).await
    }
}

fn rustls_provider() -> Result<(), Arc<rustls::crypto::CryptoProvider>> {
    rustls::crypto::aws_lc_rs::default_provider().install_default()
}
