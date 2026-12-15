//! SQLite `DropRepository` adapter using `sqlx 0.9.1` WAL mode and CAS semantics (`AD-6`, `AD-7`, `AD-9`, `AD-10`).

use std::str::FromStr;
use std::time::Duration;

use async_trait::async_trait;
use sha2::{Digest, Sha384};
use sqlx::migrate::Migrator;
use sqlx::sqlite::{
    SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions, SqliteRow, SqliteSynchronous,
};
use sqlx::{QueryBuilder, Row, Sqlite, SqlitePool};

use crate::domain::error::DomainError;
use crate::domain::models::{DropId, DropRecord, DropStatus, TelemetryCounters};
use crate::domain::ports::{CounterDelta, DropRepository};

const SQLITE_BUSY_TIMEOUT_MS: u64 = 5_000;
const DEFAULT_MAX_CONNECTIONS: u32 = 5;

/// SQLite persistence adapter implementing `DropRepository`.
#[derive(Debug, Clone)]
pub struct SqliteDropRepository {
    pool: SqlitePool,
}

impl SqliteDropRepository {
    /// Opens the SQLite WAL pool, ensures parent directory exists (when file-backed),
    /// applies required PRAGMAs (`WAL`, `NORMAL`, `busy_timeout = 5000`, `foreign_keys = ON`),
    /// and executes pending `sqlx` migrations.
    pub async fn connect(database_url: &str) -> Result<Self, DomainError> {
        let is_memory =
            database_url.contains(":memory:") || database_url.contains("mode=memory");

        let connect_opts = SqliteConnectOptions::from_str(database_url)
            .map_err(|err| DomainError::Internal(format!("invalid SQLite URL: {err}")))?
            .create_if_missing(true)
            .journal_mode(SqliteJournalMode::Wal)
            .synchronous(SqliteSynchronous::Normal)
            .busy_timeout(Duration::from_millis(SQLITE_BUSY_TIMEOUT_MS))
            .foreign_keys(true);

        if !is_memory
            && let Some(parent) = connect_opts.get_filename().parent()
            && !parent.as_os_str().is_empty()
        {
            tokio::fs::create_dir_all(parent).await.map_err(|err| {
                DomainError::Internal(format!(
                    "failed to create SQLite directory '{}': {err}",
                    parent.display()
                ))
            })?;
        }

        let max_connections = if is_memory { 1 } else { DEFAULT_MAX_CONNECTIONS };
        let pool = SqlitePoolOptions::new()
            .max_connections(max_connections)
            .connect_with(connect_opts)
            .await
            .map_err(|err| DomainError::Internal(format!("failed to open SQLite pool: {err}")))?;

        let migrator = sqlx::migrate!("./migrations");
        reconcile_eol_migration_checksums(&pool, &migrator).await?;
        migrator
            .run(&pool)
            .await
            .map_err(|err| DomainError::Internal(format!("SQLite migration failed: {err}")))?;

        Ok(Self { pool })
    }

    /// Exposes the underlying `SqlitePool` for health/PRAGMA diagnostics and tests.
    #[must_use]
    pub fn pool(&self) -> &SqlitePool {
        &self.pool
    }
}

