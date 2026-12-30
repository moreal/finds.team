use finds_domain::identity::{CredentialId, IdentityRejection};

use super::*;

finds_domain::named_enum! {
    /// Names are persisted command outcomes.
    pub enum SecurityChange {
        Changed => "CHANGED",
        Unchanged => "UNCHANGED",
        SignedOut => "SIGNED_OUT",
        Forbidden => "FORBIDDEN",
        NotFound => "NOT_FOUND",
        LastCredential => "LAST_CREDENTIAL",
        RequiredUserRole => "REQUIRED_USER_ROLE",
        InvalidLabel => "INVALID_LABEL",
        CredentialAlreadyExists => "CREDENTIAL_ALREADY_EXISTS",
        IdempotencyConflict => "IDEMPOTENCY_CONFLICT",
    }
}

use SecurityChange::*;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RotateRecoveryCodeResult {
    /// The only time the recovery code is available in plaintext.
    Rotated(RecoveryCode),
    AlreadyRotated,
    Forbidden,
    IdempotencyConflict,
}

struct Operation {
    name: &'static str,
    outcomes: &'static [SecurityChange],
}

const LOGOUT: Operation = Operation { name: "session.logout", outcomes: &[SignedOut] };
const REVOKE_SESSION: Operation =
    Operation { name: "session.revoke", outcomes: &[Changed, Unchanged, SignedOut, NotFound] };
const REVOKE_OTHER_SESSIONS: Operation = Operation { name: "session.revoke_others", outcomes: &[Changed, Unchanged] };
const REMOVE_PASSKEY: Operation = Operation { name: "passkey.remove", outcomes: &[Changed, NotFound, LastCredential] };
const RENAME_PASSKEY: Operation = Operation { name: "passkey.rename", outcomes: &[Changed, Unchanged, NotFound] };
const REGISTER_PASSKEY: Operation =
    Operation { name: "passkey.register", outcomes: &[Changed, Forbidden, CredentialAlreadyExists] };
const ROLE_OUTCOMES: &[SecurityChange] = &[Changed, Unchanged, Forbidden, NotFound, RequiredUserRole];
const GRANT_ROLE: Operation = Operation { name: "role.grant", outcomes: ROLE_OUTCOMES };
const REVOKE_ROLE: Operation = Operation { name: "role.revoke", outcomes: ROLE_OUTCOMES };

/// An authorized principal acting on its own locked account.
struct Authorized {
    user: User,
    now: Instant,
}

enum Step {
    Answered(SecurityChange),
    Run(CommandRequestKey),
}

/// Callers authorize first, so a retry after a role or session change is denied, not replayed.
async fn begin(
    tx: &mut dyn Transaction,
    actor: UserId,
    operation: &Operation,
    metadata: &CommandMetadata,
    semantics: Semantics,
    now: Instant,
) -> Result<Step> {
    let scope = actor.0.to_string();
    let retention = CommandRetention::Audit;
    Ok(match reserve(tx, scope, operation.name, metadata, &semantics, now, retention).await? {
        Reservation::New(key) => Step::Run(key),
        Reservation::Conflict => Step::Answered(IdempotencyConflict),
        Reservation::Replay(stored) => {
            let outcome = SecurityChange::from_name(stored.outcome_of(operation.name)?)
                .filter(|outcome| operation.outcomes.contains(outcome))
                .ok_or(Error::UnsupportedCommandResult)?;
            Step::Answered(outcome)
        }
    })
}

async fn finish(tx: &mut dyn Transaction, key: &CommandRequestKey, result: SecurityChange) -> Result<SecurityChange> {
    tx.complete_command(key, &StoredCommandResult::new(key.operation(), result.name())).await?;
    Ok(result)
}

impl Identity {
    async fn authorize_recent(
        &self,
        tx: &mut dyn Transaction,
        principal: &SessionPrincipal,
    ) -> Result<Option<Authorized>> {
        let authorized = self.authorize(tx, principal).await?;
        Ok(authorized.filter(|authorized| principal.actor.has_recent_authentication(authorized.now)))
    }

