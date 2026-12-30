//! The queries the frontend really sends, taken from its compiled Relay artifacts.

use serde_json::{Map, Value, json};
use uuid::Uuid;

use adapter_graphql::NodeId;
use finds_application::crawl::CrawlRunId;
use finds_domain::career::CareerSiteId;
use finds_domain::posting::JobPostingId;

use super::support::*;

const TIME: &str = "2026-09-22T00:00:00Z";

fn query_text(operation: &str) -> String {
    let directory = concat!(env!("CARGO_MANIFEST_DIR"), "/../../frontend/src/__generated__");
    let artifact = std::fs::read_to_string(format!("{directory}/{operation}.graphql.ts")).unwrap();
    let line = artifact.lines().find_map(|line| line.trim().strip_prefix("\"text\": ")).unwrap();
    serde_json::from_str(line.trim_end_matches(',')).unwrap()
}

fn site_id(id: i64) -> String {
    NodeId::CareerSite(CareerSiteId::new(id).unwrap()).encode()
}

fn posting_id(id: i64) -> String {
    NodeId::JobPosting(JobPostingId::new(id).unwrap()).encode()
}

fn ids(connection: &Value) -> Vec<String> {
    let edges = connection["edges"].as_array().unwrap();
    edges.iter().map(|edge| edge["node"]["id"].as_str().unwrap().to_owned()).collect()
}

/// The object with some members added or replaced.
fn with(base: &Value, changes: Value) -> Value {
    let mut merged: Map<_, _> = base.as_object().unwrap().clone();
    merged.extend(changes.as_object().unwrap().clone());
    merged.into()
}

impl Browser {
    async fn relay_response(&mut self, operation: &str, variables: Value) -> Value {
        let body = json!({ "query": query_text(operation), "operationName": operation, "variables": variables });
        let reply = self.post("/graphql", &body).await;
        assert_eq!((reply.status.as_u16(), reply.header("cache-control")), (200, "no-store"));
        reply.json()
    }

    async fn relay(&mut self, operation: &str, variables: Value) -> Value {
        let mut response = self.relay_response(operation, variables).await;
        assert!(response.get("errors").is_none(), "{operation}: {response}");
        response["data"].take()
    }

    async fn relay_error(&mut self, operation: &str, variables: Value) -> String {
        let response = self.relay_response(operation, variables).await;
        response["errors"][0]["extensions"]["code"].as_str().unwrap().to_owned()
    }
}

struct Seeded {
    server: Server,
    sites: Vec<i64>,
    /// Three open postings of each site, then a closed one of the first site.
    postings: Vec<i64>,
}

impl Seeded {
    async fn new() -> Self {
        let server = Server::start().await;
        let mut sites = Vec::new();
        for n in 1..=2 {
            let insert = format!(
                "INSERT INTO career_sites (canonical_base_url, host, provider, display_name)
                 VALUES ('https://relay{n}.example', 'relay{n}.example', 'FLEX', 'Relay {n}') RETURNING id"
            );
            sites.push(server.scalar(insert).await);
        }
        let mut seeded = Self { server, sites, postings: Vec::new() };
        for site in seeded.sites.clone() {
            for n in 0..3 {
                let id = seeded.posting(site, &format!("job-{n}"), true).await;
                seeded.postings.push(id);
            }
        }
        let closed = seeded.posting(seeded.sites[0], "closed", false).await;
        seeded.postings.push(closed);
        seeded
    }

    async fn posting(&self, site: i64, key: &str, open: bool) -> i64 {
        let (status, closed_at) = if open { ("OPEN", "NULL".to_owned()) } else { ("CLOSED", format!("'{TIME}'")) };
        self.server
            .scalar(format!(
                "WITH posting AS (
                   INSERT INTO job_postings (career_site_id, external_key, title, description_text, canonical_url,
                     content_hash, status, first_seen_at, last_seen_at, updated_at, closed_at, taxonomy_version,
                     role_category, employment_type, remote_policy, location_display_name, location_search_value)
                   VALUES ({site}, '{key}', 'Backend engineer', 'Kotlin required. Java preferred.',
                     'https://relay.example/{site}/{key}', repeat('a', 64), '{status}', '{TIME}', '{TIME}', '{TIME}',
                     {closed_at}, 1, 'BACKEND', 'FULL_TIME', 'REMOTE', '서울', 'seoul') RETURNING id
                 ), skills AS (
                   INSERT INTO posting_skills (job_posting_id, skill, canonical_slug, mention_text, requirement_level)
                   SELECT id, slug, slug, slug, level
                   FROM posting, (VALUES ('kotlin', 'REQUIRED'), ('java', 'PREFERRED')) mention(slug, level)
                 )
                 SELECT id FROM posting"
            ))
            .await
    }

    async fn slug(&self, site: i64) -> String {
        self.server.scalar(format!("SELECT slug FROM career_sites WHERE id = {site}")).await
    }
}

