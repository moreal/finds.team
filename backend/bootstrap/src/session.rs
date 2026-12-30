//! Browser sessions, kept in memory and identified by an opaque cookie.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::{Arc, Mutex as StdMutex, MutexGuard, PoisonError};
use std::time::Duration;

use aws_lc_rs::constant_time::verify_slices_are_equal;
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use finds_application::ports::{RestrictedSessionId, UserSessionId};
use finds_domain::identity::UserId;
use rand::Rng;
use tokio::sync::Mutex;
use tokio::time::Instant;
use uuid::Uuid;

use crate::ceremonies::{Ceremony, CompletedRegistration};

const IDLE_TIMEOUT: Duration = Duration::from_secs(12 * 3600);

/// Holding the lock serializes the ceremonies of one browser session.
pub type SharedSession = Arc<Mutex<Session>>;

pub struct Session {
    id: String,
    csrf_token: [u8; 32],
    /// Set only by a verified Passkey assertion.
    pub login: Option<Login>,
    /// Present while the session may do nothing except register one Passkey.
    pub restricted: Option<RestrictedSessionId>,
    pub authentication: Option<Ceremony>,
    pub authentication_completed: bool,
    pub registration: Option<Ceremony>,
    pub completed_registration: Option<CompletedRegistration>,
    pub additional: AdditionalPasskeys,
}

/// References to stored state, so roles and revocation are never cached here.
#[derive(Clone, Copy)]
pub struct Login {
    pub user_id: UserId,
    pub session_id: UserSessionId,
}

/// Retried begin and cancel commands of this session. Accepted keys are never forgotten, so a
/// superseded, completed or canceled command cannot run again.
#[derive(Default)]
pub struct AdditionalPasskeys {
    pub pending: Option<PendingAddition>,
    pub accepted: BTreeSet<Uuid>,
    pub canceled: BTreeMap<Uuid, UserSessionId>,
}

#[derive(Clone, Copy)]
pub struct PendingAddition {
    pub key: Uuid,
    pub restricted: RestrictedSessionId,
}

fn token() -> [u8; 32] {
    rand::rng().random()
}

impl Session {
    fn new() -> Self {
        Self {
            id: URL_SAFE_NO_PAD.encode(token()),
            csrf_token: token(),
            login: None,
            restricted: None,
            authentication: None,
            authentication_completed: false,
            registration: None,
            completed_registration: None,
            additional: AdditionalPasskeys::default(),
        }
    }

    pub fn id(&self) -> &str {
        &self.id
    }

    /// Masked with fresh randomness, so that compressed responses cannot reveal it.
    pub fn masked_csrf_token(&self) -> String {
        let mask = token();
        let masked: Vec<u8> = self.csrf_token.iter().zip(mask).map(|(byte, mask)| byte ^ mask).collect();
        URL_SAFE_NO_PAD.encode([mask.as_slice(), &masked].concat())
    }

    pub fn accepts_csrf_token(&self, masked: &str) -> bool {
        let Ok(bytes) = URL_SAFE_NO_PAD.decode(masked) else { return false };
        let Ok(bytes) = <[u8; 64]>::try_from(bytes) else { return false };
        let (mask, masked) = bytes.split_at(32);
        let supplied: Vec<u8> = masked.iter().zip(mask).map(|(byte, mask)| byte ^ mask).collect();
        verify_slices_are_equal(&supplied, &self.csrf_token).is_ok()
    }
}

struct Entry {
    session: SharedSession,
    last_used: Instant,
}

#[derive(Default)]
pub struct Sessions(StdMutex<HashMap<String, Entry>>);

impl Sessions {
    fn entries(&self) -> MutexGuard<'_, HashMap<String, Entry>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn find(&self, id: &str) -> Option<SharedSession> {
        let mut entries = self.entries();
        let entry = entries.get_mut(id).filter(|entry| entry.last_used.elapsed() < IDLE_TIMEOUT)?;
        entry.last_used = Instant::now();
        Some(entry.session.clone())
    }

    pub fn create(&self) -> (String, SharedSession) {
        let session = Session::new();
        let id = session.id.clone();
        let session = Arc::new(Mutex::new(session));
        self.entries().insert(id.clone(), Entry { session: session.clone(), last_used: Instant::now() });
        (id, session)
    }

    /// Replaces the ID and CSRF token, so values planted before a login are worthless after it.
    pub fn rotate(&self, session: &mut Session) {
        let mut entries = self.entries();
        let entry = entries.remove(&session.id);
        session.id = URL_SAFE_NO_PAD.encode(token());
        session.csrf_token = token();
        if let Some(entry) = entry {
            entries.insert(session.id.clone(), entry);
        }
    }

    pub fn remove(&self, session: &mut Session) {
        self.entries().remove(&session.id);
        session.id.clear();
        session.login = None;
        session.restricted = None;
    }

    pub fn purge_idle(&self) {
        self.entries().retain(|_, entry| entry.last_used.elapsed() < IDLE_TIMEOUT);
    }
}
