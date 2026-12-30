//! The window: what it remembers, how it connects, and the questions it asks.

mod compare;
mod form;
mod home;
mod pane;
mod server;
mod transfers;
pub mod widgets;

use crate::l10n::{f, t};
use crate::text;
use adw::prelude::*;
use form::Filled;
pub use pane::visible;
use ftp_core::*;
use futures_util::future::{select, Either};
use gtk::{gio, glib};
use server::ServerPage;
use std::cell::{Cell, RefCell};
use std::future::Future;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::{Arc, LazyLock};
use std::time::{Duration, SystemTime};
use tokio::runtime::Runtime;
use tokio::sync::{mpsc, oneshot};
use widgets::*;

/// Everything that talks to servers runs here, away from the window.
static RUNTIME: LazyLock<Runtime> = LazyLock::new(|| tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().expect("threads can be started"));

/// Runs something in the background and waits for it. It is given up when nobody waits any more.
pub fn run<T: Send + 'static>(work: impl Future<Output = T> + Send + 'static) -> impl Future<Output = T> {
    struct Stop(tokio::task::AbortHandle);
    impl Drop for Stop {
        fn drop(&mut self) {
            self.0.abort();
        }
    }
    let task = RUNTIME.spawn(work);
    let stop = Stop(task.abort_handle());
    async move {
        let _stop = stop;
        task.await.expect("the work does not panic")
    }
}

/// The connection to one server and its transfers. Outlives its page as long as something is being transferred.
pub struct Session {
    pub server: Server,
    pub spoken: Protocol,
    pub browser: Arc<Browser>,
    pub queue: Queue,
    /// The folder to begin with.
    pub start: String,
}

/// Brings questions from the background to the window.
struct Asker(mpsc::UnboundedSender<Asked>);

enum Asked {
    Clash(Clash, oneshot::Sender<Option<(Answer, bool)>>),
    Archive(usize, oneshot::Sender<Option<bool>>),
}

#[async_trait::async_trait]
impl ftp_core::Ask for Asker {
    async fn clash(&self, clash: Clash) -> Option<(Answer, bool)> {
        let (tx, rx) = oneshot::channel();
        self.0.send(Asked::Clash(clash, tx)).ok()?;
        rx.await.ok()?
    }

    async fn archive(&self, files: usize) -> Option<bool> {
        let (tx, rx) = oneshot::channel();
        self.0.send(Asked::Archive(files, tx)).ok()?;
        rx.await.ok()?
    }
}

pub struct Ui {
    pub window: adw::ApplicationWindow,
    toasts: adw::ToastOverlay,
    nav: adw::NavigationView,
    home: home::Home,
    transfers: transfers::Transfers,
    data: PathBuf,
    demo: Option<PathBuf>,
    servers: RefCell<Servers>,
    secrets: Arc<dyn Secrets>,
    trust: Arc<Trust>,
    asker: Arc<Asker>,
    sessions: RefCell<Vec<Rc<Session>>>,
    page: RefCell<Option<Rc<ServerPage>>>,
    hidden: Cell<bool>,
    narrow: Cell<bool>,
    /// A dialog about connecting is open, or the app is about to end.
    occupied: Cell<bool>,
}

/// A question to the user. `extra` is shown below the text, `ready` says whether the main button can be used yet.
#[derive(Default)]
pub struct Question {
    pub title: String,
    pub text: String,
    pub ok: String,
    /// Something is lost for good: red button, and Enter does not trigger it.
    pub danger: bool,
    /// Worth reading: Enter does not trigger it.
    pub careful: bool,
    /// If there is nothing to cancel, only something to do.
    pub no: Option<String>,
    /// Only a message, so there is nothing to cancel.
    pub info: bool,
    pub extra: Option<gtk::Widget>,
    pub focus: Option<gtk::Widget>,
    /// Calls the function with whether the main button can be used.
    pub watch: Option<Box<dyn FnOnce(Rc<dyn Fn(bool)>)>>,
}

/// The end of every main menu.
pub fn last_menu() -> gio::Menu {
    let m = gio::Menu::new();
    m.append(Some(&t("About My FTP")), Some("app.about"));
    m.append(Some(&t("Quit")), Some("app.quit"));
    m
}

