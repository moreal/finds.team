use std::collections::BTreeSet;
use std::time::Duration;

use finds_application::ports::*;
use finds_domain::identity::{CredentialId, EmailAddress, User, UserId, UserRole, UserStatus};
use finds_domain::time::Instant;
use sha2::{Digest, Sha256};
use sqlx::Row;
use sqlx::postgres::PgRow;
use uuid::Uuid;

use crate::timestamp::{Timestamp, at, optional_at};
use crate::transaction::Work;
use crate::{Stored, batch_limit, ensure, stored};

/// Registration challenges live as long as their session's replay window; this keeps consumed and
/// expired sign-in challenges around for diagnosis for the same time.
const RETENTION: Duration = Duration::from_secs(86_400);

/// One statement reads the whole aggregate, so concurrent recovery cannot produce a mixed one.
macro_rules! select_user {
    ($condition:literal) => {
        concat!(
            "SELECT id, email, status,
               ARRAY(SELECT role FROM user_roles WHERE user_id = users.id) AS roles,
               ARRAY(SELECT credential_id FROM passkey_credentials WHERE user_id = users.id) AS credentials
             FROM users WHERE ",
            $condition
        )
    };
}

const UNREADABLE: &str = "Stored identity data is invalid";

impl Work {
    fn require_lock(&self, email: &EmailAddress) -> Stored<()> {
        ensure(self.locked.contains(email.normalized()), "Identity mutation requires the account lock")
    }

    async fn require_user_lock(&mut self, id: UserId) -> Stored<()> {
        let email: Option<String> = sqlx::query_scalar("SELECT normalized_email FROM users WHERE id = $1")
            .bind(id.0)
            .fetch_optional(&mut *self.sql)
            .await?;
        ensure(email.is_some_and(|email| self.locked.contains(&email)), "Identity mutation requires the account lock")
    }

    pub(crate) async fn lock_user(&mut self, email: &EmailAddress) -> Stored<Option<User>> {
        let digest = Sha256::digest(format!("finds.identity:{}", email.normalized()));
        let key = i64::from_be_bytes(digest[..8].try_into().expect("a digest has 32 bytes"));
        sqlx::query("SELECT pg_advisory_xact_lock($1)").bind(key).execute(&mut *self.sql).await?;
        self.locked.insert(email.normalized().to_owned());
        let row = sqlx::query(select_user!("normalized_email = $1"))
            .bind(email.normalized())
            .fetch_optional(&mut *self.sql)
            .await?;
        row.as_ref().map(user).transpose()
    }

    pub(crate) async fn user(&mut self, id: UserId) -> Stored<Option<User>> {
        let row = sqlx::query(select_user!("id = $1")).bind(id.0).fetch_optional(&mut *self.sql).await?;
        row.as_ref().map(user).transpose()
    }

    pub(crate) async fn user_handle(&mut self, id: UserId) -> Stored<Option<Vec<u8>>> {
        let query = sqlx::query_scalar("SELECT user_handle FROM users WHERE id = $1").bind(id.0);
        Ok(query.fetch_optional(&mut *self.sql).await?)
    }

    pub(crate) async fn save_user(&mut self, user: &User) -> Stored<()> {
        self.require_lock(user.email())?;
        let saved = sqlx::query(
            "INSERT INTO users (id, email, normalized_email, status) VALUES ($1, $2, $3, $4)
             ON CONFLICT (id) DO UPDATE SET status = excluded.status
             WHERE users.normalized_email = excluded.normalized_email",
        )
        .bind(user.id().0)
        .bind(user.email().value())
        .bind(user.email().normalized())
        .bind(user.status().name())
        .execute(&mut *self.sql)
        .await?
        .rows_affected();
        ensure(saved == 1, "User email is immutable")?;
        let credentials: Vec<String> =
            sqlx::query_scalar("SELECT credential_id FROM passkey_credentials WHERE user_id = $1")
                .bind(user.id().0)
                .fetch_all(&mut *self.sql)
                .await?;
        let credentials: BTreeSet<&str> = credentials.iter().map(String::as_str).collect();
        let expected: BTreeSet<&str> = user.credentials().iter().map(CredentialId::as_str).collect();
        ensure(credentials == expected, "Credential aggregate does not match stored material")?;
        sqlx::query("DELETE FROM user_roles WHERE user_id = $1").bind(user.id().0).execute(&mut *self.sql).await?;
        let roles: Vec<&str> = user.roles().iter().map(|role| role.name()).collect();
        sqlx::query("INSERT INTO user_roles (user_id, role) SELECT $1, unnest($2::text[])")
            .bind(user.id().0)
            .bind(roles)
            .execute(&mut *self.sql)
            .await?;
        Ok(())
    }

