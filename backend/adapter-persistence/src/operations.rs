use std::collections::{BTreeMap, HashMap};

use async_trait::async_trait;
use finds_application::Result;
use finds_application::audit::*;
use finds_application::connection::{ConnectionError, ConnectionRequest, PageResult, cursor_scope};
use finds_application::crawl::{CrawlRunId, CrawlRunView, CrawlStatus, CrawlSummary};
use finds_application::ports::OperationsQueries;
use finds_domain::career::CareerSiteId;
use finds_domain::crawl::CrawlOutcome;
use finds_domain::identity::UserId;
use sqlx::Row;
use sqlx::postgres::PgRow;
use sqlx::types::Json;
use uuid::Uuid;

use crate::pages::{Clause, PageQuery, after, canonical_time, canonical_uuid, fetch_from_one_snapshot, positive_id};
use crate::timestamp::{Timestamp, at, optional_at};
use crate::{Postgres, Stored, crawl, stored};

type Page<T> = std::result::Result<PageQuery<T>, ConnectionError>;

const UNREADABLE: &str = "Stored operational data is invalid";

fn outcome(row: &PgRow) -> Stored<Option<CrawlOutcome>> {
    let outcome = row.try_get::<Option<&str>, _>("outcome")?;
    outcome.map(|name| stored(CrawlOutcome::from_name(name), UNREADABLE)).transpose()
}

fn crawl_run(row: &PgRow) -> Stored<CrawlRunView> {
    Ok(CrawlRunView {
        id: CrawlRunId::new(row.try_get("id")?)?,
        site_id: CareerSiteId::new(row.try_get("career_site_id")?)?,
        started_at: at(row, "started_at")?,
        finished_at: optional_at(row, "finished_at")?,
        outcome: outcome(row)?,
        counts: crawl::counts(row)?,
    })
}

fn crawl_status(row: &PgRow) -> Stored<CrawlStatus> {
    Ok(CrawlStatus {
        site_id: CareerSiteId::new(row.try_get("site_id")?)?,
        run_id: row.try_get::<Option<i64>, _>("run_id")?.map(CrawlRunId::new).transpose()?,
        outcome: outcome(row)?,
        finished_at: optional_at(row, "finished_at")?,
    })
}

fn audit_record(row: &PgRow) -> Stored<AuditRecord> {
    let action = stored(AuditAction::from_name(row.try_get("action")?), UNREADABLE)?;
    let Json(details): Json<BTreeMap<String, String>> = row.try_get("details")?;
    Ok(AuditRecord {
        id: row.try_get("event_id")?,
        occurred_at: at(row, "occurred_at")?,
        actor_kind: stored(AuditActorKind::from_name(row.try_get("actor_kind")?), UNREADABLE)?,
        actor_user_id: row.try_get::<Option<Uuid>, _>("actor_user_id")?.map(UserId),
        action,
        target_type: row.try_get("target_type")?,
        target_id: row.try_get("target_id")?,
        outcome: stored(AuditOutcome::from_name(row.try_get("outcome")?), UNREADABLE)?,
        details: AuditDetails::new(action, details)?,
    })
}

fn history_page(site_id: CareerSiteId, request: &ConnectionRequest) -> Page<CrawlRunView> {
    let scope = cursor_scope(&["crawl-history", "id-desc", &site_id.value().to_string()]);
    let after = after(request, &scope, positive_id)?;
    Ok(PageQuery {
        from: Clause::new("crawl_runs c"),
        join_for_returned_rows: "",
        columns: "c.*",
        condition: Clause::new("c.career_site_id = ").integer(site_id.value()),
        after: after.map(|id| Clause::new("(c.id < ").integer(id).sql(")")),
        order: "c.id DESC",
        first: request.first(),
        scope,
        node: crawl_run,
        position: |run| vec![run.id.value().to_string()],
    })
}

fn status_page(request: &ConnectionRequest) -> Page<CrawlStatus> {
    let scope = cursor_scope(&["crawl-statuses", "site-id-asc"]);
    let after = after(request, &scope, positive_id)?;
    Ok(PageQuery {
        from: Clause::new("career_sites c"),
        join_for_returned_rows: " LEFT JOIN LATERAL (
            SELECT id, outcome, finished_at FROM crawl_runs WHERE career_site_id = c.id ORDER BY id DESC LIMIT 1
          ) latest ON true",
        columns: "c.id AS site_id, latest.id AS run_id, latest.outcome, latest.finished_at",
        condition: Clause::new("true"),
        after: after.map(|id| Clause::new("(c.id > ").integer(id).sql(")")),
        order: "c.id",
        first: request.first(),
        scope,
        node: crawl_status,
        position: |status| vec![status.site_id.value().to_string()],
    })
}

