//! The page of a connected server: this PC on the left, the server on the right, and the blue bar below.

use super::pane::{visible, Dragged, Pane, Side};
use super::widgets::*;
use super::{compare, run, Question, Session, Ui};
use crate::art::{icon, Icon, Ring};
use crate::l10n::{f, t};
use crate::text;
use adw::prelude::*;
use ftp_core::{local, path, Edit, Entry, Error, Kind, Order, Progress, Speed, Summary};
use gtk::{gio, glib, Align, Orientation};
use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};
use std::rc::{Rc, Weak};
use std::sync::Arc;
use std::time::{Duration, Instant};
use futures_util::future::{select, Either};
use tokio::sync::Notify;

/// A file of the server that is open in a program.
struct Open {
    edit: Arc<Edit>,
    name: String,
    trouble: RefCell<Option<String>>,
    /// The user has agreed to lose what is not on the server.
    discard: Cell<bool>,
    closed: Cell<bool>,
    /// Ends the waiting for the next save.
    end: Notify,
}

/// Something that is being deleted.
struct Removal {
    side: Side,
    at: String,
    what: Vec<Entry>,
    progress: Progress,
    since: Instant,
}

/// Most things are gone before it could be read that they are being deleted.
const PATIENCE: Duration = Duration::from_millis(300);

/// Endings of programs. A name on a server is quickly read wrong, and some desktops start these right away.
const PROGRAMS: [&str; 16] = ["appimage", "bin", "com", "deb", "desktop", "exe", "flatpak", "flatpakref", "flatpakrepo", "jar", "jnlp", "lnk", "msi", "rpm", "run", "scr"];

/// Whether opening this could start it, judging by its name and what is in it.
fn is_program(file: &Path) -> bool {
    let by_name = file.extension().is_some_and(|e| PROGRAMS.contains(&e.to_string_lossy().to_lowercase().as_str()));
    let content = gio::File::for_path(file).query_info("standard::content-type", gio::FileQueryInfoFlags::NONE, gio::Cancellable::NONE).ok().and_then(|i| i.content_type());
    by_name || content.is_some_and(|c| gio::content_type_can_be_executable(&c) && !gio::content_type_is_a(&c, "text/plain") || ["java-archive", "x-msi", "x-ms-shortcut", "portable-executable"].iter().any(|p| c.contains(p)))
}

struct Foot {
    root: gtk::Box,
    separator: gtk::Separator,
    say: gtk::Box,
    ring: Ring,
    ring_box: gtk::Overlay,
    /// While nobody knows how much there is to do.
    spinner: gtk::Spinner,
    percent: gtk::Label,
    head: gtk::Label,
    sub: gtk::Label,
    show: gtk::Button,
    stop: gtk::Button,
    retry: gtk::Button,
}

pub struct ServerPage {
    pub page: adw::NavigationPage,
    pub session: Rc<Session>,
    pub pc_home: String,
    pub dragged: RefCell<Option<Dragged>>,
    ui: Weak<Ui>,
    pc: Rc<Pane>,
    srv: Rc<Pane>,
    sides: gtk::Box,
    switches: [gtk::ToggleButton; 2],
    banners: gtk::Box,
    foot: Foot,
    speed: RefCell<Speed>,
    finished: Cell<(usize, usize)>,
    open: RefCell<Vec<Rc<Open>>>,
    removals: RefCell<Vec<Rc<Removal>>>,
    /// One after the other, or they would get in each other's way.
    remover: tokio::sync::Mutex<()>,
    /// How much the last one has deleted, until something else happens.
    removed: Cell<Option<u64>>,
    narrow: Cell<bool>,
    alive: Cell<bool>,
}

fn foot(page: &Weak<ServerPage>, s: &Session) -> Foot {
    let root = hbox(16);
    root.set_css_classes(&["stage", "foot"]);
    let inner = |w: &gtk::Box| {
        w.set_margin_start(18);
        w.set_margin_end(18);
        w.set_margin_top(12);
        w.set_margin_bottom(12);
    };
    let who = hbox(14);
    inner(&who);
    who.set_margin_end(0);
    who.append(&icon(Icon::Server(s.server.color), 42));
    let names = vbox(0);
    names.set_valign(Align::Center);
    let name = line(&s.server.name, &["name"]);
    name.set_max_width_chars(22);
    names.append(&name);
    names.append(&line(&text::connection(s.spoken), &["soft", "caption"]));
    who.append(&names);
    root.append(&who);
    let separator = gtk::Separator::builder().orientation(Orientation::Vertical).margin_top(14).margin_bottom(14).build();
    root.append(&separator);
    let say = hbox(14);
    inner(&say);
    say.set_margin_start(0);
    say.set_hexpand(true);
    let ring = Ring::new(56, 5.0);
    let percent = gtk::Label::builder().css_classes(["percent", "numeric"]).build();
    let ring_box = gtk::Overlay::builder().child(&ring.widget).valign(Align::Center).build();
    ring_box.add_overlay(&percent);
    say.append(&ring_box);
    let spinner = gtk::Spinner::builder().width_request(32).height_request(32).margin_start(6).margin_end(6).valign(Align::Center).halign(Align::Start).visible(false).build();
    say.append(&spinner);
    let words = vbox(0);
    words.set_hexpand(true);
    words.set_valign(Align::Center);
    let head = wrapped("", &["big"]);
    let sub = wrapped("", &["soft", "numeric"]);
    sub.set_lines(2);
    sub.set_ellipsize(gtk::pango::EllipsizeMode::End);
    words.append(&head);
    words.append(&sub);
    say.append(&words);
    root.append(&say);
    let buttons = hbox(8);
    let show = button(&t("Transfers"), &["glass"], on(page, |p| p.with_ui(|ui| ui.show_transfers())));
    let stop = button(&t("Stop"), &["glass"], on(page, |p| p.stop()));
    let retry = button(&t("Try again"), &["main"], on(page, |p| p.session.queue.retry_all()));
    for b in [&show, &stop, &retry] {
        buttons.append(b);
    }
    say.append(&buttons);
    Foot { root, separator, say, ring, ring_box, spinner, percent, head, sub, show, stop, retry }
}

