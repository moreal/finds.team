use finds_domain::posting::{ClassifiedValue, JobPosting as Posting, JobPostingId, PostingStatus as Status};
use finds_domain::posting::{SkillDefinition, SkillMention, SkillTaxonomy};
use finds_domain::search::{CanonicalSkill, Filter};
use necrassrs::{GraphQLInput, Id, Resolver, Stored};

use crate::accounts::User;
use crate::connection::{CareerSiteConnection, JobPostingConnection, SkillConnection, connection, page};
use crate::error::{Rejection, Result, internal};
use crate::fields::{Args, Resolved, optional, stored};
use crate::filters::posting_filter;
use crate::generated::fields;
use crate::generated::types::{EmploymentType, Node, PostingStatus, RemotePolicy, RoleCategory, SkillRequirementLevel};
use crate::ids::NodeId;
use crate::operations::{audit_event, crawl_run};
use crate::scalars::DateTime;
use crate::sites::{CareerSite, career_site};
use crate::{Query, RequestScope};

const APPEND_ONLY_SKILL_NODES: [&str; 41] = [
    "kotlin",
    "java",
    "spring",
    "javascript",
    "typescript",
    "react",
    "vue",
    "solidjs",
    "nodejs",
    "python",
    "django",
    "fastapi",
    "go",
    "rust",
    "c",
    "cpp",
    "csharp",
    "dotnet",
    "swift",
    "ios",
    "android",
    "flutter",
    "postgresql",
    "mysql",
    "redis",
    "mongodb",
    "kafka",
    "aws",
    "gcp",
    "azure",
    "docker",
    "kubernetes",
    "terraform",
    "linux",
    "git",
    "graphql",
    "rest",
    "spark",
    "airflow",
    "pytorch",
    "tensorflow",
];

#[derive(Clone)]
pub struct Skill {
    pub id: Stored<Id>,
    pub slug: String,
    pub displayName: String,
}

impl From<&'static SkillDefinition> for Skill {
    fn from(skill: &'static SkillDefinition) -> Self {
        Self {
            id: stored(skill_node(skill.slug()).map(Id::from)),
            slug: skill.slug().into(),
            displayName: skill.display_name().into(),
        }
    }
}

fn skill_node(slug: &str) -> Result<NodeId> {
    let index = APPEND_ONLY_SKILL_NODES.iter().position(|known| *known == slug);
    let index = index.ok_or_else(|| internal("Skill lacks a stable node identity"))?;
    Ok(NodeId::Skill(u32::try_from(index + 1).map_err(internal)?))
}

impl Skill {
    fn by_slug(slug: &str) -> Result<Self> {
        Ok(SkillTaxonomy::v1().skill(slug).map(Self::from).ok_or(Rejection::UNKNOWN_SKILL)?)
    }

    fn by_node(id: u32) -> Result<Self> {
        let slug = APPEND_ONLY_SKILL_NODES.get(id as usize - 1).ok_or(Rejection::NODE_UNAVAILABLE)?;
        Self::by_slug(slug)
    }

    fn canonical(&self) -> Result<CanonicalSkill> {
        CanonicalSkill::new(&self.slug).map_err(internal)
    }
}

impl Resolver<fields::Skill::companies, RequestScope> for Skill {
    type Output = CareerSiteConnection;

    async fn resolve(&self, scope: &RequestScope, args: Args<fields::Skill::companies>) -> Resolved<Self::Output> {
        connection(async {
            scope.loaders.skill_companies.load_page((self.canonical()?, page(args.first, args.after)?)).await
        })
        .await
    }
}

impl Resolver<fields::Skill::openPostings, RequestScope> for Skill {
    type Output = JobPostingConnection;

    async fn resolve(&self, scope: &RequestScope, args: Args<fields::Skill::openPostings>) -> Resolved<Self::Output> {
        let filter = Filter::HasSkill { skill: self.canonical()?, level: None };
        open_postings(scope, filter, args.first, args.after).await
    }
}

impl Resolver<fields::Skill::requirementCounts, RequestScope> for Skill {
    type Output = SkillRequirementCounts;

    async fn resolve(&self, scope: &RequestScope, _: Args<fields::Skill::requirementCounts>) -> Resolved<Self::Output> {
        let counts = scope.loaders.requirement_counts.load(self.canonical()?).await?;
        Ok(SkillRequirementCounts {
            required: counts.required.try_into().map_err(internal)?,
            preferred: counts.preferred.try_into().map_err(internal)?,
            mentioned: counts.mentioned.try_into().map_err(internal)?,
        })
    }
}

impl Resolver<fields::Skill::relatedSkills, RequestScope> for Skill {
    type Output = SkillConnection;

    async fn resolve(&self, scope: &RequestScope, args: Args<fields::Skill::relatedSkills>) -> Resolved<Self::Output> {
        connection(async {
            scope.loaders.related_skills.load_page((self.canonical()?, page(args.first, args.after)?)).await
        })
        .await
    }
}

