//! Who is calling: the address behind trusted proxies and a signed device cookie.

use std::net::{IpAddr, SocketAddr};

use axum::http::HeaderMap;
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use finds_application::ports::{IdentityHashPurpose, IdentityHashes, KeyedIdentityHash, SecureRandom};
use finds_domain::time::Instant;
use ipnet::IpNet;

use super::{cookie, header};

const MAX_FORWARDED_LENGTH: usize = 2048;

/// Follows `X-Forwarded-For` from the right for as long as each hop is a trusted proxy.
pub fn client_address(peer: SocketAddr, headers: &HeaderMap, trusted: &[IpNet]) -> IpAddr {
    let peer = peer.ip().to_canonical();
    let is_trusted = |address: &IpAddr| trusted.iter().any(|network| network.contains(address));
    let forwarded = header(headers, "x-forwarded-for").filter(|value| value.len() <= MAX_FORWARDED_LENGTH);
    let mut current = peer;
    for entry in forwarded.into_iter().flat_map(|value| value.rsplit(',')) {
        if !is_trusted(&current) {
            break;
        }
        let Ok(address) = entry.trim().parse::<IpAddr>() else { return peer };
        current = address.to_canonical();
    }
    current
}

const DEVICE_COOKIE: &str = "__Host-finds-device";
const DEVICE_LIFETIME_SECONDS: i64 = 30 * 24 * 3600;
const DEVICE_BINDING: &str = "http.device";

/// The random ID of this browser and, when it has none yet, the cookie that stores it.
pub fn device(
    headers: &HeaderMap,
    hashes: &dyn IdentityHashes,
    random: &dyn SecureRandom,
    now: Instant,
) -> (String, Option<String>) {
    if let Some(id) = cookie(headers, DEVICE_COOKIE).and_then(|value| known_device(value, hashes, now)) {
        return (id, None);
    }
    let mut bytes = [0; 32];
    random.fill(&mut bytes);
    let id = URL_SAFE_NO_PAD.encode(bytes);
    let expiry = now.epoch_seconds() + DEVICE_LIFETIME_SECONDS;
    let mac = hashes.hash(IdentityHashPurpose::CommandScope, DEVICE_BINDING, &format!("{id}.{expiry}"));
    let (version, mac) = (mac.pepper_version, URL_SAFE_NO_PAD.encode(mac.bytes));
    let attributes = format!("Path=/; Max-Age={DEVICE_LIFETIME_SECONDS}; Secure; HttpOnly; SameSite=Lax");
    let cookie = format!("{DEVICE_COOKIE}={id}.{version}.{expiry}.{mac}; {attributes}");
    (id, Some(cookie))
}

fn known_device(value: &str, hashes: &dyn IdentityHashes, now: Instant) -> Option<String> {
    let mut parts = value.split('.');
    let [id, version, expiry, mac] = [parts.next()?, parts.next()?, parts.next()?, parts.next()?];
    let expires_at: i64 = expiry.parse().ok()?;
    let lifetime = now.epoch_seconds() + 1..=now.epoch_seconds() + DEVICE_LIFETIME_SECONDS;
    let expected = KeyedIdentityHash {
        pepper_version: version.parse().ok()?,
        bytes: URL_SAFE_NO_PAD.decode(mac).ok()?.try_into().ok()?,
    };
    let signed = format!("{id}.{expiry}");
    let authentic = hashes.matches(&expected, IdentityHashPurpose::CommandScope, DEVICE_BINDING, &signed);
    (parts.next().is_none() && lifetime.contains(&expires_at) && authentic).then(|| id.to_owned())
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use axum::http::HeaderValue;
    use zeroize::Zeroizing;

    use super::*;
    use crate::crypto::{SystemRandom, VersionedHashes};

    fn resolve(peer: &str, forwarded: &str, trusted: &[&str]) -> String {
        let headers = HeaderMap::from_iter([("x-forwarded-for".parse().unwrap(), forwarded.parse().unwrap())]);
        let trusted: Vec<IpNet> = trusted.iter().map(|network| network.parse().unwrap()).collect();
        client_address(SocketAddr::new(peer.parse().unwrap(), 1), &headers, &trusted).to_string()
    }

    #[test]
    fn forwarding_is_followed_from_the_right_and_only_through_trusted_proxies() {
        let chain = "1.1.1.1, 203.0.113.2, 10.0.0.6";
        assert_eq!(resolve("10.0.0.5", chain, &[]), "10.0.0.5");
        assert_eq!(resolve("10.0.0.5", chain, &["10.0.0.0/24"]), "203.0.113.2");
        assert_eq!(resolve("::ffff:10.0.0.5", chain, &["10.0.0.0/24"]), "203.0.113.2");
        assert_eq!(resolve("192.0.2.1", chain, &["10.0.0.0/24"]), "192.0.2.1");
        assert_eq!(resolve("10.0.0.5", "attacker.example", &["10.0.0.0/24"]), "10.0.0.5");
        assert_eq!(resolve("10.0.0.5", &"1.1.1.1,".repeat(300), &["10.0.0.0/24"]), "10.0.0.5");
    }

    #[test]
    fn device_cookies_are_recognized_until_changed_or_expired() {
        let hashes = VersionedHashes::new(1, 1, BTreeMap::from([(1, Zeroizing::new(vec![3; 32]))])).unwrap();
        let now = Instant::from_epoch_seconds(1_000_000);
        let (id, issued) = device(&HeaderMap::new(), &hashes, &SystemRandom, now);
        let pair = issued.unwrap().split(';').next().unwrap().to_owned();
        let recognized = |pair: &str, now| {
            let headers = HeaderMap::from_iter([("cookie".parse().unwrap(), HeaderValue::from_str(pair).unwrap())]);
            device(&headers, &hashes, &SystemRandom, now).0 == id
        };
        assert!(recognized(&pair, now));
        assert!(!recognized(&pair.replacen("=", "=A", 1), now));
        assert!(!recognized(&format!("{pair}.x"), now));
        assert!(!recognized(&pair, Instant::from_epoch_seconds(1_000_000 + DEVICE_LIFETIME_SECONDS)));
    }
}
