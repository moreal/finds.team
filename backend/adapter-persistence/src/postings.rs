use finds_domain::career::CareerSiteId;
use finds_domain::crawl::{PostingRef, PostingUpdate, SyncPlan};
use finds_domain::posting::*;
use finds_domain::time::Instant;
use serde_json::{Value, json};
use sqlx::postgres::{PgArguments, PgRow};
use sqlx::query::Query;
use sqlx::types::Json;
use sqlx::{PgConnection, Row};

use crate::timestamp::{Timestamp, at, optional_at};
use crate::{Postgres, Stored, ensure, stored};

/// Reads a posting `j` with its skills in one statement, and therefore from one snapshot.
macro_rules! posting_columns {
    () => {
        "j.*, (
           SELECT coalesce(jsonb_agg(
             jsonb_build_array(s.canonical_slug, coalesce(s.mention_text, s.skill), s.requirement_level)
             ORDER BY s.mention_order, s.skill), '[]')
           FROM posting_skills s WHERE s.job_posting_id = j.id
         ) AS skill_mentions"
    };
}
pub(crate) use posting_columns;

const UNREADABLE: &str = "Stored posting is invalid";

type Statement<'q> = Query<'q, sqlx::Postgres, PgArguments>;

impl Postgres {
    pub(crate) async fn load_site_postings(&self, site_id: CareerSiteId) -> Stored<Vec<JobPosting>> {
        let query = sqlx::query(concat!(
            "SELECT ",
            posting_columns!(),
            " FROM job_postings j WHERE j.career_site_id = $1 ORDER BY j.id"
        ));
        query.bind(site_id.value()).fetch_all(&self.pool).await?.iter().map(job_posting).collect()
    }
}

pub(crate) async fn apply(connection: &mut PgConnection, site_id: CareerSiteId, plan: &SyncPlan) -> Stored<()> {
    for insertion in &plan.insert {
        let query = sqlx::query_scalar(
            "INSERT INTO job_postings
               (external_key, career_site_id, title, description_text, canonical_url, employment_hint, location_hint,
                remote_hint, source_updated_at, content_hash, status, consecutive_misses, first_seen_at, last_seen_at,
                updated_at)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, 'OPEN', 0, $11, $11, $11) RETURNING id",
        );
        let raw = &insertion.raw;
        let id = query
            .bind(raw.external_key())
            .bind(site_id.value())
            .bind(raw.title())
            .bind(&raw.description_text)
            .bind(raw.canonical_url.as_str())
            .bind(&raw.employment_hint)
            .bind(&raw.location_hint)
            .bind(&raw.remote_hint)
            .bind(raw.source_updated_at.map(Timestamp))
            .bind(&insertion.content_hash)
            .bind(Timestamp(insertion.observed_at))
            .fetch_one(&mut *connection)
            .await?;
        classify(connection, id, raw).await?;
    }
    for update in &plan.update {
        let query = sqlx::query(
            "UPDATE job_postings SET title = $4, description_text = $5, canonical_url = $6, employment_hint = $7,
               location_hint = $8, remote_hint = $9, source_updated_at = $10, content_hash = $11,
               last_seen_at = $12, updated_at = $12, consecutive_misses = 0
             WHERE id = $1 AND career_site_id = $2 AND external_key = $3 AND status = 'OPEN'",
        );
        rewrite(connection, query, site_id, update).await?;
    }
    for touch in &plan.touch {
        let query = sqlx::query(
            "UPDATE job_postings j SET last_seen_at = $4, consecutive_misses = 0
             WHERE id = $1 AND career_site_id = $2 AND external_key = $3 AND status = 'OPEN' RETURNING j.*",
        );
        let row = owned(query, site_id, &touch.posting)
            .bind(Timestamp(touch.observed_at))
            .fetch_optional(&mut *connection)
            .await?;
        // Classifies again, so that unchanged postings also pick up a newer taxonomy.
        let raw = raw_posting(&stored(row, STALE)?)?;
        classify(connection, touch.posting.id.value(), &raw).await?;
    }
    for miss in &plan.mark_missing {
        let query = sqlx::query(
            "UPDATE job_postings SET consecutive_misses = $4
             WHERE id = $1 AND career_site_id = $2 AND external_key = $3 AND status = 'OPEN'",
        );
        execute_one(connection, owned(query, site_id, &miss.posting).bind(misses(miss.consecutive_misses)?)).await?;
    }
    for closure in &plan.close {
        let query = sqlx::query(
            "UPDATE job_postings SET status = 'CLOSED', closed_at = $5, consecutive_misses = $4
             WHERE id = $1 AND career_site_id = $2 AND external_key = $3 AND status = 'OPEN'",
        );
        let query = owned(query, site_id, &closure.posting)
            .bind(misses(closure.consecutive_misses)?)
            .bind(Timestamp(closure.closed_at));
        execute_one(connection, query).await?;
    }
    for reopen in &plan.reopen {
        let query = sqlx::query(
            "UPDATE job_postings SET title = $4, description_text = $5, canonical_url = $6, employment_hint = $7,
               location_hint = $8, remote_hint = $9, source_updated_at = $10, content_hash = $11,
               last_seen_at = $12, updated_at = $12, consecutive_misses = 0, status = 'OPEN', closed_at = NULL
             WHERE id = $1 AND career_site_id = $2 AND external_key = $3 AND status = 'CLOSED'",
        );
        rewrite(connection, query, site_id, reopen).await?;
    }
    Ok(())
}