#[tokio::test]
async fn details_directories_and_nodes_show_the_same_records() {
    let seeded = Seeded::new().await;
    let mut browser = seeded.server.browser().await;
    let id = posting_id(seeded.postings[0]);
    let site = site_id(seeded.sites[0]);

    let detail = browser.relay("DiscoveryOperationsJobQuery", json!({ "id": id })).await["jobPosting"].take();
    assert_eq!(detail["id"], json!(id));
    assert_eq!(detail["descriptionText"], "Kotlin required. Java preferred.");
    assert_eq!(detail["classification"]["role"]["value"], "BACKEND");
    assert_eq!(detail["classification"]["location"]["searchValue"], "seoul");
    assert_eq!(detail["careerSite"]["id"], json!(site));
    let node = browser.relay("DiscoveryOperationsJobRefetchQuery", json!({ "id": id })).await["node"].take();
    assert_eq!((&node["id"], &node["classification"]), (&detail["id"], &detail["classification"]));
    assert_eq!(browser.relay_error("DiscoveryOperationsJobQuery", json!({ "id": site })).await, "INVALID_INPUT");

    let variables = json!({ "first": 1, "orderBy": "ID_ASC" });
    let companies = &browser.relay("DiscoveryOperationsCompaniesQuery", variables).await["careerSites"];
    assert_eq!((ids(companies), &companies["totalCount"]), (vec![site], &json!(2)));
    let variables = json!({ "query": "kotlin", "orderBy": "SLUG_ASC" });
    let skills = &browser.relay("DiscoveryOperationsSkillsQuery", variables).await["skills"];
    assert_eq!((skills["edges"].as_array().unwrap().len(), &skills["edges"][0]["node"]["slug"]), (1, &json!("kotlin")));
}

#[tokio::test]
async fn job_pages_keep_every_original_row_when_another_is_inserted() {
    let filtered = json!({ "all": [
        { "hasStatus": "OPEN" }, { "hasSkill": { "slug": "kotlin", "level": "REQUIRED" } }, { "hasRole": "BACKEND" },
        { "hasEmployment": "FULL_TIME" }, { "hasRemotePolicy": "REMOTE" }, { "atLocation": "seoul" },
        { "not": { "hasSkill": { "slug": "java", "level": "REQUIRED" } } },
    ] });
    for (filter, count) in [(json!({ "all": [] }), 7), (filtered, 6)] {
        let seeded = Seeded::new().await;
        let mut browser = seeded.server.browser().await;
        let expected: Vec<_> = seeded.postings[..count].iter().rev().map(|id| posting_id(*id)).collect();
        let variables = json!({ "filter": filter, "orderBy": "UPDATED_DESC", "first": 2 });
        let mut page = browser.relay("DiscoveryOperationsJobsQuery", variables.clone()).await["jobPostings"].take();
        assert_eq!(page["totalCount"], json!(count));
        assert_eq!(page["pageInfo"]["hasPreviousPage"], false);
        let first_cursor = page["pageInfo"]["endCursor"].clone();
        let inserted = seeded.posting(seeded.sites[1], "concurrent", true).await;

        let mut seen = ids(&page);
        while page["pageInfo"]["hasNextPage"] == true {
            let next = with(&variables, json!({ "after": page["pageInfo"]["endCursor"] }));
            page = browser.relay("DiscoveryOperationsJobsQuery", next).await["jobPostings"].take();
            assert_eq!((&page["error"], &page["totalCount"]), (&Value::Null, &json!(count + 1)));
            assert_eq!(page["pageInfo"]["hasPreviousPage"], true);
            seen.extend(ids(&page));
            assert!(seen.len() <= expected.len());
        }
        assert_eq!(seen, expected);

        let fresh = browser.relay("DiscoveryOperationsJobsQuery", variables.clone()).await;
        assert_eq!(ids(&fresh["jobPostings"])[0], posting_id(inserted));
        let other = with(&variables, json!({ "filter": { "hasStatus": "CLOSED" }, "after": first_cursor }));
        let other = browser.relay("DiscoveryOperationsJobsQuery", other).await;
        assert_eq!(other["jobPostings"]["error"]["code"], "INVALID_CURSOR");
    }
}

