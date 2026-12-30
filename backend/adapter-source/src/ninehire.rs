use finds_application::crawl::CrawlFailure;
use finds_domain::Invalid;
use finds_domain::career::{CareerSite, SiteUrl};
use finds_domain::posting::{PostingUrl, RawPosting};
use finds_domain::text::trim;
use scraper::Html;
use serde_json::Value;

use crate::fetcher::{Fetcher, parse_failure, require_unique_keys};
use crate::html::{self, json_text};
use crate::sitemap;

const MAX_KEY_LENGTH: usize = 200;

pub async fn crawl(fetcher: &Fetcher, site: &CareerSite) -> Result<Vec<RawPosting>, CrawlFailure> {
    let mut postings = Vec::new();
    for url in sitemap::discover(fetcher, site.canonical_base_url.host()).await? {
        let Some(key) = posting_key(&url) else { continue };
        let page = fetcher.read_permitted(&url, "text/html").await?;
        if page.url.path() == "/invalid" {
            continue;
        }
        postings.extend(parse(&page.text(), &url, key).map_err(parse_failure)?);
    }
    require_unique_keys("Ninehire", postings)
}

fn posting_key(url: &SiteUrl) -> Option<&str> {
    let key = url.path().strip_prefix("/job_posting/")?;
    let key = key.strip_suffix("/apply").unwrap_or(key);
    let valid = |byte: u8| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-');
    (!key.is_empty() && key.bytes().all(valid)).then_some(key)
}

/// The posting on the page, or `None` when it is closed.
fn parse(page: &str, url: &SiteUrl, key: &str) -> Result<Option<RawPosting>, &'static str> {
    if key.len() > MAX_KEY_LENGTH {
        return Err("Ninehire posting path is invalid");
    }
    let document = html::parse(page);
    let data = html::next_data(&document);
    if data.is_empty() {
        return parse_markup(&document, url, key).map(Some);
    }
    let data: Value = serde_json::from_str(&data).map_err(|_| "Ninehire bootstrap is malformed")?;
    if !data.is_object() {
        return Err("Ninehire bootstrap is malformed");
    }
    let page_props = &data["props"]["pageProps"];
    if !page_props.is_object() {
        return Err("Ninehire pageProps is missing");
    }
    let recruitment = &page_props["recruitment"];
    if !recruitment.is_object() {
        return Err("Ninehire recruitment is missing");
    }
    if json_text(&recruitment["status"]).ok_or("Ninehire status is missing")? != "in_progress" {
        return Ok(None);
    }
    if json_text(&recruitment["addressKey"]).as_deref().map(trim) != Some(key) {
        return Err("Ninehire address key does not match URL");
    }
    let title = json_text(&recruitment["externalTitle"]).or_else(|| json_text(&recruitment["title"]));
    let title = title.as_deref().map(trim).filter(|title| !title.is_empty()).ok_or("Ninehire title is missing")?;
    let job_posting = &page_props["jobPosting"];
    if !job_posting.is_object() {
        return Err("Ninehire jobPosting is missing");
    }
    let content = json_text(&job_posting["content"]).ok_or("Ninehire posting content is missing")?;
    let mut description = html::fragment_text(&content);
    if description.is_empty() {
        description = title.to_owned();
    }
    let mut posting = posting(url, key, title, description).map_err(|error| error.0)?;
    posting.employment_hint = joined(&recruitment["employmentType"], json_text);
    posting.location_hint = joined(&recruitment["jobLocations"], |location| json_text(&location["placeName"]));
    posting.source_updated_at = json_text(&recruitment["updatedAt"]).and_then(|updated| updated.parse().ok());
    Ok(Some(posting))
}

fn parse_markup(document: &Html, url: &SiteUrl, key: &str) -> Result<RawPosting, &'static str> {
    let first = |selector| html::select(document, selector).first().map(|element| html::text(*element));
    let title = first("[data-testid='job-title' i]").unwrap_or_default();
    let description = first("[data-testid='job-description' i]").unwrap_or_default();
    if title.is_empty() || description.is_empty() {
        return Err("Ninehire structured data and fallback fields are missing");
    }
    posting(url, key, &title, description).map_err(|error| error.0)
}

fn posting(url: &SiteUrl, key: &str, title: &str, description: String) -> Result<RawPosting, Invalid> {
    let canonical_url = PostingUrl::parse(&format!("https://{}/job_posting/{key}", url.host()))?;
    RawPosting::new(key.to_owned(), title.to_owned(), description, canonical_url)
}

fn joined(values: &Value, text: impl Fn(&Value) -> Option<String>) -> Option<String> {
    let texts: Vec<_> = values.as_array()?.iter().filter_map(text).collect();
    Some(texts.join(", ")).filter(|joined| !joined.is_empty())
}

#[cfg(test)]
mod tests {
    use finds_application::crawl::CrawlFailureCode;
    use finds_application::ports::SourceFetch;
    use finds_domain::career::SourceProvider;
    use finds_domain::crawl::Snapshot;

    use super::*;
    use crate::testing::{ALLOW_ALL, Script, Scripted, ok, redirect, site, sources, url};

    const SITEMAP: &str = include_str!("../tests/fixtures/ninehire/sitemap.xml");
    const OPEN: &str = include_str!("../tests/fixtures/ninehire/open.html");
    const CLOSED: &str = include_str!("../tests/fixtures/ninehire/closed.html");

