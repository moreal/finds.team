//! Assembles the application: settings, HTTP boundary, scheduled work and mail delivery.

mod additional;
mod ceremonies;
mod crypto;
pub mod delivery;
mod http;
mod schedule;
mod session;
pub mod settings;
#[cfg(test)]
mod tests;
mod webauthn;

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use adapter_graphql::{GraphqlApi, Services};
use adapter_notification::{OutboxDispatcher, VerificationNotifier};
use adapter_persistence::{PgConnectOptions, PgPoolOptions, Postgres, migrate};
use adapter_source::Sources;
use finds_application::crawl::{CrawlSite, SelectDueSites};
use finds_application::identity::Identity;
use finds_application::maintenance::RunMaintenance;
use finds_application::ports::{AuthRateLimit, Clock};
use finds_application::registration::RegisterCareerSite;
use mail::MailTransport;
use md5::{Digest, Md5};
use sqlx::{Connection, PgConnection};
use tokio::net::TcpListener;
use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;
use uuid::Uuid;

use crate::ceremonies::Ceremonies;
use crate::delivery::DispatchLog;
use crate::http::{Web, router};
use crate::schedule::{CrawlScheduler, Schedule};
use crate::session::Sessions;
use crate::settings::Settings;

const SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(30);
const RATE_CLEANUP_BATCH: u32 = 1000;

pub type StartError = Box<dyn std::error::Error + Send + Sync>;

pub struct Application {
    web: Arc<Web>,
    schedule: Schedule,
}

impl Application {
    /// Migrates the database and starts the scheduled work.
    pub async fn start(
        settings: Settings,
        transport: Arc<dyn MailTransport>,
        clock: Arc<dyn Clock>,
    ) -> Result<Self, StartError> {
        let Settings { security, mail, crawl, .. } = settings;
        let applied = apply_migrations(&settings.migration_database).await?;
        tracing::info!(applied, "Database schema is current");
        let pool = PgPoolOptions::new().max_connections(10).connect_with(settings.runtime_database).await?;
        let postgres = Postgres::new(pool, mail.crypto.clone());
        let store = Arc::new(postgres.clone());
        let shutdown = CancellationToken::new();

        let identity = Arc::new(Identity {
            transactions: store.clone(),
            clock: clock.clone(),
            random: Arc::new(crypto::SystemRandom),
            hashes: Arc::new(security.hashes),
            notifier: Arc::new(VerificationNotifier { clock: clock.clone() }),
            initial_roles: Arc::new(security.administrators),
        });
        let sources = Arc::new(Sources::new(settings.source, clock.clone())?);
        let retry = crawl.policy.retry.clone();
        let crawl_lease_ttl = crawl.policy.lease_ttl;
        let crawl_site = Arc::new(CrawlSite {
            store: store.clone(),
            source: sources.clone(),
            clock: clock.clone(),
            transactions: store.clone(),
            security_events: store.clone(),
            policy: crawl.policy,
            shutdown: shutdown.clone(),
        });
        let crawls = Arc::new(CrawlScheduler::new(
            SelectDueSites { store: store.clone(), clock: clock.clone(), retry },
            crawl_site.clone(),
            crawl.dispatch_limit,
            crawl.concurrency,
            crawl.scan_interval,
        ));
        let graphql = GraphqlApi::new(Services {
            discovery: store.clone(),
            accounts: store.clone(),
            operations: store.clone(),
            identity: identity.clone(),
            register: Arc::new(RegisterCareerSite {
                transactions: store.clone(),
                discovery: sources,
                clock: clock.clone(),
                security_events: store.clone(),
                default_crawl_settings: crawl.default_site_settings,
            }),
            crawl: crawl_site,
            security_events: store.clone(),
            clock: clock.clone(),
        });
        let sessions = Arc::new(Sessions::default());
        let web = Arc::new(Web {
            ceremonies: Ceremonies { identity, relying_party: security.relying_party },
            graphql,
            graphql_maximum_bytes: settings.graphql_maximum_bytes,
            sessions: sessions.clone(),
            rate_limit: store.clone(),
            security_events: store.clone(),
            trusted_proxies: security.trusted_proxies,
            database: postgres,
            crawls: crawls.clone(),
        });
        let dispatcher = Arc::new(OutboxDispatcher {
            outbox: store.clone(),
            crypto: mail.crypto,
            transport,
            sender: mail.sender,
            clock: clock.clone(),
            policy: mail.dispatch,
            metrics: Arc::new(DispatchLog),
            shutdown: shutdown.clone(),
        });
        let maintenance = Arc::new(RunMaintenance {
            store: store.clone(),
            transactions: store.clone(),
            clock: clock.clone(),
            crawl_lease_ttl,
        });

        let schedule = Schedule { tasks: TaskTracker::new(), shutdown };
        schedule.every(crawl.scan_interval, move || {
            let crawls = crawls.clone();
            async move { crawls.scan().await }
        });
        schedule.every(mail.scan_interval, move || {
            let dispatcher = dispatcher.clone();
            async move { report("mail dispatch", dispatcher.dispatch().await) }
        });
        let runs = maintenance.clone();
        schedule.every(settings.maintenance_interval, move || {
            let runs = runs.clone();
            async move {
                report("command cleanup", runs.purge_expired_commands().await);
                report("abandoned crawl expiry", runs.expire_abandoned_crawls().await);
            }
        });
        schedule.every(security.cleanup_interval, move || {
            let (maintenance, sessions) = (maintenance.clone(), sessions.clone());
            async move {
                sessions.purge_idle();
                report("ceremony cleanup", maintenance.purge_identity_ceremonies().await);
            }
        });
        schedule.every(security.rate_cleanup_interval, move || {
            let (store, clock) = (store.clone(), clock.clone());
            async move { report("rate limit cleanup", store.purge_expired(clock.now(), RATE_CLEANUP_BATCH).await) }
        });
        Ok(Self { web, schedule })
    }

    /// Serves until `stop` completes, then finishes requests and scheduled work in progress.
    pub async fn serve(
        self,
        listener: TcpListener,
        stop: impl Future<Output = ()> + Send + 'static,
    ) -> std::io::Result<()> {
        let Schedule { tasks, shutdown } = self.schedule;
        let stopping = shutdown.clone();
        let service = router(self.web).into_make_service_with_connect_info::<SocketAddr>();
        let server = axum::serve(listener, service).with_graceful_shutdown(async move {
            stop.await;
            stopping.cancel();
        });
        let overdue = async {
            shutdown.cancelled().await;
            tokio::time::sleep(SHUTDOWN_TIMEOUT).await;
        };
        let finished = async {
            let result = server.await;
            shutdown.cancel();
            tasks.close();
            tasks.wait().await;
            result
        };
        tokio::select! {
            result = finished => result,
            () = overdue => {
                tracing::warn!("Stopped before all work finished");
                Ok(())
            }
        }
    }
}

async fn apply_migrations(options: &PgConnectOptions) -> Result<usize, StartError> {
    let mut connection = PgConnection::connect_with(options).await?;
    let applied = migrate(&mut connection).await?;
    connection.close().await?;
    Ok(applied)
}

fn report<T>(job: &str, result: finds_application::Result<T>) {
    if let Err(error) = result {
        tracing::warn!(job, %error, "Scheduled job failed");
    }
}

/// The same UUID for the same name, for idempotency keys derived from what a command is about.
fn name_uuid(name: &str) -> Uuid {
    uuid::Builder::from_md5_bytes(Md5::digest(name).into()).into_uuid()
}

pub use crypto::SystemClock;
