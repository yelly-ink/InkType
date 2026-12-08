//! The typing suggestion's grey text and the `;;` rewrite preview, drawn by AppKit in a plain
//! borderless panel: no web page, so no WebContent process and no page to lay out per suggestion
//! (typing-perf/result.md). The panel never takes the keyboard or the mouse. This file has what
//! to draw and where; the app draws it (its `ghost_panel.rs`, through `completions::TypistHost`).

/// sRGB colors with alpha, the values the old ghost page's CSS used.
pub type Rgba = (f64, f64, f64, f64);

#[derive(Debug, PartialEq)]
pub struct Palette {
    pub text: Rgba,
    pub preview_bg: Rgba,
    pub preview_line: Rgba,
}

pub fn palette(dark: bool) -> Palette {
    if dark {
        Palette { text: (1.0, 1.0, 1.0, 0.6), preview_bg: (40.0 / 255.0, 40.0 / 255.0, 40.0 / 255.0, 0.96), preview_line: (1.0, 1.0, 1.0, 0.15) }
    } else {
        Palette { text: (0.0, 0.0, 0.0, 0.55), preview_bg: (250.0 / 255.0, 250.0 / 255.0, 250.0 / 255.0, 0.96), preview_line: (0.0, 0.0, 0.0, 0.12) }
    }
}

pub const PREVIEW_KEYS: &str = "Tab replaces · Esc keeps yours";
/// The preview box's padding (vertical, horizontal), the gap above the keys line and its size.
pub const PAD: (f64, f64) = (6.0, 9.0);
pub const KEYS_GAP: f64 = 4.0;
pub const KEYS_SCALE: f64 = 0.8;

/// AppKit's y for a frame whose top edge is `top` in screen points from the top of the primary
/// display (the coordinates Accessibility reports).
pub fn appkit_y(primary_h: f64, top: f64, h: f64) -> f64 {
    primary_h - top - h
}

/// What to draw.
pub enum Draw<'a> {
    /// Grey text centred on the panel's height, its left edge at the panel's.
    Text { text: &'a str, px: f64 },
    /// `note` goes before the keys on the keys line (why a fix shows untranslated).
    Preview { text: &'a str, px: f64, note: Option<&'a str> },
}

/// The preview's keys line.
pub fn keys_line(note: Option<&str>) -> String {
    match note {
        Some(n) => format!("{n} · {PREVIEW_KEYS}"),
        None => PREVIEW_KEYS.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn colors_match_the_old_ghost_page_in_light_and_dark() {
        // ghost.html: --ghost rgba(0,0,0,.55) / rgba(255,255,255,.6), --preview-bg rgba(250,250,250,.96) /
        // rgba(40,40,40,.96), --preview-line rgba(0,0,0,.12) / rgba(255,255,255,.15).
        let l = palette(false);
        assert_eq!((l.text, l.preview_line), ((0.0, 0.0, 0.0, 0.55), (0.0, 0.0, 0.0, 0.12)));
        assert_eq!(l.preview_bg, (250.0 / 255.0, 250.0 / 255.0, 250.0 / 255.0, 0.96));
        let d = palette(true);
        assert_eq!((d.text, d.preview_line), ((1.0, 1.0, 1.0, 0.6), (1.0, 1.0, 1.0, 0.15)));
        assert_eq!(d.preview_bg, (40.0 / 255.0, 40.0 / 255.0, 40.0 / 255.0, 0.96));
    }

    #[test]
    fn top_left_points_become_appkit_bottom_left() {
        // A 15 pt line whose top is 100 pt below the top of a 1117 pt primary display.
        assert_eq!(appkit_y(1117.0, 100.0, 15.0), 1002.0);
        // A display above the primary one has negative top-left y and lands above its height.
        assert_eq!(appkit_y(1117.0, -500.0, 15.0), 1602.0);
    }
}
