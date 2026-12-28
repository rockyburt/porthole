//! The tray: a StatusNotifierItem with a `com.canonical.dbusmenu` menu, served on the agent's own session
//! connection, so it needs no GTK and runs where the agent runs.
//!
//! It shows only where there's a host: GNOME's AppIndicator extension (or KDE) owns
//! `org.kde.StatusNotifierWatcher`, and the item registers with it whenever it appears. Without one,
//! nothing shows and nothing is lost. `[quick] tray = false` turns it off (the agent reads that at start).
//!
//! The menu: HA's state, the favourites (toggles with a tick, scenes, scripts and buttons as plain
//! items), then the quick panel and the window (`porthole-gtk`, when it's installed beside the agent;
//! without it, Open Home Assistant opens the browser), and last About Porthole (the window's About dialog),
//! or without the window a line with Porthole's version. Favourites are fetched as the menu opens
//! (`AboutToShow`), after a press, and when the connection or the list changes. The icon: `icon`.

mod icon;

use crate::quick;
use crate::service::State;
use futures_util::StreamExt;
use porthole_core::quick::{Item, Kind};
use serde::Serialize;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;
use tracing::{info, warn};
use zbus::object_server::SignalEmitter;
use zbus::{OwnedObjectPath, OwnedVariant, Type, Variant, interface};

pub const WATCHER: &str = "org.kde.StatusNotifierWatcher";
const WATCHER_PATH: &str = "/StatusNotifierWatcher";
pub const ITEM_PATH: &str = "/StatusNotifierItem";
pub const MENU_PATH: &str = "/MenuBar";

/// The StatusNotifierItem tooltip: icon name, icon pixmaps, title, text.
type ToolTip = (String, Vec<(i32, i32, Vec<u8>)>, String, String);

const STATUS_ID: i32 = 1;
const PANEL_ID: i32 = 10;
const WINDOW_ID: i32 = 11;
const ABOUT_ID: i32 = 12;
const FIRST_FAVOURITE: i32 = 100;

/// One line of the menu.
#[derive(Debug, Clone, PartialEq)]
pub enum Entry {
    Text { id: i32, label: String },
    Separator { id: i32 },
    Favourite { id: i32, item: Item, enabled: bool },
    Action { id: i32, label: &'static str },
}

impl Entry {
    fn id(&self) -> i32 {
        match self {
            Entry::Text { id, .. }
            | Entry::Separator { id }
            | Entry::Favourite { id, .. }
            | Entry::Action { id, .. } => *id,
        }
    }
}

/// What the menu shows, from the agent's state.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct View {
    /// HA's version, while connected.
    pub connected: Option<String>,
    pub favourites: Vec<Item>,
    /// Why the favourites couldn't be fetched.
    pub error: Option<String>,
    pub has_window: bool,
}

/// What a click on a line does.
#[derive(Debug, Clone, PartialEq)]
pub enum Click {
    Favourite(String),
    Panel,
    Window,
    About,
}

pub fn entries(view: &View) -> Vec<Entry> {
    let status = match &view.connected {
        Some(version) => format!("Home Assistant {version}"),
        None => "Not connected to Home Assistant".to_owned(),
    };
    let mut out = vec![
        Entry::Text {
            id: STATUS_ID,
            label: status,
        },
        Entry::Separator { id: 2 },
    ];
    if let Some(why) = &view.error {
        out.push(Entry::Text {
            id: 3,
            label: why.clone(),
        });
    } else if view.favourites.is_empty() {
        out.push(Entry::Text {
            id: 3,
            label: if view.has_window {
                "No favourites yet: add them in Porthole's settings".to_owned()
            } else {
                "No favourites yet: add them to config.toml ([quick] entities)".to_owned()
            },
        });
    }
    for (n, item) in view.favourites.iter().enumerate() {
        out.push(Entry::Favourite {
            id: FIRST_FAVOURITE + i32::try_from(n).unwrap_or(i32::MAX - FIRST_FAVOURITE),
            enabled: item.available && view.connected.is_some(),
            item: item.clone(),
        });
    }
    out.push(Entry::Separator { id: 4 });
    if view.has_window {
        out.push(Entry::Action {
            id: PANEL_ID,
            label: "Quick panel",
        });
    }
    out.push(Entry::Action {
        id: WINDOW_ID,
        label: "Open Home Assistant",
    });
    out.push(Entry::Separator { id: 5 });
    out.push(if view.has_window {
        Entry::Action {
            id: ABOUT_ID,
            label: "About Porthole",
        }
    } else {
        Entry::Text {
            id: 6,
            label: format!("Porthole {}", porthole_core::VERSION),
        }
    });
    out
}

