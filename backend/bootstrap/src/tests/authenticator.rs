use aws_lc_rs::digest::{SHA256, digest};
use aws_lc_rs::rand::SystemRandom;
use aws_lc_rs::rsa::KeySize;
use aws_lc_rs::signature::{
    ECDSA_P256_SHA256_ASN1_SIGNING, EcdsaKeyPair, Ed25519KeyPair, KeyPair, RSA_PKCS1_SHA256, RsaKeyPair,
};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use ciborium::Value as Cbor;
use serde_json::{Value, json};

pub const ORIGIN: &str = "https://localhost:8443";
pub const USER_PRESENT: u8 = 1;
pub const USER_VERIFIED: u8 = 4;
pub const BACKUP_ELIGIBLE: u8 = 8;
pub const BACKED_UP: u8 = 16;
const CREDENTIAL_INCLUDED: u8 = 64;

pub enum Key {
    Ed25519(Ed25519KeyPair),
    P256(Box<EcdsaKeyPair>),
    Rsa(Box<RsaKeyPair>),
}

impl Key {
    pub fn ed25519() -> Self {
        Self::Ed25519(Ed25519KeyPair::generate().unwrap())
    }

    pub fn p256() -> Self {
        Self::P256(Box::new(EcdsaKeyPair::generate(&ECDSA_P256_SHA256_ASN1_SIGNING).unwrap()))
    }

    pub fn rsa() -> Self {
        Self::Rsa(Box::new(RsaKeyPair::generate(KeySize::Rsa2048).unwrap()))
    }

    fn sign(&self, message: &[u8]) -> Vec<u8> {
        let random = SystemRandom::new();
        match self {
            Self::Ed25519(key) => key.sign(message).as_ref().to_vec(),
            Self::P256(key) => key.sign(&random, message).unwrap().as_ref().to_vec(),
            Self::Rsa(key) => {
                let mut signature = vec![0; key.public_modulus_len()];
                key.sign(&RSA_PKCS1_SHA256, &random, message, &mut signature).unwrap();
                signature
            }
        }
    }

    pub fn cose(&self) -> Vec<u8> {
        let fields: Vec<(i64, Cbor)> = match self {
            Self::Ed25519(key) => {
                let x = key.public_key().as_ref().to_vec();
                vec![(1, 1.into()), (3, (-8).into()), (-1, 6.into()), (-2, Cbor::Bytes(x))]
            }
            Self::P256(key) => {
                let point = key.public_key().as_ref();
                let (x, y) = (point[1..33].to_vec(), point[33..].to_vec());
                vec![(1, 2.into()), (3, (-7).into()), (-1, 1.into()), (-2, Cbor::Bytes(x)), (-3, Cbor::Bytes(y))]
            }
            Self::Rsa(key) => {
                let n = key.public_key().modulus().big_endian_without_leading_zero().to_vec();
                let e = key.public_key().exponent().big_endian_without_leading_zero().to_vec();
                vec![(1, 3.into()), (3, (-257).into()), (-1, Cbor::Bytes(n)), (-2, Cbor::Bytes(e))]
            }
        };
        encode(&Cbor::Map(fields.into_iter().map(|(label, value)| (label.into(), value)).collect()))
    }
}

pub fn encode(value: &Cbor) -> Vec<u8> {
    let mut bytes = Vec::new();
    ciborium::into_writer(value, &mut bytes).unwrap();
    bytes
}

pub fn base64(bytes: &[u8]) -> String {
    URL_SAFE_NO_PAD.encode(bytes)
}

/// A software Passkey whose every claim can be falsified.
pub struct Authenticator {
    pub key: Key,
    pub id: Vec<u8>,
    pub user_handle: Vec<u8>,
    pub count: u32,
    pub flags: u8,
    pub rp_id: String,
    pub origin: String,
    pub cross_origin: Option<bool>,
}

impl Authenticator {
    pub fn new(key: Key) -> Self {
        Self {
            key,
            id: uuid::Uuid::new_v4().as_bytes().to_vec(),
            user_handle: Vec::new(),
            count: 0,
            flags: USER_PRESENT | USER_VERIFIED,
            rp_id: "localhost".into(),
            origin: ORIGIN.into(),
            cross_origin: None,
        }
    }

    pub fn client_data(&self, ceremony: &str, challenge: &str) -> Vec<u8> {
        let mut data = json!({ "type": ceremony, "challenge": challenge, "origin": self.origin });
        if let Some(cross_origin) = self.cross_origin {
            data["crossOrigin"] = cross_origin.into();
        }
        data.to_string().into_bytes()
    }

    fn authenticator_data(&self, flags: u8) -> Vec<u8> {
        let id_hash = digest(&SHA256, self.rp_id.as_bytes());
        [id_hash.as_ref(), &[flags], &self.count.to_be_bytes()].concat()
    }

    pub fn attestation_object(&self) -> Vec<u8> {
        let mut data = self.authenticator_data(self.flags | CREDENTIAL_INCLUDED);
        data.extend([0; 16]);
        data.extend((self.id.len() as u16).to_be_bytes());
        data.extend(&self.id);
        data.extend(self.key.cose());
        encode(&Cbor::Map(vec![
            ("fmt".into(), "none".into()),
            ("attStmt".into(), Cbor::Map(Vec::new())),
            ("authData".into(), Cbor::Bytes(data)),
        ]))
    }

    /// Answers registration options and remembers whose Passkey this is.
    pub fn register(&mut self, options: &Value) -> Value {
        self.user_handle = URL_SAFE_NO_PAD.decode(options["user"]["id"].as_str().unwrap()).unwrap();
        let client_data = self.client_data("webauthn.create", options["challenge"].as_str().unwrap());
        self.credential(json!({
            "clientDataJSON": base64(&client_data),
            "attestationObject": base64(&self.attestation_object()),
            "transports": ["internal", "hybrid", "future-transport"],
        }))
    }

    /// The authenticator data and its signature together with the client data.
    pub fn sign(&self, client_data: &[u8]) -> (Vec<u8>, Vec<u8>) {
        let data = self.authenticator_data(self.flags);
        let signature = self.key.sign(&[&data, digest(&SHA256, client_data).as_ref()].concat());
        (data, signature)
    }

    pub fn assert(&self, options: &Value) -> Value {
        let client_data = self.client_data("webauthn.get", options["challenge"].as_str().unwrap());
        let (data, signature) = self.sign(&client_data);
        self.credential(json!({
            "clientDataJSON": base64(&client_data),
            "authenticatorData": base64(&data),
            "signature": base64(&signature),
            "userHandle": base64(&self.user_handle),
        }))
    }

    fn credential(&self, response: Value) -> Value {
        let id = base64(&self.id);
        json!({
            "id": id, "rawId": id, "type": "public-key", "response": response,
            "clientExtensionResults": { "credProps": { "rk": true } }, "authenticatorAttachment": "platform",
        })
    }
}
