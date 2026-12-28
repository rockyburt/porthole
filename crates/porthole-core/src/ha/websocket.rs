//! HA's WebSocket API, for what Porthole needs from it: the push notification channel.
//!
//! - `GET {base}/api/websocket` (ws:// or wss://). HA sends `auth_required`; Porthole answers
//!   `{"type": "auth", "access_token": ...}` within 10 s; HA says `auth_ok` or `auth_invalid` and closes.
//! - Commands carry an `id` that must grow. `mobile_app/push_notification_channel` (the registration's
//!   webhook id, `support_confirm: true`) answers with a result, then sends each notification as
//!   `{"id": <the subscribe id>, "type": "event", "event": {...}}`.
//! - With `support_confirm`, each event has a `hass_confirm_id` to send back in
//!   `mobile_app/push_notification_confirm` within 10 s; otherwise HA drops the channel and tries its
//!   fallback (cloud push, which Porthole doesn't have).
//! - `{"type": "ping"}` → `{"type": "pong"}` shows the connection is alive.
//! - The access token is checked only when connecting: an open socket outlives it, but revoking the
//!   refresh token closes it.

use super::{HaError, endpoint};
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use std::time::Duration;
use tokio::net::TcpStream;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream};

/// How long the connection and the sign-in may take.
pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);

/// The WebSocket URL for a base URL.
pub fn url(base: &str) -> String {
    let http = endpoint(base, "api/websocket");
    if let Some(rest) = http.strip_prefix("https://") {
        format!("wss://{rest}")
    } else if let Some(rest) = http.strip_prefix("http://") {
        format!("ws://{rest}")
    } else {
        http
    }
}

/// What arrives on the socket.
#[derive(Debug, Clone, PartialEq)]
pub enum Incoming {
    /// An event for a subscription: its id and the event.
    Event {
        id: u64,
        event: Value,
    },
    /// A command's result.
    Result {
        id: u64,
        success: bool,
        error: Option<String>,
    },
    Pong {
        id: u64,
    },
    /// Anything else HA sends (ignored).
    Other(Value),
}

/// One message from HA, read.
pub fn parse(text: &str) -> Result<Incoming, HaError> {
    let value: Value = serde_json::from_str(text).map_err(|e| HaError::Unexpected {
        what: "a WebSocket message",
        detail: e.to_string(),
    })?;
    let id = value.get("id").and_then(Value::as_u64);
    Ok(match (value.get("type").and_then(Value::as_str), id) {
        (Some("event"), Some(id)) => Incoming::Event {
            id,
            event: value.get("event").cloned().unwrap_or(Value::Null),
        },
        (Some("result"), Some(id)) => Incoming::Result {
            id,
            success: value.get("success").and_then(Value::as_bool) == Some(true),
            error: value
                .pointer("/error/message")
                .and_then(Value::as_str)
                .map(str::to_owned),
        },
        (Some("pong"), Some(id)) => Incoming::Pong { id },
        _ => Incoming::Other(value),
    })
}

fn ws_error(e: impl std::fmt::Display) -> HaError {
    HaError::WebSocket(e.to_string())
}

/// A signed-in socket.
pub struct Socket {
    stream: WebSocketStream<MaybeTlsStream<TcpStream>>,
    next_id: u64,
}

impl Socket {
    /// Connects and signs in. An `auth_invalid` is [`HaError::Auth`].
    pub async fn connect(base: &str, access_token: &str) -> Result<Self, HaError> {
        let fut = async {
            let (stream, _) = tokio_tungstenite::connect_async(url(base))
                .await
                .map_err(ws_error)?;
            let mut socket = Self { stream, next_id: 1 };
            let first = socket.read_json().await?;
            if first.get("type").and_then(Value::as_str) != Some("auth_required") {
                return Err(HaError::Unexpected {
                    what: "the WebSocket sign-in",
                    detail: format!("expected auth_required, got {first}"),
                });
            }
            socket
                .send_json(&json!({"type": "auth", "access_token": access_token}))
                .await?;
            let answer = socket.read_json().await?;
            match answer.get("type").and_then(Value::as_str) {
                Some("auth_ok") => Ok(socket),
                Some("auth_invalid") => Err(HaError::Auth {
                    error: "auth_invalid".into(),
                    description: answer
                        .get("message")
                        .and_then(Value::as_str)
                        .map(str::to_owned),
                }),
                _ => Err(HaError::Unexpected {
                    what: "the WebSocket sign-in",
                    detail: answer.to_string(),
                }),
            }
        };
        tokio::time::timeout(CONNECT_TIMEOUT, fut)
            .await
            .map_err(|_| ws_error("Home Assistant's WebSocket didn't answer in time"))?
    }