impl Ui {
    pub fn new(app: &adw::Application, demo: Option<PathBuf>) -> Rc<Self> {
        let data = demo.as_ref().map_or_else(|| glib::user_data_dir().join("my-ftp"), |d| d.join("Settings"));
        let trust = Trust::new(data.join("trusted"));
        let (trust, secrets): (Trust, Arc<dyn Secrets>) = match demo {
            Some(_) => (trust, Arc::new(Memory::default())),
            None => (trust.with_ssh_file(glib::home_dir().join(".ssh/known_hosts")), Arc::new(Keyring::new(crate::APP_ID))),
        };
        let (tx, mut questions) = mpsc::unbounded_channel();
        let ui = Rc::new_cyclic(|weak| {
            let home = home::Home::new(weak);
            let transfers = transfers::Transfers::new(weak);
            let nav = adw::NavigationView::new();
            nav.add(&home.page);
            let toasts = adw::ToastOverlay::new();
            toasts.set_child(Some(&nav));
            let window = adw::ApplicationWindow::builder().application(app).title(crate::NAME).default_width(1040).default_height(800).width_request(360).height_request(420).content(&toasts).icon_name(crate::APP_ID).build();
            let narrow = adw::Breakpoint::new(adw::BreakpointCondition::parse("max-width: 780sp").expect("is valid"));
            home.narrow(&narrow);
            for (is, id) in [(true, "apply"), (false, "unapply")] {
                let set = on(weak, move |ui: &Rc<Ui>| ui.set_narrow(is));
                if id == "apply" { narrow.connect_apply(move |_| set()) } else { narrow.connect_unapply(move |_| set()) };
            }
            window.add_breakpoint(narrow);
            let servers = RefCell::new(Servers::load(data.join("servers.json")));
            Self { window, toasts, nav, home, transfers, data, demo, servers, secrets, trust: Arc::new(trust), asker: Arc::new(Asker(tx)), sessions: Default::default(), page: Default::default(), hidden: Cell::new(false), narrow: Cell::new(false), occupied: Cell::new(false) }
        });
        ui.update();
        let weak = Rc::downgrade(&ui);
        spawn(async move {
            while let Some(asked) = questions.recv().await {
                let Some(ui) = weak.upgrade() else { return };
                match asked {
                    Asked::Clash(clash, answer) => ui.answer_clash(clash, answer).await,
                    Asked::Archive(files, answer) => ui.answer_archive(files, answer).await,
                }
            }
        });
        let dark = {
            let w = ui.window.clone();
            move |m: &adw::StyleManager| if m.is_dark() { w.add_css_class("dark") } else { w.remove_css_class("dark") }
        };
        dark(&app.style_manager());
        app.style_manager().connect_dark_notify(dark);
        let weak = Rc::downgrade(&ui);
        ui.nav.connect_visible_page_notify(move |_| {
            if let Some(ui) = weak.upgrade() {
                ui.update();
            }
        });
        ui
    }

    /// Shows what has changed on the overview and the list of transfers.
    pub fn update(&self) {
        let busy = self.sessions.borrow().iter().any(|s| s.queue.is_busy());
        self.home.update(self.servers.borrow().all(), busy);
        if self.nav.visible_page().as_ref() == Some(&self.transfers.page) {
            self.transfers.update(&self.sessions.borrow());
        }
    }

    fn set_narrow(&self, narrow: bool) {
        self.narrow.set(narrow);
        if let Some(p) = &*self.page.borrow() {
            p.set_narrow(narrow);
        }
    }

    pub fn show_hidden(&self, on: bool) {
        self.hidden.set(on);
        if let Some(p) = &*self.page.borrow() {
            p.show_hidden(on);
        }
    }

    pub fn refresh(&self) {
        if let Some(p) = &*self.page.borrow() {
            p.refresh();
        }
    }

    pub fn compare(&self) {
        let page = self.page.borrow().clone();
        if let Some(p) = page.filter(|p| self.nav.visible_page().as_ref() == Some(&p.page)) {
            p.compare();
        }
    }

    pub fn show_transfers(&self) {
        if self.nav.visible_page().as_ref() != Some(&self.transfers.page) {
            self.nav.push(&self.transfers.page);
        }
    }

