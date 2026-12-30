mod support;

use adapter_graphql::{GraphqlRequest, NodeId, requires_csrf};
use serde_json::{Value, json};
use support::*;

const QUERY: &str = "{ __typename }";

fn mutation(name: &str) -> String {
    let site = NodeId::CareerSite(site_id(1)).encode();
    let key = "c6c5b651-4c67-4c17-aa5c-6476f3a1c111";
    format!(
        r#"mutation {name} {{ triggerCrawl(input: {{careerSiteId: "{site}", idempotencyKey: "{key}"}}) {{ outcome }} }}"#
    )
}

fn request(query: impl Into<String>, operation_name: Option<&str>) -> GraphqlRequest {
    GraphqlRequest { query: query.into(), operation_name: operation_name.map(Into::into), ..GraphqlRequest::default() }
}

#[test]
fn only_an_unambiguously_selected_non_query_requires_a_token() {
    let mixed = format!("query Read {QUERY} {} fragment F on Query {QUERY}", mutation("Write"));
    for (query, name, required) in [
        (QUERY.to_owned(), None, false),
        (format!("query Read {QUERY}"), Some("Read"), false),
        (mutation(""), None, true),
        (mutation("Write"), None, true),
        (mutation("Write"), Some("Write"), true),
        (format!("fragment F on Mutation {QUERY} mutation {{ ...F }}"), None, true),
        (mixed.clone(), Some("Write"), true),
        (mixed.clone(), Some("Read"), false),
        (mixed, None, false),
        ("subscription { changed }".into(), None, true),
        (format!("subscription Watch {{ changed }} query Read {QUERY}"), Some("Watch"), true),
        (format!("fragment F on Query {QUERY}"), None, false),
        (String::new(), None, false),
    ] {
        assert_eq!(requires_csrf(&request(query.as_str(), name)), required, "{name:?} in {query}");
    }
}

#[tokio::test]
async fn nothing_is_written_when_no_token_was_required() {
    let (write, other) = (mutation("Write"), mutation("Other"));
    let anonymous = mutation("");
    for (query, name) in [
        (format!("query Read {QUERY} {write}"), None),
        (format!("{write} {other}"), None),
        (write.clone(), Some("Missing")),
        (write.clone(), Some("write")),
        (write.clone(), Some("")),
        (anonymous.clone(), Some("")),
        (anonymous.clone(), Some("Missing")),
        (format!("{anonymous} {anonymous}"), None),
        (format!("{anonymous} query Read {QUERY}"), Some("Read")),
        (format!("{write} {write}"), Some("Write")),
        (format!("query Write {QUERY} {write}"), Some("Write")),
        (format!("{write} query Write {QUERY}"), Some("Write")),
        (write.trim_end_matches('}').to_owned(), None),
        (format!("{write} }}"), None),
        (format!("{write} \u{0}"), None),
        (format!("{write} {}", "#\n".repeat(20_000)), None),
        (format!("{write} query Deep {{ {} {} }}", "a {".repeat(5_000), "}".repeat(5_000)), Some("Write")),
    ] {
        let harness = Harness::seeded().await;
        let request = request(query, name);
        assert!(!requires_csrf(&request), "{request:?}");
        let response = harness.execute_request(request.clone(), Some(principal())).await;
        assert!(response["errors"].is_array() && response.get("data").is_none(), "{request:?}: {response}");
        let state = harness.store.state().await;
        assert!(state.runs.is_empty() && state.commands.is_empty(), "{request:?}");
    }
}

#[tokio::test]
async fn the_operation_checked_for_a_token_is_the_one_that_runs() {
    let mixed = format!("query Read {QUERY} {}", mutation("Write"));
    for (name, runs, data) in
        [("Read", 0, json!({"__typename": "Query"})), ("Write", 1, json!({"triggerCrawl": {"outcome": "TRIGGERED"}}))]
    {
        let harness = Harness::seeded().await;
        let response = harness.execute_request(request(mixed.as_str(), Some(name)), Some(principal())).await;
        assert_eq!((&response["errors"], &response["data"]), (&Value::Null, &data));
        assert_eq!(harness.store.state().await.runs.len(), runs);
    }
    let subscription = Harness::new().execute("subscription { changed }", None).await;
    assert!(subscription["errors"].is_array() && subscription.get("data").is_none(), "{subscription}");
}
