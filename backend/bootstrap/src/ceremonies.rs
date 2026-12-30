//! WebAuthn ceremonies. Cryptographic verification always runs before a short locked transaction.

use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::Duration;

use adapter_graphql::{ManagedKind, NodeId, encode_management_id};
use aws_lc_rs::constant_time::verify_slices_are_equal;
use base64::Engine;
use base64::alphabet;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::engine::{DecodePaddingMode, GeneralPurpose, GeneralPurposeConfig};
use finds_application::Error;
use finds_application::actor::SessionPrincipal;
use finds_application::command::{CommandMetadata, CommandRequestHash, Semantics};
use finds_application::identity::{CompletePasskeyCommand, CompletePasskeyResult, Identity, SecurityChange};
use finds_application::ports::*;
use finds_domain::Invalid;
use finds_domain::identity::{CredentialId, User, UserId, UserStatus};
use serde::{Deserialize, Deserializer};
use serde_json::{Value, json};
use uuid::Uuid;

use crate::session::{Login, Session};
use crate::webauthn::{ALGORITHMS, RelyingParty, SignedAssertion, StoredKey};

const CEREMONY_LIFETIME: Duration = Duration::from_secs(300);
const LOGIN_LIFETIME: Duration = Duration::from_secs(12 * 3600);
const TRANSPORTS: [&str; 6] = ["ble", "hybrid", "internal", "nfc", "smart-card", "usb"];

#[derive(Debug)]
pub enum Refusal {
    Rejected,
    /// The ceremony was already completed.
    Replayed,
    /// The idempotency key belongs to a different command.
    Conflict,
    Unavailable(Error),
}

impl From<Error> for Refusal {
    fn from(error: Error) -> Self {
        Self::Unavailable(error)
    }
}

impl From<Invalid> for Refusal {
    fn from(error: Invalid) -> Self {
        Self::Unavailable(error.into())
    }
}

type Outcome<T> = Result<T, Refusal>;

fn accept<T>(value: Option<T>) -> Outcome<T> {
    value.ok_or(Refusal::Rejected)
}

fn check(condition: bool) -> Outcome<()> {
    accept(condition.then_some(()))
}

/// A challenge this browser session was asked to sign.
pub struct Ceremony {
    record: WebauthnChallenge,
    challenge: [u8; 32],
}

/// Retained so that a retry of the same command can be answered after a lost response. It never
/// restores permission to register anything else.
pub struct CompletedRegistration {
    key: Uuid,
    fingerprint: CommandRequestHash,
    record: WebauthnChallenge,
    scope: RestrictedSession,
    registration: VerifiedPasskeyRegistration,
    passkey_id: Option<Uuid>,
}

pub struct Base64Url(Vec<u8>);

