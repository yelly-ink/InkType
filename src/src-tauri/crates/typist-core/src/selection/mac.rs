//! macOS selection: port of the 0.8.0 `backend/selection.py` and `frontapp.py`.
//!
//! Layout. The top half is pure Rust with no platform calls (text helpers, parsers, the
//! read decision, and the Replace/Insert logic written against the `Field` trait). It compiles and
//! is tested on every OS, hence `#[allow(dead_code)]` on the parts only the macOS half calls.
//! `imp` (macOS only) holds the FFI: Accessibility, CoreGraphics and CoreFoundation through raw
//! `extern "C"` declarations, so no crate is needed for them. Every `unsafe` block is one call
//! plus a comment on why it is sound.
//!
//! The Cmd+C and Cmd+V fallbacks (save the clipboard, send the key, restore every pasteboard item)
//! still run the proven JXA scripts through `/usr/bin/osascript`, as the Python did. Text goes to
//! the paste script on stdin, never argv. Nothing here logs or stores selected text.

#![allow(dead_code)]

use super::{Anchor, Bounds, Mode, SelError, Target};
use std::io::{Read as _, Write as _};
use std::process::{Command, Stdio};
use std::sync::Mutex;
use std::thread;
use std::time::{Duration, Instant};

const COPY_TIMEOUT: Duration = Duration::from_millis(5000);
const PASTE_TIMEOUT: Duration = Duration::from_millis(5000);
const AX_TIMEOUT_S: f32 = 0.5;
const ELECTRON_SETTLE: Duration = Duration::from_millis(250);
const MAX_APP_CHARS: usize = 60;

/// Terminals take a paste as shell input, so they are never offered Replace or Insert.
const TERMINALS: &[&str] = &[
    "com.apple.Terminal", "com.googlecode.iterm2", "dev.warp.Warp-Stable", "dev.warp.Warp",
    "com.mitchellh.ghostty", "net.kovidgoyal.kitty", "io.alacritty", "co.zeit.hyper",
];
const EDITABLE_ROLES: &[&str] = &["AXTextField", "AXTextArea", "AXComboBox"];
/// Never offered the selection pen: Typist itself.
pub const OWN_BUNDLES: &[&str] = &["ink.yelly.typist"];
/// The longest a word is stretched at either edge when a selection starts or ends inside it.
const SNAP_MAX: usize = 64;
/// A union rectangle taller than this is the whole text view (Terminal answers 840x900), not a line.
pub const MAX_LINE_BOX: f64 = 80.0;
const SENTENCE_END: &[char] = &['.', '!', '?', '。', '！', '？'];

// ---------------------------------------------------------------------------------------------
// Pure helpers
// ---------------------------------------------------------------------------------------------

pub fn is_terminal(id: &str) -> bool {
    TERMINALS.contains(&id)
}

/// Selection text as Typist keeps it: one newline style, no NULs; indentation and ends kept.
pub fn normalize(text: &str) -> String {
    text.replace("\r\n", "\n").replace('\r', "\n").replace('\0', "")
}

pub fn same_text(a: &str, b: &str) -> bool {
    normalize(a).trim() == normalize(b).trim()
}

pub const WORD: &str = "com.microsoft.Word";
/// CFRange's location when nothing is selected (NSNotFound); Word reports it for a window that isn't key.
const NOT_FOUND: i64 = isize::MAX as i64;

/// Word names a split group as its focused element unless it is the active app with the keyboard
/// in the document (and the card has the keyboard while it reads), so its text is looked up in the
/// window instead: one AXTextArea per page, under AXLayoutArea.
pub fn word_needs_walk(bundle_id: &str, role: &str) -> bool {
    bundle_id == WORD && !EDITABLE_ROLES.contains(&role)
}

/// Of the page text areas' selected ranges, the first one that holds a selection.
pub fn word_page_with_selection(ranges: &[Option<(i64, i64)>]) -> Option<usize> {
    ranges.iter().position(|r| matches!(r, Some((loc, len)) if *len > 0 && *loc >= 0 && *loc != NOT_FOUND))
}

/// Controls whose AXValue is settable but is a number, not text: YouTube's Seek slider keeps focus
/// while the page's text stays selected.
const VALUE_CONTROL_ROLES: &[&str] = &["AXSlider"];

pub fn is_editable(role: Option<&str>, editable: Option<bool>, value_settable: bool, bundle_id: &str) -> bool {
    if is_terminal(bundle_id) || role.is_some_and(|r| VALUE_CONTROL_ROLES.contains(&r)) {
        return false;
    }
    role.map_or(false, |r| EDITABLE_ROLES.contains(&r)) || editable == Some(true) || value_settable
}

/// `text[start..end]` counted in UTF-16 code units, the unit Accessibility ranges use.
/// Half a surrogate pair at a cut is dropped (Python's `decode("utf-16-le", "ignore")`).
pub fn utf16_slice(text: &str, start: i64, end: i64) -> String {
    let units: Vec<u16> = text.encode_utf16().collect();
    let start = start.max(0) as usize;
    let end = end.max(0).min(units.len() as i64) as usize;
    if end <= start {
        return String::new();
    }
    char::decode_utf16(units[start..end].iter().copied()).filter_map(Result::ok).collect()
}

fn u16_len(s: &str) -> i64 {
    s.encode_utf16().count() as i64
}

/// East Asian Width W or F, as `unicodedata.east_asian_width` says for the scripts selections use.
// shortcut: the main CJK, kana, Hangul and full-width blocks only, not the whole Unicode table;
// enough for word snapping, where only letters and digits are asked about.
fn east_asian_wide(c: char) -> bool {
    matches!(c as u32,
        0x1100..=0x115F | 0x2E80..=0x303E | 0x3041..=0x33FF | 0x3400..=0x4DBF | 0x4E00..=0x9FFF | 0xA000..=0xA4CF
        | 0xAC00..=0xD7A3 | 0xF900..=0xFAFF | 0xFE30..=0xFE4F | 0xFF00..=0xFF60 | 0xFFE0..=0xFFE6
        | 0x1F300..=0x1F64F | 0x1F900..=0x1F9FF | 0x20000..=0x2FFFD | 0x30000..=0x3FFFD)
}

/// Han and kana runs have no spaces, so stretching into them would grab a whole sentence.
fn word_char(c: char) -> bool {
    (c.is_alphanumeric() || c == '_' || c == '\'') && !east_asian_wide(c)
}

/// The UTF-16 range widened so neither edge cuts a word in half. A rewrite of "eam will reveiw"
/// comes back as "The team will review", and writing that over the fragment leaves "tThe team" in
/// the field, so a selection that starts or ends inside a word is widened to the whole word first.
pub fn snap_to_words(value: &str, location: i64, length: i64) -> (i64, i64) {
    if length <= 0 {
        return (location, length);
    }
    let head: Vec<char> = utf16_slice(value, 0, location).chars().collect();
    let body: Vec<char> = utf16_slice(value, location, location + length).chars().collect();
    let tail: Vec<char> = utf16_slice(value, location + length, u16_len(value)).chars().collect();
    let (Some(first), Some(last)) = (body.first(), body.last()) else { return (location, length) };
    let mut left = 0i64;
    if word_char(*first) {
        let mut i = head.len();
        while i > 0 && head.len() - i < SNAP_MAX && word_char(head[i - 1]) {
            i -= 1;
        }
        left = head[i..].iter().map(|c| c.len_utf16() as i64).sum();
    }
    let mut right = 0i64;
    if word_char(*last) {
        let mut j = 0;
        while j < tail.len() && j < SNAP_MAX && word_char(tail[j]) {
            j += 1;
        }
        right = tail[..j].iter().map(|c| c.len_utf16() as i64).sum();
    }
    (location - left, length + left + right)
}

/// (starts mid-sentence, ends mid-sentence) for the UTF-16 range in the field's `value`: it starts
/// mid-sentence when the text before it on the same line doesn't end a sentence, and ends
/// mid-sentence when more of the line follows it.
pub fn fragment_edges(value: &str, location: i64, length: i64) -> (bool, bool) {
    let head_all = utf16_slice(value, 0, location);
    let head = head_all.rsplit('\n').next().unwrap_or("").trim_end();
    let tail_all = utf16_slice(value, location + length, u16_len(value));
    let tail = tail_all.split('\n').next().unwrap_or("").trim();
    (head.chars().last().is_some_and(|c| !SENTENCE_END.contains(&c)), !tail.is_empty())
}

/// normalize() turns \r\n into one character, which would shift every UTF-16 offset after it.
pub fn same_length(value: &str) -> String {
    value.replace('\r', "\n").replace('\0', " ")
}

/// The anchor of selected page text (text markers). Its box around the whole selection is the
/// selection itself, never a whole text view, so a box taller than a line still counts: the pen
/// goes past its bottom-right corner instead of at the pointer (Chrome's triple-clicked paragraph).
pub fn marker_anchor(start: Option<Bounds>, end: Option<Bounds>, union: Option<Bounds>) -> Option<Anchor> {
    if start.is_some() && end.is_some() {
        return anchor_from(start, end, None);
    }
    union.map(|u| Anchor { x: u.x, top: u.y, bottom: u.y + u.h, end_x: u.x + u.w, boxed: true })
}

/// How many markers to step back from a selection's end to reach its last visible character: a
/// trailing newline's box sits at the start of the next line.
pub fn marker_back_steps(text: &str) -> usize {
    1 + text.chars().rev().take_while(|c| *c == '\n' || *c == '\r').take(2).count()
}

/// True when `value`[range] is the selected text, so offsets into `value` can be trusted. Chrome
/// rich-text editors (Pippin) give an AXValue that skips list numbers, so its offsets drift from
/// AXSelectedTextRange, and a word snap computed on it moved the selection onto other text.
pub fn value_matches(value: Option<&str>, range: (i64, i64), selected: &str) -> bool {
    let Some(v) = value else { return false };
    let (loc, len) = range;
    same_text(&utf16_slice(&same_length(v), loc, loc + len), selected)
}

/// The card's anchor from the first and last characters' boxes, else from a box around the whole
/// selection when it is no taller than a line.
pub fn anchor_from(start: Option<Bounds>, end: Option<Bounds>, union: Option<Bounds>) -> Option<Anchor> {
    if let (Some(a), Some(b)) = (start, end) {
        return Some(Anchor { x: a.x, top: a.y, bottom: b.y + b.h, end_x: b.x + b.w, boxed: false });
    }
    union.filter(|u| u.h <= MAX_LINE_BOX).map(|u| Anchor { x: u.x, top: u.y, bottom: u.y + u.h, end_x: u.x + u.w, boxed: false })
}

/// Up to `before` characters before and `after` after the caret at UTF-16 `location`.
pub fn caret_context(value: &str, location: i64, before: usize, after: usize) -> (String, String) {
    let total = value.encode_utf16().count() as i64;
    let head: Vec<char> = utf16_slice(value, 0, location).chars().collect();
    let tail = utf16_slice(value, location, total);
    let head = if before > 0 { head[head.len().saturating_sub(before)..].iter().collect() } else { String::new() };
    let tail = if after > 0 { tail.chars().take(after).collect() } else { String::new() };
    (head, tail)
}

fn is_permission_error(stderr: &str) -> bool {
    let s = stderr.to_lowercase();
    ["assistive access", "not allowed to send keystrokes", "-1719", "-25211", "not trusted"].iter().any(|k| s.contains(k))
}

/// The copy script's result: the copied text, or the error. Never echoes stderr.
pub fn parse_copy_output(code: i32, stdout: &str, stderr: &str) -> Result<String, SelError> {
    if code != 0 {
        return Err(if is_permission_error(stderr) { SelError::Permission } else { SelError::Failed });
    }
    let trimmed = stdout.trim();
    let data: serde_json::Value = serde_json::from_str(if trimmed.is_empty() { "{}" } else { trimmed }).map_err(|_| SelError::Failed)?;
    let obj = data.as_object().ok_or(SelError::Failed)?;
    if obj.get("error").and_then(|v| v.as_str()) == Some("permission") {
        return Err(SelError::Permission);
    }
    if obj.get("copied").and_then(|v| v.as_bool()) != Some(true) {
        return Err(SelError::Empty);
    }
    let raw = obj.get("text").and_then(|v| v.as_str()).unwrap_or("");
    let text = normalize(raw);
    if !text.trim().is_empty() {
        return Ok(text);
    }
    // A copy with no text at all was an image or a file, not "nothing selected".
    Err(if raw.is_empty() { SelError::Failed } else { SelError::Empty })
}

/// The paste script's result. Only the script's own error key is used, never its stderr text.
pub fn parse_paste_output(code: i32, stdout: &str, stderr: &str) -> Result<(), SelError> {
    if code != 0 {
        return Err(if is_permission_error(stderr) { SelError::Permission } else { SelError::Failed });
    }
    let trimmed = stdout.trim();
    let data: serde_json::Value = serde_json::from_str(if trimmed.is_empty() { "{}" } else { trimmed }).unwrap_or_default();
    if data.get("ok").and_then(|v| v.as_bool()) == Some(true) {
        return Ok(());
    }
    Err(match data.get("error").and_then(|v| v.as_str()) {
        Some("expired") => SelError::Expired,
        Some("changed") => SelError::Changed,
        Some("caret") => SelError::Caret,
        Some("permission") => SelError::Permission,
        Some("focus") => SelError::Focus,
        Some("gone") => SelError::Gone,
        _ => SelError::Failed,
    })
}

pub fn clean_name(name: &str) -> String {
    let text: String = name.chars().map(|c| if c.is_control() { ' ' } else { c }).collect();
    text.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(MAX_APP_CHARS).collect()
}

/// (owner name, pid) of the first layer-0 window in front-to-back order. Layer 0 holds apps'
/// normal windows; Typist's overlay, the menu bar and the Dock sit on other layers.
pub fn topmost(windows: &[(i32, String, i32)]) -> (String, i32) {
    for (layer, owner, pid) in windows {
        let name = clean_name(owner);
        if *layer == 0 && !name.is_empty() && *pid > 0 {
            return (name, *pid);
        }
    }
    (String::new(), 0)
}

/// The .app folder an executable lives in, or "" (`/A.app/Contents/MacOS/A` -> `/A.app`).
pub fn bundle_path(exe: &str) -> String {
    match exe.find(".app/Contents/") {
        Some(i) => exe[..i + 4].to_string(),
        None => String::new(),
    }
}

/// CFBundleIdentifier from the bytes of an Info.plist (XML or binary).
pub fn parse_bundle_id(plist_bytes: &[u8]) -> String {
    plist::Value::from_reader(std::io::Cursor::new(plist_bytes))
        .ok()
        .and_then(|v| v.into_dictionary())
        .and_then(|d| d.get("CFBundleIdentifier").and_then(|v| v.as_string().map(str::to_string)))
        .unwrap_or_default()
}

