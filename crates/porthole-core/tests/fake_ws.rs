//! The WebSocket client against a fake HA that follows `websocket_api` and `mobile_app`'s push channel:
//! `auth_required` → `auth` → `auth_ok`/`auth_invalid`, growing ids, the channel's subscribe result and
//! events with `hass_confirm_id`, `push_notification_confirm`, ping → pong.

// The fake's handlers aren't #[test] functions, so clippy.toml's allowance doesn't reach them.
#![allow(clippy::unwrap_used)]

use axum::Router;
use axum::extract::State;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::response::Response;
use axum::routing::get;
use porthole_core::ha::HaError;
use porthole_core::ha::websocket::{Incoming, Socket};
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};

#[derive(Default)]
struct Seen {
    confirmed: Vec<String>,
    ids: Vec<u64>,
}

type Shared = Arc<Mutex<Seen>>;

async fn upgrade(ws: WebSocketUpgrade, State(seen): State<Shared>) -> Response {
    ws.on_upgrade(move |socket| session(socket, seen))
}

async fn send(socket: &mut WebSocket, value: Value) {
    socket
        .send(Message::Text(value.to_string().into()))
        .await
        .unwrap();
}

async fn recv(socket: &mut WebSocket) -> Option<Value> {
    match socket.recv().await? {
        Ok(Message::Text(t)) => Some(serde_json::from_str(&t).unwrap()),
        _ => None,
    }
}

async fn session(mut socket: WebSocket, seen: Shared) {
    send(
        &mut socket,
        json!({"type": "auth_required", "ha_version": "2026.11.0"}),
    )
    .await;
    let auth = recv(&mut socket).await.unwrap();
    if auth["type"] != "auth" || auth["access_token"] != "good" {
        send(
            &mut socket,
            json!({"type": "auth_invalid", "message": "Invalid access token or password"}),
        )
        .await;
        return;
    }
    send(
        &mut socket,
        json!({"type": "auth_ok", "ha_version": "2026.11.0"}),
    )
    .await;
    let mut last = 0;
    while let Some(msg) = recv(&mut socket).await {
        let id = msg["id"].as_u64().unwrap();
        assert!(id > last, "ids must grow");
        last = id;
        seen.lock().unwrap().ids.push(id);
        match msg["type"].as_str().unwrap() {
            "mobile_app/push_notification_channel" => {
                if msg["webhook_id"] != "hook" {
                    send(
                        &mut socket,
                        json!({"id": id, "type": "result", "success": false,
                        "error": {"code": "not_found", "message": "Webhook ID not found"}}),
                    )
                    .await;
                    continue;
                }
                assert_eq!(msg["support_confirm"], true);
                send(
                    &mut socket,
                    json!({"id": id, "type": "result", "success": true, "result": null}),
                )
                .await;
                send(&mut socket, json!({"id": id, "type": "event",
                    "event": {"message": "Washer done", "title": "Laundry", "hass_confirm_id": "c-1"}}))
                .await;
            }
            "mobile_app/push_notification_confirm" => {
                seen.lock()
                    .unwrap()
                    .confirmed
                    .push(msg["confirm_id"].as_str().unwrap().to_owned());
                send(
                    &mut socket,
                    json!({"id": id, "type": "result", "success": true, "result": null}),
                )
                .await;
            }
            "ping" => send(&mut socket, json!({"id": id, "type": "pong"})).await,
            _ => {}
        }
    }
}

async fn start() -> (String, Shared) {
    let seen: Shared = Arc::default();
    let app = Router::new()
        .route("/api/websocket", get(upgrade))
        .with_state(seen.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (base, seen)
}

#[tokio::test]
async fn push_channel() {
    let (base, seen) = start().await;
    let mut socket = Socket::connect(&base, "good").await.unwrap();
    let sub = socket.subscribe_push("hook").await.unwrap();
    let Incoming::Event { id, event } = socket.next().await.unwrap() else {
        panic!("no event")
    };
    assert_eq!(id, sub);
    assert_eq!(event["message"], "Washer done");
    let confirm = socket
        .confirm("hook", event["hass_confirm_id"].as_str().unwrap())
        .await
        .unwrap();
    assert!(
        matches!(socket.next().await.unwrap(), Incoming::Result { id, success: true, .. } if id == confirm)
    );
    let ping = socket.ping().await.unwrap();
    assert_eq!(socket.next().await.unwrap(), Incoming::Pong { id: ping });
    assert_eq!(seen.lock().unwrap().confirmed, ["c-1"]);
    assert_eq!(seen.lock().unwrap().ids, [1, 2, 3]);
    socket.close().await;
}

#[tokio::test]
async fn refused() {
    let (base, _) = start().await;
    let err = Socket::connect(&base, "stale").await.err().unwrap();
    assert!(
        matches!(&err, HaError::Auth { error, .. } if error == "auth_invalid"),
        "{err}"
    );
    let mut socket = Socket::connect(&base, "good").await.unwrap();
    let err = socket.subscribe_push("someone-else").await.unwrap_err();
    assert!(err.to_string().contains("Webhook ID not found"), "{err}");
    // Nothing listening.
    let err = Socket::connect("http://127.0.0.1:9", "good")
        .await
        .err()
        .unwrap();
    assert!(err.is_transient(), "{err}");
}
