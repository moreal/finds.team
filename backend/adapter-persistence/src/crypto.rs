use std::collections::BTreeMap;

use aes_gcm::aead::{Aead, KeyInit, Payload};
use aes_gcm::{Aes256Gcm, Nonce};
use finds_application::ports::{EncryptedMailPayload, MailPayloadCrypto, MailPayloadMetadata};
use finds_application::wire::put_utf;
use finds_application::{Error, Result};
use finds_domain::Invalid;
use hmac::{Hmac, Mac};
use mail::MailProvider;
use rand::RngCore;
use sha2::Sha256;
use zeroize::Zeroizing;

/// AES-256-GCM with versioned keys that the composition root loads once.
pub struct AesGcmMailPayloadCrypto {
    active_version: i32,
    keys: BTreeMap<i32, Zeroizing<[u8; 32]>>,
}

const UNREADABLE: Error = Error::Invariant("Unable to decrypt mail payload");

impl AesGcmMailPayloadCrypto {
    pub fn new(active_version: i32, keys: BTreeMap<i32, Zeroizing<[u8; 32]>>) -> std::result::Result<Self, Invalid> {
        if !keys.contains_key(&active_version) || keys.keys().any(|version| *version < 1) {
            return Err(Invalid("Mail encryption requires versioned 256-bit keys and an active key"));
        }
        Ok(Self { active_version, keys })
    }

    fn cipher(&self, version: i32) -> Option<Aes256Gcm> {
        self.keys.get(&version).map(|key| Aes256Gcm::new(key.as_slice().into()))
    }
}

impl MailPayloadCrypto for AesGcmMailPayloadCrypto {
    fn encrypt(&self, metadata: &MailPayloadMetadata, plaintext: &[u8]) -> Result<EncryptedMailPayload> {
        let mut nonce = [0; 12];
        rand::rng().fill_bytes(&mut nonce);
        let aad = associated_data(metadata)?;
        let ciphertext = self
            .cipher(self.active_version)
            .and_then(|cipher| cipher.encrypt(Nonce::from_slice(&nonce), Payload { msg: plaintext, aad: &aad }).ok())
            .ok_or(Error::Invariant("Unable to encrypt mail payload"))?;
        Ok(EncryptedMailPayload::new(ciphertext, nonce, self.active_version)?)
    }

    fn decrypt(&self, metadata: &MailPayloadMetadata, payload: &EncryptedMailPayload) -> Result<Zeroizing<Vec<u8>>> {
        let aad = associated_data(metadata)?;
        let cipher = self.cipher(payload.key_version).ok_or(UNREADABLE)?;
        cipher
            .decrypt(Nonce::from_slice(&payload.nonce), Payload { msg: &payload.ciphertext, aad: &aad })
            .map(Zeroizing::new)
            .map_err(|_| UNREADABLE)
    }

    fn fingerprint_receipt(&self, provider: &MailProvider, receipt: &str, key_version: i32) -> Result<String> {
        let key = self.keys.get(&key_version).ok_or(Error::Invariant("Unable to fingerprint mail receipt"))?;
        let subkey = Zeroizing::new(hmac(key.as_slice(), &[b"finds.mail.receipt-key.v1"]));
        let mut framed = Vec::new();
        for part in ["finds.mail.receipt.v1", provider.as_str(), receipt] {
            framed.extend((part.len() as i32).to_be_bytes());
            framed.extend(part.as_bytes());
        }
        Ok(format!("hmac-sha256:v{key_version}:{}", hex::encode(hmac(subkey.as_slice(), &[&framed]))))
    }
}

fn hmac(key: &[u8], parts: &[&[u8]]) -> [u8; 32] {
    let mut mac = <Hmac<Sha256> as Mac>::new_from_slice(key).expect("HMAC accepts keys of any length");
    parts.iter().for_each(|part| mac.update(part));
    mac.finalize().into_bytes().into()
}

