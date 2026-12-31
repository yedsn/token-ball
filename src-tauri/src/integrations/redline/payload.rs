use crate::{
    quota::{
        AccountStatus, ConnectionStatus, DisplaySettings, ProviderType, QuotaAccount, QuotaWindow,
    },
    storage::repository,
};
use chrono::{DateTime, Duration, Utc};
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use sqlx::SqlitePool;
use std::collections::HashMap;

pub fn card_id(account_id: &str) -> String {
    format!(
        "codex@{}",
        hex::encode(Sha256::digest(account_id.as_bytes()))[..8].to_string()
    )
}
fn period(w: &QuotaWindow) -> Option<(&'static str, i64)> {
    if !w.is_active || w.data_source != "chatgpt.wham_usage" {
        return None;
    }
    match (w.name.as_str(), w.period_seconds) {
        ("5h", Some(18000)) => Some(("session", 18000)),
        ("7d", Some(604800)) => Some(("weekly", 604800)),
        _ => None,
    }
}
fn used(w: &QuotaWindow) -> Option<f64> {
    let v = w.used.or_else(|| w.remaining_percent.map(|x| 100.0 - x))?;
    (v.is_finite() && (0.0..=100.0).contains(&v)).then_some(v)
}
fn make_card(
    account: &QuotaAccount,
    conn: &crate::quota::ProviderConnection,
    collected_at: Option<DateTime<Utc>>,
    now: DateTime<Utc>,
    max_age: i64,
) -> (String, Value, Vec<String>) {
    let id = card_id(&account.id);
    let mut resources = Map::new();
    let mut errors = Vec::new();
    let mut seen = HashMap::new();
    let mut reset_elapsed = false;
    for w in &account.windows {
        let Some((key, secs)) = period(w) else {
            continue;
        };
        if seen.insert(key, ()).is_some() {
            resources.remove(key);
            errors.push(format!("{key} 主额度重复"));
            continue;
        };
        let Some(reset) = w.reset_at else {
            errors.push(format!("缺少 {key} 重置时间"));
            continue;
        };
        let Some(u) = used(w) else {
            errors.push(format!("{key} 用量无效"));
            continue;
        };
        reset_elapsed |= reset <= now;
        resources.insert(key.to_string(),json!({"kind":"quota","unit":"percent","used":u,"limit":100.0,"remaining":100.0-u,"resetsAt":reset.to_rfc3339(),"windowSeconds":secs}));
    }
    if !resources.contains_key("session") {
        errors.push("缺少 5 小时主额度".into());
    }
    if !resources.contains_key("weekly") {
        errors.push("缺少周主额度".into());
    }
    if collected_at.is_none() {
        errors.push("缺少采集时间".into());
    }
    let stale = conn.status != ConnectionStatus::Healthy
        || matches!(
            account.status,
            AccountStatus::Disabled
                | AccountStatus::AuthExpired
                | AccountStatus::Offline
                | AccountStatus::Error
                | AccountStatus::Unknown
        )
        || collected_at.is_none_or(|time| {
            time > now + Duration::seconds(300)
                || now.signed_duration_since(time).num_seconds() >= max_age
        })
        || reset_elapsed;
    let normalized_plan = account.plan_name.trim().to_ascii_lowercase();
    let plan = match normalized_plan.as_str() {
        "free" | "plus" | "pro" | "team" | "business" | "enterprise" | "edu" => {
            normalized_plan.as_str()
        }
        _ => "",
    };
    (
        id,
        json!({"plan":plan,"fetchedAt":collected_at.map(|time| time.to_rfc3339()),"stale":stale || !errors.is_empty(),"resources":resources}),
        errors,
    )
}

fn snapshot_max_age(settings: &DisplaySettings) -> i64 {
    let jitter = if settings.random_sync_delay_enabled {
        settings.random_sync_delay_max_seconds
    } else {
        0
    };
    settings
        .sync_interval_seconds
        .saturating_add(jitter)
        .saturating_add(300)
        .min(i64::MAX as u64) as i64
}

pub async fn build(
    pool: &SqlitePool,
    selected: &[String],
    now: DateTime<Utc>,
) -> Result<Value, String> {
    let connections = repository::list_connections(pool)
        .await
        .map_err(|e| e.to_string())?;
    let (accounts, collection_times) = repository::load_accounts_with_collection_times(pool)
        .await
        .map_err(|e| e.to_string())?;
    let by: HashMap<_, _> = connections.into_iter().map(|c| (c.id.clone(), c)).collect();
    let settings = repository::load_display_settings(pool)
        .await
        .map_err(|e| e.to_string())?;
    let max_age = snapshot_max_age(&settings);
    let mut providers = Map::new();
    let mut errors = Vec::new();
    for a in accounts {
        if !selected.iter().any(|id| id == &a.id) {
            continue;
        }
        let Some(c) = by.get(&a.connection_id) else {
            continue;
        };
        if !c.enabled || c.provider_type != ProviderType::CliProxyApi {
            continue;
        };
        let collected_at = collection_times.get(&a.id).copied().flatten();
        let (id, v, es) = make_card(&a, c, collected_at, now, max_age);
        providers.insert(id.clone(), v);
        for e in es {
            errors.push(json!({"providerId":id,"message":e}));
        }
    }
    Ok(
        json!({"schema":"openusage.limits.v1","generatedAt":now.to_rfc3339(),"providers":providers,"errors":errors}),
    )
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn stable_card_id() {
        assert_eq!(card_id("account-a").len(), 14);
        assert!(card_id("account-a").starts_with("codex@"));
    }

    #[test]
    fn snapshot_age_includes_only_enabled_random_delay() {
        let mut settings = DisplaySettings {
            sync_interval_seconds: 600,
            random_sync_delay_enabled: true,
            random_sync_delay_max_seconds: 600,
            ..DisplaySettings::default()
        };
        assert_eq!(snapshot_max_age(&settings), 1500);
        settings.random_sync_delay_enabled = false;
        assert_eq!(snapshot_max_age(&settings), 900);
    }
}
