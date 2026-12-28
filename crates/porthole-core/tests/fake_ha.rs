//! Sign-in, registration and the webhook against a fake Home Assistant that holds Porthole to HA's rules, as
//! read from HA's `auth` and `mobile_app` source: form-encoded token requests with PKCE S256, a 201 with the
//! secret for an encrypted registration, encrypted webhook payloads with the `type` outside, "encryption
//! required" for a plain one, encrypted answers, 410 for a deleted registration.

// The fake's handlers aren't #[test] functions, so clippy.toml's allowance doesn't reach them.
#![allow(clippy::unwrap_used)]

use axum::extract::{Form, Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use base64::Engine as _;
use porthole_core::device::Device;
use porthole_core::ha::auth::{self, Callback, Client, Pkce};
use porthole_core::ha::mobile_app::{self, Registration, Webhook};
use porthole_core::ha::{HaError, crypto, http_client};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

const SECRET: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
const CODE: &str = "the-code";

#[derive(Default)]
struct Ha {
    /// The challenge the authorize step was given.
    challenge: Option<String>,
    refresh_tokens: Vec<String>,
    registrations: HashMap<String, Value>,
    deleted: Vec<String>,
    revoked: Vec<String>,
    /// Requests HA would count as failed logins (no token on `/api/`).
    failed_logins: usize,
    /// Reachability probes seen on `/manifest.json`.
    probes: usize,
    /// Still starting: `mobile_app` hasn't loaded, so HA answers any webhook 200 with an empty body.
    starting: bool,
}

type Shared = Arc<Mutex<Ha>>;

fn oauth_error(error: &str) -> Response {
    (
        StatusCode::BAD_REQUEST,
        Json(json!({"error": error, "error_description": "nope"})),
    )
        .into_response()
}

async fn token(State(ha): State<Shared>, Form(form): Form<HashMap<String, String>>) -> Response {
    let mut ha = ha.lock().unwrap();
    match form.get("grant_type").map(String::as_str) {
        Some("authorization_code") => {
            if form.get("code").map(String::as_str) != Some(CODE)
                || form.get("client_id").map(String::as_str) != Some("http://127.0.0.1:8768/")
            {
                return oauth_error("invalid_request");
            }
            let verifier = form.get("code_verifier").cloned().unwrap_or_default();
            let computed = base64::engine::general_purpose::URL_SAFE_NO_PAD
                .encode(Sha256::digest(verifier.as_bytes()));
            if ha.challenge.as_deref() != Some(computed.as_str()) {
                return oauth_error("invalid_grant");
            }
            ha.refresh_tokens.push("refresh-1".into());
            Json(json!({"access_token": "access-1", "token_type": "Bearer", "refresh_token": "refresh-1",
                        "expires_in": 1800, "ha_auth_provider": "homeassistant"}))
            .into_response()
        }
        Some("refresh_token") => {
            let token = form.get("refresh_token").cloned().unwrap_or_default();
            if !ha.refresh_tokens.contains(&token) {
                return oauth_error("invalid_grant");
            }
            Json(json!({"access_token": "access-2", "token_type": "Bearer", "expires_in": 1800}))
                .into_response()
        }
        _ => oauth_error("unsupported_grant_type"),
    }
}

async fn revoke(State(ha): State<Shared>, Form(form): Form<HashMap<String, String>>) -> StatusCode {
    let mut ha = ha.lock().unwrap();
    let token = form.get("token").cloned().unwrap_or_default();
    ha.refresh_tokens.retain(|t| *t != token);
    ha.revoked.push(token);
    StatusCode::OK
}

async fn register(
    State(ha): State<Shared>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    let authorized =
        headers.get("authorization").and_then(|v| v.to_str().ok()) == Some("Bearer access-1");
    if !authorized {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    for key in [
        "app_id",
        "app_name",
        "app_version",
        "device_name",
        "manufacturer",
        "model",
        "os_name",
    ] {
        if !body[key].is_string() {
            return (StatusCode::BAD_REQUEST, format!("missing {key}")).into_response();
        }
    }
    let encrypted = body["supports_encryption"] == true;
    let mut ha = ha.lock().unwrap();
    let id = format!("hook-{}", ha.registrations.len() + 1);
    ha.registrations.insert(id.clone(), body);
    let secret = if encrypted {
        json!(SECRET)
    } else {
        Value::Null
    };
    (
        StatusCode::CREATED,
        Json(json!({"webhook_id": id, "secret": secret, "cloudhook_url": null, "remote_ui_url": null})),
    )
        .into_response()
}

fn encrypted_answer(value: Value) -> Response {
    let sealed = crypto::encrypt(SECRET, &serde_json::to_vec(&value).unwrap()).unwrap();
    Json(json!({"encrypted": true, "encrypted_data": sealed})).into_response()
}

async fn webhook(
    State(ha): State<Shared>,
    Path(id): Path<String>,
    Json(body): Json<Value>,
) -> Response {
    let mut ha = ha.lock().unwrap();
    if ha.starting {
        return StatusCode::OK.into_response();
    }
    if ha.deleted.contains(&id) {
        return StatusCode::GONE.into_response();
    }
    let Some(registration) = ha.registrations.get_mut(&id) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    if body.get("encrypted").is_none() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({"success": false, "error": {"code": "encryption_required", "message": "Encryption required"}})),
        )
            .into_response();
    }
    let Ok(plain) = crypto::decrypt(SECRET, body["encrypted_data"].as_str().unwrap_or_default())
    else {
        return Json(json!({})).into_response();
    };
    let data: Value = serde_json::from_slice(&plain).unwrap();
    match body["type"].as_str() {
        Some("get_config") => {
            let entities: serde_json::Map<String, Value> = registration
                .get("sensors")
                .and_then(Value::as_object)
                .map(|m| {
                    m.keys()
                        .map(|k| (k.clone(), json!({"disabled": k == "kernel"})))
                        .collect()
                })
                .unwrap_or_default();
            encrypted_answer(
                json!({"version": "2026.11.0", "location_name": "Home", "entities": entities}),
            )
        }
        Some("register_sensor") => {
            for key in ["type", "unique_id", "name"] {
                if !data[key].is_string() {
                    return Json(json!({})).into_response();
                }
            }
            let id = data["unique_id"].as_str().unwrap().to_owned();
            if registration.get("sensors").is_none() {
                registration["sensors"] = json!({});
            }
            registration["sensors"][id] = data.clone();
            (
                StatusCode::CREATED,
                encrypted_answer(json!({"success": true})),
            )
                .into_response()
        }
        Some("update_sensor_states") => {
            let mut out = serde_json::Map::new();
            for item in data.as_array().cloned().unwrap_or_default() {
                let id = item["unique_id"].as_str().unwrap_or_default().to_owned();
                let known = registration.pointer(&format!("/sensors/{id}")).is_some();
                let verdict = if !known {
                    json!({"success": false, "error": {"code": "not_registered", "message": "Entity is not registered"}})
                } else if id == "kernel" {
                    json!({"success": true, "is_disabled": true})
                } else {
                    registration["sensors"][&id]["state"] = item["state"].clone();
                    json!({"success": true})
                };
                out.insert(id, verdict);
            }
            encrypted_answer(Value::Object(out))
        }
        Some("update_registration") => {
            for key in ["app_version", "device_name", "manufacturer", "model"] {
                registration[key] = data[key].clone();
            }
            encrypted_answer(registration.clone())
        }
        _ => Json(json!({})).into_response(),
    }
}

