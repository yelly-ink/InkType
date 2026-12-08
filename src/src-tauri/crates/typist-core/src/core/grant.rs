//! Where each macOS permission Typist needs stands, from polls of the system's own answer.
//! The setup window, the menu-bar icon and the "lost it" re-show all read this one tracker, so they
//! can't disagree. It never changes a permission: only the person can, in System Settings.

use serde::Serialize;

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    /// Read the selection and write the answer back. Asked at first launch.
    Accessibility,
    /// Read text from a rectangle on screen. Asked on the first rectangle selection only.
    Screen,
}

impl Kind {
    pub fn parse(s: &str) -> Option<Kind> {
        match s {
            "accessibility" => Some(Kind::Accessibility),
            "screen" => Some(Kind::Screen),
            _ => None,
        }
    }

    pub fn id(self) -> &'static str {
        match self {
            Kind::Accessibility => "accessibility",
            Kind::Screen => "screen",
        }
    }

    /// The exact Privacy & Security pane. macOS 13-26 open these anchors directly.
    // shortcut: macOS 27.3 splits Accessibility into two panes; check the anchor there before M4.
    pub fn pane(self) -> &'static str {
        match self {
            Kind::Accessibility => "x-apple.systempreferences:com.apple.preference.security?Privacy_Accessibility",
            Kind::Screen => "x-apple.systempreferences:com.apple.preference.security?Privacy_ScreenCapture",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Phase {
    /// Not granted, and the person hasn't pressed the button yet.
    Missing,
    /// The button was pressed; polling for the switch.
    Waiting,
    /// Still not granted well after the button: an old entry after a re-sign, or a grant macOS
    /// reports only after a relaunch. The window offers remove-and-add and Restart.
    Stuck,
    /// It was granted while Typist ran, then turned off.
    Lost,
    Ready,
}

/// Seconds of waiting before the window offers the stuck-entry fix and Restart.
pub const STUCK_AFTER_S: f64 = 20.0;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Change {
    /// Off before, on now: tell the window to say Ready.
    Granted,
    /// On before, off now: show the window again.
    Lost,
}

#[derive(Clone, Debug, Default)]
pub struct Tracker {
    granted: Option<bool>,
    asked_at: Option<f64>,
    lost: bool,
}

impl Tracker {
    /// One poll. The first poll only sets the baseline: a grant present at launch is no news.
    pub fn observe(&mut self, granted: bool) -> Option<Change> {
        let before = self.granted.replace(granted);
        match (before, granted) {
            (Some(false), true) => {
                self.asked_at = None;
                self.lost = false;
                Some(Change::Granted)
            }
            (Some(true), false) => {
                self.lost = true;
                Some(Change::Lost)
            }
            _ => None,
        }
    }

    pub fn ask(&mut self, now: f64) {
        self.asked_at = Some(now);
    }

    pub fn granted(&self) -> bool {
        self.granted == Some(true)
    }

    pub fn phase(&self, now: f64) -> Phase {
        if self.granted() {
            return Phase::Ready;
        }
        match self.asked_at {
            Some(t) if now - t >= STUCK_AFTER_S => Phase::Stuck,
            Some(_) => Phase::Waiting,
            None if self.lost => Phase::Lost,
            None => Phase::Missing,
        }
    }
}

/// What the menu-bar icon says for the Accessibility state.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct TrayView {
    pub badge: bool,
    pub tooltip: &'static str,
    /// The first menu row while the grant is missing.
    pub item: Option<&'static str>,
}

pub fn tray(accessibility_granted: bool, paused: bool) -> TrayView {
    match (accessibility_granted, paused) {
        (false, _) => TrayView { badge: true, tooltip: "Typist needs Accessibility", item: Some("Turn On Accessibility…") },
        (true, true) => TrayView { badge: false, tooltip: "Typist (paused)", item: None },
        (true, false) => TrayView { badge: false, tooltip: "Typist", item: None },
    }
}