#[async_trait]
impl DropRepository for SqliteDropRepository {
    async fn insert_drop(&self, record: &DropRecord) -> Result<(), DomainError> {
        let is_demo: i64 = if record.is_demo { 1 } else { 0 };
        let status = status_to_str(record.status);

        sqlx::query(
            "INSERT INTO drops (
                drop_id, is_demo, status, payment_hash, hold_invoice, seller_token_hash,
                net_udt_base, fee_base, buyer_total_base, manifest_json,
                preview_object_key, preview_content_type, ciphertext_object_key,
                settled_preimage_hex, expiry_unix, created_at, updated_at
            ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(record.drop_id.as_str())
        .bind(is_demo)
        .bind(status)
        .bind(&record.payment_hash)
        .bind(&record.hold_invoice)
        .bind(&record.seller_token_hash)
        .bind(&record.net_udt_base)
        .bind(&record.fee_base)
        .bind(&record.buyer_total_base)
        .bind(&record.manifest_json)
        .bind(&record.preview_object_key)
        .bind(&record.preview_content_type)
        .bind(&record.ciphertext_object_key)
        .bind(&record.settled_preimage_hex)
        .bind(record.expiry_unix)
        .bind(record.created_at)
        .bind(record.updated_at)
        .execute(&self.pool)
        .await
        .map_err(map_insert_error)?;

        Ok(())
    }

    async fn get_drop(&self, drop_id: &DropId) -> Result<Option<DropRecord>, DomainError> {
        let row = sqlx::query(
            "SELECT
                drop_id, is_demo, status, payment_hash, hold_invoice, seller_token_hash,
                net_udt_base, fee_base, buyer_total_base, manifest_json,
                preview_object_key, preview_content_type, ciphertext_object_key,
                settled_preimage_hex, expiry_unix, created_at, updated_at
            FROM drops
            WHERE drop_id = ?",
        )
        .bind(drop_id.as_str())
        .fetch_optional(&self.pool)
        .await
        .map_err(|err| DomainError::Internal(format!("failed to query drop {drop_id}: {err}")))?;

        row.map(row_to_drop_record).transpose()
    }

    async fn list_active_drops(&self) -> Result<Vec<DropRecord>, DomainError> {
        let rows = sqlx::query(
            "SELECT
                drop_id, is_demo, status, payment_hash, hold_invoice, seller_token_hash,
                net_udt_base, fee_base, buyer_total_base, manifest_json,
                preview_object_key, preview_content_type, ciphertext_object_key,
                settled_preimage_hex, expiry_unix, created_at, updated_at
            FROM drops
            WHERE status IN ('Pending', 'Held')
            ORDER BY created_at ASC, drop_id ASC",
        )
        .fetch_all(&self.pool)
        .await
        .map_err(|err| DomainError::Internal(format!("failed to list active drops: {err}")))?;

        rows.into_iter().map(row_to_drop_record).collect()
    }

    async fn list_recent_drops(&self, limit: usize) -> Result<Vec<DropRecord>, DomainError> {
        let limit_i64 = i64::try_from(limit).unwrap_or(i64::MAX);
        let rows = sqlx::query(
            "SELECT
                drop_id, is_demo, status, payment_hash, hold_invoice, seller_token_hash,
                net_udt_base, fee_base, buyer_total_base, manifest_json,
                preview_object_key, preview_content_type, ciphertext_object_key,
                settled_preimage_hex, expiry_unix, created_at, updated_at
            FROM drops
            ORDER BY created_at DESC, drop_id DESC
            LIMIT ?",
        )
        .bind(limit_i64)
        .fetch_all(&self.pool)
        .await
        .map_err(|err| DomainError::Internal(format!("failed to list recent drops: {err}")))?;

        rows.into_iter().map(row_to_drop_record).collect()
    }

    async fn cas_transition(
        &self,
        drop_id: &DropId,
        expected_from: &[DropStatus],
        new_status: DropStatus,
        settled_preimage_hex: Option<&str>,
        counter_delta: CounterDelta,
        updated_at: i64,
    ) -> Result<bool, DomainError> {
        if expected_from.is_empty() {
            return Ok(false);
        }

        let mut tx = self.pool.begin().await.map_err(|err| {
            DomainError::Internal(format!("failed to begin CAS transaction: {err}"))
        })?;

        let mut qb: QueryBuilder<Sqlite> = QueryBuilder::new("UPDATE drops SET status = ");
        qb.push_bind(status_to_str(new_status));
        qb.push(", settled_preimage_hex = COALESCE(");
        qb.push_bind(settled_preimage_hex);
        qb.push(", settled_preimage_hex), updated_at = ");
        qb.push_bind(updated_at);
        qb.push(" WHERE drop_id = ");
        qb.push_bind(drop_id.as_str());
        qb.push(" AND status IN (");
        {
            let mut sep = qb.separated(", ");
            for expected in expected_from {
                sep.push_bind(status_to_str(*expected));
            }
        }
        qb.push(")");

        let result = qb
            .build()
            .execute(&mut *tx)
            .await
            .map_err(|err| DomainError::Internal(format!("CAS update failed: {err}")))?;

        if result.rows_affected() == 0 {
            tx.rollback().await.map_err(|err| {
                DomainError::Internal(format!("CAS rollback failed: {err}"))
            })?;
            return Ok(false);
        }

        match counter_delta {
            CounterDelta::None => {}
            CounterDelta::Settled { fee_base_delta } => {
                let row = sqlx::query(
                    "SELECT cumulative_lsp_fees_base FROM telemetry_counters WHERE id = 1",
                )
                .fetch_one(&mut *tx)
                .await
                .map_err(|err| {
                    DomainError::Internal(format!("failed to read telemetry_counters: {err}"))
                })?;
                let current_raw: String = row.try_get("cumulative_lsp_fees_base").map_err(|err| {
                    DomainError::Internal(format!("invalid cumulative_lsp_fees_base: {err}"))
                })?;
                let current_u128 = current_raw.parse::<u128>().map_err(|err| {
                    DomainError::Internal(format!("non-numeric cumulative_lsp_fees_base: {err}"))
                })?;
                let next_fees = current_u128
                    .checked_add(u128::from(fee_base_delta))
                    .ok_or_else(|| DomainError::Internal("fee counter overflow".to_string()))?
                    .to_string();

                sqlx::query(
                    "UPDATE telemetry_counters
                     SET cumulative_lsp_fees_base = ?,
                         settled_drops_count = settled_drops_count + 1,
                         updated_at = ?
                     WHERE id = 1",
                )
                .bind(next_fees)
                .bind(updated_at)
                .execute(&mut *tx)
                .await
                .map_err(|err| {
                    DomainError::Internal(format!("failed to increment settled telemetry: {err}"))
                })?;
            }
            CounterDelta::AutoRefund => {
                let res = sqlx::query(
                    "UPDATE telemetry_counters
                     SET auto_refunds_count = auto_refunds_count + 1,
                         updated_at = ?
                     WHERE id = 1",
                )
                .bind(updated_at)
                .execute(&mut *tx)
                .await
                .map_err(|err| {
                    DomainError::Internal(format!("failed to increment refund telemetry: {err}"))
                })?;
                if res.rows_affected() != 1 {
                    return Err(DomainError::Internal(
                        "missing telemetry_counters singleton row (id = 1)".to_string(),
                    ));
                }
            }
        }

        tx.commit().await.map_err(|err| {
            DomainError::Internal(format!("failed to commit CAS transaction: {err}"))
        })?;
        Ok(true)
    }

    async fn update_reissued_invoice(
        &self,
        drop_id: &DropId,
        hold_invoice: &str,
        manifest_json: &str,
        expiry_unix: i64,
        updated_at: i64,
    ) -> Result<bool, DomainError> {
        let result = sqlx::query(
            "UPDATE drops
             SET status = 'Pending',
                 hold_invoice = ?,
                 manifest_json = ?,
                 expiry_unix = ?,
                 updated_at = ?
             WHERE drop_id = ? AND status = 'Expired'",
        )
        .bind(hold_invoice)
        .bind(manifest_json)
        .bind(expiry_unix)
        .bind(updated_at)
        .bind(drop_id.as_str())
        .execute(&self.pool)
        .await
        .map_err(|err| {
            DomainError::Internal(format!("failed to update reissued invoice: {err}"))
        })?;

        Ok(result.rows_affected() == 1)
    }

    async fn update_rebalance_status(
        &self,
        status: &str,
        last_rebalance_unix: Option<i64>,
        updated_at: i64,
    ) -> Result<(), DomainError> {
        let res = sqlx::query(
            "UPDATE telemetry_counters
             SET last_rebalance_status = ?,
                 last_rebalance_unix = COALESCE(?, last_rebalance_unix),
                 updated_at = ?
             WHERE id = 1",
        )
        .bind(status)
        .bind(last_rebalance_unix)
        .bind(updated_at)
        .execute(&self.pool)
        .await
        .map_err(|err| {
            DomainError::Internal(format!("failed to update rebalance status: {err}"))
        })?;
        if res.rows_affected() != 1 {
            return Err(DomainError::Internal(
                "missing telemetry_counters singleton row (id = 1)".to_string(),
            ));
        }
        Ok(())
    }

    async fn get_telemetry_counters(&self) -> Result<TelemetryCounters, DomainError> {
        let row = sqlx::query(
            "SELECT
                cumulative_lsp_fees_base,
                settled_drops_count,
                auto_refunds_count,
                last_rebalance_unix,
                last_rebalance_status,
                updated_at
             FROM telemetry_counters
             WHERE id = 1",
        )
        .fetch_one(&self.pool)
        .await
        .map_err(|err| {
            DomainError::Internal(format!("failed to load telemetry_counters: {err}"))
        })?;

        Ok(TelemetryCounters {
            cumulative_lsp_fees_base: row
                .try_get("cumulative_lsp_fees_base")
                .map_err(|err| DomainError::Internal(err.to_string()))?,
            settled_drops_count: row
                .try_get("settled_drops_count")
                .map_err(|err| DomainError::Internal(err.to_string()))?,
            auto_refunds_count: row
                .try_get("auto_refunds_count")
                .map_err(|err| DomainError::Internal(err.to_string()))?,
            last_rebalance_unix: row
                .try_get("last_rebalance_unix")
                .map_err(|err| DomainError::Internal(err.to_string()))?,
            last_rebalance_status: row
                .try_get("last_rebalance_status")
                .map_err(|err| DomainError::Internal(err.to_string()))?,
            updated_at: row
                .try_get("updated_at")
                .map_err(|err| DomainError::Internal(err.to_string()))?,
        })
    }

    async fn purge_expired_drops(&self, cutoff_created_at: i64) -> Result<Vec<DropId>, DomainError> {
        let rows = sqlx::query(
            "DELETE FROM drops WHERE created_at <= ? RETURNING drop_id",
        )
        .bind(cutoff_created_at)
        .fetch_all(&self.pool)
        .await
        .map_err(|err| DomainError::Internal(format!("failed to purge expired drops: {err}")))?;

        let mut purged = Vec::with_capacity(rows.len());
        for row in rows {
            let raw_id: String = row
                .try_get("drop_id")
                .map_err(|err| DomainError::Internal(format!("invalid purged drop_id: {err}")))?;
            let drop_id = DropId::parse(&raw_id).map_err(|err| {
                DomainError::Internal(format!("corrupt purged drop_id '{raw_id}': {err}"))
            })?;
            purged.push(drop_id);
        }
        Ok(purged)
    }
}

fn status_to_str(status: DropStatus) -> &'static str {
    match status {
        DropStatus::Pending => "Pending",
        DropStatus::Held => "Held",
        DropStatus::Settled => "Settled",
        DropStatus::Cancelled => "Cancelled",
        DropStatus::Expired => "Expired",
    }
}