pub fn click(entries: &[Entry], id: i32) -> Option<Click> {
    match entries.iter().find(|e| e.id() == id)? {
        Entry::Favourite { item, enabled, .. } if *enabled => {
            Some(Click::Favourite(item.entity_id.clone()))
        }
        Entry::Action { id: PANEL_ID, .. } => Some(Click::Panel),
        Entry::Action { id: WINDOW_ID, .. } => Some(Click::Window),
        Entry::Action { id: ABOUT_ID, .. } => Some(Click::About),
        _ => None,
    }
}

/// dbusmenu reads `_` as a mnemonic mark; a name's own underscores are doubled.
fn label(text: &str) -> String {
    text.replace('_', "__")
}

fn v<'a>(value: impl Into<Variant<'a>>) -> OwnedVariant {
    OwnedVariant::try_from(value.into()).expect("plain values hold no file descriptors")
}

/// An entry's dbusmenu properties.
pub fn props(entry: &Entry) -> HashMap<String, OwnedVariant> {
    let mut p = HashMap::new();
    match entry {
        Entry::Text { label: l, .. } => {
            p.insert("label".into(), v(label(l)));
            p.insert("enabled".into(), v(false));
        }
        Entry::Separator { .. } => {
            p.insert("type".into(), v("separator"));
        }
        Entry::Favourite { item, enabled, .. } => {
            p.insert("label".into(), v(label(&item.name)));
            p.insert("enabled".into(), v(*enabled));
            if item.kind == Kind::Toggle {
                p.insert("toggle-type".into(), v("checkmark"));
                let state: i32 = match item.on {
                    Some(true) => 1,
                    Some(false) => 0,
                    None => -1,
                };
                p.insert("toggle-state".into(), v(state));
            }
        }
        Entry::Action { label: l, .. } => {
            p.insert("label".into(), v(*l));
        }
    }
    p
}

/// A dbusmenu node: `(ia{sv}av)`.
#[derive(Debug, Serialize, Type)]
pub struct Layout {
    id: i32,
    props: HashMap<String, OwnedVariant>,
    children: Vec<OwnedVariant>,
}

pub fn layout(entries: &[Entry]) -> Layout {
    let children = entries
        .iter()
        .map(|e| {
            let node = zbus::wire::StructureBuilder::new()
                .add_field(e.id())
                .add_field(props(e))
                .add_field(Vec::<OwnedVariant>::new())
                .build()
                .expect("a menu entry has three fields");
            v(node)
        })
        .collect();
    let mut root = HashMap::new();
    root.insert("children-display".to_owned(), v("submenu"));
    Layout {
        id: 0,
        props: root,
        children,
    }
}

struct Inner {
    conn: zbus::Connection,
    http: reqwest::Client,
    state: State,
    menu: std::sync::Mutex<(u32, Vec<Entry>)>,
}

impl Inner {
    fn entries(&self) -> Vec<Entry> {
        self.menu.lock().map(|m| m.1.clone()).unwrap_or_default()
    }

