use chrono::{DateTime, Utc};
use sqlx::{sqlite::SqliteConnection, Row, SqlitePool};
use uuid::Uuid;

use crate::{
    error::{AppError, AppResult},
    quota::{
        build_summary, default_sync_interval_seconds, mask_secret, parse_account_status,
        parse_connection_status, parse_period_type, parse_provider_type, parse_quota_unit,
        ConfigBackup, ConnectionBackup, ConnectionInput, ConnectionStatus, DisplaySettings,
        ImportConfigResult, ProviderConnection, QuotaAccount, QuotaSummary, QuotaWindow,
        RequestActivity,
    },
};

pub async fn save_connection(
    pool: &SqlitePool,
    input: ConnectionInput,
) -> AppResult<ProviderConnection> {
    let now = Utc::now();
    let provider_type = input.provider_type.clone();
    let id = input.id.unwrap_or_else(|| Uuid::new_v4().to_string());
    let enabled = input.enabled.unwrap_or(true);
    let management_key =
        resolve_management_key(pool, &id, &provider_type, &input.management_key).await?;

    sqlx::query(
        r#"
        INSERT INTO provider_connections
            (id, provider_type, display_name, base_url, management_key, enabled, status, created_at, updated_at)
        VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
        ON CONFLICT(id) DO UPDATE SET
            display_name = excluded.display_name,
            base_url = excluded.base_url,
            management_key = excluded.management_key,
            enabled = excluded.enabled,
            updated_at = excluded.updated_at
        "#,
    )
    .bind(&id)
    .bind(provider_type.to_string())
    .bind(input.display_name)
    .bind(input.base_url)
    .bind(management_key)
    .bind(enabled as i64)
    .bind(ConnectionStatus::Unknown.to_string())
    .bind(now.to_rfc3339())
    .bind(now.to_rfc3339())
    .execute(pool)
    .await?;

    get_connection(pool, &id).await
}

async fn resolve_management_key(
    pool: &SqlitePool,
    id: &str,
    provider_type: &crate::quota::ProviderType,
    input_secret: &str,
) -> AppResult<String> {
    let existing = sqlx::query("SELECT management_key FROM provider_connections WHERE id = ?1")
        .bind(id)
        .fetch_optional(pool)
        .await?
        .map(|row| row.try_get::<String, _>("management_key"))
        .transpose()?
        .unwrap_or_default();
    if input_secret.trim().is_empty() {
        return Ok(existing);
    }
    match provider_type {
        crate::quota::ProviderType::Volcengine => merge_secret_fields(
            &existing,
            input_secret,
            &["accessKeyId", "secretAccessKey", "codingWebCookie"],
        ),
        crate::quota::ProviderType::Qianwen => {
            merge_secret_fields(&existing, input_secret, &["qianwenCookie"])
        }
        crate::quota::ProviderType::CliProxyApi => Ok(input_secret.to_string()),
    }
}

fn merge_secret_fields(existing: &str, input_secret: &str, keys: &[&str]) -> AppResult<String> {
    let mut input: serde_json::Value =
        serde_json::from_str(input_secret).map_err(|error| AppError::Message(error.to_string()))?;
    let existing: serde_json::Value = serde_json::from_str(existing).unwrap_or_default();
    for key in keys {
        let is_empty = input
            .get(key)
            .and_then(|value| value.as_str())
            .map(|value| value.trim().is_empty())
            .unwrap_or(true);
        if is_empty {
            if let Some(value) = existing.get(key).and_then(|value| value.as_str()) {
                input[*key] = serde_json::Value::String(value.to_string());
            }
        }
    }
    serde_json::to_string(&input).map_err(|error| AppError::Message(error.to_string()))
}

pub async fn list_connections(pool: &SqlitePool) -> AppResult<Vec<ProviderConnection>> {
    let rows = sqlx::query(
        r#"
        SELECT id, provider_type, display_name, base_url, management_key, enabled, status,
               last_synced_at, created_at, updated_at
        FROM provider_connections
        ORDER BY updated_at DESC, created_at DESC
        "#,
    )
    .fetch_all(pool)
    .await?;

    let mut connections = Vec::new();
    for row in rows {
        match row_to_connection(row) {
            Ok(connection) => connections.push(connection),
            Err(error) => tracing::warn!(error = %error, "skip invalid provider connection row"),
        }
    }
    Ok(connections)
}

