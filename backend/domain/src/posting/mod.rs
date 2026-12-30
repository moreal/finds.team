mod classification;
mod taxonomy;

use sha2::{Digest, Sha256};

pub use classification::*;
pub use taxonomy::*;

use crate::career::CareerSiteId;
use crate::crawl::PostingRef;
use crate::text::{is_blank, trim};
use crate::time::Instant;
use crate::uri::{HttpsUrl, SiteHost};
use crate::{Invalid, require};

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct PostingUrl(HttpsUrl);

impl PostingUrl {
    pub fn parse(value: &str) -> Result<Self, Invalid> {
        HttpsUrl::parse(value, false).map(Self)
    }

    pub fn as_str(&self) -> &str {
        self.0.as_str()
    }

    pub fn host(&self) -> &SiteHost {
        self.0.host()
    }

    pub fn path(&self) -> &str {
        self.0.path()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct JobPostingId(i64);

impl JobPostingId {
    pub fn new(value: i64) -> Result<Self, Invalid> {
        require(value > 0, "Job-posting ID must be positive")?;
        Ok(Self(value))
    }

    pub fn value(self) -> i64 {
        self.0
    }
}

crate::named_enum! {
    pub enum PostingStatus {
        Open => "OPEN",
        Closed => "CLOSED",
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RawPosting {
    external_key: String,
    title: String,
    pub description_text: String,
    pub canonical_url: PostingUrl,
    pub employment_hint: Option<String>,
    pub location_hint: Option<String>,
    pub remote_hint: Option<String>,
    pub source_updated_at: Option<Instant>,
}

impl RawPosting {
    pub fn new(
        external_key: String,
        title: String,
        description_text: String,
        canonical_url: PostingUrl,
    ) -> Result<Self, Invalid> {
        require(!is_blank(&external_key), "External key must not be blank")?;
        require(external_key == trim(&external_key), "External key must be trimmed")?;
        require(!is_blank(&title), "Posting title must not be blank")?;
        Ok(Self {
            external_key,
            title,
            description_text,
            canonical_url,
            employment_hint: None,
            location_hint: None,
            remote_hint: None,
            source_updated_at: None,
        })
    }

    pub fn external_key(&self) -> &str {
        &self.external_key
    }

    pub fn title(&self) -> &str {
        &self.title
    }

    /// Stable across surrounding whitespace, line endings and source timestamps.
    pub fn content_hash(&self) -> String {
        let mut digest = Sha256::new();
        for field in [
            Some(&self.title),
            Some(&self.description_text),
            self.employment_hint.as_ref(),
            self.location_hint.as_ref(),
            self.remote_hint.as_ref(),
        ] {
            match field {
                None => digest.update((-1i32).to_be_bytes()),
                Some(value) => {
                    let unified = value.replace("\r\n", "\n").replace('\r', "\n");
                    let content = trim(&unified);
                    digest.update((content.len() as i32).to_be_bytes());
                    digest.update(content);
                }
            }
        }
        hex::encode(digest.finalize())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PostingTimes {
    pub first_seen_at: Instant,
    pub last_seen_at: Instant,
    pub updated_at: Instant,
    /// Set exactly when the posting is closed.
    pub closed_at: Option<Instant>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct JobPosting {
    pub id: JobPostingId,
    pub career_site_id: CareerSiteId,
    pub raw: RawPosting,
    content_hash: String,
    pub consecutive_misses: u32,
    times: PostingTimes,
    pub classification: Option<PostingClassification>,
}

impl JobPosting {
    pub fn new(
        id: JobPostingId,
        career_site_id: CareerSiteId,
        raw: RawPosting,
        content_hash: String,
        consecutive_misses: u32,
        times: PostingTimes,
        classification: Option<PostingClassification>,
    ) -> Result<Self, Invalid> {
        require(
            content_hash.len() == 64 && content_hash.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')),
            "Content hash must be lowercase SHA-256",
        )?;
        require(times.last_seen_at >= times.first_seen_at, "Last-seen time must not precede first-seen time")?;
        require(times.updated_at >= times.first_seen_at, "Updated time must not precede first-seen time")?;
        Ok(Self { id, career_site_id, raw, content_hash, consecutive_misses, times, classification })
    }

    pub fn content_hash(&self) -> &str {
        &self.content_hash
    }

    pub fn status(&self) -> PostingStatus {
        if self.times.closed_at.is_some() { PostingStatus::Closed } else { PostingStatus::Open }
    }

    pub fn times(&self) -> PostingTimes {
        self.times
    }

    pub fn reference(&self) -> PostingRef {
        PostingRef { id: self.id, external_key: self.raw.external_key.clone() }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn raw(title: &str, description: &str) -> RawPosting {
        RawPosting::new(
            "posting-1".into(),
            title.into(),
            description.into(),
            PostingUrl::parse("https://jobs.example/postings/posting-1").unwrap(),
        )
        .unwrap()
    }

    #[test]
    fn content_hash_covers_normalized_visible_content_only() {
        let base = raw(" Backend Engineer ", "Build APIs\r\n");
        assert_eq!(base.content_hash(), raw("Backend Engineer", "Build APIs\n").content_hash());
        assert_ne!(base.content_hash(), raw("Backend Engineer", "Build APIs and more").content_hash());
        let mut redated = base.clone();
        redated.source_updated_at = Some(Instant::from_epoch_seconds(1));
        assert_eq!(base.content_hash(), redated.content_hash());
        redated.employment_hint = Some(String::new());
        assert_ne!(base.content_hash(), redated.content_hash());
    }

    #[test]
    fn content_hash_matches_rows_written_by_earlier_releases() {
        let frame = |fields: &[Option<&str>]| {
            let mut digest = Sha256::new();
            for field in fields {
                digest.update(field.map_or(-1, |value| value.len() as i32).to_be_bytes());
                digest.update(field.unwrap_or_default());
            }
            hex::encode(digest.finalize())
        };
        assert_eq!(raw("백엔드", "a").content_hash(), frame(&[Some("백엔드"), Some("a"), None, None, None]));
    }

    #[test]
    fn raw_posting_rejects_invalid_identity_and_title() {
        let url = PostingUrl::parse("https://jobs.example/1").unwrap();
        for (key, title) in [("", "Title"), (" posting-1 ", "Title"), ("posting-1", " ")] {
            assert!(RawPosting::new(key.into(), title.into(), String::new(), url.clone()).is_err());
        }
    }

    #[test]
    fn posting_url_accepts_public_https_and_rejects_unsafe_forms() {
        let url = PostingUrl::parse("HTTPS://jobs.example/postings/one?lang=ko").unwrap();
        assert_eq!(url.as_str(), "https://jobs.example/postings/one?lang=ko");
        assert_eq!(PostingUrl::parse("https://jobs.example/one/").unwrap().as_str(), "https://jobs.example/one/");
        for value in [
            "http://jobs.example/postings/one",
            "//jobs.example/postings/one",
            "https://user@jobs.example/postings/one",
            "https://jobs.example:8443/postings/one",
            "https://127.0.0.1/postings/one",
            "https://jobs.example/postings/one#fragment",
        ] {
            assert!(PostingUrl::parse(value).is_err(), "{value}");
        }
    }

    #[test]
    fn persisted_posting_enforces_invariants() {
        assert!(JobPostingId::new(0).is_err());
        let now = Instant::from_epoch_seconds(100);
        let earlier = Instant::from_epoch_seconds(99);
        let times = PostingTimes { first_seen_at: now, last_seen_at: now, updated_at: now, closed_at: None };
        let build = |hash: &str, times| {
            JobPosting::new(
                JobPostingId::new(1).unwrap(),
                CareerSiteId::new(1).unwrap(),
                raw("Title", ""),
                hash.into(),
                0,
                times,
                None,
            )
        };
        let hash = "a".repeat(64);
        assert_eq!(build(&hash, times).unwrap().status(), PostingStatus::Open);
        assert_eq!(
            build(&hash, PostingTimes { closed_at: Some(now), ..times }).unwrap().status(),
            PostingStatus::Closed
        );
        assert!(build("A", times).is_err());
        assert!(build(&hash, PostingTimes { last_seen_at: earlier, ..times }).is_err());
        assert!(build(&hash, PostingTimes { updated_at: earlier, ..times }).is_err());
    }
}