/// Paints the "needs permission" dot into the top-right of a square RGBA icon: an orange disc
/// with a white ring, so it reads on light and dark menu bars.
pub fn badge(rgba: &mut [u8], w: u32, h: u32) {
    let (w, h) = (w as i64, h as i64);
    if w <= 0 || h <= 0 || rgba.len() < (w * h * 4) as usize {
        return;
    }
    let r = (w.min(h) as f64) * 0.22;
    let ring = r * 0.22;
    let (cx, cy) = (w as f64 - r - 1.0, r + 1.0);
    for y in 0..h {
        for x in 0..w {
            let d = ((x as f64 + 0.5 - cx).powi(2) + (y as f64 + 0.5 - cy).powi(2)).sqrt();
            if d > r {
                continue;
            }
            let i = ((y * w + x) * 4) as usize;
            let c: [u8; 3] = if d > r - ring { [255, 255, 255] } else { [255, 149, 0] };
            rgba[i..i + 3].copy_from_slice(&c);
            rgba[i + 3] = 255;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_grant_present_at_launch_is_no_news() {
        let mut t = Tracker::default();
        assert_eq!(t.observe(true), None);
        assert_eq!(t.phase(0.0), Phase::Ready);
        assert_eq!(t.observe(true), None);
    }

    #[test]
    fn missing_then_asked_then_waiting_then_stuck() {
        let mut t = Tracker::default();
        assert_eq!(t.observe(false), None);
        assert_eq!(t.phase(0.0), Phase::Missing);
        t.ask(10.0);
        assert_eq!(t.phase(10.0), Phase::Waiting);
        assert_eq!(t.phase(10.0 + STUCK_AFTER_S - 0.1), Phase::Waiting);
        assert_eq!(t.phase(10.0 + STUCK_AFTER_S), Phase::Stuck);
    }

    #[test]
    fn the_switch_turning_on_is_seen_live() {
        let mut t = Tracker::default();
        t.observe(false);
        t.ask(0.0);
        assert_eq!(t.observe(false), None);
        assert_eq!(t.observe(true), Some(Change::Granted));
        assert_eq!(t.phase(100.0), Phase::Ready);
        assert_eq!(t.observe(true), None, "reported once");
    }

    #[test]
    fn losing_the_grant_reports_once_and_reads_lost_until_asked() {
        let mut t = Tracker::default();
        t.observe(true);
        assert_eq!(t.observe(false), Some(Change::Lost));
        assert_eq!(t.observe(false), None);
        assert_eq!(t.phase(0.0), Phase::Lost);
        t.ask(1.0);
        assert_eq!(t.phase(2.0), Phase::Waiting);
        assert_eq!(t.observe(true), Some(Change::Granted));
        assert_eq!(t.phase(3.0), Phase::Ready);
        // A second loss reads Lost again, not a stale Waiting.
        assert_eq!(t.observe(false), Some(Change::Lost));
        assert_eq!(t.phase(4.0), Phase::Lost);
    }

    #[test]
    fn kinds_round_trip_and_open_their_own_pane() {
        for k in [Kind::Accessibility, Kind::Screen] {
            assert_eq!(Kind::parse(k.id()), Some(k));
        }
        assert_eq!(Kind::parse("camera"), None);
        assert!(Kind::Accessibility.pane().ends_with("?Privacy_Accessibility"));
        assert!(Kind::Screen.pane().ends_with("?Privacy_ScreenCapture"));
    }

    #[test]
    fn tray_says_what_is_missing() {
        let need = tray(false, false);
        assert!(need.badge);
        assert_eq!(need.item, Some("Turn On Accessibility…"));
        assert_eq!(tray(false, true), need, "the missing grant outranks paused");
        assert_eq!(tray(true, false), TrayView { badge: false, tooltip: "Typist", item: None });
        assert_eq!(tray(true, true).tooltip, "Typist (paused)");
    }

    #[test]
    fn badge_paints_only_the_top_right_corner() {
        let (w, h) = (32u32, 32u32);
        let mut px = vec![0u8; (w * h * 4) as usize];
        badge(&mut px, w, h);
        let at = |x: u32, y: u32| &px[((y * w + x) * 4) as usize..((y * w + x) * 4 + 4) as usize];
        assert_eq!(at(0, 31), &[0, 0, 0, 0], "bottom-left untouched");
        assert_eq!(at(4, 4), &[0, 0, 0, 0], "top-left untouched");
        let r = (32.0 * 0.22) as u32;
        assert_eq!(at(31 - r, r + 1), &[255, 149, 0, 255], "orange centre");
        // A short buffer is ignored rather than indexed past its end.
        let mut short = vec![0u8; 8];
        badge(&mut short, w, h);
        assert_eq!(short, vec![0u8; 8]);
    }
}
