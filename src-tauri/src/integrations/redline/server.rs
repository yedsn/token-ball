use super::{config::RedlineSettings, payload};
use chrono::Utc;
use sqlx::SqlitePool;
use std::{
    sync::{Arc, RwLock},
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
    sync::{watch, Mutex},
};

#[derive(Default)]
pub struct RedlineRuntime {
    settings: RwLock<RedlineSettings>,
    stop: RwLock<Option<watch::Sender<bool>>>,
    settings_lock: Mutex<()>,
}
impl RedlineRuntime {
    pub async fn restore(self: &Arc<Self>, pool: SqlitePool) -> Result<(), String> {
        let _guard = self.settings_lock.lock().await;
        let settings = super::config::load(&pool).await.map_err(String::from)?;
        self.configure(pool, settings, false).await
    }

    pub async fn save(
        self: &Arc<Self>,
        pool: SqlitePool,
        settings: RedlineSettings,
    ) -> Result<RedlineSettings, String> {
        let _guard = self.settings_lock.lock().await;
        let settings = super::config::normalize(&settings).map_err(String::from)?;
        self.configure(pool, settings.clone(), true).await?;
        Ok(settings)
    }

    async fn configure(
        self: &Arc<Self>,
        pool: SqlitePool,
        settings: RedlineSettings,
        persist: bool,
    ) -> Result<(), String> {
        let same_listener = self.settings.read().unwrap().port == settings.port
            && self.stop.read().unwrap().is_some();
        let listener = if settings.enabled && !same_listener {
            Some(
                TcpListener::bind(("127.0.0.1", settings.port))
                    .await
                    .map_err(|e| format!("Redline 端口 {} 无法监听：{}", settings.port, e))?,
            )
        } else {
            None
        };
        if persist {
            super::config::save(&pool, &settings)
                .await
                .map_err(String::from)?;
        }
        *self.settings.write().unwrap() = settings.clone();
        if settings.enabled && same_listener {
            return Ok(());
        }
        if let Some(tx) = self.stop.write().unwrap().take() {
            let _ = tx.send(true);
        }
        let Some(listener) = listener else {
            return Ok(());
        };
        let (stop_tx, mut stop_rx) = watch::channel(false);
        *self.stop.write().unwrap() = Some(stop_tx);
        let runtime = Arc::downgrade(self);
        tokio::spawn(async move {
            loop {
                tokio::select! {
                    _ = stop_rx.changed() => break,
                    accepted = listener.accept() => {
                        let Ok((stream, _)) = accepted else { continue };
                        let Some(runtime) = runtime.upgrade() else { break };
                        let pool = pool.clone();
                        tokio::spawn(async move {
                            let _ = tokio::time::timeout(Duration::from_secs(5), handle_connection(stream, pool, runtime)).await;
                        });
                    }
                }
            }
        });
        Ok(())
    }
}
async fn handle_connection(
    mut stream: tokio::net::TcpStream,
    pool: SqlitePool,
    runtime: Arc<RedlineRuntime>,
) {
    let mut buffer = [0u8; 8192];
    let Ok(address) = stream.local_addr() else {
        return;
    };
    let host = address.to_string();
    let local_origin = format!("http://{host}");
    let mut size = 0;
    while !buffer[..size].windows(4).any(|bytes| bytes == b"\r\n\r\n") {
        let Ok(read) = stream.read(&mut buffer[size..]).await else {
            return;
        };
        if read == 0 {
            return;
        }
        size += read;
    }
    let Ok(request) = std::str::from_utf8(&buffer[..size]) else {
        return;
    };
    let Some((request, _)) = request.split_once("\r\n\r\n") else {
        return;
    };
    let mut parts = request.lines().next().unwrap_or("").split_whitespace();
    let method = parts.next().unwrap_or("");
    let path = parts.next().unwrap_or("");
    let mut hosts = request.lines().skip(1).filter_map(|line| {
        let (key, value) = line.split_once(':')?;
        key.eq_ignore_ascii_case("host").then_some(value.trim())
    });
    let host_ok = hosts.next() == Some(host.as_str()) && hosts.next().is_none();
    let origin_ok = !request.lines().skip(1).any(|line| {
        line.split_once(':').is_some_and(|(key, value)| {
            key.eq_ignore_ascii_case("origin") && value.trim() != local_origin
                || key.eq_ignore_ascii_case("sec-fetch-site")
                    && value.trim() != "same-origin"
                    && value.trim() != "none"
        })
    });
    let settings = runtime.settings.read().unwrap().clone();
    let (status, body) = if !host_ok || !origin_ok {
        (
            "403 Forbidden",
            serde_json::json!({"error":"local requests only"}),
        )
    } else if method != "GET" {
        (
            "405 Method Not Allowed",
            serde_json::json!({"error":"method not allowed"}),
        )
    } else if let Some(card) = path
        .strip_prefix("/v1/limits/")
        .filter(|_| settings.enabled && settings.port == address.port())
    {
        limits_response(&pool, &settings.selected_account_ids, card).await
    } else {
        ("404 Not Found", serde_json::json!({"error":"not found"}))
    };
    let bytes = serde_json::to_vec(&body).unwrap_or_default();
    let headers = format!("HTTP/1.1 {status}\r\nContent-Type: application/json\r\nCache-Control: no-store\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", bytes.len());
    let _ = stream.write_all(headers.as_bytes()).await;
    let _ = stream.write_all(&bytes).await;
}

