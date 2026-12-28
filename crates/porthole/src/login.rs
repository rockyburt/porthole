//! `porthole login`: sign in to Home Assistant in a browser and register this machine as a device.
//!
//! 1. Pick HA's address (`--server`, else the first of config.toml's that answers, else ask for it) and the
//!    credential store.
//! 2. Listen on `127.0.0.1:<port>` and print the sign-in link (and open it, on a desktop). On another
//!    machine, `ssh -L <port>:127.0.0.1:<port>` first, then open the link there.
//! 3. The browser comes back to `/callback` with a code; trade it (with PKCE) for a refresh token.
//! 4. Register with `mobile_app`, check the encrypted webhook with `get_config`, then save the credentials
//!    to the store, the address to `config.toml` and the rest to `registration.toml`, and have the agent
//!    reload.

use crate::addresses;
use crate::registration::{self, Saved};
use crate::store::{Credentials, Store};
use anyhow::{Context, Result, bail};
use porthole_core::config::{Config, Server, tidy_url};
use porthole_core::device::Device;
use porthole_core::ha::auth::{self, Callback, CallbackError, Client, Pkce};
use porthole_core::ha::mobile_app::{self, Registration, Webhook};
use porthole_core::ha::{http_client, server};
use porthole_core::paths::Paths;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

/// How long the sign-in page may stay open.
const SIGN_IN_TIMEOUT: Duration = Duration::from_secs(10 * 60);

pub struct Options {
    /// HA's address, instead of picking one from the config.
    pub server: Option<String>,
    pub port: u16,
    /// Register again even though this machine already is.
    pub force: bool,
    pub open_browser: bool,
}

pub async fn login(paths: &Paths, config: &Config, options: Options) -> Result<()> {
    let existing = Saved::load(&paths.config_dir)?;
    if let Some(saved) = &existing
        && !options.force
    {
        bail!(
            "this machine is already registered with Home Assistant as {:?}. `porthole login --force` registers it \
             again (delete the old device in HA afterwards), and `porthole logout` signs out.",
            saved.device_name
        );
    }

    let http = http_client()?;
    let (base, addresses) = match &options.server {
        Some(url) => {
            let base = tidy_url(url).with_context(|| {
                format!("--server must be an http:// or https:// URL, not {url:?}")
            })?;
            let addresses = with(&base, &config.server);
            (base, addresses)
        }
        None => {
            let addresses = if config.server.is_set() {
                config.server.clone()
            } else {
                addresses::ask()?
            };
            let base = server::pick(&http, &addresses)
                .await
                .with_context(|| format!("can't reach Home Assistant at {addresses}"))?;
            (base, addresses)
        }
    };
    let store = Store::choose(config.secret_store, &paths.config_dir).await?;

    let listener = TcpListener::bind(("127.0.0.1", options.port))
        .await
        .with_context(|| {
            format!(
                "can't listen on 127.0.0.1:{} for the sign-in; another port with --port",
                options.port
            )
        })?;
    let client = Client::loopback(options.port);
    let pkce = Pkce::new().context("no randomness for the sign-in")?;
    let state = auth::random_token(24).context("no randomness for the sign-in")?;
    let url = auth::authorize_url(&base, &client, &state, &pkce)?;

    println!("Sign in to Home Assistant at {base}:\n\n  {url}\n");
    println!(
        "On another computer, forward the port first: ssh -L {port}:127.0.0.1:{port} {host}",
        port = options.port,
        host = hostname()
    );
    if options.open_browser && graphical_session() {
        // Best effort: the link above works either way.
        let _ = tokio::process::Command::new("xdg-open")
            .arg(url.as_str())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn();
    }
    println!("Waiting for the sign-in (Ctrl+C to stop)...");

    let code = tokio::time::timeout(SIGN_IN_TIMEOUT, wait_for_callback(&listener, &state))
        .await
        .context("the sign-in wasn't finished within 10 minutes")??;
    let tokens = auth::exchange_code(&http, &base, &client, &code, &pkce).await?;
    let refresh_token = tokens.refresh_token.clone().context("no refresh token")?;

    let device = Device::detect(config.device_name.as_deref());
    let registration = Registration::for_device(&device);
    let registered =
        mobile_app::register(&http, &base, &tokens.access_token, &registration).await?;
    let webhook = Webhook {
        webhook_id: registered.webhook_id.clone(),
        secret: registered.secret.clone(),
    };
    let credentials = Credentials {
        refresh_token,
        webhook_id: registered.webhook_id,
        webhook_secret: registered.secret,
    };

    // The new registration replaces the old one here; the old refresh token is ended in HA.
    if let Some(old) = existing {
        let old_store = Store::open(old.store, &paths.config_dir);
        if let Ok(Some(old_credentials)) = old_store.load().await {
            // At the Home Assistant it's from: another one mustn't see it.
            let same = server::candidates(&addresses).contains(&old.server.as_str());
            let at = if same { &base } else { &old.server };
            let _ = auth::revoke(&http, at, &old_credentials.refresh_token).await;
        }
        let _ = old_store.delete().await;
    }
    store.save(&credentials).await.context(
        "registered with Home Assistant, but the credentials couldn't be saved; delete the new device in HA \
         and try again",
    )?;
    let config_answer = webhook.get_config(&http, &base).await;
    let saved = Saved {
        server: base.clone(),
        client_id: client.client_id.clone(),
        device_name: device.name.clone(),
        device_id: device.device_id.clone(),
        store: store.backend,
        ha_version: config_answer.as_ref().ok().map(|c| c.version.clone()),
        app_version: porthole_core::VERSION.to_owned(),
    };
    saved.save(&paths.config_dir)?;
    // registration.toml has the address too, so this isn't worth failing a finished sign-in for.
    if let Err(e) = addresses::save(paths, &addresses) {
        eprintln!("Home Assistant's address isn't saved: {e:#}");
    }
    let ha = config_answer.context("registered, but the encrypted webhook didn't answer")?;

    println!(
        "\nRegistered as {:?} with Home Assistant {} ({}).\nCredentials are in the {}. Notifications: {}.",
        device.name,
        ha.version,
        ha.location_name.as_deref().unwrap_or(&base),
        match store.backend {
            crate::store::Backend::Keyring => "keyring",
            crate::store::Backend::SystemdCreds => "systemd-creds store",
        },
        registration::notify_service(&device.name)
    );
    reload_agent().await;
    Ok(())
}

