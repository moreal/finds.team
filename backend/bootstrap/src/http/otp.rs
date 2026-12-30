//! Email codes for enrollment and recovery. Every outcome takes at least the same time, and none
//! reveals whether an account exists.

use std::time::Duration;

use axum::body::Body;
use axum::http::StatusCode;
use axum::response::Response;
use finds_application::audit::SecurityEventAction;
use finds_application::ports::{
    AuthRateBucket, AuthRateDecision, IdentityHashPurpose, RestrictedSessionId, RestrictedSessionScope,
    VerificationCode,
};
use finds_domain::identity::EmailAddress;
use serde_json::{Map, Value, json};
use tokio::time::Instant;

use super::client::{client_address, device};
use super::{Caller, LockedSession, Rejection, Reply, Web, json_response, read_body, session_cookie, set_cookie};

const MAX_BODY: usize = 4096;
const REJECTED: &str = "Authentication request rejected";
const RESPONSE_FLOOR: Duration = Duration::from_millis(200);
const JITTER_MILLIS: u32 = 21;

const MALFORMED: Rejection = Rejection::new(StatusCode::BAD_REQUEST, REJECTED);

#[derive(Clone, Copy)]
pub enum Flow {
    Enrollment,
    Recovery,
}

#[derive(Clone, Copy)]
pub enum Step {
    Request,
    Verify,
}

impl Web {
    pub(super) async fn otp(
        &self,
        caller: &Caller,
        body: Body,
        session: LockedSession,
        flow: Flow,
        step: Step,
    ) -> Reply {
        caller.require_json()?;
        let jitter = Duration::from_millis(self.identity().random.below(JITTER_MILLIS).into());
        let deadline = Instant::now() + RESPONSE_FLOOR + jitter;
        let mut device_cookie = None;
        let body = read_body(caller, body, MAX_BODY).await;
        let reply = match body.and_then(|body| serde_json::from_slice(&body).ok()) {
            Some(body) => match step {
                Step::Request => self.request_code(caller, &body, flow, &mut device_cookie).await,
                Step::Verify => self.verify_code(caller, &body, session, flow, &mut device_cookie).await,
            },
            None => Err(MALFORMED),
        };
        let mut response = self.conclude(caller, reply).await;
        if let Some(cookie) = device_cookie {
            set_cookie(&mut response, &cookie);
        }
        tokio::time::sleep_until(deadline).await;
        Ok(response)
    }

    async fn request_code(
        &self,
        caller: &Caller,
        body: &Map<String, Value>,
        flow: Flow,
        device_cookie: &mut Option<String>,
    ) -> Reply {
        let email = email(body)?;
        let metadata = caller.command_metadata().ok_or(MALFORMED)?;
        self.limit(caller, &email, Step::Request, device_cookie).await?;
        match flow {
            Flow::Enrollment => self.identity().request_enrollment_code(&email, &metadata).await?,
            Flow::Recovery => self.identity().request_recovery_code(&email, &metadata).await?,
        }
        Ok(json_response(StatusCode::ACCEPTED, &json!({ "accepted": true })))
    }

    async fn verify_code(
        &self,
        caller: &Caller,
        body: &Map<String, Value>,
        session: LockedSession,
        flow: Flow,
        device_cookie: &mut Option<String>,
    ) -> Reply {
        let email = email(body)?;
        let code = text(body, "otp")?.and_then(|code| VerificationCode::new(code).ok());
        let restricted = match flow {
            Flow::Enrollment => {
                let code = code.ok_or(MALFORMED)?;
                self.limit(caller, &email, Step::Verify, device_cookie).await?;
                self.identity().verify_enrollment_code(&email, &code).await?
            }
            Flow::Recovery => {
                let recovery_code = text(body, "recoveryCode")?;
                self.limit(caller, &email, Step::Verify, device_cookie).await?;
                self.identity().verify_recovery_proofs(&email, code.as_ref(), recovery_code).await?
            }
        };
        let rejection = Rejection::new(StatusCode::UNAUTHORIZED, REJECTED).recorded(SecurityEventAction::OtpFailed);
        let restricted = restricted.ok_or(rejection)?;
        Ok(self.start_restricted_session(session, restricted.id, restricted.scope).await)
    }

    /// Replaces the browser session, so proving an address never inherits an existing login.
    async fn start_restricted_session(
        &self,
        previous: LockedSession,
        id: RestrictedSessionId,
        scope: RestrictedSessionScope,
    ) -> Response {
        if let Some(mut previous) = previous {
            self.sessions.remove(&mut previous);
        }
        let (cookie, session) = self.sessions.create();
        session.lock().await.restricted = Some(id);
        let mut response = json_response(StatusCode::OK, &json!({ "scope": scope.name() }));
        set_cookie(&mut response, &session_cookie(&cookie));
        response
    }

    async fn limit(
        &self,
        caller: &Caller,
        email: &EmailAddress,
        step: Step,
        device_cookie: &mut Option<String>,
    ) -> Result<(), Rejection> {
        let identity = self.identity();
        let now = identity.clock.now();
        let address = client_address(caller.peer, &caller.headers, &self.trusted_proxies).to_string();
        let (device, cookie) = device(&caller.headers, &*identity.hashes, &*identity.random, now);
        *device_cookie = cookie;
        let (operation, [per_email, per_address, per_device]) = match step {
            Step::Request => ("request", [3, 30, 10]),
            Step::Verify => ("verify", [10, 60, 20]),
        };
        let bucket = |dimension, value: &str, limit| {
            let binding = format!("http.rate.{operation}.{dimension}");
            AuthRateBucket { key: identity.hashes.hash(IdentityHashPurpose::CommandScope, &binding, value), limit }
        };
        let buckets = [
            bucket("email", email.normalized(), per_email),
            bucket("ip", &address, per_address),
            bucket("device", &device, per_device),
        ];
        match self.rate_limit.consume(&buckets, now).await? {
            AuthRateDecision::Allowed => Ok(()),
            AuthRateDecision::Limited { retry_after } => {
                let rejection = Rejection::new(StatusCode::TOO_MANY_REQUESTS, REJECTED);
                Err(Rejection { retry_after: Some(retry_after), ..rejection }
                    .recorded(SecurityEventAction::AuthThrottled))
            }
        }
    }
}

fn email(body: &Map<String, Value>) -> Result<EmailAddress, Rejection> {
    text(body, "email")?.and_then(|email| EmailAddress::new(email).ok()).ok_or(MALFORMED)
}

/// `None` when absent or null; any other type is malformed.
fn text<'a>(body: &'a Map<String, Value>, name: &str) -> Result<Option<&'a str>, Rejection> {
    match body.get(name) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(text)) => Ok(Some(text)),
        Some(_) => Err(MALFORMED),
    }
}
