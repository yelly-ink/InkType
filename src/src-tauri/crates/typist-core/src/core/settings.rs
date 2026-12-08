//! Typist preferences in `settings.json`, in the Typist data folder. No text is ever stored here,
//! and no secret either: the Chat API key lives in the login Keychain (chat_api.rs).
//!
//! Every setting is one `registry!` entry: its stored key, type and check, default and flags. The
//! entry generates the `Settings` field, validation and the UI schema. A value resolves default,
//! then what the person set.
//!
//! settings.json v1: `{"version": 1, "minReader": 1, "writtenBy": .., "settings": {key: value}}`.
//! Only values someone set are stored, so a better default later reaches everyone who never
//! changed it. Keys this build doesn't know stay on disk, unread.

use super::store::{self, Doc, Spec, Unreadable};
use serde_json::{json, Map, Value};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

pub const MAX_SELECTION_LIMIT: i64 = 12000;

#[derive(Debug, Clone, Copy)]
pub enum Kind {
    Bool,
    Int(i64, i64),
    Choice(&'static [&'static str]),
    Text(fn(&str) -> bool),
}

impl Kind {
    pub fn ok(&self, v: &Value) -> bool {
        match self {
            Kind::Bool => v.is_boolean(),
            // A bool or a float does not count.
            Kind::Int(lo, hi) => v.as_i64().is_some_and(|n| (*lo..=*hi).contains(&n)),
            Kind::Choice(c) => v.as_str().is_some_and(|s| c.contains(&s)),
            Kind::Text(f) => v.as_str().is_some_and(f),
        }
    }

    fn problem(&self, key: &str) -> String {
        match self {
            Kind::Bool => format!("{key} must be true or false"),
            Kind::Int(lo, hi) => format!("{key} must be a whole number from {lo} to {hi}"),
            Kind::Choice(c) => format!("{key} must be one of: {}", c.join(", ")),
            Kind::Text(_) => format!("{key} has a value Typist can't use"),
        }
    }
}

/// Goes into a settings export.
pub const SHARE: u16 = 4;
/// Turning it on, or picking a choice outside LOCAL_CHOICES, sends data off this Mac.
pub const OFF_MAC: u16 = 64;

/// For OFF_MAC choice settings: the values that keep text on this Mac.
pub const LOCAL_CHOICES: &[&str] = &["auto", "apple", "ollama"];

/// The Settings section every entry shows in.
pub const SECTION: &str = "typist";

#[derive(Debug, Clone, Copy)]
pub struct Entry {
    pub key: &'static str,
    pub kind: Kind,
    pub flags: u16,
}

impl Entry {
    pub fn has(&self, flag: u16) -> bool {
        self.flags & flag != 0
    }
}

pub trait Val: Sized {
    fn take(v: &Value) -> Option<Self>;
    fn json(&self) -> Value;
}
impl Val for bool {
    fn take(v: &Value) -> Option<Self> {
        v.as_bool()
    }
    fn json(&self) -> Value {
        Value::Bool(*self)
    }
}
impl Val for i64 {
    fn take(v: &Value) -> Option<Self> {
        v.as_i64()
    }
    fn json(&self) -> Value {
        Value::from(*self)
    }
}
impl Val for String {
    fn take(v: &Value) -> Option<Self> {
        v.as_str().map(String::from)
    }
    fn json(&self) -> Value {
        Value::from(self.as_str())
    }
}

/// The saved value of `key`, when it passes the entry's check.
fn pick<'a>(reg: &[Entry], key: &str, set: &'a Map<String, Value>) -> Option<&'a Value> {
    let e = reg.iter().find(|e| e.key == key)?;
    set.get(key).filter(|v| e.kind.ok(v))
}