// HA counts a 401 here as a failed login, towards `ip_ban_enabled`'s threshold.
async fn api_root(State(ha): State<Shared>) -> StatusCode {
    ha.lock().unwrap().failed_logins += 1;
    StatusCode::UNAUTHORIZED
}

// The frontend's manifest: served without a login.
async fn manifest(State(ha): State<Shared>) -> Json<Value> {
    ha.lock().unwrap().probes += 1;
    Json(json!({"name": "Home Assistant"}))
}

async fn start() -> (String, Shared) {
    let ha: Shared = Arc::default();
    let app = Router::new()
        .route("/api/", get(api_root))
        .route("/manifest.json", get(manifest))
        .route("/auth/token", post(token))
        .route("/auth/revoke", post(revoke))
        .route("/api/mobile_app/registrations", post(register))
        .route("/api/webhook/{id}", post(webhook))
        .with_state(ha.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (base, ha)
}

fn device() -> Device {
    Device {
        device_id: Some("cd".repeat(16)),
        name: "work-laptop".into(),
        hostname: "work-laptop".into(),
        manufacturer: Some("Lenovo".into()),
        model: Some("ThinkPad P1 Gen 7".into()),
        os_name: "Linux".into(),
        os_version: Some("Ubuntu 26.04 LTS".into()),
        kernel: Some("6.17.0".into()),
    }
}

#[tokio::test]
async fn sign_in_register_and_use_the_webhook() {
    let (base, ha) = start().await;
    let http = http_client().unwrap();
    let client = Client::loopback(8768);
    let pkce = Pkce::new().unwrap();

    // The person signs in in a browser; HA remembers the challenge and redirects with the code and state.
    let url = auth::authorize_url(&base, &client, "st", &pkce).unwrap();
    let challenge = url
        .query_pairs()
        .find(|(k, _)| k == "code_challenge")
        .unwrap()
        .1
        .into_owned();
    ha.lock().unwrap().challenge = Some(challenge);
    let code = match auth::parse_callback(&format!("/callback?code={CODE}&state=st"), "st").unwrap()
    {
        Callback::Code(code) => code,
        Callback::Denied(e) => panic!("{e}"),
    };

    // A wrong verifier is refused, as HA does.
    let wrong = Pkce::new().unwrap();
    let err = auth::exchange_code(&http, &base, &client, &code, &wrong)
        .await
        .unwrap_err();
    assert!(
        matches!(&err, HaError::Auth { error, .. } if error == "invalid_grant"),
        "{err}"
    );

    let tokens = auth::exchange_code(&http, &base, &client, &code, &pkce)
        .await
        .unwrap();
    assert_eq!(tokens.access_token, "access-1");
    assert_eq!(tokens.expires_in, 1800);
    let refresh = tokens.refresh_token.unwrap();

    let registration = Registration::for_device(&device());
    let registered = mobile_app::register(&http, &base, &tokens.access_token, &registration)
        .await
        .unwrap();
    assert_eq!(registered.webhook_id, "hook-1");
    assert_eq!(registered.secret.as_deref(), Some(SECRET));
    {
        let ha = ha.lock().unwrap();
        let stored = &ha.registrations["hook-1"];
        assert_eq!(stored["model"], "ThinkPad P1 Gen 7");
        assert_eq!(stored["device_id"], "cd".repeat(16));
        assert_eq!(stored["app_data"]["push_websocket_channel"], true);
    }

    let hook = Webhook {
        webhook_id: registered.webhook_id.clone(),
        secret: registered.secret.clone(),
    };
    let config = hook.get_config(&http, &base).await.unwrap();
    assert_eq!(config.version, "2026.11.0");
    assert_eq!(config.location_name.as_deref(), Some("Home"));

    let mut renamed = registration.clone();
    renamed.device_name = "p1".into();
    hook.update_registration(&http, &base, &renamed)
        .await
        .unwrap();
    assert_eq!(
        ha.lock().unwrap().registrations["hook-1"]["device_name"],
        "p1"
    );

    // Sensors: register, update, and HA's verdicts.
    let cpu = json!({"type": "sensor", "unique_id": "cpu_usage", "name": "CPU usage", "state": 3.5, "icon": "mdi:cpu-64-bit"});
    let kernel = json!({"type": "sensor", "unique_id": "kernel", "name": "Kernel", "state": "6.17", "icon": "mdi:linux"});
    hook.register_sensor(&http, &base, &cpu).await.unwrap();
    hook.register_sensor(&http, &base, &kernel).await.unwrap();
    let answers = hook
        .update_sensor_states(
            &http,
            &base,
            &[
                json!({"type": "sensor", "unique_id": "cpu_usage", "state": 12.0, "icon": "mdi:cpu-64-bit"}),
                json!({"type": "sensor", "unique_id": "kernel", "state": "6.18", "icon": "mdi:linux"}),
                json!({"type": "sensor", "unique_id": "never", "state": 1, "icon": "mdi:help"}),
            ],
        )
        .await
        .unwrap();
    use porthole_core::ha::mobile_app::SensorAnswer;
    assert_eq!(answers["cpu_usage"], SensorAnswer::Updated);
    assert_eq!(answers["kernel"], SensorAnswer::Disabled);
    assert_eq!(answers["never"], SensorAnswer::NotRegistered);
    assert_eq!(
        ha.lock().unwrap().registrations["hook-1"]["sensors"]["cpu_usage"]["state"],
        12.0
    );
    let config = hook.get_config(&http, &base).await.unwrap();
    assert!(config.entities["kernel"].disabled && !config.entities["cpu_usage"].disabled);
    let bad = hook
        .register_sensor(&http, &base, &json!({"type": "sensor"}))
        .await
        .unwrap_err();
    assert!(bad.to_string().contains("wasn't registered"), "{bad}");

    // Unencrypted, HA refuses; with the wrong secret it answers {} and get_config says so.
    let plain = Webhook {
        webhook_id: "hook-1".into(),
        secret: None,
    };
    let err = plain.get_config(&http, &base).await.unwrap_err();
    assert!(matches!(err, HaError::Status { status: 400, .. }), "{err}");
    let wrong = Webhook {
        webhook_id: "hook-1".into(),
        secret: Some("ff".repeat(32)),
    };
    let err = wrong.get_config(&http, &base).await.unwrap_err();
    assert!(err.to_string().contains("wrong secret"), "{err}");

    // Refresh, revoke, and a refresh after revoking fails.
    let fresh = auth::refresh(&http, &base, &client.client_id, &refresh)
        .await
        .unwrap();
    assert_eq!(fresh.access_token, "access-2");
    assert_eq!(fresh.refresh_token, None);
    auth::revoke(&http, &base, &refresh).await.unwrap();
    assert!(
        auth::refresh(&http, &base, &client.client_id, &refresh)
            .await
            .is_err()
    );

    // Deleted in HA: 410.
    ha.lock().unwrap().deleted.push("hook-1".into());
    let err = hook.get_config(&http, &base).await.unwrap_err();
    assert!(matches!(err, HaError::Gone), "{err}");
}

#[tokio::test]
async fn registration_needs_the_token() {
    let (base, _ha) = start().await;
    let http = http_client().unwrap();
    let err = mobile_app::register(&http, &base, "wrong", &Registration::for_device(&device()))
        .await
        .unwrap_err();
    assert!(matches!(err, HaError::Status { status: 401, .. }), "{err}");
}

#[tokio::test]
async fn an_empty_answer_while_home_assistant_starts() {
    let (base, ha) = start().await;
    let http = http_client().unwrap();
    let registration = Registration::for_device(&device());
    let registered = mobile_app::register(&http, &base, "access-1", &registration)
        .await
        .unwrap();
    let hook = Webhook {
        webhook_id: registered.webhook_id,
        secret: registered.secret,
    };
    ha.lock().unwrap().starting = true;
    let err = hook
        .update_registration(&http, &base, &registration)
        .await
        .unwrap_err();
    // Neither Gone nor a refusal: the agent tries again.
    assert!(matches!(err, HaError::Unexpected { .. }), "{err}");
    ha.lock().unwrap().starting = false;
    hook.update_registration(&http, &base, &registration)
        .await
        .unwrap();
}

#[tokio::test]
async fn picks_the_address_that_answers() {
    let (base, ha) = start().await;
    let http = http_client().unwrap();
    // Nothing listens on port 9 of localhost: the internal address is "away", the external one answers.
    let server = porthole_core::config::Server {
        internal_url: Some("http://127.0.0.1:9".into()),
        external_url: Some(base.clone()),
    };
    assert_eq!(
        porthole_core::ha::server::pick(&http, &server).await,
        Some(base.clone())
    );
    let both_down = porthole_core::config::Server {
        internal_url: Some("http://127.0.0.1:9".into()),
        external_url: Some("http://127.0.0.1:9".into()),
    };
    assert_eq!(
        porthole_core::ha::server::pick(&http, &both_down).await,
        None
    );
    // The probe asked the public manifest, and nothing HA would count towards a ban.
    let ha = ha.lock().unwrap();
    assert_eq!(ha.probes, 1);
    assert_eq!(ha.failed_logins, 0);
}
