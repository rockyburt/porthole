//! The window: a header bar (back, home, the page `[window]` in config.toml names, the menu), HA's frontend
//! in a WebView, and a status page when the agent isn't ready (not running, not signed in, not connected).
//!
//! - The WebView keeps its own cookies and storage in `~/.local/share/porthole/web` (HA's frontend settings,
//!   not credentials: those come from the agent each time, through the bridge).
//! - It stays on HA's address: any other link, or a new window, opens in the default browser.
//! - The bridge's three script message handlers answer the frontend (`bridge`).

use crate::{agent, bridge, settings};
use adw::prelude::*;
use gtk::{gio, glib};
use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;
use webkit6::prelude::*;

pub struct Inner {
    pub window: adw::ApplicationWindow,
    web: webkit6::WebView,
    stack: gtk::Stack,
    status: adw::StatusPage,
    title: adw::WindowTitle,
    toasts: adw::ToastOverlay,
    /// The button for `[window] page`, hidden without one.
    page_button: gtk::Button,
    /// Its path, from the agent.
    page: RefCell<Option<String>>,
    /// HA's address, from the agent.
    base: RefCell<Option<String>>,
    /// Where to go once connected (a link the window was opened with).
    pending: RefCell<Option<String>>,
}

thread_local! {
    static OPEN: RefCell<Option<Rc<Inner>>> = const { RefCell::new(None) };
}

/// Shows the window (making it the first time), going to `target` if it's a link to HA.
pub fn present(app: &adw::Application, target: Option<String>) {
    let inner = OPEN.with(|o| o.borrow().clone()).unwrap_or_else(|| {
        let inner = build(app);
        OPEN.with(|o| *o.borrow_mut() = Some(inner.clone()));
        connect(&inner);
        inner
    });
    if let Some(t) = target {
        inner.go(&t);
    }
    inner.window.present();
}

/// The window, opened if it isn't, with the About dialog over it (the tray's About Porthole).
pub fn about(app: &adw::Application) {
    present(app, None);
    if let Some(inner) = OPEN.with(|o| o.borrow().clone()) {
        about_dialog(&inner.window);
    }
}

fn about_dialog(parent: &adw::ApplicationWindow) {
    adw::AboutDialog::builder()
        .application_name("Porthole")
        .application_icon(crate::APP_ID)
        .version(crate::VERSION)
        .comments("Home Assistant for this computer")
        .website("https://github.com/rockyburt/porthole")
        .build()
        .present(Some(parent));
}

fn data_dirs() -> (Option<PathBuf>, Option<PathBuf>) {
    let home = std::env::var_os("HOME").map(PathBuf::from);
    let env = |k: &str| {
        std::env::var_os(k)
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
    };
    let data = env("XDG_DATA_HOME")
        .or_else(|| home.as_ref().map(|h| h.join(".local/share")))
        .map(|d| d.join("porthole/web"));
    let cache = env("XDG_CACHE_HOME")
        .or_else(|| home.as_ref().map(|h| h.join(".cache")))
        .map(|d| d.join("porthole/web"));
    (data, cache)
}

fn button(icon: &str, tooltip: &str, action: &str) -> gtk::Button {
    gtk::Button::builder()
        .icon_name(icon)
        .tooltip_text(tooltip)
        .action_name(action)
        .build()
}