macro_rules! registry {
    ($name:ident, $reg:ident; $( $field:ident : $ty:ty = $default:expr => $key:literal, $kind:expr, $flags:expr; )*) => {
        #[derive(Debug, Clone, PartialEq)]
        pub struct $name { $(pub $field: $ty,)* }

        impl Default for $name {
            fn default() -> Self { $name { $($field: ($default).into(),)* } }
        }

        pub static $reg: &[Entry] = &[ $(Entry { key: $key, kind: $kind, flags: $flags },)* ];

        impl $name {
            fn resolve(set: &Map<String, Value>) -> $name {
                let mut s = $name::default();
                $( if let Some(x) = pick($reg, $key, set).and_then(<$ty as Val>::take) { s.$field = x; } )*
                s
            }

            pub fn get(&self, key: &str) -> Option<Value> {
                match key { $($key => Some(Val::json(&self.$field)),)* _ => None }
            }

            /// Every key with its value, in registry order.
            pub fn to_value(&self) -> Value {
                let mut m = Map::new();
                $( m.insert($key.into(), Val::json(&self.$field)); )*
                Value::Object(m)
            }
        }
    };
}

/// typing.writeIn: "same", or a BCP 47 language Apple's Translation translates into.
pub const WRITE_IN: &[&str] = &["same", "en", "zh-Hans", "zh-Hant", "ja", "ko", "es", "fr", "de", "it", "pt", "ru", "hi", "vi"];

fn ollama_ok(m: &str) -> bool {
    m.len() <= 100 && m.chars().all(|c| c.is_ascii_alphanumeric() || "._:/-".contains(c))
}

registry! { Settings, REGISTRY;
    typing_enabled: bool = true             => "typing.enabled",     Kind::Bool, 0;
    // Where Typist stays out (core/typing_apps.rs); everywhere else it works.
    typing_off: String = ""                 => "typing.off",         Kind::Text(super::typing_apps::apps_ok), SHARE;
    typing_pause_ms: i64 = 550              => "typing.pauseMs",     Kind::Int(150, 2000), SHARE;
    // "auto": Apple's model when ready, else Ollama (completions::allowed). "chatapi" is the only
    // choice that sends typing off this Mac, and only once the person picks it.
    typing_with: String = "auto"            => "typing.with",        Kind::Choice(&["auto", "apple", "ollama", "chatapi"]), OFF_MAC;
    typing_model: String = "qwen2.5:1.5b"   => "typing.ollamaModel", Kind::Text(ollama_ok), SHARE;
    // The person's own OpenAI-compatible endpoint and model (core/chat_api.rs); nothing by default.
    // Not shared: an imported setup must not point someone's typing at another endpoint.
    chat_api_url: String = ""               => "typing.chatApiUrl",  Kind::Text(super::chat_api::url_ok), OFF_MAC;
    chat_api_model: String = ""             => "typing.chatApiModel", Kind::Text(super::chat_api::model_ok), 0;
    // Typist's two halves (layout A): Backward fixes what was just typed, on by default; Forward
    // is the grey next words, off by default (the owner's pick).
    typing_backward: bool = true            => "typing.backward",    Kind::Bool, 0;
    typing_forward: bool = false            => "typing.forward",     Kind::Bool, 0;
    // "spaces": two spaces after a sentence, three for a paragraph, plus ;; / ;;; while macOS turns
    // two spaces into ". " (typist-engine rewrite::trigger::active). "marks": ;; / ;;; only.
    typing_trigger: String = "spaces"       => "typing.trigger",     Kind::Choice(&["spaces", "marks"]), SHARE;
    // "same", or the language Backward translates its fix into with Apple's Translation.
    typing_write_in: String = "same"        => "typing.writeIn",     Kind::Choice(WRITE_IN), SHARE;
}

pub static SPEC: Spec = Spec { current: 1, min_reader: 1, cap: 64 * 1024, migrations: &[store::no_body_change], unreadable: Unreadable::Defaults };

pub fn entry(key: &str) -> Option<&'static Entry> {
    REGISTRY.iter().find(|e| e.key == key)
}