fn str_to_status(raw: &str) -> Result<DropStatus, DomainError> {
    match raw {
        "Pending" => Ok(DropStatus::Pending),
        "Held" => Ok(DropStatus::Held),
        "Settled" => Ok(DropStatus::Settled),
        "Cancelled" => Ok(DropStatus::Cancelled),
        "Expired" => Ok(DropStatus::Expired),
        other => Err(DomainError::Internal(format!(
            "unexpected drop status in SQLite: '{other}'"
        ))),
    }
}

fn row_to_drop_record(row: SqliteRow) -> Result<DropRecord, DomainError> {
    let raw_id: String = row
        .try_get("drop_id")
        .map_err(|err| DomainError::Internal(err.to_string()))?;
    let drop_id = DropId::parse(&raw_id).map_err(|err| {
        DomainError::Internal(format!("corrupt drop_id '{raw_id}' in SQLite: {err}"))
    })?;
    let is_demo_int: i64 = row
        .try_get("is_demo")
        .map_err(|err| DomainError::Internal(err.to_string()))?;
    let raw_status: String = row
        .try_get("status")
        .map_err(|err| DomainError::Internal(err.to_string()))?;

    Ok(DropRecord {
        drop_id,
        is_demo: is_demo_int != 0,
        status: str_to_status(&raw_status)?,
        payment_hash: row
            .try_get("payment_hash")
            .map_err(|err| DomainError::Internal(err.to_string()))?,
        hold_invoice: row
            .try_get("hold_invoice")
            .map_err(|err| DomainError::Internal(err.to_string()))?,
        seller_token_hash: row
            .try_get("seller_token_hash")
            .map_err(|err| DomainError::Internal(err.to_string()))?,
        net_udt_base: row
            .try_get("net_udt_base")
            .map_err(|err| DomainError::Internal(err.to_string()))?,
        fee_base: row
            .try_get("fee_base")
            .map_err(|err| DomainError::Internal(err.to_string()))?,
        buyer_total_base: row
            .try_get("buyer_total_base")
            .map_err(|err| DomainError::Internal(err.to_string()))?,
        manifest_json: row
            .try_get("manifest_json")
            .map_err(|err| DomainError::Internal(err.to_string()))?,
        preview_object_key: row
            .try_get("preview_object_key")
            .map_err(|err| DomainError::Internal(err.to_string()))?,
        preview_content_type: row
            .try_get("preview_content_type")
            .map_err(|err| DomainError::Internal(err.to_string()))?,
        ciphertext_object_key: row
            .try_get("ciphertext_object_key")
            .map_err(|err| DomainError::Internal(err.to_string()))?,
        settled_preimage_hex: row
            .try_get("settled_preimage_hex")
            .map_err(|err| DomainError::Internal(err.to_string()))?,
        expiry_unix: row
            .try_get("expiry_unix")
            .map_err(|err| DomainError::Internal(err.to_string()))?,
        created_at: row
            .try_get("created_at")
            .map_err(|err| DomainError::Internal(err.to_string()))?,
        updated_at: row
            .try_get("updated_at")
            .map_err(|err| DomainError::Internal(err.to_string()))?,
    })
}

