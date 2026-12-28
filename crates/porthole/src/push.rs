//! Notifications from HA: the push channel on HA's WebSocket, run beside the sensors while connected.
//!
//! - Signs in with an access token (from the refresh token), subscribes to
//!   `mobile_app/push_notification_channel` for this registration, and confirms each notification as it
//!   arrives (HA gives up on a channel after 10 s without the confirm).
//! - Pings every 30 s; no pong by the next ping and it reconnects. It reconnects too when the socket drops,
//!   waiting 5 s, doubling to 5 minutes.
//! - With a notification server (a desktop session), notifications are shown there ([`Desktop`]); buttons
//!   fire `mobile_app_notification_action`, dismissing fires `mobile_app_notification_cleared`, and
//!   `URI` buttons and clicks open their link. Without one (a server), each is written to the journal.
//! - `command_*` messages are run by [`Runner`] (`commands`), confirmed like any other.

use crate::commands::{self, Runner};
use crate::desktop::{Desktop, Happened};
use crate::notification::{self, Incoming, Note};
use futures_util::StreamExt;
use porthole_core::ha::HaError;
use porthole_core::ha::mobile_app::Webhook;
use porthole_core::ha::tokens::Tokens;
use porthole_core::ha::websocket::{self, Socket};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::time::Duration;
use tracing::{error, info, warn};

const PING_EVERY: Duration = Duration::from_secs(30);
/// The most an image may weigh.
const IMAGE_LIMIT: usize = 10 * 1024 * 1024;

pub struct Push {
    pub http: reqwest::Client,
    pub base: String,
    pub webhook: Webhook,
    pub tokens: Tokens,
    /// Where images for notifications are kept (`$XDG_RUNTIME_DIR/porthole/images`).
    pub images: PathBuf,
    /// Runs `command_*` notifications.
    pub commands: Runner,
}

/// The wait before reconnect `n`: 5 s, doubling, at most 5 minutes.
pub fn backoff(n: u32) -> Duration {
    Duration::from_secs(5u64.saturating_mul(1 << n.min(6)).min(300))
}

/// Runs until the sign-in stops working (then it logs why and returns). `session` is the session bus, for the
/// notification server.
pub async fn run(mut push: Push, session: Option<zbus::Connection>) {
    let mut desktop = match session {
        Some(bus) => Desktop::connect(bus).await,
        None => None,
    };
    if desktop.is_none() {
        info!("no notification server on this session; notifications go to the journal");
    }
    let _ = std::fs::create_dir_all(&push.images);
    clean_images(&push.images);
    let mut failures = 0u32;
    loop {
        match push.session(&mut desktop).await {
            Ok(()) => failures = 0,
            Err(HaError::Auth { error, description }) if error == "invalid_grant" => {
                error!(
                    "Home Assistant no longer accepts this sign-in ({}); run `porthole login --force`",
                    description.unwrap_or(error)
                );
                return;
            }
            Err(e) => {
                let wait = backoff(failures);
                failures = failures.saturating_add(1);
                warn!("notifications: {e}; reconnecting in {}s", wait.as_secs());
                tokio::time::sleep(wait).await;
            }
        }
    }
}

