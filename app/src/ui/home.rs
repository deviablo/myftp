//! The overview: the blue panel and one tile per server.

use super::widgets::*;
use super::Ui;
use crate::art::{icon, Art, Icon};
use crate::l10n::t;
use crate::text;
use adw::prelude::*;
use ftp_core::{Protocol, Server};
use gtk::{gio, Align};
use std::cell::RefCell;
use std::rc::{Rc, Weak};

pub struct Home {
    pub page: adw::NavigationPage,
    stage: gtk::Box,
    left: gtk::Box,
    hero: gtk::Label,
    welcome: gtk::Box,
    choose: gtk::Label,
    art: Art,
    tiles: gtk::FlowBox,
    menu: gio::Menu,
    ui: Weak<Ui>,
    shown: RefCell<Option<(Vec<Server>, bool)>>,
}

impl Home {
    pub fn new(ui: &Weak<Ui>) -> Self {
        let stage = hbox(0);
        stage.add_css_class("stage");
        stage.set_overflow(gtk::Overflow::Hidden);
        let left = vbox(6);
        margins(&left, 40, 32);
        left.set_margin_bottom(32);
        left.set_margin_end(12);
        left.set_valign(Align::Center);
        left.set_hexpand(true);
        let hero = wrapped("", &["hero"]);
        hero.set_accessible_role(gtk::AccessibleRole::Heading);
        left.append(&hero);
        let choose = wrapped(&t("Choose a server and off you go."), &["soft"]);
        left.append(&choose);
        let welcome = vbox(6);
        welcome.append(&wrapped(&t("Bring files from your PC to your server, and back again."), &[]));
        let enter = button(&t("Add server"), &["main", "pill"], on(ui, |ui| ui.add_server()));
        enter.set_halign(Align::Start);
        enter.set_margin_top(18);
        welcome.append(&enter);
        left.append(&welcome);
        stage.append(&left);
        let art = Art::default();
        art.set_valign(Align::Center);
        art.set_hexpand(true);
        art.set_margin_end(16);
        art.set_margin_top(10);
        art.set_margin_bottom(10);
        stage.append(&art);

        let tiles = gtk::FlowBox::builder().selection_mode(gtk::SelectionMode::None).homogeneous(true).min_children_per_line(1).max_children_per_line(3).column_spacing(12).row_spacing(12).valign(Align::Start).build();
        let b = vbox(12);
        margins(&b, 20, 4);
        b.append(&stage);
        b.append(&tiles);
        let menu = gio::Menu::new();
        let (page, _) = page("home", &scroll(&b), &menu);
        Self { page, stage, left, hero, welcome, choose, art, tiles, menu, ui: ui.clone(), shown: Default::default() }
    }

    pub fn narrow(&self, b: &adw::Breakpoint) {
        b.add_setter(&self.left, "margin-start", Some(&24.to_value()));
        b.add_setter(&self.left, "margin-end", Some(&24.to_value()));
        b.add_setter(&self.art, "visible", Some(&false.to_value()));
        b.add_setter(&self.tiles, "max-children-per-line", Some(&2u32.to_value()));
    }

    /// `busy`: something is still being transferred.
    pub fn update(&self, servers: &[Server], busy: bool) {
        let now = (servers.to_vec(), busy);
        if self.shown.borrow().as_ref() == Some(&now) {
            return;
        }
        self.shown.replace(Some(now));
        let first = servers.is_empty();
        self.hero.set_text(&if first { t("Welcome") } else { t("Ready when you are") });
        self.welcome.set_visible(first);
        self.choose.set_visible(!first);
        self.stage.set_vexpand(first);
        self.tiles.set_visible(!first);
        self.tiles.remove_all();
        for s in servers {
            self.tiles.append(&gtk::FlowBoxChild::builder().child(&self.tile(s)).focusable(false).build());
        }
        let add = gtk::Button::builder().css_classes(["tile", "add"]).height_request(128).build();
        let b = vbox(6);
        b.set_valign(Align::Center);
        b.append(&gtk::Image::from_icon_name("list-add-symbolic"));
        b.append(&gtk::Label::new(Some(&t("Add server"))));
        add.set_child(Some(&b));
        let go = on(&self.ui, |ui| ui.add_server());
        add.connect_clicked(move |_| go());
        self.tiles.append(&gtk::FlowBoxChild::builder().child(&add).focusable(false).build());

        self.menu.remove_all();
        if busy {
            let m = gio::Menu::new();
            m.append(Some(&t("Transfers")), Some("app.transfers"));
            self.menu.append_section(None, &m);
        }
        self.menu.append_section(None, &super::last_menu());
    }

    fn tile(&self, s: &Server) -> gtk::Overlay {
        let b = vbox(1);
        let art = icon(Icon::Server(s.color), 44);
        art.set_halign(Align::Start);
        art.set_margin_bottom(6);
        b.append(&art);
        b.append(&line(&s.name, &["name"]));
        if s.host != s.name {
            b.append(&line(&s.host, &["caption", "dim-label"]));
        }
        let info = hbox(6);
        // Before the first contact, only what the user has chosen is known.
        let spoken = s.spoken.filter(|_| s.protocol == Protocol::Auto).unwrap_or(s.protocol);
        info.append(&line(&s.last.map_or_else(|| t("Never connected"), text::day), &["caption", "dim-label"]));
        if spoken == Protocol::Ftp {
            info.append(&chip(&t("not encrypted"), "warn"));
        }
        b.append(&info);
        let tile = gtk::Button::builder().css_classes(["tile"]).child(&b).height_request(128).build();
        let id = s.id.clone();
        let go = on(&self.ui, move |ui| ui.open_server(&id));
        tile.connect_clicked(move |_| go());

        let menu = gio::Menu::new();
        let (first, last) = (gio::Menu::new(), gio::Menu::new());
        first.append(Some(&t("Edit")), Some("tile.edit"));
        last.append(Some(&t("Remove")), Some("tile.remove"));
        menu.append_section(None, &first);
        menu.append_section(None, &last);
        let more = gtk::MenuButton::builder().icon_name("view-more-symbolic").menu_model(&menu).css_classes(["flat", "circular"]).halign(Align::End).valign(Align::Start).margin_top(8).margin_end(8).tooltip_text(t("More")).build();
        let group = gio::SimpleActionGroup::new();
        let add = |name: &str, run: fn(&Rc<Ui>, &str)| {
            let a = gio::SimpleAction::new(name, None);
            let id = s.id.clone();
            let go = on(&self.ui, move |ui| run(ui, &id));
            a.connect_activate(move |_, _| go());
            group.add_action(&a);
        };
        add("edit", |ui, id| ui.edit_server(id));
        add("remove", |ui, id| ui.remove_server(id));
        let o = gtk::Overlay::builder().child(&tile).build();
        o.add_overlay(&more);
        o.insert_action_group("tile", Some(&group));
        let click = gtk::GestureClick::builder().button(gtk::gdk::BUTTON_SECONDARY).build();
        let weak = o.downgrade();
        click.connect_pressed(move |_, _, x, y| if let Some(o) = weak.upgrade() {
            pop_up(&o, &menu, None, (x as i32, y as i32), None);
        });
        o.add_controller(click);
        o
    }
}