fn build(app: &adw::Application) -> Rc<Inner> {
    let (data, cache) = data_dirs();
    let session = webkit6::NetworkSession::new(
        data.as_deref().and_then(|p| p.to_str()),
        cache.as_deref().and_then(|p| p.to_str()),
    );
    let content = webkit6::UserContentManager::new();
    for name in ["getExternalAuth", "revokeExternalAuth", "externalBus"] {
        content.register_script_message_handler(name, None);
    }
    let web = webkit6::WebView::builder()
        .network_session(&session)
        .user_content_manager(&content)
        .build();
    web.set_vexpand(true);

    let title = adw::WindowTitle::new("Porthole", "");
    let header = adw::HeaderBar::builder().title_widget(&title).build();
    header.pack_start(&button("go-previous-symbolic", "Back", "win.back"));
    header.pack_start(&button("go-home-symbolic", "Home", "win.home"));
    let page_button = button("view-grid-symbolic", "", "win.page");
    page_button.set_visible(false);
    header.pack_start(&page_button);
    let menu = gio::Menu::new();
    menu.append(Some("Reload"), Some("win.reload"));
    menu.append(Some("Settings"), Some("win.settings"));
    menu.append(Some("About Porthole"), Some("win.about"));
    menu.append(Some("Quit"), Some("app.quit"));
    header.pack_end(
        &gtk::MenuButton::builder()
            .icon_name("open-menu-symbolic")
            .menu_model(&menu)
            .build(),
    );

    let retry = gtk::Button::builder()
        .label("Try again")
        .halign(gtk::Align::Center)
        .css_classes(["pill", "suggested-action"])
        .build();
    retry.set_action_name(Some("win.retry"));
    let status = adw::StatusPage::builder()
        .icon_name("network-offline-symbolic")
        .title("Connecting…")
        .child(&retry)
        .build();
    let stack = gtk::Stack::new();
    stack.add_named(&status, Some("status"));
    stack.add_named(&web, Some("web"));
    stack.set_visible_child_name("status");

    let toasts = adw::ToastOverlay::new();
    toasts.set_child(Some(&stack));
    let view = adw::ToolbarView::new();
    view.add_top_bar(&header);
    view.set_content(Some(&toasts));
    let window = adw::ApplicationWindow::builder()
        .application(app)
        .title("Porthole")
        .default_width(1200)
        .default_height(820)
        .content(&view)
        .build();

    let inner = Rc::new(Inner {
        window,
        web,
        stack,
        status,
        title,
        toasts,
        page_button,
        page: RefCell::new(None),
        base: RefCell::new(None),
        pending: RefCell::new(None),
    });
    actions(&inner);
    handlers(&inner, &content);
    inner.window.connect_close_request(|_| {
        OPEN.with(|o| *o.borrow_mut() = None);
        glib::Propagation::Proceed
    });
    inner
}

impl Inner {
    fn base(&self) -> Option<String> {
        self.base.borrow().clone()
    }

    fn toast(&self, text: &str) {
        self.toasts.add_toast(adw::Toast::new(text));
    }

    fn show_status(&self, title: &str, description: &str) {
        self.status.set_title(title);
        self.status.set_description(Some(description));
        self.stack.set_visible_child_name("status");
    }

    /// Shows the button for the agent's `page`, or hides it when there's none.
    fn set_page(&self, status: &serde_json::Value) {
        let page = status["page"].as_str().map(str::to_owned);
        self.page_button.set_visible(page.is_some());
        self.page_button
            .set_tooltip_text(status["page_name"].as_str());
        *self.page.borrow_mut() = page;
    }

    /// Goes to a link on HA, or a path, once connected.
    fn go(&self, target: &str) {
        let Some(base) = self.base() else {
            *self.pending.borrow_mut() = Some(target.to_owned());
            return;
        };
        let url = if target.starts_with('/') {
            bridge::start_url(&base, Some(target))
        } else if bridge::same_origin(&base, target) {
            target.to_owned()
        } else {
            open_outside(&self.window, target);
            return;
        };
        self.web.load_uri(&url);
    }

    fn js(&self, script: String) {
        self.web
            .evaluate_javascript(&script, None, None, None::<&gio::Cancellable>, |r| {
                if let Err(e) = r {
                    eprintln!("porthole-gtk: a reply to the page failed: {e}");
                }
            });
    }
}

/// Opens a link in the default browser.
fn open_outside(window: &adw::ApplicationWindow, uri: &str) {
    if uri.starts_with("https://") || uri.starts_with("http://") {
        gtk::UriLauncher::new(uri).launch(Some(window), None::<&gio::Cancellable>, |_| {});
    }
}

/// Asks the agent for HA's address and loads the frontend, or says what's missing.
fn connect(inner: &Rc<Inner>) {
    inner.show_status("Connecting…", "Asking Porthole's agent for Home Assistant.");
    let inner = inner.clone();
    glib::spawn_future_local(async move {
        match agent::status().await {
            Err(e) if e == agent::NOT_RUNNING => inner.show_status(
                agent::NOT_RUNNING,
                "Start it with: systemctl --user start porthole",
            ),
            Err(e) => inner.show_status("Porthole's agent didn't answer", &e),
            Ok(s) if s["signed_in"] != true => inner.show_status(
                "Not signed in",
                "Sign this computer in to Home Assistant in a terminal: porthole login",
            ),
            Ok(s) if s["connected"] != true => inner.show_status(
                "Not connected to Home Assistant",
                "The agent is signed in but can't reach Home Assistant right now. It keeps trying.",
            ),
            Ok(s) => {
                let base = s["server"].as_str().unwrap_or_default().to_owned();
                *inner.base.borrow_mut() = Some(base.clone());
                inner.set_page(&s);
                let target = inner.pending.borrow_mut().take();
                inner.stack.set_visible_child_name("web");
                match target {
                    Some(t) => inner.go(&t),
                    None => inner.web.load_uri(&bridge::start_url(&base, None)),
                }
            }
        }
    });
}

