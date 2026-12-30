use crate::actor::UserActor;

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error("Access forbidden")]
pub struct QueryForbidden;

/// Gates every operational read except public crawl summaries.
pub fn require_administrator(actor: Option<&UserActor>) -> Result<(), QueryForbidden> {
    if actor.is_some_and(UserActor::is_administrator) { Ok(()) } else { Err(QueryForbidden) }
}
