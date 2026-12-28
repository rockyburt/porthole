//! `porthole run`: the agent.
//!
//! - **Connecting**, on start and on every reload (SIGHUP, `systemctl --user reload porthole`, which
//!   `porthole login` and `logout` send): it reads the registration and credentials, picks HA's address,
//!   then sends `update_registration` (Porthole's version, the name, model and OS as they are now) and
//!   `get_config`. While HA can't be reached, or is still starting, it tries again, waiting longer each time
//!   (30 s up to 15 min).
//! - **Connected**, every [`TICK`](crate::sensors::TICK): the sensors (`sensors`). Three failed rounds in a
//!   row and it connects again, which also picks HA's address again (away from home, the external one).
//!   A 410 means the registration was deleted in HA: it waits for a new sign-in.
//! - **Sleep and shutdown:** it holds a logind delay lock, so on `PrepareForSleep` or `PrepareForShutdown`
//!   it can send `power_state` (`suspended`, `off`) and `active` off before letting go. On waking it takes
//!   the lock again and sends `on`.
//!
//! - **Commands** come as notifications (`commands`); `command_update_sensors` sends the sensors at once.
//! - **The tray** (`tray`), where there's a StatusNotifierItem host and `[quick] tray` is on: favourites
//!   and the window, from the agent's own connection.
//! - **Notifications**, while connected: the push channel (`push`), in a task of its own, stopped when
//!   the connection is.

use crate::addresses;
use crate::commands::Runner;
use crate::push::{self, Push};
use crate::registration::Saved;
use crate::sensors::{Sensors, TICK};
use crate::service;
use crate::store::Store;
use anyhow::{Context, Result};
use futures_util::StreamExt;
use porthole_core::config::Config;
use porthole_core::device::Device;
use porthole_core::ha::mobile_app::{HaConfig, Registration, Webhook};
use porthole_core::ha::tokens::Tokens;
use porthole_core::ha::{HaError, http_client, server};
use porthole_core::paths::Paths;
use porthole_sensors::session;
use std::time::Duration;
use tokio::signal::unix::{SignalKind, signal};
use tokio::time::Instant;
use tracing::{error, info, warn};

/// What a connection attempt came to.
/// A working connection.
pub struct Connected {
    pub base: String,
    pub ha: HaConfig,
    pub webhook: Webhook,
    /// For the push channel's access tokens.
    pub tokens: Tokens,
    pub device_name: String,
}

pub enum Outcome {
    Connected(Box<Connected>),
    NotSignedIn,
    /// HA said this registration is no more: waits for a new sign-in.
    Gone,
    /// Worth trying again: offline, HA restarting, the keyring not unlocked yet.
    Retry(String),
    /// Not worth trying again until something changes.
    Failed(String),
}

/// The wait before retry `n` (0-based): 30 s, doubling, at most 15 minutes.
pub fn backoff(n: u32) -> Duration {
    Duration::from_secs(30u64.saturating_mul(1 << n.min(5)).min(15 * 60))
}

/// Failed sensor rounds in a row before connecting again.
const FAILURES_BEFORE_RECONNECT: u32 = 3;
/// How long the last state before sleep or shutdown may take to send.
const LAST_WORD: Duration = Duration::from_secs(4);

enum State {
    Connecting,
    Live {
        base: String,
        webhook: Webhook,
        failures: u32,
    },
    /// Until the deadline, or a reload when there's none.
    Waiting(Option<Instant>),
}

