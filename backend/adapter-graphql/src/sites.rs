use finds_application::audit::{SecurityEvent, SecurityEventAction};
use finds_application::command::{CommandMetadata, TraceIds, parse_uuid};
use finds_application::crawl::{CrawlSiteCommand, CrawlSiteResult, CrawlTrigger};
use finds_application::registration::{RegisterCareerSiteCommand, RegisterCareerSiteResult};
use finds_domain::career::{CareerSite as Site, CareerSiteId};
use finds_domain::search::Filter;
use necrassrs::{Id, Resolver, Stored};

use crate::connection::{CrawlRunConnection, JobPostingConnection, connection, page};
use crate::discovery::open_postings;
use crate::error::{ApiError, ErrorCode, Rejection, Result, internal};
use crate::fields::{Args, Resolved, optional, stored};
use crate::generated::fields;
use crate::generated::types::{CrawlTriggerOutcome, SourceProvider, TriggerCrawlInput};
use crate::ids::{NodeId, career_site_id};
use crate::operations::{CrawlChangeCounts, CrawlSummary, administrator};
use crate::scalars::DateTime;
use crate::{Mutation, RequestScope};

#[derive(Clone)]
pub struct CareerSite {
    pub id: Id,
    pub slug: Stored<String>,
    pub canonicalBaseUrl: String,
    pub host: String,
    pub provider: SourceProvider,
    pub displayName: String,
    pub enabled: bool,
    pub successfulIntervalSeconds: Stored<i32>,
    key: CareerSiteId,
}

impl From<Site> for CareerSite {
    fn from(site: Site) -> Self {
        let interval = site.crawl_settings.successful_interval().as_secs();
        Self {
            id: NodeId::CareerSite(site.id).into(),
            canonicalBaseUrl: site.canonical_base_url.as_str().into(),
            host: site.canonical_base_url.host().as_str().into(),
            provider: site.provider.into(),
            displayName: site.display_name().into(),
            enabled: site.crawl_settings.enabled(),
            successfulIntervalSeconds: stored(interval.try_into().map_err(internal)),
            key: site.id,
            slug: stored(site.slug.ok_or_else(|| internal("Career site lacks a slug"))),
        }
    }
}

impl Resolver<fields::CareerSite::openPostings, RequestScope> for CareerSite {
    type Output = JobPostingConnection;

    async fn resolve(
        &self,
        scope: &RequestScope,
        args: Args<fields::CareerSite::openPostings>,
    ) -> Resolved<Self::Output> {
        open_postings(scope, Filter::AtSite(self.key), args.first, args.after).await
    }
}

impl Resolver<fields::CareerSite::crawlSummary, RequestScope> for CareerSite {
    type Output = Option<CrawlSummary>;

    async fn resolve(&self, scope: &RequestScope, _: Args<fields::CareerSite::crawlSummary>) -> Resolved<Self::Output> {
        Ok(scope.loaders.crawl_summaries.load(self.key).await?.map(Into::into))
    }
}

impl Resolver<fields::CareerSite::crawlHistory, RequestScope> for CareerSite {
    type Output = CrawlRunConnection;

    async fn resolve(
        &self,
        scope: &RequestScope,
        args: Args<fields::CareerSite::crawlHistory>,
    ) -> Resolved<Self::Output> {
        administrator(scope)?;
        connection(async { scope.loaders.crawl_history.load_page((self.key, page(args.first, args.after)?)).await })
            .await
    }
}

pub async fn career_site(scope: &RequestScope, id: CareerSiteId) -> Result<CareerSite> {
    let site = scope.loaders.sites.load(id).await?;
    Ok(site.map(CareerSite::from).ok_or(Rejection::NODE_UNAVAILABLE)?)
}

pub fn command_metadata(idempotency_key: &Id) -> std::result::Result<CommandMetadata, Rejection> {
    let idempotency_key = parse_uuid(idempotency_key.as_str()).ok_or(Rejection::INVALID_IDEMPOTENCY_KEY)?;
    Ok(CommandMetadata { trace: TraceIds::random(), idempotency_key })
}