    pub fn about(self: &Rc<Self>) {
        // Not the dialog of libadwaita: its texts are English on systems without its language files.
        let b = vbox(6);
        margins(&b, 24, 0);
        b.append(&gtk::Image::builder().icon_name(crate::APP_ID).pixel_size(96).build());
        for (text, class) in [(crate::NAME.into(), "title-1"), ("Deviablo".into(), "dim-label"), (f("Version {0}", &[&env!("CARGO_PKG_VERSION")]), "dim-label")] {
            b.append(&gtk::Label::builder().label(text).css_classes([class]).build());
        }
        let list = gtk::ListBox::builder().selection_mode(gtk::SelectionMode::None).css_classes(["boxed-list"]).margin_top(18).build();
        for (text, url) in [(t("Visit website"), "https://github.com/deviablo/myftp"), (t("Report a problem"), "https://github.com/deviablo/myftp/issues")] {
            let row = adw::ActionRow::builder().title(text).activatable(true).build();
            row.add_suffix(&gtk::Image::from_icon_name("go-next-symbolic"));
            let open = on(&Rc::downgrade(self), move |ui| ui.open_page(url));
            row.connect_activated(move |_| open());
            list.append(&row);
        }
        let update = adw::ActionRow::builder().title(t("Check for updates")).activatable(true).build();
        update.add_suffix(&gtk::Image::from_icon_name("view-refresh-symbolic"));
        let look = on(&Rc::downgrade(self), |ui| ui.look_for_update());
        update.connect_activated(move |_| look());
        list.append(&update);
        b.append(&list);
        let view = adw::ToolbarView::new();
        view.add_top_bar(&adw::HeaderBar::builder().show_title(false).build());
        view.set_content(Some(&b));
        adw::Dialog::builder().title(t("About My FTP")).content_width(360).child(&view).build().present(Some(&self.window));
    }

    /// In the browser. If that does not work, the address is there to type it in.
    fn open_page(self: &Rc<Self>, url: &'static str) {
        let ui = self.clone();
        spawn(async move {
            match gtk::UriLauncher::new(url).launch_future(Some(&ui.window)).await {
                Err(e) if !e.matches(gtk::DialogError::Dismissed) => ui.tell(&t("The browser could not be opened"), url).await,
                _ => {}
            }
        });
    }

    /// Only says whether there is something newer. Getting it is up to the user.
    fn look_for_update(self: &Rc<Self>) {
        self.alone(async |ui| {
            let installed = env!("CARGO_PKG_VERSION");
            match ui.working(&t("Looking for updates"), "", Duration::from_millis(300), run(newer_version())).await {
                None => {}
                Some(Ok(None)) => ui.tell(&t("My FTP is up to date"), &f("Version {0}", &[&installed])).await,
                Some(Ok(Some(newest))) => {
                    let text = f("New version: {0}\nInstalled version: {1}", &[&newest, &installed]);
                    if ui.ask(Question { title: t("Update available"), text, ok: t("Open download page"), ..Default::default() }).await {
                        ui.open_page("https://github.com/deviablo/myftp/releases/latest");
                    }
                }
                Some(Err(_)) => ui.tell(&t("Could not check for updates"), &t("Check your internet connection.")).await,
            }
        });
    }

    /// A short note that disappears by itself.
    pub fn say(&self, text: &str) {
        let toast = adw::Toast::new(text);
        toast.set_use_markup(false);
        toast.set_timeout((3 + text.len() as u32 / 25).min(12));
        self.toasts.add_toast(toast);
    }

    /// The same with a way back.
    pub fn say_undo(&self, text: &str, undo: impl Fn() + 'static) {
        let toast = adw::Toast::builder().title(text).use_markup(false).button_label(t("Undo")).timeout(8).build();
        toast.connect_button_clicked(move |_| undo());
        self.toasts.add_toast(toast);
    }

    // ---- Questions

