//! The pictures of the app: servers as drives with a sheet of glass above, seen from the same angle everywhere.
//! They are painted once and then only moved by the graphics card.

use gtk::cairo::{self, Context, Format, ImageSurface, LineCap, LineJoin, LinearGradient, Matrix};
use gtk::prelude::*;
use gtk::subclass::prelude::*;
use gtk::{gdk, glib, graphene};
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::f64::consts::{PI, TAU};

/// Dark and light colour of a server, in the order in which new ones get them.
const COLORS: [(u32, u32); 4] = [(0x2B83D6, 0x5AB4FF), (0x239A8F, 0x4FD3C4), (0x8159C9, 0xB79BFF), (0xDD6640, 0xFF9F6B)];

/// The colour of progress on the blue panel.
pub const TONE: u32 = 0x6FDCFF;

fn color(cr: &Context, rgb: u32, alpha: f64) {
    cr.set_source_rgba((rgb >> 16 & 255) as f64 / 255.0, (rgb >> 8 & 255) as f64 / 255.0, (rgb & 255) as f64 / 255.0, alpha);
}

fn slope(from: (u32, f64), to: (u32, f64)) -> LinearGradient {
    let g = LinearGradient::new(0.0, 0.0, 128.0, 128.0);
    for (at, (c, a)) in [(0.0, from), (1.0, to)] {
        g.add_color_stop_rgba(at, (c >> 16 & 255) as f64 / 255.0, (c >> 8 & 255) as f64 / 255.0, (c & 255) as f64 / 255.0, a);
    }
    g
}

fn plate(cr: &Context, x: f64, y: f64, w: f64, h: f64, r: f64) {
    cr.new_sub_path();
    cr.arc(x + w - r, y + r, r, -PI / 2.0, 0.0);
    cr.arc(x + w - r, y + h - r, r, 0.0, PI / 2.0);
    cr.arc(x + r, y + h - r, r, PI / 2.0, PI);
    cr.arc(x + r, y + r, r, PI, PI * 1.5);
    cr.close_path();
}

/// Draws on a square of 128 units that lies flat at the height `y`.
fn at(cr: &Context, y: f64, draw: impl FnOnce(&Context)) {
    cr.save().unwrap();
    cr.transform(Matrix::new(0.866, 0.5, -0.866, 0.5, 160.0, y));
    draw(cr);
    cr.restore().unwrap();
}

fn fill(cr: &Context) {
    cr.fill().unwrap();
}
fn stroke(cr: &Context, width: f64) {
    // Pointed joins would stick out where an arc meets a line in the slanted view.
    cr.set_line_join(LineJoin::Round);
    cr.set_line_width(width);
    cr.stroke().unwrap();
}

/// White lines in a box of 20 units.
fn symbol(cr: &Context, lines: &[&[(f64, f64)]], x: f64, y: f64, zoom: f64) {
    cr.save().unwrap();
    cr.translate(x, y);
    cr.scale(zoom, zoom);
    // Upright for whoever looks at the slanted sheet.
    cr.translate(10.0, 10.0);
    cr.rotate(-PI / 4.0);
    cr.translate(-10.0, -10.0);
    color(cr, 0xFFFFFF, 1.0);
    cr.set_line_cap(LineCap::Round);
    for line in lines {
        cr.new_sub_path();
        line.iter().for_each(|p| cr.line_to(p.0, p.1));
    }
    stroke(cr, 1.5);
    cr.restore().unwrap();
}

const ARROW: [&[(f64, f64)]; 2] = [&[(10.0, 17.0), (10.0, 3.0)], &[(4.0, 9.0), (10.0, 3.0), (16.0, 9.0)]];
const SCREEN: [&[(f64, f64)]; 2] = [&[(3.0, 4.0), (17.0, 4.0), (17.0, 13.0), (3.0, 13.0), (3.0, 4.0)], &[(6.5, 16.5), (13.5, 16.5)]];