/// Binds a payload to its routing metadata, so stored rows cannot be mixed.
fn associated_data(metadata: &MailPayloadMetadata) -> std::result::Result<Vec<u8>, Invalid> {
    let expires_at = metadata.expires_at.truncated_to_micros();
    let mut data = Vec::new();
    put_utf(&mut data, "finds.mail-outbox.v1")?;
    data.extend(metadata.id.0.as_bytes());
    put_utf(&mut data, metadata.purpose.name())?;
    data.extend(expires_at.epoch_seconds().to_be_bytes());
    data.extend(expires_at.subsec_nanos().to_be_bytes());
    Ok(data)
}

#[cfg(test)]
mod tests {
    use finds_application::ports::VerificationPurpose;
    use finds_domain::time::Instant;
    use mail::MailMessageId;
    use uuid::Uuid;

    use super::*;

    fn crypto(active: i32, keys: &[(i32, u8)]) -> std::result::Result<AesGcmMailPayloadCrypto, Invalid> {
        AesGcmMailPayloadCrypto::new(
            active,
            keys.iter().map(|(version, byte)| (*version, Zeroizing::new([*byte; 32]))).collect(),
        )
    }

    fn metadata() -> MailPayloadMetadata {
        MailPayloadMetadata {
            id: MailMessageId(Uuid::from_u128(1)),
            purpose: VerificationPurpose::Enrollment,
            expires_at: "2026-09-23T00:00:00.123456789Z".parse().unwrap(),
            correlation_id: Uuid::from_u128(2),
        }
    }

    #[test]
    fn payloads_are_bound_to_their_metadata_nonce_and_key() {
        let one = crypto(1, &[(1, 7)]).unwrap();
        let encrypted = one.encrypt(&metadata(), b"secret").unwrap();
        assert_ne!(encrypted.nonce, one.encrypt(&metadata(), b"secret").unwrap().nonce);
        assert_eq!(encrypted.ciphertext.len(), 6 + 16);
        let rotated = crypto(2, &[(1, 7), (2, 8)]).unwrap();
        assert_eq!(rotated.decrypt(&metadata(), &encrypted).unwrap().as_slice(), b"secret");
        assert_eq!(rotated.encrypt(&metadata(), b"secret").unwrap().key_version, 2);
        let stored = MailPayloadMetadata { expires_at: metadata().expires_at.truncated_to_micros(), ..metadata() };
        assert!(one.decrypt(&stored, &encrypted).is_ok(), "PostgreSQL keeps microseconds");

        for changed in [
            MailPayloadMetadata { id: MailMessageId(Uuid::from_u128(3)), ..metadata() },
            MailPayloadMetadata { purpose: VerificationPurpose::Recovery, ..metadata() },
            MailPayloadMetadata { expires_at: Instant::from_epoch_seconds(1), ..metadata() },
        ] {
            assert!(one.decrypt(&changed, &encrypted).is_err());
        }
        let mut ciphertext = encrypted.clone();
        ciphertext.ciphertext[0] ^= 1;
        let mut nonce = encrypted.clone();
        nonce.nonce[0] ^= 1;
        for changed in [ciphertext, nonce, EncryptedMailPayload { key_version: 2, ..encrypted.clone() }] {
            assert!(one.decrypt(&metadata(), &changed).is_err());
        }
        assert!(crypto(1, &[(1, 9)]).unwrap().decrypt(&metadata(), &encrypted).is_err());
    }

    #[test]
    fn keys_must_be_versioned_and_include_the_active_one() {
        assert!(crypto(1, &[]).is_err());
        assert!(crypto(0, &[(0, 1)]).is_err());
        assert!(crypto(1, &[(1, 1), (-1, 1)]).is_err());
    }

    #[test]
    fn receipt_fingerprints_are_stable_and_separate_provider_and_key() {
        let keys = crypto(2, &[(1, 7), (2, 8)]).unwrap();
        let fingerprint = |provider, version| {
            keys.fingerprint_receipt(&MailProvider::from_static(provider), "private receipt", version)
        };
        let first = fingerprint("smtp", 1).unwrap();
        assert!(first.starts_with("hmac-sha256:v1:") && first.len() == 15 + 64);
        assert_eq!(first, fingerprint("smtp", 1).unwrap());
        assert_ne!(first, fingerprint("ses", 1).unwrap());
        assert_ne!(first[15..], fingerprint("smtp", 2).unwrap()[15..]);
        assert!(fingerprint("smtp", 3).is_err());
    }
}