    async fn fetched(sitemap: &str, pages: Vec<(&str, Scripted)>) -> Result<Snapshot, CrawlFailure> {
        let entry = [
            ("https://acme.ninehire.site/robots.txt", ok(ALLOW_ALL)),
            ("https://acme.ninehire.site/sitemap.xml", ok(sitemap)),
        ];
        let script = Script::new(entry.into_iter().chain(pages));
        let result = sources(&script).fetch(&site("https://acme.ninehire.site", SourceProvider::Ninehire)).await;
        script.assert_finished();
        result
    }

    #[tokio::test(start_paused = true)]
    async fn structured_postings_are_canonicalized_and_closed_or_invalid_ones_skipped() {
        let sitemap = SITEMAP.replace(
            "</urlset>",
            "<url><loc>https://acme.ninehire.site/job_posting/gone</loc></url>\
             <url><loc>https://acme.ninehire.site/about</loc></url></urlset>",
        );
        let pages = vec![
            ("https://acme.ninehire.site/job_posting/key-1?utm_source=test", ok(OPEN)),
            ("https://acme.ninehire.site/job_posting/key-2/apply", ok(CLOSED)),
            ("https://acme.ninehire.site/job_posting/gone", redirect("/invalid")),
            ("https://acme.ninehire.site/invalid", ok("<html></html>")),
        ];
        let snapshot = fetched(&sitemap, pages).await.unwrap();
        let [posting] = &snapshot.postings[..] else { panic!("{:?}", snapshot.postings) };
        assert_eq!((posting.external_key(), posting.title()), ("key-1", "Backend Engineer"));
        assert_eq!(posting.description_text, "What you will do Build systems");
        assert_eq!(posting.canonical_url.as_str(), "https://acme.ninehire.site/job_posting/key-1");
        assert_eq!(posting.employment_hint.as_deref(), Some("full_time"));
        assert_eq!(posting.location_hint.as_deref(), Some("Seoul"));
        assert_eq!(posting.source_updated_at, Some("2026-09-21T08:27:48Z".parse().unwrap()));
    }

    #[tokio::test(start_paused = true)]
    async fn duplicate_keys_and_unknown_markup_fail_the_snapshot() {
        let sitemap = SITEMAP.replace("key-2/apply", "key-1/apply");
        let pages = vec![
            ("https://acme.ninehire.site/job_posting/key-1?utm_source=test", ok(OPEN)),
            ("https://acme.ninehire.site/job_posting/key-1/apply", ok(OPEN)),
        ];
        let failure = fetched(&sitemap, pages).await.unwrap_err();
        assert_eq!(failure, CrawlFailure::new(CrawlFailureCode::DuplicateExternalKey, "Duplicate Ninehire key key-1"));

        let pages = vec![("https://acme.ninehire.site/job_posting/key-1?utm_source=test", ok("<h1>Unknown</h1>"))];
        let failure = fetched(SITEMAP, pages).await.unwrap_err();
        let message = "Ninehire structured data and fallback fields are missing";
        assert_eq!(failure, CrawlFailure::new(CrawlFailureCode::ParseFailed, message));
    }

    #[test]
    fn markup_is_the_fallback_when_structured_data_is_absent() {
        let page = "<h1 data-testid='job-title'>Fallback <b>Role</b></h1>\
            <div data-testid='job-description'><p>Fallback</p><p>body</p></div>";
        let posting = parse(page, &url("https://acme.ninehire.site/job_posting/key-1/apply"), "key-1");
        let posting = posting.unwrap().unwrap();
        assert_eq!((posting.title(), posting.description_text.as_str()), ("Fallback Role", "Fallback body"));
        assert_eq!(posting.canonical_url.as_str(), "https://acme.ninehire.site/job_posting/key-1");
    }

    #[test]
    fn incomplete_structured_data_is_rejected_and_optional_fields_may_be_absent() {
        let url = url("https://acme.ninehire.site/job_posting/key-1");
        for (page, reason) in [
            ("<script id='__NEXT_DATA__'>{</script>".to_owned(), "Ninehire bootstrap is malformed"),
            (OPEN.replace("pageProps", "other"), "Ninehire pageProps is missing"),
            (OPEN.replace("\"recruitment\"", "\"other\""), "Ninehire recruitment is missing"),
            (OPEN.replace("\"in_progress\"", "null"), "Ninehire status is missing"),
            (OPEN.replace("key-1", "key-9"), "Ninehire address key does not match URL"),
            (OPEN.replace("Backend Engineer", " "), "Ninehire title is missing"),
            (OPEN.replace("\"jobPosting\"", "\"other\""), "Ninehire jobPosting is missing"),
            (OPEN.replace("\"content\"", "\"other\""), "Ninehire posting content is missing"),
        ] {
            assert_eq!(parse(&page, &url, "key-1"), Err(reason), "{page}");
        }
        assert_eq!(parse(OPEN, &url, &"k".repeat(201)), Err("Ninehire posting path is invalid"));

        let sparse = OPEN
            .replace("externalTitle", "title")
            .replace("[\"full_time\"]", "[null]")
            .replace("placeName", "other")
            .replace("2026-09-21T08:27:48Z", "yesterday")
            .replace("<h2>What you will do</h2><p>Build systems</p>", "<br>");
        let posting = parse(&sparse, &url, "key-1").unwrap().unwrap();
        assert_eq!((posting.title(), posting.description_text.as_str()), ("Backend Engineer", "Backend Engineer"));
        assert_eq!((posting.employment_hint, posting.location_hint, posting.source_updated_at), (None, None, None));
    }
}
