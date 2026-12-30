//! The HTTP boundary. A request reaches only what [`Web::route`] lists; everything else is denied.

mod client;
mod otp;

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use adapter_graphql::{GraphqlApi, GraphqlRequest, NodeId, requires_csrf};
use adapter_persistence::Postgres;
use axum::Router;
use axum::body::{Body, Bytes, to_bytes};
use axum::extract::{ConnectInfo, Request, State};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header as names};
use axum::response::Response;
use finds_application::Error;
use finds_application::audit::{SecurityEvent, SecurityEventAction};
use finds_application::command::{CommandMetadata, TraceIds, parse_uuid};
use finds_application::identity::Identity;
use finds_application::ports::{AuthRateLimit, SecurityEventLog};
use ipnet::IpNet;
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Map, Value, json};
use tokio::sync::OwnedMutexGuard;
use uuid::Uuid;

use self::otp::{Flow, Step};
use crate::additional::Permission;
use crate::ceremonies::{AssertionResponse, Ceremonies, Credential, NewPasskey, Refusal};
use crate::name_uuid;
use crate::schedule::CrawlScheduler;
use crate::session::{Session, Sessions};

const SESSION_COOKIE: &str = "JSESSIONID";
const CSRF_HEADER: &str = "X-CSRF-TOKEN";
const MAX_HEADER_BYTES: usize = 16 * 1024;
const MAX_PASSKEY_BODY: usize = 64 * 1024;
const BODY_TIMEOUT: Duration = Duration::from_secs(30);
const HEALTH_TIMEOUT: Duration = Duration::from_secs(3);

pub struct Web {
    pub ceremonies: Ceremonies,
    pub graphql: GraphqlApi,
    pub graphql_maximum_bytes: usize,
    pub sessions: Arc<Sessions>,
    pub rate_limit: Arc<dyn AuthRateLimit>,
    pub security_events: Arc<dyn SecurityEventLog>,
    pub trusted_proxies: Vec<IpNet>,
    pub database: Postgres,
    pub crawls: Arc<CrawlScheduler>,
}

/// Exclusive access for the rest of the request. `None` without a valid session cookie.
type LockedSession = Option<OwnedMutexGuard<Session>>;
type Reply = Result<Response, Rejection>;

struct Caller {
    method: Method,
    path: String,
    headers: HeaderMap,
    peer: SocketAddr,
}

struct Rejection {
    status: StatusCode,
    detail: &'static str,
    retry_after: Option<Duration>,
    event: Option<SecurityEventAction>,
}

impl Rejection {
    const fn new(status: StatusCode, detail: &'static str) -> Self {
        Self { status, detail, retry_after: None, event: None }
    }

    fn recorded(self, event: SecurityEventAction) -> Self {
        Self { event: Some(event), ..self }
    }

    fn denied(status: StatusCode) -> Self {
        Self::new(status, "Request rejected").recorded(SecurityEventAction::AuthorizationDenied)
    }
}

impl From<Error> for Rejection {
    fn from(error: Error) -> Self {
        tracing::error!(%error, "Request failed");
        Self::new(StatusCode::INTERNAL_SERVER_ERROR, "The request could not be processed")
    }
}

impl From<Refusal> for Rejection {
    fn from(refusal: Refusal) -> Self {
        let rejected = |event| Self::new(StatusCode::UNAUTHORIZED, "Passkey ceremony rejected").recorded(event);
        match refusal {
            Refusal::Rejected => rejected(SecurityEventAction::WebauthnFailed),
            Refusal::Replayed => rejected(SecurityEventAction::ChallengeReplay),
            Refusal::Conflict => Self::new(StatusCode::CONFLICT, "Idempotency request conflict"),
            Refusal::Unavailable(error) => error.into(),
        }
    }
}

const MALFORMED_PASSKEY: Rejection = Rejection::new(StatusCode::BAD_REQUEST, "Malformed Passkey request");
const MALFORMED_GRAPHQL: Rejection = Rejection::new(StatusCode::BAD_REQUEST, "Malformed GraphQL request");

