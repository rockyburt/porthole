//! Whether someone's at the machine: the screen lock and activity.
//!
//! - **Screen locked:** logind's `LockedHint` on this user's graphical session (GNOME Shell sets it), else
//!   GNOME's `org.gnome.ScreenSaver.GetActive` on the session bus.
//! - **Active:** unlocked and used within the last `idle_after` (GNOME: Mutter's `IdleMonitor`, idle time
//!   in ms; elsewhere logind's `IdleHint`).
//!
//! The session is the user's `Display` (logind's `/org/freedesktop/login1/user/self`), as a systemd user
//! service isn't in the session itself. With no graphical session (a server) there are no session sensors.
//! Sleep and shutdown are the agent's, through [`sleep_watch`] and [`inhibit_sleep`].

use crate::bus::{call, prop};
use crate::{Provider, Reading, Reads, Spec, Value};
use std::time::Duration;
use zbus::Connection;
use zbus::OwnedObjectPath;

pub const LOCKED: Spec = Spec::binary("screen_locked", "Screen locked", "mdi:monitor-lock");
pub const ACTIVE: Spec = Spec::binary("active", "Active", "mdi:account-check");
/// `on`, `suspended` or `off`: set by the agent around sleep and shutdown.
pub const POWER: Spec = Spec::sensor("power_state", "Power state", "mdi:power");

const LOGIN1: &str = "org.freedesktop.login1";
const SESSION: &str = "org.freedesktop.login1.Session";

/// Whether the person counts as at the machine.
pub fn active(
    locked: Option<bool>,
    idle_ms: Option<u64>,
    idle_hint: Option<bool>,
    idle_after: Duration,
) -> Option<bool> {
    if locked == Some(true) {
        return Some(false);
    }
    match (idle_ms, idle_hint) {
        (Some(ms), _) => Some(u128::from(ms) < idle_after.as_millis()),
        (None, Some(idle)) => Some(!idle),
        (None, None) => locked.map(|l| !l),
    }
}

pub struct Session {
    system: Option<Connection>,
    session: Option<Connection>,
    idle_after: Duration,
}

impl Session {
    pub fn new(
        system: Option<Connection>,
        session: Option<Connection>,
        idle_after: Duration,
    ) -> Self {
        Self {
            system,
            session,
            idle_after,
        }
    }
}

/// This user's graphical session's object path.
pub async fn display_session(system: &Connection) -> Option<String> {
    let (_, path): (String, OwnedObjectPath) = prop(
        system,
        LOGIN1,
        "/org/freedesktop/login1/user/self",
        "org.freedesktop.login1.User",
        "Display",
    )
    .await?;
    let path = path.as_str();
    (path != "/").then(|| path.to_owned())
}

impl Provider for Session {
    fn name(&self) -> &'static str {
        "session"
    }

    fn read(&mut self) -> Reads<'_> {
        Box::pin(async move {
            let session_path = match &self.system {
                Some(system) => display_session(system).await,
                None => None,
            };
            let (mut locked, mut idle_hint) = (None, None);
            if let (Some(system), Some(path)) = (&self.system, &session_path) {
                locked = prop::<bool>(system, LOGIN1, path, SESSION, "LockedHint").await;
                idle_hint = prop::<bool>(system, LOGIN1, path, SESSION, "IdleHint").await;
            }
            let mut idle_ms = None;
            if let Some(bus) = &self.session {
                if locked.is_none() {
                    locked = call(
                        bus,
                        "org.gnome.ScreenSaver",
                        "/org/gnome/ScreenSaver",
                        "org.gnome.ScreenSaver",
                        "GetActive",
                        &(),
                    )
                    .await;
                }
                idle_ms = call(
                    bus,
                    "org.gnome.Mutter.IdleMonitor",
                    "/org/gnome/Mutter/IdleMonitor/Core",
                    "org.gnome.Mutter.IdleMonitor",
                    "GetIdletime",
                    &(),
                )
                .await;
            }
            // Nobody's desk: no graphical session and nothing on a session bus.
            if session_path.is_none() && locked.is_none() && idle_ms.is_none() {
                return Vec::new();
            }
            let mut out = Vec::new();
            if let Some(l) = locked {
                out.push(Reading::new(LOCKED, Value::Bool(l)));
            }
            if let Some(a) = active(locked, idle_ms, idle_hint, self.idle_after) {
                let mut reading = Reading::new(ACTIVE, Value::Bool(a));
                if let Some(ms) = idle_ms {
                    reading = reading.with("idle_seconds", ms / 1000);
                }
                out.push(reading);
            }
            out
        })
    }
}

/// logind's `PrepareForSleep` (true going to sleep, false waking) and `PrepareForShutdown` (true).
pub async fn sleep_watch(
    system: &Connection,
) -> zbus::Result<(
    zbus::proxy::SignalStream<'static>,
    zbus::proxy::SignalStream<'static>,
)> {
    let manager = zbus::Proxy::new(
        system,
        LOGIN1,
        "/org/freedesktop/login1",
        "org.freedesktop.login1.Manager",
    )
    .await?;
    let sleep = manager.receive_signal("PrepareForSleep").await?;
    let shutdown = manager.receive_signal("PrepareForShutdown").await?;
    Ok((sleep, shutdown))
}

/// A delay lock on sleep and shutdown, so the last state reaches HA first. Dropping the fd releases it;
/// logind waits at most `InhibitDelayMaxSec` (5 s by default) anyway.
pub async fn inhibit_sleep(system: &Connection) -> Option<zbus::OwnedFd> {
    call(
        system,
        LOGIN1,
        "/org/freedesktop/login1",
        "org.freedesktop.login1.Manager",
        "Inhibit",
        &(
            "sleep:shutdown",
            "Porthole",
            "Telling Home Assistant",
            "delay",
        ),
    )
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    const FIVE_MIN: Duration = Duration::from_secs(300);

    #[test]
    fn activity() {
        assert_eq!(
            active(Some(true), Some(0), None, FIVE_MIN),
            Some(false),
            "locked is never active"
        );
        assert_eq!(active(Some(false), Some(1_000), None, FIVE_MIN), Some(true));
        assert_eq!(
            active(Some(false), Some(301_000), None, FIVE_MIN),
            Some(false)
        );
        assert_eq!(active(Some(false), None, Some(true), FIVE_MIN), Some(false));
        assert_eq!(active(None, None, Some(false), FIVE_MIN), Some(true));
        assert_eq!(active(Some(false), None, None, FIVE_MIN), Some(true));
        assert_eq!(active(None, None, None, FIVE_MIN), None);
    }
}
