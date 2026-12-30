//! One half of the server page: a folder on this PC or on the server.

use super::server::ServerPage;
use super::widgets::*;
use crate::art::{icon, Icon};
use crate::l10n::{f, t};
use crate::text;
use adw::prelude::*;
use ftp_core::{local, path, Entry, Error, Kind, Result};
use gtk::{gdk, gio, glib, Align};
use std::cell::{Cell, RefCell};
use std::cmp::Reverse;
use std::collections::{BTreeSet, HashMap};
use std::path::Path;
use std::rc::{Rc, Weak};
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Side {
    Pc,
    Server,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Sort {
    Name,
    Newest,
    Largest,
}

/// Where something can be dropped.
#[derive(Clone)]
enum Place {
    /// Into the open folder
    Here,
    /// Into the folder of a row
    Row(Weak<Widgets>),
    /// Into a folder above
    Above(String),
}

#[derive(PartialEq)]
struct Row {
    entry: Entry,
    /// Date and size as text. Part of the comparison, because "Today" does not last.
    facts: String,
}

struct Widgets {
    root: gtk::Box,
    check: gtk::CheckButton,
    icon: gtk::Image,
    title: gtk::Label,
    facts: gtk::Label,
    more: gtk::Button,
    row: RefCell<Option<Rc<Row>>>,
}

/// What a menu offers, and what it does.
type Item = (String, Box<dyn Fn(&Rc<ServerPage>, &Rc<Pane>)>);

/// What is being dragged from one side to the other.
pub struct Dragged {
    pub from: Side,
    /// The folder they are in. Another one could be open by the time they are dropped.
    pub at: String,
    pub what: Vec<Entry>,
}

pub struct Pane {
    pub root: gtk::Overlay,
    pub side: Side,
    owner: Weak<ServerPage>,
    path: RefCell<String>,
    entries: RefCell<Vec<Entry>>,
    ticks: RefCell<BTreeSet<String>>,
    /// What was clicked last. With Shift, everything from there on is ticked.
    anchor: RefCell<Option<String>>,
    hidden: Cell<bool>,
    sort: Cell<Sort>,
    store: gio::ListStore,
    rows: RefCell<Vec<Rc<Row>>>,
    shown: Rc<RefCell<HashMap<gtk::ListItem, Rc<Widgets>>>>,
    view: gtk::ListView,
    stack: gtk::Stack,
    crumbs: gtk::Box,
    crumbs_scroll: gtk::ScrolledWindow,
    search: gtk::SearchEntry,
    finding: gtk::ToggleButton,
    narrow: Cell<bool>,
    actions: gtk::Box,
    all: gtk::CheckButton,
    count: gtk::Label,
    title: gtk::Label,
    drop_note: gtk::Label,
    /// Counts the requests, so that a late answer does not replace a newer one.
    request: Cell<u64>,
    moved: Cell<Option<Instant>>,
    watch: RefCell<Option<gio::FileMonitor>>,
    reload_planned: Cell<bool>,
}

/// Clicks right after a folder was opened were meant for the folder.
const SETTLE: Duration = Duration::from_millis(450);

impl Pane {
    pub fn new(owner: &Weak<ServerPage>, side: Side, start: String, art: Icon) -> Rc<Self> {
        let pc = side == Side::Pc;
        Rc::new_cyclic(|weak: &Weak<Pane>| {
            let b = vbox(0);
            b.add_css_class("pane");
            b.set_overflow(gtk::Overflow::Hidden);
            let top = hbox(6);
            margins(&top, 8, 8);
            top.set_margin_start(12);
            top.set_margin_bottom(2);
            top.append(&icon(art, 34));
            let title = label(&if pc { t("This PC") } else { t("Server") }, &["title"]);
            title.set_hexpand(true);
            title.set_margin_start(4);
            top.append(&title);
            let search = gtk::SearchEntry::builder().placeholder_text(t("Search")).hexpand(true).valign(Align::Center).visible(false).build();
            search.update_property(&[gtk::accessible::Property::Label(&t("Search in this folder"))]);
            let find = on(weak, |p| p.show());
            search.connect_search_changed(move |_| find());
            top.append(&search);
            let finding = gtk::ToggleButton::builder().icon_name("system-search-symbolic").css_classes(["flat", "circular"]).valign(Align::Center).tooltip_text(t("Search")).build();
            let find = on(weak, |p| p.show_search());
            finding.connect_toggled(move |_| find());
            let f = finding.clone();
            search.connect_stop_search(move |_| f.set_active(false));
            top.append(&finding);
            let menu = gio::Menu::new();
            for (name, text) in [("name", t("By name")), ("newest", t("Newest first")), ("largest", t("Largest first"))] {
                menu.append(Some(&text), Some(&format!("sort.by::{name}")));
            }
            let sort = gio::SimpleAction::new_stateful("by", Some(glib::VariantTy::STRING), &"name".to_variant());
            let p = weak.clone();
            sort.connect_activate(move |a, how| {
                let (Some(p), Some(how)) = (p.upgrade(), how) else { return };
                a.set_state(how);
                p.sort.set(match how.str() {
                    Some("newest") => Sort::Newest,
                    Some("largest") => Sort::Largest,
                    _ => Sort::Name,
                });
                p.show();
                if !p.rows.borrow().is_empty() {
                    p.view.scroll_to(0, gtk::ListScrollFlags::NONE, None);
                }
            });
            let group = gio::SimpleActionGroup::new();
            group.add_action(&sort);
            b.insert_action_group("sort", Some(&group));
            top.append(&gtk::MenuButton::builder().icon_name("view-sort-descending-symbolic").menu_model(&menu).css_classes(["flat"]).valign(Align::Center).tooltip_text(t("Sort")).build());
            if pc {
                top.append(&symbol("folder-open-symbolic", &t("Open another folder"), on(weak, |p| p.choose_folder())));
            } else {
                // This PC tells by itself when something changes. A server does not.
                top.append(&symbol("view-refresh-symbolic", &t("Refresh"), on(weak, |p| p.reload())));
            }
            top.append(&symbol("folder-new-symbolic", &t("New folder"), on(weak, |p| p.with_owner(|o| o.new_folder(p)))));
            b.append(&top);
            let crumbs = hbox(0);
            crumbs.add_css_class("crumbs");
            let crumbs_scroll = gtk::ScrolledWindow::builder().vscrollbar_policy(gtk::PolicyType::Never).hscrollbar_policy(gtk::PolicyType::External).child(&crumbs).margin_start(8).margin_end(8).margin_bottom(5).build();
            b.append(&crumbs_scroll);
            b.append(&gtk::Separator::new(gtk::Orientation::Horizontal));

            let store = gio::ListStore::new::<glib::BoxedAnyObject>();
            let shown: Rc<RefCell<HashMap<gtk::ListItem, Rc<Widgets>>>> = Default::default();
            let view = gtk::ListView::builder().model(&gtk::NoSelection::new(Some(store.clone()))).factory(&factory(weak, &shown)).single_click_activate(true).show_separators(true).css_classes(["files"]).build();
            view.update_property(&[gtk::accessible::Property::Label(&title.text())]);
            let p = weak.clone();
            view.connect_activate(move |v, at| {
                let row = v.model().and_then(|m| m.item(at)).and_downcast::<glib::BoxedAnyObject>().map(|b| b.borrow::<Rc<Row>>().clone());
                if let (Some(p), Some(row)) = (p.upgrade(), row) {
                    p.clicked(&row.entry);
                }
            });
            let keys = gtk::EventControllerKey::new();
            let p = weak.clone();
            keys.connect_key_pressed(move |_, key, _, state| {
                let Some(p) = p.upgrade() else { return glib::Propagation::Proceed };
                match key {
                    gdk::Key::Delete | gdk::Key::KP_Delete => p.with_owner(|o| o.delete(&p)),
                    gdk::Key::F2 => p.with_owner(|o| o.rename(&p)),
                    gdk::Key::BackSpace => p.up(),
                    gdk::Key::Escape if !p.ticks.borrow().is_empty() => p.untick(),
                    gdk::Key::f if state.contains(gdk::ModifierType::CONTROL_MASK) => p.finding.set_active(true),
                    gdk::Key::a if state.contains(gdk::ModifierType::CONTROL_MASK) => p.tick_all(),
                    _ => return glib::Propagation::Proceed,
                }
                glib::Propagation::Stop
            });
            view.add_controller(keys);
            // Below the last row. The rows have their own.
            let right = gtk::GestureClick::builder().button(gdk::BUTTON_SECONDARY).build();
            let p = weak.clone();
            right.connect_pressed(move |g, _, x, y| {
                if let (Some(p), Some(w)) = (p.upgrade(), g.widget()) {
                    g.set_state(gtk::EventSequenceState::Claimed);
                    p.open_folder_menu(&w, x, y);
                }
            });
            let stack = gtk::Stack::builder().vexpand(true).build();
            stack.add_controller(right);
            stack.add_named(&scroll(&view), Some("list"));
            stack.add_named(&gtk::Spinner::builder().spinning(true).width_request(32).height_request(32).halign(Align::Center).valign(Align::Center).build(), Some("loading"));
            stack.add_named(&nothing(&t("Folder is empty"), ""), Some("empty"));
            stack.add_named(&nothing(&t("No results"), ""), Some("nothing"));
            let failed = nothing(&t("This folder cannot be shown"), "");
            let again = button(&t("Try again"), &["pill"], on(weak, |p| p.reload()));
            again.set_halign(Align::Center);
            again.set_margin_top(12);
            failed.append(&again);
            stack.add_named(&failed, Some("failed"));
            stack.set_visible_child_name("loading");
            b.append(&stack);

            // Always there: if it came and went, the list would move, and the second click would hit another file.
            let foot = hbox(6);
            foot.add_css_class("actions");
            foot.set_height_request(48);
            let all = gtk::CheckButton::builder().valign(Align::Center).tooltip_text(t("Select all")).build();
            all.update_property(&[gtk::accessible::Property::Label(&t("Select all"))]);
            let p = weak.clone();
            // Only when somebody uses it, not when it shows what is ticked.
            all.connect_toggled(move |c| if let Some(p) = p.upgrade() {
                let ticked = p.ticks.borrow().len();
                let is_all = ticked > 0 && ticked == p.rows.borrow().len();
                if c.is_active() != is_all {
                    if c.is_active() { p.tick_all() } else { p.untick() }
                }
            });
            foot.append(&all);
            let count = line("", &[]);
            count.set_hexpand(true);
            foot.append(&count);
            let actions = hbox(6);
            let go = button(&copy_word(side), &["suggested-action"], on(weak, |p| p.with_owner(|o| o.copy_picked(p))));
            actions.append(&go);
            actions.append(&button(&t("Delete"), &["flat", "error"], on(weak, |p| p.with_owner(|o| o.delete(p)))));
            actions.append(&symbol("window-close-symbolic", &t("Clear selection"), on(weak, |p| p.untick())));
            actions.set_visible(false);
            foot.append(&actions);
            b.append(&foot);

            let root = gtk::Overlay::builder().child(&b).hexpand(true).vexpand(true).build();
            let drop_note = gtk::Label::builder().label(if pc { t("Download to here") } else { t("Upload to here") }).css_classes(["drop-note"]).halign(Align::Center).valign(Align::End).margin_bottom(18).can_target(false).visible(false).build();
            root.add_overlay(&drop_note);
            let target = drop_target(weak, Place::Here);
            for (is, enter) in [(true, true), (false, false)] {
                let note = drop_note.clone();
                if enter {
                    target.connect_enter(move |_, _, _| {
                        note.set_visible(is);
                        gdk::DragAction::COPY
                    });
                } else {
                    target.connect_leave(move |_| note.set_visible(is));
                }
            }
            b.add_controller(target);
            Self {
                root, side, owner: owner.clone(), path: RefCell::new(start), entries: Default::default(), ticks: Default::default(), anchor: Default::default(), hidden: Cell::new(false), sort: Cell::new(Sort::Name), store, rows: Default::default(), shown, view, stack, crumbs, crumbs_scroll,
                search, finding, narrow: Cell::new(false), actions, all, count, title, drop_note, request: Cell::new(0), moved: Cell::new(None), watch: Default::default(), reload_planned: Cell::new(false),
            }
        })
    }

    pub fn set_narrow(&self, narrow: bool) {
        self.narrow.set(narrow);
        self.finding.set_visible(!narrow);
        self.show_search();
    }

    /// Takes the place of the title. In a narrow window, the switch above already is the title.
    fn show_search(&self) {
        let on = self.narrow.get() || self.finding.is_active();
        self.title.set_visible(!on);
        self.search.set_visible(on);
        if !on {
            self.search.set_text("");
        } else if !self.narrow.get() {
            self.search.grab_focus();
        }
    }

    fn with_owner(&self, f: impl FnOnce(&Rc<ServerPage>)) {
        if let Some(o) = self.owner.upgrade() {
            f(&o)
        }
    }

    /// So that the arrow keys work right away.
    pub fn focus(&self) {
        self.view.grab_focus();
    }

    pub fn path(&self) -> String {
        self.path.borrow().clone()
    }

    pub fn has(&self, name: &str) -> bool {
        self.entries.borrow().iter().any(|e| e.name == name)
    }

    pub fn set_hidden(&self, on: bool) {
        self.hidden.set(on);
        self.show();
    }

    /// Everything in the folder that can be seen without a search.
    pub fn all_shown(&self) -> Vec<Entry> {
        self.entries.borrow().iter().filter(|e| self.hidden.get() || !e.name.starts_with('.')).cloned().collect()
    }

    // ---- What is ticked

    pub fn picked(&self) -> Vec<Entry> {
        let ticks = self.ticks.borrow();
        self.entries.borrow().iter().filter(|e| ticks.contains(&e.name)).cloned().collect()
    }


    pub fn untick(&self) {
        self.ticks.borrow_mut().clear();
        self.show_ticks();
    }

    fn tick_all(self: &Rc<Self>) {
        *self.ticks.borrow_mut() = self.rows.borrow().iter().map(|r| r.entry.name.clone()).collect();
        self.ticked();
    }

    fn tick(self: &Rc<Self>, name: &str, on: bool) {
        let changed = if on { self.ticks.borrow_mut().insert(name.into()) } else { self.ticks.borrow_mut().remove(name) };
        if changed {
            self.anchor.replace(Some(name.into()));
            self.ticked();
        }
    }

    /// Clicked with Ctrl or Shift, as in a file manager. Folders are not opened then.
    fn clicked_with(self: &Rc<Self>, name: &str, range: bool) {
        let from = self.anchor.borrow().clone().filter(|_| range);
        let names: Vec<String> = self.rows.borrow().iter().map(|r| r.entry.name.clone()).collect();
        let place = |n: &str| names.iter().position(|x| x == n);
        match (from.as_deref().and_then(place), place(name)) {
            (Some(a), Some(b)) => {
                self.ticks.borrow_mut().extend(names[a.min(b)..=a.max(b)].iter().cloned());
                self.ticked();
            }
            _ => {
                let on = range || !self.ticks.borrow().contains(name);
                self.tick(name, on);
            }
        }
    }

    fn only(self: &Rc<Self>, name: &str) {
        self.anchor.replace(Some(name.into()));
        *self.ticks.borrow_mut() = BTreeSet::from([name.to_string()]);
        self.ticked();
    }

    /// Things are ticked on one side only, or it would not be clear what "Delete" means.
    fn ticked(self: &Rc<Self>) {
        self.with_owner(|o| o.other(self).untick());
        self.show_ticks();
    }

    fn show_ticks(&self) {
        let shown: Vec<Rc<Widgets>> = self.shown.borrow().values().cloned().collect();
        for w in shown {
            let row = w.row.borrow().clone();
            if let Some(row) = row {
                self.show_tick(&w, &row);
            }
        }
        let n = self.ticks.borrow().len();
        let all = self.rows.borrow().len();
        self.all.set_sensitive(all > 0);
        self.all.set_active(n > 0 && n == all);
        self.all.set_inconsistent(n > 0 && n < all);
        self.actions.set_visible(n > 0);
        self.count.set_css_classes(if n > 0 { &["heading"] } else { &["caption", "dim-label"] });
        self.count.set_text(&match (n, all) {
            (0, 0) => String::new(),
            (0, 1) => t("1 item"),
            (0, all) => f("{0:N0} items", &[&all]),
            (1, _) => t("1 selected"),
            _ => f("{0} selected", &[&n]),
        });
    }

    fn show_tick(&self, w: &Widgets, row: &Row) {
        let on = self.ticks.borrow().contains(&row.entry.name);
        w.check.set_active(on);
        if on { w.root.add_css_class("ticked") } else { w.root.remove_css_class("ticked") }
    }

    fn just_moved(&self) -> bool {
        self.moved.get().is_some_and(|m| m.elapsed() < SETTLE)
    }

    fn clicked(self: &Rc<Self>, entry: &Entry) {
        if self.just_moved() {
            return;
        }
        if entry.kind == Kind::Folder {
            self.go(self.inside(&entry.name));
        } else {
            let on = !self.ticks.borrow().contains(&entry.name);
            self.tick(&entry.name, on);
        }
    }

    // ---- Going around

    pub fn inside(&self, name: &str) -> String {
        path::join(&self.path.borrow(), name)
    }

    fn up(self: &Rc<Self>) {
        let here = self.path();
        let above = path::parent(&here).to_string();
        if above != here {
            self.go(above);
        }
    }

    fn choose_folder(self: &Rc<Self>) {
        let p = self.clone();
        spawn(async move {
            let d = gtk::FileDialog::builder().title(t("Open another folder")).initial_folder(&gio::File::for_path(p.path())).build();
            let window = p.root.root().and_downcast::<gtk::Window>();
            if let Some(path) = d.select_folder_future(window.as_ref()).await.ok().and_then(|f| f.path()).and_then(|p| p.to_str().map(str::to_string)) {
                p.go(path);
            }
        });
    }

    /// Opens a folder. If that does not work, everything stays as it is.
    pub fn go(self: &Rc<Self>, to: String) {
        self.moved.set(Some(Instant::now()));
        let p = self.clone();
        spawn(async move { p.load(to, true).await });
    }

    pub fn reload(self: &Rc<Self>) {
        self.go(self.path());
    }

    /// Shows changes soon. Many of them in a row are collected.
    pub fn reload_soon(self: &Rc<Self>) {
        if self.reload_planned.replace(true) {
            return;
        }
        let p = Rc::downgrade(self);
        spawn(async move {
            glib::timeout_future(Duration::from_millis(700)).await;
            if let Some(p) = p.upgrade() {
                p.reload_planned.set(false);
                p.load(p.path(), false).await;
            }
        });
    }

    /// `asked`: the user is waiting for it.
    pub async fn load(self: &Rc<Self>, to: String, asked: bool) {
        // Something else is on its way, and will show the newest state anyway.
        if !asked && self.stack.visible_child_name().as_deref() == Some("loading") {
            return;
        }
        let request = self.request.get() + 1;
        self.request.set(request);
        if asked {
            let p = Rc::downgrade(self);
            glib::timeout_add_local_once(Duration::from_millis(250), move || {
                if let Some(p) = p.upgrade().filter(|p| p.request.get() == request) {
                    p.stack.set_visible_child_name("loading");
                }
            });
        }
        let result = self.fetch(&to).await;
        if self.request.get() != request {
            return;
        }
        // Tells the timer above that it is too late.
        self.request.set(request + 1);
        match result {
            Ok(entries) => {
                let moved = *self.path.borrow() != to;
                if moved {
                    self.path.replace(to);
                    self.ticks.borrow_mut().clear();
                    self.anchor.take();
                    self.search.set_text("");
                    self.moved.set(Some(Instant::now()));
                }
                self.entries.replace(entries);
                {
                    let (entries, mut ticks) = (self.entries.borrow(), self.ticks.borrow_mut());
                    ticks.retain(|t| entries.iter().any(|e| e.name == *t));
                }
                if moved || self.crumbs.first_child().is_none() {
                    self.show_crumbs();
                    self.follow();
                }
                self.show();
                if moved {
                    self.view.scroll_to(0, gtk::ListScrollFlags::NONE, None);
                }
            }
            Err(e) if asked => {
                let first = self.crumbs.first_child().is_none();
                if first {
                    self.show_crumbs();
                    self.stack.set_visible_child_name("failed");
                } else {
                    self.show();
                }
                self.with_owner(|o| o.say(&text::error(&e)));
            }
            Err(_) => {}
        }
    }

    async fn fetch(&self, folder: &str) -> Result<Vec<Entry>> {
        let folder = folder.to_string();
        match self.side {
            Side::Pc => gio::spawn_blocking(move || local::list(Path::new(&folder))).await.expect("does not panic"),
            Side::Server => {
                let Some(browser) = self.owner.upgrade().map(|o| o.session.browser.clone()) else { return Err(Error::Cancelled) };
                super::run(async move { browser.list(&folder).await }).await
            }
        }
    }

    /// Notices what other programs, and our own downloads, do to the folder.
    fn follow(self: &Rc<Self>) {
        if self.side == Side::Server {
            return;
        }
        let monitor = gio::File::for_path(self.path()).monitor_directory(gio::FileMonitorFlags::WATCH_MOVES, gio::Cancellable::NONE).ok();
        if let Some(m) = &monitor {
            let p = Rc::downgrade(self);
            m.connect_changed(move |_, _, _, _| {
                if let Some(p) = p.upgrade() {
                    p.reload_soon();
                }
            });
        }
        if let Some(old) = self.watch.replace(monitor) {
            old.cancel();
        }
    }

    // ---- Showing

    fn show_crumbs(self: &Rc<Self>) {
        clear(&self.crumbs);
        let here = self.path();
        let home = self.owner.upgrade().map(|o| o.pc_home.clone()).unwrap_or_default();
        let below = if self.side == Side::Pc { here.strip_prefix(&home).filter(|r| r.is_empty() || r.starts_with('/')) } else { None };
        let (mut at, rest, first) = match below {
            Some(rest) => (home.clone(), rest, t("Home folder")),
            None => ("/".to_string(), here.as_str(), "/".to_string()),
        };
        let mut steps = vec![(first, at.clone())];
        for name in rest.split('/').filter(|n| !n.is_empty()) {
            at = path::join(&at, name);
            steps.push((name.to_string(), at.clone()));
        }
        let last = steps.len() - 1;
        for (i, (name, to)) in steps.into_iter().enumerate() {
            if i > usize::from(below.is_none()) {
                self.crumbs.append(&label("/", &["dim-label"]));
            }
            let l = line(&visible(&name), &[]);
            l.set_max_width_chars(24);
            l.set_ellipsize(if name.chars().count() > 24 { gtk::pango::EllipsizeMode::Middle } else { gtk::pango::EllipsizeMode::None });
            let b = gtk::Button::builder().child(&l).css_classes(if i == last { vec!["flat", "last"] } else { vec!["flat"] }).build();
            let steps_to = to.clone();
            let go = on(&Rc::downgrade(self), move |p| p.go(to.clone()));
            b.connect_clicked(move |_| go());
            b.add_controller(drop_target(&Rc::downgrade(self), Place::Above(steps_to)));
            self.crumbs.append(&b);
        }
        // The end is what matters, as soon as it has a size.
        let scroll = self.crumbs_scroll.hadjustment();
        glib::idle_add_local_once(move || scroll.set_value(scroll.upper()));
    }

    fn show(&self) {
        let find = self.search.text().to_lowercase();
        let hidden = self.hidden.get();
        let mut rows: Vec<Rc<Row>> = self.entries.borrow().iter().filter(|e| (hidden || !e.name.starts_with('.')) && e.name.to_lowercase().contains(&find)).map(|e| {
            let facts = [e.modified.map(text::when), e.size.filter(|_| e.kind == Kind::File).map(text::size)];
            Rc::new(Row { entry: e.clone(), facts: facts.into_iter().flatten().collect::<Vec<_>>().join(" · ") })
        }).collect();
        let sort = self.sort.get();
        rows.sort_by_cached_key(|r| {
            let e = &r.entry;
            let date = (sort == Sort::Newest).then_some(e.modified);
            let size = (sort == Sort::Largest && e.kind == Kind::File).then_some(e.size);
            (e.kind != Kind::Folder, Reverse(date), Reverse(size), e.name.to_lowercase(), e.name.clone())
        });
        // What cannot be seen must not be deleted by accident.
        self.ticks.borrow_mut().retain(|t| rows.iter().any(|r| r.entry.name == *t));
        self.stack.set_visible_child_name(if !rows.is_empty() { "list" } else if find.is_empty() { "empty" } else { "nothing" });
        update_store(&self.store, &mut self.rows.borrow_mut(), rows);
        self.show_ticks();
    }

    /// For a row, and for everything that is ticked if the row is. `at`: where the mouse is, otherwise it opens at the button.
    fn open_menu(self: &Rc<Self>, w: &Widgets, at: Option<(f64, f64)>) {
        let Some(row) = w.row.borrow().clone() else { return };
        let e = &row.entry;
        if !self.ticks.borrow().contains(&e.name) {
            self.only(&e.name);
        }
        let picked = self.picked();
        let one = picked.len() == 1;
        let mut first: Vec<Item> = Vec::new();
        if one && e.kind == Kind::Folder {
            let name = e.name.clone();
            first.push((t("Open"), Box::new(move |_, p| p.go(p.inside(&name)))));
        }
        if picked.iter().any(|e| e.kind != Kind::Other) {
            first.push((copy_word(self.side), Box::new(|o, p| o.copy_picked(p))));
        }
        if one && e.kind == Kind::File {
            first.push((t("Edit"), Box::new(|o, p| o.edit(p))));
        }
        if one {
            first.push((t("Rename"), Box::new(|o, p| o.rename(p))));
        }
        if one && self.side == Side::Server && e.link.is_none() {
            first.push((t("Permissions"), Box::new(|o, p| o.permissions(p))));
        }
        let last: Vec<Item> = vec![(t("Delete"), Box::new(|o, p| o.delete(p)))];
        match at {
            Some((x, y)) => self.offer(vec![first, last], &w.root, Some((x, y))),
            None => self.offer(vec![first, last], &w.more, None),
        }
    }

    /// Where there is no row.
    fn open_folder_menu(self: &Rc<Self>, on: &gtk::Widget, x: f64, y: f64) {
        let mut items: Vec<Item> = vec![(t("New folder"), Box::new(|o, p| o.new_folder(p))), (t("Refresh"), Box::new(|_, p| p.reload())), (t("Compare folders"), Box::new(|o, _| o.compare()))];
        if !self.rows.borrow().is_empty() {
            items.push((t("Select all"), Box::new(|_, p| p.tick_all())));
        }
        self.offer(vec![items], on, Some((x, y)));
    }

    fn offer(self: &Rc<Self>, sections: Vec<Vec<Item>>, on: &impl IsA<gtk::Widget>, at: Option<(f64, f64)>) {
        let menu = gio::Menu::new();
        let group = gio::SimpleActionGroup::new();
        let mut n = 0;
        for items in sections {
            let section = gio::Menu::new();
            for (text, run) in items {
                section.append(Some(&text), Some(&format!("row.{n}")));
                let a = gio::SimpleAction::new(&n.to_string(), None);
                let p = Rc::downgrade(self);
                a.connect_activate(move |_, _| {
                    if let Some(p) = p.upgrade() {
                        p.with_owner(|o| run(o, &p));
                    }
                });
                group.add_action(&a);
                n += 1;
            }
            menu.append_section(None, &section);
        }
        // Not in the row: that may get another place, or go, while the menu is open.
        let (x, y) = at.unwrap_or_default();
        let Some(p) = on.compute_point(&self.root, &gtk::graphene::Point::new(x as f32, y as f32)) else { return };
        pop_up(&self.root, &menu, Some(&group), (p.x() as i32, p.y() as i32), at.is_none().then(|| (on.width(), on.height())));
    }

    /// The folder something would be dropped into.
    fn folder_of(&self, place: &Place) -> Option<String> {
        match place {
            Place::Here => Some(self.path()),
            Place::Row(w) => w.upgrade().and_then(|w| w.row.borrow().as_ref().filter(|r| r.entry.kind == Kind::Folder).map(|r| self.inside(&r.entry.name))),
            Place::Above(to) => Some(to.clone()),
        }
    }

    /// Whether something that is being dragged can be dropped there.
    fn accepts(&self, drop: &gdk::Drop, place: &Place) -> bool {
        let (Some(to), Some(owner)) = (self.folder_of(place), self.owner.upgrade()) else { return false };
        let dragged = owner.dragged.borrow();
        match dragged.as_ref() {
            Some(d) if d.from != self.side => true,
            // Moved, then. Not to where it is already, nor into itself.
            Some(d) => to != d.at && !d.what.iter().any(|e| path::join(&d.at, &e.name) == to),
            // From the file manager
            None => self.side == Side::Server && drop.formats().contains_type(gdk::FileList::static_type()),
        }
    }
}

pub fn copy_word(side: Side) -> String {
    if side == Side::Pc { t("Upload") } else { t("Download") }
}

fn drop_target(pane: &Weak<Pane>, place: Place) -> gtk::DropTarget {
    let target = gtk::DropTarget::new(glib::Type::INVALID, gdk::DragAction::COPY);
    target.set_types(&[glib::BoxedAnyObject::static_type(), gdk::FileList::static_type()]);
    let (p, to) = (pane.clone(), place.clone());
    target.connect_accept(move |_, drop| p.upgrade().is_some_and(|p| p.accepts(drop, &to)));
    let p = pane.clone();
    target.connect_drop(move |_, value, _, _| {
        let Some(p) = p.upgrade() else { return false };
        let Some(owner) = p.owner.upgrade() else { return false };
        p.drop_note.set_visible(false);
        let Some(to) = p.folder_of(&place) else { return false };
        let inside = owner.dragged.borrow_mut().take();
        if let Some(d) = inside {
            if d.from == p.side {
                owner.move_to(&p, d.at, d.what.into_iter().map(|e| e.name).collect(), to, false);
                return true;
            }
            owner.copy(d.from, d.at, d.what, to);
        } else if let Ok(files) = value.get::<gdk::FileList>() {
            let paths: Vec<_> = files.files().iter().filter_map(|f| f.path()).collect();
            if paths.is_empty() {
                owner.say(&t("Only files on this PC can be uploaded."));
                return false;
            }
            owner.upload(paths, to);
        }
        true
    });
    target
}

fn factory(pane: &Weak<Pane>, shown: &Rc<RefCell<HashMap<gtk::ListItem, Rc<Widgets>>>>) -> gtk::SignalListItemFactory {
    let factory = gtk::SignalListItemFactory::new();
    let (all, p) = (shown.clone(), pane.clone());
    factory.connect_setup(move |_, item| {
        let item = item.downcast_ref::<gtk::ListItem>().expect("is one");
        let w = Rc::new(Widgets {
            root: hbox(11),
            check: gtk::CheckButton::builder().valign(Align::Center).focusable(false).build(),
            icon: gtk::Image::new(),
            title: line("", &[]),
            facts: line("", &["caption", "dim-label", "numeric"]),
            more: gtk::Button::builder().icon_name("view-more-symbolic").css_classes(["flat", "circular"]).valign(Align::Center).tooltip_text(t("More")).build(),
            row: RefCell::new(None),
        });
        w.root.set_height_request(40);
        // Only if it tells more than what can be read anyway.
        w.title.set_has_tooltip(true);
        let me = Rc::downgrade(&w);
        w.title.connect_query_tooltip(move |l, _, _, _, tip| {
            let Some(row) = me.upgrade().and_then(|w| w.row.borrow().clone()) else { return false };
            let text = match &row.entry.link {
                Some(to) if !to.is_empty() => f("{0}, link to {1}", &[&visible(&row.entry.name), &visible(to)]),
                _ if l.layout().is_ellipsized() => visible(&row.entry.name),
                _ => return false,
            };
            tip.set_text(Some(&text));
            true
        });
        let names = vbox(0);
        names.set_hexpand(true);
        names.set_valign(Align::Center);
        names.append(&w.title);
        names.append(&w.facts);
        for x in [w.check.upcast_ref::<gtk::Widget>(), w.icon.upcast_ref(), names.upcast_ref(), w.more.upcast_ref()] {
            w.root.append(x);
        }
        let entry = |w: &Weak<Widgets>| w.upgrade().and_then(|w| w.row.borrow().as_ref().map(|r| r.entry.clone()));
        let (me, pane) = (Rc::downgrade(&w), p.clone());
        w.check.connect_toggled(move |c| {
            if let (Some(p), Some(e)) = (pane.upgrade(), entry(&me)) {
                p.tick(&e.name, c.is_active());
            }
        });
        let (me, pane) = (Rc::downgrade(&w), p.clone());
        w.more.connect_clicked(move |_| {
            if let (Some(p), Some(w)) = (pane.upgrade(), me.upgrade()) {
                p.open_menu(&w, None);
            }
        });
        let right = gtk::GestureClick::builder().button(gdk::BUTTON_SECONDARY).build();
        let (me, pane) = (Rc::downgrade(&w), p.clone());
        right.connect_pressed(move |g, _, x, y| {
            if let (Some(p), Some(w)) = (pane.upgrade(), me.upgrade()) {
                g.set_state(gtk::EventSequenceState::Claimed);
                p.open_menu(&w, Some((x, y)));
            }
        });
        w.root.add_controller(right);
        let double = gtk::GestureClick::builder().button(gdk::BUTTON_PRIMARY).propagation_phase(gtk::PropagationPhase::Capture).build();
        let (me, pane) = (Rc::downgrade(&w), p.clone());
        double.connect_pressed(move |g, n, _, _| {
            let (Some(p), Some(e)) = (pane.upgrade(), entry(&me)) else { return };
            let keys = g.current_event_state();
            let range = keys.contains(gdk::ModifierType::SHIFT_MASK);
            if range || keys.contains(gdk::ModifierType::CONTROL_MASK) {
                // Neither the row nor its tick shall see this click as well.
                g.set_state(gtk::EventSequenceState::Claimed);
                if !p.just_moved() {
                    p.clicked_with(&e.name, range);
                }
                return;
            }
            if n == 2 && e.kind == Kind::File && !p.just_moved() {
                let (at, to) = (p.path(), p.owner.upgrade().map(|o| o.other(&p).path()).unwrap_or_default());
                // Both clicks have also changed the tick. That should be over first.
                glib::timeout_add_local_once(Duration::from_millis(200), move || {
                    p.untick();
                    p.with_owner(|o| o.copy(p.side, at, vec![e], to));
                });
            }
        });
        w.root.add_controller(double);

        let drag = gtk::DragSource::builder().actions(gdk::DragAction::COPY).build();
        let (me, pane) = (Rc::downgrade(&w), p.clone());
        drag.connect_prepare(move |_, _, _| {
            let (p, e) = (pane.upgrade()?, entry(&me)?);
            let owner = p.owner.upgrade()?;
            let picked = p.picked();
            let what = if picked.iter().any(|x| x.name == e.name) { picked } else { vec![e] };
            let what: Vec<Entry> = what.into_iter().filter(|e| e.kind != Kind::Other).collect();
            if what.is_empty() {
                return None;
            }
            let ours = gdk::ContentProvider::for_value(&glib::BoxedAnyObject::new(()).to_value());
            let content = if p.side == Side::Pc {
                let files: Vec<gio::File> = what.iter().map(|e| gio::File::for_path(p.inside(&e.name))).collect();
                gdk::ContentProvider::new_union(&[ours, gdk::ContentProvider::for_value(&gdk::FileList::from_array(&files).to_value())])
            } else {
                ours
            };
            owner.dragged.replace(Some(Dragged { from: p.side, at: p.path(), what }));
            Some(content)
        });
        let pane = p.clone();
        drag.connect_drag_begin(move |_, drag| {
            let Some(o) = pane.upgrade().and_then(|p| p.owner.upgrade()) else { return };
            let text = match o.dragged.borrow().as_ref().map(|d| d.what.as_slice()) {
                Some([one]) => visible(&one.name),
                Some(all) => f("{0:N0} items", &[&all.len()]),
                None => return,
            };
            let l = line(&text, &["drop-note"]);
            l.set_max_width_chars(30);
            if let Ok(icon) = gtk::DragIcon::for_drag(drag).downcast::<gtk::DragIcon>() {
                icon.set_child(Some(&l));
            }
        });
        let pane = p.clone();
        let over = move || {
            if let Some(o) = pane.upgrade().and_then(|p| p.owner.upgrade()) {
                // A drop that is just being handled takes it itself.
                glib::idle_add_local_once(move || drop(o.dragged.take()));
            }
        };
        let over = Rc::new(over);
        let o = over.clone();
        drag.connect_drag_end(move |_, _, _| o());
        drag.connect_drag_cancel(move |_, _, _| {
            over();
            false
        });
        w.root.add_controller(drag);
        w.root.add_controller(drop_target(&p, Place::Row(Rc::downgrade(&w))));
        item.set_child(Some(&w.root));
        all.borrow_mut().insert(item.clone(), w);
    });
    let (all, p) = (shown.clone(), pane.clone());
    factory.connect_bind(move |_, item| {
        let item = item.downcast_ref::<gtk::ListItem>().expect("is one");
        let (Some(w), Some(p)) = (all.borrow().get(item).cloned(), p.upgrade()) else { return };
        let row = item.item().and_downcast::<glib::BoxedAnyObject>().expect("is one").borrow::<Rc<Row>>().clone();
        // Setting the tick must not count as a click.
        w.row.replace(None);
        let e = &row.entry;
        p.show_tick(&w, &row);
        w.check.update_property(&[gtk::accessible::Property::Label(&f("Select {0}", &[&e.name.as_str()]))]);
        let folder = e.kind == Kind::Folder;
        w.icon.set_icon_name(Some(if folder { "folder-symbolic" } else { "text-x-generic-symbolic" }));
        w.icon.set_css_classes(&[if folder { "folder" } else { "dim-label" }]);
        if folder { w.root.add_css_class("into") } else { w.root.remove_css_class("into") }
        w.title.set_text(&visible(&e.name));
        w.facts.set_text(&row.facts);
        w.facts.set_visible(!row.facts.is_empty());
        w.row.replace(Some(row));
    });
    let all = shown.clone();
    factory.connect_unbind(move |_, item| {
        if let Some(w) = item.downcast_ref::<gtk::ListItem>().and_then(|i| all.borrow().get(i).cloned()) {
            w.row.replace(None);
        }
    });
    let all = shown.clone();
    factory.connect_teardown(move |_, item| {
        all.borrow_mut().remove(item.downcast_ref::<gtk::ListItem>().expect("is one"));
    });
    factory
}

/// Names come from the server. Control characters and those that turn the direction of the text around could make
/// `exe.jpg` out of `gpj.exe`.
pub fn visible(name: &str) -> String {
    name.chars().map(|c| if c.is_control() || matches!(c, '\u{061C}' | '\u{2028}' | '\u{2029}' | '\u{200E}' | '\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}') { '\u{FFFD}' } else { c }).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_cannot_deceive() {
        assert_eq!(visible("a\u{202E}gpj.exe"), "a\u{FFFD}gpj.exe");
        assert_eq!(visible("two\nlines"), "two\u{FFFD}lines");
        assert_eq!(visible("Bücher 日本.txt"), "Bücher 日本.txt");
    }
}
