//! Shows what differs between the two open folders, and transfers what is ticked.

use super::pane::{copy_word, visible, Side};
use super::server::ServerPage;
use super::widgets::*;
use super::run;
use crate::l10n::{f, t};
use crate::text;
use adw::prelude::*;
use ftp_core::{path, Change, Comparison, Difference, Entry, Order, Progress};
use futures_util::future::{select, Either};
use gtk::{gio, glib, Align};
use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::path::PathBuf;
use std::rc::{Rc, Weak};
use std::time::Duration;

/// One of the two folders, with what is shown of it.
pub struct Folder {
    pub at: String,
    pub what: Vec<Entry>,
}

struct Row {
    difference: Difference,
    on: Cell<bool>,
}

struct Compare {
    dialog: adw::Dialog,
    page: Weak<ServerPage>,
    pc: Folder,
    srv: Folder,
    up: gtk::ToggleButton,
    names: gtk::Label,
    stack: gtk::Stack,
    looked: gtk::Label,
    trouble: gtk::Label,
    store: gio::ListStore,
    rows: RefCell<Vec<Rc<Row>>>,
    count: gtk::Label,
    ok: gtk::Button,
    progress: RefCell<Progress>,
    found: RefCell<Option<Comparison>>,
}

pub fn open(page: &Rc<ServerPage>, window: &adw::ApplicationWindow, pc: Folder, srv: Folder) {
    let c = Rc::new_cyclic(|weak: &Weak<Compare>| {
        let b = vbox(10);
        margins(&b, 20, 6);
        let ways = hbox(0);
        ways.add_css_class("sides");
        ways.set_homogeneous(true);
        let up = gtk::ToggleButton::builder().label(t("To the server")).active(true).build();
        let down = gtk::ToggleButton::builder().label(t("To this PC")).group(&up).build();
        ways.append(&up);
        ways.append(&down);
        b.append(&ways);
        let names = line("", &["dim-label", "caption"]);
        names.set_xalign(0.5);
        names.set_ellipsize(gtk::pango::EllipsizeMode::Middle);
        b.append(&names);

        let stack = gtk::Stack::builder().vexpand(true).css_classes(["card"]).overflow(gtk::Overflow::Hidden).build();
        let wait = vbox(12);
        wait.set_valign(Align::Center);
        wait.append(&gtk::Spinner::builder().spinning(true).width_request(32).height_request(32).halign(Align::Center).build());
        let looked = gtk::Label::builder().css_classes(["dim-label", "caption", "numeric"]).build();
        wait.append(&looked);
        stack.add_named(&wait, Some("wait"));
        let store = gio::ListStore::new::<glib::BoxedAnyObject>();
        let view = gtk::ListView::builder().model(&gtk::NoSelection::new(Some(store.clone()))).factory(&factory(weak)).single_click_activate(true).show_separators(true).css_classes(["files"]).build();
        view.update_property(&[gtk::accessible::Property::Label(&t("Compare folders"))]);
        let c = weak.clone();
        view.connect_activate(move |_, at| {
            let Some(c) = c.upgrade() else { return };
            let row = c.rows.borrow().get(at as usize).cloned();
            if let Some(row) = row {
                row.on.set(!row.on.get());
                // Drawn anew with its tick.
                c.store.splice(at, 1, &[glib::BoxedAnyObject::new(row)]);
                c.counted();
            }
        });
        stack.add_named(&scroll(&view), Some("list"));
        stack.add_named(&nothing(&t("Nothing to transfer"), &t("Everything from here is already on the other side.")), Some("same"));
        let trouble = wrapped("", &["dim-label"]);
        trouble.set_justify(gtk::Justification::Center);
        trouble.set_xalign(0.5);
        let failed = vbox(12);
        failed.set_valign(Align::Center);
        margins(&failed, 30, 30);
        failed.append(&trouble);
        let again = button(&t("Try again"), &["pill"], on(weak, |c| c.begin()));
        again.set_halign(Align::Center);
        failed.append(&again);
        stack.add_named(&failed, Some("failed"));
        b.append(&stack);

        let foot = hbox(10);
        let words = vbox(0);
        words.set_hexpand(true);
        words.set_valign(Align::Center);
        let count = line("", &["heading"]);
        words.append(&count);
        words.append(&line(&t("Nothing is deleted."), &["caption", "dim-label"]));
        foot.append(&words);
        let ok = button("", &["pill", "suggested-action"], on(weak, |c| c.transfer()));
        foot.append(&ok);
        b.append(&foot);

        let view = adw::ToolbarView::new();
        view.add_top_bar(&adw::HeaderBar::new());
        view.set_content(Some(&b));
        let dialog = adw::Dialog::builder().title(t("Compare folders")).content_width(560).content_height(600).child(&view).build();
        let begin = on(weak, |c| c.begin());
        up.connect_toggled(move |_| begin());
        Compare { dialog, page: Rc::downgrade(page), pc, srv, up, names, stack, looked, trouble, store, rows: Default::default(), count, ok, progress: Default::default(), found: Default::default() }
    });
    // The dialog keeps this alive until it is closed.
    let keep = RefCell::new(Some(c.clone()));
    c.dialog.connect_closed(move |_| {
        if let Some(c) = keep.take() {
            c.progress.borrow().cancel();
        }
    });
    c.dialog.present(Some(window));
    c.begin();
}

impl Compare {
    fn target(&self) -> (Side, &Folder, &Folder) {
        if self.up.is_active() { (Side::Server, &self.pc, &self.srv) } else { (Side::Pc, &self.srv, &self.pc) }
    }

