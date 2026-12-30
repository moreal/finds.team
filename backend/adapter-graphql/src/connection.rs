use finds_application::connection::{ConnectionPage, ConnectionRequest};
use necrassrs::GraphQLInput;

use crate::accounts::{Passkey, Session};
use crate::discovery::{JobPosting, Skill};
use crate::error::{ErrorCode, Failure, Rejection, Result, internal};
use crate::fields::{Resolved, optional};
use crate::generated::types::ApiErrorCode;
use crate::operations::{AuditEvent, CrawlRun, CrawlStatus};
use crate::sites::CareerSite;

#[derive(Clone)]
pub struct DiscoveryError {
    pub code: ApiErrorCode,
    pub message: String,
}

#[derive(Clone, Default)]
pub struct PageInfo {
    pub hasNextPage: bool,
    pub hasPreviousPage: bool,
    pub startCursor: Option<String>,
    pub endCursor: Option<String>,
}

#[derive(Clone)]
pub struct Edge<T> {
    pub cursor: String,
    pub node: T,
}

#[derive(Clone)]
pub struct Connection<T> {
    pub edges: Vec<Edge<T>>,
    pub pageInfo: PageInfo,
    pub totalCount: i32,
    pub error: Option<DiscoveryError>,
}

macro_rules! connections {
    ($($connection:ident, $edge:ident: $node:ident;)+) => {
        $(
            pub type $connection = Connection<$node>;
            pub type $edge = Edge<$node>;
        )+

        resolve_by_cloning! {
            $(
                $connection { edges: Vec<$edge>, pageInfo: PageInfo, error: Option<DiscoveryError> }
                $edge { node: $node }
            )+
        }
    };
}

connections! {
    JobPostingConnection, JobPostingEdge: JobPosting;
    CareerSiteConnection, CareerSiteEdge: CareerSite;
    SkillConnection, SkillEdge: Skill;
    PasskeyConnection, PasskeyEdge: Passkey;
    SessionConnection, SessionEdge: Session;
    CrawlRunConnection, CrawlRunEdge: CrawlRun;
    CrawlStatusConnection, CrawlStatusEdge: CrawlStatus;
    AuditEventConnection, AuditEventEdge: AuditEvent;
}

impl<T> Connection<T> {
    fn from_page<N: Into<T>>(page: ConnectionPage<N>) -> Result<Self> {
        let edges: Vec<_> =
            page.edges.into_iter().map(|edge| Edge { cursor: edge.cursor.0, node: edge.node.into() }).collect();
        Ok(Self {
            pageInfo: PageInfo {
                hasNextPage: page.has_next_page,
                hasPreviousPage: page.has_previous_page,
                startCursor: edges.first().map(|edge| edge.cursor.clone()),
                endCursor: edges.last().map(|edge| edge.cursor.clone()),
            },
            edges,
            totalCount: page.total_count.try_into().map_err(internal)?,
            error: None,
        })
    }

    fn rejected(Rejection { code, message }: Rejection) -> Self {
        Self {
            edges: Vec::new(),
            pageInfo: PageInfo::default(),
            totalCount: 0,
            error: Some(DiscoveryError { code: code.into(), message: message.into() }),
        }
    }
}

/// Reports invalid input in the connection's own `error`, so that other fields still resolve.
pub async fn connection<T, N: Into<T>>(
    page: impl Future<Output = Result<ConnectionPage<N>>>,
) -> Resolved<Connection<T>> {
    use ErrorCode::{InvalidCursor, InvalidFilter, InvalidPage, UnknownSkill};
    match page.await {
        Ok(page) => Ok(Connection::from_page(page)?),
        Err(Failure::Rejected(rejection))
            if matches!(rejection.code, InvalidCursor | InvalidPage | InvalidFilter | UnknownSkill) =>
        {
            Ok(Connection::rejected(rejection))
        }
        Err(failure) => Err(failure.into()),
    }
}

pub fn page(first: GraphQLInput<i32>, after: GraphQLInput<String>) -> Result<ConnectionRequest> {
    Ok(ConnectionRequest::new(optional(first), optional(after))?)
}