/// The caret's box from its zero-length box and the box of the character before it. TextEdit
/// gives the zero-length box at the end of a line one line too high (live: y 238 for a caret on
/// the line at 251), while the character before ends at the caret's x on the right line; that
/// box, cut to zero width at its right edge, is used then. A newline before the caret ends
/// elsewhere, so the zero-length box stays.
pub fn caret_box(zero: Option<Bounds>, before: Option<Bounds>) -> Option<Bounds> {
    match (zero, before) {
        (Some(z), Some(b)) if (b.x + b.w - z.x).abs() <= 1.0 && b.y > z.y => Some(Bounds { x: b.x + b.w, y: b.y, w: 0.0, h: b.h }),
        (Some(z), _) => Some(z),
        (None, b) => b,
    }
}

/// Screen rectangle (global points, top-left origin, rounded), or None for an empty one.
pub fn rect_to_bounds(x: f64, y: f64, w: f64, h: f64) -> Option<Bounds> {
    if w <= 0.0 && h <= 0.0 {
        return None;
    }
    Some(Bounds { x: x.round(), y: y.round(), w: w.round(), h: h.round() })
}

/// What Accessibility said about the focused element, minus the element itself.
#[derive(Debug, Clone, Default)]
pub struct AxText {
    pub text: String,
    pub editable: bool,
    pub range: Option<(i64, i64)>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Decision {
    pub mode: Mode,
    pub text: String,
    pub source: &'static str,
    pub editable: bool,
}

/// Turn an Accessibility read into edit mode, write mode or an error, using Cmd+C when it helps.
///
/// Write mode needs an editable field whose caret is known to have nothing selected. Anything else
/// with no readable text tries the copy (for apps that hide AXSelectedText).
pub fn decide(ax: &AxText, copy_on: bool, copier: impl FnOnce() -> Result<String, SelError>) -> Result<Decision, SelError> {
    if !ax.text.trim().is_empty() {
        return Ok(Decision { mode: Mode::Edit, text: ax.text.clone(), source: "accessibility", editable: ax.editable });
    }
    let caret_known_empty = matches!(ax.range, Some((_, 0)));
    let write = Decision { mode: Mode::Write, text: String::new(), source: "accessibility", editable: true };
    if ax.editable && caret_known_empty {
        return Ok(write);
    }
    if copy_on {
        match copier() {
            Ok(text) => return Ok(Decision { mode: Mode::Edit, text, source: "copy", editable: ax.editable }),
            Err(SelError::Permission) => return Err(SelError::Permission),
            Err(_) => {}
        }
    }
    if ax.editable {
        return Ok(write);
    }
    Err(SelError::Empty)
}

// --- Replace and Insert, against an abstract focused field ---

/// The AX calls Replace and Insert make on one element. `MacField` implements it; tests fake it.
pub trait Field {
    /// Give the field's app the front, and a moment, before a write. Monaco puts its own selection
    /// back when its window is activated, so a write sent first would land on the old selection.
    fn front(&self) {}
    fn selected_text(&self) -> Option<String>;
    fn value(&self) -> Option<String>;
    fn range(&self) -> Option<(i64, i64)>;
    fn set_range(&self, location: i64, length: i64) -> bool;
    fn set_selected_text(&self, text: &str) -> bool;
    /// Clipboard paste into the app (Cmd+V), the fallback when AX writes do nothing.
    fn paste(&self, text: &str, collapse_to_end: bool) -> Result<(), SelError>;
    /// A password or other secure field.
    fn secure(&self) -> bool {
        false
    }
}

#[derive(Debug, Clone, Copy)]
pub struct Timing {
    pub settle: Duration,
    pub step: Duration,
    /// How long a paste has to show up in the field.
    pub paste_settle: Duration,
}
impl Default for Timing {
    fn default() -> Self {
        Timing { settle: Duration::from_millis(400), step: Duration::from_millis(50), paste_settle: Duration::from_millis(1000) }
    }
}

/// Some apps report success and change nothing (Chrome, Monaco): true once the field's value
/// changed from `before`, or when the value can't be read at all. Polled briefly, because an app
/// that applies the write a moment later would otherwise also get the paste fallback and the text
/// twice. Any change counts, even one the app reformatted, for the same reason.
fn landed(f: &dyn Field, before: Option<&str>, settle: Duration, step: Duration) -> bool {
    let Some(before) = before else { return true };
    let old = normalize(before);
    let deadline = Instant::now() + settle;
    loop {
        match f.value() {
            None => return true,
            Some(v) if normalize(&v) != old => return true,
            _ => {}
        }
        if Instant::now() >= deadline {
            return false;
        }
        thread::sleep(step);
    }
}

/// Paste, then confirm the field changed: Cmd+V sent while another window has the keyboard (Power
/// Pen's own card, say) reports success and writes nowhere.
fn paste_checked(f: &dyn Field, text: &str, before: Option<&str>, collapse_to_end: bool, t: Timing) -> Result<(), SelError> {
    f.paste(text, collapse_to_end)?;
    if landed(f, before, t.paste_settle, t.step) { Ok(()) } else { Err(SelError::Missed) }
}

/// The range once it equals `want`, or the last one read when it does not in time (VS Code applies
/// a range set about 50 ms later, so an immediate read still shows the old one).
fn wait_range(f: &dyn Field, want: (i64, i64), t: Timing) -> Option<(i64, i64)> {
    let deadline = Instant::now() + t.settle;
    loop {
        let now = f.range();
        if now == Some(want) || Instant::now() >= deadline {
            return now;
        }
        thread::sleep(t.step);
    }
}

/// The focused element a read came from, kept so Replace or Insert can write into it. Only the
/// core's replace and insert commands call these, after the user's click. Dropping it releases the
/// element.
pub struct TargetImpl<F: Field> {
    field: F,
    original: String,
    range: Option<(i64, i64)>,
    timing: Timing,
    lock: Mutex<()>,
}

impl<F: Field> TargetImpl<F> {
    pub fn new(field: F, original: String, range: Option<(i64, i64)>) -> Self {
        TargetImpl { field, original, range, timing: Timing::default(), lock: Mutex::new(()) }
    }
    pub fn with_timing(mut self, timing: Timing) -> Self {
        self.timing = timing;
        self
    }

    /// The selection is still the one the card read. An app without a readable AXSelectedText or
    /// range is not "changed". The range is checked too: after a shift-click VS Code kept
    /// reporting the old AXSelectedText while its selection had moved, so Replace wrote over other text.
    fn unchanged(&self) -> Result<(), SelError> {
        if let Some(current) = self.field.selected_text() {
            if !same_text(&current, &self.original) {
                return Err(SelError::Changed);
            }
        }
        if let (Some(want), Some(now)) = (self.range, self.field.range()) {
            if now != want {
                return Err(SelError::Changed);
            }
        }
        Ok(())
    }
}

impl<F: Field + Send> Target for TargetImpl<F> {
    fn replace(&self, text: &str) -> Result<(), SelError> {
        let _g = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        let f = &self.field;
        let t = self.timing;
        f.front();
        self.unchanged()?;
        if text == self.original {
            return Ok(());
        }
        let mut text = text.to_string();
        // A triple-clicked paragraph ends in its paragraph mark. Word drops a "\n" written through
        // AXSelectedText, which joined the next paragraph onto this one, so the mark is left out of
        // the selection and out of the text.
        if let Some((loc, len)) = self.range {
            if len > 1 && self.original.ends_with('\n') && text.ends_with('\n') && !text.ends_with("\n\n")
                && f.set_range(loc, len - 1) && wait_range(f, (loc, len - 1), t) == Some((loc, len - 1))
            {
                text.pop();
            }
        }
        let before = f.value();
        if f.set_selected_text(&text) && landed(f, before.as_deref(), t.settle, t.step) {
            return Ok(());
        }
        paste_checked(f, &text, before.as_deref(), false, t)
    }

    fn insert(&self, text: &str, after_selection: bool) -> Result<(), SelError> {
        let _g = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        let f = &self.field;
        let t = self.timing;
        f.front();
        let before = f.value();
        let mut collapse = false;
        if after_selection {
            self.unchanged()?;
            let (loc, len) = self.range.ok_or(SelError::Failed)?;
            let end = loc + len;
            let moved = f.set_range(end, 0) && wait_range(f, (end, 0), self.timing) == Some((end, 0));
            if !moved {
                // A paste over the still-selected text would overwrite it. Only a selection known
                // to be unchanged may be collapsed to its end with Right arrow first.
                if f.range() != self.range {
                    return Err(SelError::Failed);
                }
                collapse = true;
            }
        } else if let Some(want) = self.range {
            if let Some(now) = f.range() {
                if now != want {
                    return Err(SelError::Caret);
                }
            }
        }
        if !collapse && f.set_selected_text(text) && landed(f, before.as_deref(), t.settle, t.step) {
            return Ok(());
        }
        // The paste goes wherever the app's selection is now. One that is back on the original
        // text (an app restoring its own selection) is collapsed first, so the paste can't overwrite it.
        if after_selection && !collapse && f.range() == self.range {
            collapse = true;
        }
        paste_checked(f, text, before.as_deref(), collapse, t)
    }

    fn replace_before(&self, units: i64, text: &str) -> Result<(), SelError> {
        self.replace_before_caret(units, text)
    }

    fn secure(&self) -> bool {
        self.field.secure()
    }