// -- the file, cached --------------------------------------------------------------------------

type Stamp = Option<(std::time::SystemTime, u64)>;

static LOCK: Mutex<()> = Mutex::new(());
static CACHE: Mutex<Option<HashMap<PathBuf, (Stamp, Doc)>>> = Mutex::new(None);
/// What the last open recovered from, per file, until the person dismisses the notice.
static RECOVERED: Mutex<Option<HashMap<PathBuf, Value>>> = Mutex::new(None);

fn stamp(path: &Path) -> Stamp {
    std::fs::metadata(path).ok().map(|m| (m.modified().unwrap_or(std::time::UNIX_EPOCH), m.len()))
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn fresh(path: &Path) -> Doc {
    let doc = store::open(path, &SPEC);
    if let Some(r) = &doc.recovery {
        let v = json!({"from": r.from, "backupAt": r.backup_at, "quarantined": r.quarantined.as_ref().map(|p| p.to_string_lossy().to_string())});
        lock(&RECOVERED).get_or_insert_with(HashMap::new).insert(path.to_path_buf(), v);
    }
    doc
}

/// The parsed file, re-read only when its modified time or size changed.
fn doc(path: &Path) -> Doc {
    let now = stamp(path);
    if let Some((s, d)) = lock(&CACHE).as_ref().and_then(|c| c.get(path)) {
        if *s == now && now.is_some() {
            return d.clone();
        }
    }
    let _g = lock(&LOCK);
    let d = fresh(path);
    lock(&CACHE).get_or_insert_with(HashMap::new).insert(path.to_path_buf(), (stamp(path), d.clone()));
    d
}

fn obj<'a>(doc: &'a Doc, key: &str) -> Option<&'a Map<String, Value>> {
    doc.body.get(key).and_then(Value::as_object)
}

fn obj_mut<'a>(doc: &'a mut Doc, key: &str) -> &'a mut Map<String, Value> {
    if !doc.body.get(key).is_some_and(Value::is_object) {
        doc.body.insert(key.into(), json!({}));
    }
    doc.body.get_mut(key).and_then(Value::as_object_mut).expect("just made an object")
}

fn resolve(doc: &Doc) -> Settings {
    let empty = Map::new();
    Settings::resolve(obj(doc, "settings").unwrap_or(&empty))
}

/// Defaults, then what the person set.
pub fn load(path: &Path) -> Settings {
    resolve(&doc(path))
}

/// A settings file's modified time and length, looked at no more than once per `every`, so a
/// watcher parses the file only when it changed.
pub struct Changes {
    stamp: Option<(std::time::SystemTime, u64)>,
    every: std::time::Duration,
    looked: std::time::Instant,
}

impl Changes {
    pub fn new(path: &Path, every: std::time::Duration, now: std::time::Instant) -> Self {
        Changes { stamp: Self::stamp(path), every, looked: now }
    }

    fn stamp(path: &Path) -> Option<(std::time::SystemTime, u64)> {
        std::fs::metadata(path).ok().and_then(|m| Some((m.modified().ok()?, m.len())))
    }

    /// True when the file changed since the last look.
    pub fn changed(&mut self, path: &Path, now: std::time::Instant) -> bool {
        if now.saturating_duration_since(self.looked) < self.every {
            return false;
        }
        self.looked = now;
        let stamp = Self::stamp(path);
        if stamp == self.stamp {
            return false;
        }
        self.stamp = stamp;
        true
    }
}

/// The model the person picked for typing suggestions, if they picked one (the default is not a
/// pick). A saved value this build can't use, such as a route an older build offered, counts as a
/// pick of Auto: Apple's model, then Ollama, and never the Chat API.
pub fn typing_pick(path: &Path) -> Option<String> {
    let d = doc(path);
    let v = obj(&d, "settings")?.get("typing.with")?;
    let ok = entry("typing.with").is_some_and(|e| e.kind.ok(v));
    Some(if ok { v.as_str()?.to_string() } else { "auto".into() })
}

