use super::authenticator::*;
use crate::webauthn::{Assertion, Registration, RelyingParty, SignedAssertion, StoredKey};

const CHALLENGE: [u8; 32] = [5; 32];

fn party() -> RelyingParty {
    RelyingParty { id: "localhost".into(), origins: vec!["https://other.localhost".into(), ORIGIN.into()] }
}

fn register(authenticator: &Authenticator) -> Option<Registration> {
    let client_data = authenticator.client_data("webauthn.create", &base64(&CHALLENGE));
    party().verify_registration_without_attestation(&CHALLENGE, &client_data, &authenticator.attestation_object())
}

fn assert(authenticator: &Authenticator, stored_count: u32, backup_eligible: bool) -> Option<Assertion> {
    let client_data = authenticator.client_data("webauthn.get", &base64(&CHALLENGE));
    let (authenticator_data, signature) = authenticator.sign(&client_data);
    party().verify_assertion(
        &CHALLENGE,
        &StoredKey { public_key_cose: &authenticator.key.cose(), signature_count: stored_count, backup_eligible },
        &SignedAssertion { client_data: &client_data, authenticator_data: &authenticator_data, signature: &signature },
    )
}

#[test]
fn every_offered_algorithm_registers_and_signs() {
    for key in [Key::ed25519(), Key::p256(), Key::rsa()] {
        let mut authenticator = Authenticator { count: 3, ..Authenticator::new(key) };
        let registration = register(&authenticator).unwrap();
        assert_eq!(registration.credential_id, authenticator.id);
        assert_eq!(registration.public_key_cose, authenticator.key.cose());
        assert_eq!(registration.signature_count, 3);
        authenticator.count = 4;
        assert_eq!(assert(&authenticator, 3, false), Some(Assertion { signature_count: 4, backed_up: false }));
    }
}

#[test]
fn both_ceremonies_reject_every_false_claim() {
    let falsify: [fn(&mut Authenticator); 8] = [
        |authenticator| authenticator.origin = "https://evil.example".into(),
        |authenticator| authenticator.origin = "https://localhost".into(),
        |authenticator| authenticator.rp_id = "evil.example".into(),
        |authenticator| authenticator.cross_origin = Some(true),
        |authenticator| authenticator.flags = USER_PRESENT,
        |authenticator| authenticator.flags = USER_VERIFIED,
        |authenticator| authenticator.flags |= BACKED_UP,
        |authenticator| authenticator.flags |= 128,
    ];
    for (index, falsify) in falsify.into_iter().enumerate() {
        let mut authenticator = Authenticator { count: 1, ..Authenticator::new(Key::ed25519()) };
        assert!(register(&authenticator).is_some() && assert(&authenticator, 0, false).is_some());
        falsify(&mut authenticator);
        assert_eq!(register(&authenticator), None, "registration {index}");
        assert_eq!(assert(&authenticator, 0, false), None, "assertion {index}");
    }
}

#[test]
fn challenges_types_and_signatures_must_match() {
    let authenticator = Authenticator::new(Key::p256());
    let attestation = authenticator.attestation_object();
    for (ceremony, challenge) in [("webauthn.get", CHALLENGE), ("webauthn.create", [6; 32])] {
        let client_data = authenticator.client_data(ceremony, &base64(&challenge));
        assert_eq!(party().verify_registration_without_attestation(&CHALLENGE, &client_data, &attestation), None);
    }
    let client_data = authenticator.client_data("webauthn.get", &base64(&CHALLENGE));
    let (data, mut signature) = authenticator.sign(&client_data);
    *signature.last_mut().unwrap() ^= 1;
    let key = authenticator.key.cose();
    let stored = StoredKey { public_key_cose: &key, signature_count: 0, backup_eligible: false };
    let signed = SignedAssertion { client_data: &client_data, authenticator_data: &data, signature: &signature };
    assert_eq!(party().verify_assertion(&CHALLENGE, &stored, &signed), None);
}

#[test]
fn counters_must_increase_unless_the_authenticator_never_counts() {
    let mut authenticator = Authenticator::new(Key::ed25519());
    for (stored, supplied, accepted) in [(0, 0, true), (0, 1, true), (5, 6, true), (5, 5, false), (5, 0, false)] {
        authenticator.count = supplied;
        assert_eq!(assert(&authenticator, stored, false).is_some(), accepted, "{stored} then {supplied}");
    }
}

#[test]
fn backup_eligibility_is_fixed_at_registration() {
    let mut authenticator = Authenticator::new(Key::ed25519());
    authenticator.flags |= BACKUP_ELIGIBLE | BACKED_UP;
    let registration = register(&authenticator).unwrap();
    assert!(registration.backup_eligible && registration.backed_up);
    assert_eq!(assert(&authenticator, 0, true), Some(Assertion { signature_count: 0, backed_up: true }));
    assert_eq!(assert(&authenticator, 0, false), None);
}

#[test]
fn malformed_attestations_are_rejected_without_panicking() {
    let authenticator = Authenticator::new(Key::ed25519());
    let client_data = authenticator.client_data("webauthn.create", &base64(&CHALLENGE));
    let valid = authenticator.attestation_object();
    let deeply_nested = [vec![0x81; 100_000], vec![0]].concat();
    let trailing = [valid.as_slice(), &[0]].concat();
    let truncated = (0..valid.len()).map(|length| valid[..length].to_vec());
    for object in truncated.chain([deeply_nested, trailing, vec![0xff; 64]]) {
        assert_eq!(party().verify_registration_without_attestation(&CHALLENGE, &client_data, &object), None);
    }
}
