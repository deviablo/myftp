//! Some desktops write their own colours to `~/.config/gtk-4.0/gtk.css`. That is fine, unless the
//! accent colour they pick cannot be read. Only then the app uses its own blue.

use gtk::gdk::RGBA;
use gtk::prelude::*;

/// Below this, text on a button or a switch on the window can hardly be seen. All accent colours of GNOME are above.
const READABLE: f32 = 2.0;

fn luminance(c: &RGBA) -> f32 {
    let l = |x: f32| if x <= 0.04045 { x / 12.92 } else { ((x + 0.055) / 1.055).powf(2.4) };
    0.2126 * l(c.red()) + 0.7152 * l(c.green()) + 0.0722 * l(c.blue())
}

/// From 1 (the same) to 21 (black on white), as in the WCAG.
fn contrast(a: &RGBA, b: &RGBA) -> f32 {
    let (a, b) = (luminance(a) + 0.05, luminance(b) + 0.05);
    a.max(b) / a.min(b)
}

/// The colours to use instead, if the accent colour is not readable.
fn replacement(window: &RGBA, accent: &RGBA, on_accent: &RGBA) -> Option<String> {
    if contrast(accent, on_accent) >= READABLE && contrast(accent, window) >= READABLE {
        return None;
    }
    let text = if luminance(window) < 0.18 { "#78aeed" } else { "#1c71d8" };
    Some(format!("@define-color accent_bg_color #3584e4; @define-color accent_fg_color white; @define-color accent_color {text};"))
}

/// Watches over the colours of a window as long as it lives.
pub fn keep_readable(window: &adw::ApplicationWindow, style: &adw::StyleManager) {
    let css = gtk::CssProvider::new();
    // The file of the desktop has the priority USER.
    gtk::style_context_add_provider_for_display(&WidgetExt::display(window), &css, gtk::STYLE_PROVIDER_PRIORITY_USER + 1);
    let window = window.downgrade();
    let check = move || {
        let Some(w) = window.upgrade() else { return };
        css.load_from_string("");
        #[allow(deprecated)] // There is no other way to ask for a named colour.
        let color = |name| w.style_context().lookup_color(name);
        if let (Some(bg), Some(accent), Some(on)) = (color("window_bg_color"), color("accent_bg_color"), color("accent_fg_color")) {
            css.load_from_string(&replacement(&bg, &accent, &on).unwrap_or_default());
        }
    };
    check();
    style.connect_dark_notify(move |_| check());
}

#[cfg(test)]
mod tests {
    use super::*;

    fn c(hex: &str) -> RGBA {
        RGBA::parse(hex).unwrap()
    }

    #[test]
    fn colours_of_gnome_stay() {
        for accent in ["#3584e4", "#2190a4", "#3a944a", "#c88800", "#ed5b00", "#e62d42", "#d56199", "#9141ac", "#6f8396"] {
            for window in ["#fafafb", "#222226"] {
                assert_eq!(replacement(&c(window), &c(accent), &c("white")), None, "{accent} on {window}");
            }
        }
    }

    #[test]
    fn unreadable_colours_are_replaced() {
        // COSMIC without an accent colour: black on dark grey.
        assert!(replacement(&c("#1b1b1b"), &c("#2e2e2e"), &c("black")).unwrap().contains("#78aeed"));
        assert!(replacement(&c("#fafafb"), &c("#eeeeee"), &c("black")).unwrap().contains("#1c71d8"));
    }
}