    fn undo_write(&self, written: &str, inserted: bool) -> Result<(), SelError> {
        let _g = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        let f = &self.field;
        let (loc, len) = self.range.ok_or(SelError::Failed)?;
        let at = if inserted { loc + len } else { loc };
        let want = (at, written.encode_utf16().count() as i64);
        f.front();
        if !(f.set_range(want.0, want.1) && wait_range(f, want, self.timing) == Some(want)) {
            return Err(SelError::Failed);
        }
        if f.selected_text().is_some_and(|s| !same_text(&s, written)) {
            return Err(SelError::Changed);
        }
        let back = if inserted { "" } else { self.original.as_str() };
        if f.set_selected_text(back) {
            Ok(())
        } else {
            Err(SelError::Failed)
        }
    }
}

impl<F: Field + Send> TargetImpl<F> {
    fn replace_before_caret(&self, units: i64, text: &str) -> Result<(), SelError> {
        let _g = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        let f = &self.field;
        let t = self.timing;
        let (caret, 0) = self.range.ok_or(SelError::Failed)? else { return Err(SelError::Failed) };
        if units <= 0 || units > caret {
            return Err(SelError::Failed);
        }
        f.front();
        if f.range().is_some_and(|now| now != (caret, 0)) {
            return Err(SelError::Caret);
        }
        let want = (caret - units, units);
        if !(f.set_range(want.0, want.1) && wait_range(f, want, t) == Some(want)) {
            return Err(SelError::Failed);
        }
        let before = f.value();
        if f.set_selected_text(text) && landed(f, before.as_deref(), t.settle, t.step) {
            return Ok(());
        }
        // Nothing to paste for a deletion: put the caret back and say it failed.
        if text.is_empty() {
            f.set_range(caret, 0);
            return Err(SelError::Failed);
        }
        paste_checked(f, text, before.as_deref(), false, t)
    }
}

// --- Running osascript ---

/// Run `program` with `input` on stdin; (exit code, stdout, stderr), or None when it cannot start
/// or does not finish within `timeout` (it is then killed).
pub fn run_with_timeout(program: &str, args: &[String], input: &str, timeout: Duration) -> Option<(i32, String, String)> {
    let mut child = Command::new(program)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .ok()?;
    let mut stdin = child.stdin.take()?;
    let mut out = child.stdout.take()?;
    let mut err = child.stderr.take()?;
    let data = input.as_bytes().to_vec();
    // Threads, so a script that fills a pipe cannot deadlock against a full stdin.
    let writer = thread::spawn(move || {
        let _ = stdin.write_all(&data);
    });
    let r_out = thread::spawn(move || {
        let mut b = Vec::new();
        let _ = out.read_to_end(&mut b);
        b
    });
    let r_err = thread::spawn(move || {
        let mut b = Vec::new();
        let _ = err.read_to_end(&mut b);
        b
    });
    let start = Instant::now();
    let code = loop {
        match child.try_wait() {
            Ok(Some(st)) => break st.code().unwrap_or(-1),
            Ok(None) if start.elapsed() < timeout => thread::sleep(Duration::from_millis(10)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    };
    let _ = writer.join();
    let so = r_out.join().unwrap_or_default();
    let se = r_err.join().unwrap_or_default();
    Some((code, String::from_utf8_lossy(&so).into_owned(), String::from_utf8_lossy(&se).into_owned()))
}

fn osascript(script: &str, extra: &[String], input: &str, timeout: Duration) -> Option<(i32, String, String)> {
    let mut args: Vec<String> = vec!["-l".into(), "JavaScript".into(), "-e".into(), script.into()];
    args.extend_from_slice(extra);
    run_with_timeout("/usr/bin/osascript", &args, input, timeout)
}

/// Cmd+C with the clipboard saved and restored. The copied text, or why there is none.
pub fn copy_selection() -> Result<String, SelError> {
    match osascript(COPY_SCRIPT, &[], "", COPY_TIMEOUT) {
        Some((code, out, err)) => parse_copy_output(code, &out, &err),
        None => Err(SelError::Failed),
    }
}

/// Paste `text` into app `pid` through the clipboard, which is restored (see PASTE_SCRIPT).
pub fn paste_into(pid: i32, text: &str, collapse_to_end: bool) -> Result<(), SelError> {
    if pid <= 0 {
        return Err(SelError::Failed);
    }
    let mut extra = vec![pid.to_string()];
    if collapse_to_end {
        extra.push("end".into());
    }
    match osascript(PASTE_SCRIPT, &extra, text, PASTE_TIMEOUT) {
        Some((code, out, err)) => parse_paste_output(code, &out, &err),
        None => Err(SelError::Failed),
    }
}

// Key code 8 is "c"; 1 << 20 is the Command flag; event source state 1 is the HID system state.
// It waits (up to 0.6 s) for the hotkey's own modifiers to be released, so the app sees Cmd+C and
// not Ctrl+Cmd+C, and gives the app up to 0.8 s to copy. Same script as the Python.
const COPY_SCRIPT: &str = r##"
ObjC.import('AppKit');
ObjC.import('CoreGraphics');
function run() {
  if (!$.AXIsProcessTrusted()) return JSON.stringify({ error: 'permission' });
  var pb = $.NSPasteboard.generalPasteboard;
  var saved = [];
  var items = pb.pasteboardItems;
  for (var i = 0; i < items.count; i++) {
    var item = items.objectAtIndex(i);
    var types = item.types;
    var copy = [];
    for (var j = 0; j < types.count; j++) {
      var t = types.objectAtIndex(j);
      var d = item.dataForType(t);
      if (!d.isNil()) copy.push([t, d]);
    }
    saved.push(copy);
  }
  var before = pb.changeCount;
  var MODS = 0x40000 | 0x80000 | 0x100000 | 0x20000;
  for (var w = 0; w < 30 && ($.CGEventSourceFlagsState(1) & MODS); w++) delay(0.02);
  var src = $.CGEventSourceCreate(1);
  var down = $.CGEventCreateKeyboardEvent(src, 8, true);
  var up = $.CGEventCreateKeyboardEvent(src, 8, false);
  $.CGEventSetFlags(down, 0x100000);
  $.CGEventSetFlags(up, 0x100000);
  $.CGEventPost(0, down);
  $.CGEventPost(0, up);
  for (var k = 0; k < 40 && pb.changeCount === before; k++) delay(0.02);
  var copied = pb.changeCount !== before;
  var text = '';
  if (copied) {
    var s = pb.stringForType($.NSPasteboardTypeString);
    text = s.isNil() ? '' : s.js;
    pb.clearContents;
    var objs = $.NSMutableArray.array;
    for (var a = 0; a < saved.length; a++) {
      var restored = $.NSPasteboardItem.alloc.init;
      for (var b = 0; b < saved[a].length; b++) restored.setDataForType(saved[a][b][1], saved[a][b][0]);
      objs.addObject(restored);
    }
    if (saved.length) pb.writeObjects(objs);
  }
  return JSON.stringify({ copied: copied, text: text });
}
"##;

// Key code 9 is "v"; 2 is NSApplicationActivateIgnoringOtherApps. argv: pid, optional "end".
const PASTE_SCRIPT: &str = r##"
ObjC.import('AppKit');
ObjC.import('CoreGraphics');
function run(argv) {
  if (!$.AXIsProcessTrusted()) return JSON.stringify({ error: 'permission' });
  var data = $.NSFileHandle.fileHandleWithStandardInput.readDataToEndOfFile;
  var text = $.NSString.alloc.initWithDataEncoding(data, 4);
  if (text.isNil() || text.length === 0) return JSON.stringify({ error: 'failed' });
  var app = $.NSRunningApplication.runningApplicationWithProcessIdentifier(parseInt(argv[0], 10));
  if (app.isNil()) return JSON.stringify({ error: 'gone' });
  var pb = $.NSPasteboard.generalPasteboard;
  var saved = [];
  var items = pb.pasteboardItems;
  for (var i = 0; i < items.count; i++) {
    var item = items.objectAtIndex(i);
    var types = item.types;
    var copy = [];
    for (var j = 0; j < types.count; j++) {
      var t = types.objectAtIndex(j);
      var d = item.dataForType(t);
      if (!d.isNil()) copy.push([t, d]);
    }
    saved.push(copy);
  }
  function restore() {
    pb.clearContents;
    var objs = $.NSMutableArray.array;
    for (var a = 0; a < saved.length; a++) {
      var restored = $.NSPasteboardItem.alloc.init;
      for (var b = 0; b < saved[a].length; b++) restored.setDataForType(saved[a][b][1], saved[a][b][0]);
      objs.addObject(restored);
    }
    if (saved.length) pb.writeObjects(objs);
  }
  // app.active updates only when a run loop turns, which delay() does not do.
  app.activateWithOptions(2);
  for (var w = 0; w < 50 && !app.active; w++) $.NSRunLoop.currentRunLoop.runUntilDate($.NSDate.dateWithTimeIntervalSinceNow(0.02));
  if (!app.active) return JSON.stringify({ error: 'focus' });
  pb.clearContents;
  pb.setStringForType(text, $.NSPasteboardTypeString);
  var MODS = 0x40000 | 0x80000 | 0x100000 | 0x20000;
  for (var m = 0; m < 30 && ($.CGEventSourceFlagsState(1) & MODS); m++) delay(0.02);
  var src = $.CGEventSourceCreate(1);
  if (argv[1] === 'end') {
    // Right arrow (key code 124) collapses a selection to its end, so the paste lands after it.
    var rd = $.CGEventCreateKeyboardEvent(src, 124, true);
    var ru = $.CGEventCreateKeyboardEvent(src, 124, false);
    $.CGEventPost(0, rd);
    $.CGEventPost(0, ru);
    delay(0.1);
  }
  var down = $.CGEventCreateKeyboardEvent(src, 9, true);
  var up = $.CGEventCreateKeyboardEvent(src, 9, false);
  $.CGEventSetFlags(down, 0x100000);
  $.CGEventSetFlags(up, 0x100000);
  $.CGEventPost(0, down);
  $.CGEventPost(0, up);
  delay(0.5); // the app reads the clipboard on its own run loop; restoring sooner pastes the old one
  restore();
  return JSON.stringify({ ok: true });
}
"##;

// ---------------------------------------------------------------------------------------------
// macOS: FFI and the Platform implementation
// ---------------------------------------------------------------------------------------------

#[cfg(target_os = "macos")]
pub use imp::Mac;

#[cfg(target_os = "macos")]
mod imp {
    use super::super::place::{self, Place};
    use super::super::page as pg;
    use super::super::{page_sel, FrontApp, Input, Link, Observation, PageRead, Platform, Read, PAGE_TEXT_MAX};
    use super::*;
    use std::collections::HashMap;
    use std::collections::HashSet;
    use std::ffi::c_void;
    use std::sync::OnceLock;

    type CFTypeRef = *const c_void;

    const UTF8: u32 = 0x0800_0100; // kCFStringEncodingUTF8
    const AX_VALUE_CGRECT: i32 = 3;
    const AX_VALUE_CFRANGE: i32 = 4;
    const ON_SCREEN_ONLY: u32 = 1;
    const EXCLUDE_DESKTOP: u32 = 16;
    const NUMBER_INT: isize = 9; // kCFNumberIntType
    const PATH_MAX: usize = 4096;

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct CFRange {
        location: isize,
        length: isize,
    }
    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    struct CGRect {
        x: f64,
        y: f64,
        w: f64,
        h: f64,
    }
    #[repr(C)]
    #[derive(Clone, Copy)]
    struct CGPoint {
        x: f64,
        y: f64,
    }

    #[link(name = "CoreFoundation", kind = "framework")]
    extern "C" {
        static kCFBooleanTrue: CFTypeRef;
        fn CFRelease(cf: CFTypeRef);
        fn CFGetTypeID(cf: CFTypeRef) -> usize;
        fn CFStringGetTypeID() -> usize;
        fn CFBooleanGetTypeID() -> usize;
        fn CFBooleanGetValue(b: CFTypeRef) -> u8;
        fn CFStringCreateWithBytes(alloc: CFTypeRef, bytes: *const u8, len: isize, enc: u32, external: u8) -> CFTypeRef;
        fn CFStringGetLength(s: CFTypeRef) -> isize;
        fn CFStringGetMaximumSizeForEncoding(len: isize, enc: u32) -> isize;
        fn CFStringGetCString(s: CFTypeRef, buf: *mut u8, size: isize, enc: u32) -> u8;
        fn CFArrayGetCount(a: CFTypeRef) -> isize;
        fn CFArrayGetValueAtIndex(a: CFTypeRef, i: isize) -> CFTypeRef;
        fn CFDictionaryGetValue(d: CFTypeRef, key: CFTypeRef) -> CFTypeRef;
        fn CFNumberGetValue(n: CFTypeRef, ty: isize, out: *mut c_void) -> u8;
        fn CFRetain(cf: CFTypeRef) -> CFTypeRef;
        fn CFURLGetString(url: CFTypeRef) -> CFTypeRef;
        fn CFArrayCreate(alloc: CFTypeRef, values: *const CFTypeRef, n: isize, callbacks: *const c_void) -> CFTypeRef;
        static kCFTypeArrayCallBacks: u8;
        fn CFURLGetTypeID() -> usize;
        fn CFURLCopyAbsoluteURL(url: CFTypeRef) -> CFTypeRef;
        fn CFAttributedStringGetTypeID() -> usize;
        fn CFAttributedStringGetLength(s: CFTypeRef) -> isize;
        fn CFAttributedStringGetString(s: CFTypeRef) -> CFTypeRef;
        fn CFAttributedStringGetAttributes(s: CFTypeRef, loc: isize, effective: *mut CFRange) -> CFTypeRef;
        fn CFStringCreateWithSubstring(alloc: CFTypeRef, s: CFTypeRef, range: CFRange) -> CFTypeRef;
        fn CFNumberCreate(alloc: CFTypeRef, ty: isize, value: *const c_void) -> CFTypeRef;
        fn CFDictionaryCreate(alloc: CFTypeRef, keys: *const CFTypeRef, values: *const CFTypeRef, n: isize, kcb: *const c_void, vcb: *const c_void) -> CFTypeRef;
        static kCFTypeDictionaryKeyCallBacks: u8;
        static kCFTypeDictionaryValueCallBacks: u8;
        static kCFBooleanFalse: CFTypeRef;
    }

    #[link(name = "ApplicationServices", kind = "framework")]
    extern "C" {
        fn AXIsProcessTrusted() -> u8;
        fn AXUIElementCreateSystemWide() -> CFTypeRef;
        fn AXUIElementCreateApplication(pid: i32) -> CFTypeRef;
        fn AXUIElementCopyAttributeValue(el: CFTypeRef, attr: CFTypeRef, out: *mut CFTypeRef) -> i32;
        fn AXUIElementCopyParameterizedAttributeValue(el: CFTypeRef, attr: CFTypeRef, param: CFTypeRef, out: *mut CFTypeRef) -> i32;
        fn AXUIElementSetAttributeValue(el: CFTypeRef, attr: CFTypeRef, value: CFTypeRef) -> i32;
        fn AXUIElementIsAttributeSettable(el: CFTypeRef, attr: CFTypeRef, out: *mut u8) -> i32;
        fn AXUIElementSetMessagingTimeout(el: CFTypeRef, secs: f32) -> i32;
        fn AXUIElementGetPid(el: CFTypeRef, pid: *mut i32) -> i32;
        fn AXUIElementCopyElementAtPosition(app: CFTypeRef, x: f32, y: f32, out: *mut CFTypeRef) -> i32;
        fn AXUIElementGetTypeID() -> usize;
        fn AXTextMarkerRangeCopyStartMarker(range: CFTypeRef) -> CFTypeRef;
        fn AXTextMarkerRangeCopyEndMarker(range: CFTypeRef) -> CFTypeRef;
        fn AXValueCreate(ty: i32, value: *const c_void) -> CFTypeRef;
        fn AXValueGetValue(v: CFTypeRef, ty: i32, out: *mut c_void) -> u8;
        fn AXValueGetType(v: CFTypeRef) -> i32;
        fn CGWindowListCopyWindowInfo(option: u32, relative_to: u32) -> CFTypeRef;
        fn CGEventCreate(source: CFTypeRef) -> CFTypeRef;
        fn CGEventGetLocation(e: CFTypeRef) -> CGPoint;
        fn CGEventSourceButtonState(state: i32, button: u32) -> u8;
        fn CGEventSourceKeyState(state: i32, key: u16) -> u8;
        fn CGEventSourceSecondsSinceLastEventType(state: i32, event_type: u32) -> f64;
    }

    extern "C" {
        // libproc, part of libSystem: no link attribute needed.
        fn proc_pidpath(pid: i32, buf: *mut u8, size: u32) -> i32;
    }

    /// An owned CoreFoundation reference (+1), released on drop.
    struct Cf(CFTypeRef);
    // SAFETY: CF objects are reference counted atomically and AX elements may be used from any
    // thread (the Python backend called them from server threads). Cf owns its one reference.
    unsafe impl Send for Cf {}
    impl Cf {
        fn new(p: CFTypeRef) -> Option<Cf> {
            if p.is_null() { None } else { Some(Cf(p)) }
        }
    }
    impl Drop for Cf {
        fn drop(&mut self) {
            // SAFETY: self.0 is non-null and owned (+1) by this wrapper.
            unsafe { CFRelease(self.0) }
        }
    }

    fn cfstr(s: &str) -> Option<Cf> {
        // SAFETY: the pointer/length pair is a live &str; CF copies the bytes.
        Cf::new(unsafe { CFStringCreateWithBytes(std::ptr::null(), s.as_ptr(), s.len() as isize, UTF8, 0) })
    }

    fn from_cfstring(r: &Cf) -> Option<String> {
        // SAFETY: r is a live CF object; the type is checked before it is used as a string, and
        // the buffer is sized by CF's own upper bound plus the NUL.
        unsafe {
            if CFGetTypeID(r.0) != CFStringGetTypeID() {
                return None;
            }
            let size = CFStringGetMaximumSizeForEncoding(CFStringGetLength(r.0), UTF8) + 1;
            let mut buf = vec![0u8; size.max(1) as usize];
            if CFStringGetCString(r.0, buf.as_mut_ptr(), size, UTF8) == 0 {
                return None;
            }
            let end = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
            Some(String::from_utf8_lossy(&buf[..end]).into_owned())
        }
    }

    fn copy_attr(el: CFTypeRef, name: &str) -> Option<Cf> {
        let attr = cfstr(name)?;
        let mut out: CFTypeRef = std::ptr::null();
        // SAFETY: el and attr are live; out is a valid out-pointer. On success the value is +1.
        let err = unsafe { AXUIElementCopyAttributeValue(el, attr.0, &mut out) };
        if err == 0 { Cf::new(out) } else { None }
    }

    fn string_attr(el: CFTypeRef, name: &str) -> Option<String> {
        from_cfstring(&copy_attr(el, name)?)
    }

    fn bool_attr(el: CFTypeRef, name: &str) -> Option<bool> {
        let v = copy_attr(el, name)?;
        // SAFETY: v is live; the type id is checked before reading it as a CFBoolean.
        unsafe { if CFGetTypeID(v.0) == CFBooleanGetTypeID() { Some(CFBooleanGetValue(v.0) != 0) } else { None } }
    }

    fn settable(el: CFTypeRef, name: &str) -> bool {
        let Some(attr) = cfstr(name) else { return false };
        let mut out = 0u8;
        // SAFETY: el and attr are live; out is a valid out-pointer.
        unsafe { AXUIElementIsAttributeSettable(el, attr.0, &mut out) == 0 && out != 0 }
    }

    fn range_attr(el: CFTypeRef) -> Option<(i64, i64)> {
        let v = copy_attr(el, "AXSelectedTextRange")?;
        let mut r = CFRange { location: 0, length: 0 };
        // SAFETY: v is live; the AXValue type is checked, and r matches the CFRange layout.
        unsafe {
            if AXValueGetType(v.0) != AX_VALUE_CFRANGE || AXValueGetValue(v.0, AX_VALUE_CFRANGE, &mut r as *mut _ as *mut c_void) == 0 {
                return None;
            }
        }
        Some((r.location as i64, r.length as i64))
    }

    fn set_range(el: CFTypeRef, location: i64, length: i64) -> bool {
        let r = CFRange { location: location as isize, length: length as isize };
        // SAFETY: r is a live CFRange of the layout AXValueCreate expects for this type.
        let Some(value) = Cf::new(unsafe { AXValueCreate(AX_VALUE_CFRANGE, &r as *const _ as *const c_void) }) else { return false };
        let Some(attr) = cfstr("AXSelectedTextRange") else { return false };
        // SAFETY: all three references are live.
        unsafe { AXUIElementSetAttributeValue(el, attr.0, value.0) == 0 }
    }

    fn set_selected_text(el: CFTypeRef, text: &str) -> bool {
        let (Some(attr), Some(value)) = (cfstr("AXSelectedText"), cfstr(text)) else { return false };
        // SAFETY: all three references are live.
        unsafe { AXUIElementSetAttributeValue(el, attr.0, value.0) == 0 }
    }

    fn bounds_once(el: CFTypeRef, location: i64, length: i64) -> Option<Bounds> {
        let r = CFRange { location: location as isize, length: length as isize };
        // SAFETY: r is a live CFRange of the expected layout.
        let param = Cf::new(unsafe { AXValueCreate(AX_VALUE_CFRANGE, &r as *const _ as *const c_void) })?;
        let attr = cfstr("AXBoundsForRange")?;
        let mut out: CFTypeRef = std::ptr::null();
        // SAFETY: all references are live; out is a valid out-pointer (+1 on success).
        let err = unsafe { AXUIElementCopyParameterizedAttributeValue(el, attr.0, param.0, &mut out) };
        let out = if err == 0 { Cf::new(out)? } else { return None };
        let mut rect = CGRect::default();
        // SAFETY: out is live; the AXValue type is checked, and CGRect matches the CGRect layout.
        unsafe {
            if AXValueGetType(out.0) != AX_VALUE_CGRECT || AXValueGetValue(out.0, AX_VALUE_CGRECT, &mut rect as *mut _ as *mut c_void) == 0 {
                return None;
            }
        }
        // Some apps answer a zero rectangle at the screen origin for a range they can't place.
        if rect.x == 0.0 && rect.y == 0.0 {
            return None;
        }
        rect_to_bounds(rect.x, rect.y, rect.w, rect.h)
    }

    /// The focused element, asked of the system-wide element first and then of the app itself
    /// (the system-wide one answers kAXErrorCannotComplete to some backends).
    fn focused(pid: i32) -> Option<Cf> {
        // SAFETY: plain constructor calls; results are wrapped at once.
        if let Some(system) = Cf::new(unsafe { AXUIElementCreateSystemWide() }) {
            // SAFETY: system is live.
            unsafe { AXUIElementSetMessagingTimeout(system.0, AX_TIMEOUT_S) };
            if let Some(found) = copy_attr(system.0, "AXFocusedUIElement") {
                return Some(found);
            }
        }
        if pid <= 0 {
            return None;
        }
        // SAFETY: as above.
        let app = Cf::new(unsafe { AXUIElementCreateApplication(pid) })?;
        // SAFETY: app is live.
        unsafe { AXUIElementSetMessagingTimeout(app.0, AX_TIMEOUT_S) };
        copy_attr(app.0, "AXFocusedUIElement")
    }

    fn param_attr(el: CFTypeRef, name: &str, param: CFTypeRef) -> Option<Cf> {
        let attr = cfstr(name)?;
        let mut out: CFTypeRef = std::ptr::null();
        // SAFETY: all references are live; out is a valid out-pointer (+1 on success).
        let err = unsafe { AXUIElementCopyParameterizedAttributeValue(el, attr.0, param, &mut out) };
        if err == 0 { Cf::new(out) } else { None }
    }

    fn rect_of(v: &Cf) -> Option<CGRect> {
        let mut r = CGRect::default();
        // SAFETY: v is live; the AXValue type is checked, and CGRect matches the CGRect layout.
        unsafe {
            if AXValueGetType(v.0) != AX_VALUE_CGRECT || AXValueGetValue(v.0, AX_VALUE_CGRECT, &mut r as *mut _ as *mut c_void) == 0 {
                return None;
            }
        }
        Some(r)
    }

    fn marker_bounds(el: CFTypeRef, range: CFTypeRef) -> Option<Bounds> {
        param_attr(el, "AXBoundsForTextMarkerRange", range)
            .and_then(|b| rect_of(&b))
            .filter(|r| r.w > 0.0)
            .and_then(|r| rect_to_bounds(r.x, r.y, r.w, r.h))
    }

    /// The box of the one character between two adjacent markers.
    fn marker_char_box(el: CFTypeRef, a: &Cf, b: &Cf) -> Option<Bounds> {
        let pair = [a.0, b.0];
        // SAFETY: both markers are live; CF's own array callbacks retain them for the array's life.
        let arr = Cf::new(unsafe { CFArrayCreate(std::ptr::null(), pair.as_ptr(), 2, &kCFTypeArrayCallBacks as *const u8 as *const c_void) })?;
        let range = param_attr(el, "AXTextMarkerRangeForUnorderedTextMarkers", arr.0)?;
        // Chrome answers one character's box with the whole web area.
        marker_bounds(el, range.0).filter(|b| b.h <= MAX_LINE_BOX)
    }

    /// The first and last characters' boxes of a marker range, as `anchor` takes them for a range.
    fn marker_ends(el: CFTypeRef, marker: &Cf, text: &str) -> (Option<Bounds>, Option<Bounds>) {
        let start = param_attr(el, "AXStartTextMarkerForTextMarkerRange", marker.0)
            .and_then(|s| param_attr(el, "AXNextTextMarkerForTextMarker", s.0).and_then(|n| marker_char_box(el, &s, &n)));
        let end = param_attr(el, "AXEndTextMarkerForTextMarkerRange", marker.0).and_then(|mut e| {
            let mut prev = param_attr(el, "AXPreviousTextMarkerForTextMarker", e.0)?;
            for _ in 1..marker_back_steps(text) {
                let p = param_attr(el, "AXPreviousTextMarkerForTextMarker", prev.0)?;
                e = std::mem::replace(&mut prev, p);
            }
            marker_char_box(el, &prev, &e)
        });
        (start, end)
    }

    /// (text, anchor) of selected page text that a web view keeps behind text markers: Safari
    /// answers AXSelectedText with nothing for it.
    fn marker_text(el: CFTypeRef) -> Option<String> {
        let marker = copy_attr(el, "AXSelectedTextMarkerRange")?;
        Some(normalize(&from_cfstring(&param_attr(el, "AXStringForTextMarkerRange", marker.0)?)?))
    }

    fn marker_selection(el: CFTypeRef) -> Option<(String, Option<Anchor>)> {
        let marker = copy_attr(el, "AXSelectedTextMarkerRange")?;
        let text = normalize(&from_cfstring(&param_attr(el, "AXStringForTextMarkerRange", marker.0)?)?);
        if text.trim().chars().count() < 2 {
            return Some((text, None));
        }
        let union = marker_bounds(el, marker.0);
        let (start, end) = if union.is_some() { marker_ends(el, &marker, &text) } else { (None, None) };
        Some((text, marker_anchor(start, end, union)))
    }

    /// The anchor from the first and last characters' boxes. A trailing newline's box sits at the
    /// start of the next line, so the character before it counts as the last.
    fn anchor(el: CFTypeRef, range: (i64, i64), text: &str) -> Option<Anchor> {
        let (loc, len) = range;
        if len <= 0 {
            let before = if loc > 0 { bounds_once(el, loc - 1, 1) } else { None };
            return anchor_from(None, None, caret_box(bounds_once(el, loc, 0), before));
        }
        let last = loc + len - 1 - if len > 1 && text.ends_with('\n') { 1 } else { 0 };
        let (start, end) = (bounds_once(el, loc, 1), bounds_once(el, last, 1));
        let union = if start.is_some() && end.is_some() { None } else { bounds_once(el, loc, len) };
        anchor_from(start, end, union)
    }

    /// Chrome page text has a range but no per-character boxes, and its box around the whole
    /// selection is taller than a line for a paragraph; its text-marker box is then the anchor.
    fn range_anchor(el: CFTypeRef, range: (i64, i64), text: &str) -> Option<Anchor> {
        anchor(el, range, text).or_else(|| if range.1 > 0 { marker_selection(el).and_then(|(_, a)| a) } else { None })
    }

    /// The range set back after a failed snap waits for the app the same way.
    fn wait_range_el(el: CFTypeRef, want: (i64, i64)) -> Option<(i64, i64)> {
        let t = Timing::default();
        let deadline = Instant::now() + t.settle;
        loop {
            let now = range_attr(el);
            if now == Some(want) || Instant::now() >= deadline {
                return now;
            }
            thread::sleep(t.step);
        }
    }

    /// Widen the app's own selection to whole words (see snap_to_words); None leaves it as it is.
    /// The field's selection itself moves, so what the card shows, sends and replaces is what the
    /// user now sees selected.
    fn snap(el: CFTypeRef, range: (i64, i64), selected: &str) -> Option<((i64, i64), String)> {
        let value = string_attr(el, "AXValue");
        if !value_matches(value.as_deref(), range, selected) {
            return None;
        }
        let want = snap_to_words(&same_length(value.as_deref()?), range.0, range.1);
        if want == range || !set_range(el, want.0, want.1) {
            return None;
        }
        if wait_range_el(el, want) != Some(want) {
            set_range(el, range.0, range.1);
            return None;
        }
        let text = normalize(&string_attr(el, "AXSelectedText").unwrap_or_default());
        if text.trim().is_empty() { None } else { Some((want, text)) }
    }

    /// More links than this in one selection stay plain text: each costs an AX call.
    const MAX_AX_LINKS: usize = 50;
    /// Links a search may look at before the selection's end: Chrome can start it at the page top.
    const MAX_AX_SEARCH: usize = 150;

    /// The absolute string of a CFURL.
    fn url_string(url: CFTypeRef) -> Option<String> {
        // SAFETY: url is a live CFURL; the absolute copy is +1, and its string is borrowed, then retained for the wrapper.
        unsafe {
            let abs = Cf::new(CFURLCopyAbsoluteURL(url))?;
            let s = CFURLGetString(abs.0);
            if s.is_null() {
                return None;
            }
            Cf::new(CFRetain(s)).and_then(|c| from_cfstring(&c))
        }
    }

    /// An AXLink attribute's URL: WebKit and Chrome give the link's element (its AXURL), text views a URL or a string.
    fn link_url(v: CFTypeRef) -> Option<String> {
        // SAFETY: v is live while the attributed string holding it is; each type is checked before use.
        unsafe {
            let t = CFGetTypeID(v);
            if t == CFURLGetTypeID() {
                url_string(v)
            } else if t == CFStringGetTypeID() {
                Cf::new(CFRetain(v)).and_then(|c| from_cfstring(&c))
            } else if t == AXUIElementGetTypeID() {
                AXUIElementSetMessagingTimeout(v, AX_TIMEOUT_S);
                let u = copy_attr(v, "AXURL")?;
                if CFGetTypeID(u.0) == CFURLGetTypeID() { url_string(u.0) } else { from_cfstring(&u) }
            } else {
                None
            }
        }
    }

    /// The AXLink runs of an attributed string, in order; runs of one link next to each other join.
    fn links_of(a: &Cf) -> Vec<Link> {
        let Some(key) = cfstr("AXLink") else { return vec![] };
        let mut out: Vec<Link> = vec![];
        // SAFETY: a is live and checked to be an attributed string; its string and attribute
        // dictionaries are borrowed while it lives; the substring is +1 and wrapped.
        unsafe {
            if CFGetTypeID(a.0) != CFAttributedStringGetTypeID() {
                return out;
            }
            let n = CFAttributedStringGetLength(a.0);
            let s = CFAttributedStringGetString(a.0);
            let (mut loc, mut joined_to) = (0isize, -1isize);
            for _ in 0..4000 {
                if loc >= n || s.is_null() || out.len() >= MAX_AX_LINKS {
                    break;
                }
                let mut eff = CFRange { location: 0, length: 0 };
                let attrs = CFAttributedStringGetAttributes(a.0, loc, &mut eff);
                if eff.length <= 0 {
                    break;
                }
                let v = if attrs.is_null() { std::ptr::null() } else { CFDictionaryGetValue(attrs, key.0) };
                if !v.is_null() {
                    let text = Cf::new(CFStringCreateWithSubstring(std::ptr::null(), s, eff)).and_then(|c| from_cfstring(&c)).unwrap_or_default();
                    if let Some(url) = link_url(v) {
                        match out.last_mut() {
                            Some(last) if joined_to == eff.location && last.url == url => last.text.push_str(&text),
                            _ => out.push(Link { text, url }),
                        }
                        joined_to = eff.location + eff.length;
                    }
                }
                loc = eff.location + eff.length;
            }
        }
        out
    }

    /// Hyperlinks in the selection, from its attributed string: the text-marker range of a web
    /// view first, else the field's selected range. Never the clipboard.
    fn selection_links(el: CFTypeRef, range: Option<(i64, i64)>) -> Vec<Link> {
        let attributed = copy_attr(el, "AXSelectedTextMarkerRange")
            .and_then(|m| param_attr(el, "AXAttributedStringForTextMarkerRange", m.0))
            .or_else(|| {
                let (loc, len) = range.filter(|r| r.1 > 0)?;
                let r = CFRange { location: loc as isize, length: len as isize };
                // SAFETY: r is a live CFRange of the layout AXValueCreate expects for this type.
                let v = Cf::new(unsafe { AXValueCreate(AX_VALUE_CFRANGE, &r as *const _ as *const c_void) })?;
                param_attr(el, "AXAttributedStringForRange", v.0)
            });
        let found = attributed.map(|a| links_of(&a)).unwrap_or_default();
        if found.is_empty() { search_links(el) } else { found }
    }

    fn cfnum(n: i64) -> Option<Cf> {
        // SAFETY: n is a live i64 of the type kCFNumberSInt64Type (4) names; CF copies it.
        Cf::new(unsafe { CFNumberCreate(std::ptr::null(), 4, &n as *const i64 as *const c_void) })
    }

    /// A text marker's index in the web area's text.
    fn marker_index(el: CFTypeRef, marker: CFTypeRef) -> Option<i64> {
        let n = param_attr(el, "AXIndexForTextMarker", marker)?;
        let mut v: i64 = 0;
        // SAFETY: n is live; kCFNumberSInt64Type (4) matches v.
        (unsafe { CFNumberGetValue(n.0, 4, &mut v as *mut i64 as *mut c_void) } != 0).then_some(v)
    }

    /// (start, end) indexes of a text-marker range.
    fn marker_span(el: CFTypeRef, range: CFTypeRef) -> Option<(i64, i64)> {
        // SAFETY: range is a live AXTextMarkerRange; both copies are +1 and wrapped.
        let (a, b) = unsafe { (Cf::new(AXTextMarkerRangeCopyStartMarker(range))?, Cf::new(AXTextMarkerRangeCopyEndMarker(range))?) };
        Some((marker_index(el, a.0)?, marker_index(el, b.0)?))
    }

    /// Chrome's attributed string has no AXLink runs, so its links come from a link search that
    /// starts at the element under the selection's first character; only links that start inside
    /// the selection's span count.
    /// shortcut: a link the selection starts inside is skipped; take it when a user needs it.
    fn search_links(el: CFTypeRef) -> Vec<Link> {
        let found = (|| {
            let sel = copy_attr(el, "AXSelectedTextMarkerRange")?;
            let span = marker_span(el, sel.0).filter(|(a, b)| b > a)?;
            // SAFETY: sel is a live AXTextMarkerRange; the copy is +1 and wrapped.
            let first = Cf::new(unsafe { AXTextMarkerRangeCopyStartMarker(sel.0) })?;
            let start = param_attr(el, "AXUIElementForTextMarker", first.0)?;
            let (k1, k2, k3, k4, k5) = (cfstr("AXSearchKey")?, cfstr("AXResultsLimit")?, cfstr("AXDirection")?, cfstr("AXStartElement")?, cfstr("AXVisibleOnly")?);
            let (v1, v2, v3) = (cfstr("AXLinkSearchKey")?, cfnum(MAX_AX_SEARCH as i64)?, cfstr("AXDirectionNext")?);
            let keys = [k1.0, k2.0, k3.0, k4.0, k5.0];
            // SAFETY: kCFBooleanFalse is a process-lifetime constant.
            let values = [v1.0, v2.0, v3.0, start.0, unsafe { kCFBooleanFalse }];
            // SAFETY: both arrays hold 5 live CF objects; CF's own callbacks retain them for the dictionary's life.
            let pred = Cf::new(unsafe {
                CFDictionaryCreate(std::ptr::null(), keys.as_ptr(), values.as_ptr(), 5, &kCFTypeDictionaryKeyCallBacks as *const u8 as *const c_void, &kCFTypeDictionaryValueCallBacks as *const u8 as *const c_void)
            })?;
            Some((span, param_attr(el, "AXUIElementsForSearchPredicate", pred.0)?))
        })();
        let Some(((from, to), list)) = found else { return vec![] };
        let mut out = vec![];
        // SAFETY: list is a live CFArray of AX elements, borrowed while it lives.
        unsafe {
            for i in 0..CFArrayGetCount(list.0).min(MAX_AX_SEARCH as isize) {
                let l = CFArrayGetValueAtIndex(list.0, i);
                if CFGetTypeID(l) != AXUIElementGetTypeID() || out.len() >= MAX_AX_LINKS {
                    break;
                }
                AXUIElementSetMessagingTimeout(l, AX_TIMEOUT_S);
                let Some(r) = param_attr(l, "AXTextMarkerRangeForUIElement", l) else { continue };
                let Some((a, _)) = marker_span(el, r.0) else { continue };
                if a >= to {
                    break;
                }
                if a < from {
                    continue;
                }
                let text = param_attr(el, "AXStringForTextMarkerRange", r.0).and_then(|s| from_cfstring(&s)).unwrap_or_default();
                if let (false, Some(url)) = (text.trim().is_empty(), link_url(l)) {
                    out.push(Link { text: text.trim().to_string(), url });
                }
            }
        }
        out
    }

    /// AXURL of the nearest AXWebArea at or above `el` (the page, not a link in it).
    fn web_area_url(el: CFTypeRef) -> Option<String> {
        // SAFETY: el is live; the retain is balanced by the Cf wrapper.
        let mut cur = Cf::new(unsafe { CFRetain(el) })?;
        for _ in 0..40 {
            if string_attr(cur.0, "AXRole").as_deref() == Some("AXWebArea") {
                let url = copy_attr(cur.0, "AXURL")?;
                // SAFETY: url is a live CFURL; CFURLGetString returns a borrowed string, retained for the wrapper.
                let s = unsafe { CFURLGetString(url.0) };
                if s.is_null() {
                    return None;
                }
                return Cf::new(unsafe { CFRetain(s) }).and_then(|c| from_cfstring(&c));
            }
            cur = copy_attr(cur.0, "AXParent")?;
        }
        None
    }

    /// Title, URL and document of the focused window, through Accessibility only.
    fn read_place(el: Option<CFTypeRef>, pid: i32, app: &str, bundle: &str) -> Place {
        let (mut title, mut url, mut document) = (String::new(), String::new(), String::new());
        // SAFETY: plain constructor; wrapped at once.
        if let Some(application) = (pid > 0).then(|| Cf::new(unsafe { AXUIElementCreateApplication(pid) })).flatten() {
            // SAFETY: application is live.
            unsafe { AXUIElementSetMessagingTimeout(application.0, AX_TIMEOUT_S) };
            if let Some(window) = copy_attr(application.0, "AXFocusedWindow") {
                title = string_attr(window.0, "AXTitle").unwrap_or_default();
                document = string_attr(window.0, "AXDocument").unwrap_or_default();
            }
        }
        if let (true, Some(el)) = (place::BROWSERS.contains(&bundle), el) {
            url = web_area_url(el).unwrap_or_default();
        }
        place::context_from(app, bundle, &title, &url, &document)
    }

    // ---- Page reads with nothing selected (spec 7.4, 7.5; selection/page.rs) ----

    const AX_VALUE_CGPOINT: i32 = 1;
    const AX_VALUE_CGSIZE: i32 = 2;
    /// Per-element timeout for page walks: one slow element must not eat the whole budget.
    const PAGE_AX_TIMEOUT_S: f32 = 0.25;
    const TEXT_WALK_TIME: Duration = Duration::from_millis(1500);
    const TEXT_WALK_NODES: usize = 6000;

    fn retain(c: &Cf) -> Option<Cf> {
        // SAFETY: c is live; the new reference is owned by the returned wrapper.
        Cf::new(unsafe { CFRetain(c.0) })
    }

    fn app_element(pid: i32, timeout: f32) -> Option<Cf> {
        // SAFETY: plain constructor; wrapped at once, then the timeout is set on the live element.
        let app = Cf::new(unsafe { AXUIElementCreateApplication(pid) })?;
        // SAFETY: app is live.
        unsafe { AXUIElementSetMessagingTimeout(app.0, timeout) };
        Some(app)
    }

    /// An element's frame in global points, from AXPosition and AXSize.
    fn frame_of(el: CFTypeRef) -> Option<Bounds> {
        let (p, s) = (copy_attr(el, "AXPosition")?, copy_attr(el, "AXSize")?);
        // CGSize has CGPoint's layout: two f64.
        let (mut pt, mut sz) = (CGPoint { x: 0.0, y: 0.0 }, CGPoint { x: 0.0, y: 0.0 });
        // SAFETY: p and s are live; each AXValue type is checked before it is read into a matching layout.
        unsafe {
            if AXValueGetType(p.0) != AX_VALUE_CGPOINT || AXValueGetValue(p.0, AX_VALUE_CGPOINT, &mut pt as *mut _ as *mut c_void) == 0 {
                return None;
            }
            if AXValueGetType(s.0) != AX_VALUE_CGSIZE || AXValueGetValue(s.0, AX_VALUE_CGSIZE, &mut sz as *mut _ as *mut c_void) == 0 {
                return None;
            }
        }
        rect_to_bounds(pt.x, pt.y, sz.x, sz.y).filter(|b| b.w > 0.0 && b.h > 0.0)
    }

    /// An AX element as page.rs walks it.
    struct Ax(Cf);

    impl pg::Node for Ax {
        fn role(&self) -> Option<String> {
            string_attr(self.0 .0, "AXRole")
        }
        fn children(&self) -> Vec<Ax> {
            let Some(kids) = copy_attr(self.0 .0, "AXChildren") else { return vec![] };
            let mut out = vec![];
            // SAFETY: kids is a live CFArray; each element is retained into its own wrapper.
            unsafe {
                for i in 0..CFArrayGetCount(kids.0) {
                    if let Some(c) = Cf::new(CFRetain(CFArrayGetValueAtIndex(kids.0, i))) {
                        AXUIElementSetMessagingTimeout(c.0, PAGE_AX_TIMEOUT_S);
                        out.push(Ax(c));
                    }
                }
            }
            out
        }
        fn frame(&self) -> Option<Bounds> {
            frame_of(self.0 .0)
        }
        fn value(&self) -> Option<String> {
            string_attr(self.0 .0, "AXValue")
        }
    }

    /// The outermost AXWebArea at or above `el`: the top page, not a frame inside it.
    fn outer_web_area(el: CFTypeRef) -> Option<Cf> {
        // SAFETY: el is live; the retain is balanced by the Cf wrapper.
        let mut cur = Cf::new(unsafe { CFRetain(el) })?;
        let mut found = None;
        for _ in 0..40 {
            let role = string_attr(cur.0, "AXRole");
            if role.as_deref() == Some("AXWindow") {
                break;
            }
            let parent = copy_attr(cur.0, "AXParent");
            if role.as_deref() == Some("AXWebArea") {
                found = Some(cur);
            }
            match parent {
                Some(p) => cur = p,
                None => break,
            }
        }
        found
    }

    /// The page's web area: above the focused element, else the focused window's first web area,
    /// breadth-first (review F7: with nothing selected the focus is often the address bar).
    fn page_web_area(focus: Option<&Cf>, window: Option<&Cf>, search_window: bool) -> Option<Cf> {
        if let Some(w) = focus.and_then(|f| outer_web_area(f.0)) {
            return Some(w);
        }
        let win = window.filter(|_| search_window).and_then(retain)?;
        match pg::find_web_area(Ax(win), &pg::web_area_caps()) {
            pg::Search::Found(Ax(w)) => Some(w),
            _ => None,
        }
    }

    /// The part of the web area on screen: inside the window and inside an enclosing scroll area
    /// (Safari's web area is the whole document).
    fn visible_frame(web: CFTypeRef, window: Option<Bounds>) -> Option<Bounds> {
        let mut view = frame_of(web)?;
        if let Some(p) = copy_attr(web, "AXParent").filter(|p| string_attr(p.0, "AXRole").as_deref() == Some("AXScrollArea")) {
            view = frame_of(p.0).and_then(|f| pg::intersect(view, f)).unwrap_or(view);
        }
        match window {
            Some(w) => pg::intersect(view, w),
            None => Some(view),
        }
    }

    fn marker_at(web: CFTypeRef, x: f64, y: f64) -> Option<Cf> {
        let p = CGPoint { x, y };
        // SAFETY: p is a live CGPoint of the layout this AXValue type expects.
        let v = Cf::new(unsafe { AXValueCreate(AX_VALUE_CGPOINT, &p as *const _ as *const c_void) })?;
        param_attr(web, "AXTextMarkerForPosition", v.0)
    }

    /// The text between the markers at the view's top-left and bottom-right corners: four AX calls
    /// for the whole visible page, where the web view supports position markers.
    fn visible_marker_text(web: CFTypeRef, view: Bounds) -> Option<String> {
        let a = marker_at(web, view.x + 4.0, view.y + 4.0)?;
        let b = marker_at(web, view.x + view.w - 4.0, view.y + view.h - 4.0)?;
        let pair = [a.0, b.0];
        // SAFETY: both markers are live; CF's own array callbacks retain them for the array's life.
        let arr = Cf::new(unsafe { CFArrayCreate(std::ptr::null(), pair.as_ptr(), 2, &kCFTypeArrayCallBacks as *const u8 as *const c_void) })?;
        let range = param_attr(web, "AXTextMarkerRangeForUnorderedTextMarkers", arr.0)?;
        from_cfstring(&param_attr(web, "AXStringForTextMarkerRange", range.0)?).filter(|s| !s.trim().is_empty())
    }

    /// (visible page text, cut or capped, how it was read).
    fn web_text(web: &Cf, window: Option<Bounds>) -> (String, bool, &'static str) {
        let Some(view) = visible_frame(web.0, window) else { return (String::new(), false, "none") };
        if let Some(t) = visible_marker_text(web.0, view) {
            return (t, false, "markers");
        }
        let Some(root) = retain(web) else { return (String::new(), false, "none") };
        let caps = pg::Caps::new(60, TEXT_WALK_NODES, TEXT_WALK_TIME);
        let (t, cut, capped) = pg::visible_text(Ax(root), view, &caps, PAGE_TEXT_MAX);
        (t, cut || capped, "walk")
    }

    /// A text view's visible text: AXVisibleCharacterRange through AXStringForRange, else its value.
    fn text_view_text(el: CFTypeRef) -> Option<String> {
        let visible = copy_attr(el, "AXVisibleCharacterRange").and_then(|v| param_attr(el, "AXStringForRange", v.0)).and_then(|s| from_cfstring(&s));
        visible.filter(|s| !s.trim().is_empty()).or_else(|| string_attr(el, "AXValue"))
    }

    const TEXT_VIEWS: &[&str] = &["AXTextArea", "AXTextField"];

    fn is_secure(el: CFTypeRef) -> bool {
        string_attr(el, "AXRole").unwrap_or_default().contains("Secure") || string_attr(el, "AXSubrole").unwrap_or_default().contains("Secure")
    }

    /// A Mac app's visible text (spec 7.5): the focused text view, else the page it sits in, else
    /// the window's first text area.
    fn app_text(focus: Option<&Cf>, web: Option<&Cf>, window: Option<&Cf>, frame: Option<Bounds>) -> (String, bool, &'static str) {
        if let Some(f) = focus.filter(|f| !is_secure(f.0)) {
            if string_attr(f.0, "AXRole").is_some_and(|r| TEXT_VIEWS.contains(&r.as_str())) {
                if let Some(t) = text_view_text(f.0).filter(|t| !t.trim().is_empty()) {
                    return (t, false, "text view");
                }
            }
        }
        if let Some(w) = web {
            let got = web_text(w, frame);
            if !got.0.trim().is_empty() {
                return got;
            }
        }
        let mut areas = vec![];
        if let Some(win) = window {
            text_areas(win.0, 0, &mut areas);
        }
        match areas.iter().find_map(|a| text_view_text(a.0).filter(|t| !t.trim().is_empty())) {
            Some(t) => (t, false, "text area"),
            None => (String::new(), false, "none"),
        }
    }

    /// The front app's place with nothing selected (Platform::page). `how` says which route read the text.
    fn page_now(want_text: bool) -> Result<(PageRead, &'static str), SelError> {
        // SAFETY: no arguments.
        if unsafe { AXIsProcessTrusted() } == 0 {
            return Err(SelError::Permission);
        }
        let (name, pid) = front();
        if pid <= 0 {
            return Err(SelError::Failed);
        }
        let (bundle, electron) = bundle_info(pid);
        if OWN_BUNDLES.contains(&bundle.as_str()) {
            return Err(SelError::Unsupported);
        }
        if electron && enable_electron(pid) {
            thread::sleep(ELECTRON_SETTLE);
        }
        let app = app_element(pid, AX_TIMEOUT_S).ok_or(SelError::Failed)?;
        let window = copy_attr(app.0, "AXFocusedWindow").or_else(|| copy_attr(app.0, "AXMainWindow"));
        let title = window.as_ref().and_then(|w| string_attr(w.0, "AXTitle")).unwrap_or_default();
        let document = window.as_ref().and_then(|w| string_attr(w.0, "AXDocument")).unwrap_or_default();
        let frame = window.as_ref().and_then(|w| frame_of(w.0));
        let focus = copy_attr(app.0, "AXFocusedUIElement");
        let browser = place::BROWSERS.contains(&bundle.as_str());
        let mut place = place::context_from(&name, &bundle, &title, "", &document);
        let mut out = PageRead { app: FrontApp { name, id: bundle.clone(), pid }, window: frame, ..Default::default() };
        if place.private {
            // Spec 7.5: a private window gives its app and nothing else.
            place.title.clear();
            place.file.clear();
            out.place = place;
            return Ok((out, "private"));
        }
        let web = page_web_area(focus.as_ref(), window.as_ref(), browser);
        if browser {
            let url = web.as_ref().and_then(|w| copy_attr(w.0, "AXURL")).and_then(|u| url_string(u.0)).unwrap_or_default();
            place = place::context_from(&out.app.name, &bundle, &title, &url, &document);
        }
        out.place = place;
        let mut how = "";
        if want_text {
            let (raw, cut, h) = if browser {
                match web.as_ref() {
                    Some(w) => web_text(w, frame),
                    None => (String::new(), false, "none"),
                }
            } else {
                app_text(focus.as_ref(), web.as_ref(), window.as_ref(), frame)
            };
            how = h;
            let (text, truncated, secret) = pg::finish_text(&raw, cut, PAGE_TEXT_MAX);
            (out.text, out.truncated, out.secret) = (text, truncated, secret);
        }
        Ok((out, how))
    }

    /// Bring app `pid` back to the front. Setting AXFrontmost needs no Automation prompt.
    pub fn activate(pid: i32) -> bool {
        if pid <= 0 {
            return false;
        }
        // SAFETY: plain constructor; wrapped at once.
        let Some(app) = Cf::new(unsafe { AXUIElementCreateApplication(pid) }) else { return false };
        let Some(attr) = cfstr("AXFrontmost") else { return false };
        // SAFETY: app and attr are live; kCFBooleanTrue is a process-lifetime constant.
        unsafe {
            AXUIElementSetMessagingTimeout(app.0, AX_TIMEOUT_S);
            AXUIElementSetAttributeValue(app.0, attr.0, kCFBooleanTrue) == 0
        }
    }

    const FRONT_WAIT: Duration = Duration::from_millis(500);
    const FRONT_SETTLE: Duration = Duration::from_millis(150);

    /// Give app `pid` the front, and a moment, before a write (see Field::front).
    fn front_for_write(pid: i32) {
        if !activate(pid) {
            return;
        }
        // SAFETY: plain constructor; wrapped at once.
        let Some(app) = Cf::new(unsafe { AXUIElementCreateApplication(pid) }) else { return };
        let deadline = Instant::now() + FRONT_WAIT;
        while bool_attr(app.0, "AXFrontmost") != Some(true) && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(50));
        }
        thread::sleep(FRONT_SETTLE);
    }

    /// A focused AX element, with the pid of the process that owns it (for the paste fallback).
    pub struct MacField {
        el: Cf,
        pid: i32,
    }

    impl Field for MacField {
        fn front(&self) {
            front_for_write(self.pid);
        }
        fn selected_text(&self) -> Option<String> {
            string_attr(self.el.0, "AXSelectedText")
        }
        fn value(&self) -> Option<String> {
            string_attr(self.el.0, "AXValue")
        }
        fn range(&self) -> Option<(i64, i64)> {
            range_attr(self.el.0)
        }
        fn set_range(&self, location: i64, length: i64) -> bool {
            set_range(self.el.0, location, length)
        }
        fn set_selected_text(&self, text: &str) -> bool {
            set_selected_text(self.el.0, text)
        }
        fn paste(&self, text: &str, collapse_to_end: bool) -> Result<(), SelError> {
            paste_into(self.pid, text, collapse_to_end)
        }
        fn secure(&self) -> bool {
            is_secure(self.el.0)
        }
    }

    /// Depth-first, skipping tab groups: the ribbon's font boxes have text attributes too.
    fn text_areas(el: CFTypeRef, depth: usize, out: &mut Vec<Cf>) {
        match string_attr(el, "AXRole").as_deref() {
            Some("AXTextArea") => {
                // SAFETY: el is live while its parent array is; the retain gives the Cf its own reference.
                if let Some(c) = Cf::new(unsafe { CFRetain(el) }) {
                    out.push(c);
                }
                return;
            }
            Some("AXTabGroup") | Some("AXToolbar") | Some("AXMenuBar") => return,
            _ => {}
        }
        if depth >= 12 {
            return;
        }
        let Some(kids) = copy_attr(el, "AXChildren") else { return };
        // SAFETY: kids is a live CFArray; its elements are borrowed while it lives.
        unsafe {
            for i in 0..CFArrayGetCount(kids.0) {
                text_areas(CFArrayGetValueAtIndex(kids.0, i), depth + 1, out);
            }
        }
    }

    fn word_page(pid: i32) -> Option<Cf> {
        // SAFETY: plain constructor; wrapped at once.
        let app = Cf::new(unsafe { AXUIElementCreateApplication(pid) })?;
        // SAFETY: app is live.
        unsafe { AXUIElementSetMessagingTimeout(app.0, AX_TIMEOUT_S) };
        let win = copy_attr(app.0, "AXFocusedWindow")?;
        let mut pages = Vec::new();
        text_areas(win.0, 0, &mut pages);
        let ranges: Vec<_> = pages.iter().map(|p| range_attr(p.0)).collect();
        let i = word_page_with_selection(&ranges)?;
        Some(pages.swap_remove(i))
    }

    struct AxRead {
        info: AxText,
        anchor: Option<Anchor>,
        context: Option<(String, String)>,
        field: Option<MacField>,
        edges: Option<(bool, bool)>,
        place: Option<Place>,
        secure: bool,
        links: Vec<Link>,
    }

    /// What Accessibility says about the focused element. Only an editable element is kept.
    /// *snap_words* widens the field's selection to whole words (the card's read); off, nothing is written.
    fn ax_read(pid: i32, bundle_id: &str, ctx: (usize, usize), snap_words: bool) -> AxRead {
        let mut out = AxRead { info: AxText::default(), anchor: None, context: None, field: None, edges: Some((false, false)), place: None, secure: false, links: vec![] };
        let Some(mut el) = focused(pid) else { return out };
        // SAFETY: el is live.
        unsafe { AXUIElementSetMessagingTimeout(el.0, AX_TIMEOUT_S) };
        let mut role = string_attr(el.0, "AXRole").unwrap_or_default();
        if word_needs_walk(bundle_id, &role) {
            if let Some(page) = word_page(pid) {
                el = page;
                role = "AXTextArea".into();
            }
        }
        // SAFETY: el is live.
        unsafe { AXUIElementSetMessagingTimeout(el.0, AX_TIMEOUT_S) };
        if role.contains("Secure") || string_attr(el.0, "AXSubrole").unwrap_or_default().contains("Secure") {
            out.secure = true;
            return out;
        }
        let mut text = normalize(&string_attr(el.0, "AXSelectedText").unwrap_or_default());
        let editable = is_editable(
            string_attr(el.0, "AXRole").as_deref(),
            bool_attr(el.0, "AXEditable"),
            settable(el.0, "AXValue"),
            bundle_id,
        );
        let mut range = range_attr(el.0);
        let mut marked = None;
        // A focused control with an empty range (YouTube's Seek slider) says nothing about the
        // page's selection, which the text markers still hold.
        if text.trim().is_empty() && !editable && range.is_none_or(|r| r.1 == 0) {
            if let Some((t, at)) = marker_selection(el.0) {
                if !t.trim().is_empty() {
                    // Page text, never written back, so the block's trailing newlines can go.
                    text = t.trim().to_string();
                    marked = at;
                    range = None;
                }
            }
        }
        if editable && !text.trim().is_empty() {
            if let Some(r) = range {
                if let Some((want, snapped)) = snap_words.then(|| snap(el.0, r, &text)).flatten() {
                    range = Some(want);
                    text = snapped;
                }
                let r = range.unwrap();
                let value = string_attr(el.0, "AXValue");
                // None: the field can't say where the selection sits in its sentence.
                out.edges = if value_matches(value.as_deref(), r, &text) { Some(fragment_edges(&same_length(value.as_deref().unwrap()), r.0, r.1)) } else { None };
            }
        }
        if !text.trim().is_empty() {
            out.links = selection_links(el.0, range);
        }
        out.info = AxText { text: text.clone(), editable, range };
        out.place = Some(read_place(Some(el.0), pid, "", bundle_id));
        if let Some((loc, len)) = range {
            out.anchor = range_anchor(el.0, (loc, len), &text);
            if editable && text.trim().is_empty() && len == 0 && (ctx.0 > 0 || ctx.1 > 0) {
                if let Some(value) = string_attr(el.0, "AXValue") {
                    out.context = Some(caret_context(&normalize(&value), loc, ctx.0, ctx.1));
                }
            }
        } else if marked.is_some() {
            out.anchor = marked;
        }
        if editable {
            let mut pid_out = 0i32;
            // SAFETY: el is live; pid_out is a valid out-pointer.
            if unsafe { AXUIElementGetPid(el.0, &mut pid_out) } == 0 {
                out.field = Some(MacField { el, pid: pid_out });
            }
        }
        out
    }

    // Combined session state, which needs no Input Monitoring permission; button 0 is the left
    // button and key code 53 is Escape.
    const SESSION_STATE: i32 = 0;
    const ESCAPE: u16 = 53;
    const WATCH_AX_TIMEOUT_S: f32 = 0.15;

    fn pointer_now() -> Option<(f64, f64)> {
        // SAFETY: CGEventCreate(NULL) returns a +1 event (or null) owned through Cf.
        let e = Cf::new(unsafe { CGEventCreate(std::ptr::null()) })?;
        // SAFETY: e is live; CGPoint is returned by value.
        let p = unsafe { CGEventGetLocation(e.0) };
        Some((p.x, p.y))
    }

    fn input_now() -> Input {
        // SAFETY: plain state queries with constant arguments.
        let (button, escape) = unsafe { (CGEventSourceButtonState(SESSION_STATE, 0) != 0, CGEventSourceKeyState(SESSION_STATE, ESCAPE) != 0) };
        Input { button, escape, pointer: pointer_now() }
    }

    /// One look at the front app for the selection pen, read through Accessibility.
    fn observe_now() -> Observation {
        // SAFETY: a plain state query; 2 is kCGEventLeftMouseUp.
        let since_click = unsafe { CGEventSourceSecondsSinceLastEventType(SESSION_STATE, 2) };
        let mut out = Observation { input: input_now(), since_click: since_click.is_finite().then_some(since_click), ..Default::default() };
        // SAFETY: no arguments.
        if out.input.button || unsafe { AXIsProcessTrusted() } == 0 {
            return out;
        }
        let (_name, pid) = front();
        if pid <= 0 {
            return out;
        }
        out.pid = pid;
        let (bundle_id, electron) = bundle_info(pid);
        out.own = OWN_BUNDLES.contains(&bundle_id.as_str());
        if is_terminal(&bundle_id) || out.own {
            return out;
        }
        if electron {
            enable_electron(pid);
        }
        // SAFETY: plain constructor; wrapped at once.
        let Some(app) = Cf::new(unsafe { AXUIElementCreateApplication(pid) }) else { return out };
        // SAFETY: app is live.
        unsafe { AXUIElementSetMessagingTimeout(app.0, WATCH_AX_TIMEOUT_S) };
        let Some(el) = copy_attr(app.0, "AXFocusedUIElement") else { return out };
        out.focused = true;
        // SAFETY: el is live.
        unsafe { AXUIElementSetMessagingTimeout(el.0, WATCH_AX_TIMEOUT_S) };
        let role = string_attr(el.0, "AXRole").unwrap_or_default();
        let subrole = string_attr(el.0, "AXSubrole").unwrap_or_default();
        if role.contains("Secure") || subrole.contains("Secure") {
            return out;
        }
        out.page = marker_text(el.0).as_deref().and_then(page_sel);
        if let Some((loc, len)) = range_attr(el.0) {
            if len >= 2 {
                out.sig = Some((pid, Some(loc), len));
                out.anchor = range_anchor(el.0, (loc, len), "");
            }
        } else {
            let raw = string_attr(el.0, "AXSelectedText");
            // Word, while it isn't the active app, reports a split group with no selection
            // attributes as its focused element; that says nothing about the selection.
            out.textual = Some(raw.is_some());
            let mut count = normalize(&raw.unwrap_or_default()).trim().chars().count() as i64;
            let mut at = None;
            if count < 2 {
                if let Some((t, a)) = marker_selection(el.0) {
                    count = t.trim().chars().count() as i64;
                    at = a;
                }
            }
            if count >= 2 {
                out.textual = Some(true);
                out.sig = Some((pid, None, count));
                out.anchor = at;
            }
        }
        if out.sig.is_none() && out.page.is_some() {
            // The page's selection while a control without text has focus: the pen goes by its box.
            out.anchor = marker_selection(el.0).and_then(|(_, a)| a);
        }
        out
    }

    fn windows() -> Vec<(i32, String, i32)> {
        // SAFETY: returns a +1 CFArray of CFDictionaries (or null), owned through Cf.
        let Some(arr) = Cf::new(unsafe { CGWindowListCopyWindowInfo(ON_SCREEN_ONLY | EXCLUDE_DESKTOP, 0) }) else { return vec![] };
        let (Some(k_owner), Some(k_layer), Some(k_pid)) = (cfstr("kCGWindowOwnerName"), cfstr("kCGWindowLayer"), cfstr("kCGWindowOwnerPID")) else { return vec![] };
        let int_of = |dict: CFTypeRef, key: &Cf, default: i32| -> i32 {
            let mut v = default;
            // SAFETY: dict and key are live; the value is borrowed (not retained) and read at once.
            unsafe {
                let n = CFDictionaryGetValue(dict, key.0);
                if !n.is_null() {
                    CFNumberGetValue(n, NUMBER_INT, &mut v as *mut _ as *mut c_void);
                }
            }
            v
        };
        let mut out = Vec::new();
        // SAFETY: indices are in range; array elements are borrowed while arr lives. The owner name
        // is retained for the duration of the conversion so it outlives the borrow.
        unsafe {
            for i in 0..CFArrayGetCount(arr.0) {
                let win = CFArrayGetValueAtIndex(arr.0, i);
                let layer = int_of(win, &k_layer, -1);
                let pid = int_of(win, &k_pid, 0);
                let owner = CFDictionaryGetValue(win, k_owner.0);
                let name = if owner.is_null() {
                    String::new()
                } else {
                    // Wrap a retained copy so Cf's Drop balances it.
                    extern "C" {
                        fn CFRetain(cf: CFTypeRef) -> CFTypeRef;
                    }
                    Cf::new(CFRetain(owner)).and_then(|c| from_cfstring(&c)).unwrap_or_default()
                };
                out.push((layer, name, pid));
            }
        }
        out
    }

    fn exe_path(pid: i32) -> String {
        if pid <= 0 {
            return String::new();
        }
        let mut buf = vec![0u8; PATH_MAX];
        // SAFETY: buf is PATH_MAX bytes and that size is passed.
        let n = unsafe { proc_pidpath(pid, buf.as_mut_ptr(), PATH_MAX as u32) };
        if n > 0 { String::from_utf8_lossy(&buf[..n as usize]).into_owned() } else { String::new() }
    }

    fn bundles() -> &'static Mutex<HashMap<i32, (String, bool)>> {
        static B: OnceLock<Mutex<HashMap<i32, (String, bool)>>> = OnceLock::new();
        B.get_or_init(|| Mutex::new(HashMap::new()))
    }

