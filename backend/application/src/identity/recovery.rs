use super::*;

const OPERATION: &str = "recovery.complete";

impl Identity {
    pub async fn request_recovery_code(&self, email: &EmailAddress, metadata: &CommandMetadata) -> Result<()> {
        self.request_code(email, VerificationPurpose::Recovery, metadata).await
    }

    /// Requires both the emailed code and the saved recovery code. A missing or malformed proof
    /// counts as a failed attempt; `None` when rejected.
    pub async fn verify_recovery_proofs(
        &self,
        email: &EmailAddress,
        otp: Option<&VerificationCode>,
        recovery_code: Option<&str>,
    ) -> Result<Option<RestrictedSession>> {
        let mut tx = self.transactions.begin().await?;
        let session = self.verify_recovery(&mut *tx, email, otp, recovery_code).await?;
        tx.commit().await?;
        Ok(session)
    }

    async fn verify_recovery(
        &self,
        tx: &mut dyn Transaction,
        email: &EmailAddress,
        otp: Option<&VerificationCode>,
        recovery_code: Option<&str>,
    ) -> Result<Option<RestrictedSession>> {
        let Some(user) = tx.lock_user(email).await?.filter(|user| user.status() == UserStatus::Active) else {
            return Ok(None);
        };
        let now = self.clock.now();
        let Some(state) = tx.otp_state(email, VerificationPurpose::Recovery).await? else { return Ok(None) };
        let Some(challenge) = usable_challenge(&state, now) else { return Ok(None) };
        let Some(saved) = tx.recovery_code(user.id()).await? else { return Ok(None) };

        let parsed = recovery_code.and_then(RecoveryCode::parse);
        let user_binding = user.id().0.to_string();
        let otp_matches = self.hashes.matches(
            &challenge.hash,
            IdentityHashPurpose::RecoveryOtp,
            email.normalized(),
            otp.map_or("", VerificationCode::as_str),
        );
        let code_matches = self.hashes.matches(
            &saved.hash,
            IdentityHashPurpose::RecoveryCode,
            &user_binding,
            &parsed.as_ref().map(RecoveryCode::format).unwrap_or_default(),
        );
        if otp.is_none() || parsed.is_none() || !otp_matches || !code_matches {
            tx.save_otp_state(&failed_attempt(state, now)).await?;
            return Ok(None);
        }
        tx.save_otp_state(&consumed(state, challenge, now)).await?;
        self.begin_restricted_session(tx, user.id(), RestrictedSessionScope::Recovery, now).await.map(Some)
    }

    /// Replaces every credential, session and the recovery code with the newly verified Passkey.
    pub async fn complete_recovery(
        &self,
        tx: &mut dyn Transaction,
        command: &CompletePasskeyCommand,
    ) -> Result<CompletePasskeyResult> {
        let Some(ceremony) = self.restricted_ceremony(tx, command, RestrictedSessionScope::Recovery).await? else {
            return Ok(CompletePasskeyResult::Rejected);
        };
        let RestrictedCeremony { user, session, label, now } = ceremony;
        let material = &command.registration.material;
        let semantics = Semantics::fields([
            ("user", user.id().0.into()),
            ("session", session.id.0.into()),
            ("label", label.as_str().into()),
            ("credential", material_semantics(material)),
        ]);
        let command_scope = user.id().0.to_string();
        let retention = CommandRetention::Audit;
        let key = match reserve(tx, command_scope, OPERATION, &command.metadata, &semantics, now, retention).await? {
            Reservation::New(key) => key,
            Reservation::Conflict => return Ok(CompletePasskeyResult::IdempotencyConflict),
            Reservation::Replay(stored) => {
                return match stored.outcome_of(OPERATION)? {
                    "COMPLETED" => Ok(CompletePasskeyResult::AlreadyCompleted(user.id())),
                    "REJECTED" => Ok(CompletePasskeyResult::Rejected),
                    _ => Err(Error::UnsupportedCommandResult),
                };
            }
        };

        let recoverable = session.is_usable(now) && tx.recovery_code(user.id()).await?.is_some();
        let recovered = user.complete_recovery(material.id().clone()).ok().filter(|_| recoverable);
        let credential = PasskeyCredential {
            user_id: user.id(),
            material: material.clone(),
            created_at: now,
            label,
            last_used_at: None,
        };
        let inserted = recovered.is_some() && tx.insert_credential(&credential).await?;
        let Some(recovered) = recovered.filter(|_| inserted) else {
            tx.complete_command(&key, &StoredCommandResult::new(OPERATION, "REJECTED")).await?;
            return Ok(CompletePasskeyResult::Rejected);
        };
        for id in user.credentials() {
            tx.remove_credential(id).await?;
        }
        tx.save_user(&recovered).await?;
        tx.revoke_sessions(user.id(), now, None).await?;
        for scope in RestrictedSessionScope::ALL {
            tx.invalidate_restricted_sessions(user.id(), *scope, now).await?;
        }
        let recovery_code = self.issue_recovery_code(tx, user.id(), now).await?;
        let actor = UserActor { user_id: user.id(), roles: user.roles().clone(), authenticated_at: now };
        let action = AuditAction::AccountRecoveryCompleted;
        tx.append_audit(&self.own_change(actor, action, &command.metadata, now)).await?;
        tx.complete_command(&key, &StoredCommandResult::new(OPERATION, "COMPLETED")).await?;
        Ok(CompletePasskeyResult::Completed { user_id: user.id(), recovery_code })
    }
}