impl ServerPage {
    pub fn new(ui: &Rc<Ui>, session: Rc<Session>) -> Rc<Self> {
        let pc_home = match &ui.demo {
            Some(d) => d.join("PC"),
            None => glib::home_dir(),
        };
        let pc_home = pc_home.to_str().unwrap_or("/").to_string();
        let page = Rc::new_cyclic(|weak: &Weak<ServerPage>| {
            let pc = Pane::new(weak, Side::Pc, pc_home.clone(), Icon::Pc);
            let srv = Pane::new(weak, Side::Server, session.start.clone(), Icon::Server(session.server.color));
            let b = vbox(12);
            margins(&b, 20, 4);
            let sides = hbox(0);
            sides.add_css_class("sides");
            sides.set_homogeneous(true);
            let switches = [t("This PC"), t("Server")].map(|name| gtk::ToggleButton::builder().label(name).build());
            switches[1].set_group(Some(&switches[0]));
            switches[1].set_active(true);
            for s in &switches {
                sides.append(s);
                let go = on(weak, |p| p.arrange());
                s.connect_toggled(move |_| go());
            }
            sides.set_visible(false);
            b.append(&sides);
            let banners = vbox(8);
            banners.set_visible(false);
            b.append(&banners);
            let panes = hbox(12);
            panes.set_homogeneous(true);
            panes.set_vexpand(true);
            panes.append(&pc.root);
            panes.append(&srv.root);
            b.append(&panes);
            let foot = foot(weak, &session);
            b.append(&foot.root);

            let menu = gio::Menu::new();
            let first = gio::Menu::new();
            first.append(Some(&t("Refresh")), Some("app.refresh"));
            first.append(Some(&t("Compare folders")), Some("app.compare"));
            first.append(Some(&t("Show hidden files")), Some("app.hidden"));
            for m in [&first, &super::last_menu()] {
                menu.append_section(None, m);
            }
            let (page, header) = super::widgets::page("server", &b, &menu);
            // Going back means disconnecting. That may need a question first, and should not happen by a slip.
            page.set_can_pop(false);
            header.pack_start(&symbol("go-previous-symbolic", &t("Disconnect"), on(weak, |p| p.with_ui(|ui| ui.disconnect()))));
            Self {
                page, session, pc_home, dragged: Default::default(), ui: Rc::downgrade(ui), pc, srv, sides, switches, banners, foot, speed: Default::default(), finished: Default::default(), open: Default::default(), removals: Default::default(), remover: Default::default(), removed: Cell::new(None), narrow: Cell::new(false),
                alive: Cell::new(true),
            }
        });
        page.show_foot(&Summary::default());
        let p = page.clone();
        spawn(async move { p.pc.load(p.pc.path(), true).await });
        let p = page.clone();
        spawn(async move {
            p.srv.load(p.srv.path(), true).await;
            p.srv.focus();
            let weak = Rc::downgrade(&p);
            drop(p);
            // Some servers hang up after a minute without a word.
            loop {
                glib::timeout_future(Duration::from_secs(30)).await;
                let Some(browser) = weak.upgrade().filter(|p| p.alive.get()).map(|p| p.session.browser.clone()) else { return };
                run(async move { browser.keep_alive().await }).await;
            }
        });
        page
    }

    fn with_ui(&self, f: impl FnOnce(&Rc<Ui>)) {
        if let Some(ui) = self.ui.upgrade() {
            f(&ui)
        }
    }

    pub fn say(&self, text: &str) {
        self.with_ui(|ui| ui.say(text));
    }

    pub fn other(&self, pane: &Rc<Pane>) -> Rc<Pane> {
        if pane.side == Side::Pc { self.srv.clone() } else { self.pc.clone() }
    }

