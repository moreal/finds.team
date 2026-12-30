//! Verification of WebAuthn registrations and assertions.
//!
//! Attestation is requested as `none`, so attestation statements are not evaluated.

use std::io::Read;

use aws_lc_rs::digest::{SHA256, digest};
use aws_lc_rs::signature::{
    ECDSA_P256_SHA256_ASN1, ED25519, RSA_PKCS1_2048_8192_SHA256, RsaPublicKeyComponents, UnparsedPublicKey,
};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use ciborium::Value;
use serde::Deserialize;

const EDDSA: i64 = -8;
const ES256: i64 = -7;
const RS256: i64 = -257;

/// COSE algorithm identifiers in order of preference.
pub const ALGORITHMS: [i64; 3] = [EDDSA, ES256, RS256];

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RelyingParty {
    pub id: String,
    /// ASCII serializations of the accepted origins, as browsers report them.
    pub origins: Vec<String>,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Registration {
    pub credential_id: Vec<u8>,
    pub public_key_cose: Vec<u8>,
    pub signature_count: u32,
    pub backup_eligible: bool,
    pub backed_up: bool,
}

/// What the server stored for the credential that signed an assertion.
pub struct StoredKey<'a> {
    pub public_key_cose: &'a [u8],
    pub signature_count: u32,
    pub backup_eligible: bool,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Assertion {
    pub signature_count: u32,
    pub backed_up: bool,
}

pub struct SignedAssertion<'a> {
    pub client_data: &'a [u8],
    pub authenticator_data: &'a [u8],
    pub signature: &'a [u8],
}

impl RelyingParty {
    /// `None` when any check fails.
    pub fn verify_registration(
        &self,
        challenge: &[u8],
        client_data: &[u8],
        attestation_object: &[u8],
    ) -> Option<Registration> {
        self.check_client_data(client_data, "webauthn.create", challenge)?;
        let attestation = decode_cbor(attestation_object)?;
        field(&attestation, "fmt")?.as_text()?;
        let data = self.check_authenticator_data(field(&attestation, "authData")?.as_bytes()?)?;
        let (credential_id, public_key_cose) = data.credential?;
        PublicKey::from_cose(&public_key_cose)?;
        Some(Registration {
            credential_id,
            public_key_cose,
            signature_count: data.signature_count,
            backup_eligible: data.backup_eligible,
            backed_up: data.backed_up,
        })
    }

    /// `None` when any check fails, including a signature counter that did not increase.
    pub fn verify_assertion(
        &self,
        challenge: &[u8],
        key: &StoredKey<'_>,
        signed: &SignedAssertion<'_>,
    ) -> Option<Assertion> {
        self.check_client_data(signed.client_data, "webauthn.get", challenge)?;
        let data = self.check_authenticator_data(signed.authenticator_data)?;
        let message = [signed.authenticator_data, digest(&SHA256, signed.client_data).as_ref()].concat();
        PublicKey::from_cose(key.public_key_cose)?.verify(&message, signed.signature)?;
        let counts_up = data.signature_count > key.signature_count;
        let never_counts = data.signature_count == 0 && key.signature_count == 0;
        (data.backup_eligible == key.backup_eligible && (counts_up || never_counts))
            .then_some(Assertion { signature_count: data.signature_count, backed_up: data.backed_up })
    }

    fn check_client_data(&self, json: &[u8], ceremony: &str, challenge: &[u8]) -> Option<()> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct ClientData {
            r#type: String,
            challenge: String,
            origin: String,
            #[serde(default)]
            cross_origin: Option<bool>,
        }
        let data: ClientData = serde_json::from_slice(json).ok()?;
        (data.r#type == ceremony
            && URL_SAFE_NO_PAD.decode(data.challenge).ok()? == challenge
            && self.origins.contains(&data.origin)
            && data.cross_origin != Some(true))
        .then_some(())
    }

    fn check_authenticator_data(&self, bytes: &[u8]) -> Option<AuthenticatorData> {
        const USER_PRESENT: u8 = 1;
        const USER_VERIFIED: u8 = 1 << 2;
        const BACKUP_ELIGIBLE: u8 = 1 << 3;
        const BACKED_UP: u8 = 1 << 4;
        const CREDENTIAL_INCLUDED: u8 = 1 << 6;
        const EXTENSIONS_INCLUDED: u8 = 1 << 7;

        let mut rest = bytes;
        let id_hash: [u8; 32] = take(&mut rest)?;
        let [flags] = take(&mut rest)?;
        let signature_count = u32::from_be_bytes(take(&mut rest)?);
        let has = |flag| flags & flag != 0;
        let credential = if has(CREDENTIAL_INCLUDED) { Some(take_credential(&mut rest)?) } else { None };
        if has(EXTENSIONS_INCLUDED) {
            take_cbor(&mut rest)?.is_map().then_some(())?;
        }
        (rest.is_empty()
            && id_hash == digest(&SHA256, self.id.as_bytes()).as_ref()
            && has(USER_PRESENT)
            && has(USER_VERIFIED)
            && (has(BACKUP_ELIGIBLE) || !has(BACKED_UP)))
        .then_some(AuthenticatorData {
            signature_count,
            credential,
            backup_eligible: has(BACKUP_ELIGIBLE),
            backed_up: has(BACKED_UP),
        })
    }
}

