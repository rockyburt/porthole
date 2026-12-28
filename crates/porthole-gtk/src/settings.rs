//! Porthole's settings (from the window's menu, "App configuration" in HA's own menu, or the quick panel's
//! Edit): what the agent says about the connection, whether the window opens at login, the quick panel's
//! favourites and keyboard shortcut, and the sensors it sends.

use crate::agent::{self, Item};
use crate::{autostart, shortcut};
use adw::prelude::*;
use gtk::glib;
use serde_json::Value;
use std::cell::RefCell;
use std::rc::Rc;

/// The most choices listed at once; the search narrows them.
const SHOWN_CHOICES: usize = 40;

fn row(title: &str, value: &str) -> adw::ActionRow {
    let row = adw::ActionRow::builder()
        .title(title)
        .subtitle(value)
        .subtitle_selectable(true)
        .build();
    row.add_css_class("property");
    row
}

fn text(v: &Value) -> String {
    v.as_str().map(str::to_owned).unwrap_or_else(|| "—".into())
}

/// Shows the settings, on `page` (`"quick"`) or the first.
pub fn show(parent: &adw::ApplicationWindow, page: Option<&str>) {
    let dialog = adw::PreferencesDialog::new();
    dialog.set_title("Porthole");
    dialog.set_content_width(640);
    dialog.set_content_height(620);

    let general = adw::PreferencesPage::builder()
        .title("General")
        .icon_name("preferences-system-symbolic")
        .build();
    let ha = adw::PreferencesGroup::builder()
        .title("Home Assistant")
        .build();
    general.add(&ha);
    let window_group = adw::PreferencesGroup::builder().title("Window").build();
    let at_login = adw::SwitchRow::builder()
        .title("Open at login")
        .subtitle("The agent runs either way; this opens the window too")
        .build();
    if let Some(home) = autostart::config_home() {
        at_login.set_active(autostart::enabled(&home));
        at_login.connect_active_notify(move |row| {
            let exe = std::env::current_exe().unwrap_or_else(|_| "porthole-gtk".into());
            if let Err(e) = autostart::set(&home, row.is_active(), &exe) {
                eprintln!("porthole-gtk: open at login: {e}");
            }
        });
    } else {
        at_login.set_sensitive(false);
    }
    window_group.add(&at_login);
    general.add(&window_group);
    dialog.add(&general);
    dialog.add(&quick_page(&dialog));

    let sensors_page = adw::PreferencesPage::builder()
        .title("Sensors")
        .icon_name("utilities-system-monitor-symbolic")
        .build();
    let sensors = adw::PreferencesGroup::builder()
        .title("Sent to Home Assistant")
        .description("Turn one off in Home Assistant, or in config.toml ([sensors] disabled)")
        .build();
    sensors_page.add(&sensors);
    dialog.add(&sensors_page);

    glib::spawn_future_local(async move {
        match agent::status().await {
            Ok(s) => {
                ha.add(&row("This computer", &text(&s["device_name"])));
                ha.add(&row("Notifications", &text(&s["notify_service"])));
                ha.add(&row("Address", &text(&s["server"])));
                ha.add(&row("Home Assistant", &text(&s["ha_version"])));
                ha.add(&row("Porthole", &text(&s["version"])));
            }
            Err(e) => ha.add(&row("Porthole's agent", &e)),
        }
        match agent::sensors().await {
            Ok(list) if !list.is_empty() => {
                for s in list {
                    let unit = s["unit"]
                        .as_str()
                        .map(|u| format!(" {u}"))
                        .unwrap_or_default();
                    let r = adw::ActionRow::builder()
                        .title(text(&s["name"]))
                        .subtitle(text(&s["id"]))
                        .build();
                    r.add_suffix(&gtk::Label::new(Some(&format!(
                        "{}{unit}",
                        text(&s["state"])
                    ))));
                    sensors.add(&r);
                }
            }
            Ok(_) => sensors.add(&row(
                "None yet",
                "The agent sends its first round once connected",
            )),
            Err(e) => sensors.add(&row("Porthole's agent", &e)),
        }
    });
    if let Some(page) = page {
        dialog.set_visible_page_name(page);
    }
    dialog.present(Some(parent));
}

/// Choices matching `search` (name or entity id, any case) that aren't favourites yet.
pub fn matching<'a>(choices: &'a [Item], favourites: &[String], search: &str) -> Vec<&'a Item> {
    let search = search.trim().to_lowercase();
    choices
        .iter()
        .filter(|c| !favourites.contains(&c.entity_id))
        .filter(|c| {
            search.is_empty()
                || c.name.to_lowercase().contains(&search)
                || c.entity_id.contains(&search)
        })
        .take(SHOWN_CHOICES)
        .collect()
}

