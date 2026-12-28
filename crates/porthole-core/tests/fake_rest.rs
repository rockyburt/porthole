//! `call_service`, `state` and `states` against a fake HA REST API: the bearer token, 404 for an unknown entity,
//! errors with HA's body.

// The fake's handlers aren't #[test] functions, so clippy.toml's allowance doesn't reach them.
#![allow(clippy::unwrap_used)]

use axum::extract::Path;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use porthole_core::ha::{HaError, http_client, rest};
use serde_json::{Value, json};

fn authorized(headers: &HeaderMap) -> bool {
    headers.get("authorization").and_then(|v| v.to_str().ok()) == Some("Bearer at")
}

async fn state(headers: HeaderMap, Path(id): Path<String>) -> Response {
    if !authorized(&headers) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    match id.as_str() {
        "light.kitchen" => {
            Json(json!({"entity_id": id, "state": "on", "attributes": {"brightness": 180}}))
                .into_response()
        }
        _ => (
            StatusCode::NOT_FOUND,
            Json(json!({"message": "Entity not found."})),
        )
            .into_response(),
    }
}

async fn service(
    headers: HeaderMap,
    Path((domain, name)): Path<(String, String)>,
    Json(data): Json<Value>,
) -> Response {
    if !authorized(&headers) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    if (domain.as_str(), name.as_str()) != ("light", "toggle") {
        return (StatusCode::BAD_REQUEST, "Service not found.").into_response();
    }
    Json(json!([{"entity_id": data["entity_id"], "state": "off"}])).into_response()
}

async fn states(headers: HeaderMap) -> Response {
    if !authorized(&headers) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    Json(json!([
        {"entity_id": "light.kitchen", "state": "on", "attributes": {}},
        {"entity_id": "sun.sun", "state": "below_horizon", "attributes": {}}
    ]))
    .into_response()
}

#[tokio::test]
async fn states_and_services() {
    let app = Router::new()
        .route("/api/states", get(states))
        .route("/api/states/{id}", get(state))
        .route("/api/services/{domain}/{name}", post(service));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let http = http_client().unwrap();

    let st = rest::state(&http, &base, "at", "light.kitchen")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(st["state"], "on");
    assert_eq!(
        rest::state(&http, &base, "at", "light.nowhere")
            .await
            .unwrap(),
        None
    );
    let err = rest::state(&http, &base, "stale", "light.kitchen")
        .await
        .unwrap_err();
    assert!(matches!(err, HaError::Status { status: 401, .. }), "{err}");

    let all = rest::states(&http, &base, "at").await.unwrap();
    assert_eq!(all.len(), 2);
    assert_eq!(all[1]["entity_id"], "sun.sun");
    let err = rest::states(&http, &base, "stale").await.unwrap_err();
    assert!(matches!(err, HaError::Status { status: 401, .. }), "{err}");

    let changed = rest::call_service(
        &http,
        &base,
        "at",
        "light",
        "toggle",
        &json!({"entity_id": "light.kitchen"}),
    )
    .await
    .unwrap();
    assert_eq!(
        changed,
        json!([{"entity_id": "light.kitchen", "state": "off"}])
    );
    let err = rest::call_service(&http, &base, "at", "light", "explode", &json!({}))
        .await
        .unwrap_err();
    assert!(err.to_string().contains("Service not found"), "{err}");
}