    async fn authorize(&self, tx: &mut dyn Transaction, principal: &SessionPrincipal) -> Result<Option<Authorized>> {
        let user = lock_account(tx, principal.actor.user_id).await?;
        let now = self.clock.now();
        let authorized = is_authorized(tx, principal, user.as_ref(), now).await?;
        Ok(user.filter(|_| authorized).map(|user| Authorized { user, now }))
    }

    pub async fn remove_passkey(
        &self,
        principal: &SessionPrincipal,
        credential_id: &CredentialId,
        metadata: &CommandMetadata,
    ) -> Result<SecurityChange> {
        let mut owned = self.transactions.begin().await?;
        let tx = &mut *owned;
        let Some(Authorized { user, now }) = self.authorize_recent(tx, principal).await? else {
            return Ok(Forbidden);
        };
        let semantics = Semantics::fields([("credential", credential_id.as_str().into())]);
        let result = match begin(tx, user.id(), &REMOVE_PASSKEY, metadata, semantics, now).await? {
            Step::Answered(result) => result,
            Step::Run(key) => {
                let result = match user.remove_credential(credential_id) {
                    Ok(changed) => {
                        tx.remove_credential(credential_id).await?;
                        tx.save_user(&changed).await?;
                        tx.append_audit(&self.own_change(
                            principal.actor.clone(),
                            AuditAction::PasskeyRemoved,
                            metadata,
                            now,
                        ))
                        .await?;
                        Changed
                    }
                    Err(IdentityRejection::LastCredential) => LastCredential,
                    Err(_) => NotFound,
                };
                finish(tx, &key, result).await?
            }
        };
        owned.commit().await?;
        Ok(result)
    }

    pub async fn rename_passkey(
        &self,
        principal: &SessionPrincipal,
        credential_id: &CredentialId,
        label: &str,
        metadata: &CommandMetadata,
    ) -> Result<SecurityChange> {
        let mut owned = self.transactions.begin().await?;
        let tx = &mut *owned;
        let Some(Authorized { user, now }) = self.authorize_recent(tx, principal).await? else {
            return Ok(Forbidden);
        };
        let Some(label) = passkey_label(label) else { return Ok(InvalidLabel) };
        let semantics =
            Semantics::fields([("credential", credential_id.as_str().into()), ("label", label.as_str().into())]);
        let result = match begin(tx, user.id(), &RENAME_PASSKEY, metadata, semantics, now).await? {
            Step::Answered(result) => result,
            Step::Run(key) => {
                let result = match tx.credential(credential_id).await? {
                    Some(credential) if credential.user_id == user.id() => {
                        if credential.label == label {
                            Unchanged
                        } else {
                            tx.rename_credential(credential_id, &label).await?;
                            tx.append_audit(&self.own_change(
                                principal.actor.clone(),
                                AuditAction::PasskeyRenamed,
                                metadata,
                                now,
                            ))
                            .await?;
                            Changed
                        }
                    }
                    _ => NotFound,
                };
                finish(tx, &key, result).await?
            }
        };
        owned.commit().await?;
        Ok(result)
    }

    /// Supersedes any earlier unfinished additional registration; `None` when forbidden.
    pub async fn begin_additional_passkey(
        &self,
        tx: &mut dyn Transaction,
        principal: &SessionPrincipal,
    ) -> Result<Option<RestrictedSession>> {
        let Some(Authorized { user, now }) = self.authorize_recent(tx, principal).await? else { return Ok(None) };
        let scope = RestrictedSessionScope::AdditionalPasskey;
        tx.invalidate_restricted_sessions(user.id(), scope, now).await?;
        self.begin_restricted_session(tx, user.id(), scope, now).await.map(Some)
    }

