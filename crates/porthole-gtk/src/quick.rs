//! The quick panel (`porthole-gtk --quick`, the keyboard shortcut, or the tray): a small window with the
//! connection and the favourites, each one switch or one button, then Open Home Assistant and Edit.
//!
//! Everything comes from the agent (`agent::favourites`, `agent::activate`); the panel holds nothing. It
//! reads the states again every few seconds while open and after each press, and closes on Escape or when
//! it loses focus, as a launcher does.

use crate::agent::{self, Item};
use crate::{settings, window};
use adw::prelude::*;
use gtk::glib;
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Duration;

/// How often the states are read again while the panel is open.
const EVERY: Duration = Duration::from_secs(5);

struct Panel {
    window: adw::ApplicationWindow,
    title: adw::WindowTitle,
    stack: gtk::Stack,
    list: gtk::ListBox,
    status: adw::StatusPage,
    toasts: adw::ToastOverlay,
    /// What's shown, so a refresh that changes nothing leaves the rows (and the focus) alone.
    shown: RefCell<Option<Result<Vec<Item>, String>>>,
    /// Set once the panel has had focus; losing it after that closes the panel.
    focused: Cell<bool>,
}

thread_local! {
    static OPEN: RefCell<Option<Rc<Panel>>> = const { RefCell::new(None) };
}

/// Shows the panel, making it if it isn't open.
pub fn present(app: &adw::Application) {
    let panel = OPEN.with(|o| o.borrow().clone()).unwrap_or_else(|| {
        let panel = build(app);
        OPEN.with(|o| *o.borrow_mut() = Some(panel.clone()));
        refresh(&panel);
        let weak = Rc::downgrade(&panel);
        glib::timeout_add_local(EVERY, move || match weak.upgrade() {
            Some(p) => {
                refresh(&p);
                glib::ControlFlow::Continue
            }
            None => glib::ControlFlow::Break,
        });
        panel
    });
    panel.window.present();
}

/// The verb on a run or press item's button.
pub fn verb(kind: &str) -> &'static str {
    match kind {
        "press" => "Press",
        _ => "Run",
    }
}

fn build(app: &adw::Application) -> Rc<Panel> {
    let window = adw::ApplicationWindow::builder()
        .application(app)
        .title("Porthole")
        .default_width(380)
        .default_height(480)
        .build();
    window.add_css_class("porthole-quick");
    let title = adw::WindowTitle::new("Porthole", "");
    let header = adw::HeaderBar::builder().title_widget(&title).build();

    let list = gtk::ListBox::builder()
        .selection_mode(gtk::SelectionMode::None)
        .css_classes(["boxed-list"])
        .valign(gtk::Align::Start)
        .build();
    let scrolled = gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Never)
        .vexpand(true)
        .child(
            &adw::Clamp::builder()
                .maximum_size(480)
                .margin_top(12)
                .margin_bottom(12)
                .margin_start(12)
                .margin_end(12)
                .child(&list)
                .build(),
        )
        .build();
    let status = adw::StatusPage::builder()
        .icon_name("starred-symbolic")
        .build();
    status.add_css_class("compact");
    let stack = gtk::Stack::new();
    stack.add_named(&scrolled, Some("list"));
    stack.add_named(&status, Some("status"));

    let open = gtk::Button::builder()
        .label("Open Home Assistant")
        .css_classes(["suggested-action"])
        .hexpand(true)
        .build();
    let edit = gtk::Button::builder()
        .label("Edit")
        .tooltip_text("Choose the favourites (Porthole's settings)")
        .build();
    let buttons = gtk::Box::builder()
        .spacing(6)
        .margin_top(6)
        .margin_bottom(12)
        .margin_start(12)
        .margin_end(12)
        .build();
    buttons.append(&open);
    buttons.append(&edit);

    let toasts = adw::ToastOverlay::new();
    toasts.set_child(Some(&stack));
    let view = adw::ToolbarView::new();
    view.add_top_bar(&header);
    view.set_content(Some(&toasts));
    view.add_bottom_bar(&buttons);
    window.set_content(Some(&view));

    let panel = Rc::new(Panel {
        window,
        title,
        stack,
        list,
        status,
        toasts,
        shown: RefCell::new(None),
        focused: Cell::new(false),
    });

    let app2 = app.clone();
    let p = Rc::downgrade(&panel);
    open.connect_clicked(move |_| {
        window::present(&app2, None);
        if let Some(p) = p.upgrade() {
            p.window.close();
        }
    });
    let p = Rc::downgrade(&panel);
    edit.connect_clicked(move |_| {
        if let Some(p) = p.upgrade() {
            p.focused.set(false);
            settings::show(&p.window, Some("quick"));
        }
    });

    let keys = gtk::EventControllerKey::new();
    let w = panel.window.downgrade();
    keys.connect_key_pressed(move |_, key, _, _| {
        if key == gtk::gdk::Key::Escape
            && let Some(w) = w.upgrade()
        {
            w.close();
            return glib::Propagation::Stop;
        }
        glib::Propagation::Proceed
    });
    panel.window.add_controller(keys);

    // Like a launcher: gone once you click elsewhere (but not while its own settings are open).
    let p = Rc::downgrade(&panel);
    panel.window.connect_is_active_notify(move |w| {
        let Some(p) = p.upgrade() else { return };
        if w.is_active() {
            p.focused.set(true);
        } else if p.focused.get() && w.visible_dialog().is_none() {
            w.close();
        }
    });
    panel.window.connect_close_request(|_| {
        OPEN.with(|o| *o.borrow_mut() = None);
        glib::Propagation::Proceed
    });
    panel
}

