use finds_application::connection::{ConnectionError, ConnectionPage, ConnectionRequest, Cursor, Edge, PageResult};
use sqlx::postgres::PgRow;
use sqlx::{PgPool, QueryBuilder, Row};
use uuid::Uuid;

use crate::timestamp::Timestamp;
use crate::{Stored, ensure, stored};

#[derive(Clone)]
enum Part {
    Sql(&'static str),
    Integer(i64),
    Text(String),
    Texts(Vec<String>),
    Uuid(Uuid),
    Time(Timestamp),
}

/// Static SQL with bound values, reusable in several places of one statement.
#[derive(Clone)]
pub(crate) struct Clause(Vec<Part>);

macro_rules! bind {
    ($($name:ident($type:ty) => $part:ident;)*) => {
        $(pub(crate) fn $name(mut self, value: $type) -> Self {
            self.0.push(Part::$part(value.into()));
            self
        })*
    };
}

impl Clause {
    pub(crate) fn new(sql: &'static str) -> Self {
        Self(vec![Part::Sql(sql)])
    }

    bind! {
        sql(&'static str) => Sql;
        integer(i64) => Integer;
        text(impl Into<String>) => Text;
        texts(Vec<String>) => Texts;
        uuid(Uuid) => Uuid;
        time(Timestamp) => Time;
    }

    pub(crate) fn clause(mut self, other: Self) -> Self {
        self.0.extend(other.0);
        self
    }

    pub(crate) fn and(self, other: Self) -> Self {
        Self::new("(").clause(self).sql(" AND ").clause(other).sql(")")
    }

    pub(crate) fn negated(self) -> Self {
        Self::new("(NOT ").clause(self).sql(")")
    }

    fn push_to(&self, query: &mut QueryBuilder<sqlx::Postgres>) {
        for part in &self.0 {
            match part {
                Part::Sql(sql) => query.push(sql),
                Part::Integer(value) => query.push_bind(*value),
                Part::Text(value) => query.push_bind(value.clone()),
                Part::Texts(value) => query.push_bind(value.clone()),
                Part::Uuid(value) => query.push_bind(*value),
                Part::Time(value) => query.push_bind(*value),
            };
        }
    }
}

/// One keyset page of one collection.
pub(crate) struct PageQuery<T> {
    pub from: Clause,
    /// Joined for the returned rows only, not for counting.
    pub join: &'static str,
    pub columns: &'static str,
    pub condition: Clause,
    /// The rows behind the requested cursor.
    pub after: Option<Clause>,
    pub order: &'static str,
    pub first: u32,
    pub scope: String,
    pub node: fn(&PgRow) -> Stored<T>,
    pub position: fn(&T) -> Vec<String>,
}

/// Runs every valid page in one statement, so that each page, its count and the existence of
/// neighbouring pages come from one snapshot, and a batch costs one round trip.
pub(crate) async fn fetch<T>(
    pool: &PgPool,
    pages: Vec<Result<PageQuery<T>, ConnectionError>>,
) -> Stored<Vec<PageResult<T>>> {
    ensure(pages.len() <= 100, "A batch is limited to 100 pages")?;
    let mut query = QueryBuilder::new("");
    let mut separator = "";
    for (index, page) in pages.iter().enumerate() {
        if let Ok(page) = page {
            query.push(separator);
            push_page(&mut query, index, page);
            separator = " UNION ALL ";
        }
    }
    let mut rows: Vec<Vec<PgRow>> = pages.iter().map(|_| Vec::new()).collect();
    if !separator.is_empty() {
        for row in query.build().persistent(false).fetch_all(pool).await? {
            let index = usize::try_from(row.try_get::<i32, _>("page_index")?).ok();
            stored(index.and_then(|index| rows.get_mut(index)), "Unexpected page")?.push(row);
        }
    }
    pages
        .into_iter()
        .zip(rows)
        .map(|(page, rows)| match page {
            Ok(page) => finish(&page, rows).map(Ok),
            Err(error) => Ok(Err(error)),
        })
        .collect()
}

fn push_page<T>(query: &mut QueryBuilder<sqlx::Postgres>, index: usize, page: &PageQuery<T>) {
    let source = Clause::new(" FROM ").clause(page.from.clone()).sql(" WHERE ").clause(page.condition.clone());
    query.push("(SELECT ").push(index).push("::int4 AS page_index, t.*, r.* FROM (SELECT (SELECT count(*)");
    source.push_to(query);
    query.push(") AS page_total, ");
    match &page.after {
        Some(after) => {
            query.push("EXISTS (SELECT 1");
            source.push_to(query);
            query.push(" AND NOT ");
            after.push_to(query);
            query.push(")");
        }
        None => {
            query.push("false");
        }
    }
    query.push(" AS page_previous) t LEFT JOIN LATERAL (SELECT row_number() OVER (ORDER BY ");
    query.push(page.order).push(") AS page_position, ").push(page.columns).push(" FROM ");
    page.from.push_to(query);
    query.push(page.join).push(" WHERE ");
    page.condition.push_to(query);
    if let Some(after) = &page.after {
        query.push(" AND ");
        after.push_to(query);
    }
    query.push(" ORDER BY ").push(page.order).push(" LIMIT ").push(page.first + 1);
    query.push(") r ON true)");
}

fn finish<T>(page: &PageQuery<T>, mut rows: Vec<PgRow>) -> Stored<ConnectionPage<T>> {
    let summary = stored(rows.first(), "Page summary is missing")?;
    let total_count = summary.try_get("page_total")?;
    let has_previous_page = summary.try_get("page_previous")?;
    let mut positioned = Vec::new();
    for row in rows.drain(..) {
        if let Some(position) = row.try_get::<Option<i64>, _>("page_position")? {
            positioned.push((position, row));
        }
    }
    positioned.sort_by_key(|(position, _)| *position);
    let nodes = positioned.iter().map(|(_, row)| (page.node)(row)).collect::<Stored<Vec<_>>>()?;
    connection(nodes, page.first, total_count, has_previous_page, &page.scope, page.position)
}

/// Builds a page from up to one node more than requested.
pub(crate) fn connection<T>(
    nodes: Vec<T>,
    first: u32,
    total_count: i64,
    has_previous_page: bool,
    scope: &str,
    position: fn(&T) -> Vec<String>,
) -> Stored<ConnectionPage<T>> {
    let first = first as usize;
    let has_next_page = nodes.len() > first;
    let edges = nodes
        .into_iter()
        .take(first)
        .map(|node| Ok(Edge { cursor: Cursor::encode(scope, &position(&node))?, node }))
        .collect::<Stored<Vec<_>>>()?;
    Ok(ConnectionPage { edges, has_next_page, has_previous_page, total_count })
}

pub(crate) fn after<T, const N: usize>(
    request: &ConnectionRequest,
    scope: &str,
    parse: impl Fn([String; N]) -> Option<T>,
) -> Result<Option<T>, ConnectionError> {
    let Some(cursor) = request.after() else { return Ok(None) };
    parse(cursor.decode::<N>(scope)?).map(Some).ok_or(ConnectionError::InvalidCursor)
}

pub(crate) fn positive_id([value]: [String; 1]) -> Option<i64> {
    canonical_id(&value)
}

pub(crate) fn canonical_id(value: &str) -> Option<i64> {
    value.parse().ok().filter(|id: &i64| *id > 0 && id.to_string() == value)
}

pub(crate) fn canonical_uuid(value: &str) -> Option<Uuid> {
    Uuid::try_parse(value).ok().filter(|id| id.to_string() == value)
}

pub(crate) fn canonical_time(value: &str) -> Option<Timestamp> {
    let time: finds_domain::time::Instant = value.parse().ok()?;
    (time.to_string() == value && finds_application::connection::is_storable_timestamp(time)).then_some(Timestamp(time))
}