#[tokio::test]
async fn unusable_job_filters_are_typed_empty_pages() {
    let seeded = Seeded::new().await;
    let mut browser = seeded.server.browser().await;
    for (filter, code) in [
        (json!({ "hasStatus": "OPEN", "hasRole": "BACKEND" }), "INVALID_FILTER"),
        (json!({ "hasSkill": { "slug": "unknown-relay-skill" } }), "UNKNOWN_SKILL"),
        (json!({ "updatedAfter": "+300000-01-01T00:00:00Z" }), "INVALID_FILTER"),
    ] {
        let page = browser.relay("DiscoveryOperationsJobsQuery", json!({ "filter": filter })).await;
        let page = &page["jobPostings"];
        assert_eq!((&page["error"]["code"], &page["totalCount"], ids(page)), (&json!(code), &json!(0), vec![]));
        let info = &page["pageInfo"];
        assert_eq!((&info["hasNextPage"], &info["startCursor"]), (&json!(false), &Value::Null));
    }
}

#[tokio::test]
async fn company_and_skill_relationships_page_independently() {
    let seeded = Seeded::new().await;
    let mut browser = seeded.server.browser().await;
    let newest = |postings: &[i64]| postings.iter().rev().map(|id| posting_id(*id)).collect::<Vec<_>>();
    let variables = json!({ "slug": seeded.slug(seeded.sites[0]).await, "first": 2, "orderBy": "UPDATED_DESC" });
    let company = &browser.relay("DiscoveryOperationsCompanyQuery", variables).await["careerSite"];
    assert_eq!(company["openPostings"]["totalCount"], 3);
    assert_eq!(ids(&company["openPostings"]), newest(&seeded.postings[1..3]));

    let variables = json!({ "slug": "kotlin", "first": 2, "companiesFirst": 1, "relatedFirst": 1,
        "postingsOrder": "UPDATED_DESC", "companiesOrder": "ID_ASC", "relatedOrder": "SLUG_ASC" });
    let skill = browser.relay("DiscoveryOperationsSkillQuery", variables.clone()).await["skill"].take();
    assert_eq!((&skill["companies"]["totalCount"], &skill["openPostings"]["totalCount"]), (&json!(2), &json!(6)));
    let counts = &skill["requirementCounts"];
    assert_eq!((&counts["required"], &counts["preferred"]), (&json!(6), &json!(0)));
    assert_eq!(skill["relatedSkills"]["edges"][0]["node"]["slug"], "java");
    assert_eq!(ids(&skill["companies"]), [site_id(seeded.sites[0])]);

    let cursors = json!({ "companiesAfter": skill["companies"]["pageInfo"]["endCursor"],
        "after": skill["openPostings"]["pageInfo"]["endCursor"],
        "relatedAfter": skill["relatedSkills"]["pageInfo"]["endCursor"] });
    let next = &browser.relay("DiscoveryOperationsSkillQuery", with(&variables, cursors)).await["skill"];
    assert_eq!(ids(&next["companies"]), [site_id(seeded.sites[1])]);
    assert_eq!(ids(&next["openPostings"]), newest(&seeded.postings[2..4]));
    assert_eq!(next["relatedSkills"]["edges"], json!([]));
    assert_eq!(next["relatedSkills"]["pageInfo"]["hasPreviousPage"], true);
}