/// `list` with the entry at `from` moved by `by` (-1 up, 1 down), when there's room.
pub fn moved(list: &[String], from: usize, by: isize) -> Vec<String> {
    let mut out = list.to_vec();
    if let Some(to) = from.checked_add_signed(by)
        && from < out.len()
        && to < out.len()
    {
        out.swap(from, to);
    }
    out
}

struct Favourites {
    /// Weak: the page keeps this alive (until it's destroyed), and the dialog holds the page.
    dialog: glib::WeakRef<adw::PreferencesDialog>,
    list: gtk::ListBox,
    choices_list: gtk::ListBox,
    search: gtk::SearchEntry,
    ids: RefCell<Vec<String>>,
    choices: RefCell<Vec<Item>>,
    names: RefCell<std::collections::HashMap<String, String>>,
}

impl Favourites {
    fn toast(&self, text: &str) {
        if let Some(d) = self.dialog.upgrade() {
            d.add_toast(adw::Toast::new(text));
        }
    }
}

fn icon_button(icon: &str, tooltip: &str) -> gtk::Button {
    gtk::Button::builder()
        .icon_name(icon)
        .tooltip_text(tooltip)
        .valign(gtk::Align::Center)
        .css_classes(["flat"])
        .build()
}

fn quick_page(dialog: &adw::PreferencesDialog) -> adw::PreferencesPage {
    let page = adw::PreferencesPage::builder()
        .title("Quick panel")
        .name("quick")
        .icon_name("starred-symbolic")
        .build();

    let favourites = adw::PreferencesGroup::builder()
        .title("Favourites")
        .description("In the quick panel and the tray, in this order")
        .build();
    let list = gtk::ListBox::builder()
        .selection_mode(gtk::SelectionMode::None)
        .css_classes(["boxed-list"])
        .build();
    favourites.add(&list);
    page.add(&favourites);

    let add = adw::PreferencesGroup::builder()
        .title("Add")
        .description("Lights, switches, fans, scenes, scripts and buttons (not locks or covers)")
        .build();
    let search = gtk::SearchEntry::builder()
        .placeholder_text("Search Home Assistant")
        .margin_bottom(6)
        .build();
    let choices_list = gtk::ListBox::builder()
        .selection_mode(gtk::SelectionMode::None)
        .css_classes(["boxed-list"])
        .build();
    let add_box = gtk::Box::new(gtk::Orientation::Vertical, 0);
    add_box.append(&search);
    add_box.append(&choices_list);
    add.add(&add_box);
    page.add(&add);

    let keys = adw::PreferencesGroup::builder()
        .title("Keyboard shortcut")
        .build();
    let shortcut_row = adw::SwitchRow::builder()
        .title(format!("{} opens the quick panel", shortcut::KEYS_SHOWN))
        .subtitle("A GNOME custom shortcut: change the keys in Settings › Keyboard")
        .build();
    match shortcut::enabled() {
        Some(on) => {
            shortcut_row.set_active(on);
            let d = dialog.downgrade();
            shortcut_row.connect_active_notify(move |row| {
                let exe = std::env::current_exe().unwrap_or_else(|_| "porthole-gtk".into());
                if let Err(e) = shortcut::set(row.is_active(), &exe)
                    && let Some(d) = d.upgrade()
                {
                    d.add_toast(adw::Toast::new(&e));
                }
            });
        }
        None => {
            shortcut_row.set_sensitive(false);
            shortcut_row.set_subtitle("Needs GNOME's keyboard settings");
        }
    }
    keys.add(&shortcut_row);
    page.add(&keys);

    let f = Rc::new(Favourites {
        dialog: dialog.downgrade(),
        list,
        choices_list,
        search,
        ids: RefCell::default(),
        choices: RefCell::default(),
        names: RefCell::default(),
    });
    // The buttons hold this weakly; the page holds it for as long as it's shown.
    let keep = f.clone();
    page.connect_destroy(move |_| {
        let _ = &keep;
    });
    let weak = Rc::downgrade(&f);
    f.search.connect_search_changed(move |_| {
        if let Some(f) = weak.upgrade() {
            show_choices(&f);
        }
    });
    let f2 = f.clone();
    glib::spawn_future_local(async move {
        match agent::favourites().await {
            Ok(items) => {
                let mut names = f2.names.borrow_mut();
                for i in &items {
                    names.insert(i.entity_id.clone(), i.name.clone());
                }
                *f2.ids.borrow_mut() = items.into_iter().map(|i| i.entity_id).collect();
            }
            Err(e) => f2.toast(&e),
        }
        show_favourites(&f2);
        match agent::choices().await {
            Ok(items) => {
                let mut names = f2.names.borrow_mut();
                for i in &items {
                    names.insert(i.entity_id.clone(), i.name.clone());
                }
                *f2.choices.borrow_mut() = items;
            }
            Err(e) => f2.search.set_placeholder_text(Some(&e)),
        }
        show_choices(&f2);
    });
    page
}

