use finds_application::crawl::CrawlFailure;
use finds_domain::career::CareerSite;
use finds_domain::posting::{PostingUrl, RawPosting};
use finds_domain::text::trim;
use finds_domain::uri::SiteHost;
use serde::Deserialize;
use serde_json::Value;

use crate::fetcher::{Fetcher, https_url, parse_failure, require_unique_keys};
use crate::html;

const INVALID_SHAPE: &str = "Flex source shape is invalid";

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct JobDescriptions {
    #[serde(default)]
    job_descriptions: Vec<JobDescription>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct JobDescription {
    #[serde(default)]
    job_description_id_hash: String,
    #[serde(default)]
    title: String,
    job_role_name: Option<String>,
    recruiting_employment_contract_type: Option<String>,
}

pub async fn crawl(fetcher: &Fetcher, site: &CareerSite) -> Result<Vec<RawPosting>, CrawlFailure> {
    let host = site.canonical_base_url.host();
    let homepage = fetcher.read_permitted(&https_url(host, ""), "text/html").await?;
    let customer_id = customer_id(&homepage.text()).map_err(parse_failure)?;
    let api_host = SiteHost::new("flex.team").map_err(|error| parse_failure(error.0))?;
    let api_path = format!("/api-public/v2/recruiting/customers/{customer_id}/sites/job-descriptions");
    let response = fetcher.read_permitted(&https_url(&api_host, &api_path), "application/json").await?;
    let postings = postings(&response.text(), host).map_err(parse_failure)?;
    require_unique_keys("Flex", postings)
}

fn customer_id(homepage: &str) -> Result<String, &'static str> {
    let data = html::next_data(&html::parse(homepage));
    if data.is_empty() {
        return Err("Flex __NEXT_DATA__ is missing");
    }
    let data: Value = serde_json::from_str(&data).map_err(|_| INVALID_SHAPE)?;
    let id = data.pointer("/props/pageProps/recruitingSiteResponse/customerIdHash").and_then(Value::as_str);
    let id = trim(id.ok_or(INVALID_SHAPE)?);
    if is_key(id) { Ok(id.to_owned()) } else { Err("Flex customer ID is invalid") }
}

fn postings(response: &str, host: &SiteHost) -> Result<Vec<RawPosting>, &'static str> {
    let response: JobDescriptions = serde_json::from_str(response).map_err(|_| INVALID_SHAPE)?;
    response
        .job_descriptions
        .into_iter()
        .filter(|job| is_key(trim(&job.job_description_id_hash)) && !trim(&job.title).is_empty())
        .map(|job| {
            let key = trim(&job.job_description_id_hash);
            let title = trim(&job.title);
            let filled =
                |value: &Option<String>| value.as_deref().map(trim).filter(|v| !v.is_empty()).map(str::to_owned);
            let contract = filled(&job.recruiting_employment_contract_type);
            let description = filled(&job.job_role_name).or(contract.clone()).unwrap_or_else(|| title.to_owned());
            let url = PostingUrl::parse(&format!("https://{host}/job-descriptions/{key}"));
            let mut posting = RawPosting::new(
                key.to_owned(),
                title.to_owned(),
                html::fragment_text(&description),
                url.map_err(|error| error.0)?,
            )
            .map_err(|error| error.0)?;
            posting.employment_hint = contract;
            Ok(posting)
        })
        .collect()
}

fn is_key(value: &str) -> bool {
    (1..=200).contains(&value.len()) && value.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
}

#[cfg(test)]
mod tests {
    use finds_application::crawl::CrawlFailureCode;
    use finds_application::ports::SourceFetch;
    use finds_domain::career::SourceProvider;
    use finds_domain::crawl::Snapshot;

    use super::*;
    use crate::testing::{ALLOW_ALL, NOW, Script, host, ok, site, sources};

    const HOMEPAGE: &str = include_str!("../tests/fixtures/flex/homepage.html");
    const JOBS: &str = include_str!("../tests/fixtures/flex/jobs.json");