pub async fn export_connections_backup(pool: &SqlitePool) -> AppResult<ConfigBackup> {
    let connections = sqlx::query(
        r#"
        SELECT id, provider_type, display_name, base_url, management_key, enabled, created_at, updated_at
        FROM provider_connections
        ORDER BY updated_at DESC, created_at DESC
        "#,
    )
    .fetch_all(pool)
    .await?
    .into_iter()
    .filter_map(|row| {
        let id = row.try_get::<String, _>("id").ok()?;
        let provider_type = row
            .try_get::<String, _>("provider_type")
            .ok()
            .map(|value| parse_provider_type(&value))?;
        let display_name = row.try_get::<String, _>("display_name").ok()?;
        let base_url = row.try_get::<String, _>("base_url").ok()?;
        let management_key = row.try_get::<String, _>("management_key").ok()?;
        let enabled = row.try_get::<i64, _>("enabled").ok().unwrap_or(1) != 0;
        let created_at = row
            .try_get::<String, _>("created_at")
            .ok()
            .and_then(|value| DateTime::parse_from_rfc3339(&value).ok())
            .map(|value| value.with_timezone(&Utc))?;
        let updated_at = row
            .try_get::<String, _>("updated_at")
            .ok()
            .and_then(|value| DateTime::parse_from_rfc3339(&value).ok())
            .map(|value| value.with_timezone(&Utc))?;
        Some(ConnectionBackup {
            id,
            provider_type,
            display_name,
            base_url,
            management_key,
            enabled,
            created_at,
            updated_at,
        })
    })
    .collect();

    Ok(ConfigBackup {
        schema: "token-ball.connection-backup.v1".to_string(),
        exported_at: Utc::now(),
        connections,
    })
}

pub async fn import_connections_backup(
    pool: &SqlitePool,
    backup: ConfigBackup,
) -> AppResult<ImportConfigResult> {
    let expected_schema = "token-ball.connection-backup.v1";
    if backup.schema != expected_schema {
        return Err(AppError::Message(format!(
            "备份文件版本不受支持：{}",
            backup.schema
        )));
    }

    let mut imported = 0usize;
    let mut keep_ids = Vec::with_capacity(backup.connections.len());
    for connection in backup.connections {
        keep_ids.push(connection.id.clone());
        let now = Utc::now().to_rfc3339();
        sqlx::query(
            r#"
            INSERT INTO provider_connections
                (id, provider_type, display_name, base_url, management_key, enabled, status, last_synced_at, created_at, updated_at)
            VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, NULL, ?8, ?9)
            ON CONFLICT(id) DO UPDATE SET
                provider_type = excluded.provider_type,
                display_name = excluded.display_name,
                base_url = excluded.base_url,
                management_key = excluded.management_key,
                enabled = excluded.enabled,
                updated_at = excluded.updated_at
            "#,
        )
        .bind(&connection.id)
        .bind(connection.provider_type.to_string())
        .bind(connection.display_name)
        .bind(connection.base_url)
        .bind(connection.management_key)
        .bind(connection.enabled as i64)
        .bind(ConnectionStatus::Unknown.to_string())
        .bind(connection.created_at.to_rfc3339())
        .bind(now)
        .execute(pool)
        .await?;
        imported += 1;
    }

    if !keep_ids.is_empty() {
        let placeholders = keep_ids.iter().map(|_| "?").collect::<Vec<_>>().join(", ");
        let sql = format!("DELETE FROM provider_connections WHERE id NOT IN ({placeholders})");
        let mut query = sqlx::query(&sql);
        for id in &keep_ids {
            query = query.bind(id);
        }
        query.execute(pool).await?;
    } else {
        sqlx::query("DELETE FROM provider_connections")
            .execute(pool)
            .await?;
    }

    Ok(ImportConfigResult {
        imported_connections: imported,
    })
}

pub async fn get_connection(pool: &SqlitePool, id: &str) -> AppResult<ProviderConnection> {
    let row = sqlx::query(
        r#"
        SELECT id, provider_type, display_name, base_url, management_key, enabled, status,
               last_synced_at, created_at, updated_at
        FROM provider_connections
        WHERE id = ?1
        "#,
    )
    .bind(id)
    .fetch_one(pool)
    .await?;

    row_to_connection(row)
}

pub async fn get_connection_secret(
    pool: &SqlitePool,
    id: &str,
) -> AppResult<(ProviderConnection, String)> {
    let row = sqlx::query(
        r#"
        SELECT id, provider_type, display_name, base_url, management_key, enabled, status,
               last_synced_at, created_at, updated_at
        FROM provider_connections
        WHERE id = ?1
        "#,
    )
    .bind(id)
    .fetch_one(pool)
    .await?;
    let key: String = row.try_get("management_key")?;
    Ok((row_to_connection(row)?, key))
}

