//! Page context with nothing selected (spec 7.5), behind Platform::page. The searches and text
//! rules live here over a
//! small `Node` trait, so they are tested without Accessibility; `mac.rs` supplies the AX nodes.

use super::Bounds;
use std::collections::VecDeque;
use std::time::{Duration, Instant};

/// One element of an Accessibility tree, as the searches below need it. Each method is one or
/// two AX calls, so a search reads only what it uses.
pub trait Node: Sized {
    fn role(&self) -> Option<String>;
    fn children(&self) -> Vec<Self>;
    fn frame(&self) -> Option<Bounds> {
        None
    }
    fn value(&self) -> Option<String> {
        None
    }
}

/// Limits of one search: depth below the root, elements looked at, and a deadline.
pub struct Caps {
    pub depth: usize,
    pub nodes: usize,
    pub until: Instant,
}

impl Caps {
    pub fn new(depth: usize, nodes: usize, time: Duration) -> Caps {
        Caps { depth, nodes, until: Instant::now() + time }
    }
}

/// The focused window's web area when nothing focused sits inside it (review F7): Chrome's
/// address bar, or the window itself.
pub fn web_area_caps() -> Caps {
    Caps::new(14, 800, Duration::from_millis(300))
}

#[derive(Debug, PartialEq)]
pub enum Search<T> {
    Found(T),
    NotFound,
    /// The element or time cap ran out first: counts as not found, and says so.
    Capped,
}

/// What a search does with one element.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Step {
    Found,
    /// Look at its children too.
    Go,
    /// Don't look under it.
    Skip,
}

/// Breadth-first from `root` (included). `backwards` visits each element's children last first.
/// Children below `caps.depth` are not looked at; that is a bound, not a cap.
pub fn breadth_first<N: Node>(root: N, caps: &Caps, backwards: bool, mut look: impl FnMut(&N) -> Step) -> Search<N> {
    let mut queue = VecDeque::from([(root, 0usize)]);
    let mut seen = 0usize;
    while let Some((node, depth)) = queue.pop_front() {
        if seen >= caps.nodes || Instant::now() >= caps.until {
            return Search::Capped;
        }
        seen += 1;
        match look(&node) {
            Step::Found => return Search::Found(node),
            Step::Skip => continue,
            Step::Go => {}
        }
        if depth >= caps.depth {
            continue;
        }
        let mut kids = node.children();
        if backwards {
            kids.reverse();
        }
        queue.extend(kids.into_iter().map(|k| (k, depth + 1)));
    }
    Search::NotFound
}

/// Containers that never hold the page: the web area search doesn't look inside them.
const NOT_PAGE: &[&str] = &["AXToolbar", "AXMenuBar", "AXMenu", "AXMenuItem", "AXButton", "AXTextField", "AXStaticText", "AXImage"];

/// The first AXWebArea under `root`, breadth-first: the top page before any frame inside it.
pub fn find_web_area<N: Node>(root: N, caps: &Caps) -> Search<N> {
    breadth_first(root, caps, false, |n| match n.role().as_deref() {
        Some("AXWebArea") => Step::Found,
        Some(r) if NOT_PAGE.contains(&r) => Step::Skip,
        _ => Step::Go,
    })
}

/// Text of the visible page, joined in reading order: a new line when an element starts below
/// the last one, else a space.
#[derive(Default)]
pub struct Joiner {
    pub text: String,
    chars: usize,
    last_bottom: Option<f64>,
    pub full: bool,
    max: usize,
}

impl Joiner {
    pub fn new(max: usize) -> Joiner {
        Joiner { max, ..Default::default() }
    }

    /// Add one element's text. False once the cap is reached.
    pub fn push(&mut self, piece: &str, frame: Option<Bounds>) -> bool {
        if self.full {
            return false;
        }
        let piece = piece.split_whitespace().collect::<Vec<_>>().join(" ");
        if piece.is_empty() {
            return true;
        }
        if !self.text.is_empty() {
            if self.chars + 1 >= self.max {
                self.full = true;
                return false;
            }
            let new_line = matches!((self.last_bottom, frame), (Some(b), Some(f)) if f.y >= b - 2.0);
            self.text.push(if new_line { '\n' } else { ' ' });
            self.chars += 1;
        }
        if let Some(f) = frame {
            let bottom = f.y + f.h;
            self.last_bottom = Some(match self.last_bottom {
                Some(b) if f.y < b - 2.0 => b.max(bottom),
                _ => bottom,
            });
        }
        let n = piece.chars().count();
        let room = self.max - self.chars;
        if n > room {
            self.text.extend(piece.chars().take(room));
            self.chars = self.max;
            self.full = true;
            return false;
        }
        self.text.push_str(&piece);
        self.chars += n;
        true
    }
}