fn map_insert_error(err: sqlx::Error) -> DomainError {
    if let sqlx::Error::Database(ref db_err) = err
        && db_err.is_unique_violation()
    {
        return DomainError::Conflict(format!(
            "drop or payment_hash already exists: {}",
            db_err.message()
        ));
    }
    DomainError::Internal(format!("failed to insert drop row: {err}"))
}

/// Normalizes `_sqlx_migrations` checksums ONLY when the stored SHA-384 digest differs
/// strictly by CRLF vs LF line endings from the compiled migration SQL.
/// Dirty rows (`success = 0`) and content mismatches are left untouched so `sqlx` fails closed.
async fn reconcile_eol_migration_checksums(
    pool: &SqlitePool,
    migrator: &Migrator,
) -> Result<(), DomainError> {
    let table_exists: Option<(i64,)> = sqlx::query_as(
        "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = '_sqlx_migrations'",
    )
    .fetch_optional(pool)
    .await
    .map_err(|err| {
        DomainError::Internal(format!("failed to inspect _sqlx_migrations table: {err}"))
    })?;
    if table_exists.is_none() {
        return Ok(());
    }

    let applied: Vec<(i64, Vec<u8>)> = sqlx::query_as(
        "SELECT version, checksum FROM _sqlx_migrations WHERE success != 0 ORDER BY version",
    )
    .fetch_all(pool)
    .await
    .map_err(|err| {
        DomainError::Internal(format!("failed to read applied _sqlx_migrations: {err}"))
    })?;

    for (version, stored_checksum) in applied {
        let Some(migration) = migrator
            .iter()
            .find(|m| m.version == version && !m.migration_type.is_down_migration())
        else {
            continue;
        };

        if stored_checksum.as_slice() == migration.checksum.as_ref() {
            continue;
        }

        let lf_sql = migration.sql.as_str().replace("\r\n", "\n");
        let crlf_sql = lf_sql.replace('\n', "\r\n");
        let lf_digest = Sha384::digest(lf_sql.as_bytes());
        let crlf_digest = Sha384::digest(crlf_sql.as_bytes());

        if stored_checksum.as_slice() == lf_digest.as_slice()
            || stored_checksum.as_slice() == crlf_digest.as_slice()
        {
            tracing::warn!(
                version,
                description = %migration.description,
                "normalizing _sqlx_migrations line-ending-only checksum difference (CRLF/LF)"
            );
            sqlx::query(
                "UPDATE _sqlx_migrations SET checksum = ? WHERE version = ? AND checksum = ?",
            )
            .bind(migration.checksum.as_ref())
            .bind(version)
            .bind(&stored_checksum)
            .execute(pool)
            .await
            .map_err(|err| {
                DomainError::Internal(format!(
                    "failed to normalize _sqlx_migrations checksum for version {version}: {err}"
                ))
            })?;
        }
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::time::{SystemTime, UNIX_EPOCH};

    struct TempDbDir(PathBuf);

    impl TempDbDir {
        fn new(label: &str) -> Self {
            let nanos = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .expect("clock after epoch")
                .as_nanos();
            let dir = std::env::temp_dir().join(format!(
                "kagidrop_sqlite_{label}_{}_{}",
                std::process::id(),
                nanos
            ));
            std::fs::create_dir_all(&dir).expect("create temp db dir");
            Self(dir)
        }

        fn db_url(&self) -> String {
            let db_path = self.0.join("test.db");
            format!("sqlite://{}", db_path.to_string_lossy().replace('\\', "/"))
        }
    }

    impl Drop for TempDbDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[tokio::test]
    async fn connect_normalizes_crlf_migration_checksum_and_preserves_data() {
        let dir = TempDbDir::new("eol_ok");
        let db_url = dir.db_url();

        let repo = SqliteDropRepository::connect(&db_url)
            .await
            .expect("initial connect");
        sqlx::query("UPDATE telemetry_counters SET settled_drops_count = 42 WHERE id = 1")
            .execute(repo.pool())
            .await
            .expect("seed sentinel counter");

        let migrator = sqlx::migrate!("./migrations");
        let m2 = migrator
            .iter()
            .find(|m| m.version == 2 && !m.migration_type.is_down_migration())
            .expect("migration 2 present");
        let lf_sql = m2.sql.as_str().replace("\r\n", "\n");
        let crlf_sql = lf_sql.replace('\n', "\r\n");
        let crlf_checksum = Sha384::digest(crlf_sql.as_bytes()).to_vec();

        sqlx::query("UPDATE _sqlx_migrations SET checksum = ? WHERE version = 2")
            .bind(&crlf_checksum)
            .execute(repo.pool())
            .await
            .expect("simulate legacy CRLF checksum");
        repo.pool().close().await;

        let reconnected = SqliteDropRepository::connect(&db_url)
            .await
            .expect("reconnect should normalize CRLF/LF checksum");

        let counters = reconnected
            .get_telemetry_counters()
            .await
            .expect("read telemetry counters");
        assert_eq!(counters.settled_drops_count, 42);

        let (stored_checksum,): (Vec<u8>,) =
            sqlx::query_as("SELECT checksum FROM _sqlx_migrations WHERE version = 2")
                .fetch_one(reconnected.pool())
                .await
                .expect("read normalized checksum");
        assert_eq!(stored_checksum.as_slice(), m2.checksum.as_ref());
    }

    #[tokio::test]
    async fn connect_rejects_tampered_migration_checksum() {
        let dir = TempDbDir::new("tampered");
        let db_url = dir.db_url();

        let repo = SqliteDropRepository::connect(&db_url)
            .await
            .expect("initial connect");
        let tampered = vec![0xAAu8; 48];
        sqlx::query("UPDATE _sqlx_migrations SET checksum = ? WHERE version = 2")
            .bind(&tampered)
            .execute(repo.pool())
            .await
            .expect("tamper checksum");
        repo.pool().close().await;

        let err = SqliteDropRepository::connect(&db_url)
            .await
            .expect_err("tampered checksum must fail closed");
        match err {
            DomainError::Internal(msg) => {
                assert!(
                    msg.contains("SQLite migration failed"),
                    "unexpected error message: {msg}"
                );
            }
            other => panic!("expected DomainError::Internal, got {other:?}"),
        }
    }
}
