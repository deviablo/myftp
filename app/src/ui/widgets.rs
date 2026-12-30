//! Building blocks that several pages share.

use adw::prelude::*;
use gtk::{glib, pango, Align, Orientation};
use std::rc::{Rc, Weak};

/// Calls `f` with the owner as long as it exists.
pub fn on<T: 'static>(weak: &Weak<T>, f: impl Fn(&Rc<T>) + 'static) -> impl Fn() + 'static {
    let weak = weak.clone();
    move || {
        if let Some(x) = weak.upgrade() {
            f(&x)
        }
    }
}

pub fn vbox(space: i32) -> gtk::Box {
    gtk::Box::new(Orientation::Vertical, space)
}
pub fn hbox(space: i32) -> gtk::Box {
    gtk::Box::new(Orientation::Horizontal, space)
}

pub fn label(text: &str, classes: &[&str]) -> gtk::Label {
    gtk::Label::builder().label(text).xalign(0.0).css_classes(classes.to_vec()).build()
}
/// Breaks into several lines.
pub fn wrapped(text: &str, classes: &[&str]) -> gtk::Label {
    let l = label(text, classes);
    l.set_wrap(true);
    l.set_wrap_mode(pango::WrapMode::WordChar);
    l
}
/// Stays on one line and is cut off if necessary.
pub fn line(text: &str, classes: &[&str]) -> gtk::Label {
    let l = label(text, classes);
    l.set_ellipsize(pango::EllipsizeMode::End);
    l
}

pub fn clear(b: &gtk::Box) {
    while let Some(c) = b.first_child() {
        b.remove(&c);
    }
}

pub fn button(text: &str, classes: &[&str], f: impl Fn() + 'static) -> gtk::Button {
    let b = gtk::Button::builder().label(text).css_classes(classes.to_vec()).valign(Align::Center).build();
    b.connect_clicked(move |_| f());
    b
}

/// A button with only a symbol, and words for those who wonder or cannot see it.
pub fn symbol(icon: &str, what: &str, f: impl Fn() + 'static) -> gtk::Button {
    let b = gtk::Button::builder().icon_name(icon).tooltip_text(what).css_classes(["flat"]).valign(Align::Center).build();
    b.update_property(&[gtk::accessible::Property::Label(what)]);
    b.connect_clicked(move |_| f());
    b
}

pub fn scroll(child: &impl IsA<gtk::Widget>) -> gtk::ScrolledWindow {
    gtk::ScrolledWindow::builder().hscrollbar_policy(gtk::PolicyType::Never).vexpand(true).child(child).build()
}

pub fn margins(w: &impl IsA<gtk::Widget>, sides: i32, top: i32) {
    w.set_margin_start(sides);
    w.set_margin_end(sides);
    w.set_margin_bottom(sides);
    w.set_margin_top(top);
}

/// A page with the header bar of the desktop. Its buttons, their order and their side are up to the desktop.
pub fn page(tag: &str, child: &impl IsA<gtk::Widget>, menu: &gtk::gio::Menu) -> (adw::NavigationPage, adw::HeaderBar) {
    let header = adw::HeaderBar::new();
    header.pack_end(&gtk::MenuButton::builder().icon_name("open-menu-symbolic").menu_model(menu).primary(true).tooltip_text(crate::l10n::t("Main menu")).build());
    let view = adw::ToolbarView::new();
    view.add_top_bar(&header);
    view.set_content(Some(child));
    let p = adw::NavigationPage::builder().tag(tag).title(crate::NAME).child(&view).build();
    (p, header)
}

pub fn chip(text: &str, kind: &str) -> gtk::Label {
    gtk::Label::builder().label(text).css_classes(["chip", kind]).valign(Align::Center).build()
}

/// A big message in the place of an empty list.
pub fn nothing(title: &str, text: &str) -> gtk::Box {
    let b = vbox(4);
    b.set_valign(Align::Center);
    b.set_vexpand(true);
    margins(&b, 30, 30);
    let (head, text) = (wrapped(title, &["heading"]), wrapped(text, &["dim-label"]));
    for l in [&head, &text] {
        l.set_justify(gtk::Justification::Center);
        l.set_xalign(0.5);
        l.set_visible(!l.text().is_empty());
        b.append(l);
    }
    b
}

pub fn spawn(f: impl std::future::Future<Output = ()> + 'static) {
    glib::spawn_future_local(f);
}

/// Changes a list with as little as possible, so that it neither jumps nor flickers.
pub fn update_store<T: PartialEq + 'static>(store: &gtk::gio::ListStore, old: &mut Vec<Rc<T>>, new: Vec<Rc<T>>) {
    let same = |a: &Rc<T>, b: &Rc<T>| **a == **b;
    let front = old.iter().zip(&new).take_while(|(a, b)| same(a, b)).count();
    let back = old[front..].iter().rev().zip(new[front..].iter().rev()).take_while(|(a, b)| same(a, b)).count();
    let (gone, end) = (old.len() - front - back, new.len() - back);
    let items: Vec<glib::BoxedAnyObject> = new[front..end].iter().map(|r| glib::BoxedAnyObject::new(r.clone())).collect();
    if gone > 0 || !items.is_empty() {
        // The rows that stay keep their old objects, which are equal.
        old.splice(front..front + gone, new[front..end].iter().cloned());
        store.splice(front as u32, gone as u32, &items);
    }
}

/// Opens a menu in `parent`: where the mouse is, or at something with a size.
pub fn pop_up(parent: &impl IsA<gtk::Widget>, menu: &gtk::gio::Menu, group: Option<&gtk::gio::SimpleActionGroup>, at: (i32, i32), size: Option<(i32, i32)>) {
    let popover = gtk::PopoverMenu::from_model(Some(menu));
    popover.insert_action_group("row", group);
    popover.set_parent(parent);
    let (width, height) = size.unwrap_or((1, 1));
    popover.set_pointing_to(Some(&gtk::gdk::Rectangle::new(at.0, at.1, width, height)));
    if size.is_none() {
        popover.set_has_arrow(false);
        popover.set_halign(Align::Start);
    }
    popover.connect_closed(|p| {
        // The action still needs it.
        let p = p.clone();
        glib::idle_add_local_once(move || p.unparent());
    });
    popover.popup();
}
