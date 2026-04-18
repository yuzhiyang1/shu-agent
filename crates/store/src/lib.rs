use anyhow::Result;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sqlx::{FromRow, SqlitePool};

#[derive(Debug, Clone, Serialize, Deserialize, FromRow)]
pub struct ConversationBinding {
    pub chat_id: String,
    pub thread_key: String,
    pub repo_path: String,
    pub codex_thread_id: String,
    pub last_summary: Option<String>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize, FromRow)]
pub struct RunRecord {
    pub id: i64,
    pub chat_id: String,
    pub thread_key: String,
    pub mode: String,
    pub repo_path: String,
    pub execution_path: String,
    pub codex_thread_id: Option<String>,
    pub summary: Option<String>,
    pub status: String,
    pub error_message: Option<String>,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone)]
pub struct NewRunRecord<'a> {
    pub chat_id: &'a str,
    pub thread_key: &'a str,
    pub mode: &'a str,
    pub repo_path: &'a str,
    pub execution_path: &'a str,
    pub codex_thread_id: Option<&'a str>,
    pub summary: Option<&'a str>,
    pub status: &'a str,
    pub error_message: Option<&'a str>,
}

#[derive(Clone)]
pub struct Store {
    pool: SqlitePool,
}

impl Store {
    pub async fn connect(database_url: &str) -> Result<Self> {
        let pool = SqlitePool::connect(database_url).await?;
        let store = Self { pool };
        store.init_schema().await?;
        Ok(store)
    }

    pub fn pool(&self) -> &SqlitePool {
        &self.pool
    }

    async fn init_schema(&self) -> Result<()> {
        sqlx::query(
            r#"
            CREATE TABLE IF NOT EXISTS processed_events (
                event_id TEXT PRIMARY KEY,
                created_at TEXT NOT NULL DEFAULT (datetime('now'))
            );
            "#,
        )
        .execute(&self.pool)
        .await?;

        sqlx::query(
            r#"
            CREATE TABLE IF NOT EXISTS conversation_bindings (
                chat_id TEXT NOT NULL,
                thread_key TEXT NOT NULL,
                repo_path TEXT NOT NULL,
                codex_thread_id TEXT NOT NULL,
                last_summary TEXT,
                updated_at TEXT NOT NULL DEFAULT (datetime('now')),
                PRIMARY KEY (chat_id, thread_key)
            );
            "#,
        )
        .execute(&self.pool)
        .await?;

        sqlx::query(
            r#"
            CREATE TABLE IF NOT EXISTS run_records (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                chat_id TEXT NOT NULL,
                thread_key TEXT NOT NULL,
                mode TEXT NOT NULL,
                repo_path TEXT NOT NULL,
                execution_path TEXT NOT NULL,
                codex_thread_id TEXT,
                summary TEXT,
                status TEXT NOT NULL,
                error_message TEXT,
                created_at TEXT NOT NULL DEFAULT (datetime('now'))
            );
            "#,
        )
        .execute(&self.pool)
        .await?;

        sqlx::query(
            r#"
            CREATE INDEX IF NOT EXISTS idx_run_records_thread_created_at
            ON run_records (chat_id, thread_key, created_at DESC, id DESC);
            "#,
        )
        .execute(&self.pool)
        .await?;

        Ok(())
    }

    pub async fn record_event_if_new(&self, event_id: &str) -> Result<bool> {
        let result = sqlx::query(
            r#"
            INSERT OR IGNORE INTO processed_events (event_id)
            VALUES (?1)
            "#,
        )
        .bind(event_id)
        .execute(&self.pool)
        .await?;

        Ok(result.rows_affected() > 0)
    }

    pub async fn get_binding(
        &self,
        chat_id: &str,
        thread_key: &str,
    ) -> Result<Option<ConversationBinding>> {
        let binding = sqlx::query_as::<_, ConversationBinding>(
            r#"
            SELECT
                chat_id,
                thread_key,
                repo_path,
                codex_thread_id,
                last_summary,
                updated_at
            FROM conversation_bindings
            WHERE chat_id = ?1 AND thread_key = ?2
            "#,
        )
        .bind(chat_id)
        .bind(thread_key)
        .fetch_optional(&self.pool)
        .await?;

        Ok(binding)
    }