    /// (bundle id, is Electron) of process `pid`; ("", false) when unknown. Cached per pid.
    fn bundle_info(pid: i32) -> (String, bool) {
        if let Some(hit) = bundles().lock().unwrap_or_else(|e| e.into_inner()).get(&pid) {
            return hit.clone();
        }
        let app = bundle_path(&exe_path(pid));
        let (mut id, mut electron) = (String::new(), false);
        if !app.is_empty() {
            let root = std::path::Path::new(&app).join("Contents");
            id = std::fs::read(root.join("Info.plist")).map(|b| parse_bundle_id(&b)).unwrap_or_default();
            electron = root.join("Frameworks").join("Electron Framework.framework").is_dir();
        }
        let mut cache = bundles().lock().unwrap_or_else(|e| e.into_inner());
        if cache.len() > 64 {
            cache.clear();
        }
        cache.insert(pid, (id.clone(), electron));
        (id, electron)
    }

    /// Turn on Chromium's accessibility tree in an Electron app, once per pid; true when just turned on.
    fn enable_electron(pid: i32) -> bool {
        static DONE: OnceLock<Mutex<HashSet<i32>>> = OnceLock::new();
        if pid <= 0 || !DONE.get_or_init(|| Mutex::new(HashSet::new())).lock().unwrap_or_else(|e| e.into_inner()).insert(pid) {
            return false;
        }
        // SAFETY: plain constructor; wrapped at once.
        let Some(app) = Cf::new(unsafe { AXUIElementCreateApplication(pid) }) else { return false };
        let Some(attr) = cfstr("AXManualAccessibility") else { return false };
        // SAFETY: app and attr are live; kCFBooleanTrue is a process-lifetime constant.
        unsafe { AXUIElementSetAttributeValue(app.0, attr.0, kCFBooleanTrue) == 0 }
    }