pub struct SkillRequirementCounts {
    pub required: i32,
    pub preferred: i32,
    pub mentioned: i32,
}

#[derive(Clone)]
pub struct ClassifiedRole {
    pub value: RoleCategory,
    pub rawValue: Option<String>,
}

#[derive(Clone)]
pub struct ClassifiedEmployment {
    pub value: EmploymentType,
    pub rawValue: Option<String>,
}

#[derive(Clone)]
pub struct ClassifiedRemotePolicy {
    pub value: RemotePolicy,
    pub rawValue: Option<String>,
}

#[derive(Clone)]
pub struct NormalizedLocation {
    pub displayName: String,
    pub searchValue: String,
}

#[derive(Clone)]
pub struct PostingSkill {
    slug: Option<String>,
    pub text: String,
    pub level: SkillRequirementLevel,
}

impl From<SkillMention> for PostingSkill {
    fn from(mention: SkillMention) -> Self {
        Self { slug: mention.slug, text: mention.text, level: mention.level.into() }
    }
}

impl Resolver<fields::PostingSkill::skill, RequestScope> for PostingSkill {
    type Output = Option<Skill>;

    async fn resolve(&self, _: &RequestScope, _: Args<fields::PostingSkill::skill>) -> Resolved<Self::Output> {
        Ok(self.slug.as_deref().map(Skill::by_slug).transpose()?)
    }
}

#[derive(Clone)]
pub struct PostingClassification {
    pub taxonomyVersion: i32,
    pub skills: Vec<PostingSkill>,
    pub role: ClassifiedRole,
    pub employment: ClassifiedEmployment,
    pub remote: ClassifiedRemotePolicy,
    pub location: Option<NormalizedLocation>,
}

impl From<finds_domain::posting::PostingClassification> for PostingClassification {
    fn from(classification: finds_domain::posting::PostingClassification) -> Self {
        let ClassifiedValue { value: role, raw_value: raw_role } = classification.role;
        let ClassifiedValue { value: employment, raw_value: raw_employment } = classification.employment;
        let ClassifiedValue { value: remote, raw_value: raw_remote } = classification.remote;
        Self {
            taxonomyVersion: classification.taxonomy_version,
            skills: classification.skills.into_iter().map(Into::into).collect(),
            role: ClassifiedRole { value: role.into(), rawValue: raw_role },
            employment: ClassifiedEmployment { value: employment.into(), rawValue: raw_employment },
            remote: ClassifiedRemotePolicy { value: remote.into(), rawValue: raw_remote },
            location: classification.location.map(|location| NormalizedLocation {
                displayName: location.display_name,
                searchValue: location.search_value,
            }),
        }
    }
}

#[derive(Clone)]
pub struct JobPosting {
    pub id: Id,
    pub careerSiteId: Id,
    pub externalKey: String,
    pub title: String,
    pub descriptionText: String,
    pub canonicalUrl: String,
    pub status: PostingStatus,
    pub employmentHint: Option<String>,
    pub locationHint: Option<String>,
    pub remoteHint: Option<String>,
    pub sourceUpdatedAt: Option<DateTime>,
    pub firstSeenAt: DateTime,
    pub lastSeenAt: DateTime,
    pub updatedAt: DateTime,
    pub closedAt: Option<DateTime>,
    site: finds_domain::career::CareerSiteId,
    classification: Option<PostingClassification>,
}

resolve_by_cloning! {
    PostingClassification {
        skills: Vec<PostingSkill>,
        role: ClassifiedRole,
        employment: ClassifiedEmployment,
        remote: ClassifiedRemotePolicy,
        location: Option<NormalizedLocation>,
    }
    JobPosting { classification: Option<PostingClassification> }
}

impl From<Posting> for JobPosting {
    fn from(posting: Posting) -> Self {
        let times = posting.times();
        Self {
            id: NodeId::JobPosting(posting.id).into(),
            careerSiteId: NodeId::CareerSite(posting.career_site_id).into(),
            externalKey: posting.raw.external_key().into(),
            title: posting.raw.title().into(),
            canonicalUrl: posting.raw.canonical_url.as_str().into(),
            status: posting.status().into(),
            sourceUpdatedAt: posting.raw.source_updated_at.map(Into::into),
            firstSeenAt: times.first_seen_at.into(),
            lastSeenAt: times.last_seen_at.into(),
            updatedAt: times.updated_at.into(),
            closedAt: times.closed_at.map(Into::into),
            descriptionText: posting.raw.description_text,
            employmentHint: posting.raw.employment_hint,
            locationHint: posting.raw.location_hint,
            remoteHint: posting.raw.remote_hint,
            site: posting.career_site_id,
            classification: posting.classification.map(Into::into),
        }
    }
}

impl Resolver<fields::JobPosting::careerSite, RequestScope> for JobPosting {
    type Output = CareerSite;