    pub async fn upsert_binding(
        &self,
        chat_id: &str,
        thread_key: &str,
        repo_path: &str,
        codex_thread_id: &str,
        last_summary: Option<&str>,
    ) -> Result<()> {
        sqlx::query(
            r#"
            INSERT INTO conversation_bindings (
                chat_id,
                thread_key,
                repo_path,
                codex_thread_id,
                last_summary,
                updated_at
            )
            VALUES (?1, ?2, ?3, ?4, ?5, datetime('now'))
            ON CONFLICT(chat_id, thread_key) DO UPDATE SET
                repo_path = excluded.repo_path,
                codex_thread_id = excluded.codex_thread_id,
                last_summary = excluded.last_summary,
                updated_at = datetime('now')
            "#,
        )
        .bind(chat_id)
        .bind(thread_key)
        .bind(repo_path)
        .bind(codex_thread_id)
        .bind(last_summary)
        .execute(&self.pool)
        .await?;

        Ok(())
    }

    pub async fn record_run(&self, run: NewRunRecord<'_>) -> Result<()> {
        sqlx::query(
            r#"
            INSERT INTO run_records (
                chat_id,
                thread_key,
                mode,
                repo_path,
                execution_path,
                codex_thread_id,
                summary,
                status,
                error_message
            )
            VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
            "#,
        )
        .bind(run.chat_id)
        .bind(run.thread_key)
        .bind(run.mode)
        .bind(run.repo_path)
        .bind(run.execution_path)
        .bind(run.codex_thread_id)
        .bind(run.summary)
        .bind(run.status)
        .bind(run.error_message)
        .execute(&self.pool)
        .await?;

        Ok(())
    }

    pub async fn latest_successful_run(
        &self,
        chat_id: &str,
        thread_key: &str,
    ) -> Result<Option<RunRecord>> {
        let record = sqlx::query_as::<_, RunRecord>(
            r#"
            SELECT
                id,
                chat_id,
                thread_key,
                mode,
                repo_path,
                execution_path,
                codex_thread_id,
                summary,
                status,
                error_message,
                created_at
            FROM run_records
            WHERE chat_id = ?1 AND thread_key = ?2 AND status = 'succeeded'
            ORDER BY created_at DESC, id DESC
            LIMIT 1
            "#,
        )
        .bind(chat_id)
        .bind(thread_key)
        .fetch_optional(&self.pool)
        .await?;

        Ok(record)
    }
}

#[cfg(test)]
mod tests {
    use super::{NewRunRecord, Store};
    use sqlx::{SqlitePool, sqlite::SqlitePoolOptions};

    async fn test_store() -> Store {
        let pool: SqlitePool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .expect("create sqlite pool");
        let store = Store { pool };
        store.init_schema().await.expect("initialize schema");
        store
    }

    #[tokio::test]
    async fn upsert_binding_replaces_previous_summary() {
        let store = test_store().await;

        store
            .upsert_binding("chat", "thread", "/repo", "thread-1", Some("first"))
            .await
            .expect("insert binding");
        store
            .upsert_binding("chat", "thread", "/repo", "thread-2", Some("second"))
            .await
            .expect("update binding");

        let binding = store
            .get_binding("chat", "thread")
            .await
            .expect("load binding")
            .expect("binding exists");
        assert_eq!(binding.codex_thread_id, "thread-2");
        assert_eq!(binding.last_summary.as_deref(), Some("second"));
    }

    #[tokio::test]
    async fn latest_successful_run_skips_failed_attempts() {
        let store = test_store().await;

        store
            .record_run(NewRunRecord {
                chat_id: "chat",
                thread_key: "thread",
                mode: "diagnose",
                repo_path: "/repo",
                execution_path: "/repo",
                codex_thread_id: Some("diagnose-1"),
                summary: Some("ok"),
                status: "succeeded",
                error_message: None,
            })
            .await
            .expect("insert success");

        store
            .record_run(NewRunRecord {
                chat_id: "chat",
                thread_key: "thread",
                mode: "repair",
                repo_path: "/repo",
                execution_path: "/tmp/worktree",
                codex_thread_id: None,
                summary: None,
                status: "failed",
                error_message: Some("workspace broken"),
            })
            .await
            .expect("insert failure");

        let latest = store
            .latest_successful_run("chat", "thread")
            .await
            .expect("load latest")
            .expect("successful run exists");

        assert_eq!(latest.codex_thread_id.as_deref(), Some("diagnose-1"));
        assert_eq!(latest.execution_path, "/repo");
        assert_eq!(latest.status, "succeeded");
    }
}