#[tokio::test]
async fn viewers_never_see_each_other() {
    let server = Server::start().await;
    let (mut first, _) = server.sign_in(&new_email()).await;
    let (mut second, _) = server.sign_in(&new_email()).await;
    let mut anonymous = server.browser().await;
    assert_eq!(anonymous.relay("AccountOperationsViewerQuery", json!({})).await["viewer"], Value::Null);
    let mut viewers = Vec::new();
    for browser in [&mut first, &mut second] {
        let viewer = browser.relay("AccountOperationsViewerQuery", json!({})).await["viewer"].take();
        assert_eq!(viewer["user"]["id"], json!(browser.global_id().await));
        assert_eq!((&viewer["passkeys"]["totalCount"], &viewer["sessions"]["totalCount"]), (&json!(1), &json!(1)));
        assert_eq!(viewer["sessions"]["edges"][0]["node"]["current"], true);
        let id = json!({ "id": viewer["user"]["id"] });
        let node = &browser.relay("AccountOperationsUserRefetchQuery", id).await["node"];
        assert_eq!((&node["id"], &node["roles"]), (&viewer["user"]["id"], &viewer["user"]["roles"]));
        viewers.push(viewer);
    }
    assert_ne!(ids(&viewers[0]["passkeys"]), ids(&viewers[1]["passkeys"]));
    assert_ne!(ids(&viewers[0]["sessions"]), ids(&viewers[1]["sessions"]));
    assert_eq!(anonymous.relay("AccountOperationsViewerQuery", json!({})).await["viewer"], Value::Null);
    let user = json!({ "id": viewers[0]["user"]["id"] });
    assert_eq!(second.relay_error("AccountOperationsUserRefetchQuery", user).await, "FORBIDDEN");

    let input = json!({ "expectedUserId": viewers[0]["user"]["id"], "passkeyId": ids(&viewers[0]["passkeys"])[0],
        "label": "Relay laptop", "idempotencyKey": Uuid::new_v4().to_string(), "clientMutationId": "first" });
    for (changes, id) in [(json!({}), "first"), (json!({ "clientMutationId": "retry" }), "retry")] {
        let variables = json!({ "input": with(&input, changes) });
        let renamed = &first.relay("AccountOperationsRenameMutation", variables).await["renamePasskey"];
        assert_eq!((&renamed["outcome"], &renamed["clientMutationId"]), (&json!("CHANGED"), &json!(id)));
    }
    let variables = json!({ "input": with(&input, json!({ "label": "Conflict" })) });
    let conflict = &first.relay("AccountOperationsRenameMutation", variables).await["renamePasskey"];
    assert_eq!(conflict["error"]["code"], "IDEMPOTENCY_CONFLICT");
    for (browser, label) in [(&mut first, "Relay laptop"), (&mut second, "My key")] {
        let viewer = browser.relay("AccountOperationsViewerQuery", json!({})).await;
        assert_eq!(viewer["viewer"]["passkeys"]["edges"][0]["node"]["label"], label);
    }
    assert_eq!(server.count("audit_events WHERE action = 'passkey.renamed'").await, 1);
}

