use finds_application::crawl::CrawlFailure;
use finds_domain::career::{CareerSite, SiteUrl};
use finds_domain::posting::{PostingUrl, RawPosting};
use finds_domain::text::trim;
use serde_json::Value;

use crate::fetcher::{Fetcher, parse_failure};
use crate::{html, sitemap};

pub async fn crawl(fetcher: &Fetcher, site: &CareerSite) -> Result<Vec<RawPosting>, CrawlFailure> {
    let mut postings = Vec::new();
    for url in sitemap::discover(fetcher, site.canonical_base_url.host()).await? {
        let Some(key) = posting_key(&url) else { continue };
        let page = fetcher.read_permitted(&url, "text/html").await?;
        postings.extend(parse(&page.text(), &url, key).map_err(parse_failure)?);
    }
    Ok(postings)
}

fn posting_key(url: &SiteUrl) -> Option<&str> {
    let key = url.path().strip_prefix("/o/")?;
    (!key.is_empty() && key.bytes().all(|byte| byte.is_ascii_digit())).then_some(key)
}

/// The posting on the page, or `None` when it is closed.
fn parse(page: &str, url: &SiteUrl, key: &str) -> Result<Option<RawPosting>, &'static str> {
    let data = html::next_data(&html::parse(page));
    if data.is_empty() {
        return Err("Greeting __NEXT_DATA__ is missing");
    }
    let data: Value = serde_json::from_str(&data).map_err(|_| "Greeting hydration is malformed")?;
    if !data.is_object() {
        return Err("Greeting hydration is malformed");
    }
    let opening = data
        .pointer("/props/pageProps/dehydratedState/queries")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .find_map(|query| query.pointer("/state/data/data/openingsInfo").filter(|opening| opening.is_object()))
        .ok_or("Greeting openingsInfo is missing")?;
    match html::json_text(&opening["status"]).as_deref() {
        Some("CLOSED") => return Ok(None),
        Some("OPEN") => {}
        _ => return Err("Greeting posting status is missing or unsupported"),
    }
    let title = html::json_text(&opening["title"]).unwrap_or_default();
    let title = trim(&title);
    if title.is_empty() {
        return Err("Greeting title is missing");
    }
    let detail = html::json_text(&opening["detail"]).map(|detail| html::fragment_text(&detail));
    let description = detail.filter(|detail| !detail.is_empty()).unwrap_or_else(|| title.to_owned());
    let canonical_url = PostingUrl::parse(url.as_str()).map_err(|error| error.0)?;
    let posting = RawPosting::new(key.to_owned(), title.to_owned(), description, canonical_url);
    posting.map(Some).map_err(|error| error.0)
}

#[cfg(test)]
mod tests {
    use finds_application::crawl::CrawlFailureCode;
    use finds_application::ports::SourceFetch;
    use finds_domain::career::SourceProvider;

    use super::*;
    use crate::testing::{ALLOW_ALL, Script, ok, site, sources, url};

    const SITEMAP: &str = include_str!("../tests/fixtures/greeting/sitemap.xml");
    const OPEN: &str = include_str!("../tests/fixtures/greeting/open.html");
    const CLOSED: &str = include_str!("../tests/fixtures/greeting/closed.html");

    #[tokio::test(start_paused = true)]
    async fn only_open_postings_listed_by_the_sitemap_are_returned() {
        let sitemap = SITEMAP.replace(
            "</urlset>",
            "<url><loc>https://acme.career.greetinghr.com/o/1a</loc></url>\
             <url><loc>https://acme.career.greetinghr.com/ko/o/1</loc></url></urlset>",
        );
        let script = Script::new([
            ("https://acme.career.greetinghr.com/robots.txt", ok(ALLOW_ALL)),
            ("https://acme.career.greetinghr.com/sitemap.xml", ok(&sitemap)),
            ("https://acme.career.greetinghr.com/o/101", ok(OPEN)),
            ("https://acme.career.greetinghr.com/o/102", ok(CLOSED)),
        ]);
        let site = site("https://acme.career.greetinghr.com", SourceProvider::Greeting);
        let snapshot = sources(&script).fetch(&site).await.unwrap();
        script.assert_finished();
        let [posting] = &snapshot.postings[..] else { panic!("{:?}", snapshot.postings) };
        assert_eq!((posting.external_key(), posting.title()), ("101", "Backend Engineer"));
        assert_eq!(posting.description_text, "Build & operate");
        assert_eq!(posting.canonical_url.as_str(), "https://acme.career.greetinghr.com/o/101");
    }

    #[tokio::test(start_paused = true)]
    async fn one_unreadable_page_fails_the_whole_snapshot() {
        let script = Script::new([
            ("https://acme.career.greetinghr.com/robots.txt", ok(ALLOW_ALL)),
            ("https://acme.career.greetinghr.com/sitemap.xml", ok(SITEMAP)),
            ("https://acme.career.greetinghr.com/o/101", ok("<html></html>")),
        ]);
        let site = site("https://acme.career.greetinghr.com", SourceProvider::Greeting);
        let failure = sources(&script).fetch(&site).await.unwrap_err();
        assert_eq!(failure, CrawlFailure::new(CrawlFailureCode::ParseFailed, "Greeting __NEXT_DATA__ is missing"));
    }

    #[test]
    fn incomplete_openings_are_rejected_and_an_empty_detail_falls_back_to_the_title() {
        let url = url("https://acme.career.greetinghr.com/o/101?ref=x");
        let parsed = |page: &str| parse(page, &url, "101");
        for (page, reason) in [
            ("<script id='__NEXT_DATA__'>{</script>".to_owned(), "Greeting hydration is malformed"),
            ("<script id='__NEXT_DATA__'>[]</script>".to_owned(), "Greeting hydration is malformed"),
            (OPEN.replace("openingsInfo", "other"), "Greeting openingsInfo is missing"),
            (OPEN.replace("OPEN", "DRAFT"), "Greeting posting status is missing or unsupported"),
            (OPEN.replace("\"OPEN\"", "null"), "Greeting posting status is missing or unsupported"),
            (OPEN.replace("Backend Engineer", " "), "Greeting title is missing"),
        ] {
            assert_eq!(parsed(&page), Err(reason), "{page}");
        }
        for page in [OPEN.replace("Build &amp; operate", "&nbsp;"), OPEN.replace("detail", "other")] {
            let posting = parsed(&page).unwrap().unwrap();
            assert_eq!(posting.description_text, "Backend Engineer");
            assert_eq!(posting.canonical_url.as_str(), url.as_str());
        }
    }
}
