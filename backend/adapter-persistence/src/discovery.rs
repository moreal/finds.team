use std::collections::HashMap;

use async_trait::async_trait;
use finds_application::Result;
use finds_application::connection::{ConnectionError, ConnectionRequest, PageResult, cursor_scope};
use finds_application::ports::*;
use finds_domain::career::{CareerSite, CareerSiteId};
use finds_domain::posting::{JobPosting, JobPostingId, SkillDefinition, SkillTaxonomy};
use finds_domain::search::{CanonicalSkill, Filter};
use finds_domain::text::trim;
use sqlx::Row;
use sqlx::postgres::PgRow;

use crate::crawl::career_site;
use crate::pages::{
    Clause, PageQuery, after, canonical_id, canonical_time, connection, fetch_from_one_snapshot, positive_id,
};
use crate::postings::{job_posting, posting_columns};
use crate::timestamp::Timestamp;
use crate::{Postgres, Stored, stored};

type Page<T> = std::result::Result<PageQuery<T>, ConnectionError>;

fn condition(filter: &Filter) -> Clause {
    let group = |filters: &[Filter], empty, separator| {
        let mut filters = filters.iter();
        let Some(first) = filters.next() else { return Clause::new(empty) };
        let first = Clause::new("(").clause(condition(first));
        filters.fold(first, |clause, filter| clause.sql(separator).clause(condition(filter))).sql(")")
    };
    match filter {
        Filter::AtSite(id) => Clause::new("j.career_site_id = ").integer(id.value()),
        Filter::TextContains(query) => Clause::new("(strpos(lower(j.title), ")
            .text(query.folded())
            .sql(") > 0 OR strpos(lower(j.description_text), ")
            .text(query.folded())
            .sql(") > 0)"),
        Filter::HasStatus(status) => Clause::new("j.status = ").text(status.name()),
        Filter::UpdatedAfter(instant) => Clause::new("j.updated_at > ").time(Timestamp(*instant)),
        Filter::HasSkill { skill, level } => {
            let clause = Clause::new(
                "(j.taxonomy_version IS NOT NULL AND EXISTS (
                   SELECT 1 FROM posting_skills s WHERE s.job_posting_id = j.id AND s.canonical_slug = ",
            )
            .text(skill.slug());
            match level {
                Some(level) => clause.sql(" AND s.requirement_level = ").text(level.name()).sql("))"),
                None => clause.sql("))"),
            }
        }
        // `=` yields NULL for unclassified postings, which `NOT` would keep out of the result.
        Filter::HasRole(role) => Clause::new("(j.role_category IS NOT DISTINCT FROM ").text(role.name()).sql(")"),
        Filter::HasEmployment(employment) => {
            Clause::new("(j.employment_type IS NOT DISTINCT FROM ").text(employment.name()).sql(")")
        }
        Filter::HasRemotePolicy(policy) => {
            Clause::new("(j.remote_policy IS NOT DISTINCT FROM ").text(policy.name()).sql(")")
        }
        Filter::AtLocation(key) => {
            Clause::new("(j.location_search_value IS NOT DISTINCT FROM ").text(key.as_str()).sql(")")
        }
        Filter::Not(inner) => condition(inner).negated(),
        Filter::And(all) => group(all, "true", " AND "),
        Filter::Or(any) => group(any, "false", " OR "),
    }
}

fn cursor_key(filter: &Filter) -> String {
    let group = |kind, filters: &[Filter]| {
        let mut keys: Vec<String> = filters.iter().map(cursor_key).collect();
        keys.sort();
        let parts: Vec<&str> = [kind].into_iter().chain(keys.iter().map(String::as_str)).collect();
        cursor_scope(&parts)
    };
    match filter {
        Filter::AtSite(id) => cursor_scope(&["site", &id.value().to_string()]),
        Filter::TextContains(query) => cursor_scope(&["text", &query.folded()]),
        Filter::HasStatus(status) => cursor_scope(&["status", status.name()]),
        Filter::UpdatedAfter(instant) => cursor_scope(&["updated-after", &instant.to_string()]),
        Filter::HasSkill { skill, level } => {
            cursor_scope(&["skill", skill.slug(), level.map_or("", |level| level.name())])
        }
        Filter::HasRole(role) => cursor_scope(&["role", role.name()]),
        Filter::HasEmployment(employment) => cursor_scope(&["employment", employment.name()]),
        Filter::HasRemotePolicy(policy) => cursor_scope(&["remote", policy.name()]),
        Filter::AtLocation(key) => cursor_scope(&["location", key.as_str()]),
        Filter::Not(inner) => cursor_scope(&["not", &cursor_key(inner)]),
        Filter::And(all) => group("and", all),
        Filter::Or(any) => group("or", any),
    }
}

fn open_with_skill(skill: CanonicalSkill) -> Clause {
    Clause::new("j.status = 'OPEN'").and(condition(&Filter::HasSkill { skill, level: None }))
}