    pub fn set_narrow(&self, narrow: bool) {
        self.narrow.set(narrow);
        self.sides.set_visible(narrow);
        let o = if narrow { Orientation::Vertical } else { Orientation::Horizontal };
        self.foot.root.set_orientation(o);
        self.foot.root.set_spacing(if narrow { 0 } else { 16 });
        // As high as with the ring, so that nothing above moves when a transfer begins.
        self.foot.root.set_height_request(if narrow { -1 } else { 80 });
        self.foot.separator.set_visible(!narrow);
        self.foot.say.set_margin_start(if narrow { 18 } else { 0 });
        self.foot.say.set_margin_top(if narrow { 0 } else { 12 });
        self.foot.say.set_orientation(o);
        self.arrange();
    }

    /// A narrow window has room for one side only.
    fn arrange(&self) {
        let narrow = self.narrow.get();
        for (p, s) in [&self.pc, &self.srv].into_iter().zip(&self.switches) {
            p.root.set_visible(!narrow || s.is_active());
            p.set_narrow(narrow);
        }
        self.show_foot(&self.session.queue.summary());
    }

    pub fn show_hidden(&self, on: bool) {
        self.pc.set_hidden(on);
        self.srv.set_hidden(on);
    }

    pub fn refresh(&self) {
        self.pc.reload();
        self.srv.reload();
    }

    // ---- The blue bar

    pub fn transfers_changed(&self) {
        let s = self.session.queue.summary();
        let now = (s.finished, s.files);
        if self.finished.replace(now) != now && s.finished > 0 {
            if s.ups > 0 {
                self.srv.reload_soon();
            }
            if s.ups < s.files {
                self.pc.reload_soon();
            }
        }
        self.show_foot(&s);
    }

    fn show_foot(&self, s: &Summary) {
        let foot = &self.foot;
        let busy = s.active > 0;
        if s.is_busy() {
            self.removed.take();
        }
        let gone = self.removals.borrow().iter().filter(|r| r.since.elapsed() >= PATIENCE).map(|r| r.progress.done()).reduce(|a, b| a + b);
        let gone_text = |n: u64| f("{0:N0} deleted", &[&(n as usize)]);
        let part = if s.total > 0 { s.done as f64 / s.total as f64 } else { 0.0 };
        foot.ring.set(part);
        foot.percent.set_text(&text::percent(part));
        foot.ring_box.set_visible(busy && !(self.narrow.get() && s.lost));
        let (mut bad, mut retry) = (false, false);
        let (head, sub) = if s.lost {
            bad = true;
            (t("Connection lost"), t("Reconnecting"))
        } else if busy {
            let speed = self.speed.borrow_mut().note(Instant::now(), s.done);
            let head = if s.ups == s.files { t("Uploading") } else if s.ups == 0 { t("Downloading") } else { t("Transferring") };
            let mut sub = f("{0} of {1} files", &[&s.finished, &s.files]);
            if let Some(left) = s.total.saturating_sub(s.done).checked_div(speed) {
                sub = format!("{sub} · {}, {}", f("{0} per second", &[&text::size(speed)]), text::left(Duration::from_secs(left)));
            }
            if let Some(n) = gone {
                sub = format!("{sub} · {}", gone_text(n));
            }
            (head, sub)
        } else if s.preparing > 0 {
            (t("Getting ready"), String::new())
        } else if let Some(n) = gone {
            (t("Deleting"), if n > 0 { gone_text(n) } else { String::new() })
        } else if let Some((name, e)) = &s.trouble {
            (bad, retry) = (true, true);
            let head = if s.failed == 1 { t("1 file not transferred") } else { f("{0} files not transferred", &[&s.failed]) };
            (head, format!("{}: {}", visible(name), text::error(e)))
        } else if s.stopped > 0 {
            retry = true;
            (t("Stopped"), f("{0} of {1} files", &[&(s.finished - s.stopped), &s.files]))
        } else if let Some(n) = self.removed.get() {
            (t("Deleted"), if n == 1 { t("1 item") } else { f("{0:N0} items", &[&(n as usize)]) })
        } else if s.files > 0 {
            (t("All transferred"), text::files(s.files))
        } else if self.narrow.get() {
            // The other side cannot be seen, so nothing can be dragged there.
            (t("Tick files to copy them"), String::new())
        } else {
            (t("Drag files to the other side"), String::new())
        };
        let spin = gone.is_some() && !s.is_busy() && !s.lost;
        foot.spinner.set_visible(spin);
        foot.spinner.set_spinning(spin);
        if !busy {
            self.speed.take();
        }
        for (l, text) in [(&foot.head, &head), (&foot.sub, &sub)] {
            if l.text() != text.as_str() {
                l.set_text(text);
            }
        }
        foot.sub.set_visible(!sub.is_empty());
        if bad { foot.root.add_css_class("bad") } else { foot.root.remove_css_class("bad") }
        foot.show.set_visible(!self.session.queue.is_empty());
        foot.stop.set_visible(s.is_busy() || gone.is_some());
        foot.retry.set_visible(retry);
    }