    /// Fetches the favourites and redraws the menu if anything changed; true when it did.
    async fn refresh(&self) -> bool {
        let connected = self
            .state
            .lock()
            .await
            .connected
            .as_ref()
            .map(|(_, v)| v.clone());
        let (favourites, error) = if connected.is_some() {
            match quick::favourites(&self.http, &self.state).await {
                Ok(f) => (f, None),
                Err(e) => (Vec::new(), Some(e)),
            }
        } else {
            let ids = self.state.lock().await.favourites.clone();
            (porthole_core::quick::favourites(&[], &ids), None)
        };
        let view = View {
            connected,
            favourites,
            error,
            has_window: crate::commands::window_binary().is_some(),
        };
        let new = entries(&view);
        let revision = {
            let Ok(mut menu) = self.menu.lock() else {
                return false;
            };
            if menu.1 == new {
                return false;
            }
            menu.0 = menu.0.wrapping_add(1);
            menu.1 = new;
            menu.0
        };
        let server = self.conn.object_server();
        if let Ok(menu) = server.interface::<_, Menu>(MENU_PATH).await {
            let _ = Menu::layout_updated(menu.signal_emitter(), revision, 0).await;
        }
        if let Ok(item) = server.interface::<_, StatusNotifierItem>(ITEM_PATH).await {
            let _ = StatusNotifierItem::new_tool_tip(item.signal_emitter()).await;
        }
        true
    }

    fn tooltip(&self) -> String {
        match self.entries().first() {
            Some(Entry::Text { label, .. }) => label.clone(),
            _ => String::new(),
        }
    }

    async fn clicked(self: Arc<Self>, id: i32) {
        match click(&self.entries(), id) {
            Some(Click::Favourite(entity)) => {
                if let Err(e) = quick::activate(&self.http, &self.state, &entity).await {
                    warn!("tray: {entity}: {e}");
                }
                // HA answers once the state has changed, so this shows the new one.
                self.refresh().await;
            }
            Some(Click::Panel) => launch(&["--quick"], None),
            Some(Click::About) => launch(&["--about"], None),
            Some(Click::Window) => {
                let base = self
                    .state
                    .lock()
                    .await
                    .connected
                    .as_ref()
                    .map(|(b, _)| b.clone());
                launch(&[], base);
            }
            None => {}
        }
    }
}

/// Starts the window (with `args`), or opens `base` in the browser when the window isn't installed.
fn launch(args: &[&str], base: Option<String>) {
    let mut command = match crate::commands::window_binary() {
        Some(gtk) => {
            let mut c = tokio::process::Command::new(gtk);
            c.args(args);
            c
        }
        None => {
            let Some(base) = base else { return };
            let mut c = tokio::process::Command::new("xdg-open");
            c.arg(base);
            c
        }
    };
    command
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    match command.spawn() {
        // Waited for, so a long-running agent leaves no zombies.
        Ok(mut child) => {
            tokio::spawn(async move {
                let _ = child.wait().await;
            });
        }
        Err(e) => warn!("tray: can't start the window: {e}"),
    }
}

struct StatusNotifierItem {
    inner: Arc<Inner>,
    icon: icon::Icon,
}

#[interface(name = "org.kde.StatusNotifierItem")]
impl StatusNotifierItem {
    #[zbus(property)]
    fn category(&self) -> &str {
        "ApplicationStatus"
    }

    #[zbus(property)]
    fn id(&self) -> &str {
        "porthole"
    }

    #[zbus(property)]
    fn title(&self) -> &str {
        "Porthole"
    }

    #[zbus(property)]
    fn status(&self) -> &str {
        "Active"
    }

    #[zbus(property)]
    fn icon_name(&self) -> &str {
        self.icon.name
    }

    #[zbus(property)]
    fn icon_theme_path(&self) -> &str {
        &self.icon.theme_path
    }

    #[zbus(property)]
    fn icon_pixmap(&self) -> Vec<icon::Pixmap> {
        self.icon.pixmaps.clone()
    }

    #[zbus(property)]
    fn tool_tip(&self) -> ToolTip {
        (
            self.icon.name.to_owned(),
            Vec::new(),
            "Porthole".to_owned(),
            self.inner.tooltip(),
        )
    }

    #[zbus(property)]
    fn item_is_menu(&self) -> bool {
        true
    }

    #[zbus(property)]
    fn menu(&self) -> OwnedObjectPath {
        OwnedObjectPath::try_from(MENU_PATH).expect("a valid object path")
    }