impl Push {
    /// One connection: until the socket fails.
    async fn session(&mut self, desktop: &mut Option<Desktop>) -> Result<(), HaError> {
        let token = self.tokens.access(&self.http, &self.base).await?;
        let mut socket = match Socket::connect(&self.base, &token).await {
            Err(HaError::Auth { .. }) => {
                // An access token HA no longer takes: refresh once.
                self.tokens.forget();
                let token = self.tokens.access(&self.http, &self.base).await?;
                Socket::connect(&self.base, &token).await?
            }
            other => other?,
        };
        let subscription = socket.subscribe_push(&self.webhook.webhook_id).await?;
        info!(server = %self.base, "listening for notifications");

        let (mut actions, mut closed) = match desktop {
            Some(d) => signals(&d.conn).await,
            None => (None, None),
        };
        let mut ping = tokio::time::interval(PING_EVERY);
        ping.tick().await;
        let mut waiting_pong = false;
        loop {
            tokio::select! {
                message = socket.next() => match message? {
                    websocket::Incoming::Event { id, event } if id == subscription => {
                        if let Some(confirm) = event.get("hass_confirm_id").and_then(|v| v.as_str()) {
                            socket.confirm(&self.webhook.webhook_id, confirm).await?;
                        }
                        self.handle(&event, desktop).await;
                    }
                    websocket::Incoming::Result { success: false, error, .. } => {
                        warn!("Home Assistant refused a command: {}", error.unwrap_or_default());
                    }
                    websocket::Incoming::Pong { .. } => waiting_pong = false,
                    _ => {}
                },
                _ = ping.tick() => {
                    if waiting_pong {
                        socket.close().await;
                        return Err(HaError::WebSocket("no pong from Home Assistant".into()));
                    }
                    socket.ping().await?;
                    waiting_pong = true;
                }
                Some(message) = next(&mut actions) => {
                    if let (Some(d), Ok((id, key))) = (desktop.as_mut(), message.body().deserialize::<(u32, String)>())
                        && let Some(happened) = d.on_action(id, &key)
                    {
                        self.happened(happened).await;
                    }
                }
                Some(message) = next(&mut closed) => {
                    if let (Some(d), Ok((id, reason))) = (desktop.as_mut(), message.body().deserialize::<(u32, u32)>())
                        && let Some(happened) = d.on_closed(id, reason)
                    {
                        self.happened(happened).await;
                    }
                }
            }
        }
    }

    async fn handle(&mut self, event: &serde_json::Value, desktop: &mut Option<Desktop>) {
        match notification::read(event) {
            Some(Incoming::Show(note)) => match desktop {
                Some(d) => {
                    let image = match &note.image {
                        Some(src) => self.image(src).await,
                        None => None,
                    };
                    match d.show(&note, image.as_deref()).await {
                        Ok(_) => {
                            info!(title = %note.title, tag = note.tag.as_deref().unwrap_or(""), "notification shown")
                        }
                        Err(e) => warn!("couldn't show a notification: {e:#}"),
                    }
                }
                None => info!(title = %note.title, message = %note.body, "notification"),
            },
            Some(Incoming::Clear { tag }) => {
                if let Some(d) = desktop {
                    match d.clear(&tag).await {
                        Ok(true) => info!(tag = %tag, "notification cleared"),
                        Ok(false) => {}
                        Err(e) => warn!("couldn't clear a notification: {e:#}"),
                    }
                }
            }
            Some(Incoming::Command { name, data }) => match self.commands.run(&name, &data).await {
                Ok(()) => info!(command = %name, "done"),
                Err(e) => warn!(command = %name, "not done: {e:#}"),
            },
            Some(Incoming::Tts(_)) => {
                info!("spoken notifications (TTS) aren't supported yet; ignored")
            }
            None => warn!("a notification with no message; ignored"),
        }
    }

    async fn happened(&mut self, happened: Happened) {
        let fire = |note: &Note, action: Option<&str>| notification::event_data(note, action);
        let result = match happened {
            Happened::Button { button, .. } if button.uri.is_some() => {
                self.open(button.uri.as_deref().unwrap_or_default());
                Ok(())
            }
            Happened::Button { note, button } => {
                info!(action = %button.key, "notification button");
                let data = fire(&note, Some(&button.key));
                self.webhook
                    .fire_event(
                        &self.http,
                        &self.base,
                        "mobile_app_notification_action",
                        &data,
                    )
                    .await
            }
            Happened::Clicked { note } => {
                if let Some(target) = &note.click {
                    self.open(target);
                }
                Ok(())
            }
            Happened::Dismissed { note } => {
                let data = fire(&note, None);
                self.webhook
                    .fire_event(
                        &self.http,
                        &self.base,
                        "mobile_app_notification_cleared",
                        &data,
                    )
                    .await
            }
        };
        if let Err(e) = result {
            warn!("couldn't tell Home Assistant: {e}");
        }
    }