const STALE: &str = "Posting no longer has its expected owner and state";

fn misses(value: u32) -> Stored<i32> {
    stored(i32::try_from(value).ok(), "Posting has too many misses")
}

fn owned<'q>(query: Statement<'q>, site_id: CareerSiteId, posting: &'q PostingRef) -> Statement<'q> {
    query.bind(posting.id.value()).bind(site_id.value()).bind(&posting.external_key)
}

async fn execute_one(connection: &mut PgConnection, query: Statement<'_>) -> Stored<()> {
    ensure(query.execute(connection).await?.rows_affected() == 1, STALE)
}

async fn rewrite<'q>(
    connection: &mut PgConnection,
    query: Statement<'q>,
    site_id: CareerSiteId,
    update: &'q PostingUpdate,
) -> Stored<()> {
    let raw = &update.raw;
    let query = owned(query, site_id, &update.posting)
        .bind(raw.title())
        .bind(&raw.description_text)
        .bind(raw.canonical_url.as_str())
        .bind(&raw.employment_hint)
        .bind(&raw.location_hint)
        .bind(&raw.remote_hint)
        .bind(raw.source_updated_at.map(Timestamp))
        .bind(&update.content_hash)
        .bind(Timestamp(update.observed_at));
    execute_one(connection, query).await?;
    classify(connection, update.posting.id.value(), raw).await
}

async fn classify(connection: &mut PgConnection, id: i64, raw: &RawPosting) -> Stored<()> {
    let classification = classify_posting(raw, SkillTaxonomy::v1());
    let unknown: Vec<Value> = classification
        .skills
        .iter()
        .filter(|mention| mention.slug.is_none())
        .map(|mention| json!({ "text": mention.text, "level": mention.level.name() }))
        .collect();
    let location = classification.location.as_ref();
    sqlx::query(
        "UPDATE job_postings SET taxonomy_version = $2, role_category = $3, employment_type = $4, remote_policy = $5,
           location_display_name = $6, location_search_value = $7, unknown_skill_mentions = $8
         WHERE id = $1",
    )
    .bind(id)
    .bind(classification.taxonomy_version)
    .bind(classification.role.value.name())
    .bind(classification.employment.value.name())
    .bind(classification.remote.value.name())
    .bind(location.map(|location| &location.display_name))
    .bind(location.map(|location| &location.search_value))
    .bind(Json(unknown))
    .execute(&mut *connection)
    .await?;
    sqlx::query("DELETE FROM posting_skills WHERE job_posting_id = $1").bind(id).execute(&mut *connection).await?;
    let mut slugs = Vec::new();
    let mut texts = Vec::new();
    let mut levels = Vec::new();
    for mention in &classification.skills {
        if let Some(slug) = &mention.slug {
            slugs.push(slug.as_str());
            texts.push(mention.text.as_str());
            levels.push(mention.level.name());
        }
    }
    sqlx::query(
        "INSERT INTO posting_skills
           (job_posting_id, skill, canonical_slug, mention_text, requirement_level, mention_order)
         SELECT $1, slug, slug, mention, level, position - 1
         FROM unnest($2::text[], $3::text[], $4::text[]) WITH ORDINALITY AS m(slug, mention, level, position)",
    )
    .bind(id)
    .bind(slugs)
    .bind(texts)
    .bind(levels)
    .execute(connection)
    .await?;
    Ok(())
}