    async fn fetched(homepage: &str, jobs: Option<&str>) -> Result<Snapshot, CrawlFailure> {
        const API: &str =
            "https://flex.team/api-public/v2/recruiting/customers/customer-redacted/sites/job-descriptions";
        let mut responses =
            vec![("https://acme.careers.team/robots.txt", ok(ALLOW_ALL)), ("https://acme.careers.team", ok(homepage))];
        if let Some(jobs) = jobs {
            responses.extend([("https://flex.team/robots.txt", ok(ALLOW_ALL)), (API, ok(jobs))]);
        }
        let script = Script::new(responses);
        let result = sources(&script).fetch(&site("https://acme.careers.team/ignored", SourceProvider::Flex)).await;
        script.assert_finished();
        result
    }

    #[tokio::test(start_paused = true)]
    async fn homepage_and_public_api_form_a_complete_snapshot() {
        let snapshot = fetched(HOMEPAGE, Some(JOBS)).await.unwrap();
        assert_eq!(snapshot.fetched_at, NOW.parse().unwrap());
        assert_eq!(snapshot.site_host, host("acme.careers.team"));
        let summary: Vec<_> = snapshot
            .postings
            .iter()
            .map(|p| {
                let url = p.canonical_url.as_str();
                (p.external_key(), p.title(), p.description_text.as_str(), p.employment_hint.as_deref(), url)
            })
            .collect();
        assert_eq!(
            summary,
            [
                (
                    "role-1",
                    "Backend Engineer",
                    "Platform",
                    Some("FULL_TIME"),
                    "https://acme.careers.team/job-descriptions/role-1"
                ),
                (
                    "role-2",
                    "Product Designer",
                    "CONTRACT",
                    Some("CONTRACT"),
                    "https://acme.careers.team/job-descriptions/role-2"
                ),
            ]
        );
    }

    #[test]
    fn unusable_jobs_are_skipped_and_missing_fields_fall_back_to_the_title() {
        let jobs = r#"{"jobDescriptions":[
            {"jobDescriptionIdHash":" a ","title":" <Dev> ","jobRoleName":" ","recruitingEmploymentContractType":""},
            {"jobDescriptionIdHash":"b/c","title":"Bad key"}, {"jobDescriptionIdHash":"d","title":" "}, {}]}"#;
        let postings = postings(jobs, &host("acme.careers.team")).unwrap();
        assert_eq!(postings.len(), 1);
        assert_eq!((postings[0].external_key(), postings[0].title()), ("a", "<Dev>"));
        assert_eq!((postings[0].description_text.as_str(), &postings[0].employment_hint), ("", &None));
    }

    #[tokio::test(start_paused = true)]
    async fn unexpected_shapes_and_duplicate_keys_fail_without_quoting_the_source() {
        use CrawlFailureCode::*;
        let page = |data: &str| format!("<script id='__NEXT_DATA__'>{data}</script>");
        let invalid_id = HOMEPAGE.replace("customer-redacted", "../secret");
        let duplicate = r#"{"jobDescriptions":[{"jobDescriptionIdHash":"one","title":"A"},
            {"jobDescriptionIdHash":"dup","title":"B"},{"jobDescriptionIdHash":"dup","title":"C"}]}"#;
        for (homepage, jobs, code, message) in [
            ("<html></html>", None, ParseFailed, "Flex __NEXT_DATA__ is missing"),
            (page("secret").as_str(), None, ParseFailed, INVALID_SHAPE),
            (page("{}").as_str(), None, ParseFailed, INVALID_SHAPE),
            (invalid_id.as_str(), None, ParseFailed, "Flex customer ID is invalid"),
            (HOMEPAGE, Some("secret"), ParseFailed, INVALID_SHAPE),
            (HOMEPAGE, Some(r#"{"jobDescriptions":[{"title":null}]}"#), ParseFailed, INVALID_SHAPE),
            (HOMEPAGE, Some(duplicate), DuplicateExternalKey, "Duplicate Flex key dup"),
        ] {
            assert_eq!(fetched(homepage, jobs).await, Err(CrawlFailure::new(code, message)));
        }
        assert!(fetched(HOMEPAGE, Some("{}")).await.unwrap().postings.is_empty());
    }
}