fn read_only_message(doc: &Doc) -> String {
    let by = if doc.written_by.is_empty() { String::new() } else { format!(" ({})", doc.written_by) };
    if doc.version > SPEC.current {
        format!("These settings were saved by a newer Typist{by}. Changes here won't be saved until you update.")
    } else {
        "The settings file can't be read, so changes aren't saved.".into()
    }
}

/// Write under the lock, from a fresh read, then refresh the cache.
fn write<R>(path: &Path, f: impl FnOnce(&mut Doc) -> Result<R, String>) -> Result<R, String> {
    let _g = lock(&LOCK);
    let mut d = fresh(path);
    if d.read_only {
        return Err(read_only_message(&d));
    }
    let out = f(&mut d)?;
    store::save(path, &SPEC, &d).map_err(|e| format!("Couldn't save settings: {e}"))?;
    lock(&CACHE).get_or_insert_with(HashMap::new).insert(path.to_path_buf(), (stamp(path), d));
    Ok(out)
}

/// The problem with one change, or None when it can be saved. `null` means back to the default.
fn check(key: &str, value: &Value) -> Option<String> {
    let Some(e) = entry(key) else { return Some(format!("{key} is not a Typist setting")) };
    (!value.is_null() && !e.kind.ok(value)).then(|| e.kind.problem(key))
}

/// Set global values (`null` clears one back to its default). All or nothing: one bad value saves
/// none. Returns the previous stored values (`null` for not set), which undo sets back.
pub fn update(path: &Path, changes: &Map<String, Value>) -> Result<Value, String> {
    if let Some(p) = changes.iter().find_map(|(k, v)| check(k, v)) {
        return Err(p);
    }
    write(path, |d| {
        let set = obj_mut(d, "settings");
        let mut prev = Map::new();
        for (k, v) in changes {
            prev.insert(k.clone(), set.get(k).cloned().unwrap_or(Value::Null));
            if v.is_null() {
                set.remove(k);
            } else {
                set.insert(k.clone(), v.clone());
            }
        }
        Ok(Value::Object(prev))
    })
}

/// What Settings shows: every effective value, which ones were set, and whether the file can be
/// saved or was recovered.
pub fn view(path: &Path) -> Value {
    let d = doc(path);
    let set = obj(&d, "settings");
    let changed: Vec<&str> = REGISTRY.iter().filter(|e| set.and_then(|s| s.get(e.key)).is_some_and(|v| e.kind.ok(v))).map(|e| e.key).collect();
    let recovery = lock(&RECOVERED).as_ref().and_then(|r| r.get(path).cloned()).unwrap_or(Value::Null);
    json!({
        "values": resolve(&d).to_value(),
        "changed": changed,
        "readOnly": d.read_only.then(|| read_only_message(&d)),
        "recovery": recovery,
    })
}

pub fn dismiss_recovery(path: &Path) {
    if let Some(r) = lock(&RECOVERED).as_mut() {
        r.remove(path);
    }
}

/// For the UI: one row per entry.
pub fn schema() -> Value {
    let d = Settings::default();
    Value::Array(
        REGISTRY
            .iter()
            .map(|e| {
                let mut row = json!({"key": e.key, "section": SECTION, "default": d.get(e.key), "shareable": e.has(SHARE), "offMac": e.has(OFF_MAC)});
                match e.kind {
                    Kind::Bool => row["type"] = json!("bool"),
                    Kind::Int(lo, hi) => {
                        row["type"] = json!("int");
                        row["min"] = json!(lo);
                        row["max"] = json!(hi);
                    }
                    Kind::Choice(c) => {
                        row["type"] = json!("choice");
                        row["choices"] = json!(c);
                    }
                    Kind::Text(_) => row["type"] = json!("text"),
                }
                row
            })
            .collect(),
    )
}