    fn front() -> (String, i32) {
        topmost(&windows())
    }

    /// The macOS `Platform`. Stateless; per-pid caches are process-wide.
    #[derive(Default)]
    pub struct Mac;

    impl Mac {
        pub fn new() -> Mac {
            Mac
        }

        /// `read`, with the word snap optional (`peek` leaves the selection alone).
        fn read_at(&self, copy_fallback: bool, ctx: (usize, usize), max_chars: usize, snap_words: bool) -> Result<Read, SelError> {
            if !self.trusted() {
                return Err(SelError::Permission);
            }
            let (name, pid) = front();
            let (bundle_id, electron) = bundle_info(pid);
            if electron && enable_electron(pid) {
                thread::sleep(ELECTRON_SETTLE);
            }
            let ax = ax_read(pid, &bundle_id, ctx, snap_words);
            // Not even the Cmd+C fallback, and no write mode: the card says why and does nothing.
            if ax.secure {
                return Err(SelError::Secure);
            }
            // On any error `ax.field` is dropped here, which releases the element.
            let got = decide(&ax.info, copy_fallback, copy_selection)?;
            if got.text.chars().count() > max_chars {
                return Err(SelError::TooLong);
            }
            let range = ax.info.range;
            let target: Option<Box<dyn Target>> = if got.editable {
                ax.field.map(|f| Box::new(TargetImpl::new(f, got.text.clone(), range)) as Box<dyn Target>)
            } else {
                None
            };
            let accessibility = got.source == "accessibility";
            let mut place = ax.place.unwrap_or_else(|| place::context_from("", &bundle_id, "", "", ""));
            place.app = if name.is_empty() { "the app".into() } else { name.clone() };
            Ok(Read {
                mode: got.mode,
                context: if got.mode == Mode::Write { ax.context } else { None },
                text: got.text,
                source: got.source,
                editable: got.editable,
                app: FrontApp { name, id: bundle_id, pid },
                anchor: ax.anchor,
                range: if accessibility && got.editable { range } else { None },
                edges: if accessibility { ax.edges } else { Some((false, false)) },
                place,
                target,
                links: if accessibility { ax.links } else { vec![] },
            })
        }
    }