pub fn intersect(a: Bounds, b: Bounds) -> Option<Bounds> {
    let (x, y) = (a.x.max(b.x), a.y.max(b.y));
    let (r, btm) = ((a.x + a.w).min(b.x + b.w), (a.y + a.h).min(b.y + b.h));
    (r > x && btm > y).then_some(Bounds { x, y, w: r - x, h: btm - y })
}

/// Chrome gives an element scrolled out of view a frame clamped to the viewport's edge, 1 pt
/// tall or wide (live, Chrome on 2026-12-04), so such a sliver counts as off screen too.
fn off_screen(f: Bounds, view: Bounds) -> bool {
    f.w <= 1.0 || f.h <= 1.0 || intersect(f, view).is_none()
}

/// Roles whose text is page text; their children are not read again.
const TEXT_ROLES: &[&str] = &["AXStaticText"];
/// Roles with nothing to read under them.
const NO_TEXT: &[&str] = &["AXImage", "AXScrollBar", "AXMenu", "AXMenuBar", "AXToolbar"];

/// The visible static text under `root`, in document order, up to `max` characters: subtrees
/// whose frame is outside `view` are skipped. (text, cut at max, a cap stopped it early).
pub fn visible_text<N: Node>(root: N, view: Bounds, caps: &Caps, max: usize) -> (String, bool, bool) {
    let mut out = Joiner::new(max);
    let mut stack = vec![(root, 0usize)];
    let mut seen = 0usize;
    while let Some((node, depth)) = stack.pop() {
        if seen >= caps.nodes || Instant::now() >= caps.until {
            return (out.text, out.full, true);
        }
        seen += 1;
        let role = node.role().unwrap_or_default();
        if NO_TEXT.contains(&role.as_str()) {
            continue;
        }
        let frame = node.frame().filter(|f| f.w > 0.0 && f.h > 0.0);
        if frame.is_some_and(|f| off_screen(f, view)) {
            continue;
        }
        if TEXT_ROLES.contains(&role.as_str()) {
            if !out.push(&node.value().unwrap_or_default(), frame) {
                return (out.text, true, false);
            }
            continue;
        }
        if depth >= caps.depth {
            continue;
        }
        let kids = node.children();
        stack.extend(kids.into_iter().rev().map(|k| (k, depth + 1)));
    }
    (out.text, out.full, false)
}

/// Text cut to `max` characters, and whether it was cut.
pub fn cap_chars(text: &str, max: usize) -> (String, bool) {
    match text.char_indices().nth(max) {
        Some((i, _)) => (text[..i].to_string(), true),
        None => (text.to_string(), false),
    }
}

