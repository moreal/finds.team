use finds_application::connection::ConnectionError;
use finds_application::operations::QueryForbidden;
use necrassrs::ResolverError;
use uuid::Uuid;

use crate::generated::types::{ApiErrorCode, SourceProvider};

finds_domain::named_enum! {
    pub enum ErrorCode {
        InvalidInput => "INVALID_INPUT",
        InvalidFilter => "INVALID_FILTER",
        UnknownSkill => "UNKNOWN_SKILL",
        InvalidCursor => "INVALID_CURSOR",
        InvalidPage => "INVALID_PAGE",
        InvalidUrl => "INVALID_URL",
        UnsupportedProvider => "UNSUPPORTED_PROVIDER",
        AmbiguousProvider => "AMBIGUOUS_PROVIDER",
        DiscoveryFailed => "DISCOVERY_FAILED",
        AlreadyRegistered => "ALREADY_REGISTERED",
        NotFound => "NOT_FOUND",
        NotDue => "NOT_DUE",
        Disabled => "DISABLED",
        Busy => "BUSY",
        CrawlFailed => "CRAWL_FAILED",
        Internal => "INTERNAL",
        Forbidden => "FORBIDDEN",
        AccountMismatch => "ACCOUNT_MISMATCH",
        IdempotencyConflict => "IDEMPOTENCY_CONFLICT",
        LastCredential => "LAST_CREDENTIAL",
    }
}

#[derive(Clone)]
pub struct ApiError {
    pub code: ApiErrorCode,
    pub message: String,
    pub providers: Vec<SourceProvider>,
}

impl ApiError {
    pub fn new(code: ErrorCode, message: impl Into<String>) -> Self {
        Self { code: code.into(), message: message.into(), providers: Vec::new() }
    }

    /// Uses the code's own words as the message.
    pub fn categorical(code: ErrorCode) -> Self {
        Self::new(code, code.name().to_lowercase().replace('_', " "))
    }
}

/// A refusal that is safe to show to the caller.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rejection {
    pub code: ErrorCode,
    pub message: &'static str,
}

impl Rejection {
    pub const FORBIDDEN: Self = Self::new(ErrorCode::Forbidden, "Access forbidden");
    pub const INVALID_ID: Self = Self::new(ErrorCode::InvalidInput, "Invalid global ID");
    pub const INVALID_IDEMPOTENCY_KEY: Self = Self::new(ErrorCode::InvalidInput, "Idempotency key must be a UUID");
    pub const NODE_UNAVAILABLE: Self = Self::new(ErrorCode::NotFound, "Node is not available");
    pub const UNKNOWN_SKILL: Self = Self::new(ErrorCode::UnknownSkill, "Unknown canonical skill");

    pub const fn new(code: ErrorCode, message: &'static str) -> Self {
        Self { code, message }
    }
}

impl From<ConnectionError> for Rejection {
    fn from(error: ConnectionError) -> Self {
        match error {
            ConnectionError::InvalidPage => Self::new(ErrorCode::InvalidPage, "First must be between 1 and 100"),
            ConnectionError::InvalidCursor => Self::new(ErrorCode::InvalidCursor, "Invalid connection cursor"),
        }
    }
}

impl From<QueryForbidden> for Rejection {
    fn from(_: QueryForbidden) -> Self {
        Self::FORBIDDEN
    }
}

#[derive(Clone, Debug)]
pub enum Failure {
    Rejected(Rejection),
    Internal(String),
}

pub type Result<T> = std::result::Result<T, Failure>;

impl<R: Into<Rejection>> From<R> for Failure {
    fn from(rejection: R) -> Self {
        Self::Rejected(rejection.into())
    }
}

pub fn internal(error: impl std::fmt::Display) -> Failure {
    Failure::Internal(error.to_string())
}

impl From<Rejection> for ResolverError {
    fn from(Rejection { code, message }: Rejection) -> Self {
        Self::new(message).with_extension("code", code.name())
    }
}

impl From<Failure> for ResolverError {
    fn from(failure: Failure) -> Self {
        match failure {
            Failure::Rejected(rejection) => rejection.into(),
            Failure::Internal(reason) => {
                let correlation_id = Uuid::new_v4().to_string();
                tracing::error!(correlation_id, reason, "GraphQL field failed");
                Self::new("Request failed")
                    .with_extension("code", ErrorCode::Internal.name())
                    .with_extension("correlationId", correlation_id)
            }
        }
    }
}