fn posting_page(filter: Filter, request: &ConnectionRequest) -> Page<JobPosting> {
    let filter = filter.normalize();
    let scope = cursor_scope(&["postings", "updated-desc", &cursor_key(&filter)]);
    let after = after(request, &scope, |[time, id]: [String; 2]| Some((canonical_time(&time)?, canonical_id(&id)?)))?;
    Ok(PageQuery {
        from: Clause::new("job_postings j"),
        join_for_returned_rows: "",
        columns: posting_columns!(),
        condition: condition(&filter),
        after: after
            .map(|(time, id)| Clause::new("(j.updated_at, j.id) < (").time(time).sql(", ").integer(id).sql(")")),
        order: "j.updated_at DESC, j.id DESC",
        first: request.first(),
        scope,
        node: job_posting,
        position: |posting| vec![posting.times().updated_at.to_string(), posting.id.value().to_string()],
    })
}

fn site_page(condition: Clause, scope: String, request: &ConnectionRequest) -> Page<CareerSite> {
    let after = after(request, &scope, positive_id)?;
    Ok(PageQuery {
        from: Clause::new("career_sites c"),
        join_for_returned_rows: "",
        columns: "c.*",
        condition,
        after: after.map(|id| Clause::new("(c.id > ").integer(id).sql(")")),
        order: "c.id",
        first: request.first(),
        scope,
        node: career_site,
        position: |site| vec![site.id.value().to_string()],
    })
}

fn company_page(skill: CanonicalSkill, request: &ConnectionRequest) -> Page<CareerSite> {
    let condition = Clause::new("EXISTS (SELECT 1 FROM job_postings j WHERE j.career_site_id = c.id AND ")
        .clause(open_with_skill(skill))
        .sql(")");
    site_page(condition, cursor_scope(&["skill-companies", "id-asc", skill.slug()]), request)
}

fn related_page(skill: CanonicalSkill, request: &ConnectionRequest) -> Page<&'static SkillDefinition> {
    let scope = cursor_scope(&["related-skills", "slug-asc", skill.slug()]);
    let after = after(request, &scope, known_slug)?;
    let catalog = SkillTaxonomy::v1().skills().iter().map(|skill| skill.slug().to_owned()).collect();
    Ok(PageQuery {
        from: Clause::new(
            "(SELECT DISTINCT related.canonical_slug AS slug
              FROM posting_skills related JOIN job_postings j ON j.id = related.job_posting_id
              WHERE ",
        )
        .clause(open_with_skill(skill))
        .sql(" AND related.canonical_slug <> ")
        .text(skill.slug())
        .sql(" AND related.canonical_slug = ANY(")
        .texts(catalog)
        .sql(")) candidate"),
        join_for_returned_rows: "",
        columns: "candidate.slug",
        condition: Clause::new("true"),
        after: after.map(|slug| Clause::new("(candidate.slug > ").text(slug).sql(")")),
        order: "candidate.slug",
        first: request.first(),
        scope,
        node: related_skill,
        position: slug_position,
    })
}

fn known_slug([slug]: [String; 1]) -> Option<&'static str> {
    SkillTaxonomy::v1().skill(&slug).map(SkillDefinition::slug)
}

fn related_skill(row: &PgRow) -> Stored<&'static SkillDefinition> {
    stored(SkillTaxonomy::v1().skill(row.try_get("slug")?), "Unknown canonical skill")
}

fn slug_position(skill: &&'static SkillDefinition) -> Vec<String> {
    vec![skill.slug().to_owned()]
}

impl Postgres {
    async fn load_site_by_slug(&self, slug: &str) -> Stored<Option<CareerSite>> {
        let query = sqlx::query("SELECT * FROM career_sites WHERE slug = $1").bind(slug);
        query.fetch_optional(&self.pool).await?.as_ref().map(career_site).transpose()
    }

    async fn load_postings(&self, ids: &[JobPostingId]) -> Stored<Vec<Option<JobPosting>>> {
        let keys: Vec<i64> = ids.iter().map(|id| id.value()).collect();
        let query = sqlx::query(concat!("SELECT ", posting_columns!(), " FROM job_postings j WHERE j.id = ANY($1)"));
        let rows = query.bind(keys).fetch_all(&self.pool).await?;
        let mut postings = HashMap::new();
        for row in &rows {
            let posting = job_posting(row)?;
            postings.insert(posting.id, posting);
        }
        Ok(ids.iter().map(|id| postings.get(id).cloned()).collect())
    }

    async fn load_sites(&self, ids: &[CareerSiteId]) -> Stored<Vec<Option<CareerSite>>> {
        let keys: Vec<i64> = ids.iter().map(|id| id.value()).collect();
        let query = sqlx::query("SELECT * FROM career_sites WHERE id = ANY($1)").bind(keys);
        let mut sites = HashMap::new();
        for row in &query.fetch_all(&self.pool).await? {
            let site = career_site(row)?;
            sites.insert(site.id, site);
        }
        Ok(ids.iter().map(|id| sites.get(id).cloned()).collect())
    }

