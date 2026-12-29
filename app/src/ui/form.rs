//! Entering a server.

use super::widgets::*;
use super::Ui;
use crate::l10n::t;
use adw::prelude::*;
use ftp_core::{address, Protocol, Server};
use gtk::{gio, glib, Align};
use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::rc::Rc;
use tokio::sync::oneshot;

/// What was entered. The secret is a password, or that of the key file. Without one, the stored one stays.
pub struct Filled {
    pub server: Server,
    pub secret: Option<String>,
}

const WIDTH: i32 = 440;
const KINDS: [Protocol; 4] = [Protocol::Auto, Protocol::Sftp, Protocol::Ftps, Protocol::Ftp];

struct Form {
    dialog: adw::Dialog,
    host: adw::EntryRow,
    user: adw::EntryRow,
    password: adw::PasswordEntryRow,
    name: adw::EntryRow,
    port: adw::EntryRow,
    start: adw::EntryRow,
    key: adw::EntryRow,
    kinds: Vec<gtk::ToggleButton>,
    kind_note: gtk::Label,
    key_switch: gtk::Button,
    more: gtk::Expander,
    ok: gtk::Button,
    with_key: Cell<bool>,
    editing: bool,
    before: Server,
    answer: RefCell<Option<oneshot::Sender<Filled>>>,
}

fn entry(title: &str) -> adw::EntryRow {
    let e = adw::EntryRow::builder().title(title).use_markup(false).build();
    e.set_input_hints(gtk::InputHints::NO_SPELLCHECK);
    e
}

/// `~` is what people write, but only a shell understands it.
fn expand(path: &str) -> PathBuf {
    match path.strip_prefix("~/") {
        Some(rest) => glib::home_dir().join(rest),
        None => path.into(),
    }
}

/// Shows the form. `trouble` is what went wrong with these details the last time.
pub async fn fill(ui: &Rc<Ui>, start: Filled, trouble: Option<String>) -> Option<Filled> {
    let editing = !start.server.id.is_empty();
    let (tx, rx) = oneshot::channel();
    let form = Form::new(ui, start, editing, trouble);
    form.answer.replace(Some(tx));
    form.dialog.present(Some(&ui.window));
    if form.host.text().is_empty() { form.host.grab_focus() } else { form.password.grab_focus() };
    // Closing the dialog drops the sender.
    let weak = Rc::downgrade(&form);
    form.dialog.connect_closed(move |_| {
        if let Some(form) = weak.upgrade() {
            form.answer.take();
        }
    });
    rx.await.ok()
}

