//! HA's REST API, with an access token: calling a service, one state, every state.

use super::{HaError, body_snippet, endpoint};
use serde_json::Value;

/// `POST /api/services/<domain>/<service>` with `data`; HA answers with the states that changed.
pub async fn call_service(
    http: &reqwest::Client,
    base: &str,
    access_token: &str,
    domain: &str,
    service: &str,
    data: &Value,
) -> Result<Value, HaError> {
    let response = http
        .post(endpoint(base, &format!("api/services/{domain}/{service}")))
        .bearer_auth(access_token)
        .json(data)
        .send()
        .await
        .map_err(HaError::Http)?;
    let status = response.status().as_u16();
    if !(200..300).contains(&status) {
        return Err(HaError::Status {
            what: "the service call",
            status,
            body: body_snippet(response).await,
        });
    }
    response.json().await.map_err(|e| HaError::Unexpected {
        what: "the service call",
        detail: e.to_string(),
    })
}

/// `GET /api/states/<entity_id>`; `None` when HA has no such entity.
pub async fn state(
    http: &reqwest::Client,
    base: &str,
    access_token: &str,
    entity_id: &str,
) -> Result<Option<Value>, HaError> {
    let response = http
        .get(endpoint(base, &format!("api/states/{entity_id}")))
        .bearer_auth(access_token)
        .send()
        .await
        .map_err(HaError::Http)?;
    let status = response.status().as_u16();
    if status == 404 {
        return Ok(None);
    }
    if !(200..300).contains(&status) {
        return Err(HaError::Status {
            what: "the state",
            status,
            body: body_snippet(response).await,
        });
    }
    response
        .json()
        .await
        .map(Some)
        .map_err(|e| HaError::Unexpected {
            what: "the state",
            detail: e.to_string(),
        })
}

/// `GET /api/states`: every entity's state, as HA gives them.
pub async fn states(
    http: &reqwest::Client,
    base: &str,
    access_token: &str,
) -> Result<Vec<Value>, HaError> {
    let response = http
        .get(endpoint(base, "api/states"))
        .bearer_auth(access_token)
        .send()
        .await
        .map_err(HaError::Http)?;
    let status = response.status().as_u16();
    if !(200..300).contains(&status) {
        return Err(HaError::Status {
            what: "the states",
            status,
            body: body_snippet(response).await,
        });
    }
    response.json().await.map_err(|e| HaError::Unexpected {
        what: "the states",
        detail: e.to_string(),
    })
}