fn show_favourites(f: &Rc<Favourites>) {
    f.list.remove_all();
    let ids = f.ids.borrow().clone();
    if ids.is_empty() {
        f.list.append(
            &adw::ActionRow::builder()
                .title("None yet")
                .subtitle("Add some below")
                .build(),
        );
    }
    let last = ids.len().saturating_sub(1);
    for (n, id) in ids.iter().enumerate() {
        let name = f
            .names
            .borrow()
            .get(id)
            .cloned()
            .unwrap_or_else(|| id.clone());
        let row = adw::ActionRow::builder()
            .title(glib::markup_escape_text(&name))
            .subtitle(id.as_str())
            .build();
        for (icon, tip, by, enabled) in [
            ("go-up-symbolic", "Move up", -1isize, n > 0),
            ("go-down-symbolic", "Move down", 1, n < last),
        ] {
            let b = icon_button(icon, tip);
            b.set_sensitive(enabled);
            let weak = Rc::downgrade(f);
            b.connect_clicked(move |_| {
                if let Some(f) = weak.upgrade() {
                    let new = moved(&f.ids.borrow(), n, by);
                    save(&f, new);
                }
            });
            row.add_suffix(&b);
        }
        let remove = icon_button("user-trash-symbolic", "Remove");
        let weak = Rc::downgrade(f);
        let id = id.clone();
        remove.connect_clicked(move |_| {
            if let Some(f) = weak.upgrade() {
                let new: Vec<String> = f
                    .ids
                    .borrow()
                    .iter()
                    .filter(|i| **i != id)
                    .cloned()
                    .collect();
                save(&f, new);
            }
        });
        row.add_suffix(&remove);
        f.list.append(&row);
    }
}

fn show_choices(f: &Rc<Favourites>) {
    f.choices_list.remove_all();
    let choices = f.choices.borrow();
    let ids = f.ids.borrow();
    let shown = matching(&choices, &ids, &f.search.text());
    f.choices_list.set_visible(!shown.is_empty());
    for item in shown {
        let row = adw::ActionRow::builder()
            .title(glib::markup_escape_text(&item.name))
            .subtitle(item.entity_id.as_str())
            .build();
        let b = icon_button("list-add-symbolic", "Add");
        row.add_suffix(&b);
        row.set_activatable_widget(Some(&b));
        let weak = Rc::downgrade(f);
        let id = item.entity_id.clone();
        b.connect_clicked(move |_| {
            if let Some(f) = weak.upgrade() {
                let mut new = f.ids.borrow().clone();
                new.push(id.clone());
                save(&f, new);
            }
        });
        f.choices_list.append(&row);
    }
}

/// Saves the list through the agent (config.toml), then shows it.
fn save(f: &Rc<Favourites>, list: Vec<String>) {
    let f = f.clone();
    glib::spawn_future_local(async move {
        match agent::set_favourites(list.clone()).await {
            Ok(()) => {
                *f.ids.borrow_mut() = list;
                show_favourites(&f);
                show_choices(&f);
            }
            Err(e) => f.toast(&e),
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(id: &str, name: &str) -> Item {
        Item {
            entity_id: id.into(),
            name: name.into(),
            kind: "toggle".into(),
            on: None,
            available: true,
        }
    }

    #[test]
    fn searching() {
        let all = vec![
            item("light.office", "Office lamp"),
            item("scene.movie", "Movie night"),
            item("switch.fan", "Fan"),
        ];
        let favs = vec!["switch.fan".to_owned()];
        let ids = |v: Vec<&Item>| {
            v.into_iter()
                .map(|i| i.entity_id.clone())
                .collect::<Vec<_>>()
        };
        assert_eq!(
            ids(matching(&all, &favs, "")),
            vec!["light.office", "scene.movie"]
        );
        assert_eq!(ids(matching(&all, &favs, " MOVIE ")), vec!["scene.movie"]);
        assert_eq!(ids(matching(&all, &favs, "light.")), vec!["light.office"]);
        assert!(
            matching(&all, &favs, "fan").is_empty(),
            "already a favourite"
        );
    }

    #[test]
    fn moving() {
        let l: Vec<String> = ["a", "b", "c"].map(String::from).into();
        assert_eq!(moved(&l, 1, -1), ["b", "a", "c"]);
        assert_eq!(moved(&l, 1, 1), ["a", "c", "b"]);
        assert_eq!(moved(&l, 0, -1), l);
        assert_eq!(moved(&l, 2, 1), l);
        assert_eq!(moved(&l, 9, 1), l);
    }
}
