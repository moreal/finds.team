use super::*;

const OPERATION: &str = "enrollment.complete";

impl Identity {
    pub async fn request_enrollment_code(&self, email: &EmailAddress, metadata: &CommandMetadata) -> Result<()> {
        self.request_code(email, VerificationPurpose::Enrollment, metadata).await
    }

    /// Exchanges a valid code for permission to register a first Passkey; `None` when rejected.
    pub async fn verify_enrollment_code(
        &self,
        email: &EmailAddress,
        code: &VerificationCode,
    ) -> Result<Option<RestrictedSession>> {
        let mut tx = self.transactions.begin().await?;
        let session = self.verify_enrollment(&mut *tx, email, code).await?;
        tx.commit().await?;
        Ok(session)
    }

    async fn verify_enrollment(
        &self,
        tx: &mut dyn Transaction,
        email: &EmailAddress,
        code: &VerificationCode,
    ) -> Result<Option<RestrictedSession>> {
        let existing = tx.lock_user(email).await?;
        let now = self.clock.now();
        if existing.as_ref().is_some_and(|user| user.status() != UserStatus::PendingPasskey) {
            return Ok(None);
        }
        let Some(state) = tx.otp_state(email, VerificationPurpose::Enrollment).await? else { return Ok(None) };
        let Some(challenge) = usable_challenge(&state, now) else { return Ok(None) };
        let purpose = IdentityHashPurpose::EnrollmentOtp;
        if !self.hashes.matches(&challenge.hash, purpose, email.normalized(), code.as_str()) {
            tx.save_otp_state(&failed_attempt(state, now)).await?;
            return Ok(None);
        }
        tx.save_otp_state(&consumed(state, challenge, now)).await?;
        let user_id = match existing {
            Some(user) => user.id(),
            None => {
                let user = User::pending(UserId(self.random.uuid()), email.clone());
                tx.save_user(&user).await?;
                user.id()
            }
        };
        let scope = RestrictedSessionScope::Enrollment;
        tx.invalidate_restricted_sessions(user_id, scope, now).await?;
        self.begin_restricted_session(tx, user_id, scope, now).await.map(Some)
    }

    pub async fn complete_enrollment(
        &self,
        tx: &mut dyn Transaction,
        command: &CompletePasskeyCommand,
    ) -> Result<CompletePasskeyResult> {
        let scope = RestrictedSessionScope::Enrollment;
        let Some(ceremony) = self.restricted_ceremony(tx, command, scope).await? else {
            return Ok(CompletePasskeyResult::Rejected);
        };
        let RestrictedCeremony { user, session, label, now } = ceremony;
        let material = &command.registration.material;
        let semantics = Semantics::fields([
            ("user", user.id().0.into()),
            ("label", label.as_str().into()),
            ("credential", material_semantics(material)),
        ]);
        let command_scope = user.id().0.to_string();
        let retention = CommandRetention::Audit;
        let key = match reserve(tx, command_scope, OPERATION, &command.metadata, &semantics, now, retention).await? {
            Reservation::New(key) => key,
            Reservation::Conflict => return Ok(CompletePasskeyResult::IdempotencyConflict),
            Reservation::Replay(stored) => return replay(&stored, user.id()),
        };

        let roles = self.initial_roles.roles_for(user.email());
        let activated = if session.is_usable(now) && user.status() == UserStatus::PendingPasskey {
            User::restore(user.id(), user.email().clone(), user.status(), roles, [])?
                .register_credential(material.id().clone())
                .ok()
        } else {
            None
        };
        let credential = PasskeyCredential {
            user_id: user.id(),
            material: material.clone(),
            created_at: now,
            label,
            last_used_at: None,
        };
        let inserted = activated.is_some() && tx.insert_credential(&credential).await?;
        let Some(activated) = activated.filter(|_| inserted) else {
            tx.complete_command(&key, &StoredCommandResult::new(OPERATION, "REJECTED")).await?;
            return Ok(CompletePasskeyResult::Rejected);
        };
        tx.save_user(&activated).await?;
        tx.invalidate_restricted_sessions(user.id(), scope, now).await?;
        let recovery_code = self.issue_recovery_code(tx, user.id(), now).await?;
        let actor = UserActor { user_id: user.id(), roles: activated.roles().clone(), authenticated_at: now };
        tx.append_audit(&self.own_change(actor, AuditAction::PasskeyRegistered, &command.metadata, now)).await?;
        let stored = StoredCommandResult::new(OPERATION, "COMPLETED")
            .with_resource("user", CommandResourceId::Uuid(user.id().0));
        tx.complete_command(&key, &stored).await?;
        Ok(CompletePasskeyResult::Completed { user_id: user.id(), recovery_code })
    }
}

fn replay(stored: &StoredCommandResult, user_id: UserId) -> Result<CompletePasskeyResult> {
    if stored.outcome == "COMPLETED" {
        let (_, resource) = stored.resource_of(OPERATION, "user")?;
        if resource != CommandResourceId::Uuid(user_id.0) {
            return Err(Error::Invariant("Invalid enrollment completion result"));
        }
        return Ok(CompletePasskeyResult::AlreadyCompleted(user_id));
    }
    match stored.outcome_of(OPERATION)? {
        "REJECTED" => Ok(CompletePasskeyResult::Rejected),
        _ => Err(Error::UnsupportedCommandResult),
    }
}
