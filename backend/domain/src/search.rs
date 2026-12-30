use crate::career::CareerSiteId;
use crate::posting::{
    EmploymentType, JobPosting, PostingClassification, PostingStatus, RemotePolicy, RoleCategory,
    SkillRequirementLevel, SkillTaxonomy,
};
use crate::text::{is_blank, trim};
use crate::time::Instant;
use crate::{Invalid, require};

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct TextQuery(String);

impl TextQuery {
    pub fn new(text: impl Into<String>) -> Result<Self, Invalid> {
        let text = text.into();
        require(!is_blank(&text), "Text filter must not be blank")?;
        require(!text.contains('\0'), "Text filter must not contain NUL")?;
        Ok(Self(text))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// The trimmed, lowercase form that is searched for.
    pub fn folded(&self) -> String {
        trim(&self.0).to_lowercase()
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct LocationKey(String);

impl LocationKey {
    pub fn new(value: impl Into<String>) -> Result<Self, Invalid> {
        let value = value.into();
        require(!is_blank(&value), "Location search value must not be blank")?;
        require(!value.contains('\0'), "Location search value must not contain NUL")?;
        Ok(Self(value))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// The slug of a skill in the current catalog.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct CanonicalSkill(&'static str);

impl CanonicalSkill {
    pub fn new(slug: &str) -> Result<Self, Invalid> {
        SkillTaxonomy::v1().skill(slug).map(|skill| Self(skill.slug())).ok_or(Invalid("Unknown canonical skill"))
    }

    pub fn slug(self) -> &'static str {
        self.0
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Filter {
    AtSite(CareerSiteId),
    TextContains(TextQuery),
    HasStatus(PostingStatus),
    UpdatedAfter(Instant),
    HasSkill { skill: CanonicalSkill, level: Option<SkillRequirementLevel> },
    HasRole(RoleCategory),
    HasEmployment(EmploymentType),
    HasRemotePolicy(RemotePolicy),
    AtLocation(LocationKey),
    Not(Box<Filter>),
    And(Vec<Filter>),
    Or(Vec<Filter>),
}

impl Filter {
    pub fn matches(&self, posting: &JobPosting) -> bool {
        let classified =
            |predicate: &dyn Fn(&PostingClassification) -> bool| posting.classification.as_ref().is_some_and(predicate);
        match self {
            Self::AtSite(site_id) => posting.career_site_id == *site_id,
            Self::TextContains(query) => {
                let query = query.folded();
                posting.raw.title().to_lowercase().contains(&query)
                    || posting.raw.description_text.to_lowercase().contains(&query)
            }
            Self::HasStatus(status) => posting.status() == *status,
            Self::UpdatedAfter(instant) => posting.times().updated_at > *instant,
            Self::HasSkill { skill, level } => classified(&|classification| {
                classification.skills.iter().any(|mention| {
                    mention.slug.as_deref() == Some(skill.slug()) && level.is_none_or(|level| mention.level == level)
                })
            }),
            Self::HasRole(role) => classified(&|classification| classification.role.value == *role),
            Self::HasEmployment(employment) => {
                classified(&|classification| classification.employment.value == *employment)
            }
            Self::HasRemotePolicy(policy) => classified(&|classification| classification.remote.value == *policy),
            Self::AtLocation(key) => classified(&|classification| {
                classification.location.as_ref().is_some_and(|location| location.search_value == key.as_str())
            }),
            Self::Not(inner) => !inner.matches(posting),
            Self::And(all) => all.iter().all(|filter| filter.matches(posting)),
            Self::Or(any) => any.iter().any(|filter| filter.matches(posting)),
        }
    }

    /// Removes double negation, flattens nested groups and drops duplicates in first-seen order.
    pub fn normalize(self) -> Filter {
        match self {
            Self::Not(inner) => match inner.normalize() {
                Self::Not(double_negated) => *double_negated,
                other => Self::Not(Box::new(other)),
            },
            Self::And(all) => Self::And(flatten(all, |filter| match filter {
                Self::And(nested) => Ok(nested),
                other => Err(other),
            })),
            Self::Or(any) => Self::Or(flatten(any, |filter| match filter {
                Self::Or(nested) => Ok(nested),
                other => Err(other),
            })),
            leaf => leaf,
        }
    }
}

fn flatten(filters: Vec<Filter>, unwrap: fn(Filter) -> Result<Vec<Filter>, Filter>) -> Vec<Filter> {
    let mut flattened = Vec::new();
    for filter in filters {
        for child in unwrap(filter.normalize()).unwrap_or_else(|leaf| vec![leaf]) {
            if !flattened.contains(&child) {
                flattened.push(child);
            }
        }
    }
    flattened
}