/// Paints into a picture for the graphics card. `area` is the part of the drawing it shows.
fn texture(area: (f64, f64, f64, f64), zoom: f64, draw: impl FnOnce(&Context)) -> gdk::Texture {
    let (w, h) = ((area.2 * zoom).ceil() as i32, (area.3 * zoom).ceil() as i32);
    let mut s = ImageSurface::create(Format::ARgb32, w, h).unwrap();
    {
        let cr = Context::new(&s).unwrap();
        cr.scale(zoom, zoom);
        cr.translate(-area.0, -area.1);
        draw(&cr);
    }
    s.flush();
    let stride = s.stride() as usize;
    let bytes = glib::Bytes::from(&*s.data().unwrap());
    let format = if cfg!(target_endian = "little") { gdk::MemoryFormat::B8g8r8a8Premultiplied } else { gdk::MemoryFormat::A8r8g8b8Premultiplied };
    gdk::MemoryTexture::new(w, h, format, &bytes, stride).upcast()
}

// ---- Small pictures

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Icon {
    /// With the number of its colour.
    Server(usize),
    Pc,
}

thread_local!(static ICONS: RefCell<HashMap<Icon, gdk::Texture>> = Default::default());

/// A small picture, `height` pixels high.
pub fn icon(kind: Icon, height: i32) -> gtk::Image {
    let kind = if let Icon::Server(c) = kind { Icon::Server(c % COLORS.len()) } else { kind };
    let p = gtk::Image::builder().pixel_size(height * 228 / 200).valign(gtk::Align::Center).accessible_role(gtk::AccessibleRole::Presentation).build();
    let area = if kind == Icon::Pc { (46.0, -6.0, 228.0, 186.0) } else { (46.0, -6.0, 228.0, 200.0) };
    let t = ICONS.with_borrow_mut(|all| all.entry(kind).or_insert_with(|| texture(area, 1.4, |cr| small(cr, kind))).clone());
    p.set_paintable(Some(&t));
    p
}

fn full(cr: &Context, c: u32, a: f64) {
    plate(cr, 0.0, 0.0, 128.0, 128.0, 25.0);
    color(cr, c, a);
    fill(cr);
}

fn glass(cr: &Context, (dark, light): (u32, u32), alpha: f64) {
    full(cr, dark, alpha);
    full(cr, light, 0.55 * alpha);
    plate(cr, 0.0, 0.0, 128.0, 128.0, 25.0);
    cr.set_source(slope((0xFFFFFF, 0.35), (0xFFFFFF, 0.0))).unwrap();
    fill(cr);
    plate(cr, 2.0, 2.0, 124.0, 124.0, 23.0);
    color(cr, 0xFFFFFF, 0.75);
    stroke(cr, 3.5);
}

/// One drive of a server, with its upper side at the height `top`.
fn drive(cr: &Context, top: f64) {
    let mut y = top + 18.0;
    while y > top {
        at(cr, y, |cr| full(cr, if y > top + 16.0 { 0x5D7DA6 } else { 0x87A6CC }, 1.0));
        y -= 2.0;
    }
    at(cr, top, |cr| {
        plate(cr, 0.0, 0.0, 128.0, 128.0, 25.0);
        cr.set_source(slope((0xFFFFFF, 1.0), (0xC3D5EA, 1.0))).unwrap();
        fill(cr);
        plate(cr, 19.0, 98.0, 46.0, 9.0, 4.5);
        color(cr, 0x8FA9C8, 1.0);
        fill(cr);
        cr.arc(105.0, 103.0, 9.0, 0.0, TAU);
        color(cr, 0x1FD37E, 1.0);
        fill(cr);
    });
}

fn small(cr: &Context, kind: Icon) {
    match kind {
        Icon::Server(c) => {
            drive(cr, 44.0);
            at(cr, 0.0, |cr| glass(cr, COLORS[c], 0.96));
        }
        Icon::Pc => {
            at(cr, 46.0, |cr| full(cr, COLORS[0].0, 0.42));
            at(cr, 23.0, |cr| full(cr, COLORS[0].0, 0.75));
            at(cr, 0.0, |cr| {
                glass(cr, COLORS[0], 1.0);
                symbol(cr, &SCREEN, 24.0, 24.0, 4.0);
            });
        }
    }
}

// ---- The big picture