pub async fn delete_connection(pool: &SqlitePool, id: &str) -> AppResult<()> {
    sqlx::query("DELETE FROM provider_connections WHERE id = ?1")
        .bind(id)
        .execute(pool)
        .await?;
    Ok(())
}

pub async fn set_connection_enabled(
    pool: &SqlitePool,
    id: &str,
    enabled: bool,
) -> AppResult<ProviderConnection> {
    sqlx::query(
        r#"
        UPDATE provider_connections
        SET enabled = ?2, updated_at = ?3
        WHERE id = ?1
        "#,
    )
    .bind(id)
    .bind(enabled as i64)
    .bind(Utc::now().to_rfc3339())
    .execute(pool)
    .await?;
    get_connection(pool, id).await
}

pub async fn update_connection_status(
    pool: &SqlitePool,
    id: &str,
    status: ConnectionStatus,
    last_synced_at: Option<DateTime<Utc>>,
) -> AppResult<()> {
    sqlx::query(
        r#"
        UPDATE provider_connections
        SET status = ?2, last_synced_at = COALESCE(?3, last_synced_at), updated_at = ?4
        WHERE id = ?1
        "#,
    )
    .bind(id)
    .bind(status.to_string())
    .bind(last_synced_at.map(|dt| dt.to_rfc3339()))
    .bind(Utc::now().to_rfc3339())
    .execute(pool)
    .await?;
    Ok(())
}

async fn replace_accounts_in_executor(
    executor: &mut SqliteConnection,
    accounts: &[QuotaAccount],
) -> AppResult<()> {
    for account in accounts {
        let recent_requests = serde_json::to_string(&account.recent_requests)
            .map_err(|error| AppError::Message(error.to_string()))?;
        sqlx::query(
            r#"
            INSERT INTO provider_accounts
                (id, connection_id, external_id, display_name, masked_identifier, plan_name, status,
                 success_count, failed_count, recent_requests, subscription_until, chatgpt_account_id, last_synced_at)
            VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)
            ON CONFLICT(connection_id, external_id) DO UPDATE SET
                display_name = excluded.display_name,
                masked_identifier = excluded.masked_identifier,
                plan_name = excluded.plan_name,
                status = excluded.status,
                success_count = excluded.success_count,
                failed_count = excluded.failed_count,
                recent_requests = excluded.recent_requests,
                subscription_until = excluded.subscription_until,
                chatgpt_account_id = excluded.chatgpt_account_id,
                last_synced_at = excluded.last_synced_at
            "#,
        )
        .bind(&account.id)
        .bind(&account.connection_id)
        .bind(&account.external_id)
        .bind(&account.display_name)
        .bind(&account.masked_identifier)
        .bind(&account.plan_name)
        .bind(account.status.to_string())
        .bind(account.success_count)
        .bind(account.failed_count)
        .bind(recent_requests)
        .bind(account.subscription_until.map(|dt| dt.to_rfc3339()))
        .bind(&account.chatgpt_account_id)
        .bind(account.synced_at.to_rfc3339())
        .execute(&mut *executor)
        .await?;

        sqlx::query("DELETE FROM quota_snapshots WHERE account_id = ?1")
            .bind(&account.id)
            .execute(&mut *executor)
            .await?;

        let snapshot_id = Uuid::new_v4().to_string();
        sqlx::query(
            r#"
            INSERT INTO quota_snapshots
                (id, account_id, status, critical_window_id, next_reset_at, collected_at)
            VALUES (?1, ?2, ?3, ?4, ?5, ?6)
            "#,
        )
        .bind(&snapshot_id)
        .bind(&account.id)
        .bind(account.status.to_string())
        .bind(&account.critical_window_id)
        .bind(account.next_reset_at.map(|dt| dt.to_rfc3339()))
        .bind(account.synced_at.to_rfc3339())
        .execute(&mut *executor)
        .await?;

        for window in &account.windows {
            sqlx::query(
                r#"
                INSERT INTO quota_windows
                    (id, snapshot_id, name, period_type, period_seconds, total, used, remaining,
                     remaining_percent, unit, reset_at, is_active, is_current_constraint, data_source)
                VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)
                "#,
            )
            .bind(&window.id)
            .bind(&snapshot_id)
            .bind(&window.name)
            .bind(window.period_type.to_string())
            .bind(window.period_seconds)
            .bind(window.total)
            .bind(window.used)
            .bind(window.remaining)
            .bind(window.remaining_percent)
            .bind(window.unit.to_string())
            .bind(window.reset_at.map(|dt| dt.to_rfc3339()))
            .bind(window.is_active as i64)
            .bind(window.is_current_constraint as i64)
            .bind(&window.data_source)
            .execute(&mut *executor)
            .await?;
        }
    }
    Ok(())
}