    pub async fn ask(&self, q: Question) -> bool {
        let d = adw::AlertDialog::new(Some(&q.title), Some(&q.text));
        if !q.info {
            d.add_response("cancel", &q.no.clone().unwrap_or_else(|| t("Cancel")));
        }
        d.add_response("ok", &q.ok);
        d.set_close_response("cancel");
        d.set_response_appearance("ok", if q.danger { adw::ResponseAppearance::Destructive } else if q.info { adw::ResponseAppearance::Default } else { adw::ResponseAppearance::Suggested });
        d.set_default_response(Some(if q.danger || q.careful { "cancel" } else { "ok" }));
        d.set_extra_child(q.extra.as_ref());
        if let Some(watch) = q.watch {
            let d = d.downgrade();
            watch(Rc::new(move |ready| {
                if let Some(d) = d.upgrade() {
                    d.set_response_enabled("ok", ready)
                }
            }));
        }
        if let Some(f) = &q.focus {
            d.set_focus(Some(f));
        }
        choose(&d, &self.window).await == "ok"
    }

    pub async fn tell(&self, title: &str, text: &str) {
        self.ask(Question { title: title.into(), text: text.into(), ok: t("OK"), info: true, ..Default::default() }).await;
    }

    /// Shows that something is going on until it is done. `None` if the user did not want to wait.
    pub async fn working<T>(&self, title: &str, text: &str, patience: Duration, work: impl Future<Output = T>) -> Option<T> {
        let work = std::pin::pin!(work);
        // Most things are done before a dialog could be read.
        let work = match select(work, glib::timeout_future(patience)).await {
            Either::Left((done, _)) => return Some(done),
            Either::Right((_, work)) => work,
        };
        let d = adw::AlertDialog::new(Some(title), Some(text));
        d.add_response("cancel", &t("Cancel"));
        d.set_close_response("cancel");
        d.set_extra_child(Some(&gtk::Spinner::builder().spinning(true).width_request(32).height_request(32).build()));
        // Once it is there, it stays long enough to be read instead of flashing by.
        let steady = glib::timeout_future(Duration::from_millis(600));
        let result = match select(work, choose(&d, &self.window)).await {
            Either::Left((done, _)) => {
                steady.await;
                Some(done)
            }
            Either::Right(_) => return None,
        };
        d.force_close();
        result
    }

    /// Asks for one password.
    async fn ask_secret(&self, title: &str, text: &str) -> Option<String> {
        let entry = adw::PasswordEntryRow::builder().title(t("Password")).activates_default(true).build();
        let list = gtk::ListBox::builder().selection_mode(gtk::SelectionMode::None).css_classes(["boxed-list"]).build();
        list.append(&entry);
        let e = entry.clone();
        let watch: Box<dyn FnOnce(Rc<dyn Fn(bool)>)> = Box::new(move |ready| {
            ready(false);
            e.connect_changed(move |e| ready(!e.text().is_empty()));
        });
        let ok = self.ask(Question { title: title.into(), text: text.into(), ok: t("Connect"), extra: Some(list.upcast()), focus: Some(entry.clone().upcast()), watch: Some(watch), ..Default::default() }).await;
        ok.then(|| entry.text().to_string())
    }

    async fn answer_clash(&self, c: Clash, mut answer: oneshot::Sender<Option<(Answer, bool)>>) {
        let old = text::facts(c.old.0, c.old.1);
        let there = if c.direction == Direction::Up { f("On the server: {0}", &[&old]) } else { f("On this PC: {0}", &[&old]) };
        let d = adw::AlertDialog::new(Some(&f("{0} already exists", &[&visible(&c.name)])), Some(&format!("{there}\n{}", f("New file: {0}", &[&text::facts(c.new.0, c.new.1)]))));
        d.add_responses(&[("cancel", &t("Cancel")), ("skip", &t("Skip")), ("both", &t("Keep both")), ("replace", &t("Replace"))]);
        d.set_response_appearance("replace", adw::ResponseAppearance::Suggested);
        d.set_close_response("cancel");
        let all = gtk::CheckButton::builder().label(t("For all files")).halign(gtk::Align::Center).build();
        if c.more {
            d.set_extra_child(Some(&all));
        }
        let choice = self.choose_while(&d, answer.closed()).await;
        let choice = match choice.as_str() {
            "skip" => Some(Answer::Skip),
            "both" => Some(Answer::KeepBoth),
            "replace" => Some(Answer::Replace),
            _ => None,
        };
        let _ = answer.send(choice.map(|c| (c, all.is_active())));
    }