#[tokio::test]
async fn administration_is_closed_to_everyone_else() {
    let seeded = Seeded::new().await;
    let server = &seeded.server;
    let (mut admin, _) = server.sign_in(ADMIN).await;
    let (mut ordinary, _) = server.sign_in(&new_email()).await;
    let mut anonymous = server.browser().await;
    let run: i64 = server
        .scalar(format!(
            "INSERT INTO crawl_runs (career_site_id, started_at, finished_at, outcome, fetched_count)
             VALUES ({}, '{TIME}', '{TIME}', 'SUCCESS', 7) RETURNING id",
            seeded.sites[0]
        ))
        .await;
    let run = NodeId::CrawlRun(CrawlRunId::new(run).unwrap()).encode();
    let slug = seeded.slug(seeded.sites[0]).await;
    let audit = json!({ "filter": { "actorUserId": admin.global_id().await } });
    let requests = [
        ("AdminOperationsHistoryQuery", json!({ "slug": slug })),
        ("AdminOperationsStatusesQuery", json!({})),
        ("AdminOperationsAuditQuery", audit.clone()),
        ("AdminOperationsCrawlRefetchQuery", json!({ "id": run })),
    ];
    let register = json!({ "input": { "url": "https://relay-new.example", "displayName": "Relay",
        "idempotencyKey": Uuid::new_v4().to_string(), "clientMutationId": "relay-command" } });

    let history = &admin.relay(requests[0].0, requests[0].1.clone()).await["careerSite"]["crawlHistory"];
    assert_eq!(ids(history), [run.clone()]);
    assert_eq!(history["edges"][0]["node"]["counts"]["fetched"], 7);
    assert_eq!(admin.relay(requests[3].0, requests[3].1.clone()).await["node"]["id"], json!(run));
    let statuses = admin.relay("AdminOperationsStatusesQuery", json!({})).await;
    let statuses = statuses["crawlStatuses"]["edges"].as_array().unwrap();
    let run_of = |site: i64| {
        let mut nodes = statuses.iter().map(|edge| &edge["node"]);
        nodes.find(|node| node["careerSiteId"] == json!(site_id(site))).unwrap()["runId"].clone()
    };
    assert_eq!([run_of(seeded.sites[0]), run_of(seeded.sites[1])], [json!(run), Value::Null]);

    let invalid = with(&register["input"], json!({ "url": "not-a-url" }));
    let invalid = &admin.relay("AdminOperationsRegisterMutation", json!({ "input": invalid })).await;
    let invalid = &invalid["registerCareerSite"];
    assert_eq!(
        (&invalid["error"]["code"], &invalid["clientMutationId"]),
        (&json!("INVALID_URL"), &json!("relay-command"))
    );
    let trigger = json!({ "input": { "careerSiteId": site_id(i64::MAX), "clientMutationId": "relay-command",
        "idempotencyKey": Uuid::new_v4().to_string() } });
    let missing = &admin.relay("AdminOperationsTriggerMutation", trigger.clone()).await["triggerCrawl"];
    assert_eq!((&missing["outcome"], &missing["clientMutationId"]), (&json!("NOT_FOUND"), &json!("relay-command")));

    let events = admin.relay("AdminOperationsAuditQuery", audit).await["auditEvents"].take();
    let event = json!({ "id": ids(&events)[0] });
    let node = admin.relay("AdminOperationsAuditRefetchQuery", event.clone()).await["node"].take();
    assert_eq!(node["id"], event["id"]);

    for browser in [&mut anonymous, &mut ordinary] {
        for (operation, variables) in &requests {
            assert_eq!(browser.relay_error(operation, variables.clone()).await, "FORBIDDEN", "{operation}");
        }
        assert_eq!(browser.relay_error("AdminOperationsAuditRefetchQuery", event.clone()).await, "FORBIDDEN");
    }
    let denied = &ordinary.relay("AdminOperationsRegisterMutation", register).await["registerCareerSite"];
    assert_eq!(denied["error"]["code"], "FORBIDDEN");
    let denied = &ordinary.relay("AdminOperationsTriggerMutation", trigger).await["triggerCrawl"];
    assert_eq!(denied["error"]["code"], "FORBIDDEN");
    let company = &anonymous.relay("DiscoveryOperationsCompanyQuery", json!({ "slug": slug })).await["careerSite"];
    assert_eq!(company["crawlSummary"]["outcome"], "SUCCESS");
}

#[tokio::test]
async fn account_mutations_return_typed_outcomes_and_client_mutation_ids() {
    let server = Server::start().await;
    let (mut browser, _) = server.sign_in(&new_email()).await;
    let viewer = browser.relay("AccountOperationsViewerQuery", json!({})).await["viewer"].take();
    let base = json!({ "expectedUserId": viewer["user"]["id"], "clientMutationId": "relay-command",
        "idempotencyKey": Uuid::new_v4().to_string() });

    let last = with(&base, json!({ "passkeyId": ids(&viewer["passkeys"])[0] }));
    let last = &browser.relay("AccountOperationsRemoveMutation", json!({ "input": last })).await["removePasskey"];
    assert_eq!(
        (&last["error"]["code"], &last["clientMutationId"]),
        (&json!("LAST_CREDENTIAL"), &json!("relay-command"))
    );
    for (outcome, secret) in [("ROTATED", true), ("ALREADY_ROTATED", false)] {
        let rotated = &browser.relay("AccountOperationsRotateMutation", json!({ "input": base })).await;
        let rotated = &rotated["rotateRecoveryCode"];
        assert_eq!((&rotated["outcome"], rotated["recoveryCode"].is_string()), (&json!(outcome), secret));
        assert_eq!(rotated["clientMutationId"], "relay-command");
    }
    let others = &browser.relay("AccountOperationsRevokeOthersMutation", json!({ "input": base })).await;
    assert_eq!(others["revokeOtherSessions"]["outcome"], "UNCHANGED");
    let current = with(&base, json!({ "sessionId": ids(&viewer["sessions"])[0] }));
    let signed_out = &browser.relay("AccountOperationsRevokeMutation", json!({ "input": current })).await;
    let signed_out = &signed_out["revokeSession"];
    assert_eq!(
        (&signed_out["outcome"], &signed_out["clientMutationId"]),
        (&json!("SIGNED_OUT"), &json!("relay-command"))
    );
    assert_eq!(browser.relay("AccountOperationsViewerQuery", json!({})).await["viewer"], Value::Null);
}
