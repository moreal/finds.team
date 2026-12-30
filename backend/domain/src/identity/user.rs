use std::collections::BTreeSet;

use uuid::Uuid;

use super::EmailAddress;
use crate::text::is_whitespace;
use crate::{Invalid, require};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct UserId(pub Uuid);

/// Opaque adapter-supplied identifier; the domain never interprets credential cryptographic data.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct CredentialId(String);

impl CredentialId {
    pub fn new(value: impl Into<String>) -> Result<Self, Invalid> {
        let value = value.into();
        require(
            !value.is_empty() && !value.contains(|c: char| is_whitespace(c) || c.is_control()),
            "Invalid credential id",
        )?;
        Ok(Self(value))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

crate::named_enum! {
    /// USER is required on every account; ADMIN adds authorization without changing authentication.
    pub enum UserRole {
        User => "USER",
        Admin => "ADMIN",
    }
}

crate::named_enum! {
    pub enum UserStatus {
        PendingPasskey => "PENDING_PASSKEY",
        Active => "ACTIVE",
        Suspended => "SUSPENDED",
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum IdentityRejection {
    #[error("account is suspended")]
    Suspended,
    #[error("account is not active")]
    NotActive,
    #[error("credential already exists")]
    CredentialAlreadyExists,
    #[error("credential was not found")]
    CredentialNotFound,
    #[error("the last credential cannot be removed")]
    LastCredential,
    #[error("the USER role is required")]
    RequiredUserRole,
}

/// `Ok(None)` means the account already satisfied the request.
pub type UserChange = Result<Option<User>, IdentityRejection>;

/// Immutable policy state, including only usable credential IDs. Persistence must serialize changes
/// to this aggregate. Caller authorization, recent authentication, and audit/session transactions
/// belong to the application boundary; these methods enforce the target account's invariants.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct User {
    id: UserId,
    email: EmailAddress,
    status: UserStatus,
    roles: BTreeSet<UserRole>,
    credentials: BTreeSet<CredentialId>,
}

impl User {
    pub fn pending(id: UserId, email: EmailAddress) -> Self {
        Self {
            id,
            email,
            status: UserStatus::PendingPasskey,
            roles: BTreeSet::from([UserRole::User]),
            credentials: BTreeSet::new(),
        }
    }

    pub fn restore(
        id: UserId,
        email: EmailAddress,
        status: UserStatus,
        roles: impl IntoIterator<Item = UserRole>,
        credentials: impl IntoIterator<Item = CredentialId>,
    ) -> Result<Self, Invalid> {
        let roles: BTreeSet<_> = roles.into_iter().collect();
        let credentials: BTreeSet<_> = credentials.into_iter().collect();
        require(roles.contains(&UserRole::User), "An account requires the USER role")?;
        require(status != UserStatus::Active || !credentials.is_empty(), "Active account requires a credential")?;
        require(
            status != UserStatus::PendingPasskey || credentials.is_empty(),
            "Pending account cannot have credentials",
        )?;
        Ok(Self { id, email, status, roles, credentials })
    }

    pub fn id(&self) -> UserId {
        self.id
    }

    pub fn email(&self) -> &EmailAddress {
        &self.email
    }

    pub fn status(&self) -> UserStatus {
        self.status
    }

    pub fn roles(&self) -> &BTreeSet<UserRole> {
        &self.roles
    }

    pub fn credentials(&self) -> &BTreeSet<CredentialId> {
        &self.credentials
    }

    pub fn authenticate(&self) -> Result<(), IdentityRejection> {
        match self.status {
            UserStatus::Suspended => Err(IdentityRejection::Suspended),
            UserStatus::PendingPasskey => Err(IdentityRejection::NotActive),
            UserStatus::Active => Ok(()),
        }
    }

    pub fn register_credential(&self, id: CredentialId) -> Result<User, IdentityRejection> {
        self.require_not_suspended()?;
        let mut changed = self.clone();
        if !changed.credentials.insert(id) {
            return Err(IdentityRejection::CredentialAlreadyExists);
        }
        changed.status = UserStatus::Active;
        Ok(changed)
    }

    pub fn remove_credential(&self, id: &CredentialId) -> Result<User, IdentityRejection> {
        self.authenticate()?;
        let mut changed = self.clone();
        if !changed.credentials.remove(id) {
            return Err(IdentityRejection::CredentialNotFound);
        }
        if changed.credentials.is_empty() {
            return Err(IdentityRejection::LastCredential);
        }
        Ok(changed)
    }

    /// Apply only after both recovery proofs and a new verified Passkey; never at recovery start.
    pub fn complete_recovery(&self, new_credential: CredentialId) -> Result<User, IdentityRejection> {
        self.authenticate()?;
        if self.credentials.contains(&new_credential) {
            return Err(IdentityRejection::CredentialAlreadyExists);
        }
        Ok(Self { credentials: BTreeSet::from([new_credential]), ..self.clone() })
    }

    pub fn grant_role(&self, role: UserRole) -> UserChange {
        self.require_not_suspended()?;
        let mut changed = self.clone();
        Ok(changed.roles.insert(role).then_some(changed))
    }

    pub fn revoke_role(&self, role: UserRole) -> UserChange {
        self.require_not_suspended()?;
        if role == UserRole::User {
            return Err(IdentityRejection::RequiredUserRole);
        }
        let mut changed = self.clone();
        Ok(changed.roles.remove(&role).then_some(changed))
    }

    fn require_not_suspended(&self) -> Result<(), IdentityRejection> {
        if self.status == UserStatus::Suspended { Err(IdentityRejection::Suspended) } else { Ok(()) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn email() -> EmailAddress {
        EmailAddress::new("Private@example.test").unwrap()
    }

    fn credential(id: &str) -> CredentialId {
        CredentialId::new(id).unwrap()
    }

    fn user(status: UserStatus, credentials: &[&str]) -> User {
        User::restore(
            UserId(Uuid::nil()),
            email(),
            status,
            [UserRole::User],
            credentials.iter().map(|id| credential(id)),
        )
        .unwrap()
    }

    #[test]
    fn first_credential_activates_a_pending_account() {
        let pending = User::pending(UserId(Uuid::nil()), email());
        assert_eq!(pending.status(), UserStatus::PendingPasskey);
        let active = pending.register_credential(credential("one")).unwrap();
        assert_eq!(active.status(), UserStatus::Active);
        assert_eq!(active.credentials().len(), 1);
        assert!(!format!("{active:?}").contains("Private"));
    }

    #[test]
    fn invalid_restored_account_states_cannot_be_constructed() {
        let restore = |status, roles: &[UserRole], ids: &[&str]| {
            User::restore(UserId(Uuid::nil()), email(), status, roles.to_vec(), ids.iter().map(|id| credential(id)))
        };
        assert!(restore(UserStatus::Active, &[UserRole::User], &[]).is_err());
        assert!(restore(UserStatus::PendingPasskey, &[UserRole::User], &["one"]).is_err());
        assert!(restore(UserStatus::Active, &[], &["one"]).is_err());
        assert!(restore(UserStatus::Active, &[UserRole::Admin], &["one"]).is_err());
    }

    #[test]
    fn role_commands_are_idempotent_and_the_base_role_is_permanent() {
        let active = user(UserStatus::Active, &["one"]);
        assert_eq!(active.grant_role(UserRole::User), Ok(None));
        assert_eq!(active.revoke_role(UserRole::Admin), Ok(None));
        let admin = active.grant_role(UserRole::Admin).unwrap().unwrap();
        assert_eq!(admin.grant_role(UserRole::Admin), Ok(None));
        assert_eq!(admin.revoke_role(UserRole::Admin), Ok(Some(active.clone())));
        for account in [active, admin] {
            assert_eq!(account.revoke_role(UserRole::User), Err(IdentityRejection::RequiredUserRole));
        }
    }

    #[test]
    fn suspended_account_rejects_security_changes() {
        let suspended = user(UserStatus::Suspended, &["one", "two"]);
        let denied = IdentityRejection::Suspended;
        assert_eq!(suspended.register_credential(credential("new")), Err(denied));
        assert_eq!(suspended.remove_credential(&credential("one")), Err(denied));
        assert_eq!(suspended.complete_recovery(credential("new")), Err(denied));
        assert_eq!(suspended.grant_role(UserRole::Admin), Err(denied));
        assert_eq!(suspended.revoke_role(UserRole::Admin), Err(denied));
        assert_eq!(suspended.authenticate(), Err(denied));
    }

    #[test]
    fn credential_management_rejects_duplicates_missing_ids_and_last_removal() {
        let active = user(UserStatus::Active, &["one"]);
        assert_eq!(active.register_credential(credential("one")), Err(IdentityRejection::CredentialAlreadyExists));
        assert_eq!(active.remove_credential(&credential("two")), Err(IdentityRejection::CredentialNotFound));
        assert_eq!(active.remove_credential(&credential("one")), Err(IdentityRejection::LastCredential));
        let both = active.register_credential(credential("two")).unwrap();
        assert_eq!(both.remove_credential(&credential("two")), Ok(active));
    }

    #[test]
    fn recovery_replaces_all_credentials() {
        let active = user(UserStatus::Active, &["one", "two"]);
        assert_eq!(active.complete_recovery(credential("one")), Err(IdentityRejection::CredentialAlreadyExists));
        assert_eq!(active.complete_recovery(credential("new")), Ok(user(UserStatus::Active, &["new"])));
        let pending = User::pending(UserId(Uuid::nil()), email());
        assert_eq!(pending.complete_recovery(credential("one")), Err(IdentityRejection::NotActive));
    }

    #[test]
    fn opaque_credential_ids_reject_empty_whitespace_and_control_characters() {
        for value in ["", " ", "a b", "a\n"] {
            assert!(CredentialId::new(value).is_err());
        }
    }
}