    /// A click where the host doesn't just show the menu: the quick panel.
    fn activate(&self, _x: i32, _y: i32) {
        tokio::spawn(self.inner.clone().clicked(PANEL_ID));
    }

    fn secondary_activate(&self, _x: i32, _y: i32) {}

    fn context_menu(&self, _x: i32, _y: i32) {}

    fn scroll(&self, _delta: i32, _orientation: String) {}

    #[zbus(signal)]
    async fn new_tool_tip(emitter: &SignalEmitter<'_>) -> zbus::Result<()>;
}

struct Menu {
    inner: Arc<Inner>,
}

#[interface(name = "com.canonical.dbusmenu")]
impl Menu {
    #[zbus(property)]
    fn version(&self) -> u32 {
        3
    }

    #[zbus(property)]
    fn text_direction(&self) -> &str {
        "ltr"
    }

    #[zbus(property)]
    fn status(&self) -> &str {
        "normal"
    }

    #[zbus(property)]
    fn icon_theme_path(&self) -> Vec<String> {
        Vec::new()
    }

    /// The whole menu (it's one level), whatever part is asked for.
    fn get_layout(
        &self,
        _parent_id: i32,
        _recursion_depth: i32,
        _property_names: Vec<String>,
    ) -> (u32, Layout) {
        let (revision, entries) = self
            .inner
            .menu
            .lock()
            .map(|m| (m.0, m.1.clone()))
            .unwrap_or_default();
        (revision, layout(&entries))
    }

    fn get_group_properties(
        &self,
        ids: Vec<i32>,
        _property_names: Vec<String>,
    ) -> Vec<(i32, HashMap<String, OwnedVariant>)> {
        self.inner
            .entries()
            .iter()
            .filter(|e| ids.is_empty() || ids.contains(&e.id()))
            .map(|e| (e.id(), props(e)))
            .collect()
    }

    fn get_property(&self, id: i32, name: String) -> zbus::fdo::Result<OwnedVariant> {
        self.inner
            .entries()
            .iter()
            .find(|e| e.id() == id)
            .and_then(|e| props(e).remove(&name))
            .ok_or_else(|| zbus::fdo::Error::InvalidArgs(format!("no {name} on {id}")))
    }

    fn event(&self, id: i32, event_id: String, _data: OwnedVariant, _timestamp: u32) {
        if event_id == "clicked" {
            tokio::spawn(self.inner.clone().clicked(id));
        }
    }

    fn event_group(&self, events: Vec<(i32, String, OwnedVariant, u32)>) -> Vec<i32> {
        for (id, event_id, _, _) in events {
            if event_id == "clicked" {
                tokio::spawn(self.inner.clone().clicked(id));
            }
        }
        Vec::new()
    }

    async fn about_to_show(&self, id: i32) -> bool {
        id == 0 && self.inner.refresh().await
    }

    async fn about_to_show_group(&self, ids: Vec<i32>) -> (Vec<i32>, Vec<i32>) {
        if ids.contains(&0) && self.inner.refresh().await {
            (vec![0], Vec::new())
        } else {
            (Vec::new(), Vec::new())
        }
    }