    /// Opens a link from HA in the default browser (only http(s), and HA's own paths).
    fn open(&self, target: &str) {
        let Some(url) = notification::link(&self.base, target) else {
            warn!(link = target, "not opening a link that isn't http(s)");
            return;
        };
        if let Err(e) = commands::open(&self.base, &url) {
            warn!("{e:#}");
        }
    }

    /// A notification's image, fetched to a file (with the token when it's HA's).
    async fn image(&mut self, src: &str) -> Option<PathBuf> {
        let url = notification::link(&self.base, src)?;
        let mut request = self.http.get(&url);
        if notification::is_home_assistant(&self.base, &url) {
            let token = self.tokens.access(&self.http, &self.base).await.ok()?;
            request = request.bearer_auth(token);
        }
        let response = match request.send().await {
            Ok(r) if r.status().is_success() => r,
            Ok(r) => {
                warn!(image = %src, status = r.status().as_u16(), "image not fetched");
                return None;
            }
            Err(e) => {
                warn!(image = %src, "image not fetched: {e}");
                return None;
            }
        };
        let bytes = response.bytes().await.ok()?;
        if bytes.len() > IMAGE_LIMIT {
            warn!(image = %src, "image over 10 MB; not shown");
            return None;
        }
        let name = hex::encode(&Sha256::digest(url.as_bytes())[..12]);
        let path = self.images.join(name);
        std::fs::write(&path, &bytes).ok()?;
        Some(path)
    }
}

/// `ActionInvoked` and `NotificationClosed` on the session bus.
async fn signals(
    conn: &zbus::Connection,
) -> (
    Option<zbus::proxy::SignalStream<'static>>,
    Option<zbus::proxy::SignalStream<'static>>,
) {
    let Ok(proxy) = zbus::Proxy::new(
        conn,
        "org.freedesktop.Notifications",
        "/org/freedesktop/Notifications",
        "org.freedesktop.Notifications",
    )
    .await
    else {
        return (None, None);
    };
    (
        proxy.receive_signal("ActionInvoked").await.ok(),
        proxy.receive_signal("NotificationClosed").await.ok(),
    )
}

async fn next(stream: &mut Option<zbus::proxy::SignalStream<'static>>) -> Option<zbus::Message> {
    match stream {
        Some(s) => s.next().await,
        None => std::future::pending().await,
    }
}

/// Removes images over a day old.
fn clean_images(dir: &Path) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for e in entries.filter_map(Result::ok) {
        let old = e
            .metadata()
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| t.elapsed().ok())
            .is_some_and(|age| age > Duration::from_secs(24 * 3600));
        if old {
            let _ = std::fs::remove_file(e.path());
        }
    }
}