    pub(crate) async fn otp_state(
        &mut self,
        email: &EmailAddress,
        purpose: VerificationPurpose,
    ) -> Stored<Option<OtpAccountState>> {
        let row = sqlx::query("SELECT * FROM otp_challenges WHERE normalized_email = $1 AND purpose = $2")
            .bind(email.normalized())
            .bind(purpose.name())
            .fetch_optional(&mut *self.sql)
            .await?;
        let Some(row) = row else { return Ok(None) };
        let challenge = match row.try_get::<Option<Uuid>, _>("delivery_id")? {
            Some(delivery_id) => Some(OtpChallenge {
                delivery_id,
                hash: hash(&row, "pepper_version", "otp_hash")?,
                expires_at: at(&row, "expires_at")?,
                consumed_at: optional_at(&row, "consumed_at")?,
            }),
            None => None,
        };
        Ok(Some(OtpAccountState {
            email: email.clone(),
            purpose,
            consecutive_failures: row.try_get("consecutive_failures")?,
            challenge,
            locked_until: optional_at(&row, "locked_until")?,
            last_issued_at: optional_at(&row, "last_issued_at")?,
        }))
    }

    pub(crate) async fn save_otp_state(&mut self, state: &OtpAccountState) -> Stored<()> {
        self.require_lock(&state.email)?;
        let challenge = state.challenge;
        sqlx::query(
            "INSERT INTO otp_challenges
               (normalized_email, purpose, consecutive_failures, locked_until, last_issued_at, delivery_id, otp_hash,
                pepper_version, expires_at, consumed_at)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10)
             ON CONFLICT (normalized_email, purpose) DO UPDATE SET
               consecutive_failures = excluded.consecutive_failures, locked_until = excluded.locked_until,
               last_issued_at = excluded.last_issued_at, delivery_id = excluded.delivery_id,
               otp_hash = excluded.otp_hash, pepper_version = excluded.pepper_version,
               expires_at = excluded.expires_at, consumed_at = excluded.consumed_at,
               revision = otp_challenges.revision + 1",
        )
        .bind(state.email.normalized())
        .bind(state.purpose.name())
        .bind(state.consecutive_failures)
        .bind(state.locked_until.map(Timestamp))
        .bind(state.last_issued_at.map(Timestamp))
        .bind(challenge.map(|challenge| challenge.delivery_id))
        .bind(challenge.map(|challenge| challenge.hash.bytes.to_vec()))
        .bind(challenge.map(|challenge| challenge.hash.pepper_version))
        .bind(challenge.map(|challenge| Timestamp(challenge.expires_at)))
        .bind(challenge.and_then(|challenge| challenge.consumed_at).map(Timestamp))
        .execute(&mut *self.sql)
        .await?;
        Ok(())
    }

    pub(crate) async fn credential(&mut self, id: &CredentialId) -> Stored<Option<PasskeyCredential>> {
        let row = sqlx::query("SELECT * FROM passkey_credentials WHERE credential_id = $1")
            .bind(id.as_str())
            .fetch_optional(&mut *self.sql)
            .await?;
        row.as_ref().map(credential).transpose()
    }

    pub(crate) async fn credentials(&mut self, user_id: UserId) -> Stored<Vec<PasskeyCredential>> {
        let rows =
            sqlx::query("SELECT * FROM passkey_credentials WHERE user_id = $1 ORDER BY created_at, credential_id")
                .bind(user_id.0)
                .fetch_all(&mut *self.sql)
                .await?;
        rows.iter().map(credential).collect()
    }

    pub(crate) async fn insert_credential(&mut self, credential: &PasskeyCredential) -> Stored<bool> {
        self.require_user_lock(credential.user_id).await?;
        let material = &credential.material;
        let transports: Vec<&str> = material.transports().iter().map(String::as_str).collect();
        let inserted = sqlx::query(
            "INSERT INTO passkey_credentials
               (credential_id, user_id, public_key_cose, signature_count, transports, backup_eligible, backed_up,
                label, created_at, last_used_at)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10) ON CONFLICT (credential_id) DO NOTHING",
        )
        .bind(material.id().as_str())
        .bind(credential.user_id.0)
        .bind(material.public_key_cose())
        .bind(i64::from(material.signature_count()))
        .bind(transports)
        .bind(material.backup_eligible())
        .bind(material.backed_up())
        .bind(&credential.label)
        .bind(Timestamp(credential.created_at))
        .bind(credential.last_used_at.map(Timestamp))
        .execute(&mut *self.sql)
        .await?
        .rows_affected();
        Ok(inserted == 1)
    }

    pub(crate) async fn remove_credential(&mut self, id: &CredentialId) -> Stored<()> {
        if let Some(credential) = self.credential(id).await? {
            self.require_user_lock(credential.user_id).await?;
            sqlx::query("DELETE FROM passkey_credentials WHERE credential_id = $1")
                .bind(id.as_str())
                .execute(&mut *self.sql)
                .await?;
        }
        Ok(())
    }

    pub(crate) async fn rename_credential(&mut self, id: &CredentialId, label: &str) -> Stored<()> {
        let credential = stored(self.credential(id).await?, "Credential not found")?;
        self.require_user_lock(credential.user_id).await?;
        sqlx::query("UPDATE passkey_credentials SET label = $2 WHERE credential_id = $1")
            .bind(id.as_str())
            .bind(label)
            .execute(&mut *self.sql)
            .await?;
        Ok(())
    }

    pub(crate) async fn record_credential_use(&mut self, id: &CredentialId, usage: CredentialUse) -> Stored<bool> {
        let Some(credential) = self.credential(id).await? else { return Ok(false) };
        self.require_user_lock(credential.user_id).await?;
        let unused = usage.signature_count == 0 && usage.expected_signature_count == 0;
        if usage.signature_count <= usage.expected_signature_count && !unused {
            return Ok(false);
        }
        let updated = sqlx::query(
            "UPDATE passkey_credentials SET signature_count = $3, backed_up = $4, last_used_at = $5
             WHERE credential_id = $1 AND signature_count = $2 AND (backup_eligible OR NOT $4)
               AND coalesce(last_used_at, created_at) <= $5",
        )
        .bind(id.as_str())
        .bind(i64::from(usage.expected_signature_count))
        .bind(i64::from(usage.signature_count))
        .bind(usage.backed_up)
        .bind(Timestamp(usage.used_at))
        .execute(&mut *self.sql)
        .await?
        .rows_affected();
        Ok(updated == 1)
    }

    pub(crate) async fn credential_management_id(
        &mut self,
        user_id: UserId,
        id: &CredentialId,
    ) -> Stored<Option<Uuid>> {
        let query = sqlx::query_scalar(
            "SELECT management_id FROM passkey_credentials WHERE user_id = $1 AND credential_id = $2",
        );
        Ok(query.bind(user_id.0).bind(id.as_str()).fetch_optional(&mut *self.sql).await?)
    }

    pub(crate) async fn restricted_session(&mut self, id: RestrictedSessionId) -> Stored<Option<RestrictedSession>> {
        let row = sqlx::query("SELECT * FROM restricted_sessions WHERE id = $1")
            .bind(id.0)
            .fetch_optional(&mut *self.sql)
            .await?;
        let Some(row) = row else { return Ok(None) };
        Ok(Some(RestrictedSession {
            id,
            user_id: UserId(row.try_get("user_id")?),
            scope: stored(RestrictedSessionScope::from_name(row.try_get("scope")?), UNREADABLE)?,
            created_at: at(&row, "created_at")?,
            expires_at: at(&row, "expires_at")?,
            invalidated_at: optional_at(&row, "invalidated_at")?,
        }))
    }

    pub(crate) async fn save_restricted_session(&mut self, session: &RestrictedSession) -> Stored<()> {
        self.require_user_lock(session.user_id).await?;
        let inserted = sqlx::query(
            "INSERT INTO restricted_sessions (id, user_id, scope, created_at, expires_at, invalidated_at)
             VALUES ($1, $2, $3, $4, $5, $6) ON CONFLICT (id) DO NOTHING",
        )
        .bind(session.id.0)
        .bind(session.user_id.0)
        .bind(session.scope.name())
        .bind(Timestamp(session.created_at))
        .bind(Timestamp(session.expires_at))
        .bind(session.invalidated_at.map(Timestamp))
        .execute(&mut *self.sql)
        .await?
        .rows_affected();
        let unchanged = inserted == 1 || self.restricted_session(session.id).await?.as_ref() == Some(session);
        ensure(unchanged, "Restricted session binding is immutable")
    }

    pub(crate) async fn invalidate_restricted_sessions(
        &mut self,
        user_id: UserId,
        scope: RestrictedSessionScope,
        now: Instant,
    ) -> Stored<()> {
        self.require_user_lock(user_id).await?;
        sqlx::query(
            "UPDATE restricted_sessions SET invalidated_at = $3
             WHERE user_id = $1 AND scope = $2 AND invalidated_at IS NULL",
        )
        .bind(user_id.0)
        .bind(scope.name())
        .bind(Timestamp(now))
        .execute(&mut *self.sql)
        .await?;
        Ok(())
    }

    pub(crate) async fn purge_restricted_sessions(&mut self, now: Instant, limit: u32) -> Stored<u64> {
        let query = sqlx::query(
            "DELETE FROM restricted_sessions WHERE id IN (
               SELECT id FROM restricted_sessions WHERE expires_at <= $1
               ORDER BY expires_at, id LIMIT $2 FOR UPDATE SKIP LOCKED)",
        );
        let query = query.bind(Timestamp(now.saturating_sub(RETENTION))).bind(batch_limit(limit)?);
        Ok(query.execute(&mut *self.sql).await?.rows_affected())
    }

    pub(crate) async fn recovery_code(&mut self, user_id: UserId) -> Stored<Option<RecoveryCodeHash>> {
        let row = sqlx::query("SELECT * FROM recovery_codes WHERE user_id = $1")
            .bind(user_id.0)
            .fetch_optional(&mut *self.sql)
            .await?;
        let Some(row) = row else { return Ok(None) };
        let hash = hash(&row, "pepper_version", "code_hash")?;
        Ok(Some(RecoveryCodeHash { user_id, hash, created_at: at(&row, "created_at")? }))
    }

    pub(crate) async fn save_recovery_code(&mut self, code: &RecoveryCodeHash) -> Stored<()> {
        self.require_user_lock(code.user_id).await?;
        sqlx::query(
            "INSERT INTO recovery_codes (user_id, code_hash, pepper_version, created_at) VALUES ($1, $2, $3, $4)
             ON CONFLICT (user_id) DO UPDATE SET
               code_hash = excluded.code_hash, pepper_version = excluded.pepper_version,
               created_at = excluded.created_at, revision = recovery_codes.revision + 1",
        )
        .bind(code.user_id.0)
        .bind(code.hash.bytes.as_slice())
        .bind(code.hash.pepper_version)
        .bind(Timestamp(code.created_at))
        .execute(&mut *self.sql)
        .await?;
        Ok(())
    }

    pub(crate) async fn session(&mut self, id: UserSessionId) -> Stored<Option<UserSession>> {
        let row =
            sqlx::query("SELECT * FROM user_sessions WHERE id = $1").bind(id.0).fetch_optional(&mut *self.sql).await?;
        row.as_ref().map(session).transpose()
    }

    pub(crate) async fn sessions(&mut self, user_id: UserId) -> Stored<Vec<UserSession>> {
        let rows = sqlx::query("SELECT * FROM user_sessions WHERE user_id = $1 ORDER BY created_at, id")
            .bind(user_id.0)
            .fetch_all(&mut *self.sql)
            .await?;
        rows.iter().map(session).collect()
    }

    pub(crate) async fn save_session(&mut self, session: &UserSession) -> Stored<()> {
        self.require_user_lock(session.user_id).await?;
        let inserted = sqlx::query(
            "INSERT INTO user_sessions (id, user_id, created_at, expires_at, authenticated_at, revoked_at)
             VALUES ($1, $2, $3, $4, $5, $6) ON CONFLICT (id) DO NOTHING",
        )
        .bind(session.id.0)
        .bind(session.user_id.0)
        .bind(Timestamp(session.created_at))
        .bind(Timestamp(session.expires_at))
        .bind(Timestamp(session.authenticated_at))
        .bind(session.revoked_at.map(Timestamp))
        .execute(&mut *self.sql)
        .await?
        .rows_affected();
        let unchanged = inserted == 1 || self.session(session.id).await?.as_ref() == Some(session);
        ensure(unchanged, "Session binding is immutable")
    }

    pub(crate) async fn revoke_session(&mut self, id: UserSessionId, now: Instant) -> Stored<()> {
        if let Some(session) = self.session(id).await? {
            self.require_user_lock(session.user_id).await?;
            sqlx::query("UPDATE user_sessions SET revoked_at = $2 WHERE id = $1 AND revoked_at IS NULL")
                .bind(id.0)
                .bind(Timestamp(now))
                .execute(&mut *self.sql)
                .await?;
        }
        Ok(())
    }

    pub(crate) async fn revoke_sessions(
        &mut self,
        user_id: UserId,
        now: Instant,
        except: Option<UserSessionId>,
    ) -> Stored<()> {
        self.require_user_lock(user_id).await?;
        sqlx::query(
            "UPDATE user_sessions SET revoked_at = $2
             WHERE user_id = $1 AND revoked_at IS NULL AND id IS DISTINCT FROM $3",
        )
        .bind(user_id.0)
        .bind(Timestamp(now))
        .bind(except.map(|id| id.0))
        .execute(&mut *self.sql)
        .await?;
        Ok(())
    }

    pub(crate) async fn save_challenge(&mut self, challenge: &WebauthnChallenge) -> Stored<()> {
        if let Some((user_id, session_id)) = challenge.restricted_session {
            self.require_user_lock(user_id).await?;
            let session = self.restricted_session(session_id).await?;
            let usable =
                session.is_some_and(|session| session.user_id == user_id && session.is_usable(challenge.created_at));
            ensure(usable, "Invalid ceremony session")?;
        }
        sqlx::query(
            "INSERT INTO webauthn_challenges
               (id, purpose, rp_id, challenge_hash, pepper_version, session_binding_hash, session_pepper_version,
                user_id, restricted_session_id, created_at, expires_at)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11)",
        )
        .bind(challenge.id)
        .bind(challenge.purpose.name())
        .bind(&challenge.rp_id)
        .bind(challenge.hash.bytes.as_slice())
        .bind(challenge.hash.pepper_version)
        .bind(challenge.session_binding.bytes.as_slice())
        .bind(challenge.session_binding.pepper_version)
        .bind(challenge.restricted_session.map(|(user_id, _)| user_id.0))
        .bind(challenge.restricted_session.map(|(_, session_id)| session_id.0))
        .bind(Timestamp(challenge.created_at))
        .bind(Timestamp(challenge.expires_at))
        .execute(&mut *self.sql)
        .await?;
        Ok(())
    }

    pub(crate) async fn consume_challenge(&mut self, expected: &WebauthnChallenge, now: Instant) -> Stored<bool> {
        let owner: Option<Option<Uuid>> = sqlx::query_scalar("SELECT user_id FROM webauthn_challenges WHERE id = $1")
            .bind(expected.id)
            .fetch_optional(&mut *self.sql)
            .await?;
        let Some(owner) = owner else { return Ok(false) };
        if let Some(owner) = owner {
            self.require_user_lock(UserId(owner)).await?;
        }
        let consumed = sqlx::query(
            "UPDATE webauthn_challenges c SET consumed_at = $12
             WHERE id = $1 AND consumed_at IS NULL AND purpose = $2 AND rp_id = $3
               AND challenge_hash = $4 AND pepper_version = $5
               AND session_binding_hash = $6 AND session_pepper_version = $7
               AND user_id IS NOT DISTINCT FROM $8 AND restricted_session_id IS NOT DISTINCT FROM $9
               AND created_at = $10 AND expires_at = $11 AND created_at <= $12 AND expires_at > $12
               AND (restricted_session_id IS NULL OR EXISTS (
                 SELECT 1 FROM restricted_sessions s
                 WHERE s.id = c.restricted_session_id AND s.user_id = c.user_id AND s.invalidated_at IS NULL
                   AND s.created_at <= $12 AND s.expires_at > $12))",
        )
        .bind(expected.id)
        .bind(expected.purpose.name())
        .bind(&expected.rp_id)
        .bind(expected.hash.bytes.as_slice())
        .bind(expected.hash.pepper_version)
        .bind(expected.session_binding.bytes.as_slice())
        .bind(expected.session_binding.pepper_version)
        .bind(expected.restricted_session.map(|(user_id, _)| user_id.0))
        .bind(expected.restricted_session.map(|(_, session_id)| session_id.0))
        .bind(Timestamp(expected.created_at))
        .bind(Timestamp(expected.expires_at))
        .bind(Timestamp(now))
        .execute(&mut *self.sql)
        .await?
        .rows_affected();
        Ok(consumed == 1)
    }

    pub(crate) async fn purge_challenges(&mut self, now: Instant, limit: u32) -> Stored<u64> {
        let query = sqlx::query(
            "DELETE FROM webauthn_challenges WHERE id IN (
               SELECT id FROM webauthn_challenges WHERE restricted_session_id IS NULL AND expires_at <= $1
               ORDER BY expires_at, id LIMIT $2 FOR UPDATE SKIP LOCKED)",
        );
        let query = query.bind(Timestamp(now.saturating_sub(RETENTION))).bind(batch_limit(limit)?);
        Ok(query.execute(&mut *self.sql).await?.rows_affected())
    }
}