    async fn send_json(&mut self, value: &Value) -> Result<(), HaError> {
        self.stream
            .send(Message::text(value.to_string()))
            .await
            .map_err(ws_error)
    }

    /// The next JSON text message, skipping pings and the like.
    async fn read_json(&mut self) -> Result<Value, HaError> {
        loop {
            match self.stream.next().await {
                Some(Ok(Message::Text(text))) => {
                    return serde_json::from_str(&text).map_err(|e| HaError::Unexpected {
                        what: "a WebSocket message",
                        detail: e.to_string(),
                    });
                }
                Some(Ok(Message::Close(_))) | None => {
                    return Err(ws_error("Home Assistant closed the WebSocket"));
                }
                Some(Ok(_)) => continue,
                Some(Err(e)) => return Err(ws_error(e)),
            }
        }
    }

    /// Sends a command, returning its id.
    pub async fn command(&mut self, mut command: Value) -> Result<u64, HaError> {
        let id = self.next_id;
        self.next_id += 1;
        command["id"] = json!(id);
        self.send_json(&command).await?;
        Ok(id)
    }

    /// Subscribes to this registration's notifications and waits for HA's yes. Returns the subscription's id,
    /// which its events carry.
    pub async fn subscribe_push(&mut self, webhook_id: &str) -> Result<u64, HaError> {
        let id = self
            .command(json!({"type": "mobile_app/push_notification_channel", "webhook_id": webhook_id, "support_confirm": true}))
            .await?;
        loop {
            match parse(&self.read_json().await?.to_string())? {
                Incoming::Result {
                    id: rid,
                    success,
                    error,
                } if rid == id => {
                    return if success {
                        Ok(id)
                    } else {
                        Err(HaError::Unexpected {
                            what: "the push channel",
                            detail: error.unwrap_or_else(|| "refused".into()),
                        })
                    };
                }
                _ => continue,
            }
        }
    }

    /// Confirms a notification arrived (the answer comes back as a [`Incoming::Result`]).
    pub async fn confirm(&mut self, webhook_id: &str, confirm_id: &str) -> Result<u64, HaError> {
        self.command(json!({"type": "mobile_app/push_notification_confirm", "webhook_id": webhook_id, "confirm_id": confirm_id}))
            .await
    }

    pub async fn ping(&mut self) -> Result<u64, HaError> {
        self.command(json!({"type": "ping"})).await
    }

    /// The next message from HA.
    pub async fn next(&mut self) -> Result<Incoming, HaError> {
        let value = self.read_json().await?;
        parse(&value.to_string())
    }

    pub async fn close(mut self) {
        let _ = self.stream.close(None).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls() {
        assert_eq!(
            url("https://ha.example.com"),
            "wss://ha.example.com/api/websocket"
        );
        assert_eq!(
            url("http://127.0.0.1:8123/"),
            "ws://127.0.0.1:8123/api/websocket"
        );
    }

    #[test]
    fn messages() {
        assert_eq!(
            parse(
                r#"{"id": 3, "type": "event", "event": {"message": "hi", "hass_confirm_id": "c1"}}"#
            )
            .unwrap(),
            Incoming::Event {
                id: 3,
                event: json!({"message": "hi", "hass_confirm_id": "c1"})
            }
        );
        assert_eq!(
            parse(r#"{"id": 2, "type": "result", "success": true, "result": null}"#).unwrap(),
            Incoming::Result {
                id: 2,
                success: true,
                error: None
            }
        );
        assert_eq!(
            parse(r#"{"id": 4, "type": "result", "success": false, "error": {"code": "not_found", "message": "Webhook ID not found"}}"#)
                .unwrap(),
            Incoming::Result { id: 4, success: false, error: Some("Webhook ID not found".into()) }
        );
        assert_eq!(
            parse(r#"{"id": 5, "type": "pong"}"#).unwrap(),
            Incoming::Pong { id: 5 }
        );
        assert!(matches!(
            parse(r#"{"type": "auth_ok"}"#).unwrap(),
            Incoming::Other(_)
        ));
        assert!(parse("not json").is_err());
    }
}