const SHEET: (f64, f64, f64, f64) = (46.0, -4.0, 228.0, 140.0);
const BASE: (f64, f64, f64, f64) = (32.0, 124.0, 256.0, 214.0);
/// Where the sheets float, from the lowest one, and their colours.
const SHEETS: [(f64, usize); 3] = [(84.0, 1), (44.0, 2), (4.0, 0)];
/// What always has to be seen: from the left, from the top, width and height. Beside it, files fly as far as there is room.
const VIEW: (f64, f64, f64, f64) = (24.0, -26.0, 272.0, 366.0);
/// Small files on their way: across, how far along they start, how big. Those on the left go up, those on the right come down.
const FILES: [(f64, f64, f64); 12] = [
    (12.0, 0.0, 0.9), (34.0, 0.38, 0.65), (20.0, 0.7, 0.75), (34.0, 0.9, 0.5), (-32.0, 0.22, 0.6), (-54.0, 0.58, 0.85), (-26.0, 0.82, 0.45),
    (306.0, 0.15, 0.7), (286.0, 0.5, 0.9), (308.0, 0.8, 0.6), (350.0, 0.32, 0.55), (368.0, 0.66, 0.8),
];
const FILE: (f64, f64, f64, f64) = (-22.0, -14.0, 44.0, 28.0);
/// The lamps of the two drives.
const LAMPS: [(f64, f64); 2] = [(161.7, 234.0), (161.7, 268.0)];
const LAMP: (f64, f64, f64, f64) = (-26.0, -20.0, 52.0, 40.0);
/// Seconds until the sheets have risen from the server.
const RISE: f64 = 1.8;
const DETAIL: f64 = 2.0;

mod imp {
    use super::*;

    #[derive(Default)]
    pub struct Art {
        pub sheets: RefCell<Vec<gdk::Texture>>,
        pub base: RefCell<Option<gdk::Texture>>,
        pub file: RefCell<Option<gdk::Texture>>,
        pub lamp: RefCell<Option<gdk::Texture>>,
        pub tick: RefCell<Option<gtk::TickCallbackId>>,
        pub clock: Cell<f64>,
        pub last: Cell<i64>,
        pub window: RefCell<Option<(gtk::Window, glib::SignalHandlerId)>>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for Art {
        const NAME: &'static str = "MyFtpArt";
        type Type = super::Art;
        type ParentType = gtk::Widget;
        fn class_init(c: &mut Self::Class) {
            c.set_accessible_role(gtk::AccessibleRole::Presentation);
        }
    }

    impl ObjectImpl for Art {
        fn constructed(&self) {
            self.parent_constructed();
            self.obj().set_can_target(false);
            self.base.replace(Some(texture(BASE, DETAIL, |cr| {
                at(cr, 184.0, |cr| {
                    plate(cr, -8.0, -8.0, 144.0, 144.0, 30.0);
                    color(cr, 0x020A1C, 0.35);
                    fill(cr);
                });
                drive(cr, 164.0);
                drive(cr, 130.0);
            })));
            self.file.replace(Some(texture(FILE, DETAIL, |cr| {
                cr.translate(-160.0, 0.0);
                at(cr, 0.0, |cr| {
                    plate(cr, -11.0, -11.0, 22.0, 22.0, 5.0);
                    color(cr, TONE, 0.75);
                    fill(cr);
                    plate(cr, -10.0, -10.0, 20.0, 20.0, 4.0);
                    color(cr, 0xFFFFFF, 0.9);
                    stroke(cr, 1.6);
                });
            })));
            self.lamp.replace(Some(texture(LAMP, DETAIL, |cr| {
                cr.scale(1.0, 0.7);
                let glow = cairo::RadialGradient::new(0.0, 0.0, 2.0, 0.0, 0.0, 25.0);
                glow.add_color_stop_rgba(0.0, 0.75, 1.0, 0.86, 0.95);
                glow.add_color_stop_rgba(0.35, 0.12, 0.95, 0.5, 0.55);
                glow.add_color_stop_rgba(1.0, 0.12, 0.95, 0.5, 0.0);
                cr.set_source(glow).unwrap();
                cr.paint().unwrap();
            })));
            let paint = |(i, (_, c)): (usize, &(f64, usize))| {
                texture(SHEET, DETAIL, |cr| {
                    at(cr, 0.0, |cr| {
                        glass(cr, COLORS[*c], 0.92);
                        if i == SHEETS.len() - 1 {
                            symbol(cr, &ARROW, 24.0, 24.0, 4.0);
                        }
                    })
                })
            };
            self.sheets.replace(SHEETS.iter().enumerate().map(paint).collect());
        }
    }

