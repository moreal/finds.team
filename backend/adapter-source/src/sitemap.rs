use std::collections::{HashSet, VecDeque};

use finds_application::crawl::{CrawlFailure, CrawlFailureCode};
use finds_domain::career::SiteUrl;
use finds_domain::text::{is_blank, trim};
use finds_domain::uri::{SiteHost, percent_decode};
use xml::common::Position;
use xml::reader::{EventReader, ParserConfig, XmlEvent};

use crate::fetcher::{Fetcher, https_url, parse_failure};
use crate::robots::path_and_query;

#[derive(Debug, PartialEq, Eq)]
enum Sitemap {
    Urls(Vec<String>),
    Index(Vec<String>),
}

/// Every distinct URL of `host` listed by its sitemaps, in document order. A sitemap that cannot be
/// read fails the whole discovery, because a partial list would close live postings.
pub async fn discover(fetcher: &Fetcher, host: &SiteHost) -> Result<Vec<SiteUrl>, CrawlFailure> {
    let config = &fetcher.config;
    let robots = fetcher.robots(host).await?;
    let mut roots = robots.sitemaps(host);
    let conventional = https_url(host, "/sitemap.xml");
    if roots.is_empty() {
        if !robots.allows(&path_and_query(&conventional)) {
            let message = "robots.txt denied the conventional sitemap";
            return Err(CrawlFailure::new(CrawlFailureCode::RobotsDenied, message));
        }
        roots.push(conventional);
    }

    let mut queue: VecDeque<_> = roots.into_iter().map(|root| (root, 1)).collect();
    let mut visited = HashSet::new();
    let mut listed = HashSet::new();
    let mut urls = Vec::new();
    let mut total_bytes = 0;
    while let Some((document, depth)) = queue.pop_front() {
        if !visited.insert(document.clone()) {
            continue;
        }
        if visited.len() > config.sitemap_maximum_documents {
            return Err(parse_failure("Sitemap document limit exceeded"));
        }
        let body = read(fetcher, &document).await?;
        total_bytes += body.len();
        if total_bytes > config.sitemap_maximum_total_bytes {
            return Err(parse_failure("Sitemap byte limit exceeded"));
        }
        let own_urls = |locations: Vec<String>| {
            locations.into_iter().filter_map(|url| SiteUrl::parse(&url).ok()).filter(|url| url.host() == host)
        };
        match parse(&body).map_err(|reason| parse_failure(&reason))? {
            Sitemap::Urls(locations) => {
                for url in own_urls(locations) {
                    if listed.insert(url.clone()) {
                        urls.push(url);
                    }
                    if urls.len() > config.sitemap_maximum_urls {
                        return Err(parse_failure("Sitemap URL limit exceeded"));
                    }
                }
            }
            Sitemap::Index(_) if depth >= config.sitemap_maximum_depth => {
                return Err(parse_failure("Sitemap nesting limit exceeded"));
            }
            Sitemap::Index(locations) => queue.extend(own_urls(locations).map(|url| (url, depth + 1))),
        }
    }
    Ok(urls)
}

async fn read(fetcher: &Fetcher, url: &SiteUrl) -> Result<Vec<u8>, CrawlFailure> {
    if !fetcher.robots(url.host()).await?.allows(&path_and_query(url)) {
        let message = format!("robots.txt denied sitemap {}", percent_decode(url.path()));
        return Err(CrawlFailure::new(CrawlFailureCode::RobotsDenied, message));
    }
    let fetch_failed = |message: String| CrawlFailure::new(CrawlFailureCode::SourceFetchFailed, message);
    let page =
        fetcher.web.get(url, "application/xml,text/xml").await.map_err(|failure| fetch_failed(failure.to_string()))?;
    if !page.is_success() {
        return Err(fetch_failed(format!("Sitemap returned HTTP {}", page.status)));
    }
    Ok(page.body)
}

fn parse(document: &[u8]) -> Result<Sitemap, String> {
    let mut reader = ParserConfig::new()
        .whitespace_to_characters(true)
        .cdata_to_characters(true)
        .allow_multiple_root_elements(false)
        .create_reader(document);
    let mut entry_name = "";
    let mut in_entry = false;
    let mut location = None;
    let mut locations = Vec::new();
    loop {
        match next(&mut reader)? {
            XmlEvent::Doctype { .. } => return Err("DOCTYPE is not allowed in sitemap XML".into()),
            XmlEvent::StartElement { name, .. } => {
                let name = name.local_name.to_lowercase();
                if entry_name.is_empty() {
                    entry_name = match name.as_str() {
                        "urlset" => "url",
                        "sitemapindex" => "sitemap",
                        _ => return Err(format!("Unsupported sitemap root: {name}")),
                    };
                } else if !in_entry && name == entry_name {
                    in_entry = true;
                    location = None;
                } else if in_entry && name == "loc" {
                    location = Some(element_text(&mut reader)?);
                }
            }
            XmlEvent::EndElement { name } if in_entry && name.local_name.to_lowercase() == entry_name => {
                let location = location.take().ok_or("Sitemap entry is missing loc")?;
                if is_blank(&location) {
                    return Err("Sitemap location must not be blank".into());
                }
                locations.push(location);
                in_entry = false;
            }
            XmlEvent::EndDocument if entry_name == "url" => return Ok(Sitemap::Urls(locations)),
            XmlEvent::EndDocument => return Ok(Sitemap::Index(locations)),
            _ => {}
        }
    }
}

