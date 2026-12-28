//! The quick panel's and the tray's side of the agent: favourites with their states, pressing one, and
//! saving the list. Everything goes through the agent's connection (its address and access tokens), so the
//! window never talks to HA itself.

use crate::service::State;
use porthole_core::config;
use porthole_core::ha::rest;
use porthole_core::quick::{self, Item};
use serde_json::json;
use std::time::Duration;

/// How long a quick call may take: a menu or a panel is waiting on it.
const TIMEOUT: Duration = Duration::from_secs(5);

/// HA's address and an access token, while connected.
pub async fn session(http: &reqwest::Client, state: &State) -> Result<(String, String), String> {
    let mut s = state.lock().await;
    let base = s
        .connected
        .as_ref()
        .map(|(b, _)| b.clone())
        .ok_or("not connected to Home Assistant")?;
    let tokens = s.tokens.as_mut().ok_or("not signed in")?;
    let token = tokens
        .access(http, &base)
        .await
        .map_err(|e| e.to_string())?;
    Ok((base, token))
}

async fn states(http: &reqwest::Client, state: &State) -> Result<Vec<serde_json::Value>, String> {
    let (base, token) = session(http, state).await?;
    tokio::time::timeout(TIMEOUT, rest::states(http, &base, &token))
        .await
        .map_err(|_| "Home Assistant didn't answer in time".to_owned())?
        .map_err(|e| e.to_string())
}

/// The favourites, in their order, with their states now.
pub async fn favourites(http: &reqwest::Client, state: &State) -> Result<Vec<Item>, String> {
    let ids = state.lock().await.favourites.clone();
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    Ok(quick::favourites(&states(http, state).await?, &ids))
}

/// Everything in HA that could be a favourite.
pub async fn choices(http: &reqwest::Client, state: &State) -> Result<Vec<Item>, String> {
    Ok(quick::choices(&states(http, state).await?))
}

/// Toggles, runs or presses `entity_id`.
pub async fn activate(
    http: &reqwest::Client,
    state: &State,
    entity_id: &str,
) -> Result<(), String> {
    let (domain, service) =
        quick::service(entity_id).ok_or_else(|| format!("{entity_id} can't be a favourite"))?;
    let (base, token) = session(http, state).await?;
    let data = json!({"entity_id": entity_id});
    let call = rest::call_service(http, &base, &token, domain, service, &data);
    tokio::time::timeout(TIMEOUT, call)
        .await
        .map_err(|_| "Home Assistant didn't answer in time".to_owned())?
        .map_err(|e| e.to_string())?;
    tracing::info!(entity = entity_id, service, "quick: pressed");
    Ok(())
}

/// Saves `entities` as `[quick] entities` in config.toml (written beside and renamed over, so a crash
/// can't leave half a file), then tells the tray.
pub async fn set_favourites(state: &State, entities: Vec<String>) -> Result<(), String> {
    if let Some(bad) = entities.iter().find(|e| quick::kind(e).is_none()) {
        return Err(format!("{bad} can't be a favourite"));
    }
    let mut unique = Vec::with_capacity(entities.len());
    for e in entities {
        if !unique.contains(&e) {
            unique.push(e);
        }
    }
    let mut s = state.lock().await;
    let path = s.config_file.clone().ok_or("no config file")?;
    let text =
        config::read_text(&path).map_err(|e| format!("can't read {}: {e}", path.display()))?;
    let out = config::set_quick_entities(&text, &unique)
        .map_err(|e| format!("{}: {e}", path.display()))?;
    config::write_text(&path, &out).map_err(|e| format!("can't write {}: {e}", path.display()))?;
    s.favourites = unique;
    s.changed.notify_one();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::service::Shared;
    use std::sync::Arc;

    #[tokio::test]
    async fn saves_favourites() {
        let dir = std::env::temp_dir().join(format!("porthole-quick-{}", std::process::id()));
        let file = dir.join("config.toml");
        let _ = std::fs::remove_dir_all(&dir);
        let state: State = Arc::new(tokio::sync::Mutex::new(Shared {
            config_file: Some(file.clone()),
            ..Default::default()
        }));
        set_favourites(
            &state,
            vec![
                "light.office".into(),
                "scene.movie".into(),
                "light.office".into(),
            ],
        )
        .await
        .unwrap();
        assert_eq!(
            state.lock().await.favourites,
            vec!["light.office", "scene.movie"]
        );
        let saved = porthole_core::config::Config::load(&file).unwrap();
        assert_eq!(saved.quick.entities, vec!["light.office", "scene.movie"]);
        // The tray was told.
        tokio::time::timeout(
            Duration::from_secs(1),
            state.lock().await.changed.notified(),
        )
        .await
        .unwrap();

        let err = set_favourites(&state, vec!["lock.front_door".into()])
            .await
            .unwrap_err();
        assert!(err.contains("lock.front_door"), "{err}");
        assert_eq!(state.lock().await.favourites.len(), 2);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn needs_the_connection() {
        let state: State = Default::default();
        let http = reqwest::Client::new();
        assert_eq!(
            activate(&http, &state, "light.office").await.unwrap_err(),
            "not connected to Home Assistant"
        );
        assert!(
            activate(&http, &state, "lock.front_door")
                .await
                .unwrap_err()
                .contains("can't be a favourite")
        );
        // No favourites needs no connection.
        assert!(favourites(&http, &state).await.unwrap().is_empty());
    }
}