    /// Everything that is shown there.
    fn stop(&self) {
        self.session.queue.stop_all();
        self.stop_removing();
    }

    /// Whatever goes into a folder that is being deleted would be deleted with it. Says so, and returns whether it is.
    pub fn is_going(&self, side: Side, path: &str) -> bool {
        let below = |r: &Rc<Removal>| r.side == side && r.what.iter().any(|e| path::join(&r.at, &e.name).as_str() == path || path.strip_prefix(&path::join(&r.at, &e.name)).is_some_and(|rest| rest.starts_with('/')));
        let going = self.removals.borrow().iter().any(below);
        if going {
            self.say(&t("This is just being deleted."));
        }
        going
    }

    fn stop_removing(&self) {
        self.removals.borrow().iter().for_each(|r| r.progress.cancel());
    }

    // ---- Transferring

    /// Copies what is ticked to the folder that is open on the other side.
    pub fn copy_picked(self: &Rc<Self>, from: &Rc<Pane>) {
        let (at, what, to) = (from.path(), from.picked(), self.other(from).path());
        from.untick();
        self.copy(from.side, at, what, to);
    }

    pub fn copy(self: &Rc<Self>, from: Side, at: String, what: Vec<Entry>, to: String) {
        if what.is_empty() {
            return;
        }
        if from == Side::Pc {
            self.upload(what.iter().map(|e| PathBuf::from(path::join(&at, &e.name))).collect(), to);
        } else {
            self.order(Order::Down { from: at, what, to: to.into() });
        }
    }

    pub fn upload(self: &Rc<Self>, what: Vec<PathBuf>, to: String) {
        self.order(Order::Up { what, to });
    }

    pub fn order(self: &Rc<Self>, order: Order) {
        let targets: Vec<(Side, String)> = match &order {
            Order::Up { what, to } => what.iter().filter_map(|p| Some((Side::Server, path::join(to, p.file_name()?.to_str()?)))).collect(),
            Order::Down { from, what, to } => what.iter().flat_map(|e| [(Side::Pc, path::join(&to.to_string_lossy(), &e.name)), (Side::Server, path::join(from, &e.name))]).collect(),
            // Whoever picked them has looked at that.
            Order::Picked(_) => Vec::new(),
        };
        if targets.iter().any(|(side, path)| self.is_going(*side, path)) {
            return;
        }
        let (queue, page) = (self.session.queue.clone(), self.clone());
        spawn(async move {
            if let Err(e) = run(async move { queue.add(order).await }).await {
                page.say(&text::error(&e));
            }
        });
    }

    /// Compares the two folders that are open.
    pub fn compare(self: &Rc<Self>) {
        let folder = |p: &Rc<Pane>| compare::Folder { at: p.path(), what: p.all_shown() };
        self.with_ui(|ui| compare::open(self, &ui.window, folder(&self.pc), folder(&self.srv)));
    }

    // ---- Names and folders

    /// Moves things to another folder on the same side.
    pub fn move_to(self: &Rc<Self>, pane: &Rc<Pane>, from: String, names: Vec<String>, to: String, back: bool) {
        if names.is_empty() || from == to || names.iter().any(|n| self.is_going(pane.side, &path::join(&from, n)) || self.is_going(pane.side, &path::join(&to, n))) {
            return;
        }
        // Every save goes to where the file was opened.
        let open = self.open.borrow().iter().find(|o| pane.side == Side::Server && names.iter().any(|n| {
            let moved = path::join(&from, n);
            o.edit.path() == moved || o.edit.path().strip_prefix(&moved).is_some_and(|r| r.starts_with('/'))
        })).map(|o| o.name.clone());
        if let Some(name) = open {
            return self.say(&f("{0} is still open for editing.", &[&name]));
        }
        let (page, pane) = (self.clone(), pane.clone());
        spawn(async move {
            let (a, b, all) = (from.clone(), to.clone(), names.clone());
            let result = match pane.side {
                Side::Pc => gio::spawn_blocking(move || local::move_into(Path::new(&a), &all, Path::new(&b))).await.expect("does not panic"),
                Side::Server => {
                    let browser = page.session.browser.clone();
                    run(async move { browser.move_into(&a, &all, &b).await }).await
                }
            };
            match result {
                Err(e) => page.say(&text::error(&e)),
                Ok(stay) => {
                    let moved: Vec<String> = names.into_iter().filter(|n| !stay.contains(n)).collect();
                    if let Some(first) = stay.first() {
                        page.say(&if stay.len() == 1 { f("{0} already exists there.", &[&visible(first)]) } else { f("{0:N0} items already exist there.", &[&stay.len()]) });
                    }
                    if !moved.is_empty() && !back {
                        let there = match path::name(&to) { "" => "/", name => name };
                        let text = f("Moved to {0}", &[&visible(there)]);
                        let (weak, pane) = (Rc::downgrade(&page), Rc::downgrade(&pane));
                        page.with_ui(|ui| ui.say_undo(&text, move || {
                            if let (Some(page), Some(pane)) = (weak.upgrade(), pane.upgrade()) {
                                page.move_to(&pane, to.clone(), moved.clone(), from.clone(), true);
                            }
                        }));
                    }
                }
            }
            pane.load(pane.path(), false).await;
        });
    }