pub async fn replace_connection_accounts(
    pool: &SqlitePool,
    connection_id: &str,
    accounts: &[QuotaAccount],
) -> AppResult<()> {
    let mut transaction = pool.begin().await?;
    let old_account_ids = sqlx::query("SELECT id FROM provider_accounts WHERE connection_id = ?1")
        .bind(connection_id)
        .fetch_all(&mut *transaction)
        .await?;
    for row in old_account_ids {
        let account_id: String = row.try_get("id")?;
        sqlx::query(
            r#"
            DELETE FROM quota_windows
            WHERE snapshot_id IN (SELECT id FROM quota_snapshots WHERE account_id = ?1)
            "#,
        )
        .bind(&account_id)
        .execute(&mut *transaction)
        .await?;
        sqlx::query("DELETE FROM quota_snapshots WHERE account_id = ?1")
            .bind(&account_id)
            .execute(&mut *transaction)
            .await?;
    }
    sqlx::query("DELETE FROM provider_accounts WHERE connection_id = ?1")
        .bind(connection_id)
        .execute(&mut *transaction)
        .await?;
    replace_accounts_in_executor(&mut *transaction, accounts).await?;
    transaction.commit().await?;
    Ok(())
}

pub async fn load_accounts(pool: &SqlitePool) -> AppResult<Vec<QuotaAccount>> {
    Ok(load_accounts_with_collection_times(pool).await?.0)
}

pub async fn load_accounts_with_collection_times(
    pool: &SqlitePool,
) -> AppResult<(
    Vec<QuotaAccount>,
    std::collections::HashMap<String, Option<DateTime<Utc>>>,
)> {
    let account_rows = sqlx::query(
        r#"
        SELECT a.id, a.connection_id, a.external_id, a.display_name, a.masked_identifier,
               a.plan_name, a.success_count, a.failed_count, a.recent_requests, a.subscription_until,
               a.chatgpt_account_id,
               s.status, s.critical_window_id, s.next_reset_at, s.collected_at
        FROM provider_accounts a
        LEFT JOIN quota_snapshots s ON s.account_id = a.id
        ORDER BY a.display_name ASC
        "#,
    )
    .fetch_all(pool)
    .await?;

    let mut accounts = Vec::new();
    let mut collection_times = std::collections::HashMap::new();
    for row in account_rows {
        let account_id: String = row.try_get("id")?;
        let snapshot_id: Option<String> =
            sqlx::query("SELECT id FROM quota_snapshots WHERE account_id = ?1 LIMIT 1")
                .bind(&account_id)
                .fetch_optional(pool)
                .await?
                .map(|snapshot| snapshot.try_get("id"))
                .transpose()?;
        let windows = if let Some(snapshot_id) = snapshot_id {
            load_windows(pool, &snapshot_id).await?
        } else {
            Vec::new()
        };
        let collected_at = parse_dt(row.try_get::<Option<String>, _>("collected_at")?);
        let synced_at = collected_at.unwrap_or_else(Utc::now);
        collection_times.insert(account_id.clone(), collected_at);

        accounts.push(QuotaAccount {
            id: account_id,
            connection_id: row.try_get("connection_id")?,
            external_id: row.try_get("external_id")?,
            display_name: row.try_get("display_name")?,
            masked_identifier: row.try_get("masked_identifier")?,
            plan_name: row.try_get("plan_name")?,
            status: parse_account_status(
                &row.try_get::<Option<String>, _>("status")?
                    .unwrap_or_default(),
            ),
            windows,
            critical_window_id: row.try_get("critical_window_id")?,
            next_reset_at: parse_dt(row.try_get("next_reset_at")?),
            success_count: row.try_get("success_count")?,
            failed_count: row.try_get("failed_count")?,
            recent_requests: parse_recent_requests(row.try_get("recent_requests")?),
            subscription_until: parse_dt(row.try_get("subscription_until")?),
            chatgpt_account_id: row.try_get("chatgpt_account_id")?,
            synced_at,
        });
    }
    Ok((accounts, collection_times))
}