fn audit_page(filter: &AuditFilter, request: &ConnectionRequest) -> Page<AuditRecord> {
    let actor_user_id = filter.actor_user_id.map(|id| id.0.to_string()).unwrap_or_default();
    let from = filter.from.map(|from| from.to_string()).unwrap_or_default();
    let until = filter.until.map(|until| until.to_string()).unwrap_or_default();
    let scope = cursor_scope(&[
        "audit",
        "occurred-desc-event-desc",
        &actor_user_id,
        filter.actor_kind.map_or("", |kind| kind.name()),
        filter.action.map_or("", |action| action.name()),
        filter.target_type.as_deref().unwrap_or_default(),
        filter.target_id.as_deref().unwrap_or_default(),
        &from,
        &until,
    ]);
    let after = after(request, &scope, |[time, id]: [String; 2]| Some((canonical_time(&time)?, canonical_uuid(&id)?)))?;
    let conditions = [
        filter.actor_user_id.map(|id| Clause::new("a.actor_user_id = ").uuid(id.0)),
        filter.actor_kind.map(|kind| Clause::new("a.actor_kind = ").text(kind.name())),
        filter.action.map(|action| Clause::new("a.action = ").text(action.name())),
        filter.target_type.clone().map(|kind| Clause::new("a.target_type = ").text(kind)),
        filter.target_id.clone().map(|id| Clause::new("a.target_id = ").text(id)),
        filter.from.map(|from| Clause::new("a.occurred_at >= ").time(Timestamp(from))),
        filter.until.map(|until| Clause::new("a.occurred_at < ").time(Timestamp(until))),
    ];
    Ok(PageQuery {
        from: Clause::new("audit_events a"),
        join_for_returned_rows: "",
        columns: "a.*",
        condition: conditions.into_iter().flatten().fold(Clause::new("true"), Clause::and),
        after: after
            .map(|(time, id)| Clause::new("(a.occurred_at, a.event_id) < (").time(time).sql(", ").uuid(id).sql(")")),
        order: "a.occurred_at DESC, a.event_id DESC",
        first: request.first(),
        scope,
        node: audit_record,
        position: |event| vec![event.occurred_at.to_string(), event.id.to_string()],
    })
}

impl Postgres {
    async fn load_summaries(&self, ids: &[CareerSiteId]) -> Stored<Vec<Option<CrawlSummary>>> {
        let keys: Vec<i64> = ids.iter().map(|id| id.value()).collect();
        let query = sqlx::query(
            "SELECT DISTINCT ON (career_site_id) career_site_id, outcome, finished_at FROM crawl_runs
             WHERE career_site_id = ANY($1) AND finished_at IS NOT NULL
             ORDER BY career_site_id, finished_at DESC, id DESC",
        );
        let mut summaries = HashMap::new();
        for row in &query.bind(keys).fetch_all(&self.pool).await? {
            let summary = CrawlSummary { outcome: outcome(row)?, finished_at: optional_at(row, "finished_at")? };
            summaries.insert(row.try_get::<i64, _>("career_site_id")?, summary);
        }
        Ok(ids.iter().map(|id| summaries.get(&id.value()).cloned()).collect())
    }

    async fn load_runs(&self, ids: &[CrawlRunId]) -> Stored<Vec<Option<CrawlRunView>>> {
        let keys: Vec<i64> = ids.iter().map(|id| id.value()).collect();
        let query = sqlx::query("SELECT * FROM crawl_runs WHERE id = ANY($1)").bind(keys);
        let mut runs = HashMap::new();
        for row in &query.fetch_all(&self.pool).await? {
            let run = crawl_run(row)?;
            runs.insert(run.id, run);
        }
        Ok(ids.iter().map(|id| runs.get(id).cloned()).collect())
    }

    async fn load_audit_events(&self, ids: &[Uuid]) -> Stored<Vec<Option<AuditRecord>>> {
        let query = sqlx::query("SELECT * FROM audit_events WHERE event_id = ANY($1)").bind(ids);
        let mut events = HashMap::new();
        for row in &query.fetch_all(&self.pool).await? {
            let event = audit_record(row)?;
            events.insert(event.id, event);
        }
        Ok(ids.iter().map(|id| events.get(id).cloned()).collect())
    }
}

#[async_trait]
impl OperationsQueries for Postgres {
    async fn crawl_summaries(&self, ids: &[CareerSiteId]) -> Result<Vec<Option<CrawlSummary>>> {
        Ok(self.load_summaries(ids).await?)
    }

    async fn crawl_history(&self, keys: &[(CareerSiteId, ConnectionRequest)]) -> Result<Vec<PageResult<CrawlRunView>>> {
        Ok(fetch_from_one_snapshot(
            &self.pool,
            keys.iter().map(|(site_id, page)| history_page(*site_id, page)).collect(),
        )
        .await?)
    }

    async fn crawl_statuses(&self, pages: &[ConnectionRequest]) -> Result<Vec<PageResult<CrawlStatus>>> {
        Ok(fetch_from_one_snapshot(&self.pool, pages.iter().map(status_page).collect()).await?)
    }

    async fn crawl_runs(&self, ids: &[CrawlRunId]) -> Result<Vec<Option<CrawlRunView>>> {
        Ok(self.load_runs(ids).await?)
    }

    async fn audit_pages(&self, keys: &[(AuditFilter, ConnectionRequest)]) -> Result<Vec<PageResult<AuditRecord>>> {
        Ok(fetch_from_one_snapshot(&self.pool, keys.iter().map(|(filter, page)| audit_page(filter, page)).collect())
            .await?)
    }

    async fn audit_events(&self, ids: &[Uuid]) -> Result<Vec<Option<AuditRecord>>> {
        Ok(self.load_audit_events(ids).await?)
    }
}