    /// Asks for a name until there is a usable one.
    async fn ask_name(&self, pane: &Rc<Pane>, title: String, label: String, ok: String, old: &str) -> Option<String> {
        let ui = self.ui.upgrade()?;
        let entry = adw::EntryRow::builder().title(label).activates_default(true).use_markup(false).build();
        entry.set_text(old);
        // The part before the dot is what people want to change.
        let stem = old.rfind('.').filter(|d| *d > 0).map_or(-1, |d| old[..d].chars().count() as i32);
        let list = gtk::ListBox::builder().selection_mode(gtk::SelectionMode::None).css_classes(["boxed-list"]).build();
        list.append(&entry);
        let b = vbox(8);
        b.append(&list);
        let note = wrapped("", &["caption", "warning"]);
        b.append(&note);
        let (e, p, old) = (entry.clone(), pane.clone(), old.to_string());
        let watch: Box<dyn FnOnce(Rc<dyn Fn(bool)>)> = Box::new(move |ready| {
            let check = move |e: &adw::EntryRow| {
                let name = e.text().trim().to_string();
                let trouble = if name.contains('/') {
                    t("A name cannot contain a slash.")
                } else if !name.is_empty() && !path::is_safe_name(&name) {
                    t("This name cannot be used.")
                } else if name != old && p.has(&name) {
                    t("This name already exists.")
                } else {
                    String::new()
                };
                let fine = trouble.is_empty();
                // Allowed, but whoever does it by accident would think the file is gone.
                note.set_text(&if fine && name.starts_with('.') && !old.starts_with('.') { t("Files with a dot at the start are hidden.") } else { trouble });
                ready(fine && !name.is_empty() && name != old);
            };
            check(&e);
            e.connect_changed(check);
        });
        let e = entry.clone();
        entry.connect_map(move |_| {
            let e = e.clone();
            glib::idle_add_local_once(move || e.select_region(0, stem));
        });
        let ok = ui.ask(Question { title, ok, extra: Some(b.upcast()), focus: Some(entry.clone().upcast()), watch: Some(watch), ..Default::default() }).await;
        ok.then(|| entry.text().trim().to_string())
    }

    pub fn new_folder(self: &Rc<Self>, pane: &Rc<Pane>) {
        // The user could go somewhere else in the meantime.
        let (page, pane, at) = (self.clone(), pane.clone(), pane.path());
        spawn(async move {
            let Some(name) = page.ask_name(&pane, t("New folder"), t("Name"), t("Create"), "").await else { return };
            let new = path::join(&at, &name);
            if page.is_going(pane.side, &new) {
                return;
            }
            let result = match pane.side {
                Side::Pc => local::create_folder(Path::new(&new)),
                Side::Server => {
                    let browser = page.session.browser.clone();
                    run(async move { browser.create_folder(&new).await }).await
                }
            };
            page.report(&pane, result);
        });
    }

    pub fn rename(self: &Rc<Self>, pane: &Rc<Pane>) {
        let picked = pane.picked();
        let [entry] = picked.as_slice() else { return };
        let (page, pane, old, at) = (self.clone(), pane.clone(), entry.name.clone(), pane.path());
        spawn(async move {
            let Some(name) = page.ask_name(&pane, t("Rename"), t("New name"), t("Rename"), &old).await else { return };
            let (from, to) = (path::join(&at, &old), path::join(&at, &name));
            if page.is_going(pane.side, &from) || page.is_going(pane.side, &to) {
                return;
            }
            let result = match pane.side {
                Side::Pc => local::rename(Path::new(&from), Path::new(&to)),
                Side::Server => {
                    let browser = page.session.browser.clone();
                    run(async move { browser.rename(&from, &to).await }).await
                }
            };
            pane.untick();
            page.report(&pane, result);
        });
    }

    fn report(&self, pane: &Rc<Pane>, result: ftp_core::Result<()>) {
        if let Err(e) = result {
            self.say(&text::error(&e));
        }
        pane.reload();
    }