pub async fn load_summary(pool: &SqlitePool, stale: bool) -> AppResult<QuotaSummary> {
    let accounts = load_accounts(pool).await?;
    let status = list_connections(pool)
        .await?
        .first()
        .map(|connection| connection.status.clone())
        .unwrap_or(ConnectionStatus::Unknown);
    Ok(build_summary(accounts, status, stale))
}

pub async fn ensure_default_settings(pool: &SqlitePool) -> AppResult<()> {
    normalize_legacy_settings(pool).await?;
    let default_sync_interval = default_sync_interval_seconds().to_string();
    for (key, value) in [
        ("orb.size", "84"),
        ("orb.visible", "true"),
        ("orb.carouselIntervalMs", "4000"),
    ] {
        sqlx::query(
            r#"
            INSERT INTO settings (key, value, updated_at)
            VALUES (?1, ?2, ?3)
            ON CONFLICT(key) DO NOTHING
            "#,
        )
        .bind(key)
        .bind(value)
        .bind(Utc::now().to_rfc3339())
        .execute(pool)
        .await?;
    }
    sqlx::query(
        r#"
        INSERT INTO settings (key, value, updated_at)
        VALUES (?1, ?2, ?3)
        ON CONFLICT(key) DO NOTHING
        "#,
    )
    .bind("sync.intervalSeconds")
    .bind(default_sync_interval)
    .bind(Utc::now().to_rfc3339())
    .execute(pool)
    .await?;
    if get_setting(pool, "display.quota").await?.is_none() {
        let default_settings = DisplaySettings::default();
        let value = serde_json::to_string(&default_settings)
            .map_err(|error| AppError::Message(error.to_string()))?;
        sqlx::query(
            r#"
            INSERT INTO settings (key, value, updated_at)
            VALUES (?1, ?2, ?3)
            ON CONFLICT(key) DO NOTHING
            "#,
        )
        .bind("display.quota")
        .bind(value)
        .bind(Utc::now().to_rfc3339())
        .execute(pool)
        .await?;
    }
    Ok(())
}

async fn normalize_legacy_settings(pool: &SqlitePool) -> AppResult<()> {
    let current = get_setting(pool, "sync.intervalSeconds").await?;
    if matches!(current.as_deref(), Some("180") | Some("1800")) {
        sqlx::query(
            r#"
            UPDATE settings
            SET value = ?2, updated_at = ?3
            WHERE key = ?1
            "#,
        )
        .bind("sync.intervalSeconds")
        .bind("3600")
        .bind(Utc::now().to_rfc3339())
        .execute(pool)
        .await?;
    }
    Ok(())
}

pub async fn get_bool_setting(pool: &SqlitePool, key: &str, default: bool) -> AppResult<bool> {
    Ok(get_setting(pool, key)
        .await?
        .and_then(|value| value.parse::<bool>().ok())
        .unwrap_or(default))
}

pub async fn set_bool_setting(pool: &SqlitePool, key: &str, value: bool) -> AppResult<()> {
    set_setting(pool, key, &value.to_string()).await
}

pub async fn set_setting(pool: &SqlitePool, key: &str, value: &str) -> AppResult<()> {
    sqlx::query(
        r#"
        INSERT INTO settings (key, value, updated_at)
        VALUES (?1, ?2, ?3)
        ON CONFLICT(key) DO UPDATE SET
            value = excluded.value,
            updated_at = excluded.updated_at
        "#,
    )
    .bind(key)
    .bind(value)
    .bind(Utc::now().to_rfc3339())
    .execute(pool)
    .await?;
    Ok(())
}

pub async fn load_display_settings(pool: &SqlitePool) -> AppResult<DisplaySettings> {
    let value = get_setting(pool, "display.quota").await?;
    let mut settings: DisplaySettings = value
        .and_then(|raw| serde_json::from_str(&raw).ok())
        .unwrap_or_default();
    if let Some(sync_interval) = load_sync_interval_seconds(pool).await? {
        settings.sync_interval_seconds = sync_interval;
    }
    Ok(settings)
}

