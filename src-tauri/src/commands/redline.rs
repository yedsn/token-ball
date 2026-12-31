use crate::{
    app_state::AppState,
    integrations::redline::{config, RedlineSettings},
    quota::QuotaAccount,
    storage::repository,
};
use std::sync::Arc;
use tauri::State;

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RedlineCandidate {
    pub id: String,
    pub display_name: String,
    pub connection_id: String,
    pub plan_name: String,
    pub card_id: String,
}

#[tauri::command]
pub async fn redline_get_settings(
    state: State<'_, Arc<AppState>>,
) -> Result<RedlineSettings, String> {
    config::load(&state.db).await.map_err(Into::into)
}

#[tauri::command]
pub async fn redline_list_candidates(
    state: State<'_, Arc<AppState>>,
) -> Result<Vec<RedlineCandidate>, String> {
    let connections = repository::list_connections(&state.db)
        .await
        .map_err(String::from)?;
    let cliproxy_ids: std::collections::HashSet<String> = connections
        .into_iter()
        .filter(|connection| connection.provider_type == crate::quota::ProviderType::CliProxyApi)
        .map(|connection| connection.id)
        .collect();
    let accounts = repository::load_accounts(&state.db)
        .await
        .map_err(String::from)?;
    Ok(accounts
        .into_iter()
        .filter(|a| cliproxy_ids.contains(&a.connection_id))
        .map(|a: QuotaAccount| RedlineCandidate {
            card_id: crate::integrations::redline::payload::card_id(&a.id),
            id: a.id,
            display_name: a.display_name,
            connection_id: a.connection_id,
            plan_name: a.plan_name,
        })
        .collect())
}

#[tauri::command]
pub async fn redline_save_settings(
    state: State<'_, Arc<AppState>>,
    settings: RedlineSettings,
) -> Result<RedlineSettings, String> {
    state.redline.save(state.db.clone(), settings).await
}

#[tauri::command]
pub async fn redline_test(state: State<'_, Arc<AppState>>) -> Result<serde_json::Value, String> {
    let settings = config::load(&state.db).await.map_err(String::from)?;
    if !settings.enabled {
        return Err("请先启用并保存 Redline 服务".into());
    }
    let client = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(std::time::Duration::from_secs(5))
        .build()
        .map_err(|_| "无法初始化本机测试客户端")?;
    let response = client
        .get(format!(
            "http://127.0.0.1:{}/v1/limits/codex",
            settings.port
        ))
        .send()
        .await
        .map_err(|_| "无法访问 TokenBall 的本机额度接口")?
        .error_for_status()
        .map_err(|_| "本机额度接口返回错误")?;
    let body: serde_json::Value = response
        .json()
        .await
        .map_err(|_| "本机额度接口响应格式无效")?;
    if body["schema"] != "openusage.limits.v1" || !body["providers"].is_object() {
        return Err("本机额度接口响应格式无效".into());
    }
    Ok(body)
}