    fn begin(self: &Rc<Self>) {
        let Some(page) = self.page.upgrade() else { return };
        let progress = Progress::default();
        // Whatever was still being looked at does not matter any more.
        self.progress.replace(progress.clone()).cancel();
        self.found.take();
        self.rows.take();
        self.store.remove_all();
        let (side, from, to) = self.target();
        let name = |f: &Folder| visible(Some(path::name(&f.at)).filter(|n| !n.is_empty()).unwrap_or("/"));
        self.names.set_text(&format!("{} → {}", name(from), name(to)));
        self.names.set_tooltip_text(Some(&format!("{} → {}", visible(&from.at), visible(&to.at))));
        self.ok.set_label(&copy_word(if side == Side::Server { Side::Pc } else { Side::Server }));
        self.looked.set_text("");
        self.stack.set_visible_child_name("wait");
        self.counted();
        let order = match side {
            Side::Server => Order::Up { what: from.what.iter().map(|e| PathBuf::from(path::join(&from.at, &e.name))).collect(), to: to.at.clone() },
            Side::Pc => Order::Down { from: from.at.clone(), what: from.what.clone(), to: to.at.clone().into() },
        };
        let (c, queue, p) = (self.clone(), page.session.queue.clone(), progress.clone());
        spawn(async move {
            let work = run(async move { queue.compare(order, &p).await });
            let follow = async {
                loop {
                    glib::timeout_future(Duration::from_millis(200)).await;
                    c.looked.set_text(&f("{0:N0} items", &[&(progress.done() as usize)]));
                }
            };
            let result = match select(std::pin::pin!(work), std::pin::pin!(follow)).await {
                Either::Left((result, _)) => result,
                Either::Right((never, _)) => never,
            };
            // Somebody has turned the direction around meanwhile, or closed the dialog.
            if progress.is_cancelled() {
                return;
            }
            match result {
                Ok(found) => c.show(found),
                Err(e) => {
                    c.trouble.set_text(&text::error(&e));
                    c.stack.set_visible_child_name("failed");
                }
            }
        });
    }

    fn show(&self, found: Comparison) {
        // What is newer on the other side is only replaced by somebody who really wants that.
        let rows: Vec<Rc<Row>> = found.differences.iter().map(|d| Rc::new(Row { difference: d.clone(), on: Cell::new(d.change != Change::Older) })).collect();
        self.store.extend_from_slice(&rows.iter().map(|r| glib::BoxedAnyObject::new(r.clone())).collect::<Vec<_>>());
        self.stack.set_visible_child_name(if rows.is_empty() { "same" } else { "list" });
        self.rows.replace(rows);
        self.found.replace(Some(found));
        self.counted();
    }

    fn counted(&self) {
        let n = self.rows.borrow().iter().filter(|r| r.on.get()).count();
        self.count.set_text(&match n {
            _ if self.rows.borrow().is_empty() => String::new(),
            1 => t("1 selected"),
            _ => f("{0} selected", &[&n]),
        });
        self.ok.set_sensitive(n > 0);
    }

    fn transfer(&self) {
        let (Some(page), side) = (self.page.upgrade(), self.target().0) else { return };
        let at = &self.target().2.at;
        let wanted: HashSet<String> = self.rows.borrow().iter().filter(|r| r.on.get()).map(|r| r.difference.path.clone()).collect();
        if wanted.iter().any(|p| page.is_going(side, &path::join(at, p))) {
            return;
        }
        if let Some(found) = self.found.take() {
            page.order(found.pick(|d| wanted.contains(&d.path)));
        }
        self.dialog.close();
    }
}

fn factory(compare: &Weak<Compare>) -> gtk::SignalListItemFactory {
    let factory = gtk::SignalListItemFactory::new();
    let compare = compare.clone();
    factory.connect_setup(move |_, item| {
        let item = item.downcast_ref::<gtk::ListItem>().expect("is one");
        let b = hbox(11);
        b.set_height_request(42);
        // The whole row can be clicked, so the tick only shows.
        let check = gtk::CheckButton::builder().valign(Align::Center).focusable(false).can_target(false).build();
        let names = vbox(0);
        names.set_hexpand(true);
        names.set_valign(Align::Center);
        let title = line("", &[]);
        title.set_ellipsize(gtk::pango::EllipsizeMode::Middle);
        names.append(&title);
        let size = line("", &["caption", "dim-label", "numeric"]);
        names.append(&size);
        let kind = chip("", "");
        for x in [check.upcast_ref::<gtk::Widget>(), names.upcast_ref(), kind.upcast_ref()] {
            b.append(x);
        }
        item.set_child(Some(&b));
        let compare = compare.clone();
        item.connect_item_notify(move |item| {
            let (Some(row), Some(c)) = (item.item().and_downcast::<glib::BoxedAnyObject>(), compare.upgrade()) else { return };
            let row = row.borrow::<Rc<Row>>().clone();
            let d = &row.difference;
            check.set_active(row.on.get());
            check.update_property(&[gtk::accessible::Property::Label(&f("Select {0}", &[&d.path.as_str()]))]);
            title.set_text(&visible(&d.path));
            size.set_text(&d.size.map(text::size).unwrap_or_default());
            let (word, class) = match d.change {
                Change::New => (t("new"), "new"),
                Change::Changed => (t("changed"), ""),
                Change::Older if c.up.is_active() => (t("newer on the server"), "warn"),
                Change::Older => (t("newer on this PC"), "warn"),
            };
            kind.set_text(&word);
            kind.set_css_classes(&["chip", class]);
        });
    });
    factory
}
