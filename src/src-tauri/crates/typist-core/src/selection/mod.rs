//! The one interface between Typist's core and the operating system.
//! `mac.rs` implements `Platform`; off macOS `current()` returns `Unsupported`, so the tests build on Linux.

#[cfg(target_os = "macos")]
pub mod mac;
pub mod page;
pub mod place;

/// The app in front. `id` is the bundle id.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct FrontApp {
    pub name: String,
    pub id: String,
    pub pid: i32,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Bounds {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
}

/// Where the card and pen go, in global points: the selection's first character's left edge, the
/// top of its first line, and the bottom and right end of its last line. `boxed` is a box around
/// the whole selection (Chrome page text gives no character boxes), so its right end is the box's
/// edge, not the last character's.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Anchor {
    pub x: f64,
    pub top: f64,
    pub bottom: f64,
    pub end_x: f64,
    pub boxed: bool,
}

/// A selection the pen can offer: (pid, location, length), or (pid, None, character count) when
/// the app gives no range.
pub type Sig = (i32, Option<i64>, i64);

/// Mouse button, Escape and pointer: cheap enough to sample fast while the pen shows.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Input {
    pub button: bool,
    pub escape: bool,
    pub pointer: Option<(f64, f64)>,
}

/// One look at the front app for the selection pen. Selected text is read only to count it.
/// `own` is Typist itself in front; `focused` says the app had a focused element; `textual` is
/// Some(false) when that element has no selection attributes at all (Word while the card has the keyboard).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Observation {
    pub sig: Option<Sig>,
    pub anchor: Option<Anchor>,
    pub pid: i32,
    pub own: bool,
    pub focused: bool,
    pub textual: Option<bool>,
    /// The web page's own selection, read through text markers: (characters, hash of the text).
    /// It names the selection whichever element of the page has focus, so a page that moves
    /// focus (YouTube's player) or shifts offsets doesn't look like a deselect. Never the text itself.
    pub page: Option<PageSel>,
    pub input: Input,
    /// Seconds since the left button last went up, when the platform can tell: a selection that
    /// settles long after it was made with the keyboard.
    pub since_click: Option<f64>,
}

pub type PageSel = (i64, u64);

/// The page selection's key: its trimmed character count and a hash of it, or None under 2 characters.
pub fn page_sel(text: &str) -> Option<PageSel> {
    use std::hash::{Hash, Hasher};
    let t = text.trim();
    let n = t.chars().count() as i64;
    if n < 2 {
        return None;
    }
    let mut h = std::collections::hash_map::DefaultHasher::new();
    t.hash(&mut h);
    Some((n, h.finish()))
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Mode {
    /// Text is selected: actions replace or explain it.
    Edit,
    /// Nothing selected in a text field: the answer is written at the caret.
    Write,
}

/// Error keys match the 0.8.0 Python MESSAGES / WRITE_MESSAGES.
#[derive(Debug, Clone, PartialEq)]
pub enum SelError {
    Permission,
    Empty,
    TooLong,
    Unsupported,
    Failed,
    Expired,
    Changed,
    Caret,
    Focus,
    Gone,
    /// The paste reported success but the field did not change (the keyboard was elsewhere).
    Missed,
    /// The focused field is a password field, which Typist never reads or writes.
    Secure,
}

pub struct Read {
    pub mode: Mode,
    pub text: String,
    /// "accessibility" or "copy"
    pub source: &'static str,
    pub editable: bool,
    pub app: FrontApp,
    pub anchor: Option<Anchor>,
    /// (starts mid-sentence, ends mid-sentence), or None when the field's text doesn't line up
    /// with its selection range. (false, false) for anything not read through Accessibility.
    pub edges: Option<(bool, bool)>,
    pub place: place::Place,
    /// The selection's UTF-16 range in an editable field, when Accessibility gave one: with the
    /// app's pid it names the selection the open card checks for a deselect.
    pub range: Option<(i64, i64)>,
    /// (text before the caret, text after it) in Write mode, when known.
    pub context: Option<(String, String)>,
    /// Present only when `editable`; the caller keeps it for Replace and Insert, and drops it to release.
    pub target: Option<Box<dyn Target>>,
    /// Hyperlinks inside the selection, in order, as Accessibility gave them (core/links.rs).
    pub links: Vec<Link>,
}

/// One hyperlink in a selection: its visible text and its URL as the app reported it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Link {
    pub text: String,
    pub url: String,
}