    pub fn delete(self: &Rc<Self>, pane: &Rc<Pane>) {
        let what = pane.picked();
        if what.is_empty() {
            return;
        }
        // Together with the names. A moment later, another folder could be open.
        let (page, pane, at) = (self.clone(), pane.clone(), pane.path());
        spawn(async move {
            let Some(ui) = page.ui.upgrade() else { return };
            // The trash gives everything back, so only servers need a question.
            if pane.side == Side::Server {
                let title = if let [one] = what.as_slice() { f("Delete {0}?", &[&visible(&one.name)]) } else { f("Delete {0} items?", &[&what.len()]) };
                let mut text = t("This cannot be undone.");
                if what.iter().any(|e| e.kind == Kind::Folder && e.link.is_none()) {
                    text = format!("{} {text}", t("Folders are deleted with everything in them."));
                }
                if what.len() > 1 {
                    let names: Vec<String> = what.iter().take(5).map(|e| visible(&e.name)).collect();
                    text = format!("{}{}\n\n{text}", names.join(", "), if what.len() > 5 { " …" } else { "" });
                }
                if !ui.ask(Question { title, text, ok: t("Delete"), danger: true, ..Default::default() }).await {
                    return;
                }
            }
            // From here on, everybody can go on working. What is ticked next has nothing to do with this.
            pane.untick();
            let result = page.remove(pane.side, at.clone(), what).await;
            match result {
                Ok(()) if pane.side == Side::Pc => page.say(&t("Moved to the trash")),
                Ok(()) => {}
                Err(Error::Cancelled) => page.say(&t("Stopped")),
                Err(e) => page.say(&text::error(&e)),
            }
            if pane.path() == at {
                pane.load(at, false).await;
            }
        });
    }

    /// Deletes, and shows it in the blue bar meanwhile.
    async fn remove(&self, side: Side, at: String, mut what: Vec<Entry>) -> ftp_core::Result<()> {
        // It is still in the list until it is gone.
        what.retain(|e| !self.removals.borrow().iter().any(|r| r.side == side && r.at == at && r.what.iter().any(|x| x.name == e.name)));
        if what.is_empty() {
            return Ok(());
        }
        let removal = Rc::new(Removal { side, at, what, progress: Progress::default(), since: Instant::now() });
        self.removals.borrow_mut().push(removal.clone());
        self.removed.take();
        let work = async {
            let _turn = self.remover.lock().await;
            let r = &removal;
            if side == Side::Server {
                let (browser, at, what, progress) = (self.session.browser.clone(), r.at.clone(), r.what.clone(), r.progress.clone());
                return run(async move { browser.remove(&at, &what, &progress).await }).await;
            }
            for e in &r.what {
                if r.progress.is_cancelled() {
                    return Err(Error::Cancelled);
                }
                // Never deletes for good instead: nobody was asked about that.
                gio::File::for_path(path::join(&r.at, &e.name)).trash_future(glib::Priority::DEFAULT).await.map_err(|e| Error::Local(std::io::Error::other(e.message().to_string())))?;
            }
            Ok(())
        };
        let follow = async {
            loop {
                self.show_foot(&self.session.queue.summary());
                glib::timeout_future(Duration::from_millis(150)).await;
            }
        };
        let result = match select(std::pin::pin!(work), std::pin::pin!(follow)).await {
            Either::Left((result, _)) => result,
            Either::Right((never, _)) => never,
        };
        self.removals.borrow_mut().retain(|r| !Rc::ptr_eq(r, &removal));
        // Files on this PC have a trash, and that has its own message.
        if result.is_ok() && side == Side::Server {
            self.removed.set(Some(removal.progress.done()));
        }
        self.show_foot(&self.session.queue.summary());
        result
    }

    pub fn permissions(self: &Rc<Self>, pane: &Rc<Pane>) {
        let picked = pane.picked();
        let [entry] = picked.as_slice() else { return };
        let Some(mode) = entry.mode else {
            self.say(&t("The server does not tell the permissions of this file."));
            return;
        };
        let (page, pane, entry, at) = (self.clone(), pane.clone(), entry.clone(), pane.path());
        spawn(async move {
            let Some(ui) = page.ui.upgrade() else { return };
            let bits = Rc::new(Cell::new(mode & 0o777));
            let grid = gtk::Grid::builder().row_spacing(8).column_spacing(8).column_homogeneous(true).css_classes(["card"]).build();
            let number = gtk::Label::builder().css_classes(["dim-label", "numeric"]).build();
            let warning = wrapped("", &["caption", "warning"]);
            let folder = entry.kind == Kind::Folder;
            let show = {
                let (bits, number, warning) = (bits.clone(), number.clone(), warning.clone());
                Rc::new(move || {
                    number.set_text(&format!("{:03o}", bits.get()));
                    warning.set_text(&if bits.get() & 0o002 == 0 { String::new() } else { t("Everyone can change this.") });
                })
            };
            let columns = [(4, t("Read")), (2, t("Write")), (1, if folder { t("Open") } else { t("Run") })];
            for (x, (_, name)) in columns.iter().enumerate() {
                grid.attach(&gtk::Label::builder().label(name).css_classes(["caption", "dim-label"]).margin_top(8).build(), x as i32 + 1, 0, 1, 1);
            }
            for (y, (shift, who)) in [(6, t("Owner")), (3, t("Group")), (0, t("Others"))].into_iter().enumerate() {
                let l = label(&who, &[]);
                l.set_margin_start(14);
                l.set_margin_bottom(if y == 2 { 10 } else { 0 });
                grid.attach(&l, 0, y as i32 + 1, 1, 1);
                for (x, (bit, name)) in columns.iter().enumerate() {
                    let bit = bit << shift;
                    let c = gtk::CheckButton::builder().halign(Align::Center).active(mode & bit != 0).margin_bottom(if y == 2 { 10 } else { 0 }).build();
                    c.update_property(&[gtk::accessible::Property::Label(&format!("{who}: {name}"))]);
                    let (bits, show) = (bits.clone(), show.clone());
                    c.connect_toggled(move |c| {
                        bits.set(if c.is_active() { bits.get() | bit } else { bits.get() & !bit });
                        show();
                    });
                    grid.attach(&c, x as i32 + 1, y as i32 + 1, 1, 1);
                }
            }
            show();
            let b = vbox(10);
            b.append(&number);
            b.append(&grid);
            b.append(&warning);
            if !ui.ask(Question { title: visible(&entry.name), ok: t("Save"), extra: Some(b.upcast()), ..Default::default() }).await || bits.get() == mode & 0o777 {
                return;
            }
            // The special bits above stay what they were.
            let new = mode & !0o777 | bits.get();
            let (browser, path) = (page.session.browser.clone(), path::join(&at, &entry.name));
            let result = run(async move { browser.set_mode(&path, new).await }).await;
            pane.untick();
            page.report(&pane, result);
        });
    }

