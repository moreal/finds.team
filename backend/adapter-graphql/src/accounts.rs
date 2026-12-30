use finds_application::actor::{SessionPrincipal, UserActor};
use finds_application::audit::SecurityEventAction;
use finds_application::command::CommandMetadata;
use finds_application::identity::{RotateRecoveryCodeResult, SecurityChange};
use finds_application::ports::{ManagedPasskey, SessionPageKey, SessionSummary, UserSessionId};
use finds_domain::identity::{CredentialId, UserId};
use necrassrs::{GraphQLInput, Id, Resolver};
use uuid::Uuid;

use crate::connection::{PasskeyConnection, SessionConnection, connection, page};
use crate::error::{ApiError, ErrorCode, Failure, Rejection, Result, internal};
use crate::fields::{Args, Resolved, optional};
use crate::generated::fields;
use crate::generated::types::{SecurityChangeOutcome, UserRole};
use crate::ids::{ManagedKind, NodeId, decode_management_id, encode_management_id};
use crate::scalars::DateTime;
use crate::sites::{command_metadata, record_denial};
use crate::{Mutation, Query, RequestScope};

pub struct User {
    pub id: Id,
    pub roles: Vec<UserRole>,
}

impl From<&UserActor> for User {
    fn from(actor: &UserActor) -> Self {
        let mut roles: Vec<_> = actor.roles.iter().copied().collect();
        roles.sort_by_key(|role| role.name());
        Self { id: NodeId::User(actor.user_id).into(), roles: roles.into_iter().map(Into::into).collect() }
    }
}

impl User {
    pub fn own(scope: &RequestScope, id: UserId) -> Result<Self> {
        let principal = scope.principal.as_ref().filter(|principal| principal.actor.user_id == id);
        Ok(principal.map(|principal| Self::from(&principal.actor)).ok_or(Rejection::FORBIDDEN)?)
    }
}

#[derive(Clone)]
pub struct Passkey {
    pub id: Id,
    pub label: String,
    pub createdAt: DateTime,
    pub lastUsedAt: Option<DateTime>,
}

impl From<ManagedPasskey> for Passkey {
    fn from(passkey: ManagedPasskey) -> Self {
        Self {
            id: encode_management_id(ManagedKind::Passkey, passkey.id).into(),
            label: passkey.label,
            createdAt: passkey.created_at.into(),
            lastUsedAt: passkey.last_used_at.map(Into::into),
        }
    }
}

#[derive(Clone)]
pub struct Session {
    pub id: Id,
    pub createdAt: DateTime,
    pub expiresAt: DateTime,
    pub current: bool,
}

impl From<SessionSummary> for Session {
    fn from(session: SessionSummary) -> Self {
        Self {
            id: encode_management_id(ManagedKind::Session, session.id.0).into(),
            createdAt: session.created_at.into(),
            expiresAt: session.expires_at.into(),
            current: session.current,
        }
    }
}

pub struct Viewer(SessionPrincipal);

impl Resolver<fields::Viewer::user, RequestScope> for Viewer {
    type Output = User;

    async fn resolve(&self, _: &RequestScope, _: Args<fields::Viewer::user>) -> Resolved<Self::Output> {
        Ok(User::from(&self.0.actor))
    }
}

impl Resolver<fields::Viewer::passkeys, RequestScope> for Viewer {
    type Output = PasskeyConnection;

    async fn resolve(&self, scope: &RequestScope, args: Args<fields::Viewer::passkeys>) -> Resolved<Self::Output> {
        connection(async {
            scope.loaders.passkeys.load_page((self.0.actor.user_id, page(args.first, args.after)?)).await
        })
        .await
    }
}

impl Resolver<fields::Viewer::sessions, RequestScope> for Viewer {
    type Output = SessionConnection;

    async fn resolve(&self, scope: &RequestScope, args: Args<fields::Viewer::sessions>) -> Resolved<Self::Output> {
        connection(async {
            let key = SessionPageKey {
                user_id: self.0.actor.user_id,
                current_session_id: self.0.session_id,
                now: scope.now,
                page: page(args.first, args.after)?,
            };
            scope.loaders.sessions.load_page(key).await
        })
        .await
    }
}

impl Resolver<fields::Query::viewer, RequestScope> for Query {
    type Output = Option<Viewer>;

