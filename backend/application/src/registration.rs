use std::sync::Arc;

use finds_domain::Invalid;
use finds_domain::career::{CareerSite, CareerSiteId, CrawlSettings, SiteUrl, SourceProvider};
use finds_domain::text::{is_blank, trim};
use uuid::Uuid;

use crate::actor::{Actor, SessionPrincipal};
use crate::audit::{AuditAction, AuditDetails, AuditEvent, AuditTarget, SecurityEvent, SecurityEventAction};
use crate::command::*;
use crate::identity::authorize_administrator;
use crate::ports::*;
use crate::{Error, Result};

#[derive(Clone, Debug)]
pub struct RegisterCareerSiteCommand {
    pub url: String,
    pub display_name: String,
    pub principal: SessionPrincipal,
    pub metadata: CommandMetadata,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RegisterCareerSiteResult {
    Forbidden,
    IdempotencyConflict,
    Registered(CareerSite),
    AlreadyRegistered(CareerSite),
    InvalidUrl(Invalid),
    InvalidDisplayName,
    UnsupportedProvider,
    AmbiguousProvider(Vec<SourceProvider>),
    DiscoveryFailed(String),
}

pub struct RegisterCareerSite {
    pub transactions: Arc<dyn Transactions>,
    pub discovery: Arc<dyn SourceDiscovery>,
    pub clock: Arc<dyn Clock>,
    pub security_events: Arc<dyn SecurityEventLog>,
    pub default_crawl_settings: CrawlSettings,
}

const OPERATION: &str = "career_site.register";

impl RegisterCareerSite {
    pub async fn execute(&self, command: &RegisterCareerSiteCommand) -> Result<RegisterCareerSiteResult> {
        let result = self.register(command).await?;
        if result == RegisterCareerSiteResult::Forbidden {
            let denied = SecurityEvent::anonymous(
                SecurityEventAction::RegistrationDenied,
                self.clock.now(),
                command.metadata.trace,
            );
            let actor_user_id = Some(command.principal.actor.user_id);
            self.security_events.append(&SecurityEvent { actor_user_id, ..denied }).await?;
        }
        Ok(result)
    }

    async fn register(&self, command: &RegisterCareerSiteCommand) -> Result<RegisterCareerSiteResult> {
        let actor = &command.principal.actor;
        if !actor.is_administrator() || !actor.has_recent_authentication(self.clock.now()) {
            return Ok(RegisterCareerSiteResult::Forbidden);
        }
        let url = match SiteUrl::parse(&command.url) {
            Ok(url) => url,
            Err(reason) => return Ok(RegisterCareerSiteResult::InvalidUrl(reason)),
        };
        let name = &command.display_name;
        if is_blank(name) || trim(name) != name {
            return Ok(RegisterCareerSiteResult::InvalidDisplayName);
        }

        let mut preflight = self.transactions.begin().await?;
        if !authorize_administrator(&mut *preflight, &command.principal, &*self.clock).await? {
            return Ok(RegisterCareerSiteResult::Forbidden);
        }
        let existing = preflight.site_by_host(url.host()).await?;
        preflight.commit().await?;
        let discovery = match existing {
            Some(_) => None,
            None => Some(self.discovery.detect(&url).await),
        };

        let mut tx = self.transactions.begin().await?;
        let result = self.record(&mut *tx, command, url, discovery).await?;
        use RegisterCareerSiteResult::*;
        // Without a business effect the pending reservation is rolled back, so discovery can be retried.
        if matches!(result, Registered(_) | AlreadyRegistered(_) | IdempotencyConflict) {
            tx.commit().await?;
        }
        Ok(result)
    }

    async fn record(
        &self,
        tx: &mut dyn Transaction,
        command: &RegisterCareerSiteCommand,
        url: SiteUrl,
        discovery: Option<ProviderDiscovery>,
    ) -> Result<RegisterCareerSiteResult> {
        if !authorize_administrator(tx, &command.principal, &*self.clock).await? {
            return Ok(RegisterCareerSiteResult::Forbidden);
        }
        let now = self.clock.now();
        let actor = &command.principal.actor;
        let key = CommandRequestKey::new(actor.user_id.0.to_string(), OPERATION, command.metadata.idempotency_key)?;
        let semantics =
            Semantics::fields([("url", url.as_str().into()), ("displayName", command.display_name.as_str().into())]);
        let request = CommandRequest {
            key: key.clone(),
            request_hash: semantics.hash(),
            created_at: now,
            retention: CommandRetention::Audit,
        };
        match tx.reserve_command(&request).await? {
            CommandReservation::Reserved => {}
            CommandReservation::Conflict => return Ok(RegisterCareerSiteResult::IdempotencyConflict),
            CommandReservation::Replay(stored) => return replay(tx, &stored).await,
        }
        let (outcome, site) = match tx.site_by_host(url.host()).await? {
            Some(existing) => ("ALREADY_REGISTERED", existing),
            None => {
                let provider = match discovery {
                    Some(ProviderDiscovery::Detected(provider)) => provider,
                    Some(ProviderDiscovery::Unsupported) => return Ok(RegisterCareerSiteResult::UnsupportedProvider),
                    Some(ProviderDiscovery::Ambiguous(providers)) => {
                        return Ok(RegisterCareerSiteResult::AmbiguousProvider(providers));
                    }
                    Some(ProviderDiscovery::Failed(reason)) => {
                        return Ok(RegisterCareerSiteResult::DiscoveryFailed(reason));
                    }
                    None => return Err(Error::Invariant("Career site disappeared during registration")),
                };
                let new_site = NewCareerSite {
                    canonical_base_url: url,
                    provider,
                    display_name: command.display_name.clone(),
                    crawl_settings: self.default_crawl_settings,
                };
                match tx.insert_site(&new_site).await? {
                    SiteInsertion::Duplicate(existing) => ("ALREADY_REGISTERED", existing),
                    SiteInsertion::Inserted(site) => {
                        tx.append_audit(&AuditEvent {
                            id: Uuid::new_v4(),
                            occurred_at: now,
                            actor: Actor::User(actor.clone()),
                            action: AuditAction::CareerSiteRegistered,
                            target: AuditTarget::career_site(site.id),
                            trace: command.metadata.trace,
                            details: AuditDetails::provider(provider),
                        })
                        .await?;
                        ("CREATED", site)
                    }
                }
            }
        };
        let stored = StoredCommandResult::new(OPERATION, outcome)
            .with_resource("career_site", CommandResourceId::Number(site.id.value()));
        tx.complete_command(&key, &stored).await?;
        registered(outcome, site)
    }
}

async fn replay(tx: &mut dyn Transaction, stored: &StoredCommandResult) -> Result<RegisterCareerSiteResult> {
    let (outcome, CommandResourceId::Number(id)) = stored.resource_of(OPERATION, "career_site")? else {
        return Err(Error::UnsupportedCommandResult);
    };
    let site = tx.site(CareerSiteId::new(id)?).await?.ok_or(Error::UnsupportedCommandResult)?;
    registered(outcome, site)
}

fn registered(outcome: &str, site: CareerSite) -> Result<RegisterCareerSiteResult> {
    match outcome {
        "CREATED" => Ok(RegisterCareerSiteResult::Registered(site)),
        "ALREADY_REGISTERED" => Ok(RegisterCareerSiteResult::AlreadyRegistered(site)),
        _ => Err(Error::UnsupportedCommandResult),
    }
}