impl Form {
    fn new(ui: &Rc<Ui>, Filled { server: s, secret }: Filled, editing: bool, trouble: Option<String>) -> Rc<Form> {
        let host = entry(&t("Server address"));
        let user = entry(&t("User name"));
        let password = adw::PasswordEntryRow::builder().use_markup(false).build();
        let key = entry(&t("Key file"));
        let main = gtk::ListBox::builder().selection_mode(gtk::SelectionMode::None).css_classes(["boxed-list"]).build();
        for r in [host.upcast_ref::<gtk::Widget>(), user.upcast_ref(), key.upcast_ref(), password.upcast_ref()] {
            main.append(r);
        }
        host.set_text(&s.host);
        user.set_text(&s.user);
        password.set_text(secret.as_deref().unwrap_or(""));
        key.set_text(&s.key_file.as_ref().map(|p| p.to_string_lossy().into_owned()).unwrap_or_default());

        let name = entry(&t("Name in this app"));
        let port = entry(&t("Port"));
        port.set_input_purpose(gtk::InputPurpose::Digits);
        let start = entry(&t("Start folder"));
        name.set_text(if s.name == s.host { "" } else { &s.name });
        port.set_text(&s.port.map(|p| p.to_string()).unwrap_or_default());
        start.set_text(s.start.as_deref().unwrap_or(""));
        let extra = gtk::ListBox::builder().selection_mode(gtk::SelectionMode::None).css_classes(["boxed-list"]).build();
        for r in [&name, &port, &start] {
            extra.append(r);
        }

        let dialog = adw::Dialog::builder().title(if editing { t("Edit server") } else { t("Add server") }).content_width(WIDTH).build();
        let b = vbox(12);
        margins(&b, 20, 6);
        if let Some(trouble) = trouble {
            let l = wrapped(&trouble, &["banner", "bad"]);
            l.set_accessible_role(gtk::AccessibleRole::Alert);
            b.append(&l);
        }
        b.append(&main);
        let help = gtk::Expander::builder().label(t("Where do I find this?")).build();
        let where_ = wrapped(&t("In the email from your provider or in its customer area, under “FTP” or “SFTP”. The password is usually a separate one."), &["caption"]);
        where_.set_margin_top(6);
        help.set_child(Some(&where_));
        b.append(&help);

        let more = gtk::Expander::builder().label(t("More details")).build();
        let m = vbox(12);
        m.set_margin_top(6);
        m.append(&extra);
        let kinds_box = hbox(0);
        kinds_box.add_css_class("linked");
        kinds_box.add_css_class("kinds");
        kinds_box.update_property(&[gtk::accessible::Property::Label(&t("Type of connection"))]);
        let mut kinds: Vec<gtk::ToggleButton> = Vec::new();
        for k in KINDS {
            let text = if k == Protocol::Auto { t("Automatic") } else { crate::text::protocol(k).to_string() };
            let x = gtk::ToggleButton::builder().label(text).hexpand(true).build();
            x.set_group(kinds.first());
            kinds_box.append(&x);
            kinds.push(x);
        }
        m.append(&label(&t("Type of connection"), &["heading"]));
        m.append(&kinds_box);
        let kind_note = wrapped(&t("Anybody on the way can read your password and files."), &["caption", "warning"]);
        m.append(&kind_note);
        let key_switch = gtk::Button::builder().css_classes(["flat"]).halign(Align::Start).build();
        m.append(&key_switch);
        more.set_child(Some(&m));
        more.set_expanded(!name.text().is_empty() || s.port.is_some() || s.start.is_some() || s.protocol != Protocol::Auto || s.key_file.is_some());
        b.append(&more);

        let ok = gtk::Button::builder().label(if editing { t("Save") } else { t("Connect") }).css_classes(["pill", "suggested-action"]).hexpand(true).build();
        let buttons = hbox(10);
        buttons.append(&ok);
        margins(&buttons, 20, 10);
        let view = adw::ToolbarView::new();
        view.add_top_bar(&adw::HeaderBar::new());
        let scroll = gtk::ScrolledWindow::builder().hscrollbar_policy(gtk::PolicyType::Never).propagate_natural_height(true).propagate_natural_width(true).child(&adw::Clamp::builder().maximum_size(440).tightening_threshold(440).child(&b).build()).build();
        view.set_content(Some(&scroll));
        view.add_bottom_bar(&buttons);
        dialog.set_child(Some(&view));
        dialog.set_default_widget(Some(&ok));

        let with_key = Cell::new(s.key_file.is_some());
        let at = KINDS.iter().position(|k| *k == s.protocol).unwrap_or(0);
        kinds[at].set_active(true);
        let form = Rc::new(Form { dialog, host, user, password, name, port, start, key, kinds, kind_note, key_switch, more, ok, with_key, editing, before: s, answer: Default::default() });
        form.connect(ui);
        form.update();
        // There is room for the help from the start, so that the window does not jump when it is opened.
        // A little more, and the details fit in as a whole.
        help.set_expanded(true);
        form.dialog.set_content_height(view.measure(gtk::Orientation::Vertical, WIDTH).1 + 40);
        help.set_expanded(false);
        // The details come into view inside the window, as soon as there is something to scroll.
        let opened = Rc::new(Cell::new(false));
        let o = opened.clone();
        form.more.connect_expanded_notify(move |more| o.set(more.is_expanded()));
        let more = form.more.downgrade();
        let scroll_weak = scroll.downgrade();
        scroll.vadjustment().connect_changed(move |_| {
            if !opened.take() {
                return;
            }
            let (more, scroll) = (more.clone(), scroll_weak.clone());
            glib::idle_add_local_once(move || {
                let (Some(more), Some(scroll)) = (more.upgrade(), scroll.upgrade()) else { return };
                let Some(at) = more.compute_point(&scroll, &gtk::graphene::Point::zero()) else { return };
                let up = scroll.vadjustment();
                let to = (up.value() + f64::from(at.y()) - 12.0).clamp(0.0, up.upper() - up.page_size());
                let target = adw::PropertyAnimationTarget::new(&up, "value");
                adw::TimedAnimation::new(&scroll, up.value(), to, 250, target).play();
            });
        });
        form
    }

