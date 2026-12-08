//! Typing-suggestion counts: a rolling 7 days on this Mac for one line in Settings. They never
//! leave the Mac. Only an Event and a number come in, so no text, app, site or field can reach
//! this file; completions.rs calls `record` and nothing else here.

use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Event {
    /// Grey text appeared.
    Shown,
    /// The first accept of a shown suggestion (so "taken" counts suggestions, not keys).
    Taken,
    /// Tab took one word.
    TabWord,
    /// A quick double Tab took the rest (or one Tab took all of a one-word suggestion).
    TabPhrase,
    /// ⌘→ took one word.
    CmdWord,
    /// Typing something else hid it.
    TypedThrough,
    /// Esc.
    Dismissed,
    /// A Tab that would have reached the app as a tab character right after an accept, held back.
    StrayTab,
    /// Characters written by accepts minus the keys pressed for them (n).
    KeysSaved,
    /// Milliseconds from the start of the typing pause to the grey text (n).
    GreyMs,
    ModelCall,
    CacheHit,
}

const COUNTS: [Event; 11] = [
    Event::Shown, Event::Taken, Event::TabWord, Event::TabPhrase, Event::CmdWord, Event::TypedThrough, Event::Dismissed, Event::StrayTab,
    Event::KeysSaved, Event::ModelCall, Event::CacheHit,
];

fn name(e: Event) -> &'static str {
    match e {
        Event::Shown => "shown",
        Event::Taken => "taken",
        Event::TabWord => "tabWord",
        Event::TabPhrase => "tabPhrase",
        Event::CmdWord => "cmdWord",
        Event::TypedThrough => "typedThrough",
        Event::Dismissed => "dismissed",
        Event::StrayTab => "strayTab",
        Event::KeysSaved => "keysSaved",
        Event::GreyMs => "greyMs",
        Event::ModelCall => "modelCalls",
        Event::CacheHit => "cacheHits",
    }
}

/// Grey-text times in 100 ms buckets, the last one for 3 s and over.
const BUCKETS: usize = 31;
const DAYS: i64 = 7;
const SAVE_EVERY: Duration = Duration::from_secs(30);

#[derive(Default, Clone, Debug, PartialEq)]
pub struct Day {
    counts: BTreeMap<&'static str, u64>,
    grey: Vec<u64>,
}

#[derive(Default, Debug)]
pub struct Week {
    days: BTreeMap<i64, Day>,
}

impl Week {
    pub fn add(&mut self, day: i64, e: Event, n: u64) {
        self.days.retain(|d, _| day - d < DAYS);
        let d = self.days.entry(day).or_default();
        if e == Event::GreyMs {
            d.grey.resize(BUCKETS, 0);
            d.grey[((n / 100) as usize).min(BUCKETS - 1)] += 1;
        } else {
            *d.counts.entry(name(e)).or_insert(0) += n;
        }
    }

    fn sum(&self, today: i64, e: Event) -> u64 {
        self.days.iter().filter(|(d, _)| today - **d < DAYS).map(|(_, x)| x.counts.get(name(e)).copied().unwrap_or(0)).sum()
    }

    /// The last 7 days: counts, the share of shown suggestions taken, and the median grey time.
    pub fn summary(&self, today: i64) -> Value {
        let mut grey = vec![0u64; BUCKETS];
        for (_, d) in self.days.iter().filter(|(d, _)| today - **d < DAYS) {
            for (i, n) in d.grey.iter().enumerate() {
                grey[i] += n;
            }
        }
        let total: u64 = grey.iter().sum();
        let median_ms = (total > 0).then(|| {
            let mut seen = 0;
            let i = grey.iter().position(|n| {
                seen += n;
                seen * 2 >= total
            });
            i.unwrap_or(0) as u64 * 100 + 50
        });
        let mut o = serde_json::Map::new();
        for e in COUNTS {
            o.insert(name(e).into(), json!(self.sum(today, e)));
        }
        let shown = self.sum(today, Event::Shown);
        o.insert("takenPct".into(), json!(if shown > 0 { (100 * self.sum(today, Event::Taken) / shown) as i64 } else { -1 }));
        o.insert("greyMedianMs".into(), json!(median_ms));
        Value::Object(o)
    }

    fn to_json(&self) -> Value {
        let days: serde_json::Map<String, Value> = self.days.iter().map(|(d, x)| (d.to_string(), json!({"counts": x.counts, "grey": x.grey}))).collect();
        json!({"days": days})
    }