pub async fn run(paths: &Paths) -> Result<()> {
    let config_file = paths.config_file();
    let mut config = addresses::load(paths)?;
    let mut hangup = signal(SignalKind::hangup()).context("can't listen for SIGHUP")?;
    let mut terminate = signal(SignalKind::terminate()).context("can't listen for SIGTERM")?;
    let http = http_client()?;
    info!(version = porthole_core::VERSION, "porthole agent starting");

    let mut sensors = Sensors::new(&config).await;
    let system_bus = sensors.system_bus.clone();
    let (mut sleep_signal, mut shutdown_signal) = match &system_bus {
        Some(bus) => match session::sleep_watch(bus).await {
            Ok((sleep, shutdown)) => (Some(sleep), Some(shutdown)),
            Err(e) => {
                warn!("can't watch for sleep and shutdown: {e}");
                (None, None)
            }
        },
        None => (None, None),
    };
    let mut inhibitor = match &system_bus {
        Some(bus) => session::inhibit_sleep(bus).await,
        None => None,
    };

    // What the window (porthole-gtk) asks the agent for, on the session bus.
    let shared: service::State = Default::default();
    {
        let mut s = shared.lock().await;
        s.favourites = config.quick.entities.clone();
        s.window = config.window.clone();
        s.config_file = Some(config_file.clone());
    }
    let service_bus = service::serve(http.clone(), shared.clone()).await;
    let tray_task = match &service_bus {
        None => {
            info!(
                "not on the session bus (no session, or another agent has the name); the window can't reach this agent"
            );
            None
        }
        Some(bus) if config.quick.tray => Some(tokio::spawn(crate::tray::run(
            bus.clone(),
            http.clone(),
            shared.clone(),
        ))),
        Some(_) => None,
    };

    let mut state = State::Connecting;
    // The push channel's task, while connected.
    let mut push_task: Option<tokio::task::JoinHandle<()>> = None;
    let mut retries = 0u32;
    let mut tick = tokio::time::interval(TICK);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    // `command_update_sensors`: send the sensors now.
    let (send_now, mut sensors_now) = tokio::sync::mpsc::unbounded_channel::<()>();
    loop {
        if !matches!(state, State::Live { .. })
            && let Some(task) = push_task.take()
        {
            task.abort();
            let mut s = shared.lock().await;
            s.connected = None;
            s.tokens = None;
            s.changed.notify_one();
        }
        if matches!(state, State::Connecting) {
            state = match connect(&http, paths, &config).await {
                Outcome::Connected(live) => {
                    let Connected {
                        base,
                        ha,
                        webhook,
                        tokens,
                        device_name,
                    } = *live;
                    {
                        let mut s = shared.lock().await;
                        s.device_name = Some(device_name);
                        s.connected = Some((base.clone(), ha.version.clone()));
                        s.tokens = Some(tokens.clone());
                        s.changed.notify_one();
                    }
                    retries = 0;
                    info!(server = %base, ha = %ha.version, "connected to Home Assistant");
                    sensors.reset(&ha);
                    tick.reset_immediately();
                    let session_bus = zbus::Connection::session().await.ok();
                    push_task = Some(tokio::spawn(push::run(
                        Push {
                            http: http.clone(),
                            base: base.clone(),
                            webhook: webhook.clone(),
                            tokens,
                            images: push::images_dir(&paths.state_dir),
                            commands: Runner {
                                system: system_bus.clone(),
                                session: session_bus.clone(),
                                base: base.clone(),
                                disabled: config.commands.disabled.clone(),
                                update_sensors: send_now.clone(),
                                tools: ("wpctl".into(), "pactl".into()),
                            },
                        },
                        session_bus,
                    )));
                    State::Live {
                        base,
                        webhook,
                        failures: 0,
                    }
                }
                Outcome::NotSignedIn => {
                    info!("not signed in to Home Assistant; run `porthole login`");
                    State::Waiting(None)
                }
                Outcome::Gone => {
                    error!(
                        "this device's registration is gone from Home Assistant; run `porthole login --force`"
                    );
                    State::Waiting(None)
                }
                Outcome::Failed(why) => {
                    error!("{why}");
                    State::Waiting(None)
                }
                Outcome::Retry(why) => {
                    let wait = backoff(retries);
                    retries = retries.saturating_add(1);
                    warn!("{why}; trying again in {}s", wait.as_secs());
                    State::Waiting(Some(Instant::now() + wait))
                }
            };
            continue;
        }
        let live = matches!(state, State::Live { .. });
        let deadline = match state {
            State::Waiting(Some(d)) => Some(d),
            _ => None,
        };
        tokio::select! {
            _ = hangup.recv() => {
                match addresses::load(paths) {
                    Ok(new) => {
                        config = new;
                        let mut s = shared.lock().await;
                        s.favourites = config.quick.entities.clone();
                        s.window = config.window.clone();
                        s.changed.notify_one();
                        info!("reloaded");
                    }
                    // A bad edit leaves the running config alone, as systemd services usually do.
                    Err(e) => warn!("config not reloaded: {e:#}"),
                }
                let power = sensors.power;
                sensors = Sensors::new(&config).await;
                sensors.power = power;
                retries = 0;
                state = State::Connecting;
            }
            _ = terminate.recv() => break,
            _ = tokio::signal::ctrl_c() => break,
            Some(()) = sensors_now.recv() => {
                tick.reset_immediately();
            }
            _ = tick.tick(), if live => {
                if let State::Live { base, webhook, failures } = &mut state {
                    match sensors.sync(&http, base, webhook).await {
                        Ok(_) => {
                            *failures = 0;
                            shared.lock().await.sensors = sensors.last.clone();
                        }
                        Err(HaError::Gone) => {
                            error!("this device's registration is gone from Home Assistant; run `porthole login --force`");
                            state = State::Waiting(None);
                        }
                        Err(e) => {
                            *failures += 1;
                            warn!("sensors not sent: {e}");
                            if *failures >= FAILURES_BEFORE_RECONNECT {
                                state = State::Connecting;
                            }
                        }
                    }
                }
            }
            _ = async { match deadline { Some(d) => tokio::time::sleep_until(d).await, None => std::future::pending().await } } => {
                state = State::Connecting;
            }
            Some(message) = next(&mut sleep_signal) => {
                let going = message.body().deserialize::<bool>().unwrap_or(false);
                if going {
                    info!("going to sleep");
                    sensors.power = "suspended";
                    last_word(&mut sensors, &http, &state).await;
                    inhibitor = None;
                } else {
                    info!("awake");
                    sensors.power = "on";
                    if let Some(bus) = &system_bus {
                        inhibitor = session::inhibit_sleep(bus).await;
                    }
                    // The network may still be coming back: connect afresh (the address may differ too).
                    state = State::Connecting;
                }
            }
            Some(message) = next(&mut shutdown_signal) => {
                if message.body().deserialize::<bool>().unwrap_or(false) {
                    info!("shutting down");
                    sensors.power = "off";
                    last_word(&mut sensors, &http, &state).await;
                    inhibitor = None;
                }
            }
        }
    }
    if let Some(task) = push_task.take() {
        task.abort();
    }
    if let Some(task) = tray_task {
        task.abort();
    }
    drop(inhibitor);
    info!("stopping");
    Ok(())
}