    // ---- Editing

    async fn launch(&self, file: &Path) -> bool {
        let window = self.ui.upgrade().map(|ui| ui.window.clone());
        gtk::FileLauncher::new(Some(&gio::File::for_path(file))).launch_future(window.as_ref()).await.is_ok()
    }

    pub fn edit(self: &Rc<Self>, pane: &Rc<Pane>) {
        let picked = pane.picked();
        let [entry] = picked.as_slice() else { return };
        pane.untick();
        let path = pane.inside(&entry.name);
        if self.is_going(pane.side, &path) {
            return;
        }
        let (page, name, server) = (self.clone(), visible(&entry.name), pane.side == Side::Server);
        let no_program = || t("No program was found that can open this file.");
        // Already open: the same copy again, or two versions would fight each other.
        let known = self.open.borrow().iter().find(|o| server && o.edit.path() == path).cloned();
        spawn(async move {
            if !server || known.is_some() {
                let file = known.map_or_else(|| PathBuf::from(&path), |o| o.edit.copy().to_path_buf());
                // It may have come from a server a moment ago.
                if is_program(&file) {
                    return page.say(&f("{0} is a program and cannot be edited.", &[&name]));
                }
                if !page.launch(&file).await {
                    page.say(&no_program());
                }
                return;
            }
            let Some(ui) = page.ui.upgrade() else { return };
            let (browser, base, progress) = (page.session.browser.clone(), ui.edits(), Progress::default());
            let work = run(async move { Edit::open(browser, &base, &path, &progress).await });
            let edit = match ui.working(&f("Opening {0}", &[&name]), "", Duration::from_millis(500), work).await {
                None => return,
                Some(Err(e)) => return page.say(&text::error(&e)),
                Some(Ok(edit)) => Arc::new(edit),
            };
            if is_program(edit.copy()) {
                run(async move { edit.finish(Path::new(""), true).await }).await;
                return page.say(&f("{0} is a program and cannot be edited.", &[&name]));
            }
            let open = Rc::new(Open { edit, name, trouble: Default::default(), discard: Cell::new(false), closed: Cell::new(false), end: Notify::new() });
            page.open.borrow_mut().push(open.clone());
            page.show_banners();
            // Choosing a program can take a while, and it may save before we hear about it.
            let (p, o) = (page.clone(), open.clone());
            spawn(async move {
                if !p.launch(o.edit.copy()).await && !o.closed.get() {
                    p.say(&no_program());
                    p.finish(&o).await;
                }
            });
            // Every save goes to the server.
            loop {
                let e = open.edit.clone();
                select(std::pin::pin!(run(async move { e.saved().await })), std::pin::pin!(open.end.notified())).await;
                if open.closed.get() || !page.alive.get() {
                    return;
                }
                page.bring(&open).await;
            }
        });
    }

    /// Uploads what was saved. Returns whether everything is on the server now.
    async fn bring(self: &Rc<Self>, open: &Rc<Open>) -> bool {
        let e = open.edit.clone();
        let mut result = run(async move { e.upload(false).await }).await;
        if let (Err(Error::ChangedOnServer), Some(ui)) = (&result, self.ui.upgrade()) {
            let q = Question { title: f("{0} was changed on the server", &[&open.name]), text: t("If you replace it, those changes are lost."), ok: t("Replace"), danger: true, ..Default::default() };
            if ui.ask(q).await {
                let e = open.edit.clone();
                result = run(async move { e.upload(true).await }).await;
            }
        }
        let fine = result.is_ok();
        open.trouble.replace(match result {
            Ok(()) => {
                self.say(&f("{0} uploaded", &[&open.name]));
                self.srv.reload_soon();
                None
            }
            // It was saved again meanwhile, and that will be noticed.
            Err(Error::SourceChanged) => None,
            Err(e) => Some(text::error(&e)),
        });
        self.show_banners();
        fine
    }