impl<'de> Deserialize<'de> for Base64Url {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        const ENGINE: GeneralPurpose = GeneralPurpose::new(
            &alphabet::URL_SAFE,
            GeneralPurposeConfig::new().with_decode_padding_mode(DecodePaddingMode::Indifferent),
        );
        let text = String::deserialize(deserializer)?;
        ENGINE.decode(text).map(Self).map_err(serde::de::Error::custom)
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Credential<R> {
    id: String,
    raw_id: Base64Url,
    r#type: Option<String>,
    response: R,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AssertionResponse {
    #[serde(rename = "clientDataJSON")]
    client_data: Base64Url,
    authenticator_data: Base64Url,
    signature: Base64Url,
    user_handle: Option<Base64Url>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AttestationResponse {
    #[serde(rename = "clientDataJSON")]
    client_data: Base64Url,
    attestation_object: Base64Url,
    transports: Option<Vec<String>>,
}

#[derive(Deserialize)]
pub struct NewPasskey {
    credential: Credential<AttestationResponse>,
    label: String,
}

impl<R> Credential<R> {
    fn has_canonical_id(&self) -> bool {
        self.r#type.as_deref() == Some("public-key") && self.id == URL_SAFE_NO_PAD.encode(&self.raw_id.0)
    }
}

impl NewPasskey {
    fn fingerprint(&self) -> CommandRequestHash {
        let Credential { id, r#type, response, .. } = &self.credential;
        let transports: BTreeSet<&str> = response.transports.iter().flatten().map(String::as_str).collect();
        Semantics::fields([
            ("id", id.as_str().into()),
            ("type", r#type.as_deref().unwrap_or_default().into()),
            ("attestation", URL_SAFE_NO_PAD.encode(&response.attestation_object.0).as_str().into()),
            ("clientData", URL_SAFE_NO_PAD.encode(&response.client_data.0).as_str().into()),
            ("label", self.label.as_str().into()),
            ("transports", Semantics::List(transports.into_iter().map(Semantics::from).collect())),
        ])
        .hash()
    }
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct RegistrationTarget {
    expected_user_id: Option<String>,
    begin_key: Option<String>,
}

pub struct Ceremonies {
    pub identity: Arc<Identity>,
    pub relying_party: RelyingParty,
}

struct Account {
    user: User,
    handle: Vec<u8>,
    credentials: Vec<PasskeyCredential>,
}

enum Completion {
    Registered { recovery_code: Option<String>, passkey_id: Option<Uuid> },
    Refused,
}

impl Ceremonies {
    /// The live account and session behind a login; `None` once either stops being usable.
    pub async fn principal(&self, login: Option<Login>) -> Result<Option<SessionPrincipal>, Error> {
        let Some(login) = login else { return Ok(None) };
        let mut tx = self.identity.transactions.begin().await?;
        let session = tx.session(login.session_id).await?;
        let user = tx.user(login.user_id).await?;
        tx.commit().await?;
        let now = self.identity.clock.now();
        Ok(session.zip(user).and_then(|(session, user)| {
            let usable = user.status() == UserStatus::Active
                && session.user_id == user.id()
                && session.is_usable(now)
                && session.authenticated_at <= now;
            usable.then(|| SessionPrincipal {
                actor: finds_application::actor::UserActor {
                    user_id: user.id(),
                    roles: user.roles().clone(),
                    authenticated_at: session.authenticated_at,
                },
                session_id: session.id,
            })
        }))
    }

    pub async fn authentication_options(&self, session: &mut Session) -> Outcome<Value> {
        session.authentication_completed = false;
        let ceremony = self.issue(session, WebauthnChallengePurpose::Authentication, None).await?;
        let options = json!({
            "allowCredentials": [],
            "challenge": URL_SAFE_NO_PAD.encode(ceremony.challenge),
            "extensions": {},
            "rpId": self.relying_party.id,
            "timeout": CEREMONY_LIFETIME.as_millis() as u64,
            "userVerification": "required",
        });
        session.authentication = Some(ceremony);
        Ok(options)
    }

    pub async fn authenticate(&self, session: &mut Session, assertion: &Credential<AssertionResponse>) -> Outcome<()> {
        let replayed = if session.authentication_completed { Refusal::Replayed } else { Refusal::Rejected };
        let ceremony = session.authentication.as_ref().ok_or(replayed)?;
        check(self.is_bound(&ceremony.record, session.id()) && assertion.has_canonical_id())?;
        let id = CredentialId::new(assertion.id.clone()).map_err(|_| Refusal::Rejected)?;

        let mut tx = self.identity.transactions.begin().await?;
        let stored = accept(tx.credential(&id).await?)?;
        let user = accept(tx.user(stored.user_id).await?)?;
        let handle = accept(tx.user_handle(user.id()).await?)?;
        tx.commit().await?;
        check(user.status() == UserStatus::Active)?;
        let AssertionResponse { client_data, authenticator_data, signature, user_handle } = &assertion.response;
        let supplied_handle = accept(user_handle.as_ref())?;
        check(verify_slices_are_equal(&handle, &supplied_handle.0).is_ok())?;
        let material = &stored.material;
        let verified = accept(self.relying_party.verify_assertion(
            &ceremony.challenge,
            &StoredKey {
                public_key_cose: material.public_key_cose(),
                signature_count: material.signature_count(),
                backup_eligible: material.backup_eligible(),
            },
            &SignedAssertion {
                client_data: &client_data.0,
                authenticator_data: &authenticator_data.0,
                signature: &signature.0,
            },
        ))?;

        let mut tx = self.identity.transactions.begin().await?;
        let current = accept(tx.lock_user(user.email()).await?)?;
        check(current.status() == UserStatus::Active && current.credentials().contains(&id))?;
        let now = self.identity.clock.now();
        if !tx.consume_challenge(&ceremony.record, now).await? {
            return Err(Refusal::Replayed);
        }
        let usage = CredentialUse {
            expected_signature_count: material.signature_count(),
            signature_count: verified.signature_count,
            backed_up: verified.backed_up,
            used_at: now,
        };
        check(tx.record_credential_use(&id, usage).await?)?;
        let login = Login { user_id: user.id(), session_id: UserSessionId(self.identity.random.uuid()) };
        tx.save_session(&UserSession {
            id: login.session_id,
            user_id: login.user_id,
            created_at: now,
            expires_at: now.saturating_add(LOGIN_LIFETIME),
            authenticated_at: now,
            revoked_at: None,
        })
        .await?;
        tx.commit().await?;

        session.login = Some(login);
        session.authentication = None;
        session.authentication_completed = true;
        session.restricted = None;
        session.registration = None;
        session.completed_registration = None;
        Ok(())
    }

    pub async fn registration_options(&self, session: &mut Session, target: &RegistrationTarget) -> Outcome<Value> {
        let scope = self.restricted(session).await?;
        if scope.scope == RestrictedSessionScope::AdditionalPasskey {
            let principal = accept(self.principal(session.login).await?)?;
            let pending = accept(session.additional.pending)?;
            check(
                principal.actor.has_recent_authentication(self.identity.clock.now())
                    && principal.actor.user_id == scope.user_id
                    && target.expected_user_id == Some(NodeId::User(scope.user_id).encode())
                    && target.begin_key == Some(pending.key.to_string())
                    && pending.restricted == scope.id,
            )?;
        } else {
            check(target.expected_user_id.is_none() && target.begin_key.is_none())?;
        }
        let account = self.account(scope.user_id).await?;
        let ceremony = self.issue(session, WebauthnChallengePurpose::Registration, Some(&scope)).await?;
        let excluded = account.credentials.iter().map(|credential| {
            json!({
                "id": credential.material.id().as_str(),
                "transports": credential.material.transports(),
                "type": "public-key",
            })
        });
        let options = json!({
            "attestation": "none",
            "authenticatorSelection": { "residentKey": "required", "userVerification": "required" },
            "challenge": URL_SAFE_NO_PAD.encode(ceremony.challenge),
            "excludeCredentials": excluded.collect::<Vec<_>>(),
            "extensions": { "credProps": true },
            "pubKeyCredParams": ALGORITHMS.map(|algorithm| json!({ "alg": algorithm, "type": "public-key" })),
            "rp": { "id": self.relying_party.id, "name": "finds.team" },
            "timeout": CEREMONY_LIFETIME.as_millis() as u64,
            "user": {
                "displayName": account.user.email().value(),
                "id": URL_SAFE_NO_PAD.encode(&account.handle),
                "name": account.user.id().0.to_string(),
            },
        });
        session.registration = Some(ceremony);
        session.completed_registration = None;
        Ok(options)
    }

    pub async fn register(
        &self,
        session: &mut Session,
        passkey: &NewPasskey,
        metadata: CommandMetadata,
    ) -> Outcome<Value> {
        let key = metadata.idempotency_key;
        if let Some(completed) = session.completed_registration.as_ref().filter(|completed| completed.key == key) {
            return self.replay(session, completed, passkey, metadata).await;
        }
        let completed_before = session.completed_registration.is_some();
        let missing = if completed_before { Refusal::Replayed } else { Refusal::Rejected };
        let ceremony = session.registration.as_ref().ok_or(missing)?;
        check(self.is_bound(&ceremony.record, session.id()))?;
        let scope = self.restricted(session).await?;
        check(ceremony.record.restricted_session == Some((scope.user_id, scope.id)))?;
        let registration = self.verify_registration(&scope, ceremony, &passkey.credential).await?;

        let command = CompletePasskeyCommand { registration, metadata, label: passkey.label.clone() };
        let principal = self.principal(session.login).await?;
        let mut tx = self.identity.transactions.begin().await?;
        let user = accept(tx.user(scope.user_id).await?)?;
        accept(tx.lock_user(user.email()).await?)?;
        if !tx.consume_challenge(&ceremony.record, self.identity.clock.now()).await? {
            return Err(Refusal::Replayed);
        }
        let completion = self.complete(&mut *tx, scope.scope, &command, principal.as_ref(), None).await?;
        tx.commit().await?;

        let response = respond(&completion)?;
        let Completion::Registered { passkey_id, .. } = completion else { return Err(Refusal::Rejected) };
        let additional = scope.scope == RestrictedSessionScope::AdditionalPasskey;
        session.completed_registration = Some(CompletedRegistration {
            key,
            fingerprint: passkey.fingerprint(),
            record: ceremony.record.clone(),
            scope,
            registration: command.registration,
            passkey_id,
        });
        session.registration = None;
        if additional {
            session.restricted = None;
        }
        Ok(response)
    }

    async fn replay(
        &self,
        session: &Session,
        completed: &CompletedRegistration,
        passkey: &NewPasskey,
        metadata: CommandMetadata,
    ) -> Outcome<Value> {
        check(
            self.identity.clock.now() < completed.scope.replay_expires_at()
                && self.is_session_bound(&completed.record, session.id()),
        )?;
        if completed.fingerprint != passkey.fingerprint() {
            return Err(Refusal::Conflict);
        }
        let command = CompletePasskeyCommand {
            registration: completed.registration.clone(),
            metadata,
            label: passkey.label.clone(),
        };
        let principal = self.principal(session.login).await?;
        let mut tx = self.identity.transactions.begin().await?;
        let scope = completed.scope.scope;
        let completion = self.complete(&mut *tx, scope, &command, principal.as_ref(), completed.passkey_id).await?;
        tx.commit().await?;
        respond(&completion)
    }

    /// A conflict is an error, so the caller rolls back and the challenge stays usable.
    async fn complete(
        &self,
        tx: &mut dyn Transaction,
        scope: RestrictedSessionScope,
        command: &CompletePasskeyCommand,
        principal: Option<&SessionPrincipal>,
        known_passkey_id: Option<Uuid>,
    ) -> Outcome<Completion> {
        let result = match scope {
            RestrictedSessionScope::Enrollment => self.identity.complete_enrollment(tx, command).await?,
            RestrictedSessionScope::Recovery => self.identity.complete_recovery(tx, command).await?,
            RestrictedSessionScope::AdditionalPasskey => {
                let change = self.identity.register_additional_passkey(tx, accept(principal)?, command).await?;
                return match change {
                    SecurityChange::Changed | SecurityChange::Unchanged => {
                        let VerifiedPasskeyRegistration { user_id, material, .. } = &command.registration;
                        let id = match known_passkey_id {
                            Some(id) => id,
                            None => accept(tx.credential_management_id(*user_id, material.id()).await?)?,
                        };
                        Ok(Completion::Registered { recovery_code: None, passkey_id: Some(id) })
                    }
                    SecurityChange::IdempotencyConflict => Err(Refusal::Conflict),
                    _ => Ok(Completion::Refused),
                };
            }
        };
        match result {
            CompletePasskeyResult::Completed { recovery_code, .. } => {
                Ok(Completion::Registered { recovery_code: Some(recovery_code.format()), passkey_id: None })
            }
            CompletePasskeyResult::AlreadyCompleted(_) => {
                Ok(Completion::Registered { recovery_code: None, passkey_id: None })
            }
            CompletePasskeyResult::IdempotencyConflict => Err(Refusal::Conflict),
            CompletePasskeyResult::Rejected => Ok(Completion::Refused),
        }
    }

    async fn verify_registration(
        &self,
        scope: &RestrictedSession,
        ceremony: &Ceremony,
        credential: &Credential<AttestationResponse>,
    ) -> Outcome<VerifiedPasskeyRegistration> {
        check(credential.has_canonical_id())?;
        let account = self.account(scope.user_id).await?;
        let AttestationResponse { client_data, attestation_object, transports } = &credential.response;
        let verified =
            accept(self.relying_party.verify_registration(&ceremony.challenge, &client_data.0, &attestation_object.0))?;
        let is_registered = account.credentials.iter().any(|known| known.material.id().as_str() == credential.id);
        check(verified.credential_id == credential.raw_id.0 && !is_registered)?;
        let transports = transports.iter().flatten().filter(|transport| TRANSPORTS.contains(&transport.as_str()));
        let material = PasskeyMaterial::new(
            CredentialId::new(credential.id.clone()).map_err(|_| Refusal::Rejected)?,
            verified.public_key_cose,
            verified.signature_count,
            transports.cloned().collect(),
            verified.backup_eligible,
            verified.backed_up,
        )
        .map_err(|_| Refusal::Rejected)?;
        Ok(VerifiedPasskeyRegistration { user_id: scope.user_id, session_id: scope.id, material })
    }

    async fn restricted(&self, session: &Session) -> Outcome<RestrictedSession> {
        let id = accept(session.restricted)?;
        let mut tx = self.identity.transactions.begin().await?;
        let scope = accept(tx.restricted_session(id).await?)?;
        let user = accept(tx.user(scope.user_id).await?)?;
        tx.commit().await?;
        let enrolls = scope.scope == RestrictedSessionScope::Enrollment;
        check(
            scope.is_usable(self.identity.clock.now())
                && user.status() != UserStatus::Suspended
                && enrolls == (user.status() == UserStatus::PendingPasskey),
        )?;
        Ok(scope)
    }

    async fn account(&self, id: UserId) -> Outcome<Account> {
        let mut tx = self.identity.transactions.begin().await?;
        let user = accept(tx.user(id).await?)?;
        let handle = accept(tx.user_handle(id).await?)?;
        let credentials = tx.credentials(id).await?;
        tx.commit().await?;
        Ok(Account { user, handle, credentials })
    }

    async fn issue(
        &self,
        session: &Session,
        purpose: WebauthnChallengePurpose,
        scope: Option<&RestrictedSession>,
    ) -> Outcome<Ceremony> {
        let Identity { transactions, clock, random, hashes, .. } = &*self.identity;
        let mut challenge = [0; 32];
        random.fill(&mut challenge);
        let id = random.uuid();
        let binding = id.to_string();
        let now = clock.now();
        let record = WebauthnChallenge {
            id,
            purpose,
            rp_id: self.relying_party.id.clone(),
            hash: hashes.hash(IdentityHashPurpose::WebauthnChallenge, &binding, &URL_SAFE_NO_PAD.encode(challenge)),
            session_binding: hashes.hash(IdentityHashPurpose::WebauthnSessionBinding, &binding, session.id()),
            restricted_session: scope.map(|scope| (scope.user_id, scope.id)),
            created_at: now,
            expires_at: now.saturating_add(CEREMONY_LIFETIME),
        }
        .validated()?;
        let mut tx = transactions.begin().await?;
        if let Some(scope) = scope {
            let user = accept(tx.user(scope.user_id).await?)?;
            tx.lock_user(user.email()).await?;
        }
        tx.save_challenge(&record).await?;
        tx.commit().await?;
        Ok(Ceremony { record, challenge })
    }

    fn is_bound(&self, record: &WebauthnChallenge, session_id: &str) -> bool {
        (record.created_at..record.expires_at).contains(&self.identity.clock.now())
            && self.is_session_bound(record, session_id)
    }

    fn is_session_bound(&self, record: &WebauthnChallenge, session_id: &str) -> bool {
        let purpose = IdentityHashPurpose::WebauthnSessionBinding;
        self.identity.hashes.matches(&record.session_binding, purpose, &record.id.to_string(), session_id)
    }
}

fn respond(completion: &Completion) -> Outcome<Value> {
    let Completion::Registered { recovery_code, passkey_id } = completion else { return Err(Refusal::Rejected) };
    let mut response = json!({ "success": true });
    if let Some(code) = recovery_code {
        response["recoveryCode"] = code.as_str().into();
    }
    if let Some(id) = passkey_id {
        response["passkeyId"] = encode_management_id(ManagedKind::Passkey, *id).into();
    }
    Ok(response)
}