pub async fn record_denial(scope: &RequestScope, action: SecurityEventAction) -> Result<()> {
    let services = &scope.services;
    let event = SecurityEvent::anonymous(action, services.clock.now(), TraceIds::random());
    services.security_events.append(&event).await.map_err(internal)
}

pub struct RegisterCareerSitePayload {
    site: Option<CareerSite>,
    error: Option<ApiError>,
    pub clientMutationId: Option<String>,
}

impl From<RegisterCareerSiteResult> for RegisterCareerSitePayload {
    fn from(result: RegisterCareerSiteResult) -> Self {
        use RegisterCareerSiteResult::*;
        let (code, message) = match result {
            Registered(site) => return Self { site: Some(site.into()), error: None, clientMutationId: None },
            AlreadyRegistered(site) => {
                let error = ApiError::new(ErrorCode::AlreadyRegistered, "Career site already registered");
                return Self { site: Some(site.into()), ..Self::rejected(error) };
            }
            AmbiguousProvider(mut providers) => {
                providers.sort_by_key(|provider| provider.name());
                let error = ApiError::new(ErrorCode::AmbiguousProvider, "Multiple providers matched");
                return Self::rejected(ApiError {
                    providers: providers.into_iter().map(Into::into).collect(),
                    ..error
                });
            }
            Forbidden => (ErrorCode::Forbidden, "Registration forbidden"),
            IdempotencyConflict => (ErrorCode::IdempotencyConflict, "Idempotency key was used for another request"),
            InvalidUrl(_) => (ErrorCode::InvalidUrl, "Invalid career-site URL"),
            InvalidDisplayName => (ErrorCode::InvalidInput, "Invalid display name"),
            UnsupportedProvider => (ErrorCode::UnsupportedProvider, "Unsupported career-site provider"),
            DiscoveryFailed(_) => (ErrorCode::DiscoveryFailed, "Career-site discovery failed"),
        };
        Self::rejected(ApiError::new(code, message))
    }
}

impl RegisterCareerSitePayload {
    fn rejected(error: ApiError) -> Self {
        Self { site: None, error: Some(error), clientMutationId: None }
    }
}

pub struct TriggerCrawlPayload {
    pub clientMutationId: Option<String>,
    pub outcome: CrawlTriggerOutcome,
    pub runId: Option<Id>,
    counts: Option<CrawlChangeCounts>,
    pub nextEligibleAt: Option<DateTime>,
    error: Option<ApiError>,
}

resolve_by_cloning! {
    RegisterCareerSitePayload { site: Option<CareerSite>, error: Option<ApiError> }
    TriggerCrawlPayload { counts: Option<CrawlChangeCounts>, error: Option<ApiError> }
}

impl TriggerCrawlPayload {
    fn new(outcome: CrawlTriggerOutcome) -> Self {
        Self { outcome, clientMutationId: None, runId: None, counts: None, nextEligibleAt: None, error: None }
    }

    fn rejected(outcome: CrawlTriggerOutcome, error: ApiError) -> Self {
        Self { error: Some(error), ..Self::new(outcome) }
    }

    fn categorical(outcome: CrawlTriggerOutcome, code: ErrorCode) -> Self {
        Self::rejected(outcome, ApiError::categorical(code))
    }
}