/// The next signal, or never when there's no stream.
async fn next(stream: &mut Option<zbus::proxy::SignalStream<'static>>) -> Option<zbus::Message> {
    match stream {
        Some(s) => s.next().await,
        None => std::future::pending().await,
    }
}

/// Sends the sensors once more, briefly, before the machine sleeps or stops.
async fn last_word(sensors: &mut Sensors, http: &reqwest::Client, state: &State) {
    if let State::Live { base, webhook, .. } = state {
        match tokio::time::timeout(LAST_WORD, sensors.sync(http, base, webhook)).await {
            Ok(Ok(n)) => info!(sent = n, power = sensors.power, "told Home Assistant"),
            Ok(Err(e)) => warn!("couldn't tell Home Assistant: {e}"),
            Err(_) => warn!("Home Assistant didn't answer in time"),
        }
    }
}

/// One attempt: registration, credentials, address, `update_registration`, `get_config`.
pub async fn connect(http: &reqwest::Client, paths: &Paths, config: &Config) -> Outcome {
    let saved = match Saved::load(&paths.config_dir) {
        Ok(Some(saved)) => saved,
        Ok(None) => return Outcome::NotSignedIn,
        Err(e) => return Outcome::Failed(format!("{e:#}")),
    };
    let credentials = match Store::open(saved.store, &paths.config_dir).load().await {
        Ok(Some(c)) => c,
        Ok(None) => {
            return Outcome::Failed(format!(
                "registration.toml is here but the {} has no credentials; run `porthole login --force`",
                saved.store.name()
            ));
        }
        Err(e) => return Outcome::Retry(format!("can't read the credentials: {e:#}")),
    };
    let Some(base) = server::pick(http, &config.server).await else {
        return Outcome::Retry(format!(
            "Home Assistant doesn't answer at {}",
            config.server
        ));
    };
    let webhook = Webhook {
        webhook_id: credentials.webhook_id,
        secret: credentials.webhook_secret,
    };
    let registration = Registration::for_device(&Device::detect(config.device_name.as_deref()));
    let result = async {
        webhook
            .update_registration(http, &base, &registration)
            .await?;
        webhook.get_config(http, &base).await
    }
    .await;
    match result {
        Ok(ha) => {
            let updated = Saved {
                ha_version: Some(ha.version.clone()),
                app_version: registration.app_version.clone(),
                device_name: registration.device_name.clone(),
                ..saved.clone()
            };
            if updated != saved
                && let Err(e) = updated.save(&paths.config_dir)
            {
                warn!("{e:#}");
            }
            Outcome::Connected(Box::new(Connected {
                base,
                ha,
                webhook,
                tokens: Tokens::new(saved.client_id.clone(), credentials.refresh_token.clone()),
                device_name: saved.device_name.clone(),
            }))
        }
        Err(e) => refused(e),
    }
}

/// What an error from HA while connecting means. A restarting HA answers before `mobile_app` has loaded: 200
/// with an empty body to a webhook it doesn't know yet (it never says that one doesn't exist). So an answer
/// that makes no sense, or any refusal but 410, is worth asking again (at most every 15 minutes): giving up
/// on one left the machine offline until its next wake or login.
fn refused(e: HaError) -> Outcome {
    match e {
        HaError::Gone => Outcome::Gone,
        HaError::Unexpected { .. } | HaError::Status { .. } => Outcome::Retry(e.to_string()),
        e if e.is_transient() => Outcome::Retry(e.to_string()),
        e => Outcome::Failed(e.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backoff_grows_to_fifteen_minutes() {
        let secs: Vec<u64> = (0..8).map(|n| backoff(n).as_secs()).collect();
        assert_eq!(secs, vec![30, 60, 120, 240, 480, 900, 900, 900]);
        assert_eq!(backoff(u32::MAX).as_secs(), 900);
    }

    #[test]
    fn a_starting_home_assistant_is_asked_again() {
        let status = |status| HaError::Status {
            what: "update_registration",
            status,
            body: String::new(),
        };
        let empty = HaError::Unexpected {
            what: "update_registration",
            detail: "EOF while parsing a value".into(),
        };
        for e in [empty, status(404), status(503)] {
            assert!(matches!(refused(e), Outcome::Retry(_)));
        }
        assert!(matches!(refused(HaError::Gone), Outcome::Gone));
    }
}