    async fn count_requirements(&self, skills: &[CanonicalSkill]) -> Stored<Vec<SkillRequirementCounts>> {
        let slugs: Vec<&str> = skills.iter().map(|skill| skill.slug()).collect();
        let rows: Vec<(String, i64, i64, i64)> = sqlx::query_as(
            "SELECT s.canonical_slug,
               count(*) FILTER (WHERE s.requirement_level = 'REQUIRED'),
               count(*) FILTER (WHERE s.requirement_level = 'PREFERRED'),
               count(*) FILTER (WHERE s.requirement_level = 'MENTIONED')
             FROM posting_skills s JOIN job_postings j ON j.id = s.job_posting_id
             WHERE s.canonical_slug = ANY($1) AND j.status = 'OPEN' AND j.taxonomy_version IS NOT NULL
             GROUP BY s.canonical_slug",
        )
        .bind(slugs)
        .fetch_all(&self.pool)
        .await?;
        let count = |skill: &CanonicalSkill| {
            let row = rows.iter().find(|(slug, ..)| slug == skill.slug());
            let (required, preferred, mentioned) = row.map_or((0, 0, 0), |(_, a, b, c)| (*a, *b, *c));
            SkillRequirementCounts { required, preferred, mentioned }
        };
        Ok(skills.iter().map(count).collect())
    }
}

fn skill_catalog(query: &str, request: &ConnectionRequest) -> Stored<PageResult<&'static SkillDefinition>> {
    let search = trim(query).to_lowercase();
    let scope = cursor_scope(&["skills", "slug-asc", &search]);
    let after = match after(request, &scope, known_slug) {
        Ok(after) => after.unwrap_or(""),
        Err(error) => return Ok(Err(error)),
    };
    let mut catalog: Vec<_> = SkillTaxonomy::v1()
        .skills()
        .iter()
        .filter(|skill| {
            let mut names = skill.aliases().iter().map(String::as_str).chain([skill.slug()]);
            names.any(|name| name.to_lowercase().contains(&search))
        })
        .collect();
    catalog.sort_by_key(|skill| skill.slug());
    let total = i64::try_from(catalog.len()).unwrap_or(i64::MAX);
    let start = catalog.partition_point(|skill| skill.slug() <= after);
    let nodes = catalog.into_iter().skip(start).take(request.first() as usize + 1).collect();
    connection(nodes, request.first(), total, start > 0, &scope, slug_position).map(Ok)
}

#[async_trait]
impl DiscoveryQueries for Postgres {
    async fn site_by_slug(&self, slug: &str) -> Result<Option<CareerSite>> {
        Ok(self.load_site_by_slug(slug).await?)
    }

    async fn career_sites(&self, page: &ConnectionRequest) -> Result<PageResult<CareerSite>> {
        let page = site_page(Clause::new("true"), cursor_scope(&["sites", "id-asc"]), page);
        let page = fetch_from_one_snapshot(&self.pool, vec![page]).await?.pop();
        Ok(stored(page, "Page is missing")?)
    }

    async fn skills(
        &self,
        query: Option<&str>,
        page: &ConnectionRequest,
    ) -> Result<PageResult<&'static SkillDefinition>> {
        Ok(skill_catalog(query.unwrap_or_default(), page)?)
    }

    async fn postings_by_id(&self, ids: &[JobPostingId]) -> Result<Vec<Option<JobPosting>>> {
        Ok(self.load_postings(ids).await?)
    }

    async fn sites_by_id(&self, ids: &[CareerSiteId]) -> Result<Vec<Option<CareerSite>>> {
        Ok(self.load_sites(ids).await?)
    }

    async fn posting_pages(&self, keys: &[(Filter, ConnectionRequest)]) -> Result<Vec<PageResult<JobPosting>>> {
        let pages = keys.iter().map(|(filter, page)| posting_page(filter.clone(), page)).collect();
        Ok(fetch_from_one_snapshot(&self.pool, pages).await?)
    }

    async fn skill_companies(
        &self,
        keys: &[(CanonicalSkill, ConnectionRequest)],
    ) -> Result<Vec<PageResult<CareerSite>>> {
        Ok(fetch_from_one_snapshot(&self.pool, keys.iter().map(|(skill, page)| company_page(*skill, page)).collect())
            .await?)
    }

    async fn related_skills(
        &self,
        keys: &[(CanonicalSkill, ConnectionRequest)],
    ) -> Result<Vec<PageResult<&'static SkillDefinition>>> {
        Ok(fetch_from_one_snapshot(&self.pool, keys.iter().map(|(skill, page)| related_page(*skill, page)).collect())
            .await?)
    }

    async fn requirement_counts(&self, skills: &[CanonicalSkill]) -> Result<Vec<SkillRequirementCounts>> {
        Ok(self.count_requirements(skills).await?)
    }
}
