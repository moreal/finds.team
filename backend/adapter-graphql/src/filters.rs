use finds_application::audit::{AuditFilter, AuditTarget};
use finds_application::connection::is_storable_timestamp;
use finds_domain::posting::PostingStatus as Status;
use finds_domain::search::{CanonicalSkill, Filter, LocationKey, TextQuery};
use finds_domain::time::Instant;
use necrassrs::GraphQLInput;

use crate::error::{ErrorCode, Rejection};
use crate::fields::optional;
use crate::generated::types::{AuditFilterInput, PostingFilterInput, SkillFilterInput};
use crate::ids::{NodeId, career_site_id};
use crate::scalars::DateTime;

const INVALID_POSTING_FILTER: Rejection = Rejection::new(ErrorCode::InvalidFilter, "Invalid posting filter");
const INVALID_AUDIT_FILTER: Rejection = Rejection::new(ErrorCode::InvalidFilter, "Invalid audit filter");

pub fn posting_filter(input: GraphQLInput<PostingFilterInput>) -> Result<Filter, Rejection> {
    optional(input).map_or(Ok(Filter::HasStatus(Status::Open)), PostingFilterInput::into_filter)
}

fn timestamp(value: &DateTime) -> Option<Instant> {
    value.as_str().parse().ok().filter(|instant| is_storable_timestamp(*instant))
}

impl PostingFilterInput {
    fn into_filter(self) -> Result<Filter, Rejection> {
        const INVALID: Rejection = INVALID_POSTING_FILTER;
        let nested = |filters: Vec<Self>| filters.into_iter().map(Self::into_filter).collect::<Result<Vec<_>, _>>();
        let operators = [
            optional(self.atSite).map(|id| career_site_id(id.as_str()).map(Filter::AtSite).map_err(|_| INVALID)),
            optional(self.textContains).map(|text| TextQuery::new(text).map(Filter::TextContains).map_err(|_| INVALID)),
            optional(self.hasStatus).map(|status| Ok(Filter::HasStatus(status.into()))),
            optional(self.updatedAfter).map(|after| timestamp(&after).map(Filter::UpdatedAfter).ok_or(INVALID)),
            optional(self.hasSkill).map(|SkillFilterInput { slug, level }| {
                let skill = CanonicalSkill::new(&slug).map_err(|_| Rejection::UNKNOWN_SKILL)?;
                Ok(Filter::HasSkill { skill, level: optional(level).map(Into::into) })
            }),
            optional(self.hasRole).map(|role| Ok(Filter::HasRole(role.into()))),
            optional(self.hasEmployment).map(|employment| Ok(Filter::HasEmployment(employment.into()))),
            optional(self.hasRemotePolicy).map(|policy| Ok(Filter::HasRemotePolicy(policy.into()))),
            optional(self.atLocation).map(|key| LocationKey::new(key).map(Filter::AtLocation).map_err(|_| INVALID)),
            optional(self.not).map(|inner| inner.into_filter().map(|filter| Filter::Not(Box::new(filter)))),
            optional(self.all).map(|filters| nested(filters).map(Filter::And)),
            optional(self.any).map(|filters| nested(filters).map(Filter::Or)),
        ];
        let mut given = operators.into_iter().flatten();
        match (given.next(), given.next()) {
            (Some(filter), None) => filter,
            _ => Err(INVALID),
        }
    }
}

pub fn audit_filter(input: GraphQLInput<AuditFilterInput>) -> Result<AuditFilter, Rejection> {
    optional(input).map_or(Some(AuditFilter::default()), AuditFilterInput::into_filter).ok_or(INVALID_AUDIT_FILTER)
}

