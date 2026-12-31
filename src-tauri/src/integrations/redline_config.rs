use crate::{
    error::{AppError, AppResult},
    storage::repository,
};
use serde::{Deserialize, Serialize};
use sqlx::SqlitePool;

const SETTINGS_KEY: &str = "integration.redline";

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", default)]
pub struct RedlineSettings {
    pub enabled: bool,
    pub port: u16,
    pub selected_account_ids: Vec<String>,
}
impl Default for RedlineSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            port: 6736,
            selected_account_ids: Vec::new(),
        }
    }
}
pub fn normalize(settings: &RedlineSettings) -> AppResult<RedlineSettings> {
    if settings.port == 0 {
        return Err(AppError::Message("Redline 端口必须大于 0".into()));
    }
    let mut ids = settings.selected_account_ids.clone();
    ids.sort();
    ids.dedup();
    Ok(RedlineSettings {
        enabled: settings.enabled,
        port: settings.port,
        selected_account_ids: ids,
    })
}
pub async fn load(pool: &SqlitePool) -> AppResult<RedlineSettings> {
    let settings = repository::get_setting(pool, SETTINGS_KEY)
        .await?
        .and_then(|raw| serde_json::from_str(&raw).ok())
        .unwrap_or_default();
    normalize(&settings)
}
pub async fn save(pool: &SqlitePool, settings: &RedlineSettings) -> AppResult<RedlineSettings> {
    let settings = normalize(settings)?;
    let raw = serde_json::to_string(&settings).map_err(|e| AppError::Message(e.to_string()))?;
    repository::set_setting(pool, SETTINGS_KEY, &raw).await?;
    Ok(settings)
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn normalize_ids() {
        let s = normalize(&RedlineSettings {
            enabled: true,
            port: 6736,
            selected_account_ids: vec!["b".into(), "a".into(), "a".into()],
        })
        .unwrap();
        assert_eq!(s.selected_account_ids, vec!["a", "b"]);
    }
}