impl From<CrawlSiteResult> for TriggerCrawlPayload {
    fn from(result: CrawlSiteResult) -> Self {
        use CrawlTriggerOutcome as Outcome;
        match result {
            CrawlSiteResult::Triggered(run) => {
                Self { runId: Some(NodeId::CrawlRun(run).into()), ..Self::new(Outcome::TRIGGERED) }
            }
            CrawlSiteResult::Succeeded(run, counts) => Self {
                runId: Some(NodeId::CrawlRun(run).into()),
                counts: Some(counts.into()),
                ..Self::new(Outcome::SUCCEEDED)
            },
            CrawlSiteResult::Failed(run, _) => Self {
                runId: Some(NodeId::CrawlRun(run).into()),
                ..Self::rejected(Outcome::FAILED, ApiError::new(ErrorCode::CrawlFailed, "Crawl failed"))
            },
            CrawlSiteResult::NotDue { next_eligible_at } => Self {
                nextEligibleAt: Some(next_eligible_at.into()),
                ..Self::rejected(Outcome::NOT_DUE, ApiError::new(ErrorCode::NotDue, "Career site is not due"))
            },
            CrawlSiteResult::Forbidden => Self::categorical(Outcome::FORBIDDEN, ErrorCode::Forbidden),
            CrawlSiteResult::IdempotencyConflict => {
                Self::categorical(Outcome::IDEMPOTENCY_CONFLICT, ErrorCode::IdempotencyConflict)
            }
            CrawlSiteResult::NotFound => Self::categorical(Outcome::NOT_FOUND, ErrorCode::NotFound),
            CrawlSiteResult::Disabled => Self::categorical(Outcome::DISABLED, ErrorCode::Disabled),
            CrawlSiteResult::Busy => Self::categorical(Outcome::BUSY, ErrorCode::Busy),
            CrawlSiteResult::InfrastructureFailure(_) => Self::rejected(
                Outcome::INFRASTRUCTURE_FAILURE,
                ApiError::new(ErrorCode::Internal, "Crawl request failed"),
            ),
        }
    }
}

impl Resolver<fields::Mutation::registerCareerSite, RequestScope> for Mutation {
    type Output = RegisterCareerSitePayload;

    async fn resolve(
        &self,
        scope: &RequestScope,
        args: Args<fields::Mutation::registerCareerSite>,
    ) -> Resolved<Self::Output> {
        let input = args.input;
        let payload = match (&scope.principal, command_metadata(&input.idempotencyKey)) {
            (None, _) => {
                record_denial(scope, SecurityEventAction::RegistrationDenied).await?;
                RegisterCareerSiteResult::Forbidden.into()
            }
            (_, Err(Rejection { code, message })) => RegisterCareerSitePayload::rejected(ApiError::new(code, message)),
            (Some(principal), Ok(metadata)) => {
                let command = RegisterCareerSiteCommand {
                    url: input.url,
                    display_name: input.displayName,
                    principal: principal.clone(),
                    metadata,
                };
                scope.services.register.execute(&command).await.map_err(internal)?.into()
            }
        };
        Ok(RegisterCareerSitePayload { clientMutationId: optional(input.clientMutationId), ..payload })
    }
}

impl Resolver<fields::Mutation::triggerCrawl, RequestScope> for Mutation {
    type Output = TriggerCrawlPayload;

    async fn resolve(
        &self,
        scope: &RequestScope,
        args: Args<fields::Mutation::triggerCrawl>,
    ) -> Resolved<Self::Output> {
        let payload = trigger_crawl(scope, &args.input).await?;
        Ok(TriggerCrawlPayload { clientMutationId: optional(args.input.clientMutationId), ..payload })
    }
}

async fn trigger_crawl(scope: &RequestScope, input: &TriggerCrawlInput) -> Result<TriggerCrawlPayload> {
    let Some(principal) = &scope.principal else {
        record_denial(scope, SecurityEventAction::CrawlDenied).await?;
        return Ok(CrawlSiteResult::Forbidden.into());
    };
    let Ok(metadata) = command_metadata(&input.idempotencyKey) else {
        return Ok(TriggerCrawlPayload::categorical(CrawlTriggerOutcome::INVALID_INPUT, ErrorCode::InvalidInput));
    };
    let site_id = match career_site_id(input.careerSiteId.as_str()) {
        Ok(id) => id,
        Err(Rejection { code, message }) => {
            return Ok(TriggerCrawlPayload::rejected(CrawlTriggerOutcome::INVALID_INPUT, ApiError::new(code, message)));
        }
    };
    let command = CrawlSiteCommand { site_id, trigger: CrawlTrigger::Manual(principal.clone()), metadata };
    Ok(scope.services.crawl.execute(&command).await.map_err(internal)?.into())
}