    fn connect(self: &Rc<Self>, ui: &Rc<Ui>) {
        // The dialog keeps the form alive, and lets go of it when it is closed.
        let keep = RefCell::new(Some(self.clone()));
        self.dialog.connect_closed(move |_| drop(keep.take()));
        let weak = Rc::downgrade(self);
        for k in &self.kinds {
            let up = on(&weak, |f| f.update());
            k.connect_toggled(move |_| up());
        }
        for e in [&self.host, &self.user, &self.name, &self.port, &self.start, &self.key] {
            let up = on(&weak, |f| f.update());
            e.connect_changed(move |_| up());
            e.set_activates_default(true);
        }
        self.password.set_activates_default(true);
        let go = on(&weak, |f| f.submit());
        self.ok.connect_clicked(move |_| go());
        let switch = on(&weak, |f| {
            f.with_key.set(!f.with_key.get());
            f.password.set_text("");
            f.update();
        });
        self.key_switch.connect_clicked(move |_| switch());
        // What was pasted is spread over the fields as soon as the user goes on to the next one.
        let leave = gtk::EventControllerFocus::new();
        let spread = on(&weak, |f| f.spread());
        leave.connect_leave(move |_| spread());
        self.host.add_controller(leave);

        let window = ui.window.clone();
        let choose = symbol("document-open-symbolic", &t("Choose key file"), move || {
            let (weak, window) = (weak.clone(), window.clone());
            spawn(async move {
                let ssh = gio::File::for_path(glib::home_dir().join(".ssh"));
                let d = gtk::FileDialog::builder().title(t("Choose key file")).initial_folder(&ssh).build();
                if let (Ok(file), Some(f)) = (d.open_future(Some(&window)).await, weak.upgrade()) {
                    f.key.set_text(&file.path().map(|p| p.to_string_lossy().into_owned()).unwrap_or_default());
                }
            });
        });
        self.key.add_suffix(&choose);
    }

    fn kind(&self) -> Protocol {
        self.kinds.iter().position(|k| k.is_active()).map_or(Protocol::Auto, |i| KINDS[i])
    }

    fn uses_key(&self) -> bool {
        self.with_key.get() && matches!(self.kind(), Protocol::Auto | Protocol::Sftp)
    }

    fn port(&self) -> Result<Option<u16>, ()> {
        match self.port.text().trim() {
            "" => Ok(None),
            p => p.parse().ok().filter(|p| *p > 0).map(Some).ok_or(()),
        }
    }

    fn update(&self) {
        let (kind, key) = (self.kind(), self.uses_key());
        self.key.set_visible(key);
        self.password.set_title(&if self.editing && self.with_key.get() == self.before.key_file.is_some() {
            t("New password (optional)")
        } else if key {
            t("Password of the key file (optional)")
        } else {
            t("Password")
        });
        self.kind_note.set_visible(kind == Protocol::Ftp);
        self.key_switch.set_visible(matches!(kind, Protocol::Auto | Protocol::Sftp));
        self.key_switch.set_label(&if self.with_key.get() { t("Sign in with a password") } else { t("Sign in with a key file") });
        let host = address::parse(&self.host.text());
        let mark = |e: &adw::EntryRow, bad: bool| if bad { e.add_css_class("error") } else { e.remove_css_class("error") };
        mark(&self.port, self.port().is_err());
        mark(&self.host, host.is_none() && !self.host.text().trim().is_empty());
        self.ok.set_sensitive(host.is_some() && self.port().is_ok() && !(key && self.key.text().trim().is_empty()));
    }

    /// `sftp://anna@example.org:2222/www` belongs into five fields.
    fn spread(&self) {
        let text = self.host.text();
        let Some(a) = address::parse(&text) else { return };
        if a.host == text.as_str() {
            return;
        }
        self.host.set_text(&a.host);
        if let Some(user) = &a.user {
            self.user.set_text(user);
        }
        if let Some(port) = a.port {
            self.port.set_text(&port.to_string());
        }
        if let Some(path) = &a.path {
            self.start.set_text(path);
        }
        if a.protocol != Protocol::Auto {
            self.kinds[KINDS.iter().position(|k| *k == a.protocol).unwrap_or(0)].set_active(true);
        }
        if a.port.is_some() || a.path.is_some() || a.protocol != Protocol::Auto {
            self.more.set_expanded(true);
        }
    }

    fn submit(&self) {
        self.spread();
        let (Ok(port), false) = (self.port(), self.host.text().is_empty()) else { return };
        let text = |e: &adw::EntryRow| Some(e.text().trim().to_string()).filter(|s| !s.is_empty());
        let host = self.host.text().trim().to_string();
        let key_file = text(&self.key).filter(|_| self.uses_key()).map(|k| expand(&k));
        let start = text(&self.start).map(|s| if s.starts_with('/') { s } else { format!("/{s}") });
        let server = Server { name: text(&self.name).unwrap_or_else(|| host.clone()), host, port, protocol: self.kind(), user: text(&self.user).unwrap_or_default(), key_file, start, ..self.before.clone() };
        let secret = Some(self.password.text().to_string()).filter(|s| !s.is_empty());
        if let Some(answer) = self.answer.take() {
            let _ = answer.send(Filled { server, secret });
        }
        self.dialog.force_close();
    }
}