    /// Ends the pending registration. With `None`, only confirms that the caller may still do so,
    /// which is enough to answer a retried cancellation.
    pub async fn cancel_additional_passkey(
        &self,
        tx: &mut dyn Transaction,
        principal: &SessionPrincipal,
        pending: Option<RestrictedSessionId>,
    ) -> Result<bool> {
        let Some(Authorized { user, now }) = self.authorize_recent(tx, principal).await? else { return Ok(false) };
        let Some(id) = pending else { return Ok(true) };
        let additional = RestrictedSessionScope::AdditionalPasskey;
        let session = tx
            .restricted_session(id)
            .await?
            .filter(|session| session.user_id == user.id() && session.scope == additional && session.is_usable(now));
        if session.is_some() {
            tx.invalidate_restricted_sessions(user.id(), additional, now).await?;
        }
        Ok(session.is_some())
    }

    pub async fn register_additional_passkey(
        &self,
        tx: &mut dyn Transaction,
        principal: &SessionPrincipal,
        command: &CompletePasskeyCommand,
    ) -> Result<SecurityChange> {
        let Some(Authorized { user, now }) = self.authorize_recent(tx, principal).await? else {
            return Ok(Forbidden);
        };
        let Some(label) = passkey_label(&command.label) else { return Ok(InvalidLabel) };
        let CompletePasskeyCommand { registration, metadata, .. } = command;
        let scope = RestrictedSessionScope::AdditionalPasskey;
        let session = tx
            .restricted_session(registration.session_id)
            .await?
            .filter(|session| session.user_id == user.id() && session.scope == scope);
        let Some(session) = session.filter(|_| registration.user_id == user.id()) else { return Ok(Forbidden) };
        let material = &registration.material;
        let semantics =
            Semantics::fields([("label", label.as_str().into()), ("credential", material_semantics(material))]);
        let key = match begin(tx, user.id(), &REGISTER_PASSKEY, metadata, semantics, now).await? {
            Step::Answered(result) => return Ok(result),
            Step::Run(key) => key,
        };
        if !session.is_usable(now) {
            return finish(tx, &key, Forbidden).await;
        }
        let Ok(changed) = user.register_credential(material.id().clone()) else {
            return finish(tx, &key, CredentialAlreadyExists).await;
        };
        let credential = PasskeyCredential {
            user_id: user.id(),
            material: material.clone(),
            created_at: now,
            label,
            last_used_at: None,
        };
        if !tx.insert_credential(&credential).await? {
            return finish(tx, &key, CredentialAlreadyExists).await;
        }
        tx.save_user(&changed).await?;
        tx.invalidate_restricted_sessions(user.id(), scope, now).await?;
        tx.append_audit(&self.own_change(principal.actor.clone(), AuditAction::PasskeyRegistered, metadata, now))
            .await?;
        finish(tx, &key, Changed).await
    }

    pub async fn rotate_recovery_code(
        &self,
        principal: &SessionPrincipal,
        metadata: &CommandMetadata,
    ) -> Result<RotateRecoveryCodeResult> {
        const OPERATION: &str = "recovery_code.rotate";
        let mut owned = self.transactions.begin().await?;
        let tx = &mut *owned;
        let Some(Authorized { user, now }) = self.authorize_recent(tx, principal).await? else {
            return Ok(RotateRecoveryCodeResult::Forbidden);
        };
        let semantics = Semantics::fields([("user", user.id().0.into())]);
        let scope = user.id().0.to_string();
        let retention = CommandRetention::Audit;
        let result = match reserve(tx, scope, OPERATION, metadata, &semantics, now, retention).await? {
            Reservation::Conflict => RotateRecoveryCodeResult::IdempotencyConflict,
            Reservation::Replay(stored) => match stored.outcome_of(OPERATION)? {
                "ROTATED" => RotateRecoveryCodeResult::AlreadyRotated,
                _ => return Err(Error::UnsupportedCommandResult),
            },
            Reservation::New(key) => {
                let code = self.issue_recovery_code(tx, user.id(), now).await?;
                tx.invalidate_restricted_sessions(user.id(), RestrictedSessionScope::Recovery, now).await?;
                tx.append_audit(&self.own_change(
                    principal.actor.clone(),
                    AuditAction::RecoveryCodeRotated,
                    metadata,
                    now,
                ))
                .await?;
                tx.complete_command(&key, &StoredCommandResult::new(OPERATION, "ROTATED")).await?;
                RotateRecoveryCodeResult::Rotated(code)
            }
        };
        owned.commit().await?;
        Ok(result)
    }