    fn from_json(v: &Value) -> Week {
        let mut w = Week::default();
        for (d, x) in v["days"].as_object().into_iter().flatten() {
            let Ok(d) = d.parse::<i64>() else { continue };
            let mut day = Day::default();
            for e in COUNTS {
                if let Some(n) = x["counts"][name(e)].as_u64() {
                    day.counts.insert(name(e), n);
                }
            }
            day.grey = x["grey"].as_array().into_iter().flatten().filter_map(Value::as_u64).take(BUCKETS).collect();
            w.days.insert(d, day);
        }
        w
    }
}

struct Store {
    week: Week,
    path: Option<PathBuf>,
    loaded: bool,
    saved: Option<Instant>,
    dirty: bool,
}

static STORE: Mutex<Store> = Mutex::new(Store { week: Week { days: BTreeMap::new() }, path: None, loaded: false, saved: None, dirty: false });

fn lock() -> std::sync::MutexGuard<'static, Store> {
    STORE.lock().unwrap_or_else(|e| e.into_inner())
}

fn today() -> i64 {
    (SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs()) / 86_400) as i64
}

fn path() -> PathBuf {
    super::settings::default_path().with_file_name("typing-stats.json")
}

fn load(s: &mut Store) {
    if s.loaded {
        return;
    }
    s.loaded = true;
    let p = s.path.clone().unwrap_or_else(path);
    let v: Value = std::fs::read_to_string(&p).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default();
    s.week = Week::from_json(&v);
    s.path = Some(p);
}

fn save(s: &mut Store) {
    let Some(p) = s.path.clone() else { return };
    let tmp = p.with_extension("json.tmp");
    if super::store::write_private(&tmp, s.week.to_json().to_string().as_bytes()).is_ok() {
        let _ = std::fs::rename(&tmp, &p);
    }
    s.saved = Some(Instant::now());
    s.dirty = false;
}

/// Counts `n` of `e`. The only way typing suggestions report anything.
pub fn record(e: Event, n: u64) {
    let mut s = lock();
    load(&mut s);
    s.week.add(today(), e, n);
    s.dirty = true;
    if s.saved.is_none_or(|t| t.elapsed() >= SAVE_EVERY) {
        save(&mut s);
    }
}

/// For Settings: the last 7 days (numbers only).
pub fn summary() -> Value {
    let mut s = lock();
    load(&mut s);
    if s.dirty {
        save(&mut s);
    }
    s.week.summary(today())
}

#[cfg(test)]
pub fn use_path(p: &std::path::Path) {
    let mut s = lock();
    *s = Store { week: Week::default(), path: Some(p.to_path_buf()), loaded: false, saved: None, dirty: false };
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn seven_days_roll_and_the_summary_is_numbers_only() {
        let mut w = Week::default();
        w.add(100, Event::Shown, 10);
        w.add(100, Event::Taken, 4);
        w.add(100, Event::KeysSaved, 120);
        for ms in [450, 620, 640, 900] {
            w.add(100, Event::GreyMs, ms);
        }
        w.add(106, Event::Shown, 2);
        let s = w.summary(106);
        assert_eq!((s["shown"].as_u64(), s["keysSaved"].as_u64(), s["takenPct"].as_i64(), s["greyMedianMs"].as_u64()), (Some(12), Some(120), Some(33), Some(650)));
        w.add(107, Event::Shown, 1);
        let s = w.summary(107);
        assert_eq!(s["shown"].as_u64(), Some(3), "day 100 has rolled out of the 7 days");
        assert!(s.as_object().unwrap().values().all(|v| v.is_number() || v.is_null()), "{s}");
    }

    #[test]
    fn counts_survive_a_restart_on_this_mac() {
        let p = std::env::temp_dir().join(format!("typist-typing-stats-{}.json", std::process::id()));
        let _ = std::fs::remove_file(&p);
        use_path(&p);
        record(Event::Shown, 1);
        record(Event::KeysSaved, 9);
        assert_eq!(summary()["keysSaved"].as_u64(), Some(9));
        use_path(&p);
        assert_eq!(summary()["shown"].as_u64(), Some(1), "read back from typing-stats.json");
        let text = std::fs::read_to_string(&p).unwrap();
        let v: Value = serde_json::from_str(&text).unwrap();
        for (_, d) in v["days"].as_object().unwrap() {
            let keys: Vec<&String> = d["counts"].as_object().unwrap().keys().collect();
            assert!(keys.iter().all(|k| COUNTS.iter().any(|e| name(*e) == k.as_str())), "{text}");
        }
        let _ = std::fs::remove_file(&p);
    }
}
