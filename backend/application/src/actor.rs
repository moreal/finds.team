use std::collections::BTreeSet;
use std::time::Duration;

use finds_domain::identity::{UserId, UserRole};
use finds_domain::time::Instant;

use crate::ports::UserSessionId;

pub const RECENT_AUTHENTICATION_WINDOW: Duration = Duration::from_secs(5 * 60);

/// A user who signed in with a Passkey.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UserActor {
    pub user_id: UserId,
    pub roles: BTreeSet<UserRole>,
    pub authenticated_at: Instant,
}

impl UserActor {
    pub fn is_administrator(&self) -> bool {
        self.roles.contains(&UserRole::Admin)
    }

    pub fn has_recent_authentication(&self, now: Instant) -> bool {
        self.authenticated_at <= now && now.since(self.authenticated_at) <= RECENT_AUTHENTICATION_WINDOW
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Actor {
    User(UserActor),
    System,
}

impl Actor {
    pub fn user_id(&self) -> Option<UserId> {
        match self {
            Self::User(user) => Some(user.user_id),
            Self::System => None,
        }
    }
}

/// A trusted actor plus the server-side session's management reference, which is not a bearer secret.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionPrincipal {
    pub actor: UserActor,
    pub session_id: UserSessionId,
}