impl AuditFilterInput {
    fn into_filter(self) -> Option<AuditFilter> {
        let (target_type, target_id) = (optional(self.targetType), optional(self.targetId));
        let (target_type, target_id) = match optional(self.atCareerSite) {
            Some(_) if target_type.is_some() || target_id.is_some() => return None,
            Some(id) => {
                let target = AuditTarget::career_site(career_site_id(id.as_str()).ok()?);
                (Some(target.kind.to_owned()), Some(target.id))
            }
            None => (target_type, target_id),
        };
        let actor_user_id = match optional(self.actorUserId).map(|id| NodeId::decode(id.as_str())) {
            Some(Ok(NodeId::User(id))) => Some(id),
            Some(_) => return None,
            None => None,
        };
        let optional_timestamp = |value: GraphQLInput<DateTime>| match optional(value) {
            Some(value) => timestamp(&value).map(Some),
            None => Some(None),
        };
        AuditFilter {
            actor_user_id,
            actor_kind: optional(self.actorKind).map(Into::into),
            action: optional(self.action).map(Into::into),
            target_type,
            target_id,
            from: optional_timestamp(self.from)?,
            until: optional_timestamp(self.until)?,
        }
        .validated()
        .ok()
    }
}

#[cfg(test)]
mod tests {
    use finds_domain::career::CareerSiteId;
    use necrassrs::GraphQLInput::{Undefined, Value};

    use super::*;
    use crate::generated::types::PostingStatus;

    const EMPTY: PostingFilterInput = PostingFilterInput {
        atSite: Undefined,
        textContains: Undefined,
        hasStatus: Undefined,
        updatedAfter: Undefined,
        hasSkill: Undefined,
        hasRole: Undefined,
        hasEmployment: Undefined,
        hasRemotePolicy: Undefined,
        atLocation: Undefined,
        not: Undefined,
        all: Undefined,
        any: Undefined,
    };

    fn at_site(value: i64) -> PostingFilterInput {
        let id = NodeId::CareerSite(CareerSiteId::new(value).unwrap());
        PostingFilterInput { atSite: Value(id.into()), ..EMPTY }
    }

    fn text(value: &str) -> PostingFilterInput {
        PostingFilterInput { textContains: Value(value.into()), ..EMPTY }
    }

    fn all(filters: Vec<PostingFilterInput>) -> PostingFilterInput {
        PostingFilterInput { all: Value(filters), ..EMPTY }
    }

    fn any(filters: Vec<PostingFilterInput>) -> PostingFilterInput {
        PostingFilterInput { any: Value(filters), ..EMPTY }
    }

    fn not(filter: PostingFilterInput) -> PostingFilterInput {
        PostingFilterInput { not: Value(Box::new(filter)), ..EMPTY }
    }

    #[test]
    fn an_omitted_filter_means_open_and_recursive_operators_map_exactly() {
        assert_eq!(posting_filter(Undefined), Ok(Filter::HasStatus(Status::Open)));
        let closed = PostingFilterInput { hasStatus: Value(PostingStatus::CLOSED), ..EMPTY };
        assert_eq!(
            posting_filter(Value(all(vec![at_site(7), not(closed), any(vec![])]))),
            Ok(Filter::And(vec![
                Filter::AtSite(CareerSiteId::new(7).unwrap()),
                Filter::Not(Box::new(Filter::HasStatus(Status::Closed))),
                Filter::Or(vec![]),
            ]))
        );
    }

    #[test]
    fn invalid_leaves_are_rejected_at_every_depth() {
        let leaves: [fn() -> PostingFilterInput; 6] = [
            || EMPTY,
            || text("x\0y"),
            || text(" "),
            || PostingFilterInput { atLocation: Value("x\0y".into()), ..EMPTY },
            || PostingFilterInput { textContains: Value("x".into()), ..at_site(1) },
            || PostingFilterInput { atSite: Value("1".into()), ..EMPTY },
        ];
        for leaf in leaves {
            assert_eq!(posting_filter(Value(leaf())), Err(INVALID_POSTING_FILTER));
            assert_eq!(posting_filter(Value(all(vec![any(vec![not(leaf())])]))), Err(INVALID_POSTING_FILTER));
        }
    }
}