/// Where Replace and Insert write. Called only after the user's click.
pub trait Target: Send {
    fn replace(&self, text: &str) -> Result<(), SelError>;
    fn insert(&self, text: &str, after_selection: bool) -> Result<(), SelError>;
    /// Writes `text` over the `units` UTF-16 units just before the caret (typing rewrite), refusing
    /// when the caret moved since the read. Only the Mac's fields do this.
    fn replace_before(&self, _units: i64, _text: &str) -> Result<(), SelError> {
        Err(SelError::Failed)
    }
    /// The field is a password or other secure field now (the Mac MCP re-checks before a write).
    fn secure(&self) -> bool {
        false
    }
    /// Takes back a write this target made: *written* is what Replace or Insert put in, which must
    /// still be there, selected by range. Only the Mac's fields do this.
    fn undo_write(&self, _written: &str, _inserted: bool) -> Result<(), SelError> {
        Err(SelError::Failed)
    }
}

pub trait Platform: Send + Sync {
    /// Selection or caret of the front app. `copy_fallback` allows the Cmd+C / Ctrl+C route.
    fn read(&self, copy_fallback: bool, context_before: usize, context_after: usize, max_chars: usize) -> Result<Read, SelError>;
    /// The selection as `read` sees it, without ⌘C and without moving it: on the Mac, `read` widens
    /// a selection in a text field to whole words, and the pen's watcher would take that as a new
    /// selection. For looks that must leave the app as it is (the pen's quick bar).
    fn peek(&self, max_chars: usize) -> Result<Read, SelError> {
        self.read(false, 0, 0, max_chars)
    }
    fn front_app(&self) -> FrontApp;
    /// Mouse position in screen pixels, or None.
    fn pointer(&self) -> Option<(i32, i32)>;
    /// Accessibility granted.
    fn trusted(&self) -> bool;
    /// Bundle ids / exe names that never get Replace or Insert (terminals).
    fn is_terminal(&self, id: &str) -> bool;
    /// The selection pen's look at the front app; nothing selected where there is no Accessibility.
    fn observe(&self) -> Observation {
        Observation::default()
    }
    fn input_state(&self) -> Input {
        Input::default()
    }
    /// Give app `pid` the front back (a card that had the keyboard is closing).
    fn activate(&self, _pid: i32) -> bool {
        false
    }
    /// The front app's page or window with nothing selected (spec 7.5). `want_text` also reads the
    /// visible text, capped at PAGE_TEXT_MAX; never in a private window.
    fn page(&self, _want_text: bool) -> Result<PageRead, SelError> {
        Err(SelError::Unsupported)
    }
}

/// Longest page text a page read returns, in characters (spec 7.5).
pub const PAGE_TEXT_MAX: usize = 8000;

/// The front app's place with nothing selected.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct PageRead {
    pub app: FrontApp,
    pub place: place::Place,
    /// Visible text, only when asked for and readable; None otherwise.
    pub text: Option<String>,
    /// The text was cut at PAGE_TEXT_MAX, or a read cap stopped it early.
    pub truncated: bool,
    /// The text was read but left out: it looks like it holds a secret (spec 7.5). The card says
    /// "Page text left out: it looks like it contains a secret."
    pub secret: bool,
    /// The window's frame in global points, for anchoring the page card.
    pub window: Option<Bounds>,
}

#[cfg(target_os = "macos")]
pub fn current() -> Box<dyn Platform> {
    Box::new(mac::Mac::new())
}
/// Linux: nothing can be read. Lets `cargo check` and the core tests run on the dev host.
#[cfg(not(target_os = "macos"))]
pub fn current() -> Box<dyn Platform> {
    Box::new(Unsupported)
}

#[cfg(not(target_os = "macos"))]
pub struct Unsupported;
#[cfg(not(target_os = "macos"))]
impl Platform for Unsupported {
    fn read(&self, _: bool, _: usize, _: usize, _: usize) -> Result<Read, SelError> {
        Err(SelError::Unsupported)
    }
    fn front_app(&self) -> FrontApp {
        FrontApp::default()
    }
    fn pointer(&self) -> Option<(i32, i32)> {
        None
    }
    fn trusted(&self) -> bool {
        false
    }
    fn is_terminal(&self, _: &str) -> bool {
        false
    }
}