    impl WidgetImpl for Art {
        fn request_mode(&self) -> gtk::SizeRequestMode {
            gtk::SizeRequestMode::HeightForWidth
        }
        /// Grows with the window, so that the panel never looks empty, but leaves room for the servers below.
        fn measure(&self, o: gtk::Orientation, width: i32) -> (i32, i32, i32, i32) {
            if o == gtk::Orientation::Horizontal {
                return (200, 460, -1, -1);
            }
            let h = if width < 0 { 300 } else if width < 460 { (width * 11 / 10).clamp(300, 390) } else { (390 + (width - 460) / 4).min(480) };
            (h, h, -1, -1)
        }
        fn map(&self) {
            self.parent_map();
            if let Some(w) = self.obj().root().and_downcast::<gtk::Window>() {
                let me = self.obj().downgrade();
                let id = w.connect_is_active_notify(move |_| {
                    if let Some(m) = me.upgrade() {
                        m.update_motion()
                    }
                });
                self.window.replace(Some((w, id)));
            }
            self.obj().update_motion();
        }
        fn unmap(&self) {
            if let Some((w, id)) = self.window.take() {
                w.disconnect(id);
            }
            if let Some(t) = self.tick.take() {
                t.remove();
            }
            self.parent_unmap();
        }
        fn snapshot(&self, s: &gtk::Snapshot) {
            let o = self.obj();
            let zoom = (o.width() as f64 / VIEW.2).min(o.height() as f64 / VIEW.3);
            s.save();
            s.translate(&graphene::Point::new(((o.width() as f64 - VIEW.2 * zoom) / 2.0) as f32, ((o.height() as f64 - VIEW.3 * zoom) / 2.0) as f32));
            s.scale(zoom as f32, zoom as f32);
            s.translate(&graphene::Point::new(-VIEW.0 as f32, -VIEW.1 as f32));
            let put = |t: &gdk::Texture, a: (f64, f64, f64, f64), y: f64| {
                s.append_scaled_texture(t, gtk::gsk::ScalingFilter::Trilinear, &graphene::Rect::new(a.0 as f32, (a.1 + y) as f32, a.2 as f32, a.3 as f32));
            };
            if let Some(b) = &*self.base.borrow() {
                put(b, BASE, 0.0);
            }
            let faint = |t: &gdk::Texture, a: (f64, f64, f64, f64), (x, y): (f64, f64), size: f64, alpha: f64| {
                if alpha > 0.01 {
                    s.push_opacity(alpha);
                    put(t, (a.0 * size + x, a.1 * size, a.2 * size, a.3 * size), y);
                    s.pop();
                }
            };
            let time = self.clock.get();
            if let Some(t) = &*self.lamp.borrow() {
                for (i, place) in LAMPS.into_iter().enumerate() {
                    faint(t, LAMP, place, 1.0, o.shine(i));
                }
            }
            if let Some(t) = &*self.file.borrow() {
                let room = (o.width() as f64 / zoom - VIEW.2) / 2.0;
                for (x, start, size) in FILES {
                    if x - 24.0 * size < VIEW.0 - room || x + 24.0 * size > VIEW.0 + VIEW.2 + room {
                        continue;
                    }
                    let way = (time / 9.0 + start).fract();
                    let y = if x < 160.0 { 262.0 - 250.0 * way } else { 12.0 + 250.0 * way };
                    // They appear and vanish on the way, and only once the sheets are up.
                    faint(t, FILE, (x, y), size, (way * PI).sin().powf(0.7) * ((time - RISE) / 1.5).clamp(0.0, 1.0));
                }
            }
            for (i, t) in self.sheets.borrow().iter().enumerate() {
                let up = o.risen(i);
                // From the upper side of the server to its own place.
                faint(t, SHEET, (0.0, 124.0 + (SHEETS[i].0 - 124.0) * up + o.sway(i)), 1.0, (up * 2.5).min(1.0));
            }
            s.restore();
        }
    }
}

glib::wrapper! {
    /// A server with three floating sheets of glass.
    pub struct Art(ObjectSubclass<imp::Art>) @extends gtk::Widget, @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget;
}

impl Default for Art {
    fn default() -> Self {
        glib::Object::new()
    }
}

impl Art {
    /// Moves only while somebody looks: an unused window should not cost any power.
    fn update_motion(&self) {
        let i = self.imp();
        let active = i.window.borrow().as_ref().is_some_and(|w| w.0.is_active());
        // The sheets always finish rising, or a window in the background would show a half-finished picture.
        let wanted = self.is_mapped() && (active || i.clock.get() < RISE) && self.settings().is_gtk_enable_animations();
        let running = i.tick.borrow().is_some();
        if wanted && !running {
            i.last.set(0);
            let id = self.add_tick_callback(|a, clock| {
                let rising = a.imp().clock.get() < RISE;
                a.step(clock.frame_time());
                if rising && a.imp().clock.get() >= RISE {
                    // Asks again whether anybody is looking.
                    let a = a.clone();
                    glib::idle_add_local_once(move || a.update_motion());
                }
                glib::ControlFlow::Continue
            });
            i.tick.replace(Some(id));
        } else if !wanted {
            if let Some(t) = i.tick.take() {
                t.remove();
            }
        }
        self.queue_draw();
    }

