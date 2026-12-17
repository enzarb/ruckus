use std::collections::HashMap;
use std::sync::RwLock;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sqlx::{PgPool, Row};
use uuid::Uuid;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UserRecord {
    pub id: String,
    pub oidc_sub: String,
    pub email: Option<String>,
    pub name: String,
    #[serde(default)]
    pub avatar_url: Option<String>,
    pub created_at: DateTime<Utc>,
    pub last_login_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AuthSessionRecord {
    pub id: String,
    pub user_id: String,
    pub token_hash: String,
    pub expires_at: DateTime<Utc>,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OidcStateRecord {
    pub state: String,
    pub nonce: String,
    pub pkce_verifier: String,
    pub return_to: String,
    pub expires_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ApiTokenRecord {
    pub id: String,
    pub user_id: String,
    pub name: String,
    pub token_prefix: String,
    #[serde(skip_serializing)]
    pub token_hash: String,
    pub scopes: String,
    pub last_used_at: Option<DateTime<Utc>>,
    pub expires_at: Option<DateTime<Utc>>,
    pub revoked_at: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeviceCodeRecord {
    pub device_code_hash: String,
    pub user_code: String,
    pub client_name: String,
    pub scopes: String,
    pub status: String, // "pending" | "approved" | "denied" | "consumed"
    pub user_id: Option<String>,
    pub issued_token_plain: Option<String>,
    pub interval_secs: i32,
    pub expires_at: DateTime<Utc>,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentRecord {
    pub id: String,
    pub owner_user_id: String,
    pub name: String,
    pub workspace: String,
    pub model: String,
    pub agent_card: Value,
    pub status: String,
    pub last_seen_at: DateTime<Utc>,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentSessionRecord {
    pub id: String,
    pub agent_id: String,
    pub owner_user_id: String,
    pub title: Option<String>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionEventRecord {
    pub id: String,
    pub session_id: String,
    pub agent_id: String,
    pub event_type: String,
    pub payload: Value,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SubagentEdgeRecord {
    pub id: String,
    pub session_id: String,
    pub parent_agent_id: String,
    pub subagent_id: String,
    pub name: String,
    pub role: String,
    pub status: String,
    pub remote_url: Option<String>,
    pub updated_at: DateTime<Utc>,
}

#[async_trait]
pub trait ServerStore: Send + Sync {
    async fn upsert_user(
        &self,
        oidc_sub: &str,
        email: Option<&str>,
        name: &str,
        avatar_url: Option<&str>,
    ) -> anyhow::Result<UserRecord>;
    async fn get_user(&self, user_id: &str) -> anyhow::Result<Option<UserRecord>>;

    async fn create_auth_session(&self, session: &AuthSessionRecord) -> anyhow::Result<()>;
    async fn get_user_by_session_hash(&self, token_hash: &str) -> anyhow::Result<Option<UserRecord>>;
    async fn delete_auth_session_by_hash(&self, token_hash: &str) -> anyhow::Result<()>;

    async fn save_oidc_state(&self, record: &OidcStateRecord) -> anyhow::Result<()>;
    async fn take_oidc_state(&self, state: &str) -> anyhow::Result<Option<OidcStateRecord>>;

    async fn create_api_token(&self, token: &ApiTokenRecord) -> anyhow::Result<()>;
    async fn lookup_api_token(&self, token_hash: &str) -> anyhow::Result<Option<(ApiTokenRecord, UserRecord)>>;
    async fn list_api_tokens(&self, user_id: &str) -> anyhow::Result<Vec<ApiTokenRecord>>;
    async fn revoke_api_token(&self, user_id: &str, token_id: &str) -> anyhow::Result<bool>;

    async fn create_device_code(&self, rec: &DeviceCodeRecord) -> anyhow::Result<()>;
    async fn get_device_code_by_hash(&self, hash: &str) -> anyhow::Result<Option<DeviceCodeRecord>>;
    async fn get_device_code_by_user_code(&self, user_code: &str) -> anyhow::Result<Option<DeviceCodeRecord>>;
    async fn approve_device_code(
        &self,
        user_code: &str,
        user_id: &str,
        issued_token_plain: &str,
    ) -> anyhow::Result<bool>;
    async fn deny_device_code(&self, user_code: &str) -> anyhow::Result<bool>;
    async fn consume_device_code(&self, device_code_hash: &str) -> anyhow::Result<()>;

    async fn upsert_agent(&self, agent: &AgentRecord) -> anyhow::Result<()>;
    async fn set_agent_status(&self, agent_id: &str, status: &str) -> anyhow::Result<()>;
    async fn list_agents(&self, owner_user_id: &str) -> anyhow::Result<Vec<AgentRecord>>;
    async fn get_agent(&self, agent_id: &str) -> anyhow::Result<Option<AgentRecord>>;

    async fn upsert_agent_session(&self, session: &AgentSessionRecord) -> anyhow::Result<()>;
    async fn list_agent_sessions(&self, agent_id: &str) -> anyhow::Result<Vec<AgentSessionRecord>>;

    async fn append_session_event(&self, ev: &SessionEventRecord) -> anyhow::Result<()>;
    async fn list_session_events(&self, session_id: &str) -> anyhow::Result<Vec<SessionEventRecord>>;

    async fn upsert_subagent_edge(&self, edge: &SubagentEdgeRecord) -> anyhow::Result<()>;
    async fn list_subagent_edges(&self, session_id: &str) -> anyhow::Result<Vec<SubagentEdgeRecord>>;
}

pub struct PostgresStore {
    pool: PgPool,
}

impl PostgresStore {
    pub async fn connect(database_url: &str) -> anyhow::Result<Self> {
        let pool = PgPool::connect(database_url).await?;
        sqlx::migrate!("./migrations").run(&pool).await?;
        Ok(Self { pool })
    }
}

#[async_trait]
impl ServerStore for PostgresStore {
    async fn upsert_user(
        &self,
        oidc_sub: &str,
        email: Option<&str>,
        name: &str,
        avatar_url: Option<&str>,
    ) -> anyhow::Result<UserRecord> {
        let id = Uuid::new_v4().to_string();
        let row = sqlx::query(
            r#"
            INSERT INTO users (id, oidc_sub, email, name, avatar_url, created_at, last_login_at)
            VALUES ($1, $2, $3, $4, $5, NOW(), NOW())
            ON CONFLICT (oidc_sub) DO UPDATE
            SET email = COALESCE(EXCLUDED.email, users.email),
                name = EXCLUDED.name,
                avatar_url = COALESCE(EXCLUDED.avatar_url, users.avatar_url),
                last_login_at = NOW()
            RETURNING id, oidc_sub, email, name, avatar_url, created_at, last_login_at
            "#,
        )
        .bind(&id)
        .bind(oidc_sub)
        .bind(email)
        .bind(name)
        .bind(avatar_url)
        .fetch_one(&self.pool)
        .await?;

        Ok(UserRecord {
            id: row.get("id"),
            oidc_sub: row.get("oidc_sub"),
            email: row.get("email"),
            name: row.get("name"),
            avatar_url: row.get("avatar_url"),
            created_at: row.get("created_at"),
            last_login_at: row.get("last_login_at"),
        })
    }

    async fn get_user(&self, user_id: &str) -> anyhow::Result<Option<UserRecord>> {
        let row = sqlx::query(
            "SELECT id, oidc_sub, email, name, avatar_url, created_at, last_login_at FROM users WHERE id = $1",
        )
        .bind(user_id)
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.map(|r| UserRecord {
            id: r.get("id"),
            oidc_sub: r.get("oidc_sub"),
            email: r.get("email"),
            name: r.get("name"),
            avatar_url: r.get("avatar_url"),
            created_at: r.get("created_at"),
            last_login_at: r.get("last_login_at"),
        }))
    }

    async fn create_auth_session(&self, session: &AuthSessionRecord) -> anyhow::Result<()> {
        sqlx::query(
            "INSERT INTO auth_sessions (id, user_id, token_hash, expires_at, created_at) VALUES ($1, $2, $3, $4, $5)",
        )
        .bind(&session.id)
        .bind(&session.user_id)
        .bind(&session.token_hash)
        .bind(session.expires_at)
        .bind(session.created_at)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    async fn get_user_by_session_hash(&self, token_hash: &str) -> anyhow::Result<Option<UserRecord>> {
        let row = sqlx::query(
            r#"
            SELECT u.id, u.oidc_sub, u.email, u.name, u.avatar_url, u.created_at, u.last_login_at
            FROM auth_sessions s
            JOIN users u ON u.id = s.user_id
            WHERE s.token_hash = $1 AND s.expires_at > NOW()
            "#,
        )
        .bind(token_hash)
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.map(|r| UserRecord {
            id: r.get("id"),
            oidc_sub: r.get("oidc_sub"),
            email: r.get("email"),
            name: r.get("name"),
            avatar_url: r.get("avatar_url"),
            created_at: r.get("created_at"),
            last_login_at: r.get("last_login_at"),
        }))
    }

    async fn delete_auth_session_by_hash(&self, token_hash: &str) -> anyhow::Result<()> {
        sqlx::query("DELETE FROM auth_sessions WHERE token_hash = $1")
            .bind(token_hash)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    async fn save_oidc_state(&self, record: &OidcStateRecord) -> anyhow::Result<()> {
        sqlx::query(
            "INSERT INTO oidc_states (state, nonce, pkce_verifier, return_to, expires_at) VALUES ($1, $2, $3, $4, $5)",
        )
        .bind(&record.state)
        .bind(&record.nonce)
        .bind(&record.pkce_verifier)
        .bind(&record.return_to)
        .bind(record.expires_at)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    async fn take_oidc_state(&self, state: &str) -> anyhow::Result<Option<OidcStateRecord>> {
        let row = sqlx::query(
            "DELETE FROM oidc_states WHERE state = $1 AND expires_at > NOW() RETURNING state, nonce, pkce_verifier, return_to, expires_at",
        )
        .bind(state)
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.map(|r| OidcStateRecord {
            state: r.get("state"),
            nonce: r.get("nonce"),
            pkce_verifier: r.get("pkce_verifier"),
            return_to: r.get("return_to"),
            expires_at: r.get("expires_at"),
        }))
    }

    async fn create_api_token(&self, token: &ApiTokenRecord) -> anyhow::Result<()> {
        sqlx::query(
            r#"
            INSERT INTO api_tokens (id, user_id, name, token_prefix, token_hash, scopes, expires_at, created_at)
            VALUES ($1, $2, $3, $4, $5, $6, $7, $8)
            "#,
        )
        .bind(&token.id)
        .bind(&token.user_id)
        .bind(&token.name)
        .bind(&token.token_prefix)
        .bind(&token.token_hash)
        .bind(&token.scopes)
        .bind(token.expires_at)
        .bind(token.created_at)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    async fn lookup_api_token(&self, token_hash: &str) -> anyhow::Result<Option<(ApiTokenRecord, UserRecord)>> {
        let row = sqlx::query(
            r#"
            SELECT t.id AS t_id, t.user_id, t.name AS t_name, t.token_prefix, t.token_hash,
                   t.scopes, t.last_used_at, t.expires_at, t.revoked_at, t.created_at AS t_created_at,
                   u.id AS u_id, u.oidc_sub, u.email, u.name AS u_name, u.avatar_url, u.created_at AS u_created_at, u.last_login_at
            FROM api_tokens t
            JOIN users u ON u.id = t.user_id
            WHERE t.token_hash = $1
              AND t.revoked_at IS NULL
              AND (t.expires_at IS NULL OR t.expires_at > NOW())
            "#,
        )
        .bind(token_hash)
        .fetch_optional(&self.pool)
        .await?;

        if let Some(r) = row {
            let tid: String = r.get("t_id");
            let _ = sqlx::query("UPDATE api_tokens SET last_used_at = NOW() WHERE id = $1")
                .bind(&tid)
                .execute(&self.pool)
                .await;

            let tok = ApiTokenRecord {
                id: tid,
                user_id: r.get("user_id"),
                name: r.get("t_name"),
                token_prefix: r.get("token_prefix"),
                token_hash: r.get("token_hash"),
                scopes: r.get("scopes"),
                last_used_at: r.get("last_used_at"),
                expires_at: r.get("expires_at"),
                revoked_at: r.get("revoked_at"),
                created_at: r.get("t_created_at"),
            };
            let usr = UserRecord {
                id: r.get("u_id"),
                oidc_sub: r.get("oidc_sub"),
                email: r.get("email"),
                name: r.get("u_name"),
                avatar_url: r.get("avatar_url"),
                created_at: r.get("u_created_at"),
                last_login_at: r.get("last_login_at"),
            };
            return Ok(Some((tok, usr)));
        }
        Ok(None)
    }

    async fn list_api_tokens(&self, user_id: &str) -> anyhow::Result<Vec<ApiTokenRecord>> {
        let rows = sqlx::query(
            "SELECT id, user_id, name, token_prefix, token_hash, scopes, last_used_at, expires_at, revoked_at, created_at FROM api_tokens WHERE user_id = $1 ORDER BY created_at DESC",
        )
        .bind(user_id)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows
            .into_iter()
            .map(|r| ApiTokenRecord {
                id: r.get("id"),
                user_id: r.get("user_id"),
                name: r.get("name"),
                token_prefix: r.get("token_prefix"),
                token_hash: r.get("token_hash"),
                scopes: r.get("scopes"),
                last_used_at: r.get("last_used_at"),
                expires_at: r.get("expires_at"),
                revoked_at: r.get("revoked_at"),
                created_at: r.get("created_at"),
            })
            .collect())
    }

    async fn revoke_api_token(&self, user_id: &str, token_id: &str) -> anyhow::Result<bool> {
        let res = sqlx::query(
            "UPDATE api_tokens SET revoked_at = NOW() WHERE id = $1 AND user_id = $2 AND revoked_at IS NULL",
        )
        .bind(token_id)
        .bind(user_id)
        .execute(&self.pool)
        .await?;
        Ok(res.rows_affected() > 0)
    }

    async fn create_device_code(&self, rec: &DeviceCodeRecord) -> anyhow::Result<()> {
        sqlx::query(
            r#"
            INSERT INTO device_codes (device_code_hash, user_code, client_name, scopes, status, user_id, issued_token_plain, interval_secs, expires_at, created_at)
            VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10)
            "#,
        )
        .bind(&rec.device_code_hash)
        .bind(&rec.user_code)
        .bind(&rec.client_name)
        .bind(&rec.scopes)
        .bind(&rec.status)
        .bind(&rec.user_id)
        .bind(&rec.issued_token_plain)
        .bind(rec.interval_secs)
        .bind(rec.expires_at)
        .bind(rec.created_at)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    async fn get_device_code_by_hash(&self, hash: &str) -> anyhow::Result<Option<DeviceCodeRecord>> {
        let row = sqlx::query(
            "SELECT device_code_hash, user_code, client_name, scopes, status, user_id, issued_token_plain, interval_secs, expires_at, created_at FROM device_codes WHERE device_code_hash = $1",
        )
        .bind(hash)
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.map(row_to_device_code))
    }

    async fn get_device_code_by_user_code(&self, user_code: &str) -> anyhow::Result<Option<DeviceCodeRecord>> {
        let row = sqlx::query(
            "SELECT device_code_hash, user_code, client_name, scopes, status, user_id, issued_token_plain, interval_secs, expires_at, created_at FROM device_codes WHERE user_code = $1",
        )
        .bind(user_code)
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.map(row_to_device_code))
    }

    async fn approve_device_code(
        &self,
        user_code: &str,
        user_id: &str,
        issued_token_plain: &str,
    ) -> anyhow::Result<bool> {
        let res = sqlx::query(
            "UPDATE device_codes SET status = 'approved', user_id = $2, issued_token_plain = $3 WHERE user_code = $1 AND status = 'pending' AND expires_at > NOW()",
        )
        .bind(user_code)
        .bind(user_id)
        .bind(issued_token_plain)
        .execute(&self.pool)
        .await?;
        Ok(res.rows_affected() > 0)
    }

    async fn deny_device_code(&self, user_code: &str) -> anyhow::Result<bool> {
        let res = sqlx::query(
            "UPDATE device_codes SET status = 'denied' WHERE user_code = $1 AND status = 'pending'",
        )
        .bind(user_code)
        .execute(&self.pool)
        .await?;
        Ok(res.rows_affected() > 0)
    }

    async fn consume_device_code(&self, device_code_hash: &str) -> anyhow::Result<()> {
        sqlx::query(
            "UPDATE device_codes SET status = 'consumed', issued_token_plain = NULL WHERE device_code_hash = $1",
        )
        .bind(device_code_hash)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    async fn upsert_agent(&self, agent: &AgentRecord) -> anyhow::Result<()> {
        sqlx::query(
            r#"
            INSERT INTO agents (id, owner_user_id, name, workspace, model, agent_card, status, last_seen_at, created_at)
            VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)
            ON CONFLICT (id) DO UPDATE
            SET name = EXCLUDED.name,
                workspace = EXCLUDED.workspace,
                model = EXCLUDED.model,
                agent_card = EXCLUDED.agent_card,
                status = EXCLUDED.status,
                last_seen_at = EXCLUDED.last_seen_at
            "#,
        )
        .bind(&agent.id)
        .bind(&agent.owner_user_id)
        .bind(&agent.name)
        .bind(&agent.workspace)
        .bind(&agent.model)
        .bind(&agent.agent_card)
        .bind(&agent.status)
        .bind(agent.last_seen_at)
        .bind(agent.created_at)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    async fn set_agent_status(&self, agent_id: &str, status: &str) -> anyhow::Result<()> {
        sqlx::query("UPDATE agents SET status = $2, last_seen_at = NOW() WHERE id = $1")
            .bind(agent_id)
            .bind(status)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    async fn list_agents(&self, owner_user_id: &str) -> anyhow::Result<Vec<AgentRecord>> {
        let rows = sqlx::query(
            "SELECT id, owner_user_id, name, workspace, model, agent_card, status, last_seen_at, created_at FROM agents WHERE owner_user_id = $1 ORDER BY last_seen_at DESC",
        )
        .bind(owner_user_id)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows.into_iter().map(row_to_agent).collect())
    }

    async fn get_agent(&self, agent_id: &str) -> anyhow::Result<Option<AgentRecord>> {
        let row = sqlx::query(
            "SELECT id, owner_user_id, name, workspace, model, agent_card, status, last_seen_at, created_at FROM agents WHERE id = $1",
        )
        .bind(agent_id)
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.map(row_to_agent))
    }

    async fn upsert_agent_session(&self, session: &AgentSessionRecord) -> anyhow::Result<()> {
        sqlx::query(
            r#"
            INSERT INTO agent_sessions (id, agent_id, owner_user_id, title, created_at, updated_at)
            VALUES ($1, $2, $3, $4, $5, $6)
            ON CONFLICT (id) DO UPDATE
            SET title = COALESCE(EXCLUDED.title, agent_sessions.title),
                updated_at = EXCLUDED.updated_at
            "#,
        )
        .bind(&session.id)
        .bind(&session.agent_id)
        .bind(&session.owner_user_id)
        .bind(&session.title)
        .bind(session.created_at)
        .bind(session.updated_at)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    async fn list_agent_sessions(&self, agent_id: &str) -> anyhow::Result<Vec<AgentSessionRecord>> {
        let rows = sqlx::query(
            "SELECT id, agent_id, owner_user_id, title, created_at, updated_at FROM agent_sessions WHERE agent_id = $1 ORDER BY updated_at DESC",
        )
        .bind(agent_id)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows
            .into_iter()
            .map(|r| AgentSessionRecord {
                id: r.get("id"),
                agent_id: r.get("agent_id"),
                owner_user_id: r.get("owner_user_id"),
                title: r.get("title"),
                created_at: r.get("created_at"),
                updated_at: r.get("updated_at"),
            })
            .collect())
    }

    async fn append_session_event(&self, ev: &SessionEventRecord) -> anyhow::Result<()> {
        sqlx::query(
            "INSERT INTO session_events (id, session_id, agent_id, event_type, payload, created_at) VALUES ($1, $2, $3, $4, $5, $6)",
        )
        .bind(&ev.id)
        .bind(&ev.session_id)
        .bind(&ev.agent_id)
        .bind(&ev.event_type)
        .bind(&ev.payload)
        .bind(ev.created_at)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    async fn list_session_events(&self, session_id: &str) -> anyhow::Result<Vec<SessionEventRecord>> {
        let rows = sqlx::query(
            "SELECT id, session_id, agent_id, event_type, payload, created_at FROM session_events WHERE session_id = $1 ORDER BY created_at ASC",
        )
        .bind(session_id)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows
            .into_iter()
            .map(|r| SessionEventRecord {
                id: r.get("id"),
                session_id: r.get("session_id"),
                agent_id: r.get("agent_id"),
                event_type: r.get("event_type"),
                payload: r.get("payload"),
                created_at: r.get("created_at"),
            })
            .collect())
    }

    async fn upsert_subagent_edge(&self, edge: &SubagentEdgeRecord) -> anyhow::Result<()> {
        sqlx::query(
            r#"
            INSERT INTO subagent_edges (id, session_id, parent_agent_id, subagent_id, name, role, status, remote_url, updated_at)
            VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)
            ON CONFLICT (session_id, subagent_id) DO UPDATE
            SET status = EXCLUDED.status,
                updated_at = EXCLUDED.updated_at
            "#,
        )
        .bind(&edge.id)
        .bind(&edge.session_id)
        .bind(&edge.parent_agent_id)
        .bind(&edge.subagent_id)
        .bind(&edge.name)
        .bind(&edge.role)
        .bind(&edge.status)
        .bind(&edge.remote_url)
        .bind(edge.updated_at)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    async fn list_subagent_edges(&self, session_id: &str) -> anyhow::Result<Vec<SubagentEdgeRecord>> {
        let rows = sqlx::query(
            "SELECT id, session_id, parent_agent_id, subagent_id, name, role, status, remote_url, updated_at FROM subagent_edges WHERE session_id = $1 ORDER BY updated_at ASC",
        )
        .bind(session_id)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows
            .into_iter()
            .map(|r| SubagentEdgeRecord {
                id: r.get("id"),
                session_id: r.get("session_id"),
                parent_agent_id: r.get("parent_agent_id"),
                subagent_id: r.get("subagent_id"),
                name: r.get("name"),
                role: r.get("role"),
                status: r.get("status"),
                remote_url: r.get("remote_url"),
                updated_at: r.get("updated_at"),
            })
            .collect())
    }
}

fn row_to_device_code(r: sqlx::postgres::PgRow) -> DeviceCodeRecord {
    DeviceCodeRecord {
        device_code_hash: r.get("device_code_hash"),
        user_code: r.get("user_code"),
        client_name: r.get("client_name"),
        scopes: r.get("scopes"),
        status: r.get("status"),
        user_id: r.get("user_id"),
        issued_token_plain: r.get("issued_token_plain"),
        interval_secs: r.get("interval_secs"),
        expires_at: r.get("expires_at"),
        created_at: r.get("created_at"),
    }
}

fn row_to_agent(r: sqlx::postgres::PgRow) -> AgentRecord {
    AgentRecord {
        id: r.get("id"),
        owner_user_id: r.get("owner_user_id"),
        name: r.get("name"),
        workspace: r.get("workspace"),
        model: r.get("model"),
        agent_card: r.get("agent_card"),
        status: r.get("status"),
        last_seen_at: r.get("last_seen_at"),
        created_at: r.get("created_at"),
    }
}

/// In-memory store for fast unit/integration tests and ephemeral dev mode.
#[derive(Default)]
pub struct MemoryStore {
    users: RwLock<HashMap<String, UserRecord>>,
    auth_sessions: RwLock<HashMap<String, AuthSessionRecord>>,
    oidc_states: RwLock<HashMap<String, OidcStateRecord>>,
    api_tokens: RwLock<HashMap<String, ApiTokenRecord>>,
    device_codes: RwLock<HashMap<String, DeviceCodeRecord>>,
    agents: RwLock<HashMap<String, AgentRecord>>,
    agent_sessions: RwLock<HashMap<String, AgentSessionRecord>>,
    session_events: RwLock<Vec<SessionEventRecord>>,
    subagent_edges: RwLock<HashMap<(String, String), SubagentEdgeRecord>>,
}

impl MemoryStore {
    pub fn new() -> Self {
        Self::default()
    }
}

#[async_trait]
impl ServerStore for MemoryStore {
    async fn upsert_user(
        &self,
        oidc_sub: &str,
        email: Option<&str>,
        name: &str,
        avatar_url: Option<&str>,
    ) -> anyhow::Result<UserRecord> {
        let mut users = self.users.write().unwrap();
        let now = Utc::now();
        if let Some(existing) = users.values_mut().find(|u| u.oidc_sub == oidc_sub) {
            if let Some(e) = email {
                existing.email = Some(e.to_string());
            }
            if let Some(a) = avatar_url {
                existing.avatar_url = Some(a.to_string());
            }
            existing.name = name.to_string();
            existing.last_login_at = now;
            return Ok(existing.clone());
        }
        let rec = UserRecord {
            id: Uuid::new_v4().to_string(),
            oidc_sub: oidc_sub.to_string(),
            email: email.map(str::to_string),
            name: name.to_string(),
            avatar_url: avatar_url.map(str::to_string),
            created_at: now,
            last_login_at: now,
        };
        users.insert(rec.id.clone(), rec.clone());
        Ok(rec)
    }

    async fn get_user(&self, user_id: &str) -> anyhow::Result<Option<UserRecord>> {
        Ok(self.users.read().unwrap().get(user_id).cloned())
    }

    async fn create_auth_session(&self, session: &AuthSessionRecord) -> anyhow::Result<()> {
        self.auth_sessions
            .write()
            .unwrap()
            .insert(session.token_hash.clone(), session.clone());
        Ok(())
    }

    async fn get_user_by_session_hash(&self, token_hash: &str) -> anyhow::Result<Option<UserRecord>> {
        let now = Utc::now();
        let uid = {
            let map = self.auth_sessions.read().unwrap();
            map.get(token_hash)
                .filter(|s| s.expires_at > now)
                .map(|s| s.user_id.clone())
        };
        match uid {
            Some(id) => self.get_user(&id).await,
            None => Ok(None),
        }
    }

    async fn delete_auth_session_by_hash(&self, token_hash: &str) -> anyhow::Result<()> {
        self.auth_sessions.write().unwrap().remove(token_hash);
        Ok(())
    }

    async fn save_oidc_state(&self, record: &OidcStateRecord) -> anyhow::Result<()> {
        self.oidc_states
            .write()
            .unwrap()
            .insert(record.state.clone(), record.clone());
        Ok(())
    }

    async fn take_oidc_state(&self, state: &str) -> anyhow::Result<Option<OidcStateRecord>> {
        let now = Utc::now();
        Ok(self
            .oidc_states
            .write()
            .unwrap()
            .remove(state)
            .filter(|s| s.expires_at > now))
    }

    async fn create_api_token(&self, token: &ApiTokenRecord) -> anyhow::Result<()> {
        self.api_tokens
            .write()
            .unwrap()
            .insert(token.token_hash.clone(), token.clone());
        Ok(())
    }

    async fn lookup_api_token(&self, token_hash: &str) -> anyhow::Result<Option<(ApiTokenRecord, UserRecord)>> {
        let now = Utc::now();
        let tok = {
            let mut map = self.api_tokens.write().unwrap();
            let Some(t) = map.get_mut(token_hash) else {
                return Ok(None);
            };
            if t.revoked_at.is_some() || t.expires_at.is_some_and(|e| e <= now) {
                return Ok(None);
            }
            t.last_used_at = Some(now);
            t.clone()
        };
        let Some(user) = self.get_user(&tok.user_id).await? else {
            return Ok(None);
        };
        Ok(Some((tok, user)))
    }

    async fn list_api_tokens(&self, user_id: &str) -> anyhow::Result<Vec<ApiTokenRecord>> {
        let mut items: Vec<ApiTokenRecord> = self
            .api_tokens
            .read()
            .unwrap()
            .values()
            .filter(|t| t.user_id == user_id)
            .cloned()
            .collect();
        items.sort_by(|a, b| b.created_at.cmp(&a.created_at));
        Ok(items)
    }

    async fn revoke_api_token(&self, user_id: &str, token_id: &str) -> anyhow::Result<bool> {
        let mut map = self.api_tokens.write().unwrap();
        for tok in map.values_mut() {
            if tok.id == token_id && tok.user_id == user_id && tok.revoked_at.is_none() {
                tok.revoked_at = Some(Utc::now());
                return Ok(true);
            }
        }
        Ok(false)
    }

    async fn create_device_code(&self, rec: &DeviceCodeRecord) -> anyhow::Result<()> {
        self.device_codes
            .write()
            .unwrap()
            .insert(rec.device_code_hash.clone(), rec.clone());
        Ok(())
    }

    async fn get_device_code_by_hash(&self, hash: &str) -> anyhow::Result<Option<DeviceCodeRecord>> {
        Ok(self.device_codes.read().unwrap().get(hash).cloned())
    }

    async fn get_device_code_by_user_code(&self, user_code: &str) -> anyhow::Result<Option<DeviceCodeRecord>> {
        Ok(self
            .device_codes
            .read()
            .unwrap()
            .values()
            .find(|d| d.user_code == user_code)
            .cloned())
    }

    async fn approve_device_code(
        &self,
        user_code: &str,
        user_id: &str,
        issued_token_plain: &str,
    ) -> anyhow::Result<bool> {
        let now = Utc::now();
        let mut map = self.device_codes.write().unwrap();
        for rec in map.values_mut() {
            if rec.user_code == user_code && rec.status == "pending" && rec.expires_at > now {
                rec.status = "approved".to_string();
                rec.user_id = Some(user_id.to_string());
                rec.issued_token_plain = Some(issued_token_plain.to_string());
                return Ok(true);
            }
        }
        Ok(false)
    }

    async fn deny_device_code(&self, user_code: &str) -> anyhow::Result<bool> {
        let mut map = self.device_codes.write().unwrap();
        for rec in map.values_mut() {
            if rec.user_code == user_code && rec.status == "pending" {
                rec.status = "denied".to_string();
                return Ok(true);
            }
        }
        Ok(false)
    }

    async fn consume_device_code(&self, device_code_hash: &str) -> anyhow::Result<()> {
        if let Some(rec) = self.device_codes.write().unwrap().get_mut(device_code_hash) {
            rec.status = "consumed".to_string();
            rec.issued_token_plain = None;
        }
        Ok(())
    }

    async fn upsert_agent(&self, agent: &AgentRecord) -> anyhow::Result<()> {
        self.agents
            .write()
            .unwrap()
            .insert(agent.id.clone(), agent.clone());
        Ok(())
    }

    async fn set_agent_status(&self, agent_id: &str, status: &str) -> anyhow::Result<()> {
        if let Some(a) = self.agents.write().unwrap().get_mut(agent_id) {
            a.status = status.to_string();
            a.last_seen_at = Utc::now();
        }
        Ok(())
    }

    async fn list_agents(&self, owner_user_id: &str) -> anyhow::Result<Vec<AgentRecord>> {
        let mut items: Vec<AgentRecord> = self
            .agents
            .read()
            .unwrap()
            .values()
            .filter(|a| a.owner_user_id == owner_user_id)
            .cloned()
            .collect();
        items.sort_by(|a, b| b.last_seen_at.cmp(&a.last_seen_at));
        Ok(items)
    }

    async fn get_agent(&self, agent_id: &str) -> anyhow::Result<Option<AgentRecord>> {
        Ok(self.agents.read().unwrap().get(agent_id).cloned())
    }

    async fn upsert_agent_session(&self, session: &AgentSessionRecord) -> anyhow::Result<()> {
        self.agent_sessions
            .write()
            .unwrap()
            .insert(session.id.clone(), session.clone());
        Ok(())
    }

    async fn list_agent_sessions(&self, agent_id: &str) -> anyhow::Result<Vec<AgentSessionRecord>> {
        let mut items: Vec<AgentSessionRecord> = self
            .agent_sessions
            .read()
            .unwrap()
            .values()
            .filter(|s| s.agent_id == agent_id)
            .cloned()
            .collect();
        items.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));
        Ok(items)
    }

    async fn append_session_event(&self, ev: &SessionEventRecord) -> anyhow::Result<()> {
        self.session_events.write().unwrap().push(ev.clone());
        Ok(())
    }

    async fn list_session_events(&self, session_id: &str) -> anyhow::Result<Vec<SessionEventRecord>> {
        Ok(self
            .session_events
            .read()
            .unwrap()
            .iter()
            .filter(|e| e.session_id == session_id)
            .cloned()
            .collect())
    }

    async fn upsert_subagent_edge(&self, edge: &SubagentEdgeRecord) -> anyhow::Result<()> {
        self.subagent_edges
            .write()
            .unwrap()
            .insert((edge.session_id.clone(), edge.subagent_id.clone()), edge.clone());
        Ok(())
    }

    async fn list_subagent_edges(&self, session_id: &str) -> anyhow::Result<Vec<SubagentEdgeRecord>> {
        Ok(self
            .subagent_edges
            .read()
            .unwrap()
            .values()
            .filter(|e| e.session_id == session_id)
            .cloned()
            .collect())
    }
}