fn refresh(panel: &Rc<Panel>) {
    let panel = panel.clone();
    glib::spawn_future_local(async move {
        let subtitle = match agent::status().await {
            Ok(s) if s["connected"] == true => {
                format!("Home Assistant {}", s["ha_version"].as_str().unwrap_or(""))
            }
            Ok(s) if s["signed_in"] != true => "Not signed in".to_owned(),
            Ok(_) => "Not connected".to_owned(),
            Err(e) => e,
        };
        panel.title.set_subtitle(&subtitle);
        let got = agent::favourites().await;
        if panel.shown.borrow().as_ref() == Some(&got) {
            return;
        }
        show(&panel, &got);
        *panel.shown.borrow_mut() = Some(got);
    });
}

fn show(panel: &Rc<Panel>, got: &Result<Vec<Item>, String>) {
    match got {
        Err(e) => {
            panel.status.set_title("Can't reach Home Assistant");
            panel.status.set_description(Some(e));
            panel.status.set_icon_name(Some("network-offline-symbolic"));
            panel.stack.set_visible_child_name("status");
        }
        Ok(items) if items.is_empty() => {
            panel.status.set_title("No favourites yet");
            panel.status.set_description(Some(
                "Choose lights, switches, scenes and scripts with Edit",
            ));
            panel.status.set_icon_name(Some("starred-symbolic"));
            panel.stack.set_visible_child_name("status");
        }
        Ok(items) => {
            panel.list.remove_all();
            for item in items {
                panel.list.append(&row(panel, item));
            }
            panel.stack.set_visible_child_name("list");
        }
    }
}

fn row(panel: &Rc<Panel>, item: &Item) -> gtk::Widget {
    let subtitle = if item.available { "" } else { "Unavailable" };
    if item.kind == "toggle" {
        let row = adw::SwitchRow::builder()
            .title(glib::markup_escape_text(&item.name))
            .subtitle(subtitle)
            .active(item.on == Some(true))
            .sensitive(item.available)
            .build();
        let p = Rc::downgrade(panel);
        let id = item.entity_id.clone();
        row.connect_active_notify(move |_| {
            if let Some(p) = p.upgrade() {
                press(&p, id.clone(), None);
            }
        });
        row.upcast()
    } else {
        let row = adw::ActionRow::builder()
            .title(glib::markup_escape_text(&item.name))
            .subtitle(subtitle)
            .sensitive(item.available)
            .build();
        let button = gtk::Button::builder()
            .label(verb(&item.kind))
            .valign(gtk::Align::Center)
            .build();
        row.add_suffix(&button);
        row.set_activatable_widget(Some(&button));
        let p = Rc::downgrade(panel);
        let id = item.entity_id.clone();
        let name = item.name.clone();
        button.connect_clicked(move |_| {
            if let Some(p) = p.upgrade() {
                press(&p, id.clone(), Some(name.clone()));
            }
        });
        row.upcast()
    }
}

/// Asks the agent to press `entity_id`; `done` names it in a toast for the ones with no switch to show it.
fn press(panel: &Rc<Panel>, entity_id: String, done: Option<String>) {
    let panel = panel.clone();
    glib::spawn_future_local(async move {
        match agent::activate(entity_id).await {
            Ok(()) => {
                if let Some(name) = done {
                    panel
                        .toasts
                        .add_toast(adw::Toast::new(&format!("{name}: done")));
                }
            }
            Err(e) => panel.toasts.add_toast(adw::Toast::new(&e)),
        }
        // What HA says now (a switch that didn't move goes back).
        *panel.shown.borrow_mut() = None;
        refresh(&panel);
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn verbs() {
        assert_eq!(verb("press"), "Press");
        assert_eq!(verb("run"), "Run");
    }
}