    fn step(&self, now: i64) {
        let i = self.imp();
        let last = i.last.get();
        // 30 pictures a second are enough for slow movements.
        if last != 0 && now - last < 30_000 {
            return;
        }
        i.last.set(now);
        i.clock.set(i.clock.get() + if last == 0 { 0.016 } else { ((now - last) as f64 / 1e6).min(0.1) });
        self.queue_draw();
    }

    /// How much of its way up a sheet has done, from 0 to 1. The top one goes first.
    fn risen(&self, index: usize) -> f64 {
        if !self.settings().is_gtk_enable_animations() {
            return 1.0;
        }
        let t = (self.imp().clock.get() - 0.1 - 0.25 * (SHEETS.len() - 1 - index) as f64) / 1.1;
        1.0 - (1.0 - t.clamp(0.0, 1.0)).powi(3)
    }

    /// How far a sheet is from its place right now. The higher it floats, the further it moves.
    fn sway(&self, index: usize) -> f64 {
        let t = (self.imp().clock.get() - RISE).max(0.0);
        -(5.0 + 3.0 * index as f64) * (1.0 - ((t - index as f64 * 0.35) / 4.5 * TAU).cos()) * (t / 2.0).min(1.0)
    }

    /// How bright a lamp glows. The two take turns.
    fn shine(&self, index: usize) -> f64 {
        let t = (self.imp().clock.get() - RISE).max(0.0);
        (0.5 - 0.5 * ((t / 1.6 + index as f64 * 0.5) * TAU).cos()).powi(2) * (t / 1.0).min(1.0)
    }
}

// ---- Progress

/// Progress ring for the blue panel.
pub struct Ring {
    pub widget: gtk::DrawingArea,
    state: std::rc::Rc<Cell<f64>>,
}

impl Ring {
    pub fn new(size: i32, thick: f64) -> Self {
        let state = std::rc::Rc::new(Cell::new(0.0f64));
        let widget = gtk::DrawingArea::builder().content_width(size).content_height(size).accessible_role(gtk::AccessibleRole::Presentation).build();
        let s = state.clone();
        widget.set_draw_func(move |_, cr, width, height| {
            let part = s.get();
            let m = width.min(height) as f64 / 2.0;
            let r = m - thick / 2.0 - 1.0;
            cr.set_line_width(thick);
            cr.set_line_cap(cairo::LineCap::Round);
            cr.arc(m, m, r, 0.0, TAU);
            color(cr, 0xFFFFFF, 0.18);
            cr.stroke().unwrap();
            if part > 0.0 {
                cr.arc(m, m, r, -PI / 2.0, -PI / 2.0 + TAU * part.min(1.0));
                color(cr, TONE, 1.0);
                cr.stroke().unwrap();
            }
        });
        Self { widget, state }
    }
    pub fn set(&self, part: f64) {
        if self.state.replace(part) != part {
            self.widget.queue_draw();
        }
    }
}