struct AuthenticatorData {
    signature_count: u32,
    /// The credential ID and its COSE public key.
    credential: Option<(Vec<u8>, Vec<u8>)>,
    backup_eligible: bool,
    backed_up: bool,
}

fn take<const N: usize>(rest: &mut &[u8]) -> Option<[u8; N]> {
    let (head, tail) = rest.split_first_chunk()?;
    *rest = tail;
    Some(*head)
}

fn take_cbor(rest: &mut &[u8]) -> Option<Value> {
    const MAX_DEPTH: usize = 16;
    ciborium::de::from_reader_with_recursion_limit(rest.by_ref(), MAX_DEPTH).ok()
}

fn take_credential(rest: &mut &[u8]) -> Option<(Vec<u8>, Vec<u8>)> {
    const MAX_ID_LENGTH: usize = 1023;
    let _aaguid: [u8; 16] = take(rest)?;
    let length = usize::from(u16::from_be_bytes(take(rest)?));
    let (id, after_id) = rest.split_at_checked(length).filter(|_| (1..=MAX_ID_LENGTH).contains(&length))?;
    *rest = after_id;
    take_cbor(rest)?;
    Some((id.to_vec(), after_id[..after_id.len() - rest.len()].to_vec()))
}

fn decode_cbor(mut bytes: &[u8]) -> Option<Value> {
    take_cbor(&mut bytes).filter(|_| bytes.is_empty())
}

fn field<'a>(map: &'a Value, name: &str) -> Option<&'a Value> {
    map.as_map()?.iter().find(|(key, _)| key.as_text() == Some(name)).map(|(_, value)| value)
}

enum PublicKey {
    Ed25519([u8; 32]),
    P256([u8; 65]),
    Rsa { modulus: Vec<u8>, exponent: Vec<u8> },
}

impl PublicKey {
    fn from_cose(bytes: &[u8]) -> Option<Self> {
        const KEY_TYPE: i64 = 1;
        const ALGORITHM: i64 = 3;
        const OKP: i64 = 1;
        const EC2: i64 = 2;
        const RSA: i64 = 3;

        let key = decode_cbor(bytes)?;
        let parameter = |label: i64| {
            let is_label = |key: &Value| key.as_integer() == Some(label.into());
            key.as_map()?.iter().find(|(key, _)| is_label(key)).map(|(_, value)| value)
        };
        let integer = |label| i64::try_from(parameter(label)?.as_integer()?).ok();
        let coordinate = |label| <[u8; 32]>::try_from(parameter(label)?.as_bytes()?.as_slice()).ok();
        let unsigned = |label| {
            let bytes = parameter(label)?.as_bytes()?;
            Some(bytes.iter().copied().skip_while(|byte| *byte == 0).collect())
        };
        match (integer(KEY_TYPE)?, integer(ALGORITHM)?) {
            (OKP, EDDSA) if integer(-1)? == 6 => Some(Self::Ed25519(coordinate(-2)?)),
            (EC2, ES256) if integer(-1)? == 1 => {
                let mut point = [4; 65];
                point[1..33].copy_from_slice(&coordinate(-2)?);
                point[33..].copy_from_slice(&coordinate(-3)?);
                Some(Self::P256(point))
            }
            (RSA, RS256) => Some(Self::Rsa { modulus: unsigned(-1)?, exponent: unsigned(-2)? }),
            _ => None,
        }
    }

    fn verify(&self, message: &[u8], signature: &[u8]) -> Option<()> {
        match self {
            Self::Ed25519(key) => UnparsedPublicKey::new(&ED25519, key).verify(message, signature),
            Self::P256(point) => UnparsedPublicKey::new(&ECDSA_P256_SHA256_ASN1, point).verify(message, signature),
            Self::Rsa { modulus, exponent } => RsaPublicKeyComponents { n: modulus, e: exponent }.verify(
                &RSA_PKCS1_2048_8192_SHA256,
                message,
                signature,
            ),
        }
        .ok()
    }
}