pub fn router(web: Arc<Web>) -> Router {
    Router::new().fallback(handle).with_state(web)
}

/// Runs in a task of its own: a client that disconnects must not cancel a mutation, or separate a
/// committed ceremony from its session.
async fn handle(State(web): State<Arc<Web>>, ConnectInfo(peer): ConnectInfo<SocketAddr>, request: Request) -> Response {
    let answer = tokio::spawn(async move {
        let (parts, body) = request.into_parts();
        let path = parts.uri.path().to_owned();
        let caller = Caller { method: parts.method, path, headers: parts.headers, peer };
        let reply = web.route(&caller, body).await;
        web.conclude(&caller, reply).await
    });
    let mut response = answer
        .await
        .unwrap_or_else(|_| problem(StatusCode::INTERNAL_SERVER_ERROR, "The request could not be processed"));
    let headers = response.headers_mut();
    for (name, value) in [
        (names::CACHE_CONTROL, "no-store"),
        (names::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        (names::X_FRAME_OPTIONS, "DENY"),
        (names::X_XSS_PROTECTION, "0"),
    ] {
        headers.insert(name, HeaderValue::from_static(value));
    }
    response
}

impl Caller {
    /// Trace IDs are optional but must be valid when present.
    fn command_metadata(&self) -> Option<CommandMetadata> {
        let random = TraceIds::random();
        let id = |name, default| header(&self.headers, name).map_or(Some(default), parse_uuid);
        Some(CommandMetadata {
            trace: TraceIds {
                request_id: id("x-request-id", random.request_id)?,
                correlation_id: id("x-correlation-id", random.correlation_id)?,
            },
            idempotency_key: self.idempotency_key()?,
        })
    }

    fn idempotency_key(&self) -> Option<Uuid> {
        header(&self.headers, "idempotency-key").and_then(parse_uuid)
    }

    fn require_json(&self) -> Result<(), Rejection> {
        let media_type = header(&self.headers, "content-type").and_then(|value| value.split(';').next());
        if media_type.is_some_and(|value| value.trim().eq_ignore_ascii_case("application/json")) {
            Ok(())
        } else {
            Err(Rejection::new(StatusCode::UNSUPPORTED_MEDIA_TYPE, "The request must be JSON"))
        }
    }
}

impl Web {
    fn identity(&self) -> &Identity {
        &self.ceremonies.identity
    }

    async fn route(&self, caller: &Caller, body: Body) -> Reply {
        let header_bytes: usize = caller.headers.iter().map(|(name, value)| name.as_str().len() + value.len()).sum();
        if header_bytes > MAX_HEADER_BYTES {
            let status = StatusCode::REQUEST_HEADER_FIELDS_TOO_LARGE;
            return Err(Rejection::new(status, "The request headers are too large"));
        }
        let path = caller.path.as_str();
        match (caller.method.as_str(), path) {
            ("GET", "/actuator/health" | "/actuator/health/" | "/actuator/health/readiness") => {
                return Ok(self.health().await);
            }
            ("GET", "/actuator/health/liveness") => return Ok(health_response(true)),
            _ => {}
        }
        let mut session = self.session(&caller.headers).await;
        let changes_state = !matches!(caller.method, Method::GET | Method::HEAD | Method::OPTIONS | Method::TRACE);
        if changes_state && path != "/graphql" && !has_csrf_token(&session, &caller.headers) {
            return Err(Rejection::denied(StatusCode::FORBIDDEN));
        }
        match (caller.method.as_str(), path) {
            ("GET", "/auth/csrf") => Ok(self.csrf(session)),
            ("GET", "/auth/session") => self.current_user(session).await,
            ("POST", "/graphql") => self.graphql(caller, session, body).await,
            ("POST", "/auth/enrollment/otp/request") => {
                self.otp(caller, body, session, Flow::Enrollment, Step::Request).await
            }
            ("POST", "/auth/enrollment/otp/verify") => {
                self.otp(caller, body, session, Flow::Enrollment, Step::Verify).await
            }
            ("POST", "/auth/recovery/otp/request") => {
                self.otp(caller, body, session, Flow::Recovery, Step::Request).await
            }
            ("POST", "/auth/recovery/otp/verify") => {
                self.otp(caller, body, session, Flow::Recovery, Step::Verify).await
            }
            ("POST", _) => {
                let session = session.as_deref_mut().ok_or(Rejection::denied(StatusCode::FORBIDDEN))?;
                self.session_command(caller, session, body).await
            }
            _ => Err(Rejection::denied(StatusCode::UNAUTHORIZED)),
        }
    }

    async fn session_command(&self, caller: &Caller, session: &mut Session, body: Body) -> Reply {
        match caller.path.as_str() {
            "/auth/logout" => self.logout(session).await,
            "/webauthn/authenticate/options" => Ok(ok(&self.ceremonies.authentication_options(session).await?)),
            "/login/webauthn" => {
                let assertion: Credential<AssertionResponse> = passkey_body(caller, body).await?;
                self.ceremonies.authenticate(session, &assertion).await?;
                self.sessions.rotate(session);
                let mut response = ok(&json!({ "authenticated": true }));
                set_cookie(&mut response, &session_cookie(session.id()));
                Ok(response)
            }
            "/webauthn/register/options" => {
                let target = optional_body(caller, body).await?;
                Ok(ok(&self.ceremonies.registration_options(session, &target).await?))
            }
            "/webauthn/register" => {
                #[derive(Deserialize)]
                #[serde(rename_all = "camelCase")]
                struct Registration {
                    public_key: NewPasskey,
                }
                let Registration { public_key } = passkey_body(caller, body).await?;
                let metadata = caller.command_metadata().ok_or(MALFORMED_PASSKEY)?;
                Ok(ok(&self.ceremonies.register(session, &public_key, metadata).await?))
            }
            "/webauthn/register/begin" => {
                #[derive(Default, Deserialize)]
                #[serde(rename_all = "camelCase", default)]
                struct Begin {
                    expected_user_id: Option<String>,
                }
                let Begin { expected_user_id } = optional_body(caller, body).await?;
                let key = caller.idempotency_key();
                let permission = self.ceremonies.begin_additional(session, key, expected_user_id.as_deref()).await?;
                permitted(permission, &json!({ "ready": true }))
            }
            "/webauthn/register/cancel" => {
                let permission = self.ceremonies.cancel_additional(session, caller.idempotency_key()).await?;
                permitted(permission, &json!({ "success": true }))
            }
            _ => Err(Rejection::denied(StatusCode::UNAUTHORIZED)),
        }
    }

    /// Records a rejection for security review, then answers it whether or not that worked.
    async fn conclude(&self, caller: &Caller, reply: Reply) -> Response {
        let rejection = match reply {
            Ok(response) => return response,
            Err(rejection) => rejection,
        };
        if let Some(action) = rejection.event {
            let random = TraceIds::random();
            let id = |name, default| header(&caller.headers, name).and_then(parse_uuid).unwrap_or(default);
            let trace = TraceIds {
                request_id: id("x-request-id", random.request_id),
                correlation_id: id("x-correlation-id", random.correlation_id),
            };
            let event = SecurityEvent::anonymous(action, self.identity().clock.now(), trace);
            if self.security_events.append(&event).await.is_err() {
                tracing::warn!(action = action.name(), "Security event storage unavailable");
            }
        }
        let mut response = problem(rejection.status, rejection.detail);
        if let Some(delay) = rejection.retry_after {
            response.headers_mut().insert(names::RETRY_AFTER, HeaderValue::from(delay.as_secs().max(1)));
        }
        response
    }

    async fn session(&self, headers: &HeaderMap) -> LockedSession {
        let id = cookie(headers, SESSION_COOKIE)?;
        let session = self.sessions.find(id)?.lock_owned().await;
        // A login or logout may have replaced the ID while this request waited.
        (session.id() == id).then_some(session)
    }

    fn csrf(&self, session: LockedSession) -> Response {
        let body = |session: &Session| ok(&json!({ "token": session.masked_csrf_token(), "headerName": CSRF_HEADER }));
        if let Some(session) = session {
            return body(&session);
        }
        let (id, session) = self.sessions.create();
        let session = session.try_lock().expect("nobody else knows a new session");
        let mut response = body(&session);
        set_cookie(&mut response, &session_cookie(&id));
        response
    }

    async fn current_user(&self, session: LockedSession) -> Reply {
        let login = session.and_then(|session| session.login);
        let rejection = Rejection::new(StatusCode::UNAUTHORIZED, "Authentication request rejected");
        let actor = self.ceremonies.principal(login).await?.ok_or(rejection)?.actor;
        let mut roles: Vec<_> = actor.roles.iter().map(|role| role.name()).collect();
        roles.sort_unstable();
        Ok(ok(&json!({
            "authenticated": true,
            "userId": actor.user_id.0.to_string(),
            "userGlobalId": NodeId::User(actor.user_id).encode(),
            "roles": roles,
            "authenticatedAt": actor.authenticated_at.to_string(),
        })))
    }

    /// The browser session ends only after the stored session is revoked, so a failure can be retried.
    async fn logout(&self, session: &mut Session) -> Reply {
        if let Some(principal) = self.ceremonies.principal(session.login).await? {
            let metadata = CommandMetadata {
                trace: TraceIds::random(),
                idempotency_key: name_uuid(&format!("session.logout:{}", principal.session_id.0)),
            };
            self.identity().logout(&principal, &metadata).await?;
        }
        self.sessions.remove(session);
        let mut response = Response::new(Body::empty());
        *response.status_mut() = StatusCode::NO_CONTENT;
        set_cookie(&mut response, &format!("{SESSION_COOKIE}=; Path=/; Max-Age=0; Secure; HttpOnly; SameSite=Lax"));
        Ok(response)
    }

    async fn graphql(&self, caller: &Caller, session: LockedSession, body: Body) -> Reply {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Input {
            query: String,
            operation_name: Option<String>,
            variables: Option<Map<String, Value>>,
        }
        if session.as_ref().is_some_and(|session| session.restricted.is_some()) {
            return Err(Rejection::denied(StatusCode::FORBIDDEN));
        }
        let has_csrf_token = has_csrf_token(&session, &caller.headers);
        let login = session.and_then(|session| session.login);
        caller.require_json()?;
        let Some(body) = read_body(caller, body, self.graphql_maximum_bytes).await else {
            let message = "GraphQL request body is too large";
            return Ok(json_response(StatusCode::PAYLOAD_TOO_LARGE, &json!({ "errors": [{ "message": message }] })));
        };
        let input: Input = serde_json::from_slice(&body).map_err(|_| MALFORMED_GRAPHQL)?;
        if input.operation_name.as_deref() == Some("") {
            return Err(MALFORMED_GRAPHQL);
        }
        let request = GraphqlRequest {
            query: input.query,
            operation_name: input.operation_name,
            variables: input.variables.unwrap_or_default(),
        };
        if requires_csrf(&request) && !has_csrf_token {
            return Err(Rejection::denied(StatusCode::FORBIDDEN));
        }
        let principal = self.ceremonies.principal(login).await?;
        Ok(ok(&self.graphql.execute(request, principal).await))
    }

    async fn health(&self) -> Response {
        let database = tokio::time::timeout(HEALTH_TIMEOUT, self.database.is_available()).await.unwrap_or(false);
        health_response(database && self.crawls.is_healthy())
    }
}

fn has_csrf_token(session: &LockedSession, headers: &HeaderMap) -> bool {
    let token = header(headers, CSRF_HEADER);
    session.as_ref().zip(token).is_some_and(|(session, token)| session.accepts_csrf_token(token))
}

fn permitted(permission: Permission, body: &Value) -> Reply {
    let denied = |status| {
        Err(Rejection::new(status, "Passkey registration rejected").recorded(SecurityEventAction::AuthorizationDenied))
    };
    match permission {
        Permission::Granted => Ok(ok(body)),
        Permission::Unauthenticated => denied(StatusCode::UNAUTHORIZED),
        Permission::Forbidden => denied(StatusCode::FORBIDDEN),
        Permission::MalformedKey => Err(MALFORMED_PASSKEY),
    }
}

async fn passkey_body<T: DeserializeOwned>(caller: &Caller, body: Body) -> Result<T, Rejection> {
    caller.require_json()?;
    let too_large = Rejection::new(StatusCode::PAYLOAD_TOO_LARGE, "Passkey request too large");
    let body = read_body(caller, body, MAX_PASSKEY_BODY).await.ok_or(too_large)?;
    serde_json::from_slice(&body).map_err(|_| MALFORMED_PASSKEY)
}

async fn optional_body<T: DeserializeOwned + Default>(caller: &Caller, body: Body) -> Result<T, Rejection> {
    let body = read_body(caller, body, MAX_PASSKEY_BODY).await.ok_or(MALFORMED_PASSKEY)?;
    if body.is_empty() {
        return Ok(T::default());
    }
    caller.require_json()?;
    serde_json::from_slice::<Option<T>>(&body).map(Option::unwrap_or_default).map_err(|_| MALFORMED_PASSKEY)
}

/// `None` when the body exceeds the limit or does not arrive in time.
async fn read_body(caller: &Caller, body: Body, limit: usize) -> Option<Bytes> {
    let declared = header(&caller.headers, "content-length").and_then(|length| length.parse::<usize>().ok());
    if declared.is_some_and(|length| length > limit) {
        return None;
    }
    tokio::time::timeout(BODY_TIMEOUT, to_bytes(body, limit)).await.ok()?.ok()
}

fn header<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers.get(name)?.to_str().ok()
}