fn raw_posting(row: &PgRow) -> Stored<RawPosting> {
    let mut raw = RawPosting::new(
        row.try_get("external_key")?,
        row.try_get("title")?,
        row.try_get("description_text")?,
        PostingUrl::parse(row.try_get("canonical_url")?)?,
    )?;
    raw.employment_hint = row.try_get("employment_hint")?;
    raw.location_hint = row.try_get("location_hint")?;
    raw.remote_hint = row.try_get("remote_hint")?;
    raw.source_updated_at = optional_at(row, "source_updated_at")?;
    Ok(raw)
}

/// Decodes a row selected with [`posting_columns`].
pub(crate) fn job_posting(row: &PgRow) -> Stored<JobPosting> {
    let raw = raw_posting(row)?;
    let classification = classification(row, &raw)?;
    let updated_at: Instant = at(row, "updated_at")?;
    let times = PostingTimes {
        first_seen_at: at(row, "first_seen_at")?,
        last_seen_at: at(row, "last_seen_at")?,
        updated_at,
        closed_at: optional_at(row, "closed_at")?,
    };
    Ok(JobPosting::new(
        JobPostingId::new(row.try_get("id")?)?,
        CareerSiteId::new(row.try_get("career_site_id")?)?,
        raw,
        row.try_get("content_hash")?,
        row.try_get::<i32, _>("consecutive_misses")?.unsigned_abs(),
        times,
        classification,
    )?)
}

fn classification(row: &PgRow, raw: &RawPosting) -> Stored<Option<PostingClassification>> {
    let Some(taxonomy_version) = row.try_get("taxonomy_version")? else { return Ok(None) };
    let level = |name: &str| stored(SkillRequirementLevel::from_name(name), UNREADABLE);
    let Json(known): Json<Vec<(Option<String>, String, String)>> = row.try_get("skill_mentions")?;
    let mut skills = known
        .into_iter()
        .map(|(slug, text, name)| Ok(SkillMention { slug, text, level: level(&name)? }))
        .collect::<Stored<Vec<_>>>()?;
    let Json(unknown): Json<Vec<Value>> = row.try_get("unknown_skill_mentions")?;
    for mention in &unknown {
        let field = |name: &str| stored(mention.get(name).and_then(Value::as_str), UNREADABLE);
        skills.push(SkillMention { slug: None, text: field("text")?.to_owned(), level: level(field("level")?)? });
    }
    let location = match row.try_get("location_display_name")? {
        Some(display_name) => {
            Some(NormalizedLocation { display_name, search_value: row.try_get("location_search_value")? })
        }
        None => None,
    };
    let role = stored(RoleCategory::from_name(row.try_get("role_category")?), UNREADABLE)?;
    let employment = stored(EmploymentType::from_name(row.try_get("employment_type")?), UNREADABLE)?;
    let remote = stored(RemotePolicy::from_name(row.try_get("remote_policy")?), UNREADABLE)?;
    Ok(Some(PostingClassification {
        taxonomy_version,
        skills,
        role: ClassifiedValue { value: role, raw_value: Some(raw.title().to_owned()) },
        employment: ClassifiedValue { value: employment, raw_value: raw.employment_hint.clone() },
        remote: ClassifiedValue { value: remote, raw_value: raw.remote_hint.clone() },
        location,
    }))
}