fn element_text(reader: &mut EventReader<&[u8]>) -> Result<String, String> {
    let mut text = String::new();
    loop {
        match next(reader)? {
            XmlEvent::Characters(characters) => text.push_str(&characters),
            XmlEvent::EndElement { .. } => return Ok(trim(&text).to_owned()),
            XmlEvent::StartElement { .. } => return Err(malformed(reader.position())),
            _ => {}
        }
    }
}

fn next(reader: &mut EventReader<&[u8]>) -> Result<XmlEvent, String> {
    reader.next().map_err(|error| malformed(error.position()))
}

fn malformed(position: xml::common::TextPosition) -> String {
    format!("Malformed sitemap XML at line {}, column {}", position.row + 1, position.column + 1)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::SourceConfig;
    use crate::testing::{ALLOW_ALL, Script, Scripted, host, ok, status, timeout, url};

    fn locations(urls: &[&str]) -> Vec<String> {
        urls.iter().map(|url| (*url).to_owned()).collect()
    }

    #[test]
    fn url_sets_and_indexes_are_read_with_or_without_namespaces() {
        let urls = "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
            <urlset xmlns=\"http://www.sitemaps.org/schemas/sitemap/0.9\">\n\
              <url><loc> https://jobs.example/a?x=1&amp;y=&#50; </loc><lastmod>2026-09-20</lastmod></url>\n\
              <!-- comment --><url><priority>1</priority><loc><![CDATA[https://jobs.example/b]]></loc></url>\n\
            </urlset>\n";
        assert_eq!(
            parse(urls.as_bytes()),
            Ok(Sitemap::Urls(locations(&["https://jobs.example/a?x=1&y=2", "https://jobs.example/b"])))
        );
        let index = "\u{feff}<s:SitemapIndex xmlns:s='urn:s'><s:sitemap><s:loc>https://jobs.example/one.xml</s:loc>\
            </s:sitemap><s:other><s:loc>ignored</s:loc></s:other></s:SitemapIndex>";
        assert_eq!(parse(index.as_bytes()), Ok(Sitemap::Index(locations(&["https://jobs.example/one.xml"]))));
        assert_eq!(parse(b"<urlset/>"), Ok(Sitemap::Urls(vec![])));
    }

    #[test]
    fn malformed_unsupported_and_doctype_documents_are_rejected() {
        for (document, reason) in [
            ("<urlset><url></url></urlset>", "Sitemap entry is missing loc"),
            ("<urlset><url><loc> </loc></url></urlset>", "Sitemap location must not be blank"),
            ("<html><br></html>", "Unsupported sitemap root: html"),
            (
                "<!DOCTYPE urlset [<!ENTITY xxe SYSTEM 'file:///etc/passwd'>]><urlset></urlset>",
                "DOCTYPE is not allowed in sitemap XML",
            ),
            ("<!DOCTYPE html><html><br></html>", "DOCTYPE is not allowed in sitemap XML"),
        ] {
            assert_eq!(parse(document.as_bytes()), Err(reason.to_owned()), "{document}");
        }
        for document in [
            "",
            "secret",
            "<urlset>",
            "<urlset></urlse>",
            "<urlset/>secret",
            "<urlset/><urlset/>",
            "<urlset><url><loc>https://jobs.example/<b>secret</b></loc></url></urlset>",
            "<urlset><url><loc>&secret;</loc></url></urlset>",
            "<urlset><image:image/></urlset>",
            "<urlset a='1' a='2'/>",
        ] {
            let reason = parse(document.as_bytes()).unwrap_err();
            assert!(reason.starts_with("Malformed sitemap XML at line 1, column "), "{document}: {reason}");
        }
    }

    async fn discovered(config: SourceConfig, responses: Vec<(&str, Scripted)>) -> Result<Vec<SiteUrl>, CrawlFailure> {
        let script = Script::new(responses);
        let result = discover(&Fetcher::new(script.clone(), config), &host("jobs.example")).await;
        script.assert_finished();
        result
    }

    fn index(url: &str) -> Scripted {
        ok(&format!("<sitemapindex><sitemap><loc>{url}</loc></sitemap></sitemapindex>"))
    }

    const ROBOTS: &str = "https://jobs.example/robots.txt";
    const CONVENTIONAL: &str = "https://jobs.example/sitemap.xml";

    #[tokio::test(start_paused = true)]
    async fn advertised_indexes_are_followed_once_and_foreign_urls_are_dropped() {
        let urls = discovered(
            SourceConfig::default(),
            vec![
                (ROBOTS, ok("user-agent: *\ndisallow: /sitemap.xml\nsitemap: https://jobs.example/root.xml")),
                (
                    "https://jobs.example/root.xml",
                    ok("<sitemapindex><sitemap><loc>https://jobs.example/jobs.xml</loc></sitemap>\
                        <sitemap><loc>https://foreign.example/jobs.xml</loc></sitemap>\
                        <sitemap><loc>https://jobs.example/root.xml</loc></sitemap></sitemapindex>"),
                ),
                (
                    "https://jobs.example/jobs.xml",
                    ok("<urlset><url><loc>https://jobs.example/o/2</loc><lastmod>2026-09-20</lastmod></url>\
                        <url><loc>https://jobs.example/o/1</loc></url><url><loc>https://jobs.example/o/2/</loc></url>\
                        <url><loc>https://foreign.example/o/3</loc></url><url><loc>/o/4</loc></url></urlset>"),
                ),
            ],
        )
        .await;
        assert_eq!(urls, Ok(vec![url("https://jobs.example/o/2"), url("https://jobs.example/o/1")]));
    }

    #[tokio::test(start_paused = true)]
    async fn unreadable_sitemaps_fail_instead_of_yielding_a_partial_list() {
        use CrawlFailureCode::*;
        for (responses, code, message) in [
            (vec![(ROBOTS, timeout("slow"))], RobotsUnavailable, "slow"),
            (
                vec![(ROBOTS, ok("user-agent: *\ndisallow: /sitemap.xml"))],
                RobotsDenied,
                "robots.txt denied the conventional sitemap",
            ),
            (
                vec![
                    (ROBOTS, ok("user-agent: *\ndisallow: /private")),
                    (CONVENTIONAL, index("https://jobs.example/private.xml?x=1")),
                ],
                RobotsDenied,
                "robots.txt denied sitemap /private.xml",
            ),
            (vec![(ROBOTS, ok(ALLOW_ALL)), (CONVENTIONAL, timeout("slow"))], SourceFetchFailed, "slow"),
            (
                vec![(ROBOTS, ok(ALLOW_ALL)), (CONVENTIONAL, status(404, ""))],
                SourceFetchFailed,
                "Sitemap returned HTTP 404",
            ),
            (
                vec![(ROBOTS, ok(ALLOW_ALL)), (CONVENTIONAL, ok("<html/>"))],
                ParseFailed,
                "Unsupported sitemap root: html",
            ),
        ] {
            let result = discovered(SourceConfig::default(), responses).await;
            assert_eq!(result, Err(CrawlFailure::new(code, message)));
        }
    }

    #[tokio::test(start_paused = true)]
    async fn nesting_document_url_and_byte_limits_fail_the_discovery() {
        let defaults = SourceConfig::default;
        let two_urls = "<urlset><url><loc>https://jobs.example/1</loc></url>\
            <url><loc>https://jobs.example/2</loc></url></urlset>";
        for (config, sitemap, message) in [
            (
                SourceConfig { sitemap_maximum_depth: 1, ..defaults() },
                index("https://jobs.example/deeper.xml"),
                "Sitemap nesting limit exceeded",
            ),
            (
                SourceConfig { sitemap_maximum_documents: 1, ..defaults() },
                index("https://jobs.example/deeper.xml"),
                "Sitemap document limit exceeded",
            ),
            (SourceConfig { sitemap_maximum_urls: 1, ..defaults() }, ok(two_urls), "Sitemap URL limit exceeded"),
            (
                SourceConfig { sitemap_maximum_total_bytes: two_urls.len() - 1, ..defaults() },
                ok(two_urls),
                "Sitemap byte limit exceeded",
            ),
        ] {
            let result = discovered(config, vec![(ROBOTS, ok(ALLOW_ALL)), (CONVENTIONAL, sitemap)]).await;
            assert_eq!(result, Err(parse_failure(message)));
        }
        let exact = SourceConfig {
            sitemap_maximum_urls: 2,
            sitemap_maximum_total_bytes: two_urls.len(),
            sitemap_maximum_documents: 1,
            sitemap_maximum_depth: 1,
            ..defaults()
        };
        let urls = discovered(exact, vec![(ROBOTS, ok(ALLOW_ALL)), (CONVENTIONAL, ok(two_urls))]).await;
        assert_eq!(urls.unwrap().len(), 2);
    }
}
