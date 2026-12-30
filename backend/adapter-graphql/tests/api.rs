mod support;

use std::sync::Arc;
use std::sync::atomic::Ordering;

use adapter_graphql::{GraphqlRequest, ManagedKind, NodeId, encode_management_id};
use finds_application::audit::{AuditFilter, SecurityEventAction};
use finds_application::testing::RecordingSecurityEvents;
use finds_domain::identity::UserId;
use serde_json::{Value, json};
use support::*;
use uuid::Uuid;

const KEY: &str = "c6c5b651-4c67-4c17-aa5c-6476f3a1c111";

fn site_node(id: i64) -> String {
    NodeId::CareerSite(site_id(id)).encode()
}

fn user_node() -> String {
    NodeId::User(USER).encode()
}

#[track_caller]
fn data(response: Value) -> Value {
    assert_eq!(response["errors"], Value::Null, "{response}");
    response["data"].clone()
}

#[track_caller]
fn error_code(response: &Value) -> &str {
    let errors = response["errors"].as_array().expect("errors");
    assert_eq!(errors.len(), 1, "{response}");
    errors[0]["extensions"]["code"].as_str().expect("code")
}

#[tokio::test]
async fn nodes_refetch_by_id_and_failures_are_typed() {
    let harness = Harness::new();
    let skill = harness.execute(
        r#"{ skill(slug: "kotlin") { id slug displayName } node(id: "djE6U2tpbGw6MQ") { __typename id ... on Skill { slug } } }"#,
        None,
    );
    assert_eq!(
        data(skill.await),
        json!({
            "skill": {"id": "djE6U2tpbGw6MQ", "slug": "kotlin", "displayName": "Kotlin"},
            "node": {"__typename": "Skill", "id": "djE6U2tpbGw6MQ", "slug": "kotlin"},
        })
    );
    let unknown = harness.execute(r#"{ skill(slug: "Kotlin") { id } }"#, None).await;
    assert_eq!((error_code(&unknown), &unknown["data"]), ("UNKNOWN_SKILL", &json!({"skill": null})));

    let posting = NodeId::JobPosting(posting(1, 1).id).encode();
    let missing_posting = NodeId::JobPosting(support::posting(123, 1).id).encode();
    for field in ["node", "jobPosting"] {
        let found = harness.execute(&format!(r#"{{ {field}(id: "{posting}") {{ id }} }}"#), None).await;
        assert_eq!(data(found), json!({field: {"id": posting}}));
        for (id, code) in [("not-an-id", "INVALID_INPUT"), (&missing_posting, "NOT_FOUND")] {
            let failed = harness.execute(&format!(r#"{{ {field}(id: "{id}") {{ id }} }}"#), None).await;
            assert_eq!((error_code(&failed), &failed["data"]), (code, &json!({field: null})));
        }
    }
    let wrong_type = harness.execute(&format!(r#"{{ jobPosting(id: "{}") {{ id }} }}"#, site_node(1)), None).await;
    assert_eq!(error_code(&wrong_type), "INVALID_INPUT");
}

#[tokio::test]
async fn private_nodes_are_visible_only_to_their_owner_or_an_administrator() {
    let harness = Harness::new();
    let run = NodeId::CrawlRun(finds_application::crawl::CrawlRunId::new(9).unwrap()).encode();
    let event = NodeId::AuditEvent(Uuid::from_u128(5)).encode();
    let missing_event = NodeId::AuditEvent(Uuid::from_u128(6)).encode();
    let other_user = NodeId::User(UserId(Uuid::from_u128(2))).encode();
    let query = |id: &str| format!(r#"{{ node(id: "{id}") {{ __typename id }} }}"#);

    for id in [&run, &event, &user_node()] {
        assert_eq!(error_code(&harness.execute(&query(id), None).await), "FORBIDDEN");
    }
    for id in [&run, &event, &other_user] {
        assert_eq!(error_code(&harness.execute(&query(id), Some(ordinary_principal())).await), "FORBIDDEN");
    }
    assert!(harness.reads.calls.lock().unwrap().is_empty(), "denied reads must not reach a port");
    for (id, name) in [(&run, "CrawlRun"), (&event, "AuditEvent"), (&user_node(), "User")] {
        let found = harness.execute(&query(id), Some(principal())).await;
        assert_eq!(data(found), json!({"node": {"__typename": name, "id": id}}));
    }
    assert_eq!(error_code(&harness.execute(&query(&missing_event), Some(principal())).await), "NOT_FOUND");
}

#[tokio::test]
async fn invalid_connection_input_is_reported_in_the_connection_itself() {
    let harness = Harness::new();
    let posting_node = NodeId::JobPosting(posting(1, 1).id).encode();
    for (arguments, code) in [
        ("filter: {}".to_owned(), "INVALID_FILTER"),
        ("filter: {hasRole: BACKEND, hasStatus: OPEN}".into(), "INVALID_FILTER"),
        (r#"filter: {hasStatus: OPEN, hasSkill: {slug: "invented"}}"#.into(), "INVALID_FILTER"),
        (r#"filter: {not: {hasSkill: {slug: "invented"}}}"#.into(), "UNKNOWN_SKILL"),
        (r#"filter: {all: [{updatedAfter: "yesterday"}]}"#.into(), "INVALID_FILTER"),
        (r#"filter: {updatedAfter: "+294277-01-01T00:00:00Z"}"#.into(), "INVALID_FILTER"),
        (r#"filter: {atLocation: "  "}"#.into(), "INVALID_FILTER"),
        (format!(r#"filter: {{not: {{atSite: "{posting_node}"}}}}"#), "INVALID_FILTER"),
        ("first: 0".into(), "INVALID_PAGE"),
        ("first: 101".into(), "INVALID_PAGE"),
        (r#"after: "forged""#.into(), "INVALID_CURSOR"),
    ] {
        let query = format!(
            "{{ jobPostings({arguments}) {{ edges {{ cursor }} totalCount pageInfo {{ hasNextPage endCursor }} error {{ code }} }} skill(slug: \"go\") {{ slug }} }}"
        );
        let expected = json!({
            "jobPostings": {
                "edges": [],
                "totalCount": 0,
                "pageInfo": {"hasNextPage": false, "endCursor": null},
                "error": {"code": code},
            },
            "skill": {"slug": "go"},
        });
        assert_eq!(data(harness.execute(&query, None).await), expected, "{arguments}");
    }
    let nested = r#"{ skill(slug: "go") { companies(first: 0) { error { code } } } }"#;
    assert_eq!(
        data(harness.execute(nested, None).await),
        json!({"skill": {"companies": {"error": {"code": "INVALID_PAGE"}}}})
    );
}

#[tokio::test]
async fn connections_expose_cursors_classifications_and_counts() {
    let harness = Harness::new();
    let response = harness.execute(
        "{ jobPostings { totalCount error { code } pageInfo { hasNextPage hasPreviousPage startCursor endCursor }
             edges { cursor node { title status updatedAt closedAt
               classification { taxonomyVersion role { value rawValue } location { displayName } skills { level text skill { slug } } } } } }
           skill(slug: \"kotlin\") { requirementCounts { required preferred mentioned }
             relatedSkills { edges { node { slug } } } companies { edges { node { slug host provider } } } } }",
        None,
    );
    let data = data(response.await);
    let postings = &data["jobPostings"];
    assert_eq!(
        postings["pageInfo"],
        json!({"hasNextPage": true, "hasPreviousPage": false, "startCursor": "c0", "endCursor": "c1"})
    );
    assert_eq!((&postings["totalCount"], &postings["error"]), (&json!(2), &Value::Null));
    assert_eq!(
        postings["edges"][0]["node"],
        json!({
            "title": "Backend engineer", "status": "OPEN", "updatedAt": "2026-09-22T00:00:00Z", "closedAt": null,
            "classification": {
                "taxonomyVersion": 1,
                "role": {"value": "BACKEND", "rawValue": "Backend engineer"},
                "location": null,
                "skills": [{"level": "REQUIRED", "text": "Kotlin", "skill": {"slug": "kotlin"}}],
            },
        })
    );
    assert_eq!(
        data["skill"],
        json!({
            "requirementCounts": {"required": 3, "preferred": 2, "mentioned": 1},
            "relatedSkills": {"edges": [{"node": {"slug": "java"}}]},
            "companies": {"edges": [{"node": {"slug": "acme-1", "host": "jobs1.example", "provider": "GREETING"}}]},
        })
    );
}

#[tokio::test]
async fn nested_reads_are_batched_and_deduplicated_per_request() {
    let harness = Harness::new();
    let query = "{ careerSites { edges { node { crawlSummary { outcome } openPostings { edges { node { careerSite { slug } } } } } } } }";
    let sites = data(harness.execute(query, None).await)["careerSites"]["edges"].clone();
    assert_eq!(sites[0]["node"]["crawlSummary"], json!({"outcome": "SUCCESS"}));
    assert_eq!(sites[1]["node"]["crawlSummary"], Value::Null);
    let mut calls = harness.reads.calls.lock().unwrap().clone();
    calls.sort();
    assert_eq!(calls, ["crawl_summaries(3)", "posting_pages(3)", "sites_by_id(1)"]);
}

#[tokio::test]
async fn wide_requests_are_read_in_full_batches() {
    fn read(ids: impl Iterator<Item = i64>, selection: &str) -> String {
        let fields = ids.enumerate().map(|(index, id)| {
            let id = NodeId::JobPosting(posting(1 + id, 1).id).encode();
            format!(r#"f{index}: jobPosting(id: "{id}") {{ {selection} }}"#)
        });
        format!("{{ {} }}", fields.collect::<Vec<_>>().join(" "))
    }
    let harness = Harness::new();
    harness.execute(&read(0..250, "id"), None).await;
    assert_eq!(
        *harness.reads.calls.lock().unwrap(),
        ["postings_by_id(100)", "postings_by_id(100)", "postings_by_id(50)"]
    );

    let harness = Harness::new();
    let ids = (0..400).map(|index| index % 90);
    data(harness.execute(&read(ids, "careerSite { slug }"), None).await);
    assert_eq!(*harness.reads.calls.lock().unwrap(), ["postings_by_id(90)", "sites_by_id(1)"]);
}

#[tokio::test]
async fn unexpected_failures_are_sanitized() {
    let harness = Harness::new();
    harness.reads.failing.store(true, Ordering::Relaxed);
    let response = harness.execute("{ jobPostings { totalCount } }", None).await;
    assert_eq!(error_code(&response), "INTERNAL");
    assert_eq!(response["errors"][0]["message"], "Request failed");
    assert!(response["errors"][0]["extensions"]["correlationId"].is_string());
    assert_eq!(response["data"], Value::Null);
    assert!(!response.to_string().contains("secret"));
}

#[tokio::test]
async fn the_viewer_sees_only_their_own_account() {
    let harness = Harness::new();
    let query = "{ viewer { user { id roles } passkeys { edges { node { id label lastUsedAt } } } sessions { edges { node { id current expiresAt } } } } }";
    assert_eq!(data(harness.execute(query, None).await), json!({"viewer": null}));
    assert_eq!(
        data(harness.execute(query, Some(principal())).await),
        json!({"viewer": {
            "user": {"id": user_node(), "roles": ["ADMIN", "USER"]},
            "passkeys": {"edges": [{"node": {
                "id": encode_management_id(ManagedKind::Passkey, PASSKEY), "label": "Laptop", "lastUsedAt": null,
            }}]},
            "sessions": {"edges": [{"node": {
                "id": encode_management_id(ManagedKind::Session, SESSION.0),
                "current": true,
                "expiresAt": "2026-09-22T00:00:00Z",
            }}]},
        }})
    );
}

#[tokio::test]
async fn operational_reads_need_an_administrator() {
    let harness = Harness::new();
    let history = format!(
        r#"{{ node(id: "{}") {{ ... on CareerSite {{ crawlHistory {{ edges {{ node {{ id error {{ message }} }} }} }} }} }} }}"#,
        site_node(1)
    );
    let queries = ["{ crawlStatuses { __typename } }", "{ auditEvents { __typename } }", &history];
    for query in queries {
        for caller in [None, Some(ordinary_principal())] {
            assert_eq!(error_code(&harness.execute(query, caller).await), "FORBIDDEN");
        }
    }
    assert_eq!(
        data(harness.execute(&history, Some(principal())).await),
        json!({"node": {"crawlHistory": {"edges": [
            {"node": {"id": "djE6Q3Jhd2xSdW46OQ", "error": {"message": "Crawl failed"}}},
        ]}}})
    );
    let statuses = "{ crawlStatuses { edges { node { careerSiteId runId outcome finishedAt error { code } } } } }";
    assert_eq!(
        data(harness.execute(statuses, Some(principal())).await)["crawlStatuses"]["edges"],
        json!([
            {"node": {"careerSiteId": "djE6Q2FyZWVyU2l0ZTo3", "runId": "djE6Q3Jhd2xSdW46OQ", "outcome": "SUCCESS",
                      "finishedAt": "1970-01-01T00:00:00Z", "error": null}},
            {"node": {"careerSiteId": "djE6Q2FyZWVyU2l0ZTo4", "runId": null, "outcome": null, "finishedAt": null, "error": null}},
        ])
    );
}

#[tokio::test]
async fn audit_filters_accept_a_site_or_a_raw_target_but_not_both() {
    let harness = Harness::new();
    let query = |filter: &str| {
        format!(
            "{{ auditEvents(filter: {{{filter}}}) {{ totalCount error {{ code }} edges {{ node {{ action details {{ provider role enabled }} }} }} }} }}"
        )
    };
    let site = site_node(42);
    let found = data(harness.execute(&query(&format!(r#"atCareerSite: "{site}""#)), Some(principal())).await);
    assert_eq!(
        found["auditEvents"]["edges"][0]["node"],
        json!({"action": "CAREER_SITE_REGISTERED", "details": {"provider": "GREETING", "role": null, "enabled": null}})
    );
    let user = user_node();
    data(harness.execute(&query(&format!(r#"actorUserId: "{user}""#)), Some(principal())).await);
    let expected = [
        AuditFilter { target_type: Some("career_site".into()), target_id: Some("42".into()), ..AuditFilter::default() },
        AuditFilter { actor_user_id: Some(USER), ..AuditFilter::default() },
    ];
    assert_eq!(*harness.reads.audit_filters.lock().unwrap(), expected);

    let run = NodeId::CrawlRun(finds_application::crawl::CrawlRunId::new(42).unwrap()).encode();
    for filter in [
        format!(r#"atCareerSite: "{site}", targetType: "career_site""#),
        format!(r#"atCareerSite: "{site}", targetId: "42""#),
        r#"atCareerSite: "bad""#.into(),
        format!(r#"atCareerSite: "{run}""#),
        format!(r#"actorUserId: "{site}""#),
        r#"targetId: "42""#.into(),
        r#"from: "yesterday""#.into(),
        r#"from: "2026-01-02T00:00:00Z", until: "2026-01-01T00:00:00Z""#.into(),
    ] {
        let rejected = data(harness.execute(&query(&filter), Some(principal())).await);
        assert_eq!(rejected["auditEvents"]["error"], json!({"code": "INVALID_FILTER"}), "{filter}");
    }
    assert_eq!(harness.reads.audit_filters.lock().unwrap().len(), 2);
}

fn register(url: &str, name: &str, key: &str) -> String {
    format!(
        r#"mutation {{ registerCareerSite(input: {{url: "{url}", displayName: "{name}", idempotencyKey: "{key}", clientMutationId: "m"}}) {{ site {{ host }} error {{ code message providers }} clientMutationId }} }}"#
    )
}

#[tokio::test]
async fn registration_reports_stable_errors_without_diagnostics() {
    let harness = Harness::seeded().await;
    let other_key = |n: u128| Uuid::from_u128(n).to_string();
    let error = |code: &str, message: &str, providers: Value| {
        json!({"registerCareerSite": {
            "site": null, "clientMutationId": "m",
            "error": {"code": code, "message": message, "providers": providers},
        }})
    };
    for (query, expected) in [
        (
            register("https://greeting.example", "Acme", "not-a-uuid"),
            error("INVALID_INPUT", "Idempotency key must be a UUID", json!([])),
        ),
        (
            register("http://user:secret@x", "Acme", &other_key(1)),
            error("INVALID_URL", "Invalid career-site URL", json!([])),
        ),
        (
            register("https://greeting.example", " ", &other_key(2)),
            error("INVALID_INPUT", "Invalid display name", json!([])),
        ),
        (
            register("https://plain.example", "Acme", &other_key(3)),
            error("UNSUPPORTED_PROVIDER", "Unsupported career-site provider", json!([])),
        ),
        (
            register("https://broken.example", "Acme", &other_key(4)),
            error("DISCOVERY_FAILED", "Career-site discovery failed", json!([])),
        ),
        (
            register("https://both.example", "Acme", &other_key(5)),
            error("AMBIGUOUS_PROVIDER", "Multiple providers matched", json!(["FLEX", "NINEHIRE"])),
        ),
    ] {
        assert_eq!(data(harness.execute(&query, Some(principal())).await), expected);
    }
    let register_new = register("https://greeting.example", "Acme", KEY);
    let created = data(harness.execute(&register_new, Some(principal())).await);
    assert_eq!(created["registerCareerSite"]["error"], Value::Null);
    assert_eq!(created["registerCareerSite"]["site"]["host"], "greeting.example");
    let again = register("https://greeting.example", "Acme", &other_key(6));
    let again = data(harness.execute(&again, Some(principal())).await);
    assert_eq!(again["registerCareerSite"]["error"]["code"], "ALREADY_REGISTERED");
    assert_eq!(again["registerCareerSite"]["site"], created["registerCareerSite"]["site"]);
}

fn trigger(site: &str, key: &str) -> String {
    format!(
        r#"mutation {{ ...Crawl }} fragment Crawl on Mutation {{ aliased: triggerCrawl(input: {{careerSiteId: "{site}", idempotencyKey: "{key}", clientMutationId: "m"}}) {{ outcome runId error {{ code message }} clientMutationId }} }}"#
    )
}

#[tokio::test]
async fn manual_crawls_are_validated_before_they_start() {
    let harness = Harness::seeded().await;
    for (site, key, outcome, code, message) in [
        (site_node(1), "key", "INVALID_INPUT", "INVALID_INPUT", "invalid input"),
        ("1".into(), KEY, "INVALID_INPUT", "INVALID_INPUT", "Invalid global ID"),
        (site_node(99), KEY, "NOT_FOUND", "NOT_FOUND", "not found"),
    ] {
        let response = data(harness.execute(&trigger(&site, key), Some(principal())).await);
        let expected = json!({"aliased": {
            "outcome": outcome, "runId": null, "clientMutationId": "m", "error": {"code": code, "message": message},
        }});
        assert_eq!(response, expected);
    }
    let started = data(harness.execute(&trigger(&site_node(1), KEY), Some(principal())).await);
    assert_eq!(started["aliased"]["outcome"], "TRIGGERED");
    assert!(started["aliased"]["runId"].is_string());
    assert_eq!(harness.store.state().await.runs.len(), 1);
}

#[tokio::test]
async fn anonymous_mutations_do_nothing_but_record_a_categorical_event() {
    let harness = Harness::seeded().await;
    let registered = data(harness.execute(&register("https://greeting.example", "Acme", "bad"), None).await);
    assert_eq!(registered["registerCareerSite"]["error"]["code"], "FORBIDDEN");
    let crawled = data(harness.execute(&trigger("bad", "bad"), None).await);
    assert_eq!(crawled["aliased"]["outcome"], "FORBIDDEN");
    let actions: Vec<_> = harness.events.events().iter().map(|event| (event.action, event.actor_user_id)).collect();
    assert_eq!(actions, [(SecurityEventAction::RegistrationDenied, None), (SecurityEventAction::CrawlDenied, None)]);
    let state = harness.store.state().await;
    assert!(state.commands.is_empty() && state.runs.is_empty());
}

#[tokio::test]
async fn an_unrecorded_denial_fails_the_request() {
    let mut harness = Harness::seeded().await;
    harness.events = Arc::new(RecordingSecurityEvents::unavailable());
    let revoke = format!(
        r#"mutation {{ revokeOtherSessions(input: {{expectedUserId: "{}", idempotencyKey: "{KEY}"}}) {{ outcome }} }}"#,
        user_node()
    );
    for query in [trigger(&site_node(1), KEY), revoke] {
        let response = harness.execute(&query, None).await;
        assert_eq!((error_code(&response), &response["data"]), ("INTERNAL", &Value::Null));
    }
    assert!(harness.store.state().await.runs.is_empty());
}

#[tokio::test]
async fn account_changes_require_the_displayed_account_and_typed_references() {
    let harness = Harness::seeded().await;
    let passkey = encode_management_id(ManagedKind::Passkey, PASSKEY);
    let unknown_passkey = encode_management_id(ManagedKind::Passkey, Uuid::from_u128(99));
    let session = encode_management_id(ManagedKind::Session, SESSION.0);
    let user = user_node();
    let other = NodeId::User(UserId(Uuid::from_u128(2))).encode();
    let call = |mutation: &str, expected: &str, extra: &str, key: &str| {
        format!(
            r#"mutation {{ change: {mutation}(input: {{expectedUserId: "{expected}", {extra} idempotencyKey: "{key}", clientMutationId: "m"}}) {{ outcome error {{ code message }} clientMutationId }} }}"#
        )
    };
    let remove = |id: &str| format!(r#"passkeyId: "{id}","#);
    let denied = [
        (call("removePasskey", &other, &remove(&passkey), KEY), "ACCOUNT_MISMATCH", "account mismatch"),
        (call("removePasskey", &user, &remove(&passkey), "bad"), "INVALID_INPUT", "invalid input"),
        (call("removePasskey", &user, &remove(&session), KEY), "INVALID_INPUT", "invalid input"),
        (call("removePasskey", &user, &remove(&unknown_passkey), KEY), "NOT_FOUND", "not found"),
        (call("removePasskey", &user, &remove(&passkey), KEY), "LAST_CREDENTIAL", "last credential"),
    ];
    for (query, code, message) in denied {
        let response = data(harness.execute(&query, Some(principal())).await);
        let expected = json!({"change": {
            "outcome": "REJECTED", "error": {"code": code, "message": message}, "clientMutationId": "m",
        }});
        assert_eq!(response, expected);
    }
    let anonymous = data(harness.execute(&call("rotateRecoveryCode", &user, "", KEY), None).await);
    assert_eq!(anonymous["change"]["error"]["code"], "FORBIDDEN");
    let actions: Vec<_> = harness.events.events().iter().map(|event| event.action).collect();
    assert_eq!(actions, [SecurityEventAction::AuthorizationDenied; 2]);

    let others = call("revokeOtherSessions", &user, "", &Uuid::from_u128(1).to_string());
    let unchanged = data(harness.execute(&others, Some(principal())).await);
    assert_eq!(unchanged["change"]["error"], Value::Null, "{unchanged}");
    let revoke = call("revokeSession", &user, &format!(r#"sessionId: "{session}","#), &Uuid::from_u128(2).to_string());
    let signed_out = data(harness.execute(&revoke, Some(principal())).await);
    assert_eq!(signed_out["change"]["outcome"], "SIGNED_OUT");
}

#[tokio::test]
async fn a_recovery_code_is_shown_only_once() {
    let harness = Harness::seeded().await;
    let query = format!(
        r#"mutation {{ rotateRecoveryCode(input: {{expectedUserId: "{}", idempotencyKey: "{KEY}"}}) {{ outcome recoveryCode error {{ code }} }} }}"#,
        user_node()
    );
    let first = data(harness.execute(&query, Some(principal())).await)["rotateRecoveryCode"].clone();
    assert_eq!(first["outcome"], "ROTATED");
    assert!(first["recoveryCode"].is_string());
    let replayed = data(harness.execute(&query, Some(principal())).await)["rotateRecoveryCode"].clone();
    assert_eq!(replayed, json!({"outcome": "ALREADY_ROTATED", "recoveryCode": null, "error": null}));
}

#[tokio::test]
async fn the_schema_rejects_missing_keys_and_claimed_identities() {
    let harness = Harness::seeded().await;
    for input in [
        r#"url: "https://jobs.example", displayName: "Acme""#,
        r#"url: "https://jobs.example", displayName: "Acme", idempotencyKey: "key", actor: "ADMIN""#,
    ] {
        let query = format!("mutation {{ registerCareerSite(input: {{{input}}}) {{ error {{ code }} }} }}");
        let response = harness.execute(&query, Some(principal())).await;
        assert!(response["errors"].is_array());
    }
    assert!(harness.events.events().is_empty());
}

#[tokio::test]
async fn the_deepest_accepted_result_fits_the_stack() {
    let harness = Harness::new();
    let query = |depth: usize| {
        let (open, close) = ("relatedSkills { edges { node { ".repeat(depth), "} } } ".repeat(depth));
        format!(r#"{{ skill(slug: "go") {{ {open} slug {close} }} }}"#)
    };
    data(harness.execute(&query(40), None).await);
    for depth in [60, 160] {
        assert!(harness.execute(&query(depth), None).await["errors"].is_array());
    }
}

#[tokio::test]
async fn unfit_variables_are_rejected_before_anything_is_read() {
    let harness = Harness::new();
    let nested = (0..125).fold(json!({"hasStatus": "OPEN"}), |filter, _| json!({"not": filter}));
    let too_deep = json!({"not": {"not": {"not": nested.clone()}}});
    for (filter, accepted) in [
        (nested, true),
        (too_deep, false),
        (json!({"updatedAfter": 5}), false),
        (json!({"hasStatus": "UNKNOWN"}), false),
        (json!({"unknown": 1}), false),
    ] {
        harness.reads.calls.lock().unwrap().clear();
        let request = GraphqlRequest {
            query: "query Search($filter: PostingFilterInput) { jobPostings(filter: $filter) { totalCount } }".into(),
            variables: serde_json::Map::from_iter([("filter".to_owned(), filter)]),
            ..GraphqlRequest::default()
        };
        let response = harness.execute_request(request, None).await;
        assert_eq!(response["errors"].is_null(), accepted, "{response}");
        assert_eq!(harness.reads.calls.lock().unwrap().is_empty(), !accepted);
    }
}

#[tokio::test]
async fn a_request_can_run_as_its_own_task() {
    let api = Harness::new().api();
    let request = GraphqlRequest { query: "{ __typename }".into(), ..GraphqlRequest::default() };
    let response = tokio::spawn(async move { api.execute(request, None).await }).await.unwrap();
    assert_eq!(response, json!({"data": {"__typename": "Query"}}));
}

#[tokio::test]
async fn deeply_nested_input_cannot_exhaust_the_stack() {
    let harness = Harness::new();
    let depth = 5_000;
    let nested = format!("{}{{hasStatus: OPEN}}{}", "{not: ".repeat(depth), "}".repeat(depth));
    let selections = format!("{{ a {} {} }}", "{ a ".repeat(depth), "}".repeat(depth));
    let lists = format!("{{ skills(query: {}1{}) {{ totalCount }} }}", "[".repeat(30_000), "]".repeat(30_000));
    for query in [format!("{{ jobPostings(filter: {nested}) {{ totalCount }} }}"), selections, lists] {
        assert!(harness.execute(&query, None).await["errors"].is_array());
    }
}
