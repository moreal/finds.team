//! The public GraphQL API over the application's use cases and read ports.

#![allow(non_snake_case)]

#[macro_use]
mod fields;

mod accounts;
mod connection;
mod discovery;
mod enums;
mod error;
mod filters;
mod ids;
mod loaders;
mod operations;
mod request;
mod scalars;
mod sites;
mod stack;

#[allow(warnings, clippy::all)]
mod generated {
    include!(concat!(env!("OUT_DIR"), "/graphql.rs"));
}

/// Where the generated dispatcher looks up the types behind GraphQL objects and scalars.
mod resolvers {
    pub use crate::accounts::*;
    pub use crate::connection::*;
    pub use crate::discovery::*;
    pub use crate::error::ApiError;
    pub use crate::operations::*;
    pub use crate::scalars::DateTime;
    pub use crate::sites::*;
}

use std::future::poll_fn;
use std::pin::pin;
use std::sync::Arc;

use finds_application::actor::SessionPrincipal;
use finds_application::crawl::CrawlSite;
use finds_application::identity::Identity;
use finds_application::ports::{AccountQueries, Clock, DiscoveryQueries, OperationsQueries, SecurityEventLog};
use finds_application::registration::RegisterCareerSite;
use finds_domain::time::Instant;
use necrassrs::{ExecutionOptions, Schema, Valid};

pub use ids::{ManagedKind, NodeId, decode_management_id, encode_management_id};
pub use request::{GraphqlRequest, requires_csrf};

use loaders::Loaders;
use stack::with_large_stack;

#[derive(Clone)]
pub struct Services {
    pub discovery: Arc<dyn DiscoveryQueries>,
    pub accounts: Arc<dyn AccountQueries>,
    pub operations: Arc<dyn OperationsQueries>,
    pub identity: Arc<Identity>,
    pub register: Arc<RegisterCareerSite>,
    pub crawl: Arc<CrawlSite>,
    pub security_events: Arc<dyn SecurityEventLog>,
    pub clock: Arc<dyn Clock>,
}

struct Query;
struct Mutation;

impl generated::resolvers::QueryResolver<RequestScope> for Query {}
impl generated::resolvers::MutationResolver<RequestScope> for Mutation {}

/// Batches live for one request, so results are never shared between callers.
struct RequestScope {
    services: Services,
    principal: Option<SessionPrincipal>,
    now: Instant,
    loaders: Loaders,
}

#[derive(Clone)]
pub struct GraphqlApi {
    schema: Arc<Valid<Schema>>,
    services: Services,
}

impl GraphqlApi {
    pub fn new(services: Services) -> Self {
        let schema = Schema::parse_and_validate(generated::SDL, "finds.graphqls").expect("the build validates the SDL");
        Self { schema: Arc::new(schema), services }
    }

    /// Returns the GraphQL response object. `principal` must come from the authenticated HTTP
    /// session, never from the request body.
    pub async fn execute(&self, request: GraphqlRequest, principal: Option<SessionPrincipal>) -> serde_json::Value {
        let scope = RequestScope {
            principal,
            now: self.services.clock.now(),
            loaders: Loaders::new(&self.services),
            services: self.services.clone(),
        };
        let dispatcher = generated::dispatch::SchemaDispatcher::new(Query, Mutation);
        let request = request.into();
        let options = ExecutionOptions::default();
        let mut execution = pin!(necrassrs::execute_with_options(&self.schema, &request, &dispatcher, &scope, options));
        let response = poll_fn(|context| with_large_stack(|| execution.as_mut().poll(context))).await;
        serde_json::to_value(response).expect("a response has only string keys")
    }
}