/// Page text as a page read returns it: trimmed, capped, and dropped when it looks like it holds a
/// secret (spec 7.5). (text, truncated, secret).
pub fn finish_text(raw: &str, cut: bool, max: usize) -> (Option<String>, bool, bool) {
    let tidy: Vec<String> = raw.lines().map(|l| l.split_whitespace().collect::<Vec<_>>().join(" ")).filter(|l| !l.is_empty()).collect();
    let (t, more) = cap_chars(&tidy.join("\n"), max);
    let t = t.trim_end().to_string();
    if t.is_empty() {
        return (None, false, false);
    }
    if crate::core::actions::has_secret(&t) {
        return (None, false, true);
    }
    (Some(t), cut || more, false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    #[derive(Clone)]
    struct T {
        role: &'static str,
        kids: Vec<T>,
        frame: Option<Bounds>,
        value: Option<&'static str>,
    }

    thread_local!(static READS: Cell<usize> = const { Cell::new(0) });

    impl Node for T {
        fn role(&self) -> Option<String> {
            READS.with(|r| r.set(r.get() + 1));
            Some(self.role.into())
        }
        fn children(&self) -> Vec<T> {
            self.kids.clone()
        }
        fn frame(&self) -> Option<Bounds> {
            self.frame
        }
        fn value(&self) -> Option<String> {
            self.value.map(String::from)
        }
    }

    fn t(role: &'static str, kids: Vec<T>) -> T {
        T { role, kids, frame: None, value: None }
    }
    fn txt(v: &'static str, y: f64) -> T {
        T { role: "AXStaticText", kids: vec![], frame: Some(b(0.0, y, 100.0, 16.0)), value: Some(v) }
    }
    fn b(x: f64, y: f64, w: f64, h: f64) -> Bounds {
        Bounds { x, y, w, h }
    }
    fn far() -> Caps {
        Caps::new(50, 100_000, Duration::from_secs(60))
    }

    #[test]
    fn web_area_found_breadth_first_past_the_toolbar() {
        let toolbar = t("AXToolbar", vec![t("AXWebArea", vec![])]);
        let page = t("AXGroup", vec![t("AXGroup", vec![t("AXWebArea", vec![t("AXWebArea", vec![])])])]);
        let win = t("AXWindow", vec![toolbar, page]);
        let Search::Found(n) = find_web_area(win, &far()) else { panic!("no web area") };
        assert_eq!(n.kids.len(), 1, "the outer web area, not the frame inside it");
        assert!(matches!(find_web_area(t("AXWindow", vec![t("AXGroup", vec![])]), &far()), Search::NotFound));
    }

    #[test]
    fn backwards_search_reaches_the_last_child_first() {
        // 1,000 page elements, then a button appended last.
        let mut kids: Vec<T> = (0..1000).map(|_| t("AXGroup", vec![t("AXStaticText", vec![])])).collect();
        kids.push(t("AXButton", vec![]));
        let web = t("AXWebArea", kids);
        READS.with(|r| r.set(0));
        let got = breadth_first(web.clone(), &Caps::new(6, 400, Duration::from_millis(50)), true, |n| if n.role().as_deref() == Some("AXButton") { Step::Found } else { Step::Go });
        assert!(matches!(got, Search::Found(_)));
        assert!(READS.with(|r| r.get()) <= 3);
        let fwd = breadth_first(web, &Caps::new(6, 400, Duration::from_millis(50)), false, |n| if n.role().as_deref() == Some("AXButton") { Step::Found } else { Step::Go });
        assert!(matches!(fwd, Search::Capped), "a forward search hits the 400 cap");
    }

    #[test]
    fn depth_bound_is_not_found_and_time_cap_is_capped() {
        let deep = t("AXWebArea", vec![t("AXGroup", vec![t("AXGroup", vec![t("AXButton", vec![])])])]);
        let caps = Caps::new(2, 400, Duration::from_secs(5));
        assert!(matches!(breadth_first(deep.clone(), &caps, true, |n| if n.role.eq("AXButton") { Step::Found } else { Step::Go }), Search::NotFound));
        let late = Caps { depth: 6, nodes: 400, until: Instant::now() };
        assert!(matches!(breadth_first(deep, &late, true, |_| Step::Go), Search::Capped));
    }

    #[test]
    fn visible_text_skips_off_screen_and_joins_lines() {
        let view = b(0.0, 0.0, 800.0, 600.0);
        let on = t("AXGroup", vec![txt("Hello", 10.0), txt("world", 10.0), txt("Next   line", 40.0)]);
        let off = T { role: "AXGroup", kids: vec![txt("hidden", 900.0)], frame: Some(b(0.0, 880.0, 800.0, 100.0)), value: None };
        let img = t("AXImage", vec![txt("alt", 50.0)]);
        // Chrome's clamp: scrolled out of view, 1 pt tall at the viewport's bottom edge.
        let clamped = T { role: "AXStaticText", kids: vec![], frame: Some(b(10.0, 599.0, 70.0, 1.0)), value: Some("clamped") };
        let root = t("AXWebArea", vec![on, off, img, clamped, txt("below", 700.0)]);
        let (s, cut, capped) = visible_text(root, view, &far(), 8000);
        assert_eq!(s, "Hello world\nNext line");
        assert!(!cut && !capped);
    }

    #[test]
    fn visible_text_stops_at_the_cap() {
        let kids = (0..50).map(|i| txt("abcdefghij", i as f64 * 20.0)).collect();
        let (s, cut, _) = visible_text(t("AXWebArea", kids), b(0.0, 0.0, 800.0, 2000.0), &far(), 25);
        assert_eq!(s.chars().count(), 25);
        assert!(cut);
        let late = Caps { depth: 6, nodes: 10, until: Instant::now() + Duration::from_secs(5) };
        let kids = (0..50).map(|i| txt("x", i as f64 * 20.0)).collect();
        let (_, _, capped) = visible_text(t("AXWebArea", kids), b(0.0, 0.0, 800.0, 2000.0), &late, 8000);
        assert!(capped);
    }

    #[test]
    fn joiner_counts_characters_not_bytes() {
        let mut j = Joiner::new(5);
        assert!(j.push("你好", None));
        assert!(!j.push("世界世界", None));
        assert_eq!(j.text, "你好 世界");
        assert!(j.full);
    }

    #[test]
    fn finish_caps_trims_and_drops_secrets() {
        assert_eq!(finish_text("  hi  ", false, 10), (Some("hi".into()), false, false));
        assert_eq!(finish_text("abcdef", false, 3), (Some("abc".into()), true, false));
        assert_eq!(finish_text("   ", false, 10), (None, false, false));
        assert_eq!(finish_text("a \t b\n\n\n  c  \n", false, 100), (Some("a b\nc".into()), false, false));
        let (t, _, secret) = finish_text("key AKIAIOSFODNN7EXAMPLE here", false, 8000);
        assert_eq!((t, secret), (None, true));
    }
}