    async fn resolve(&self, scope: &RequestScope, _: Args<fields::Query::viewer>) -> Resolved<Self::Output> {
        Ok(scope.principal.clone().map(Viewer))
    }
}

pub struct SecurityChangePayload {
    pub outcome: SecurityChangeOutcome,
    error: Option<ApiError>,
    pub clientMutationId: Option<String>,
}

pub struct RotateRecoveryCodePayload {
    pub outcome: SecurityChangeOutcome,
    pub recoveryCode: Option<String>,
    error: Option<ApiError>,
    pub clientMutationId: Option<String>,
}

resolve_by_cloning! {
    SecurityChangePayload { error: Option<ApiError> }
    RotateRecoveryCodePayload { error: Option<ApiError> }
}

/// The signed-in caller, provided it is still the account the client was showing.
fn authorize<'a>(
    scope: &'a RequestScope,
    expected_user_id: &Id,
    idempotency_key: &Id,
) -> Result<(&'a SessionPrincipal, CommandMetadata)> {
    let principal = scope.principal.as_ref().ok_or(Rejection::FORBIDDEN)?;
    if expected_user_id.as_str() != NodeId::User(principal.actor.user_id).encode() {
        return Err(Rejection::new(ErrorCode::AccountMismatch, "Account changed").into());
    }
    Ok((principal, command_metadata(idempotency_key)?))
}

fn managed(kind: ManagedKind, id: &Id) -> Result<Uuid> {
    Ok(decode_management_id(kind, id.as_str()).ok_or(Rejection::INVALID_ID)?)
}

async fn owned_credential(scope: &RequestScope, owner: UserId, passkey: Uuid) -> Result<CredentialId> {
    let credential = scope.services.accounts.credential_id(owner, passkey).await.map_err(internal)?;
    Ok(credential.ok_or(Rejection::NODE_UNAVAILABLE)?)
}

/// Splits the outcome of an account command from its rejection. The denial is recorded after the
/// command's transaction has ended, and failing to record it fails the request.
async fn settle<T>(scope: &RequestScope, result: Result<T>) -> Result<std::result::Result<T, ApiError>> {
    match result {
        Ok(outcome) => Ok(Ok(outcome)),
        Err(Failure::Rejected(Rejection { code, .. })) => {
            if matches!(code, ErrorCode::Forbidden | ErrorCode::AccountMismatch) {
                record_denial(scope, SecurityEventAction::AuthorizationDenied).await?;
            }
            Ok(Err(ApiError::categorical(code)))
        }
        Err(failure) => Err(failure),
    }
}

fn change_outcome(change: SecurityChange) -> Result<SecurityChangeOutcome> {
    let code = match change {
        SecurityChange::Changed => return Ok(SecurityChangeOutcome::CHANGED),
        SecurityChange::Unchanged => return Ok(SecurityChangeOutcome::UNCHANGED),
        SecurityChange::SignedOut => return Ok(SecurityChangeOutcome::SIGNED_OUT),
        SecurityChange::Forbidden => ErrorCode::Forbidden,
        SecurityChange::NotFound => ErrorCode::NotFound,
        SecurityChange::LastCredential => ErrorCode::LastCredential,
        SecurityChange::IdempotencyConflict => ErrorCode::IdempotencyConflict,
        SecurityChange::InvalidLabel | SecurityChange::RequiredUserRole | SecurityChange::CredentialAlreadyExists => {
            ErrorCode::InvalidInput
        }
    };
    Err(Rejection::new(code, "Account change rejected").into())
}

async fn change_payload(
    scope: &RequestScope,
    change: impl Future<Output = Result<finds_application::Result<SecurityChange>>>,
    client_mutation_id: GraphQLInput<String>,
) -> Resolved<SecurityChangePayload> {
    let result = change.await.and_then(|change| change_outcome(change.map_err(internal)?));
    let (outcome, error) = match settle(scope, result).await? {
        Ok(outcome) => (outcome, None),
        Err(error) => (SecurityChangeOutcome::REJECTED, Some(error)),
    };
    Ok(SecurityChangePayload { outcome, error, clientMutationId: optional(client_mutation_id) })
}

impl Resolver<fields::Mutation::renamePasskey, RequestScope> for Mutation {
    type Output = SecurityChangePayload;