/// A window action's body.
type Action = dyn Fn(&Rc<Inner>);

fn actions(inner: &Rc<Inner>) {
    let add = |name: &str, f: Box<Action>| {
        let action = gio::SimpleAction::new(name, None);
        let i = inner.clone();
        action.connect_activate(move |_, _| f(&i));
        inner.window.add_action(&action);
    };
    add("back", Box::new(|i| i.web.go_back()));
    add("reload", Box::new(|i| i.web.reload()));
    add("home", Box::new(|i| i.go("/")));
    add(
        "page",
        Box::new(|i| {
            let page = i.page.borrow().clone();
            if let Some(page) = page {
                i.go(&page);
            }
        }),
    );
    add("retry", Box::new(connect));
    add("settings", Box::new(|i| settings::show(&i.window, None)));
    add("about", Box::new(|i| about_dialog(&i.window)));
}

fn handlers(inner: &Rc<Inner>, content: &webkit6::UserContentManager) {
    // getExternalAuth: a token from the agent.
    let i = inner.clone();
    content.connect_script_message_received(Some("getExternalAuth"), move |_, value| {
        let message: serde_json::Value =
            serde_json::from_str(&value.to_json(0).unwrap_or_default()).unwrap_or_default();
        let Some(callback) = bridge::callback(&message).map(str::to_owned) else {
            return;
        };
        let i = i.clone();
        glib::spawn_future_local(async move {
            match agent::access_token().await {
                Ok((_, token, expires)) => {
                    i.js(bridge::token_reply(&callback, Ok((&token, expires))))
                }
                Err(e) => {
                    i.js(bridge::token_reply(&callback, Err(&e)));
                    i.show_status("Home Assistant didn't sign the window in", &e);
                }
            }
        });
    });
    // revokeExternalAuth: HA's Log out. The machine stays signed in; say how to sign it out.
    let i = inner.clone();
    content.connect_script_message_received(Some("revokeExternalAuth"), move |_, value| {
        let message: serde_json::Value =
            serde_json::from_str(&value.to_json(0).unwrap_or_default()).unwrap_or_default();
        if let Some(callback) = bridge::callback(&message) {
            i.js(bridge::revoke_reply(callback));
        }
        i.show_status(
            "This computer is still signed in",
            "The window only shows Home Assistant. To sign the computer out, run: porthole logout",
        );
    });
    // externalBus: config/get and friends.
    let i = inner.clone();
    content.connect_script_message_received(Some("externalBus"), move |_, value| {
        let message: serde_json::Value =
            serde_json::from_str(&value.to_json(0).unwrap_or_default()).unwrap_or_default();
        match bridge::bus(&message, crate::VERSION) {
            bridge::Bus::Reply(js) => i.js(js),
            bridge::Bus::ShowSettings => settings::show(&i.window, None),
            bridge::Bus::Ignore => {}
        }
    });

    // Stay on HA: other links and new windows open in the browser.
    let i = inner.clone();
    inner.web.connect_decide_policy(move |_, decision, kind| {
        let Some(nav) = decision.downcast_ref::<webkit6::NavigationPolicyDecision>() else {
            return false;
        };
        let Some(uri) = nav
            .navigation_action()
            .and_then(|a| a.request())
            .and_then(|r| r.uri())
        else {
            return false;
        };
        let inside = i.base().is_some_and(|b| bridge::same_origin(&b, &uri));
        if kind == webkit6::PolicyDecisionType::NewWindowAction || !inside {
            decision.ignore();
            open_outside(&i.window, &uri);
            return true;
        }
        false
    });
    // The page's title as the subtitle.
    let i = inner.clone();
    inner.web.connect_title_notify(move |web| {
        i.title
            .set_subtitle(&web.title().map(|t| t.to_string()).unwrap_or_default());
    });
    // A crashed page comes back.
    let i = inner.clone();
    inner.web.connect_web_process_terminated(move |web, _| {
        i.toast("The page stopped; reloading");
        web.reload();
    });
    // A page that can't load (offline, HA restarting): say so, keep a retry.
    let i = inner.clone();
    inner.web.connect_load_failed(move |_, _, uri, error| {
        if error.matches(webkit6::NetworkError::Cancelled) {
            return false;
        }
        i.show_status("Home Assistant didn't load", &format!("{uri}: {error}"));
        true
    });
}