    impl Platform for Mac {
        fn read(&self, copy_fallback: bool, context_before: usize, context_after: usize, max_chars: usize) -> Result<Read, SelError> {
            self.read_at(copy_fallback, (context_before, context_after), max_chars, true)
        }

        fn peek(&self, max_chars: usize) -> Result<Read, SelError> {
            self.read_at(false, (0, 0), max_chars, false)
        }

        fn front_app(&self) -> FrontApp {
            let (name, pid) = front();
            FrontApp { name, id: bundle_info(pid).0, pid }
        }

        fn pointer(&self) -> Option<(i32, i32)> {
            pointer_now().map(|(x, y)| (x.round() as i32, y.round() as i32))
        }

        fn observe(&self) -> Observation {
            observe_now()
        }

        fn input_state(&self) -> Input {
            input_now()
        }

        fn activate(&self, pid: i32) -> bool {
            activate(pid)
        }

        fn trusted(&self) -> bool {
            // SAFETY: no arguments.
            unsafe { AXIsProcessTrusted() != 0 }
        }

        fn is_terminal(&self, id: &str) -> bool {
            is_terminal(id)
        }

        fn page(&self, want_text: bool) -> Result<PageRead, SelError> {
            page_now(want_text).map(|(p, _)| p)
        }

    }

