//! Everything that is or was transferred, the newest on top.

use super::widgets::*;
use super::{pane::visible, Session, Ui};
use crate::l10n::{f, t};
use crate::text;
use adw::prelude::*;
use ftp_core::{Direction, State};
use gtk::{gio, glib, Align};
use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::{Rc, Weak};

#[derive(PartialEq)]
struct Row {
    id: u64,
    up: bool,
    name: String,
    to: String,
    size: String,
    state: String,
    chip: &'static str,
    trouble: String,
    active: bool,
    can_retry: bool,
}

struct Widgets {
    icon: gtk::Image,
    name: gtk::Label,
    to: gtk::Label,
    state: gtk::Label,
    size: gtk::Label,
    action: gtk::Button,
    row: RefCell<Option<Rc<Row>>>,
}

pub struct Transfers {
    pub page: adw::NavigationPage,
    store: gio::ListStore,
    rows: RefCell<Vec<Rc<Row>>>,
    stack: gtk::Stack,
    clear: gtk::Button,
}

impl Transfers {
    pub fn new(ui: &Weak<Ui>) -> Self {
        let store = gio::ListStore::new::<glib::BoxedAnyObject>();
        let view = gtk::ListView::builder().model(&gtk::NoSelection::new(Some(store.clone()))).factory(&factory(ui)).show_separators(true).css_classes(["files"]).build();
        let stack = gtk::Stack::builder().vexpand(true).css_classes(["card"]).overflow(gtk::Overflow::Hidden).build();
        stack.add_named(&scroll(&view), Some("list"));
        stack.add_named(&nothing(&t("No transfers yet"), ""), Some("empty"));
        let b = vbox(12);
        margins(&b, 20, 4);
        let top = hbox(12);
        let head = label(&t("Transfers"), &["title-2"]);
        head.set_hexpand(true);
        head.set_accessible_role(gtk::AccessibleRole::Heading);
        top.append(&head);
        let clear = button(&t("Clear list"), &[], on(ui, |ui| ui.forget_finished()));
        top.append(&clear);
        b.append(&top);
        b.append(&stack);
        let menu = gio::Menu::new();
        menu.append_section(None, &super::last_menu());
        let (page, _) = page("transfers", &b, &menu);
        Self { page, store, rows: Default::default(), stack, clear }
    }

    pub fn update(&self, sessions: &[Rc<Session>]) {
        let mut jobs: Vec<_> = sessions.iter().flat_map(|s| s.queue.jobs().into_iter().map(|j| (s.server.name.clone(), j))).collect();
        jobs.sort_by_key(|(_, j)| std::cmp::Reverse(j.id));
        self.clear.set_visible(jobs.iter().any(|(_, j)| !j.state.is_active()));
        let rows = jobs.into_iter().map(|(server, j)| {
            let (state, chip) = match &j.state {
                State::Waiting => (t("waiting"), ""),
                State::Running => (text::percent(j.done as f64 / j.size.unwrap_or(0).max(1) as f64), "new"),
                State::Done => (t("done"), "ok"),
                State::Stopped => (t("stopped"), ""),
                State::Skipped => (t("skipped"), ""),
                State::Failed(e) => (text::short(e), "warn"),
            };
            let up = j.direction == Direction::Up;
            let to = if up { format!("{server}, {}", visible(&j.to)) } else { visible(&j.to) };
            let trouble = if let State::Failed(e) = &j.state { text::error(e) } else { String::new() };
            Rc::new(Row { id: j.id, up, name: visible(&j.name), to: f("To {0}", &[&to]), size: j.size.map(text::size).unwrap_or_default(), state, chip, trouble, active: j.state.is_active(), can_retry: j.can_retry })
        }).collect::<Vec<_>>();
        self.stack.set_visible_child_name(if rows.is_empty() { "empty" } else { "list" });
        update_store(&self.store, &mut self.rows.borrow_mut(), rows);
    }
}

fn factory(ui: &Weak<Ui>) -> gtk::SignalListItemFactory {
    let factory = gtk::SignalListItemFactory::new();
    let shown: Rc<RefCell<HashMap<gtk::ListItem, Rc<Widgets>>>> = Default::default();
    let (all, ui) = (shown.clone(), ui.clone());
    factory.connect_setup(move |_, item| {
        let item = item.downcast_ref::<gtk::ListItem>().expect("is one");
        item.set_activatable(false);
        let w = Rc::new(Widgets {
            icon: gtk::Image::new(),
            name: line("", &[]),
            to: line("", &["caption", "dim-label"]),
            state: chip("", ""),
            size: gtk::Label::builder().xalign(1.0).width_chars(8).css_classes(["caption", "dim-label", "numeric"]).build(),
            action: gtk::Button::builder().css_classes(["flat", "circular"]).valign(Align::Center).build(),
            row: RefCell::new(None),
        });
        let b = hbox(11);
        b.set_height_request(42);
        let names = vbox(0);
        names.set_hexpand(true);
        names.set_valign(Align::Center);
        names.append(&w.name);
        names.append(&w.to);
        for x in [w.icon.upcast_ref::<gtk::Widget>(), names.upcast_ref(), w.state.upcast_ref(), w.size.upcast_ref(), w.action.upcast_ref()] {
            b.append(x);
        }
        let (me, ui) = (Rc::downgrade(&w), ui.clone());
        w.action.connect_clicked(move |_| {
            let row = me.upgrade().and_then(|w| w.row.borrow().clone());
            if let (Some(ui), Some(row)) = (ui.upgrade(), row) {
                for s in ui.sessions.borrow().iter() {
                    // Numbers are unique across all of them.
                    if row.active { s.queue.stop(row.id) } else { s.queue.retry(row.id) }
                }
                ui.update();
            }
        });
        item.set_child(Some(&b));
        all.borrow_mut().insert(item.clone(), w);
    });
    let all = shown.clone();
    factory.connect_bind(move |_, item| {
        let item = item.downcast_ref::<gtk::ListItem>().expect("is one");
        let Some(w) = all.borrow().get(item).cloned() else { return };
        let row = item.item().and_downcast::<glib::BoxedAnyObject>().expect("is one").borrow::<Rc<Row>>().clone();
        w.icon.set_icon_name(Some(if row.up { "go-up-symbolic" } else { "go-down-symbolic" }));
        w.name.set_text(&row.name);
        w.name.set_tooltip_text(Some(&row.name));
        w.to.set_text(&row.to);
        w.state.set_text(&row.state);
        w.state.set_css_classes(&["chip", "numeric", row.chip]);
        w.state.set_tooltip_text(Some(&row.trouble).filter(|t| !t.is_empty()).map(|t| t.as_str()));
        w.size.set_text(&row.size);
        let what = if row.active { t("Stop") } else { t("Try again") };
        w.action.set_icon_name(if row.active { "process-stop-symbolic" } else { "view-refresh-symbolic" });
        w.action.set_tooltip_text(Some(&what));
        // Keeps its place, so that the columns stay in line.
        let useful = row.active || row.can_retry;
        w.action.set_opacity(if useful { 1.0 } else { 0.0 });
        w.action.set_sensitive(useful);
        w.row.replace(Some(row));
    });
    factory.connect_teardown(move |_, item| {
        shown.borrow_mut().remove(item.downcast_ref::<gtk::ListItem>().expect("is one"));
    });
    factory
}