    async fn answer_archive(&self, files: usize, mut answer: oneshot::Sender<Option<bool>>) {
        let d = adw::AlertDialog::new(Some(&f("Upload {0:N0} files together?", &[&files])), Some(&t("Your server can take them as one archive and unpack it by itself. That is much faster.")));
        d.add_responses(&[("cancel", &t("Cancel")), ("single", &t("One by one")), ("archive", &t("As an archive"))]);
        d.set_response_appearance("archive", adw::ResponseAppearance::Suggested);
        d.set_default_response(Some("archive"));
        d.set_close_response("cancel");
        let choice = self.choose_while(&d, answer.closed()).await;
        let _ = answer.send(match choice.as_str() {
            "single" => Some(false),
            "archive" => Some(true),
            _ => None,
        });
    }

    /// Once the order was stopped, nobody wants to know any more.
    async fn choose_while(&self, d: &adw::AlertDialog, gone: impl Future<Output = ()>) -> String {
        let choice = match select(choose(d, &self.window), std::pin::pin!(gone)).await {
            Either::Left((choice, _)) => choice,
            Either::Right(_) => "cancel".into(),
        };
        d.force_close();
        choice
    }

    // ---- Servers

    /// Only one of these at a time: a second click must not open a second dialog.
    fn alone(self: &Rc<Self>, work: impl AsyncFnOnce(&Rc<Self>) + 'static) {
        if self.occupied.replace(true) {
            return;
        }
        let ui = self.clone();
        spawn(async move {
            work(&ui).await;
            ui.occupied.set(false);
            ui.update();
        });
    }

    pub fn add_server(self: &Rc<Self>) {
        self.alone(async |ui| {
            let color = ui.servers.borrow().all().iter().map(|s| s.color + 1).max().unwrap_or(0);
            let mut filled = Filled { server: Server { color, ..Default::default() }, secret: None };
            let mut trouble = None;
            // Mistakes happen while typing, so the form comes back with everything in it.
            while let Some(now) = form::fill(ui, filled, trouble.take()).await {
                match ui.connect(&now.server, now.secret.clone()).await {
                    Ok(()) => return,
                    Err(e) => trouble = e.map(|e| text::error(&e)),
                }
                filled = now;
            }
        });
    }

    pub fn open_server(self: &Rc<Self>, id: &str) {
        let Some(server) = self.servers.borrow().get(id).cloned() else { return };
        self.alone(async move |ui| {
            if let Err(Some(e)) = ui.connect(&server, None).await {
                ui.tell(&f("No connection to {0}", &[&server.name.as_str()]), &text::error(&e)).await;
            }
        });
    }

    pub fn edit_server(self: &Rc<Self>, id: &str) {
        let Some(server) = self.servers.borrow().get(id).cloned() else { return };
        self.alone(async move |ui| {
            let before = server.clone();
            let Some(now) = form::fill(ui, Filled { server, secret: None }, None).await else { return };
            let mut server = now.server;
            if (&server.host, server.port, server.protocol) != (&before.host, before.port, before.protocol) {
                server.spoken = None;
            }
            if server.host != before.host {
                server.last = None;
            }
            ui.put(server.clone());
            // The old secret belongs to the other way of signing in, or to another server.
            if server.secret() != before.secret() {
                ui.forget_secret(&before).await;
            }
            if let Some(secret) = now.secret {
                ui.keep_secret(&server, secret).await;
            }
        });
    }

    pub fn remove_server(self: &Rc<Self>, id: &str) {
        let Some(server) = self.servers.borrow().get(id).cloned() else { return };
        self.alone(async move |ui| {
            let q = Question { title: f("Remove {0}?", &[&server.name.as_str()]), text: t("The files on the server are not deleted."), ok: t("Remove"), danger: true, ..Default::default() };
            if !ui.ask(q).await {
                return;
            }
            if let Err(e) = ui.servers.borrow_mut().remove(&server.id) {
                ui.say(&text::error(&e));
            }
            // Adding it again then asks about its identity again. Others at the same address still rely on it.
            if !ui.servers.borrow().all().iter().any(|s| s.host == server.host) {
                let ports = server.port.map_or(vec![21, 22, 990], |p| vec![p]);
                ports.into_iter().for_each(|p| drop(ui.trust.forget(&server.host, p)));
            }
            ui.forget_secret(&server).await;
        });
    }

