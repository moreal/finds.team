//! Permission for a signed-in user to register one more Passkey, retryable within the session.

use adapter_graphql::NodeId;
use finds_application::Result;
use finds_application::ports::{RestrictedSessionId, RestrictedSessionScope};
use finds_domain::identity::UserId;
use uuid::Uuid;

use crate::ceremonies::Ceremonies;
use crate::session::{PendingAddition, Session};

const MAX_ACCEPTED_COMMANDS: usize = 64;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Permission {
    Granted,
    Unauthenticated,
    MalformedKey,
    Forbidden,
}

impl From<bool> for Permission {
    fn from(granted: bool) -> Self {
        if granted { Self::Granted } else { Self::Forbidden }
    }
}

impl Ceremonies {
    pub async fn begin_additional(
        &self,
        session: &mut Session,
        key: Option<Uuid>,
        expected_user: Option<&str>,
    ) -> Result<Permission> {
        let Some(principal) = self.principal(session.login).await? else { return Ok(Permission::Unauthenticated) };
        if !principal.actor.has_recent_authentication(self.identity.clock.now()) {
            return Ok(Permission::Forbidden);
        }
        let Some(key) = key else { return Ok(Permission::MalformedKey) };
        let user_id = principal.actor.user_id;
        let additional = &mut session.additional;
        let for_this_user = expected_user == Some(NodeId::User(user_id).encode().as_str());
        if !for_this_user || additional.canceled.contains_key(&key) {
            return Ok(Permission::Forbidden);
        }
        if let Some(pending) = additional.pending.filter(|pending| pending.key == key) {
            let usable = session.restricted == Some(pending.restricted)
                && self.is_usable_addition(pending.restricted, user_id).await?;
            return Ok(usable.into());
        }
        if additional.accepted.contains(&key) || additional.accepted.len() >= MAX_ACCEPTED_COMMANDS {
            return Ok(Permission::Forbidden);
        }
        let mut tx = self.identity.transactions.begin().await?;
        let restricted = self.identity.begin_additional_passkey(&mut *tx, &principal).await?;
        tx.commit().await?;
        let Some(restricted) = restricted else { return Ok(Permission::Forbidden) };
        session.restricted = Some(restricted.id);
        additional.pending = Some(PendingAddition { key, restricted: restricted.id });
        additional.accepted.insert(key);
        Ok(Permission::Granted)
    }

    pub async fn cancel_additional(&self, session: &mut Session, key: Option<Uuid>) -> Result<Permission> {
        let Some(principal) = self.principal(session.login).await? else { return Ok(Permission::Unauthenticated) };
        if !principal.actor.has_recent_authentication(self.identity.clock.now()) {
            return Ok(Permission::Forbidden);
        }
        let Some(key) = key else { return Ok(Permission::MalformedKey) };
        let additional = &session.additional;
        let is_retry = additional.pending.is_none()
            && session.restricted.is_none()
            && additional.canceled.get(&key) == Some(&principal.session_id);
        let pending = additional
            .pending
            .filter(|pending| pending.key == key && session.restricted == Some(pending.restricted))
            .map(|pending| pending.restricted);
        if !is_retry && pending.is_none() {
            return Ok(Permission::Forbidden);
        }
        let mut tx = self.identity.transactions.begin().await?;
        let allowed = self.identity.cancel_additional_passkey(&mut *tx, &principal, pending).await?;
        tx.commit().await?;
        if allowed && pending.is_some() {
            session.restricted = None;
            session.registration = None;
            session.additional.pending = None;
            session.additional.canceled.insert(key, principal.session_id);
        }
        Ok(allowed.into())
    }

    async fn is_usable_addition(&self, id: RestrictedSessionId, user_id: UserId) -> Result<bool> {
        let mut tx = self.identity.transactions.begin().await?;
        let session = tx.restricted_session(id).await?;
        tx.commit().await?;
        Ok(session.is_some_and(|session| {
            session.user_id == user_id
                && session.scope == RestrictedSessionScope::AdditionalPasskey
                && session.is_usable(self.identity.clock.now())
        }))
    }
}