/// The addresses to keep after signing in at `url`: the ones there are when it's among them, else it alone,
/// as they're another Home Assistant's.
fn with(url: &str, known: &Server) -> Server {
    if server::candidates(known).contains(&url) {
        return known.clone();
    }
    Server {
        internal_url: Some(url.to_owned()),
        external_url: None,
    }
}

/// Serves the callback until it brings this sign-in's code; anything else gets a 404 and is ignored.
pub async fn wait_for_callback(listener: &TcpListener, state: &str) -> Result<String> {
    loop {
        let (mut stream, _) = listener
            .accept()
            .await
            .context("the sign-in listener failed")?;
        let Some(target) = read_target(&mut stream).await else {
            continue;
        };
        let (status, page, outcome) = match auth::parse_callback(&target, state) {
            Ok(Callback::Code(code)) => (
                "200 OK",
                "Signed in. You can close this tab.",
                Some(Ok(code)),
            ),
            Ok(Callback::Denied(error)) => (
                "200 OK",
                "Home Assistant didn't sign you in. You can close this tab.",
                Some(Err(anyhow::anyhow!(
                    "Home Assistant didn't sign in: {error}"
                ))),
            ),
            Err(CallbackError::NotCallback) => ("404 Not Found", "Not found.", None),
            Err(e) => (
                "400 Bad Request",
                "That isn't this sign-in. Start again with porthole login.",
                {
                    // A stale tab or someone else's request: say so there, keep waiting here.
                    eprintln!("ignored a callback: {e}");
                    None
                },
            ),
        };
        let html = format!(
            "<!doctype html><meta charset=utf-8><title>Porthole</title>\
             <body style=\"font:16px system-ui;margin:3em\"><p>{page}</p>"
        );
        let response = format!(
            "HTTP/1.1 {status}\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\n\
             Cache-Control: no-store\r\nConnection: close\r\n\r\n{html}",
            html.len()
        );
        let _ = stream.write_all(response.as_bytes()).await;
        let _ = stream.shutdown().await;
        if let Some(outcome) = outcome {
            return outcome;
        }
    }
}

/// The request target of an HTTP GET, from at most 8 KB of request head.
async fn read_target(stream: &mut tokio::net::TcpStream) -> Option<String> {
    let mut head = Vec::new();
    let mut buf = [0u8; 1024];
    while !head.windows(4).any(|w| w == b"\r\n\r\n") && head.len() < 8192 {
        let n = tokio::time::timeout(Duration::from_secs(10), stream.read(&mut buf))
            .await
            .ok()?
            .ok()?;
        if n == 0 {
            break;
        }
        head.extend_from_slice(&buf[..n]);
    }
    let line = String::from_utf8_lossy(&head).lines().next()?.to_owned();
    let mut parts = line.split(' ');
    (parts.next()? == "GET").then(|| parts.next().map(str::to_owned))?
}

fn graphical_session() -> bool {
    std::env::var_os("WAYLAND_DISPLAY").is_some() || std::env::var_os("DISPLAY").is_some()
}

fn hostname() -> String {
    std::fs::read_to_string("/proc/sys/kernel/hostname")
        .map(|h| h.trim().to_owned())
        .unwrap_or_else(|_| "this-machine".into())
}

/// Tells a running agent to pick up the new registration (a no-op when it isn't running).
pub async fn reload_agent() {
    let _ = tokio::process::Command::new("systemctl")
        .args(["--user", "try-reload-or-restart", "porthole.service"])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .await;
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn get(port: u16, target: &str) -> (u16, String) {
        let response = reqwest::get(format!("http://127.0.0.1:{port}{target}"))
            .await
            .unwrap();
        (response.status().as_u16(), response.text().await.unwrap())
    }

    #[test]
    fn server_option() {
        let known = Server {
            internal_url: Some("http://a:8123".into()),
            external_url: Some("https://b".into()),
        };
        assert_eq!(with("https://b", &known), known);
        assert_eq!(
            server::candidates(&with("https://c", &known)),
            vec!["https://c"]
        );
    }

    #[tokio::test]
    async fn callback_server() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let waiting = tokio::spawn(async move { wait_for_callback(&listener, "st").await });

        assert_eq!(get(port, "/favicon.ico").await.0, 404);
        let (status, page) = get(port, "/callback?code=x&state=stale").await;
        assert_eq!(status, 400);
        assert!(page.contains("isn't this sign-in"));
        let (status, page) = get(port, "/callback?code=the-code&state=st").await;
        assert_eq!(status, 200);
        assert!(page.contains("Signed in"));
        assert_eq!(waiting.await.unwrap().unwrap(), "the-code");
    }

    #[tokio::test]
    async fn denied() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let waiting = tokio::spawn(async move { wait_for_callback(&listener, "st").await });
        let (status, _) = get(port, "/callback?error=access_denied&state=st").await;
        assert_eq!(status, 200);
        let err = waiting.await.unwrap().unwrap_err();
        assert!(err.to_string().contains("access_denied"), "{err}");
    }
}
