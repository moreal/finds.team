use async_trait::async_trait;
use finds_application::Result;
use finds_application::connection::{ConnectionError, ConnectionRequest, PageResult, cursor_scope};
use finds_application::ports::*;
use finds_domain::identity::{CredentialId, UserId};
use sqlx::Row;
use sqlx::postgres::PgRow;
use uuid::Uuid;

use crate::pages::{Clause, PageQuery, after, canonical_uuid, fetch_from_one_snapshot};
use crate::timestamp::{Timestamp, at, optional_at};
use crate::{Postgres, StoreError, Stored};

fn passkey_page(
    user_id: UserId,
    request: &ConnectionRequest,
) -> std::result::Result<PageQuery<ManagedPasskey>, ConnectionError> {
    let scope = cursor_scope(&["passkeys", "id-asc", &user_id.0.to_string()]);
    let after = after(request, &scope, |[id]: [String; 1]| canonical_uuid(&id))?;
    Ok(PageQuery {
        from: Clause::new("passkey_credentials p"),
        join_for_returned_rows: "",
        columns: "p.management_id, p.label, p.created_at, p.last_used_at",
        condition: Clause::new("p.user_id = ").uuid(user_id.0),
        after: after.map(|id| Clause::new("(p.management_id > ").uuid(id).sql(")")),
        order: "p.management_id",
        first: request.first(),
        scope,
        node: passkey,
        position: |passkey| vec![passkey.id.to_string()],
    })
}

fn passkey(row: &PgRow) -> Stored<ManagedPasskey> {
    Ok(ManagedPasskey {
        id: row.try_get("management_id")?,
        label: row.try_get("label")?,
        created_at: at(row, "created_at")?,
        last_used_at: optional_at(row, "last_used_at")?,
    })
}

fn session_page(key: &SessionPageKey) -> std::result::Result<PageQuery<SessionSummary>, ConnectionError> {
    let current = key.current_session_id.0;
    let scope = cursor_scope(&["sessions", "id-asc", &key.user_id.0.to_string(), &current.to_string()]);
    let after = after(&key.page, &scope, |[id]: [String; 1]| canonical_uuid(&id))?;
    let now = Timestamp(key.now);
    Ok(PageQuery {
        from: Clause::new("(SELECT *, id = ")
            .uuid(current)
            .sql(" AS current FROM user_sessions WHERE revoked_at IS NULL AND created_at <= ")
            .time(now)
            .sql(" AND expires_at > ")
            .time(now)
            .sql(") s"),
        join_for_returned_rows: "",
        columns: "s.id, s.created_at, s.expires_at, s.current",
        condition: Clause::new("s.user_id = ").uuid(key.user_id.0),
        after: after.map(|id| Clause::new("(s.id > ").uuid(id).sql(")")),
        order: "s.id",
        first: key.page.first(),
        scope,
        node: session,
        position: |session| vec![session.id.0.to_string()],
    })
}

fn session(row: &PgRow) -> Stored<SessionSummary> {
    Ok(SessionSummary {
        id: UserSessionId(row.try_get("id")?),
        created_at: at(row, "created_at")?,
        expires_at: at(row, "expires_at")?,
        current: row.try_get("current")?,
    })
}

#[async_trait]
impl AccountQueries for Postgres {
    async fn passkeys(&self, keys: &[(UserId, ConnectionRequest)]) -> Result<Vec<PageResult<ManagedPasskey>>> {
        Ok(fetch_from_one_snapshot(
            &self.pool,
            keys.iter().map(|(user_id, page)| passkey_page(*user_id, page)).collect(),
        )
        .await?)
    }

    async fn sessions(&self, keys: &[SessionPageKey]) -> Result<Vec<PageResult<SessionSummary>>> {
        Ok(fetch_from_one_snapshot(&self.pool, keys.iter().map(session_page).collect()).await?)
    }

    async fn credential_id(&self, user_id: UserId, management_id: Uuid) -> Result<Option<CredentialId>> {
        let id: Option<String> = sqlx::query_scalar(
            "SELECT credential_id FROM passkey_management_references WHERE user_id = $1 AND management_id = $2",
        )
        .bind(user_id.0)
        .bind(management_id)
        .fetch_optional(&self.pool)
        .await
        .map_err(StoreError::from)?;
        Ok(id.map(CredentialId::new).transpose()?)
    }
}