    /// Live harness, not run by `cargo test`: `TYPIST_LIVE_WAIT=<s> cargo test selection::mac::imp::live -- --ignored --nocapture`
    /// waits, then reads whatever app is in front. Prints the text's length and first characters only.
    #[cfg(test)]
    mod live {
        use super::*;

        fn wait() {
            let s: u64 = std::env::var("TYPIST_LIVE_WAIT").ok().and_then(|v| v.parse().ok()).unwrap_or(0);
            thread::sleep(Duration::from_secs(s));
        }

        /// Static texts under the front page: how many have a frame, and how many of those are on screen.
        #[test]
        #[ignore]
        fn static_text_frames_now() {
            use pg::Node;
            wait();
            let (_, pid) = front();
            let app = app_element(pid, AX_TIMEOUT_S).unwrap();
            let win = copy_attr(app.0, "AXFocusedWindow");
            let web = page_web_area(copy_attr(app.0, "AXFocusedUIElement").as_ref(), win.as_ref(), true).unwrap();
            let view = visible_frame(web.0, win.as_ref().and_then(|w| frame_of(w.0))).unwrap();
            let (mut n, mut framed, mut on, mut on_chars) = (0, 0, 0, 0);
            let mut stack = vec![Ax(web)];
            while let Some(a) = stack.pop() {
                if n > 20000 {
                    break;
                }
                if a.role().as_deref() == Some("AXStaticText") {
                    n += 1;
                    if let Some(f) = a.frame() {
                        framed += 1;
                        if f.h > 1.0 && pg::intersect(f, view).is_some() {
                            on += 1;
                            on_chars += a.value().unwrap_or_default().chars().count();
                        }
                    }
                    continue;
                }
                stack.extend(a.children());
            }
            println!("STATIC {n} framed={framed} on_screen={on} on_screen_chars={on_chars} view={view:?}");
        }