/// The bundle id `scripts/dev-app.sh` gives Typist Dev, the test copy.
pub const DEV_BUNDLE_ID: &str = "ink.yelly.typist.dev";

/// The data folder's name for a build with *bundle_id*. Typist Dev keeps its own folder, so a
/// test copy never reads, migrates or locks (minReader) the installed app's files.
pub fn data_folder_name(bundle_id: Option<&str>) -> &'static str {
    if bundle_id == Some(DEV_BUNDLE_ID) { "TypistDev" } else { "Typist" }
}

/// The `.app` bundle an executable runs from (`X.app/Contents/MacOS/exe`).
fn bundle_of(exe: &Path) -> Option<&Path> {
    let macos = exe.parent()?;
    let contents = macos.parent()?;
    let app = contents.parent()?;
    let ok = macos.file_name()? == "MacOS" && contents.file_name()? == "Contents" && app.extension().is_some_and(|e| e == "app");
    ok.then_some(app)
}

/// CFBundleIdentifier of the .app this process runs from, read once; None outside a bundle
/// (cargo run, tests).
fn running_bundle_id() -> Option<&'static str> {
    static ID: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();
    ID.get_or_init(|| {
        let exe = std::env::current_exe().ok()?;
        let app = bundle_of(&exe)?;
        let info = plist::Value::from_file(app.join("Contents").join("Info.plist")).ok()?;
        info.as_dictionary()?.get("CFBundleIdentifier")?.as_string().map(String::from)
    })
    .as_deref()
}

/// The data folder for a build with *bundle_id*: Application Support (Mac), XDG config
/// (other). Not Tauri's app_data_dir(): testers' files already live here.
pub fn data_dir(home: &Path, bundle_id: Option<&str>) -> PathBuf {
    let name = data_folder_name(bundle_id);
    #[cfg(target_os = "macos")]
    let base = home.join("Library").join("Application Support");
    #[cfg(not(target_os = "macos"))]
    let base = std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from).unwrap_or_else(|| home.join(".config"));
    base.join(name)
}

/// `settings.json` in this build's data folder; every other data file sits beside it.
pub fn default_path() -> PathBuf {
    // Dev builds only: live tests run against a temp folder, never the person's own settings.
    if cfg!(debug_assertions) {
        if let Some(dir) = std::env::var_os("TYPIST_DATA_DIR") {
            return PathBuf::from(dir).join("settings.json");
        }
    }
    data_dir(&super::home_dir(), running_bundle_id()).join("settings.json")
}