fn hash(row: &PgRow, version: &str, digest: &str) -> Stored<KeyedIdentityHash> {
    let bytes = row.try_get::<&[u8], _>(digest)?.try_into().ok();
    Ok(KeyedIdentityHash { pepper_version: row.try_get(version)?, bytes: stored(bytes, UNREADABLE)? })
}

fn user(row: &PgRow) -> Stored<User> {
    let roles: Vec<String> = row.try_get("roles")?;
    let roles = roles.iter().map(|role| UserRole::from_name(role)).collect::<Option<Vec<_>>>();
    let credentials: Vec<String> = row.try_get("credentials")?;
    let credentials = credentials.into_iter().map(CredentialId::new).collect::<Result<Vec<_>, _>>()?;
    Ok(User::restore(
        UserId(row.try_get("id")?),
        EmailAddress::new(row.try_get("email")?)?,
        stored(UserStatus::from_name(row.try_get("status")?), UNREADABLE)?,
        stored(roles, UNREADABLE)?,
        credentials,
    )?)
}

fn credential(row: &PgRow) -> Stored<PasskeyCredential> {
    let signature_count = u32::try_from(row.try_get::<i64, _>("signature_count")?).ok();
    Ok(PasskeyCredential {
        user_id: UserId(row.try_get("user_id")?),
        material: PasskeyMaterial::new(
            CredentialId::new(row.try_get::<String, _>("credential_id")?)?,
            row.try_get("public_key_cose")?,
            stored(signature_count, UNREADABLE)?,
            row.try_get::<Vec<String>, _>("transports")?.into_iter().collect(),
            row.try_get("backup_eligible")?,
            row.try_get("backed_up")?,
        )?,
        created_at: at(row, "created_at")?,
        label: row.try_get("label")?,
        last_used_at: optional_at(row, "last_used_at")?,
    })
}

fn session(row: &PgRow) -> Stored<UserSession> {
    Ok(UserSession {
        id: UserSessionId(row.try_get("id")?),
        user_id: UserId(row.try_get("user_id")?),
        created_at: at(row, "created_at")?,
        expires_at: at(row, "expires_at")?,
        authenticated_at: at(row, "authenticated_at")?,
        revoked_at: optional_at(row, "revoked_at")?,
    })
}