    /// Unlike every other command, accepts its own already revoked session so that a retry after a
    /// lost response gets the same answer.
    pub async fn logout(&self, principal: &SessionPrincipal, metadata: &CommandMetadata) -> Result<SecurityChange> {
        let mut owned = self.transactions.begin().await?;
        let tx = &mut *owned;
        let user = lock_account(tx, principal.actor.user_id).await?;
        let session = tx.session(principal.session_id).await?;
        let now = self.clock.now();
        let active = user.filter(|user| user.status() == UserStatus::Active);
        let session = session.filter(|session| {
            session.user_id == principal.actor.user_id
                && session.authenticated_at == principal.actor.authenticated_at
                && session.authenticated_at <= now
                && (session.revoked_at.is_some() || session.is_usable(now))
        });
        let (Some(user), Some(session)) = (active, session) else { return Ok(Forbidden) };
        let semantics = Semantics::fields([("session", session.id.0.into())]);
        let result = match begin(tx, user.id(), &LOGOUT, metadata, semantics, now).await? {
            Step::Answered(result) => result,
            Step::Run(key) => {
                if session.revoked_at.is_none() {
                    tx.revoke_session(session.id, now).await?;
                    tx.append_audit(&self.own_change(
                        principal.actor.clone(),
                        AuditAction::SessionRevoked,
                        metadata,
                        now,
                    ))
                    .await?;
                }
                finish(tx, &key, SignedOut).await?
            }
        };
        owned.commit().await?;
        Ok(result)
    }

    /// Revoking the principal's own session needs no recent authentication.
    pub async fn revoke_session(
        &self,
        principal: &SessionPrincipal,
        session_id: UserSessionId,
        metadata: &CommandMetadata,
    ) -> Result<SecurityChange> {
        let mut owned = self.transactions.begin().await?;
        let tx = &mut *owned;
        let current = session_id == principal.session_id;
        let authorized =
            if current { self.authorize(tx, principal).await? } else { self.authorize_recent(tx, principal).await? };
        let Some(Authorized { user, now }) = authorized else { return Ok(Forbidden) };
        let semantics =
            Semantics::fields([("session", session_id.0.into()), ("requestingSession", principal.session_id.0.into())]);
        let result = match begin(tx, user.id(), &REVOKE_SESSION, metadata, semantics, now).await? {
            Step::Answered(result) => result,
            Step::Run(key) => {
                let result = match tx.session(session_id).await? {
                    Some(target) if target.user_id == user.id() => {
                        if target.revoked_at.is_some() {
                            Unchanged
                        } else {
                            tx.revoke_session(session_id, now).await?;
                            tx.append_audit(&self.own_change(
                                principal.actor.clone(),
                                AuditAction::SessionRevoked,
                                metadata,
                                now,
                            ))
                            .await?;
                            if current { SignedOut } else { Changed }
                        }
                    }
                    _ => NotFound,
                };
                finish(tx, &key, result).await?
            }
        };
        owned.commit().await?;
        Ok(result)
    }