/// Where images go: the runtime directory (gone at logout), else the state directory.
pub fn images_dir(state_dir: &Path) -> PathBuf {
    std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .map_or_else(|| state_dir.join("images"), |p| p.join("porthole/images"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reconnect_waits() {
        let secs: Vec<u64> = (0..9).map(|n| backoff(n).as_secs()).collect();
        assert_eq!(secs, vec![5, 10, 20, 40, 80, 160, 300, 300, 300]);
    }
}

/// The push task end to end: a fake HA (token refresh, the WebSocket channel, the webhook, an image that
/// needs the token) and a fake notification server on a private `dbus-daemon`.
#[cfg(test)]
mod end_to_end {
    use super::*;
    use axum::extract::ws::{Message as WsMessage, WebSocket, WebSocketUpgrade};
    use axum::extract::{Form, State};
    use axum::http::{HeaderMap, StatusCode};
    use axum::response::{IntoResponse, Response};
    use axum::routing::{get, post};
    use axum::{Json, Router};
    use serde_json::{Value, json};
    use std::collections::HashMap;
    use std::io::{BufRead, BufReader};
    use std::sync::{Arc, Mutex};
    use tokio::sync::broadcast;
    use zbus::{OwnedVariant, connection, interface};

    #[derive(Default)]
    struct Ha {
        confirmed: Vec<String>,
        events: Vec<Value>,
    }

    #[derive(Clone)]
    struct App {
        ha: Arc<Mutex<Ha>>,
        pushes: broadcast::Sender<Value>,
    }

    async fn token(Form(form): Form<HashMap<String, String>>) -> Response {
        assert_eq!(form["grant_type"], "refresh_token");
        assert_eq!(form["refresh_token"], "rt");
        Json(json!({"access_token": "at", "token_type": "Bearer", "expires_in": 1800}))
            .into_response()
    }

    async fn image(headers: HeaderMap) -> Response {
        if headers.get("authorization").and_then(|v| v.to_str().ok()) != Some("Bearer at") {
            return StatusCode::UNAUTHORIZED.into_response();
        }
        b"PNGBYTES".to_vec().into_response()
    }

    async fn webhook(State(app): State<App>, Json(body): Json<Value>) -> Json<Value> {
        if body["type"] == "fire_event" {
            app.ha.lock().unwrap().events.push(body["data"].clone());
        }
        Json(json!({}))
    }

    async fn ws(upgrade: WebSocketUpgrade, State(app): State<App>) -> Response {
        upgrade.on_upgrade(move |socket| channel(socket, app))
    }

    async fn channel(mut socket: WebSocket, app: App) {
        let text = |v: Value| WsMessage::Text(v.to_string().into());
        socket
            .send(text(json!({"type": "auth_required"})))
            .await
            .unwrap();
        let Some(Ok(WsMessage::Text(auth))) = socket.recv().await else {
            return;
        };
        assert_eq!(
            serde_json::from_str::<Value>(&auth).unwrap()["access_token"],
            "at"
        );
        socket.send(text(json!({"type": "auth_ok"}))).await.unwrap();
        let mut pushes = app.pushes.subscribe();
        let mut sub = None;
        let mut n = 0;
        loop {
            tokio::select! {
                msg = socket.recv() => {
                    let Some(Ok(WsMessage::Text(t))) = msg else { return };
                    let msg: Value = serde_json::from_str(&t).unwrap();
                    let id = msg["id"].clone();
                    match msg["type"].as_str().unwrap() {
                        "mobile_app/push_notification_channel" => {
                            assert_eq!(msg["webhook_id"], "hook");
                            sub = Some(id.clone());
                            socket.send(text(json!({"id": id, "type": "result", "success": true}))).await.unwrap();
                        }
                        "mobile_app/push_notification_confirm" => {
                            app.ha.lock().unwrap().confirmed.push(msg["confirm_id"].as_str().unwrap().to_owned());
                            socket.send(text(json!({"id": id, "type": "result", "success": true}))).await.unwrap();
                        }
                        "ping" => socket.send(text(json!({"id": id, "type": "pong"}))).await.unwrap(),
                        _ => {}
                    }
                }
                Ok(mut event) = pushes.recv(), if sub.is_some() => {
                    n += 1;
                    event["hass_confirm_id"] = json!(format!("c{n}"));
                    socket.send(text(json!({"id": sub, "type": "event", "event": event}))).await.unwrap();
                }
            }
        }
    }

    /// One `Notify` call.
    #[derive(Debug, Clone)]
    struct Shown {
        replaces: u32,
        summary: String,
        body: String,
        actions: Vec<String>,
        image: Option<String>,
        urgency: Option<u8>,
        expire: i32,
    }

    #[derive(Default)]
    struct Server {
        shown: Arc<Mutex<Vec<Shown>>>,
        closed: Arc<Mutex<Vec<u32>>>,
        next: u32,
    }

    #[interface(name = "org.freedesktop.Notifications")]
    impl Server {
        #[allow(clippy::too_many_arguments)]
        fn notify(
            &mut self,
            _app: String,
            replaces: u32,
            _icon: String,
            summary: String,
            body: String,
            actions: Vec<String>,
            hints: HashMap<String, OwnedVariant>,
            expire: i32,
        ) -> u32 {
            let image = hints
                .get("image-path")
                .and_then(|v| String::try_from(v.clone()).ok());
            let urgency = hints
                .get("urgency")
                .and_then(|v| u8::try_from(v.clone()).ok());
            self.shown.lock().unwrap().push(Shown {
                replaces,
                summary,
                body,
                actions,
                image,
                urgency,
                expire,
            });
            if replaces != 0 {
                return replaces;
            }
            self.next += 1;
            self.next
        }
        fn close_notification(&mut self, id: u32) {
            self.closed.lock().unwrap().push(id);
        }
        fn get_server_information(&self) -> (String, String, String, String) {
            ("fake".into(), "porthole".into(), "1".into(), "1.2".into())
        }
    }

    async fn until<T>(what: &str, f: impl Fn() -> Option<T>) -> T {
        for _ in 0..200 {
            if let Some(v) = f() {
                return v;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        panic!("timed out waiting for {what}");
    }

    #[tokio::test]
    async fn notifications_round_trip() {
        // Fake HA.
        let (pushes, _) = broadcast::channel(16);
        let app = App {
            ha: Arc::default(),
            pushes: pushes.clone(),
        };
        let router = Router::new()
            .route("/auth/token", post(token))
            .route("/api/image.png", get(image))
            .route("/api/webhook/hook", post(webhook))
            .route("/api/websocket", get(ws))
            .with_state(app.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });

        // Fake notification server on a private bus.
        let mut daemon = std::process::Command::new("dbus-daemon")
            .args(["--session", "--nofork", "--print-address=1"])
            .stdout(std::process::Stdio::piped())
            .spawn()
            .expect("dbus-daemon");
        let mut address = String::new();
        BufReader::new(daemon.stdout.take().unwrap())
            .read_line(&mut address)
            .unwrap();
        let address = address.trim().to_owned();
        let server = Server::default();
        let (shown, closed) = (server.shown.clone(), server.closed.clone());
        let notifications = connection::Builder::address(address.as_str())
            .name("org.freedesktop.Notifications")
            .serve_at("/org/freedesktop/Notifications", server)
            .build()
            .await
            .unwrap();
        let client = connection::Builder::address(address.as_str())
            .build()
            .await
            .unwrap();

        let images = std::env::temp_dir().join(format!("porthole-push-{}", std::process::id()));
        let (send_now, mut sensors_now) = tokio::sync::mpsc::unbounded_channel();
        let task = tokio::spawn(run(
            Push {
                http: porthole_core::ha::http_client().unwrap(),
                base: base.clone(),
                webhook: Webhook {
                    webhook_id: "hook".into(),
                    secret: None,
                },
                tokens: Tokens::new("http://127.0.0.1:8768/", "rt"),
                images: images.clone(),
                commands: Runner {
                    system: None,
                    session: None,
                    base: base.clone(),
                    disabled: vec!["command_suspend".into()],
                    update_sensors: send_now,
                    tools: ("false".into(), "false".into()),
                },
            },
            Some(client),
        ));
        until("the subscription", || {
            (pushes.receiver_count() > 0).then_some(())
        })
        .await;

        // A notification with a tag, buttons, a click target, HA's own image, critical urgency, a timeout.
        pushes
            .send(json!({"message": "Someone's at the door <b>now</b>", "title": "Front door", "data": {
                "tag": "door", "image": "/api/image.png", "clickAction": "/lovelace/cameras",
                "importance": "max", "timeout": 20,
                "actions": [{"action": "UNLOCK", "title": "Unlock"}, {"action": "IGNORE", "title": "Ignore"}]
            }}))
            .unwrap();
        let first = until("the first notification", || {
            shown.lock().unwrap().first().cloned()
        })
        .await;
        assert_eq!(first.summary, "Front door");
        assert_eq!(first.body, "Someone's at the door &lt;b&gt;now&lt;/b&gt;");
        assert_eq!(
            first.actions,
            [
                "default",
                "Open",
                "porthole:0",
                "Unlock",
                "porthole:1",
                "Ignore"
            ]
        );
        assert_eq!(
            (first.replaces, first.urgency, first.expire),
            (0, Some(2), 20_000)
        );
        let image = first.image.clone().expect("an image");
        assert_eq!(
            std::fs::read(&image).unwrap(),
            b"PNGBYTES",
            "fetched with the token"
        );

        // Unlock pressed: HA hears mobile_app_notification_action with the tag.
        notifications
            .emit_signal(
                None::<&str>,
                "/org/freedesktop/Notifications",
                "org.freedesktop.Notifications",
                "ActionInvoked",
                &(1u32, "porthole:0"),
            )
            .await
            .unwrap();
        let event = until("the action event", || {
            app.ha.lock().unwrap().events.first().cloned()
        })
        .await;
        assert_eq!(event["event_type"], "mobile_app_notification_action");
        assert_eq!(event["event_data"]["action"], "UNLOCK");
        assert_eq!(event["event_data"]["tag"], "door");
        assert!(event["event_data"].get("actions").is_none());
        // Its closing after the press isn't a dismissal.
        notifications
            .emit_signal(
                None::<&str>,
                "/org/freedesktop/Notifications",
                "org.freedesktop.Notifications",
                "NotificationClosed",
                &(1u32, 2u32),
            )
            .await
            .unwrap();

        // The same tag again replaces it; a second one gets dismissed.
        pushes
            .send(json!({"message": "Still there", "data": {"tag": "door"}}))
            .unwrap();
        let again = until("the replacement", || shown.lock().unwrap().get(1).cloned()).await;
        assert_eq!(
            (again.replaces, again.summary.as_str()),
            (0, "Home Assistant"),
            "the old one closed, so a new one"
        );
        pushes
            .send(json!({"message": "Washer done", "data": {"tag": "laundry"}}))
            .unwrap();
        until("the laundry one", || {
            (shown.lock().unwrap().len() == 3).then_some(())
        })
        .await;
        notifications
            .emit_signal(
                None::<&str>,
                "/org/freedesktop/Notifications",
                "org.freedesktop.Notifications",
                "NotificationClosed",
                &(3u32, 2u32),
            )
            .await
            .unwrap();
        let cleared = until("the cleared event", || {
            app.ha.lock().unwrap().events.get(1).cloned()
        })
        .await;
        assert_eq!(cleared["event_type"], "mobile_app_notification_cleared");
        assert_eq!(cleared["event_data"]["tag"], "laundry");
        assert_eq!(
            app.ha.lock().unwrap().events.len(),
            2,
            "no event for the pressed one's closing"
        );

        // A replacement while showing reuses the id; clear_notification closes it.
        pushes
            .send(json!({"message": "Door again", "data": {"tag": "door"}}))
            .unwrap();
        let replaced = until("the in-place replacement", || {
            shown.lock().unwrap().get(3).cloned()
        })
        .await;
        assert_eq!(replaced.replaces, 2);
        pushes
            .send(json!({"message": "clear_notification", "data": {"tag": "door"}}))
            .unwrap();
        until("the close", || closed.lock().unwrap().first().copied()).await;
        assert_eq!(*closed.lock().unwrap(), [2]);

        // Commands: refused ones (turned off, unknown, a link that isn't http(s)) change nothing and show
        // nothing; command_update_sensors asks the agent to send the sensors now.
        pushes.send(json!({"message": "command_suspend"})).unwrap();
        pushes.send(json!({"message": "command_reboot"})).unwrap();
        pushes
            .send(json!({"message": "command_open_url", "data": {"url": "javascript:alert(1)"}}))
            .unwrap();
        pushes
            .send(json!({"message": "command_update_sensors"}))
            .unwrap();
        tokio::time::timeout(Duration::from_secs(5), sensors_now.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(shown.lock().unwrap().len(), 4, "commands aren't shown");

        // Every push was confirmed, commands too.
        until("the confirms", || {
            (app.ha.lock().unwrap().confirmed.len() == 9).then_some(())
        })
        .await;
        assert_eq!(
            app.ha.lock().unwrap().confirmed,
            ["c1", "c2", "c3", "c4", "c5", "c6", "c7", "c8", "c9"]
        );

        task.abort();
        let _ = daemon.kill();
        let _ = daemon.wait();
        let _ = std::fs::remove_dir_all(&images);
    }
}
