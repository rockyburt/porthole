//! `porthole-gtk`: Porthole's optional window. Home Assistant's own frontend in a WebKitGTK view, signed in
//! through the agent (no second login), with Porthole's settings. Everything HA-facing stays in the agent;
//! this only shows it, and asks the agent over D-Bus (`agent`).
//!
//! One window per desktop session (GApplication `com.burtsresidence.Porthole`): starting it again, or
//! opening a link to HA with it (`porthole-gtk https://ha.../lovelace/0`, which the agent does for
//! notification clicks), brings the open window there. `porthole-gtk --quick` opens the quick panel instead
//! (`quick`), in the running instance when there is one: the keyboard shortcut and the tray start it so.
//! `porthole-gtk --about` (the tray's About Porthole) shows the window with its About dialog, the same way.

mod agent;
mod autostart;
mod bridge;
mod quick;
mod settings;
mod shortcut;
mod window;

use adw::prelude::*;
use gtk::{gio, glib};
use std::cell::Cell;

pub const APP_ID: &str = "com.burtsresidence.Porthole";
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

fn main() -> glib::ExitCode {
    let app = adw::Application::builder()
        .application_id(APP_ID)
        .flags(gio::ApplicationFlags::HANDLES_OPEN)
        .build();
    // `--quick` (the panel) and `--about` (the window with its About dialog, from the tray): sent to the
    // running instance as that action when there is one; otherwise this one starts with it.
    app.add_main_option(
        "quick",
        glib::Char::from(b'q'),
        glib::OptionFlags::NONE,
        glib::OptionArg::None,
        "Open the quick panel",
        None,
    );
    app.add_main_option(
        "about",
        glib::Char::from(b'a'),
        glib::OptionFlags::NONE,
        glib::OptionArg::None,
        "Show Porthole's version and details",
        None,
    );
    let first: std::rc::Rc<Cell<Option<&'static str>>> = std::rc::Rc::default();
    let f = first.clone();
    app.connect_handle_local_options(move |app, options| {
        use std::ops::ControlFlow;
        let Some(action) = ["quick", "about"].into_iter().find(|a| options.contains(a)) else {
            return ControlFlow::Continue(());
        };
        if let Err(e) = app.register(None::<&gio::Cancellable>) {
            eprintln!("porthole-gtk: {e}");
            return ControlFlow::Break(glib::ExitCode::FAILURE);
        }
        if app.is_remote() {
            app.activate_action(action, None);
            return ControlFlow::Break(glib::ExitCode::SUCCESS);
        }
        f.set(Some(action));
        ControlFlow::Continue(())
    });
    app.connect_activate(move |app| match first.take() {
        Some("quick") => quick::present(app),
        Some("about") => window::about(app),
        _ => window::present(app, None),
    });
    app.connect_open(|app, files, _| {
        let target = files.first().map(|f| f.uri().to_string());
        window::present(app, target);
    });
    app.set_accels_for_action("win.reload", &["<Control>r", "F5"]);
    app.set_accels_for_action("win.back", &["<Alt>Left"]);
    app.set_accels_for_action("win.settings", &["<Control>comma"]);
    app.set_accels_for_action("window.close", &["<Control>w"]);
    let quit = gio::ActionEntry::builder("quit")
        .activate(|app: &adw::Application, _, _| app.quit())
        .build();
    let quick = gio::ActionEntry::builder("quick")
        .activate(|app: &adw::Application, _, _| quick::present(app))
        .build();
    let about = gio::ActionEntry::builder("about")
        .activate(|app: &adw::Application, _, _| window::about(app))
        .build();
    app.add_action_entries([quit, quick, about]);
    app.set_accels_for_action("app.quit", &["<Control>q"]);
    app.run()
}