        #[test]
        #[ignore]
        fn page_and_probe_now() {
            wait();
            let (_, pid) = front();
            let focus = app_element(pid, AX_TIMEOUT_S).and_then(|a| copy_attr(a.0, "AXFocusedUIElement"));
            let role = focus.as_ref().and_then(|f| string_attr(f.0, "AXRole"));
            println!("FOCUS role={role:?} web area above it: {}", focus.as_ref().and_then(|f| outer_web_area(f.0)).is_some());
            let t = Instant::now();
            let got = page_now(std::env::var("TYPIST_LIVE_NOTEXT").is_err());
            let ms = t.elapsed().as_millis();
            match got {
                Ok((p, how)) => {
                    let text = p.text.clone().unwrap_or_default();
                    let head: String = text.chars().take(160).collect::<String>().replace('\n', " / ");
                    println!("PAGE {ms} ms how={how} app={:?} id={} place={} chars={} truncated={} secret={} window={:?}", p.app.name, p.app.id, p.place.to_value(), text.chars().count(), p.truncated, p.secret, p.window);
                    println!("HEAD {head}");
                }
                Err(e) => println!("PAGE {ms} ms error {e:?}"),
            }
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Tests: ported from the 0.8.0 Python tests (test_selection.py)
// ---------------------------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::{Cell, RefCell};

    fn ax(text: &str, editable: bool, range: Option<(i64, i64)>) -> AxText {
        AxText { text: text.into(), editable, range }
    }
    fn no_copy() -> Result<String, SelError> {
        panic!("copy must not run")
    }

    #[test]
    fn page_text_anchor_keeps_a_paragraph_box() {
        let b = |x, y, w, h| Some(Bounds { x, y, w, h });
        // M3b F4: Chrome's triple-clicked paragraph, three lines tall; the pen went to the pointer.
        let para = marker_anchor(None, None, b(300.0, 200.0, 482.0, 60.0 + MAX_LINE_BOX));
        assert_eq!(para.map(|a| (a.end_x, a.bottom)), Some((782.0, 340.0)));
        let ends = marker_anchor(b(300.0, 200.0, 8.0, 18.0), b(600.0, 242.0, 8.0, 18.0), b(300.0, 200.0, 482.0, 60.0));
        assert_eq!(ends.map(|a| (a.x, a.top, a.end_x, a.bottom)), Some((300.0, 200.0, 608.0, 260.0)));
        assert_eq!(marker_anchor(None, None, None), None);
        assert_eq!(marker_back_steps("para"), 1);
        assert_eq!(marker_back_steps("para\n"), 2);
        assert_eq!(marker_back_steps("para\n\n\n"), 3);
    }

    #[test]
    fn word_text_is_looked_up_under_its_split_group() {
        assert!(word_needs_walk(WORD, "AXSplitGroup"));
        assert!(word_needs_walk(WORD, "AXScrollArea"));
        assert!(!word_needs_walk(WORD, "AXTextArea"), "the page itself is already the field");
        assert!(!word_needs_walk("com.apple.TextEdit", "AXSplitGroup"));
    }

    #[test]
    fn the_word_page_is_the_first_with_a_selection() {
        // Page 1 has only the caret, page 2 is in a window that isn't key, page 3 holds the selection.
        let ranges = [Some((40, 0)), Some((NOT_FOUND, 0)), None, Some((12, 30)), Some((0, 5))];
        assert_eq!(word_page_with_selection(&ranges), Some(3));
        assert_eq!(word_page_with_selection(&[Some((40, 0)), Some((NOT_FOUND, 3))]), None);
        assert_eq!(word_page_with_selection(&[]), None);
    }

    #[test]
    fn ax_text_is_edit_mode() {
        let got = decide(&ax("hello", true, Some((0, 5))), true, no_copy).unwrap();
        assert_eq!((got.mode, got.source, got.editable), (Mode::Edit, "accessibility", true));
    }
    #[test]
    fn empty_caret_in_editable_field_is_write_mode_without_copy() {
        assert_eq!(decide(&ax("", true, Some((4, 0))), true, no_copy).unwrap().mode, Mode::Write);
    }
    #[test]
    fn copy_fallback_for_hidden_selection() {
        let got = decide(&ax("", false, None), true, || Ok("page text".into())).unwrap();
        assert_eq!((got.mode, got.source, got.editable, got.text.as_str()), (Mode::Edit, "copy", false, "page text"));
    }
    #[test]
    fn copy_keeps_editable_target() {
        let got = decide(&ax("", true, None), true, || Ok("code".into())).unwrap();
        assert_eq!((got.source, got.editable, got.text.as_str()), ("copy", true, "code"));
    }
    #[test]
    fn copy_off() {
        assert_eq!(decide(&ax("", false, None), false, no_copy), Err(SelError::Empty));
    }
    #[test]
    fn permission() {
        assert_eq!(decide(&ax("", false, None), true, || Err(SelError::Permission)), Err(SelError::Permission));
    }
    #[test]
    fn failed_copy_in_editable_field_falls_back_to_write_mode() {
        let got = decide(&ax("", true, None), true, || Err(SelError::Failed)).unwrap();
        assert_eq!(got.mode, Mode::Write);
    }

    #[test]
    fn editable_roles_and_terminals() {
        assert!(is_editable(Some("AXTextArea"), None, false, ""));
        assert!(is_editable(Some("AXGroup"), Some(true), false, ""));
        assert!(is_editable(Some("AXGroup"), None, true, ""));
        assert!(!is_editable(Some("AXStaticText"), None, false, ""));
        assert!(!is_editable(Some("AXTextArea"), None, true, "com.apple.Terminal"));
        assert!(!is_editable(Some("AXSlider"), None, true, "com.google.Chrome"), "a seek slider is not a text field");
        assert!(!is_editable(Some("AXTextArea"), Some(true), true, "com.googlecode.iterm2"));
        assert!(is_terminal("dev.warp.Warp") && !is_terminal("com.apple.TextEdit"));
    }

    #[test]
    fn normalize_keeps_indentation() {
        assert_eq!(normalize("  a\r\n\tb\r"), "  a\n\tb\n");
        assert_eq!(normalize("a\0b"), "ab");
        assert!(same_text("x\n", " x"));
    }

    #[test]
    fn utf16() {
        let s = "a😀b中c";
        assert_eq!(utf16_slice(s, 0, 3), "a😀");
        assert_eq!(utf16_slice(s, 3, 5), "b中");
        assert_eq!(utf16_slice(s, 0, 2), "a"); // cut inside the pair: the half is dropped
        assert_eq!(caret_context(s, 3, 10, 10), ("a😀".to_string(), "b中c".to_string()));
        assert_eq!(caret_context("0123456789", 5, 2, 3), ("34".to_string(), "567".to_string()));
        assert_eq!(caret_context("abc", 1, 0, 0), (String::new(), String::new()));
    }

    #[test]
    fn copy_output() {
        assert_eq!(parse_copy_output(0, r#"{"copied":true,"text":"hi"}"#, ""), Ok("hi".into()));
        assert_eq!(parse_copy_output(0, r#"{"copied":false,"text":""}"#, ""), Err(SelError::Empty));
        assert_eq!(parse_copy_output(0, r#"{"copied":true,"text":""}"#, ""), Err(SelError::Failed));
        assert_eq!(parse_copy_output(0, r#"{"copied":true,"text":"  "}"#, ""), Err(SelError::Empty));
        assert_eq!(parse_copy_output(0, r#"{"error":"permission"}"#, ""), Err(SelError::Permission));
        assert_eq!(parse_copy_output(1, "", "not allowed assistive access"), Err(SelError::Permission));
        assert_eq!(parse_copy_output(1, "", "boom"), Err(SelError::Failed));
        assert_eq!(parse_copy_output(0, "not json", ""), Err(SelError::Failed));
    }

    #[test]
    fn paste_output_never_echoes_stderr() {
        assert_eq!(parse_paste_output(1, "", "secret stuff in stderr"), Err(SelError::Failed));
        assert_eq!(parse_paste_output(0, r#"{"ok":true}"#, ""), Ok(()));
        assert_eq!(parse_paste_output(0, r#"{"error":"focus"}"#, ""), Err(SelError::Focus));
        assert_eq!(parse_paste_output(0, r#"{"error":"gone"}"#, ""), Err(SelError::Gone));
        assert_eq!(parse_paste_output(0, r#"{"error":"nope"}"#, ""), Err(SelError::Failed));
    }

    /// Stands in for the AX calls Replace and Insert make; `lag` reads still show the old range.
    struct FakeField {
        selected: String,
        range: Cell<Option<(i64, i64)>>,
        set_ok: bool,
        lag: Cell<i32>,
        applies: bool,
        pending: Cell<Option<(i64, i64)>>,
        typed: RefCell<Vec<String>>,
        pastes: RefCell<Vec<(String, bool)>>,
        lands: bool,
    }
    impl FakeField {
        fn new(selected: &str, range: (i64, i64)) -> Self {
            FakeField {
                selected: selected.into(), range: Cell::new(Some(range)), set_ok: true, lag: Cell::new(0),
                applies: true, pending: Cell::new(None), typed: RefCell::default(), pastes: RefCell::default(), lands: true,
            }
        }
    }
    /// Wraps the fake so it is `Send` for `TargetImpl`.
    struct Sendable<'a>(&'a FakeField);
    // SAFETY: tests are single-threaded; the wrapper is never moved across threads.
    unsafe impl Send for Sendable<'_> {}
    impl Field for Sendable<'_> {
        fn selected_text(&self) -> Option<String> { Some(self.0.selected.clone()) }
        // A field that ignores AX writes changes only when something is pasted into it.
        fn value(&self) -> Option<String> { if self.0.lands { None } else { Some(format!("v{}", self.0.pastes.borrow().len())) } }
        fn range(&self) -> Option<(i64, i64)> {
            let f = self.0;
            if let Some(p) = f.pending.get() {
                if f.lag.get() <= 0 {
                    f.range.set(Some(p));
                    f.pending.set(None);
                }
                f.lag.set(f.lag.get() - 1);
            }
            f.range.get()
        }
        fn set_range(&self, l: i64, n: i64) -> bool {
            if self.0.set_ok && self.0.applies {
                self.0.pending.set(Some((l, n)));
            }
            self.0.set_ok
        }
        fn set_selected_text(&self, t: &str) -> bool { self.0.typed.borrow_mut().push(t.into()); true }
        fn paste(&self, t: &str, c: bool) -> Result<(), SelError> { self.0.pastes.borrow_mut().push((t.into(), c)); Ok(()) }
    }

    fn fast() -> Timing {
        Timing { settle: Duration::from_millis(30), step: Duration::from_millis(1), paste_settle: Duration::from_millis(30) }
    }
    fn tgt<'a>(f: &'a FakeField) -> TargetImpl<Sendable<'a>> {
        TargetImpl::new(Sendable(f), "code".into(), Some((0, 4))).with_timing(fast())
    }

    #[test]
    fn caret_that_moves_late_is_waited_for() {
        let f = FakeField::new("code", (0, 4));
        f.lag.set(1);
        assert_eq!(tgt(&f).insert("tests", true), Ok(()));
        assert_eq!(*f.typed.borrow(), vec!["tests".to_string()]);
        assert!(f.pastes.borrow().is_empty());
    }
    #[test]
    fn caret_that_never_moves_collapses_before_paste() {
        let mut f = FakeField::new("code", (0, 4));
        f.applies = false;
        assert_eq!(tgt(&f).insert("tests", true), Ok(()));
        assert!(f.typed.borrow().is_empty());
        assert_eq!(*f.pastes.borrow(), vec![("tests".to_string(), true)]);
    }
    #[test]
    fn selection_moved_elsewhere_refuses() {
        let mut f = FakeField::new("code", (2, 4));
        f.set_ok = false;
        assert_eq!(tgt(&f).insert("tests", true), Err(SelError::Changed));
        assert!(f.pastes.borrow().is_empty());
    }
    #[test]
    fn changed_selection_refuses() {
        let f = FakeField::new("other", (0, 5));
        assert_eq!(tgt(&f).insert("tests", true), Err(SelError::Changed));
        assert!(f.pastes.borrow().is_empty());
    }
    #[test]
    fn replace_before_the_caret_selects_the_span_then_writes() {
        // "Thanks. pls send deck;;" with the caret at its end (23): Tab replaces the last 15 units.
        let f = FakeField::new("", (23, 0));
        let t = TargetImpl::new(Sendable(&f), String::new(), Some((23, 0))).with_timing(fast());
        assert_eq!(t.replace_before(15, "Please send the deck."), Ok(()));
        assert_eq!(f.range.get(), Some((8, 15)), "the span and its marks were selected first");
        assert_eq!(*f.typed.borrow(), vec!["Please send the deck.".to_string()]);
        // Esc: only the 2 marks go.
        let g = FakeField::new("", (23, 0));
        let t = TargetImpl::new(Sendable(&g), String::new(), Some((23, 0))).with_timing(fast());
        assert_eq!(t.replace_before(2, ""), Ok(()));
        assert_eq!(g.range.get(), Some((21, 2)));
        // The caret moved since the read, or the range runs past the field's start: nothing is written.
        let h = FakeField::new("", (30, 0));
        let t = TargetImpl::new(Sendable(&h), String::new(), Some((23, 0))).with_timing(fast());
        assert_eq!(t.replace_before(15, "x"), Err(SelError::Caret));
        let t = TargetImpl::new(Sendable(&f), String::new(), Some((3, 0))).with_timing(fast());
        assert_eq!(t.replace_before(15, "x"), Err(SelError::Failed));
        assert!(h.typed.borrow().is_empty());
    }
    #[test]
    fn insert_at_caret_refuses_when_the_caret_moved() {
        let f = FakeField::new("", (9, 0));
        let t = TargetImpl::new(Sendable(&f), String::new(), Some((3, 0))).with_timing(fast());
        assert_eq!(t.insert("x", false), Err(SelError::Caret));
    }
    #[test]
    fn replace_sets_text_or_refuses_or_pastes() {
        let f = FakeField::new("code", (0, 4));
        assert_eq!(tgt(&f).replace("new"), Ok(()));
        assert_eq!(*f.typed.borrow(), vec!["new".to_string()]);

        let other = FakeField::new("other", (0, 5));
        assert_eq!(tgt(&other).replace("new"), Err(SelError::Changed));

        // Same AXSelectedText, but the selection itself moved (VS Code after a shift-click).
        let moved = FakeField::new("code", (7, 4));
        assert_eq!(tgt(&moved).replace("new"), Err(SelError::Changed));
        assert_eq!(tgt(&moved).insert("tests", true), Err(SelError::Changed));
        assert!(moved.typed.borrow().is_empty() && moved.pastes.borrow().is_empty());

        // The write reports success but the value never shows it: paste fallback, text once.
        let mut ignored = FakeField::new("code", (0, 4));
        ignored.lands = false;
        assert_eq!(tgt(&ignored).replace("new"), Ok(()));
        assert_eq!(*ignored.pastes.borrow(), vec![("new".to_string(), false)]);
    }

    #[test]
    fn topmost_window() {
        let w = |l: i32, n: &str, p: i32| (l, n.to_string(), p);
        assert_eq!(topmost(&[w(25, "Dock", 1), w(0, "", 2), w(0, "TextEdit", 33), w(0, "Safari", 44)]), ("TextEdit".to_string(), 33));
        assert_eq!(topmost(&[w(3, "Typist", 9)]), (String::new(), 0));
        assert_eq!(clean_name("  A\tB\u{7}  C "), "A B C");
    }
    #[test]
    fn bundle_path_of_exe() {
        assert_eq!(bundle_path("/Applications/Visual Studio Code.app/Contents/MacOS/Electron"), "/Applications/Visual Studio Code.app");
        assert_eq!(bundle_path("/usr/bin/python3"), "");
    }
    #[test]
    fn bundle_id_from_plist() {
        let xml = br#"<?xml version="1.0" encoding="UTF-8"?><plist version="1.0"><dict><key>CFBundleIdentifier</key><string>com.apple.TextEdit</string></dict></plist>"#;
        assert_eq!(parse_bundle_id(xml), "com.apple.TextEdit");
        assert_eq!(parse_bundle_id(b"garbage"), "");
    }
    #[test]
    fn bounds_helpers() {
        let b = |x: f64, y: f64, w: f64| Some(Bounds { x, y, w, h: 13.0 });
        // TextEdit, caret at a line's end (live): the zero box a line high, the character before right.
        assert_eq!(caret_box(b(985.0, 238.0, 0.0), b(978.0, 251.0, 7.0)), b(985.0, 251.0, 0.0));
        assert_eq!(caret_box(b(985.0, 251.0, 0.0), b(978.0, 251.0, 7.0)), b(985.0, 251.0, 0.0), "agree: the zero box");
        assert_eq!(caret_box(b(440.0, 264.0, 0.0), b(980.0, 251.0, 7.0)), b(440.0, 264.0, 0.0), "a newline before the caret ends elsewhere");
        assert_eq!(caret_box(None, b(978.0, 251.0, 7.0)), b(978.0, 251.0, 7.0));
        assert_eq!(caret_box(b(985.0, 238.0, 0.0), None), b(985.0, 238.0, 0.0));
        assert_eq!(rect_to_bounds(1.4, 2.6, 0.0, 0.0), None);
        assert_eq!(rect_to_bounds(1.4, 2.6, 10.2, 0.0), Some(Bounds { x: 1.0, y: 3.0, w: 10.0, h: 0.0 }));
    }

    #[cfg(unix)]
    #[test]
    fn child_process_runner() {
        let (code, out, _) = run_with_timeout("/bin/cat", &[], "héllo", Duration::from_secs(5)).unwrap();
        assert_eq!((code, out.as_str()), (0, "héllo"));
        assert!(run_with_timeout("/bin/sleep", &["5".into()], "", Duration::from_millis(100)).is_none());
        assert!(run_with_timeout("/nonexistent/prog", &[], "", Duration::from_millis(100)).is_none());
    }

    #[test]
    fn same_text_replace_writes_nothing() {
        let f = FakeField::new("code", (0, 4));
        assert_eq!(tgt(&f).replace("code"), Ok(()));
        assert!(f.typed.borrow().is_empty() && f.pastes.borrow().is_empty());
    }

    #[test]
    fn word_paragraph_mark_is_left_out() {
        let f = FakeField::new("para\n", (10, 5));
        let t = TargetImpl::new(Sendable(&f), "para\n".into(), Some((10, 5))).with_timing(fast());
        assert_eq!(t.replace("Para.\n"), Ok(()));
        assert_eq!(*f.typed.borrow(), vec!["Para.".to_string()]);
        assert_eq!(f.range.get(), Some((10, 4)));
    }

    /// A paste the app never took (the keyboard was in the card) is an error, not "Replaced".
    struct Deaf<'a>(&'a FakeField);
    unsafe impl Send for Deaf<'_> {}
    impl Field for Deaf<'_> {
        fn selected_text(&self) -> Option<String> { Some(self.0.selected.clone()) }
        fn value(&self) -> Option<String> { Some("same".into()) }
        fn range(&self) -> Option<(i64, i64)> { self.0.range.get() }
        fn set_range(&self, _: i64, _: i64) -> bool { false }
        fn set_selected_text(&self, _: &str) -> bool { true }
        fn paste(&self, t: &str, c: bool) -> Result<(), SelError> { self.0.pastes.borrow_mut().push((t.into(), c)); Ok(()) }
    }
    #[test]
    fn missed_paste() {
        let f = FakeField::new("code", (0, 4));
        let t = TargetImpl::new(Deaf(&f), "code".into(), Some((0, 4))).with_timing(fast());
        assert_eq!(t.replace("new"), Err(SelError::Missed));
        assert_eq!(f.pastes.borrow().len(), 1);
    }

    fn golden() -> serde_json::Value {
        serde_json::from_str(&crate::core::fixture("golden/golden.json")).unwrap()
    }

    #[test]
    fn golden_snap_edges_and_anchor() {
        let g = golden();
        let i = |v: &serde_json::Value, k: &str| v[k].as_i64().unwrap();
        for c in g["snap"].as_array().unwrap() {
            let v = c["value"].as_str().unwrap();
            let (a, b) = snap_to_words(v, i(c, "loc"), i(c, "len"));
            assert_eq!(serde_json::json!([a, b]), c["snap"], "{c}");
            let (e1, e2) = fragment_edges(v, i(c, "loc"), i(c, "len"));
            assert_eq!(serde_json::json!([e1, e2]), c["edges"], "{c}");
        }
        for c in g["fragment_edges"].as_array().unwrap() {
            let (e1, e2) = fragment_edges(c["value"].as_str().unwrap(), i(c, "loc"), i(c, "len"));
            assert_eq!(serde_json::json!([e1, e2]), c["edges"], "{c}");
        }
        for c in g["value_matches"].as_array().unwrap() {
            let got = value_matches(c["value"].as_str(), (i(c, "loc"), i(c, "len")), c["selected"].as_str().unwrap());
            assert_eq!(got, c["match"].as_bool().unwrap(), "{c}");
        }
        let b = |v: &serde_json::Value| v.as_object().map(|o| Bounds { x: o["x"].as_f64().unwrap(), y: o["y"].as_f64().unwrap(), w: o["width"].as_f64().unwrap(), h: o["height"].as_f64().unwrap() });
        for c in g["anchor_from"].as_array().unwrap() {
            let got = anchor_from(b(&c["start"]), b(&c["end"]), b(&c["union"]))
                .map(|a| serde_json::json!({"x": a.x, "top": a.top, "bottom": a.bottom, "endX": a.end_x}));
            let want = c["anchor"].as_object().map(|o| serde_json::json!({"x": o["x"].as_f64(), "top": o["top"].as_f64(), "bottom": o["bottom"].as_f64(), "endX": o["endX"].as_f64()}));
            assert_eq!(got, want, "{c}");
        }
    }
}
