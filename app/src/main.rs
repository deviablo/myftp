mod art;
mod demo;
mod l10n;
mod look;
mod text;
mod ui;

use adw::prelude::*;
use gtk::{gio, glib};
use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;
use ui::Ui;

/// The name is not translated.
pub const NAME: &str = "My FTP";
pub const APP_ID: &str = "io.github.deviablo.myftp";

struct Args {
    demo: Option<PathBuf>,
    language: Option<String>,
    /// For screenshots: "light" or "dark".
    theme: Option<String>,
}

fn usage(code: i32) -> ! {
    eprintln!("my-ftp [--lang en|de|es|fr|it|pt-BR] [--demo FOLDER] [--light|--dark] [--version]");
    std::process::exit(code)
}

fn args() -> Args {
    let mut a = Args { demo: None, language: None, theme: None };
    let mut all = std::env::args().skip(1);
    while let Some(x) = all.next() {
        match x.as_str() {
            "--demo" => match all.next().and_then(|p| std::path::absolute(p).ok()) {
                Some(folder) => a.demo = Some(folder),
                // Never the real servers by mistake.
                None => usage(2),
            },
            "--lang" => a.language = all.next(),
            "--light" | "--dark" => a.theme = Some(x[2..].into()),
            "--version" => {
                println!("{NAME} {}", env!("CARGO_PKG_VERSION"));
                std::process::exit(0)
            }
            _ => usage(if x == "--help" { 0 } else { 2 }),
        }
    }
    a
}

fn main() -> glib::ExitCode {
    let args = args();
    let id = if args.demo.is_some() { format!("{APP_ID}.Demo") } else { APP_ID.to_string() };
    glib::set_prgname(Some(APP_ID));
    let app = adw::Application::builder().application_id(id).build();
    if let Err(e) = app.register(gio::Cancellable::NONE) {
        eprintln!("{e}");
        return glib::ExitCode::FAILURE;
    }
    l10n::start(args.language.as_deref());
    glib::set_application_name(NAME);
    if let Some(Err(e)) = args.demo.as_deref().map(demo::prepare) {
        eprintln!("{e}");
        return glib::ExitCode::FAILURE;
    }

    let ui: Rc<RefCell<Option<Rc<Ui>>>> = Default::default();
    app.connect_activate(move |app| {
        // It is running already; a second start only shows the window.
        if let Some(ui) = &*ui.borrow() {
            ui.window.present();
            return;
        }
        if let Some(new) = begin(app, &args) {
            ui.replace(Some(new));
        }
    });
    app.run_with_args::<&str>(&[])
}

fn begin(app: &adw::Application, args: &Args) -> Option<Rc<Ui>> {
    if let Some(theme) = &args.theme {
        app.style_manager().set_color_scheme(if theme == "dark" { adw::ColorScheme::ForceDark } else { adw::ColorScheme::ForceLight });
    }
    let css = gtk::CssProvider::new();
    css.load_from_string(include_str!("style.css"));
    gtk::style_context_add_provider_for_display(&gtk::gdk::Display::default()?, &css, gtk::STYLE_PROVIDER_PRIORITY_APPLICATION);
    let ui = Ui::new(app, args.demo.clone());
    look::keep_readable(&ui.window, &app.style_manager());
    actions(app, &ui);
    ui.window.present();
    let u = ui.clone();
    glib::spawn_future_local(async move { u.recover().await });
    Some(ui)
}

fn actions(app: &adw::Application, ui: &Rc<Ui>) {
    let add = |name: &str, keys: &[&str], run: fn(&Rc<Ui>)| {
        let a = gio::SimpleAction::new(name, None);
        let ui = ui.clone();
        a.connect_activate(move |_, _| run(&ui));
        app.add_action(&a);
        app.set_accels_for_action(&format!("app.{name}"), keys);
    };
    add("about", &[], |ui| ui.about());
    add("quit", &["<Control>q"], |ui| ui.window.close());
    add("close", &["<Control>w"], |ui| ui.window.close());
    add("transfers", &["<Control>t"], |ui| ui.show_transfers());
    add("compare", &[], |ui| ui.compare());
    add("refresh", &["F5", "<Control>r"], |ui| ui.refresh());
    let hidden = gio::SimpleAction::new_stateful("hidden", None, &false.to_variant());
    let u = ui.clone();
    hidden.connect_activate(move |a, _| {
        let on = a.state().and_then(|s| s.get::<bool>()) != Some(true);
        a.set_state(&on.to_variant());
        u.show_hidden(on);
    });
    app.add_action(&hidden);
    app.set_accels_for_action("app.hidden", &["<Control>h"]);

    let (a, u) = (app.clone(), ui.clone());
    ui.window.connect_close_request(move |_| {
        let (app, ui) = (a.clone(), u.clone());
        glib::spawn_future_local(async move {
            if ui.may_quit().await {
                ui.shut_down(true).await;
                app.quit();
            }
        });
        glib::Propagation::Stop
    });
    // The session ends or the package is being updated. There is nobody to ask, but time to clean up.
    for signal in [15, 2, 1] {
        let (app, ui) = (app.clone(), ui.clone());
        glib_unix::unix_signal_add_local(signal, move || {
            let (app, ui) = (app.clone(), ui.clone());
            glib::spawn_future_local(async move {
                ui.shut_down(false).await;
                app.quit();
            });
            glib::ControlFlow::Continue
        });
    }
}