async fn limits_response(
    pool: &SqlitePool,
    selected: &[String],
    card: &str,
) -> (&'static str, serde_json::Value) {
    use serde_json::json;

    let normalized;
    let card = if let Some(suffix) = card.strip_prefix("codex%40") {
        normalized = format!("codex@{suffix}");
        normalized.as_str()
    } else {
        card
    };
    if card != "codex" && !card.starts_with("codex@") {
        return ("404 Not Found", json!({"error":"not found"}));
    }
    let Ok(mut body) = payload::build(pool, selected, Utc::now()).await else {
        return (
            "500 Internal Server Error",
            json!({"error":"quota data unavailable"}),
        );
    };
    if card != "codex" && !retain_card(&mut body, card) {
        return ("404 Not Found", json!({"error":"card not found"}));
    }
    ("200 OK", body)
}

fn retain_card(body: &mut serde_json::Value, card: &str) -> bool {
    let Some(providers) = body["providers"].as_object_mut() else {
        return false;
    };
    providers.retain(|id, _| id == card);
    let found = !providers.is_empty();
    if let Some(errors) = body["errors"].as_array_mut() {
        errors.retain(|error| error["providerId"].as_str() == Some(card));
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn exact_card_query_keeps_only_matching_card_and_errors() {
        let pool = SqlitePool::connect("sqlite::memory:").await.unwrap();
        crate::storage::database::run_migrations_for_test(&pool)
            .await
            .unwrap();
        sqlx::query("INSERT INTO provider_connections (id, provider_type, display_name, base_url, management_key, status, created_at, updated_at) VALUES ('c', 'cliproxy_api', 'test', '', '', 'Healthy', '', '')")
            .execute(&pool).await.unwrap();
        for id in ["account-a", "account-b"] {
            sqlx::query("INSERT INTO provider_accounts (id, connection_id, external_id, display_name, plan_name, status) VALUES (?1, 'c', ?1, 'test', 'plus', 'Available')")
                .bind(id).execute(&pool).await.unwrap();
        }
        let selected = ["account-a".into(), "account-b".into()];
        let first = payload::card_id("account-a");
        let second = payload::card_id("account-b");
        let (status, listing) = limits_response(&pool, &selected, "codex").await;
        assert_eq!(status, "200 OK");
        assert_eq!(listing["providers"].as_object().unwrap().len(), 2);
        for path in [first.clone(), first.replace('@', "%40")] {
            let (status, exact) = limits_response(&pool, &selected, &path).await;
            assert_eq!(status, "200 OK");
            assert_eq!(exact["providers"].as_object().unwrap().len(), 1);
            assert_eq!(exact["providers"][&first], listing["providers"][&first]);
            let errors = exact["errors"].as_array().unwrap();
            assert!(!errors.is_empty());
            assert!(errors.iter().all(|error| error["providerId"] == first));
        }
        assert_eq!(
            limits_response(&pool, &selected[..1], &second).await.0,
            "404 Not Found"
        );
    }
}