pub async fn save_display_settings(
    pool: &SqlitePool,
    settings: &DisplaySettings,
) -> AppResult<DisplaySettings> {
    let settings = normalize_display_settings(settings);
    let value =
        serde_json::to_string(&settings).map_err(|error| AppError::Message(error.to_string()))?;
    sqlx::query(
        r#"
        INSERT INTO settings (key, value, updated_at)
        VALUES (?1, ?2, ?3)
        ON CONFLICT(key) DO UPDATE SET
            value = excluded.value,
            updated_at = excluded.updated_at
        "#,
    )
    .bind("display.quota")
    .bind(value)
    .bind(Utc::now().to_rfc3339())
    .execute(pool)
    .await?;
    set_setting(
        pool,
        "sync.intervalSeconds",
        &settings.sync_interval_seconds.to_string(),
    )
    .await?;
    Ok(settings.clone())
}

fn normalize_display_settings(settings: &DisplaySettings) -> DisplaySettings {
    let mut settings = settings.clone();
    settings.sync_interval_seconds = clamp_sync_interval_seconds(settings.sync_interval_seconds);
    let (min_delay, max_delay) = clamp_random_sync_delay_range(
        settings.random_sync_delay_min_seconds,
        settings.random_sync_delay_max_seconds,
    );
    settings.random_sync_delay_min_seconds = min_delay;
    settings.random_sync_delay_max_seconds = max_delay;
    settings
}

pub fn clamp_sync_interval_seconds(value: u64) -> u64 {
    value.clamp(60, 86_400)
}

pub fn clamp_random_sync_delay_range(min: u64, max: u64) -> (u64, u64) {
    let min = min.clamp(0, 3_600);
    let max = max.clamp(0, 3_600);
    if min <= max {
        (min, max)
    } else {
        (max, min)
    }
}

