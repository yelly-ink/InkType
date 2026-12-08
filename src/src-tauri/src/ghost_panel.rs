//! The typing suggestion's grey text and the `;;` rewrite preview, drawn by AppKit in a plain
//! borderless panel (typist-engine's `ghost.rs` says what to draw and where). The panel never takes the
//! keyboard or the mouse.

use typist_engine::ghost::{appkit_y, keys_line, palette, Draw, Rgba, KEYS_GAP, KEYS_SCALE, PAD, PREVIEW_KEYS};
use std::cell::RefCell;
use tauri_nspanel::objc2::rc::Retained;
use tauri_nspanel::objc2::{MainThreadMarker, MainThreadOnly};
use tauri_nspanel::objc2_app_kit::{
    NSApplication, NSBackingStoreType, NSBox, NSBoxType, NSColor, NSFont, NSPanel, NSScreen, NSTextField, NSTitlePosition,
    NSWindowAnimationBehavior, NSWindowCollectionBehavior, NSWindowStyleMask,
};
use tauri_nspanel::objc2_foundation::{NSPoint, NSRect, NSSize, NSString};

struct Views {
    panel: Retained<NSPanel>,
    line: Retained<NSTextField>,
    boxed: Retained<NSBox>,
    body: Retained<NSTextField>,
    keys: Retained<NSTextField>,
}

thread_local! {
    static VIEWS: RefCell<Option<Views>> = const { RefCell::new(None) };
}

fn color(c: Rgba) -> Retained<NSColor> {
    NSColor::colorWithSRGBRed_green_blue_alpha(c.0, c.1, c.2, c.3)
}

fn rect(x: f64, y: f64, w: f64, h: f64) -> NSRect {
    NSRect::new(NSPoint::new(x, y), NSSize::new(w, h))
}

fn build(mtm: MainThreadMarker) -> Views {
    let style = NSWindowStyleMask::Borderless | NSWindowStyleMask::NonactivatingPanel;
    let panel = NSPanel::initWithContentRect_styleMask_backing_defer(NSPanel::alloc(mtm), rect(0.0, 0.0, 1.0, 1.0), style, NSBackingStoreType::Buffered, false);
    // SAFETY: the panel is kept in VIEWS for the life of the app and never closed.
    unsafe { panel.setReleasedWhenClosed(false) };
    panel.setFloatingPanel(true);
    panel.setBecomesKeyOnlyIfNeeded(true);
    panel.setHidesOnDeactivate(false);
    panel.setIgnoresMouseEvents(true);
    panel.setOpaque(false);
    panel.setHasShadow(false);
    panel.setBackgroundColor(Some(&NSColor::clearColor()));
    panel.setAnimationBehavior(NSWindowAnimationBehavior::None);
    panel.setCollectionBehavior(NSWindowCollectionBehavior::CanJoinAllSpaces | NSWindowCollectionBehavior::FullScreenAuxiliary | NSWindowCollectionBehavior::IgnoresCycle);
    panel.setLevel(3); // NSFloatingWindowLevel, as the web ghost panel had
    let empty = NSString::from_str("");
    let line = NSTextField::labelWithString(&empty, mtm);
    let body = NSTextField::wrappingLabelWithString(&empty, mtm);
    let keys = NSTextField::labelWithString(&NSString::from_str(PREVIEW_KEYS), mtm);
    let boxed = NSBox::new(mtm);
    boxed.setBoxType(NSBoxType::Custom);
    boxed.setTitlePosition(NSTitlePosition::NoTitle);
    boxed.setBorderWidth(1.0);
    boxed.setCornerRadius(6.0);
    boxed.setContentViewMargins(NSSize::new(0.0, 0.0));
    let content = panel.contentView().expect("a panel has a content view");
    content.addSubview(&line);
    content.addSubview(&boxed);
    content.addSubview(&body);
    content.addSubview(&keys);
    Views { panel, line, boxed, body, keys }
}

fn dark(mtm: MainThreadMarker) -> bool {
    NSApplication::sharedApplication(mtm).effectiveAppearance().name().to_string().contains("Dark")
}

/// Places the panel at (`x`, `top`) in Accessibility's top-left screen points and draws `what`.
pub fn show(app: &tauri::AppHandle, x: f64, top: f64, w: f64, h: f64, what: Draw) {
    let (text, px, preview, keys) = match what {
        Draw::Text { text, px } => (text.to_string(), px, false, String::new()),
        Draw::Preview { text, px, note } => (text.to_string(), px, true, keys_line(note)),
    };
    let _ = app.run_on_main_thread(move || {
        let Some(mtm) = MainThreadMarker::new() else { return };
        VIEWS.with(|v| {
            let mut v = v.borrow_mut();
            let g = v.get_or_insert_with(|| build(mtm));
            let pal = palette(dark(mtm));
            let s = NSString::from_str(&text);
            let font = NSFont::systemFontOfSize(px);
            g.line.setHidden(preview);
            g.boxed.setHidden(!preview);
            g.body.setHidden(!preview);
            g.keys.setHidden(!preview);
            if preview {
                g.boxed.setFillColor(&color(pal.preview_bg));
                g.boxed.setBorderColor(&color(pal.preview_line));
                g.boxed.setFrame(rect(0.0, 0.0, w, h));
                g.body.setFont(Some(&font));
                g.body.setTextColor(Some(&color(pal.text)));
                g.body.setStringValue(&s);
                let inner = w - 2.0 * PAD.1;
                g.body.setPreferredMaxLayoutWidth(inner);
                let bh = g.body.sizeThatFits(NSSize::new(inner, h)).height;
                g.body.setFrame(rect(PAD.1, h - PAD.0 - bh, inner, bh));
                let (r, gr, b, a) = pal.text;
                g.keys.setFont(Some(&NSFont::systemFontOfSize(px * KEYS_SCALE)));
                g.keys.setTextColor(Some(&color((r, gr, b, a * 0.8))));
                g.keys.setStringValue(&NSString::from_str(&keys));
                g.keys.sizeToFit();
                let kh = g.keys.frame().size.height;
                g.keys.setFrameOrigin(NSPoint::new(PAD.1, h - PAD.0 - bh - KEYS_GAP - kh));
            } else {
                g.line.setFont(Some(&font));
                g.line.setTextColor(Some(&color(pal.text)));
                g.line.setStringValue(&s);
                g.line.sizeToFit();
                let fh = g.line.frame().size.height;
                g.line.setFrame(rect(0.0, ((h - fh) / 2.0).max(0.0), w, fh));
            }
            let screens = NSScreen::screens(mtm);
            let primary_h = if screens.count() > 0 { screens.objectAtIndex(0).frame().size.height } else { 0.0 };
            g.panel.setFrame_display(rect(x, appkit_y(primary_h, top, h), w, h), true);
            g.panel.orderFrontRegardless();
        });
    });
}

pub fn hide(app: &tauri::AppHandle) {
    let _ = app.run_on_main_thread(|| {
        VIEWS.with(|v| {
            if let Some(g) = v.borrow().as_ref() {
                g.panel.orderOut(None);
            }
        });
    });
}