    fn put(&self, server: Server) {
        let result = self.servers.borrow_mut().put(server);
        if let Err(e) = result {
            self.say(&f("The server list could not be saved. {0}", &[&text::error(&e)]));
        }
    }

    async fn forget_secret(&self, server: &Server) {
        let (secrets, id) = (self.secrets.clone(), server.secret());
        if !run(async move { secrets.remove(&id).await }).await {
            self.say(&t("The password could not be removed from the keyring."));
        }
    }

    async fn keep_secret(&self, server: &Server, secret: String) {
        let (secrets, id, name) = (self.secrets.clone(), server.secret(), server.name.clone());
        if !run(async move { secrets.set(&id, &name, &secret).await }).await {
            self.say(&t("This PC has no keyring for passwords. The app will ask for it again next time."));
        }
    }

    /// Connects and shows the server. Fails with `None` if the user has called it off.
    async fn connect(self: &Rc<Self>, server: &Server, entered: Option<String>) -> std::result::Result<(), Option<Error>> {
        let mut secret = entered.clone();
        if secret.is_none() && !server.id.is_empty() {
            let (secrets, id) = (self.secrets.clone(), server.secret());
            secret = run(async move { secrets.get(&id).await }).await;
        }
        let mut new = entered.is_some();
        let ask = f("Password for {0}", &[&server.name.as_str()]);
        if secret.is_none() && server.key_file.is_none() && !server.user.is_empty() && self.demo.is_none() {
            secret = Some(self.ask_secret(&ask, "").await.ok_or(None)?);
            new = true;
        }
        let (browser, spoken, home) = loop {
            let browser = Arc::new(Browser::new(Arc::new(self.connector(server, secret.clone()))));
            let b = browser.clone();
            let work = run(async move { b.connect().await });
            let error = match self.working(&f("Connecting to {0}", &[&server.name.as_str()]), "", Duration::from_millis(300), work).await {
                None => return Err(None),
                Some(Ok((spoken, home))) => break (browser, spoken, home),
                Some(Err(e)) => e,
            };
            match error {
                Error::UnknownKey { host, port, key, fingerprint } => {
                    let kind = key.split(' ').next().unwrap_or_default().trim_start_matches("ssh-").to_uppercase();
                    // Reached before, so by now it should be known.
                    let again = server.spoken.is_some();
                    let q = Question {
                        title: t("Is this the right server?"),
                        text: if again { f("{0} did not show this code before. Somebody could be pretending to be your server.", &[&host.as_str()]) } else { f("This is your first connection to {0}. If your provider gave you its code, compare it:", &[&host.as_str()]) },
                        ok: t("Yes, connect"),
                        danger: again,
                        careful: true,
                        extra: Some(code(&format!("{kind}\n{fingerprint}"))),
                        ..Default::default()
                    };
                    if !self.ask(q).await {
                        return Err(None);
                    }
                    self.trust.accept_key(&host, port, &key).map_err(Some)?;
                }
                Error::UntrustedCertificate { host, port, fingerprint, reason, changed } => {
                    let changed = if changed { format!(" {}", t("It is not the one you accepted earlier.")) } else { String::new() };
                    let q = Question {
                        title: f("Do you trust {0}?", &[&host.as_str()]),
                        text: format!("{}{changed} {}", text::certificate(&reason), t("Somebody could be pretending to be your server.")),
                        ok: t("Connect anyway"),
                        danger: true,
                        extra: Some(code(&fingerprint)),
                        ..Default::default()
                    };
                    if !self.ask(q).await {
                        return Err(None);
                    }
                    self.trust.accept_certificate(&host, port, &fingerprint).map_err(Some)?;
                }
                Error::KeyChanged { host, port, fingerprint, .. } => {
                    let what = f("{0} does not have the code it had before. Somebody could be pretending to be your server, so nothing was sent.", &[&host.as_str()]);
                    let then = if self.trust.is_known_to_ssh_only(&host, port) { t("If your provider confirms the change, delete the old code from the file ~/.ssh/known_hosts.") } else { t("If your provider confirms the change, remove the server here and add it again.") };
                    let q = Question {
                        title: t("This may not be your server"),
                        text: format!("{what} {then}"),
                        ok: t("OK"),
                        info: true,
                        extra: Some(code(&fingerprint)),
                        ..Default::default()
                    };
                    self.ask(q).await;
                    return Err(None);
                }
                // With a new server, the form comes back instead.
                Error::LoginFailed if !server.id.is_empty() && server.key_file.is_none() => {
                    secret = Some(self.ask_secret(&ask, &text::error(&Error::LoginFailed)).await.ok_or(None)?);
                    new = true;
                }
                Error::KeyNeedsPassphrase => {
                    secret = Some(self.ask_secret(&ask, &text::error(&Error::KeyNeedsPassphrase)).await.ok_or(None)?);
                    new = true;
                }
                e => return Err(Some(e)),
            }
        };
        let now = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64);
        let mut server = Server { spoken: Some(spoken), last: Some(now), ..server.clone() };
        if server.id.is_empty() {
            server.id = Servers::new_id();
        }
        self.put(server.clone());
        if let Some(secret) = secret.filter(|_| new) {
            self.keep_secret(&server, secret).await;
        }
        let queue = Queue::new(browser.clone(), self.asker.clone(), RUNTIME.handle().clone());
        let start = server.start.clone().unwrap_or(home);
        self.show_server(Rc::new(Session { server, spoken, browser, queue, start }));
        Ok(())
    }

    fn connector(&self, s: &Server, secret: Option<String>) -> Connector {
        if let Some(demo) = &self.demo {
            // The address may be anything, but the folder must be one of the demonstration.
            let folder = demo.join("Servers").join(s.host.replace(['/', '\0'], "_").trim_start_matches('.'));
            let _ = std::fs::create_dir_all(&folder);
            return Connector::pretend(folder, s.protocol);
        }
        // What was found once is not searched for again: another door that suddenly opens may not be the server's.
        let protocol = s.spoken.filter(|_| s.protocol == Protocol::Auto).unwrap_or(s.protocol);
        let (password, passphrase) = if s.key_file.is_some() { (None, secret) } else { (secret, None) };
        Connector::new(Account { host: s.host.clone(), port: s.port, protocol, user: s.user.clone(), password, key_file: s.key_file.clone(), passphrase }, self.trust.clone())
    }

    fn show_server(self: &Rc<Self>, session: Rc<Session>) {
        let mut changes = session.queue.changes();
        self.sessions.borrow_mut().push(session.clone());
        let page = ServerPage::new(self, session.clone());
        page.set_narrow(self.narrow.get());
        page.show_hidden(self.hidden.get());
        self.nav.push(&page.page);
        self.page.replace(Some(page));
        // Follows the transfers until nobody is interested any more.
        let (weak, session) = (Rc::downgrade(self), Rc::downgrade(&session));
        spawn(async move {
            loop {
                let busy = {
                    let (Some(ui), Some(session)) = (weak.upgrade(), session.upgrade()) else { return };
                    ui.update();
                    if let Some(p) = ui.page.borrow().as_ref().filter(|p| Rc::ptr_eq(&p.session, &session)) {
                        p.transfers_changed();
                    }
                    session.queue.is_busy()
                };
                if busy {
                    glib::timeout_future(Duration::from_millis(250)).await;
                } else if changes.changed().await.is_err() {
                    return;
                }
            }
        });
    }

    pub fn disconnect(self: &Rc<Self>) {
        let ui = self.clone();
        let Some(page) = self.page.borrow().clone() else { return };
        if self.occupied.replace(true) {
            return;
        }
        spawn(async move {
            if page.may_close(&t("Disconnect")).await {
                ui.nav.pop_to_page(&ui.home.page);
                ui.page.take();
                page.close().await;
                // The rest stays for the list of transfers, and until everything has arrived.
                ui.sessions.borrow_mut().retain(|s| !s.queue.is_empty() || s.queue.is_busy());
            }
            ui.occupied.set(false);
            ui.update();
        });
    }

    pub fn forget_finished(&self) {
        self.sessions.borrow().iter().for_each(|s| s.queue.clear());
        let current = self.page.borrow().as_ref().map(|p| p.session.clone());
        self.sessions.borrow_mut().retain(|s| s.queue.is_busy() || current.as_ref().is_some_and(|c| Rc::ptr_eq(c, s)));
        self.update();
    }

    pub async fn may_quit(&self) -> bool {
        let page = self.page.borrow().clone();
        if let Some(page) = page {
            if !page.may_close(&t("Quit")).await {
                return false;
            }
        }
        if !self.sessions.borrow().iter().any(|s| s.queue.is_busy()) {
            return true;
        }
        self.ask(Question { title: t("Stop the transfers?"), text: t("Files are still being transferred."), ok: t("Quit"), danger: true, ..Default::default() }).await
    }

    /// Cleans up behind transfers and open files, but does not wait forever for a server.
    /// Without having `asked`, files that are open are only deleted if everything in them is on the server.
    pub async fn shut_down(&self, asked: bool) {
        self.window.set_visible(false);
        let queues: Vec<Queue> = self.sessions.borrow().iter().map(|s| s.queue.clone()).collect();
        // Work that would be lost comes first. Whatever does not make it in time is there again at the next start.
        if let Some(p) = self.page.take() {
            let save = async { if asked { p.close().await } else { p.save().await } };
            let _ = select(std::pin::pin!(save), glib::timeout_future(Duration::from_secs(5))).await;
        }
        let clean = async {
            for q in queues {
                run(async move { q.finish().await }).await;
            }
        };
        let _ = select(std::pin::pin!(clean), glib::timeout_future(Duration::from_secs(5))).await;
    }

    /// Changes that did not reach a server the last time are moved to where the user finds them.
    pub async fn recover(&self) {
        let (base, safe) = (self.edits(), self.safe());
        if let Some(found) = run(async move { Edit::tidy(&base, &safe) }).await {
            self.tell_saved(found).await;
        }
    }

    pub async fn tell_saved(&self, (names, folder): (Vec<String>, PathBuf)) {
        let place = folder.strip_prefix(glib::home_dir()).map_or_else(|_| folder.to_string_lossy().into_owned(), |p| format!("~/{}", p.display()));
        let names = names.iter().map(|n| visible(n)).collect::<Vec<_>>().join(", ");
        let q = Question { title: t("Your changes are safe"), text: f("{0} did not reach the server. You find it in the folder {1}.", &[&names, &visible(&place)]), ok: t("Open folder"), no: Some(t("OK")), ..Default::default() };
        if self.ask(q).await {
            let _ = gtk::FileLauncher::new(Some(&gio::File::for_path(folder))).launch_future(Some(&self.window)).await;
        }
    }

    /// Where the copies of open files are.
    pub fn edits(&self) -> PathBuf {
        self.data.join("edits")
    }

    /// Where work is kept that has no other place.
    pub fn safe(&self) -> PathBuf {
        match &self.demo {
            Some(_) => self.data.join(crate::NAME),
            None => glib::user_special_dir(glib::UserDirectory::Documents).unwrap_or_else(glib::home_dir).join(crate::NAME),
        }
    }
}

/// Shows a dialog and waits for the answer. The ready-made way crashes when nobody waits any more (libadwaita-rs 0.9).
fn choose(d: &adw::AlertDialog, window: &adw::ApplicationWindow) -> impl Future<Output = String> + Unpin {
    let (tx, rx) = oneshot::channel();
    let tx = RefCell::new(Some(tx));
    d.connect_response(None, move |_, answer| {
        if let Some(tx) = tx.take() {
            let _ = tx.send(answer.to_string());
        }
    });
    d.present(Some(window));
    Box::pin(async { rx.await.unwrap_or_else(|_| "cancel".into()) })
}

/// The fingerprint of a server. Can be selected for comparing it.
fn code(text: &str) -> gtk::Widget {
    let l = wrapped(text, &["key"]);
    l.set_xalign(0.5);
    l.set_justify(gtk::Justification::Center);
    l.set_selectable(true);
    l.set_focusable(false);
    l.upcast()
}