    #[zbus(signal)]
    async fn layout_updated(
        emitter: &SignalEmitter<'_>,
        revision: u32,
        parent: i32,
    ) -> zbus::Result<()>;
}

async fn register(conn: &zbus::Connection) -> zbus::Result<()> {
    let name = conn
        .unique_name()
        .map(|n| n.to_string())
        .ok_or_else(|| zbus::Error::Failure("no unique name on the bus".into()))?;
    let watcher = zbus::Proxy::new(conn, WATCHER, WATCHER_PATH, WATCHER).await?;
    watcher
        .call::<_, _, ()>("RegisterStatusNotifierItem", &(name,))
        .await
}

/// Serves the tray on `conn` and keeps it registered with whatever watcher appears; runs until aborted.
pub async fn run(conn: zbus::Connection, http: reqwest::Client, state: State) {
    let changed = state.lock().await.changed.clone();
    let inner = Arc::new(Inner {
        conn: conn.clone(),
        http,
        state,
        menu: std::sync::Mutex::new((0, Vec::new())),
    });
    let server = conn.object_server();
    let served = async {
        server
            .at(
                ITEM_PATH,
                StatusNotifierItem {
                    inner: inner.clone(),
                    icon: icon::Icon::install(
                        std::env::var_os("XDG_RUNTIME_DIR")
                            .filter(|d| !d.is_empty())
                            .map(PathBuf::from)
                            .as_deref(),
                    ),
                },
            )
            .await?;
        server
            .at(
                MENU_PATH,
                Menu {
                    inner: inner.clone(),
                },
            )
            .await
    };
    if let Err(e) = served.await {
        warn!("tray: {e}");
        return;
    }
    inner.refresh().await;
    let Ok(dbus) = zbus::fdo::DBusProxy::new(&conn).await else {
        return;
    };
    let Ok(mut owners) = dbus.receive_name_owner_changed().await else {
        return;
    };
    let watcher_present = match zbus::names::BusName::try_from(WATCHER) {
        Ok(name) => dbus.name_has_owner(name).await.unwrap_or(false),
        Err(_) => false,
    };
    if watcher_present {
        match register(&conn).await {
            Ok(()) => info!("tray: shown"),
            Err(e) => warn!("tray: {e}"),
        }
    }
    // Every few minutes too, so states changed elsewhere show without opening the menu.
    let mut every = tokio::time::interval(Duration::from_secs(300));
    every.tick().await;
    loop {
        tokio::select! {
            Some(signal) = owners.next() => {
                let Ok(args) = signal.args() else { continue };
                if args.name().as_str() == WATCHER && args.new_owner().is_some() {
                    match register(&conn).await {
                        Ok(()) => info!("tray: shown"),
                        Err(e) => warn!("tray: {e}"),
                    }
                }
            }
            _ = changed.notified() => { inner.refresh().await; }
            _ = every.tick() => { inner.refresh().await; }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(id: &str, name: &str, kind: Kind, on: Option<bool>, available: bool) -> Item {
        Item {
            entity_id: id.into(),
            name: name.into(),
            kind,
            on,
            available,
        }
    }

    fn view() -> View {
        View {
            connected: Some("2026.11.0".into()),
            favourites: vec![
                item(
                    "light.office",
                    "Office_lamp",
                    Kind::Toggle,
                    Some(true),
                    true,
                ),
                item("scene.movie", "Movie night", Kind::Run, None, true),
                item("switch.gone", "switch.gone", Kind::Toggle, None, false),
            ],
            error: None,
            has_window: true,
        }
    }

    #[test]
    fn menu_lines() {
        let e = entries(&view());
        let ids: Vec<i32> = e.iter().map(Entry::id).collect();
        assert_eq!(ids, vec![1, 2, 100, 101, 102, 4, 10, 11, 5, 12]);
        assert_eq!(
            e[0],
            Entry::Text {
                id: 1,
                label: "Home Assistant 2026.11.0".into()
            }
        );
        assert_eq!(
            click(&e, 100),
            Some(Click::Favourite("light.office".into()))
        );
        assert_eq!(click(&e, 101), Some(Click::Favourite("scene.movie".into())));
        // Unavailable: shown, not pressable.
        assert_eq!(click(&e, 102), None);
        assert_eq!(click(&e, 10), Some(Click::Panel));
        assert_eq!(click(&e, 11), Some(Click::Window));
        assert_eq!(click(&e, 12), Some(Click::About));
        assert_eq!(props(&e[9])["label"], v("About Porthole"));
        assert_eq!(click(&e, 1), None);
        assert_eq!(click(&e, 999), None);
    }

    #[test]
    fn menu_when_offline_or_empty() {
        let mut v = view();
        v.connected = None;
        let e = entries(&v);
        assert_eq!(click(&e, 100), None, "nothing to press while offline");
        v.favourites.clear();
        v.has_window = false;
        let e = entries(&v);
        let ids: Vec<i32> = e.iter().map(Entry::id).collect();
        assert_eq!(
            ids,
            vec![1, 2, 3, 4, 11, 5, 6],
            "no quick panel or About without the window"
        );
        let version = format!("Porthole {}", porthole_core::VERSION);
        assert_eq!(
            e[6],
            Entry::Text {
                id: 6,
                label: version
            }
        );
        assert_eq!(props(&e[6])["enabled"], super::v(false));
        assert_eq!(click(&e, 6), None);
        assert!(matches!(&e[2], Entry::Text { label, .. } if label.contains("config.toml")));
        v.error = Some("Home Assistant didn't answer in time".into());
        assert!(matches!(&entries(&v)[2], Entry::Text { label, .. } if label.contains("in time")));
    }

    #[test]
    fn properties() {
        let e = entries(&view());
        let lamp = props(&e[2]);
        assert_eq!(lamp["label"], v("Office__lamp"));
        assert_eq!(lamp["toggle-type"], v("checkmark"));
        assert_eq!(lamp["toggle-state"], v(1i32));
        assert_eq!(lamp["enabled"], v(true));
        let scene = props(&e[3]);
        assert!(!scene.contains_key("toggle-type"));
        assert_eq!(props(&e[4])["toggle-state"], v(-1i32));
        assert_eq!(props(&e[4])["enabled"], v(false));
        assert_eq!(props(&e[1])["type"], v("separator"));
        assert_eq!(props(&e[0])["enabled"], v(false));
    }

    #[test]
    fn layout_signature() {
        assert_eq!(Layout::SIGNATURE.to_string(), "(ia{sv}av)");
        let l = layout(&entries(&view()));
        assert_eq!(l.children.len(), 10);
        assert_eq!(l.children[0].value_signature().to_string(), "(ia{sv}av)");
    }
}

#[cfg(test)]
mod on_a_bus {
    use super::*;
    use crate::service::Shared;
    use axum::routing::{get, post};
    use axum::{Json, Router};
    use porthole_core::ha::tokens::Tokens;
    use serde_json::{Value, json};
    use std::io::{BufRead, BufReader};
    use std::sync::Mutex;
    use zbus::connection;

    type Log = Arc<Mutex<Vec<String>>>;

    struct Watcher(Log);
    #[interface(name = "org.kde.StatusNotifierWatcher")]
    impl Watcher {
        fn register_status_notifier_item(&self, service: String) {
            self.0.lock().unwrap().push(service);
        }
    }

    /// A fake HA: the token, one lamp, and `light.toggle` flipping it.
    async fn fake_ha(lamp: Arc<Mutex<bool>>, calls: Log) -> String {
        let states = {
            let lamp = lamp.clone();
            move || {
                let on = *lamp.lock().unwrap();
                async move {
                    Json(
                        json!([{"entity_id": "light.office", "state": if on { "on" } else { "off" },
                                 "attributes": {"friendly_name": "Office lamp"}}]),
                    )
                }
            }
        };
        let toggle = move |Json(data): Json<Value>| {
            let mut on = lamp.lock().unwrap();
            *on = !*on;
            calls
                .lock()
                .unwrap()
                .push(format!("light.toggle {}", data["entity_id"]));
            async { Json(json!([])) }
        };
        let app = Router::new()
            .route(
                "/auth/token",
                post(|| async {
                    Json(json!({"access_token": "at", "token_type": "Bearer", "expires_in": 1800}))
                }),
            )
            .route("/api/states", get(states))
            .route("/api/services/light/toggle", post(toggle));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        base
    }

    async fn until(what: &str, mut check: impl AsyncFnMut() -> bool) {
        for _ in 0..100 {
            if check().await {
                return;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("timed out waiting for {what}");
    }

    type Node = (i32, HashMap<String, OwnedVariant>, Vec<OwnedVariant>);

    async fn layout(menu: &zbus::Proxy<'_>) -> Vec<Node> {
        let (_, (_, _, children)): (u32, Node) = menu
            .call("GetLayout", &(0i32, -1i32, Vec::<String>::new()))
            .await
            .unwrap();
        children
            .into_iter()
            .map(|c| Node::try_from(Variant::from(c)).unwrap())
            .collect()
    }

    #[tokio::test]
    async fn registers_and_answers_the_host() {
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

        let lamp = Arc::new(Mutex::new(true));
        let calls: Log = Arc::default();
        let base = fake_ha(lamp.clone(), calls.clone()).await;
        let state: State = Arc::new(tokio::sync::Mutex::new(Shared {
            connected: Some((base, "2026.11.0".into())),
            tokens: Some(Tokens::new("http://127.0.0.1:8768/", "rt")),
            favourites: vec!["light.office".into()],
            ..Default::default()
        }));
        let agent = connection::Builder::address(address.as_str())
            .build()
            .await
            .unwrap();
        let agent_name = agent.unique_name().unwrap().to_string();
        let tray = tokio::spawn(run(agent.clone(), reqwest::Client::new(), state.clone()));

        // The host appears after the agent: the tray registers then.
        let registered: Log = Arc::default();
        let _host = connection::Builder::address(address.as_str())
            .name(WATCHER)
            .serve_at(WATCHER_PATH, Watcher(registered.clone()))
            .build()
            .await
            .unwrap();
        until("registration", async || {
            !registered.lock().unwrap().is_empty()
        })
        .await;
        assert_eq!(registered.lock().unwrap()[0], agent_name);

        let client = connection::Builder::address(address.as_str())
            .build()
            .await
            .unwrap();
        let item = zbus::Proxy::new(
            &client,
            agent_name.as_str(),
            ITEM_PATH,
            "org.kde.StatusNotifierItem",
        )
        .await
        .unwrap();
        let menu_path: OwnedObjectPath = item.get_property("Menu").await.unwrap();
        assert_eq!(menu_path.as_str(), MENU_PATH);
        assert!(item.get_property::<bool>("ItemIsMenu").await.unwrap());
        let name: String = item.get_property("IconName").await.unwrap();
        let theme: String = item.get_property("IconThemePath").await.unwrap();
        let pixmaps: Vec<icon::Pixmap> = item.get_property("IconPixmap").await.unwrap();
        assert!([icon::NAME, icon::FALLBACK].contains(&name.as_str()));
        assert_eq!(theme.is_empty(), name == icon::FALLBACK);
        assert_eq!(
            pixmaps.iter().map(|p| p.0).collect::<Vec<_>>(),
            [16, 22, 24, 32, 48]
        );
        let tip: ToolTip = item.get_property("ToolTip").await.unwrap();
        assert_eq!(tip.3, "Home Assistant 2026.11.0");

        let menu = zbus::Proxy::new(
            &client,
            agent_name.as_str(),
            MENU_PATH,
            "com.canonical.dbusmenu",
        )
        .await
        .unwrap();
        let _: bool = menu.call("AboutToShow", &(0i32,)).await.unwrap();
        let nodes = layout(&menu).await;
        let lamp_node = nodes.iter().find(|n| n.0 == 100).expect("the lamp");
        assert_eq!(lamp_node.1["label"], v("Office lamp"));
        assert_eq!(lamp_node.1["toggle-state"], v(1i32));

        // A click toggles it in HA, and the menu follows.
        let _: () = menu
            .call("Event", &(100i32, "clicked", v(0i32), 0u32))
            .await
            .unwrap();
        until("the toggle", async || !calls.lock().unwrap().is_empty()).await;
        assert_eq!(calls.lock().unwrap()[0], "light.toggle \"light.office\"");
        until("the menu to follow", async || {
            layout(&menu)
                .await
                .iter()
                .any(|n| n.0 == 100 && n.1["toggle-state"] == v(0i32))
        })
        .await;

        // A new list redraws it.
        {
            let mut s = state.lock().await;
            s.favourites.clear();
            s.changed.notify_one();
        }
        until("the empty list", async || {
            layout(&menu).await.iter().all(|n| n.0 != 100)
        })
        .await;

        tray.abort();
        let _ = daemon.kill();
        let _ = daemon.wait();
    }
}