    async fn resolve(&self, scope: &RequestScope, _: Args<fields::JobPosting::careerSite>) -> Resolved<Self::Output> {
        Ok(career_site(scope, self.site).await?)
    }
}

pub async fn open_postings(
    scope: &RequestScope,
    filter: Filter,
    first: GraphQLInput<i32>,
    after: GraphQLInput<String>,
) -> Resolved<JobPostingConnection> {
    let filter = Filter::And(vec![filter, Filter::HasStatus(Status::Open)]).normalize();
    connection(async { scope.loaders.posting_pages.load_page((filter, page(first, after)?)).await }).await
}

async fn job_posting(scope: &RequestScope, id: JobPostingId) -> Result<JobPosting> {
    let posting = scope.loaders.postings.load(id).await?;
    Ok(posting.map(JobPosting::from).ok_or(Rejection::NODE_UNAVAILABLE)?)
}

impl Resolver<fields::Query::node, RequestScope> for Query {
    type Output = Option<Node>;

    async fn resolve(&self, scope: &RequestScope, args: Args<fields::Query::node>) -> Resolved<Self::Output> {
        Ok(Some(match NodeId::decode(args.id.as_str())? {
            NodeId::JobPosting(id) => Node::JobPosting(job_posting(scope, id).await?),
            NodeId::CareerSite(id) => Node::CareerSite(career_site(scope, id).await?),
            NodeId::Skill(id) => Node::Skill(Skill::by_node(id)?),
            NodeId::User(id) => Node::User(User::own(scope, id)?),
            NodeId::CrawlRun(id) => Node::CrawlRun(crawl_run(scope, id).await?),
            NodeId::AuditEvent(id) => Node::AuditEvent(audit_event(scope, id).await?),
        }))
    }
}

impl Resolver<fields::Query::jobPosting, RequestScope> for Query {
    type Output = Option<JobPosting>;

    async fn resolve(&self, scope: &RequestScope, args: Args<fields::Query::jobPosting>) -> Resolved<Self::Output> {
        match NodeId::decode(args.id.as_str())? {
            NodeId::JobPosting(id) => Ok(Some(job_posting(scope, id).await?)),
            _ => Err(Rejection::INVALID_ID.into()),
        }
    }
}

impl Resolver<fields::Query::jobPostings, RequestScope> for Query {
    type Output = JobPostingConnection;

    async fn resolve(&self, scope: &RequestScope, args: Args<fields::Query::jobPostings>) -> Resolved<Self::Output> {
        connection(async {
            let key = (posting_filter(args.filter)?.normalize(), page(args.first, args.after)?);
            scope.loaders.posting_pages.load_page(key).await
        })
        .await
    }
}

impl Resolver<fields::Query::careerSite, RequestScope> for Query {
    type Output = Option<CareerSite>;

    async fn resolve(&self, scope: &RequestScope, args: Args<fields::Query::careerSite>) -> Resolved<Self::Output> {
        let site = scope.services.discovery.site_by_slug(&args.slug).await.map_err(internal)?;
        Ok(site.map(Into::into))
    }
}

impl Resolver<fields::Query::careerSites, RequestScope> for Query {
    type Output = CareerSiteConnection;

    async fn resolve(&self, scope: &RequestScope, args: Args<fields::Query::careerSites>) -> Resolved<Self::Output> {
        connection(async {
            let page = page(args.first, args.after)?;
            Ok(scope.services.discovery.career_sites(&page).await.map_err(internal)??)
        })
        .await
    }
}

impl Resolver<fields::Query::skill, RequestScope> for Query {
    type Output = Option<Skill>;

    async fn resolve(&self, _: &RequestScope, args: Args<fields::Query::skill>) -> Resolved<Self::Output> {
        Ok(Some(Skill::by_slug(&args.slug)?))
    }
}

impl Resolver<fields::Query::skills, RequestScope> for Query {
    type Output = SkillConnection;

    async fn resolve(&self, scope: &RequestScope, args: Args<fields::Query::skills>) -> Resolved<Self::Output> {
        connection(async {
            let (query, page) = (optional(args.query), page(args.first, args.after)?);
            Ok(scope.services.discovery.skills(query.as_deref(), &page).await.map_err(internal)??)
        })
        .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_catalogued_skill_keeps_its_published_node_id() {
        for skill in SkillTaxonomy::v1().skills() {
            assert_eq!(
                APPEND_ONLY_SKILL_NODES.iter().filter(|slug| **slug == skill.slug()).count(),
                1,
                "{}",
                skill.slug()
            );
        }
        for (id, slug) in [(1, "kotlin"), (8, "solidjs"), (14, "rust"), (28, "aws"), (41, "tensorflow")] {
            assert_eq!(Skill::by_node(id).unwrap().slug, slug);
        }
        assert!(Skill::by_node(42).is_err());
    }
}
