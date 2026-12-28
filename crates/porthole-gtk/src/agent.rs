//! Talking to the agent (`porthole run`) on the session bus: its status, an access token, its sensors, and
//! the quick panel's favourites.
//!
//! zbus runs on a small tokio runtime of its own; GTK's main loop awaits the results.

use serde_json::Value;
use std::sync::OnceLock;

const NAME: &str = "com.burtsresidence.Porthole.Agent";
const PATH: &str = "/com/burtsresidence/Porthole";
const IFACE: &str = "com.burtsresidence.Porthole1";

fn runtime() -> &'static tokio::runtime::Runtime {
    static RUNTIME: OnceLock<tokio::runtime::Runtime> = OnceLock::new();
    RUNTIME.get_or_init(|| {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .expect("a tokio runtime for D-Bus (only fails when the system is out of threads)")
    })
}

/// What a call says when nothing owns the agent's name.
pub const NOT_RUNNING: &str = "Porthole's agent isn't running";

async fn call<B, R>(method: &'static str, body: B) -> Result<R, String>
where
    B: serde::Serialize + zbus::wire::DynamicType + Send + Sync + 'static,
    R: for<'d> zbus::zvariant::DynamicDeserialize<'d> + Send + 'static,
{
    let task = runtime().spawn(async move {
        let conn = zbus::Connection::session()
            .await
            .map_err(|e| format!("no session bus: {e}"))?;
        let proxy = zbus::Proxy::new(&conn, NAME, PATH, IFACE)
            .await
            .map_err(|e| e.to_string())?;
        proxy
            .call::<_, B, R>(method, &body)
            .await
            .map_err(|e| match e {
                zbus::Error::FDO(f) if matches!(*f, zbus::fdo::Error::ServiceUnknown(_)) => {
                    NOT_RUNNING.to_owned()
                }
                zbus::Error::MethodError(name, _, _)
                    if name.as_str().ends_with("ServiceUnknown") =>
                {
                    NOT_RUNNING.to_owned()
                }
                zbus::Error::MethodError(_, Some(msg), _) => msg,
                other => other.to_string(),
            })
    });
    task.await.map_err(|e| e.to_string())?
}

/// `Status()`, parsed.
pub async fn status() -> Result<Value, String> {
    let text: String = call("Status", ()).await?;
    serde_json::from_str(&text).map_err(|e| e.to_string())
}

/// `AccessToken()`: HA's address, a token and its lifetime in seconds.
pub async fn access_token() -> Result<(String, String, u32), String> {
    call("AccessToken", ()).await
}

/// `Sensors()`, parsed.
pub async fn sensors() -> Result<Vec<Value>, String> {
    let text: String = call("Sensors", ()).await?;
    serde_json::from_str(&text).map_err(|e| e.to_string())
}

/// A favourite as the agent describes it (`porthole_core::quick::Item`).
#[derive(Debug, Clone, PartialEq, serde::Deserialize)]
pub struct Item {
    pub entity_id: String,
    pub name: String,
    /// `toggle`, `run` or `press`.
    pub kind: String,
    pub on: Option<bool>,
    pub available: bool,
}

async fn items(method: &'static str) -> Result<Vec<Item>, String> {
    let text: String = call(method, ()).await?;
    serde_json::from_str(&text).map_err(|e| e.to_string())
}

/// `Favourites()`: the favourites, with their states now.
pub async fn favourites() -> Result<Vec<Item>, String> {
    items("Favourites").await
}

/// `Choices()`: everything in HA that could be a favourite.
pub async fn choices() -> Result<Vec<Item>, String> {
    items("Choices").await
}

/// `Activate(entity_id)`: toggles, runs or presses it.
pub async fn activate(entity_id: String) -> Result<(), String> {
    call("Activate", (entity_id,)).await
}

/// `SetFavourites(list)`: saves the list in config.toml.
pub async fn set_favourites(list: Vec<String>) -> Result<(), String> {
    call("SetFavourites", (list,)).await
}