pub use store::{create_private_dir, write_private};

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(name: &str) -> PathBuf {
        store::tests::tmp_dir(&format!("settings-{name}")).join("settings.json")
    }

    fn map(v: Value) -> Map<String, Value> {
        v.as_object().unwrap().clone()
    }

    fn file(path: &Path) -> Value {
        serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap()
    }

    fn saved(path: &Path, settings: Value) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, json!({"version": 1, "minReader": 1, "settings": settings}).to_string()).unwrap();
    }

    #[test]
    fn an_old_opt_in_list_is_ignored_kept_on_disk_and_the_off_list_starts_empty() {
        let p = tmp("opt-out");
        saved(&p, json!({"typing.apps": "com.apple.TextEdit,example.com", "typing.forward": true}));
        let s = load(&p);
        assert_eq!(s.typing_off, "", "an allow list can't become an off list");
        assert!(s.typing_forward);
        assert!(entry("typing.apps").is_none());
        update(&p, &map(json!({"typing.off": "com.apple.Notes"}))).unwrap();
        let f = file(&p);
        assert_eq!(f["settings"]["typing.apps"], "com.apple.TextEdit,example.com", "the old key stays, unread");
        assert_eq!(load(&p).typing_off, "com.apple.Notes");
    }

    #[test]
    fn a_route_this_build_lacks_reads_as_auto_and_stays_on_disk() {
        let p = tmp("retired-route");
        saved(&p, json!({"typing.with": "retired-route", "answer.with": "retired-route"}));
        assert_eq!(load(&p).typing_with, "auto");
        assert_eq!(typing_pick(&p).as_deref(), Some("auto"), "a pick of Auto: Apple's model, then Ollama");
        update(&p, &map(json!({"typing.pauseMs": 600}))).unwrap();
        assert_eq!(file(&p)["settings"]["typing.with"], "retired-route");
        assert_eq!(typing_pick(&tmp("no-pick")), None);
    }

    #[test]
    fn the_chat_api_is_empty_until_set_never_shared_and_marked_as_leaving_the_mac() {
        let p = tmp("chat-api");
        let s = load(&p);
        assert_eq!((s.chat_api_url.as_str(), s.chat_api_model.as_str()), ("", ""));
        for k in ["typing.chatApiUrl", "typing.chatApiModel"] {
            assert!(!entry(k).unwrap().has(SHARE), "{k}");
        }
        assert!(entry("typing.chatApiUrl").unwrap().has(OFF_MAC) && entry("typing.with").unwrap().has(OFF_MAC));
        assert!(!LOCAL_CHOICES.contains(&"chatapi"));
        assert!(entry("typing.chatApiKey").is_none(), "the key is never a setting");
        update(&p, &map(json!({"typing.chatApiUrl": "https://api.example.com/v1", "typing.chatApiModel": "gpt-4o-mini"}))).unwrap();
        assert_eq!(load(&p).chat_api_url, "https://api.example.com/v1");
        assert!(update(&p, &map(json!({"typing.chatApiUrl": "ftp://x"}))).is_err());
    }

    #[test]
    fn a_dev_build_has_its_own_data_folder() {
        let home = Path::new("/Users/someone");
        let real = data_dir(home, Some("ink.yelly.typist"));
        let dev = data_dir(home, Some(DEV_BUNDLE_ID));
        assert_ne!(real, dev);
        assert_eq!(real.parent(), dev.parent(), "side by side");
        assert_eq!((real.file_name().unwrap(), dev.file_name().unwrap()), ("Typist".as_ref(), "TypistDev".as_ref()));
        assert_eq!(data_dir(home, None), real, "outside a bundle: the real folder, as before");
        #[cfg(target_os = "macos")]
        assert_eq!(dev, Path::new("/Users/someone/Library/Application Support/TypistDev"));
    }

    #[test]
    fn the_bundle_comes_from_the_executable_path() {
        assert_eq!(bundle_of(Path::new("/Applications/Typist.app/Contents/MacOS/typist")), Some(Path::new("/Applications/Typist.app")));
        assert_eq!(bundle_of(Path::new("/x/target/debug/typist")), None);
    }

    #[test]
    fn registry_is_consistent() {
        let d = Settings::default();
        let mut seen = std::collections::HashSet::new();
        for e in REGISTRY {
            assert!(seen.insert(e.key), "duplicate {}", e.key);
            assert!(e.kind.ok(&d.get(e.key).unwrap()), "default of {} fails its own check", e.key);
            assert!(e.key.starts_with("typing."), "{}", e.key);
        }
        assert_eq!(schema().as_array().unwrap().len(), REGISTRY.len());
    }

    #[test]
    fn changes_are_looked_at_once_a_second() {
        use std::time::{Duration, Instant};
        let path = tmp("changes");
        update(&path, &map(json!({"typing.enabled": true}))).unwrap();
        let t0 = Instant::now();
        let mut c = Changes::new(&path, Duration::from_secs(1), t0);
        assert!(!c.changed(&path, t0 + Duration::from_millis(1100)), "unchanged: not parsed again");
        update(&path, &map(json!({"typing.enabled": false}))).unwrap();
        assert!(!c.changed(&path, t0 + Duration::from_millis(1500)), "looked at most once a second");
        assert!(c.changed(&path, t0 + Duration::from_millis(2100)), "seen at the next look");
        assert!(!load(&path).typing_enabled, "so suggestions stop within about a second");
        assert!(!c.changed(&path, t0 + Duration::from_millis(3200)));
    }

    /// The UI's tests read the schema from tests/fixtures/settings-schema.json, so it must match.
    #[test]
    fn schema_fixture_is_current() {
        let path = crate::core::fixtures_dir().join("settings-schema.json");
        if std::env::var("TYPIST_UPDATE_GOLDEN").is_ok() {
            std::fs::write(&path, serde_json::to_string_pretty(&schema()).unwrap() + "\n").unwrap();
        }
        let want: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(schema(), want, "run with TYPIST_UPDATE_GOLDEN=1 after changing the registry");
    }

    #[test]
    fn set_validates_all_or_nothing_and_returns_previous_values() {
        let path = tmp("set");
        assert_eq!(load(&path), Settings::default());
        let prev = update(&path, &map(json!({"typing.with": "ollama", "typing.forward": true}))).unwrap();
        assert_eq!(prev, json!({"typing.with": null, "typing.forward": null}));
        let s = load(&path);
        assert_eq!((s.typing_with.as_str(), s.typing_forward), ("ollama", true));
        for bad in [json!({"typing.pauseMs": 9}), json!({"typing.trigger": "nope", "typing.pauseMs": 600}), json!({"typing.backward": "yes"}),
                    json!({"typing.pauseMs": true}), json!({"unknown": 1}), json!({"typing.ollamaModel": "two words"})] {
            assert!(update(&path, &map(bad.clone())).is_err(), "{bad}");
        }
        assert_eq!(load(&path).typing_pause_ms, 550, "nothing from a refused batch was saved");
        assert_eq!(update(&path, &map(json!({"typing.with": null}))).unwrap(), json!({"typing.with": "ollama"}));
        assert_eq!(file(&path)["settings"], json!({"typing.forward": true}), "only what was set is stored");
        assert_eq!(view(&path)["changed"], json!(["typing.forward"]));
    }

    #[test]
    fn newer_file_keeps_its_keys_and_a_too_new_one_is_read_only() {
        let path = tmp("newer");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, r#"{"version":2,"minReader":1,"writtenBy":"1.3.0","settings":{"typing.with":"gemini","completions.enabled":true},"future":[1]}"#).unwrap();
        assert_eq!(load(&path).typing_with, "auto", "a value it can't use reads as the default");
        update(&path, &map(json!({"typing.pauseMs": 600}))).unwrap();
        let f = file(&path);
        assert_eq!((f["version"].clone(), f["settings"]["typing.with"].clone(), f["settings"]["completions.enabled"].clone(), f["future"].clone()),
                   (json!(2), json!("gemini"), json!(true), json!([1])));
        std::fs::write(&path, r#"{"version":3,"minReader":3,"writtenBy":"1.4.0","settings":{"typing.pauseMs":700}}"#).unwrap();
        assert_eq!(load(&path).typing_pause_ms, 700);
        let err = update(&path, &map(json!({"typing.pauseMs": 800}))).unwrap_err();
        assert!(err.contains("newer Typist (1.4.0)"), "{err}");
        assert!(view(&path)["readOnly"].is_string());
    }

    #[test]
    fn damaged_file_restores_the_backup_and_says_so() {
        let path = tmp("damaged");
        update(&path, &map(json!({"typing.pauseMs": 600}))).unwrap();
        update(&path, &map(json!({"typing.pauseMs": 700}))).unwrap();
        std::fs::write(&path, "{\"settings\":").unwrap();
        assert_eq!(load(&path).typing_pause_ms, 600);
        assert_eq!(view(&path)["recovery"]["from"], "backup");
        dismiss_recovery(&path);
        assert!(view(&path)["recovery"].is_null());
    }
}