    pub async fn revoke_other_sessions(
        &self,
        principal: &SessionPrincipal,
        metadata: &CommandMetadata,
    ) -> Result<SecurityChange> {
        let mut owned = self.transactions.begin().await?;
        let tx = &mut *owned;
        let Some(Authorized { user, now }) = self.authorize_recent(tx, principal).await? else {
            return Ok(Forbidden);
        };
        let semantics = Semantics::fields([("except", principal.session_id.0.into())]);
        let result = match begin(tx, user.id(), &REVOKE_OTHER_SESSIONS, metadata, semantics, now).await? {
            Step::Answered(result) => result,
            Step::Run(key) => {
                let sessions = tx.sessions(user.id()).await?;
                let others =
                    sessions.iter().any(|session| session.id != principal.session_id && session.revoked_at.is_none());
                let result = if others {
                    tx.revoke_sessions(user.id(), now, Some(principal.session_id)).await?;
                    tx.append_audit(&self.own_change(
                        principal.actor.clone(),
                        AuditAction::SessionRevoked,
                        metadata,
                        now,
                    ))
                    .await?;
                    Changed
                } else {
                    Unchanged
                };
                finish(tx, &key, result).await?
            }
        };
        owned.commit().await?;
        Ok(result)
    }

    pub async fn grant_role(
        &self,
        principal: &SessionPrincipal,
        target: UserId,
        role: UserRole,
        metadata: &CommandMetadata,
    ) -> Result<SecurityChange> {
        self.change_role(principal, target, role, metadata, &GRANT_ROLE, AuditAction::RoleGranted).await
    }

    pub async fn revoke_role(
        &self,
        principal: &SessionPrincipal,
        target: UserId,
        role: UserRole,
        metadata: &CommandMetadata,
    ) -> Result<SecurityChange> {
        self.change_role(principal, target, role, metadata, &REVOKE_ROLE, AuditAction::RoleRevoked).await
    }

    async fn change_role(
        &self,
        principal: &SessionPrincipal,
        target: UserId,
        role: UserRole,
        metadata: &CommandMetadata,
        operation: &Operation,
        action: AuditAction,
    ) -> Result<SecurityChange> {
        let mut owned = self.transactions.begin().await?;
        let tx = &mut *owned;
        let actor = tx.user(principal.actor.user_id).await?;
        let other = tx.user(target).await?;
        // A fixed lock order prevents deadlock between administrators changing each other's roles.
        let emails: std::collections::BTreeMap<_, _> = [actor, other]
            .iter()
            .flatten()
            .map(|user| (user.email().normalized().to_owned(), user.email().clone()))
            .collect();
        let mut users = Vec::new();
        for email in emails.values() {
            users.extend(tx.lock_user(email).await?);
        }
        let find = |id: UserId| users.iter().find(|user| user.id() == id);
        let now = self.clock.now();
        let actor = find(principal.actor.user_id);
        if !principal.actor.has_recent_authentication(now)
            || !actor.is_some_and(|actor| actor.roles().contains(&UserRole::Admin))
            || !is_authorized(tx, principal, actor, now).await?
        {
            return Ok(Forbidden);
        }
        let semantics = Semantics::fields([("target", target.0.into()), ("role", role.name().into())]);
        let result = match begin(tx, principal.actor.user_id, operation, metadata, semantics, now).await? {
            Step::Answered(result) => result,
            Step::Run(key) => {
                let change = find(target).map(|user| match action {
                    AuditAction::RoleGranted => user.grant_role(role),
                    _ => user.revoke_role(role),
                });
                let result = match change {
                    None => NotFound,
                    Some(Ok(None)) => Unchanged,
                    Some(Err(IdentityRejection::RequiredUserRole)) => RequiredUserRole,
                    Some(Err(_)) => Forbidden,
                    Some(Ok(Some(changed))) => {
                        tx.save_user(&changed).await?;
                        tx.append_audit(&AuditEvent {
                            target: AuditTarget::user(target),
                            details: AuditDetails::role(role),
                            ..self.own_change(principal.actor.clone(), action, metadata, now)
                        })
                        .await?;
                        Changed
                    }
                };
                finish(tx, &key, result).await?
            }
        };
        owned.commit().await?;
        Ok(result)
    }
}
