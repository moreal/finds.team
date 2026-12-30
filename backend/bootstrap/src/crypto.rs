use std::collections::BTreeMap;

use finds_application::ports::{Clock, IdentityHashPurpose, IdentityHashes, KeyedIdentityHash, SecureRandom};
use finds_domain::Invalid;
use finds_domain::time::Instant;
use hmac::{Hmac, Mac};
use rand::Rng;
use sha2::Sha256;
use uuid::Uuid;
use zeroize::Zeroizing;

pub struct SystemClock;

impl Clock for SystemClock {
    fn now(&self) -> Instant {
        Instant::now().truncated_to_micros()
    }
}

pub struct SystemRandom;

impl SecureRandom for SystemRandom {
    fn fill(&self, bytes: &mut [u8]) {
        rand::rng().fill(bytes);
    }

    fn below(&self, bound: u32) -> u32 {
        rand::rng().random_range(0..bound)
    }

    fn uuid(&self) -> Uuid {
        Uuid::new_v4()
    }
}

/// Derives an independent key for each purpose from versioned key material.
pub struct VersionedHashes {
    active: i32,
    command_scope: i32,
    keys: BTreeMap<i32, Zeroizing<Vec<u8>>>,
}

impl VersionedHashes {
    pub fn new(active: i32, command_scope: i32, keys: BTreeMap<i32, Zeroizing<Vec<u8>>>) -> Result<Self, Invalid> {
        if active < 1 || !keys.contains_key(&active) {
            return Err(Invalid("Identity hash key is required"));
        }
        if command_scope < 1 || !keys.contains_key(&command_scope) {
            return Err(Invalid("Stable command-scope hash key is required"));
        }
        if keys.iter().any(|(version, key)| *version < 1 || key.len() < 32) {
            return Err(Invalid("Identity hash keys require at least 256 bits"));
        }
        Ok(Self { active, command_scope, keys })
    }

    fn mac(&self, version: i32, purpose: IdentityHashPurpose, binding: &str, value: &str) -> Option<Hmac<Sha256>> {
        let mut derived = keyed(self.keys.get(&version)?);
        derived.update(format!("finds.identity.key.{}", purpose.name()).as_bytes());
        let mut mac = keyed(&derived.finalize().into_bytes());
        for part in [purpose.name(), binding, value] {
            mac.update(&(part.len() as u32).to_be_bytes());
            mac.update(part.as_bytes());
        }
        Some(mac)
    }
}

fn keyed(key: &[u8]) -> Hmac<Sha256> {
    Hmac::new_from_slice(key).expect("HMAC accepts keys of any length")
}

impl IdentityHashes for VersionedHashes {
    fn hash(&self, purpose: IdentityHashPurpose, binding: &str, value: &str) -> KeyedIdentityHash {
        let pepper_version =
            if purpose == IdentityHashPurpose::CommandScope { self.command_scope } else { self.active };
        let mac = self.mac(pepper_version, purpose, binding, value).expect("checked at construction");
        KeyedIdentityHash { pepper_version, bytes: mac.finalize().into_bytes().into() }
    }

    fn matches(&self, expected: &KeyedIdentityHash, purpose: IdentityHashPurpose, binding: &str, value: &str) -> bool {
        self.mac(expected.pepper_version, purpose, binding, value)
            .is_some_and(|mac| mac.verify_slice(&expected.bytes).is_ok())
    }
}