fn cookie<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    let values = headers.get_all(names::COOKIE).iter().filter_map(|value| value.to_str().ok());
    let mut cookies = values.flat_map(|value| value.split(';')).filter_map(|pair| pair.trim().split_once('='));
    cookies.find(|(key, _)| *key == name).map(|(_, value)| value)
}

fn session_cookie(id: &str) -> String {
    format!("{SESSION_COOKIE}={id}; Path=/; Secure; HttpOnly; SameSite=Lax")
}

fn set_cookie(response: &mut Response, cookie: &str) {
    let value = HeaderValue::from_str(cookie).expect("cookies are built from ASCII tokens");
    response.headers_mut().append(names::SET_COOKIE, value);
}

fn ok(body: &Value) -> Response {
    json_response(StatusCode::OK, body)
}

fn json_response(status: StatusCode, body: &Value) -> Response {
    let mut response = Response::new(Body::from(body.to_string()));
    *response.status_mut() = status;
    response.headers_mut().insert(names::CONTENT_TYPE, HeaderValue::from_static("application/json"));
    response
}

fn problem(status: StatusCode, detail: &str) -> Response {
    let title = status.canonical_reason();
    let mut response = json_response(status, &json!({ "title": title, "status": status.as_u16(), "detail": detail }));
    response.headers_mut().insert(names::CONTENT_TYPE, HeaderValue::from_static("application/problem+json"));
    response
}

fn health_response(up: bool) -> Response {
    let (status, name) = if up { (StatusCode::OK, "UP") } else { (StatusCode::SERVICE_UNAVAILABLE, "DOWN") };
    json_response(status, &json!({ "status": name }))
}