pub async fn load_sync_interval_seconds(pool: &SqlitePool) -> AppResult<Option<u64>> {
    Ok(get_setting(pool, "sync.intervalSeconds")
        .await?
        .and_then(|value| value.parse::<u64>().ok())
        .map(clamp_sync_interval_seconds))
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginManifest {
    pub id: String,
    pub name: String,
    pub version: String,
    pub category: String,
    pub capability: String,
    pub permissions: Vec<String>,
    pub installed: bool,
    pub enabled: bool,
    pub configurable: bool,
    pub built_in: bool,
    pub settings_key: Option<String>,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginInput {
    pub id: String,
    pub name: String,
    pub version: String,
    pub category: String,
    pub capability: String,
    #[serde(default)]
    pub permissions: Vec<String>,
    #[serde(default)]
    pub configurable: bool,
}

pub async fn ensure_default_plugins(pool: &SqlitePool) -> AppResult<()> {
    for plugin in built_in_plugins() {
        let value =
            serde_json::to_string(&plugin).map_err(|error| AppError::Message(error.to_string()))?;
        sqlx::query(
            r#"
            INSERT INTO plugins (id, value, updated_at)
            VALUES (?1, ?2, ?3)
            ON CONFLICT(id) DO NOTHING
            "#,
        )
        .bind(&plugin.id)
        .bind(value)
        .bind(Utc::now().to_rfc3339())
        .execute(pool)
        .await?;
    }
    Ok(())
}

pub async fn list_plugins(pool: &SqlitePool) -> AppResult<Vec<PluginManifest>> {
    let rows = sqlx::query("SELECT value FROM plugins ORDER BY id ASC")
        .fetch_all(pool)
        .await?;
    let mut plugins = Vec::new();
    for row in rows {
        let value: String = row.try_get("value")?;
        if let Ok(plugin) = serde_json::from_str::<PluginManifest>(&value) {
            plugins.push(plugin);
        }
    }
    Ok(plugins)
}

pub async fn set_plugin_enabled(
    pool: &SqlitePool,
    id: &str,
    enabled: bool,
) -> AppResult<Vec<PluginManifest>> {
    let row = sqlx::query("SELECT value FROM plugins WHERE id = ?1")
        .bind(id)
        .fetch_one(pool)
        .await?;
    let value: String = row.try_get("value")?;
    let mut plugin: PluginManifest =
        serde_json::from_str(&value).map_err(|error| AppError::Message(error.to_string()))?;
    plugin.enabled = enabled;
    let value =
        serde_json::to_string(&plugin).map_err(|error| AppError::Message(error.to_string()))?;
    sqlx::query("UPDATE plugins SET value = ?2, updated_at = ?3 WHERE id = ?1")
        .bind(id)
        .bind(value)
        .bind(Utc::now().to_rfc3339())
        .execute(pool)
        .await?;
    list_plugins(pool).await
}

pub async fn add_plugin(pool: &SqlitePool, input: PluginInput) -> AppResult<Vec<PluginManifest>> {
    let id = input.id.trim();
    if id.is_empty() {
        return Err(AppError::Message("插件 ID 不能为空".to_string()));
    }
    let plugin = PluginManifest {
        id: id.to_string(),
        name: input.name.trim().to_string(),
        version: input.version.trim().to_string(),
        category: input.category.trim().to_string(),
        capability: input.capability.trim().to_string(),
        permissions: input.permissions,
        installed: true,
        enabled: true,
        configurable: input.configurable,
        built_in: false,
        settings_key: Some(format!("plugin.{id}")),
    };
    let value =
        serde_json::to_string(&plugin).map_err(|error| AppError::Message(error.to_string()))?;
    sqlx::query(
        r#"
        INSERT INTO plugins (id, value, updated_at)
        VALUES (?1, ?2, ?3)
        ON CONFLICT(id) DO UPDATE SET
            value = excluded.value,
            updated_at = excluded.updated_at
        "#,
    )
    .bind(&plugin.id)
    .bind(value)
    .bind(Utc::now().to_rfc3339())
    .execute(pool)
    .await?;
    list_plugins(pool).await
}

pub async fn delete_plugin(pool: &SqlitePool, id: &str) -> AppResult<Vec<PluginManifest>> {
    let row = sqlx::query("SELECT value FROM plugins WHERE id = ?1")
        .bind(id)
        .fetch_one(pool)
        .await?;
    let value: String = row.try_get("value")?;
    let plugin: PluginManifest =
        serde_json::from_str(&value).map_err(|error| AppError::Message(error.to_string()))?;
    if plugin.built_in {
        return Err(AppError::Message("内置插件不能删除，只能停用".to_string()));
    }
    sqlx::query("DELETE FROM plugins WHERE id = ?1")
        .bind(id)
        .execute(pool)
        .await?;
    list_plugins(pool).await
}

fn built_in_plugins() -> Vec<PluginManifest> {
    vec![PluginManifest {
        id: "volcengine-provider".to_string(),
        name: "火山引擎 Provider".to_string(),
        version: "0.1.0".to_string(),
        category: "provider".to_string(),
        capability: "提供火山方舟 OpenAI-compatible 接入、连通性测试和基础账号显示。".to_string(),
        permissions: vec![
            "network:ark.volces.com".to_string(),
            "secret:api-key".to_string(),
        ],
        installed: true,
        enabled: true,
        configurable: true,
        built_in: true,
        settings_key: Some("provider.volcengine".to_string()),
    }]
}

#[allow(dead_code)]
pub async fn get_setting(pool: &SqlitePool, key: &str) -> AppResult<Option<String>> {
    let row = sqlx::query("SELECT value FROM settings WHERE key = ?1")
        .bind(key)
        .fetch_optional(pool)
        .await?;
    Ok(row.map(|row| row.try_get("value")).transpose()?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use sqlx::SqlitePool;

    async fn memory_pool() -> SqlitePool {
        let pool = SqlitePool::connect("sqlite::memory:").await.unwrap();
        crate::storage::database::run_migrations_for_test(&pool)
            .await
            .unwrap();
        pool
    }

    #[tokio::test]
    async fn normalizes_legacy_sync_interval_to_hourly() {
        let pool = memory_pool().await;
        sqlx::query(
            r#"
            INSERT INTO settings (key, value, updated_at)
            VALUES ('sync.intervalSeconds', '180', '2026-07-26T00:00:00Z')
            "#,
        )
        .execute(&pool)
        .await
        .unwrap();

        ensure_default_settings(&pool).await.unwrap();

        let value = get_setting(&pool, "sync.intervalSeconds").await.unwrap();
        assert_eq!(value.as_deref(), Some("3600"));
    }
}

async fn load_windows(pool: &SqlitePool, snapshot_id: &str) -> AppResult<Vec<QuotaWindow>> {
    let rows = sqlx::query(
        r#"
        SELECT id, name, period_type, period_seconds, total, used, remaining, remaining_percent,
               unit, reset_at, is_active, is_current_constraint, data_source
        FROM quota_windows
        WHERE snapshot_id = ?1
        ORDER BY rowid ASC
        "#,
    )
    .bind(snapshot_id)
    .fetch_all(pool)
    .await?;

    rows.into_iter()
        .map(|row| {
            Ok(QuotaWindow {
                id: row.try_get("id")?,
                name: row.try_get("name")?,
                period_type: parse_period_type(&row.try_get::<String, _>("period_type")?),
                period_seconds: row.try_get("period_seconds")?,
                total: row.try_get("total")?,
                used: row.try_get("used")?,
                remaining: row.try_get("remaining")?,
                remaining_percent: row.try_get("remaining_percent")?,
                unit: parse_quota_unit(&row.try_get::<String, _>("unit")?),
                reset_at: parse_dt(row.try_get("reset_at")?),
                is_active: row.try_get::<i64, _>("is_active")? == 1,
                is_current_constraint: row.try_get::<i64, _>("is_current_constraint")? == 1,
                data_source: row.try_get("data_source")?,
            })
        })
        .collect()
}

fn row_to_connection(row: sqlx::sqlite::SqliteRow) -> AppResult<ProviderConnection> {
    let management_key: String = row.try_get("management_key")?;
    let provider_type: String = row.try_get("provider_type")?;
    let provider_type = parse_provider_type(&provider_type);
    let provider_config_hint = provider_config_hint(&provider_type, &management_key);
    Ok(ProviderConnection {
        id: row.try_get("id")?,
        provider_type,
        display_name: row.try_get("display_name")?,
        base_url: row.try_get("base_url")?,
        enabled: row.try_get::<i64, _>("enabled")? == 1,
        status: parse_connection_status(&row.try_get::<String, _>("status")?),
        last_synced_at: parse_dt(row.try_get("last_synced_at")?),
        created_at: parse_dt(row.try_get("created_at")?).unwrap_or_else(Utc::now),
        updated_at: parse_dt(row.try_get("updated_at")?).unwrap_or_else(Utc::now),
        masked_management_key: Some(mask_secret(&management_key)),
        provider_config_hint,
    })
}

fn provider_config_hint(
    provider_type: &crate::quota::ProviderType,
    raw_secret: &str,
) -> Option<crate::quota::ProviderConfigHint> {
    if !matches!(
        provider_type,
        crate::quota::ProviderType::Volcengine | crate::quota::ProviderType::Qianwen
    ) {
        return None;
    }
    let value: serde_json::Value = serde_json::from_str(raw_secret).ok()?;
    Some(crate::quota::ProviderConfigHint {
        region: value
            .get("region")
            .and_then(|value| value.as_str())
            .map(|value| value.to_string()),
        service: value
            .get("service")
            .and_then(|value| value.as_str())
            .map(|value| value.to_string()),
        has_access_key_id: value
            .get("accessKeyId")
            .and_then(|value| value.as_str())
            .map(|value| !value.trim().is_empty())
            .unwrap_or(false),
        has_secret_access_key: value
            .get("secretAccessKey")
            .and_then(|value| value.as_str())
            .map(|value| !value.trim().is_empty())
            .unwrap_or(false),
        channel: value
            .get("channel")
            .and_then(|value| value.as_str())
            .map(|value| value.to_string()),
        sync_agent_plan: value
            .get("syncAgentPlan")
            .and_then(|value| value.as_bool())
            .unwrap_or(true),
        sync_coding_plan: value
            .get("syncCodingPlan")
            .and_then(|value| value.as_bool())
            .unwrap_or(true),
        coding_project_name: value
            .get("codingProjectName")
            .and_then(|value| value.as_str())
            .map(|value| value.to_string()),
        coding_seat_id: value
            .get("codingSeatId")
            .and_then(|value| value.as_str())
            .map(|value| value.to_string()),
        coding_web_base_url: value
            .get("codingWebBaseUrl")
            .and_then(|value| value.as_str())
            .map(|value| value.to_string()),
        has_coding_web_cookie: value
            .get("codingWebCookie")
            .and_then(|value| value.as_str())
            .map(|value| !value.trim().is_empty())
            .unwrap_or(false),
        qianwen_product_code: value
            .get("qianwenProductCode")
            .and_then(|value| value.as_str())
            .map(|value| value.to_string()),
        qianwen_gateway_base_url: value
            .get("qianwenGatewayBaseUrl")
            .and_then(|value| value.as_str())
            .map(|value| value.to_string()),
        has_qianwen_cookie: value
            .get("qianwenCookie")
            .and_then(|value| value.as_str())
            .map(|value| !value.trim().is_empty())
            .unwrap_or(false),
    })
}

fn parse_dt(value: Option<String>) -> Option<DateTime<Utc>> {
    value
        .and_then(|value| DateTime::parse_from_rfc3339(&value).ok())
        .map(|dt| dt.with_timezone(&Utc))
}

fn parse_recent_requests(value: Option<String>) -> Vec<RequestActivity> {
    value
        .and_then(|value| serde_json::from_str(&value).ok())
        .unwrap_or_default()
}