    fn show_banners(self: &Rc<Self>) {
        clear(&self.banners);
        let open = self.open.borrow().clone();
        self.banners.set_visible(!open.is_empty());
        for o in open {
            let b = hbox(10);
            b.add_css_class("banner");
            let trouble = o.trouble.borrow().clone();
            let l = wrapped(&match &trouble {
                Some(why) => f("Your changes to {0} are not on the server. {1}", &[&o.name, why]),
                None => f("{0} is open. Every save is uploaded.", &[&o.name]),
            }, &[]);
            l.set_hexpand(true);
            b.append(&l);
            let weak = Rc::downgrade(self);
            if trouble.is_some() {
                b.add_css_class("bad");
                let o = o.clone();
                b.append(&button(&t("Try again"), &["flat"], on(&weak, move |p| {
                    let (p, o) = (p.clone(), o.clone());
                    spawn(async move {
                        p.bring(&o).await;
                    });
                })));
            } else {
                let o = o.clone();
                b.append(&button(&t("Open"), &["flat"], on(&weak, move |p| {
                    let (p, o) = (p.clone(), o.clone());
                    spawn(async move {
                        p.launch(o.edit.copy()).await;
                    });
                })));
            }
            b.append(&button(&t("Done"), &["flat"], on(&weak, move |p| {
                let (p, o) = (p.clone(), o.clone());
                spawn(async move {
                    if p.may_finish(std::slice::from_ref(&o), &t("Discard"), false).await {
                        p.finish(&o).await;
                    }
                });
            })));
            self.banners.append(&b);
        }
    }

    /// Brings what is missing to the server, and asks if that does not work. With `always`, it also asks when
    /// everything is there: the program may still be open, and what is saved in it later would be lost.
    async fn may_finish(self: &Rc<Self>, open: &[Rc<Open>], ok: &str, always: bool) -> bool {
        let mut asked = !always || open.is_empty();
        loop {
            let mut behind = Vec::new();
            for o in open {
                o.discard.set(false);
                let e = o.edit.clone();
                if run(async move { e.is_ahead().await }).await && !self.bring(o).await {
                    behind.push(o.clone());
                }
            }
            let Some(ui) = self.ui.upgrade() else { return true };
            let names = |open: &[Rc<Open>]| open.iter().map(|o| o.name.clone()).collect::<Vec<_>>().join(", ");
            if !behind.is_empty() {
                let q = Question { title: t("Lose your changes?"), text: f("Your last changes to {0} are not on the server.", &[&names(&behind)]), ok: ok.into(), danger: true, ..Default::default() };
                let lose = ui.ask(q).await;
                behind.iter().for_each(|o| o.discard.set(lose));
                return lose;
            }
            if std::mem::replace(&mut asked, true) {
                return true;
            }
            let q = Question { title: t("Finish editing?"), text: f("Close {0} in your program too. What you save there from now on is no longer uploaded.", &[&names(open)]), ok: ok.into(), ..Default::default() };
            if !ui.ask(q).await {
                return false;
            }
            // Closing the program often means saving once more, so everything is looked at again.
        }
    }

    async fn finish(self: &Rc<Self>, o: &Rc<Open>) {
        if o.closed.replace(true) {
            return;
        }
        o.end.notify_one();
        self.open.borrow_mut().retain(|x| !Rc::ptr_eq(x, o));
        self.show_banners();
        let Some(ui) = self.ui.upgrade() else { return };
        let (e, safe, discard) = (o.edit.clone(), ui.safe(), o.discard.get());
        if let Some(found) = run(async move { e.finish(&safe, discard).await }).await {
            if ui.window.is_visible() {
                spawn(async move { ui.tell_saved(found).await });
            }
        }
    }

    /// Whether the page can be left, after asking if necessary.
    pub async fn may_close(self: &Rc<Self>, ok: &str) -> bool {
        if !self.removals.borrow().is_empty() {
            let Some(ui) = self.ui.upgrade() else { return true };
            if !ui.ask(Question { title: t("Files are still being deleted"), text: t("What is left then stays."), ok: ok.into(), danger: true, ..Default::default() }).await {
                return false;
            }
        }
        let open = self.open.borrow().clone();
        self.may_finish(&open, ok, true).await
    }

    /// There is nobody to ask. Uploads what is missing and leaves all copies to the next start, which cleans up.
    pub async fn save(self: &Rc<Self>) {
        self.alive.set(false);
        self.stop_removing();
        let open = self.open.borrow().clone();
        for o in open {
            let e = o.edit.clone();
            run(async move { if e.is_ahead().await { drop(e.upload(false).await) } }).await;
        }
    }

    pub async fn close(self: &Rc<Self>) {
        self.alive.set(false);
        self.stop_removing();
        let open = self.open.borrow().clone();
        for o in open {
            self.finish(&o).await;
        }
        let browser = self.session.browser.clone();
        // An order that is still being prepared simply connects again.
        run(async move { browser.close().await }).await;
    }
}