    async fn resolve(
        &self,
        scope: &RequestScope,
        args: Args<fields::Mutation::renamePasskey>,
    ) -> Resolved<Self::Output> {
        let input = args.input;
        let change = async {
            let (principal, metadata) = authorize(scope, &input.expectedUserId, &input.idempotencyKey)?;
            let passkey = managed(ManagedKind::Passkey, &input.passkeyId)?;
            let credential = owned_credential(scope, principal.actor.user_id, passkey).await?;
            Ok(scope.services.identity.rename_passkey(principal, &credential, &input.label, &metadata).await)
        };
        change_payload(scope, change, input.clientMutationId).await
    }
}

impl Resolver<fields::Mutation::removePasskey, RequestScope> for Mutation {
    type Output = SecurityChangePayload;

    async fn resolve(
        &self,
        scope: &RequestScope,
        args: Args<fields::Mutation::removePasskey>,
    ) -> Resolved<Self::Output> {
        let input = args.input;
        let change = async {
            let (principal, metadata) = authorize(scope, &input.expectedUserId, &input.idempotencyKey)?;
            let passkey = managed(ManagedKind::Passkey, &input.passkeyId)?;
            let credential = owned_credential(scope, principal.actor.user_id, passkey).await?;
            Ok(scope.services.identity.remove_passkey(principal, &credential, &metadata).await)
        };
        change_payload(scope, change, input.clientMutationId).await
    }
}

impl Resolver<fields::Mutation::rotateRecoveryCode, RequestScope> for Mutation {
    type Output = RotateRecoveryCodePayload;

    async fn resolve(
        &self,
        scope: &RequestScope,
        args: Args<fields::Mutation::rotateRecoveryCode>,
    ) -> Resolved<Self::Output> {
        let input = args.input;
        let rotated = async {
            let (principal, metadata) = authorize(scope, &input.expectedUserId, &input.idempotencyKey)?;
            match scope.services.identity.rotate_recovery_code(principal, &metadata).await.map_err(internal)? {
                RotateRecoveryCodeResult::Rotated(code) => Ok((SecurityChangeOutcome::ROTATED, Some(code.format()))),
                RotateRecoveryCodeResult::AlreadyRotated => Ok((SecurityChangeOutcome::ALREADY_ROTATED, None)),
                RotateRecoveryCodeResult::Forbidden => Err(Rejection::FORBIDDEN.into()),
                RotateRecoveryCodeResult::IdempotencyConflict => {
                    Err(Rejection::new(ErrorCode::IdempotencyConflict, "Idempotency conflict").into())
                }
            }
        };
        let (outcome, code, error) = match settle(scope, rotated.await).await? {
            Ok((outcome, code)) => (outcome, code, None),
            Err(error) => (SecurityChangeOutcome::REJECTED, None, Some(error)),
        };
        Ok(RotateRecoveryCodePayload {
            outcome,
            recoveryCode: code.map(|code| code.to_string()),
            error,
            clientMutationId: optional(input.clientMutationId),
        })
    }
}

impl Resolver<fields::Mutation::revokeSession, RequestScope> for Mutation {
    type Output = SecurityChangePayload;

    async fn resolve(
        &self,
        scope: &RequestScope,
        args: Args<fields::Mutation::revokeSession>,
    ) -> Resolved<Self::Output> {
        let input = args.input;
        let change = async {
            let (principal, metadata) = authorize(scope, &input.expectedUserId, &input.idempotencyKey)?;
            let session = UserSessionId(managed(ManagedKind::Session, &input.sessionId)?);
            Ok(scope.services.identity.revoke_session(principal, session, &metadata).await)
        };
        change_payload(scope, change, input.clientMutationId).await
    }
}

impl Resolver<fields::Mutation::revokeOtherSessions, RequestScope> for Mutation {
    type Output = SecurityChangePayload;

    async fn resolve(
        &self,
        scope: &RequestScope,
        args: Args<fields::Mutation::revokeOtherSessions>,
    ) -> Resolved<Self::Output> {
        let input = args.input;
        let change = async {
            let (principal, metadata) = authorize(scope, &input.expectedUserId, &input.idempotencyKey)?;
            Ok(scope.services.identity.revoke_other_sessions(principal, &metadata).await)
        };
        change_payload(scope, change, input.clientMutationId).await
    }
}
