//! One reader and writer for Typist's config files (settings.json, state.json, context.json,
//! frequent.json), so each one is versioned, keeps what this build doesn't understand, and is never
//! lost to a crash or a damaged file. Design: config-refine/design.md section 2.
//!
//! On disk every file is `{"version": N, "minReader": M, "writtenBy": "<app>", ...body}`. A missing
//! `version` is v0 (today's settings.json). `minReader` is the oldest schema that may still write
//! the file: a build older than that opens it read-only instead of saving a file it would damage.

use serde_json::{Map, Value};
use std::io::Write;
use std::path::{Path, PathBuf};

const ENVELOPE: [&str; 3] = ["version", "minReader", "writtenBy"];
const KEEP_CORRUPT: usize = 3;

/// Takes a body at schema `i` to `i + 1`. Values the file no longer holds but another file should
/// (settings' notices going to state.json) go into the second map for the caller.
pub type Migration = fn(&mut Map<String, Value>, &mut Map<String, Value>) -> Result<(), String>;

/// For a schema bump that only adds the envelope (context.json and frequent.json at v1).
pub fn no_body_change(_: &mut Map<String, Value>, _: &mut Map<String, Value>) -> Result<(), String> {
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Unreadable {
    /// Start from defaults; the damaged file is moved aside.
    Defaults,
    /// Keep the damaged file where it is and refuse every save until the person chooses, because
    /// defaults written over it would replace their own content (context.json).
    ReadOnly,
}

pub struct Spec {
    pub current: u64,
    pub min_reader: u64,
    pub cap: usize,
    /// `migrations[i]` upgrades schema `i` to `i + 1`; its length is `current`.
    pub migrations: &'static [Migration],
    pub unreadable: Unreadable,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Recovery {
    /// "backup" (the last good copy was loaded), "defaults" or "blocked" (Unreadable::ReadOnly).
    pub from: &'static str,
    /// When the backup that was loaded was written, in Unix seconds.
    pub backup_at: Option<u64>,
    pub quarantined: Option<PathBuf>,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Doc {
    pub body: Map<String, Value>,
    pub version: u64,
    pub min_reader: u64,
    pub written_by: String,
    pub read_only: bool,
    pub recovery: Option<Recovery>,
    pub migrated_from: Option<u64>,
    pub spill: Map<String, Value>,
}

impl Doc {
    fn fresh(spec: &Spec) -> Doc {
        Doc { version: spec.current, min_reader: spec.min_reader, ..Default::default() }
    }

    /// Written by a build with a newer schema than this one.
    pub fn newer(&self, spec: &Spec) -> bool {
        self.version > spec.current
    }
}

pub fn written_by() -> &'static str {
    super::VERSION
}

fn sibling(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.file_name().map(|n| n.to_os_string()).unwrap_or_default();
    name.push(suffix);
    path.with_file_name(name)
}

pub fn backup_path(path: &Path) -> PathBuf {
    sibling(path, ".bak")
}

fn tmp_path(path: &Path) -> PathBuf {
    sibling(path, ".tmp")
}

fn now_s() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

/// (version, minReader, writtenBy, body).
type Parts = (u64, Option<u64>, String, Map<String, Value>);

/// A temp file left by a crash mid-write; the real file is still the old one, since the rename
/// never happened. Only on the first open of each path in this process: later a temp file may be
/// another thread's save in flight.
fn clear_leftover_tmp(path: &Path) {
    static SEEN: std::sync::Mutex<Vec<PathBuf>> = std::sync::Mutex::new(Vec::new());
    let mut seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
    if !seen.iter().any(|p| p == path) {
        seen.push(path.to_path_buf());
        let _ = std::fs::remove_file(tmp_path(path));
    }
}

/// Delete `path` and every copy of it this module made (.bak, .v<N>.bak, .corrupt-<time>), for
/// data the person asked to forget.
pub fn remove_with_copies(path: &Path) {
    let _ = std::fs::remove_file(path);
    let (Some(dir), Some(name)) = (path.parent(), path.file_name()) else { return };
    let prefix = format!("{}.", name.to_string_lossy());
    for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let n = e.file_name().to_string_lossy().to_string();
        if n.strip_prefix(&prefix).is_some_and(|rest| rest == "bak" || rest.starts_with("corrupt-") || (rest.starts_with('v') && rest.ends_with(".bak"))) {
            let _ = std::fs::remove_file(e.path());
        }
    }
}

/// A parsed file split into envelope and body; None when it isn't a JSON object with a sane envelope.
fn split(bytes: &[u8]) -> Option<Parts> {
    let Value::Object(mut obj) = serde_json::from_slice::<Value>(bytes).ok()? else { return None };
    let version = match obj.get("version") {
        None => 0,
        Some(v) => v.as_u64()?,
    };
    let min_reader = match obj.get("minReader") {
        None => None,
        Some(v) => Some(v.as_u64()?),
    };
    let written = obj.get("writtenBy").and_then(Value::as_str).unwrap_or("").to_string();
    for k in ENVELOPE {
        obj.remove(k);
    }
    Some((version, min_reader, written, obj))
}

/// Read `path` for `spec`. Never writes the file itself, except to put a restored backup back in
/// place and to keep a one-time `<file>.v<old>.bak` before a migration; the caller saves a
/// migrated doc (see `migrated_from`) once it has handled the spill.
pub fn open(path: &Path, spec: &Spec) -> Doc {
    clear_leftover_tmp(path);
    let bytes = match std::fs::read(path) {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Doc::fresh(spec),
        // Unreadable for another reason (permissions): never overwrite what we couldn't read.
        Err(_) => return Doc { read_only: true, recovery: Some(Recovery { from: "blocked", ..Default::default() }), ..Doc::fresh(spec) },
    };
    match split(&bytes) {
        Some(parts) => from_parts(path, spec, parts, &bytes),
        None => recover(path, spec, &bytes),
    }
}

fn from_parts(path: &Path, spec: &Spec, (version, min_reader, written_by, mut body): Parts, bytes: &[u8]) -> Doc {
    // A file from before minReader existed could only be written by its own schema.
    let min_reader = min_reader.unwrap_or(version.min(spec.min_reader));
    let mut doc = Doc { version, min_reader, written_by, ..Doc::fresh(spec) };
    if version < spec.current {
        let keep = sibling(path, &format!(".v{version}.bak"));
        if !keep.exists() {
            let _ = write_private(&keep, bytes);
        }
        let mut spill = Map::new();
        for m in &spec.migrations[version as usize..spec.current as usize] {
            if m(&mut body, &mut spill).is_err() {
                return Doc { body, read_only: true, ..doc };
            }
        }
        doc.migrated_from = Some(version);
        doc.version = spec.current;
        doc.min_reader = spec.min_reader;
        doc.spill = spill;
    }
    doc.read_only = doc.min_reader > spec.current;
    doc.body = body;
    doc
}

fn recover(path: &Path, spec: &Spec, bytes: &[u8]) -> Doc {
    let bak = backup_path(path);
    let good = std::fs::read(&bak).ok().and_then(|b| split(&b).map(|p| (p, b)));
    // With no good backup, a ReadOnly file stays where it is so nothing can be seeded over it.
    let quarantined = quarantine(path, bytes, good.is_some() || spec.unreadable == Unreadable::Defaults);
    if let Some((parts, raw)) = good {
        let at = std::fs::metadata(&bak).and_then(|m| m.modified()).ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map(|d| d.as_secs());
        let mut doc = from_parts(path, spec, parts, &raw);
        doc.recovery = Some(Recovery { from: "backup", backup_at: at, quarantined });
        if !doc.read_only && doc.migrated_from.is_none() {
            // Otherwise the next start finds no file and starts from defaults again.
            let _ = save(path, spec, &doc);
        }
        return doc;
    }
    match spec.unreadable {
        Unreadable::Defaults => Doc { recovery: Some(Recovery { from: "defaults", backup_at: None, quarantined }), ..Doc::fresh(spec) },
        Unreadable::ReadOnly => Doc { read_only: true, recovery: Some(Recovery { from: "blocked", backup_at: None, quarantined }), ..Doc::fresh(spec) },
    }
}

/// Keep a copy of a damaged file as `<file>.corrupt-<unix time>`, the newest KEEP_CORRUPT only.
/// `take` moves it away; otherwise it is copied and left in place (once per distinct content).
fn quarantine(path: &Path, bytes: &[u8], take: bool) -> Option<PathBuf> {
    let prefix = format!("{}.corrupt-", path.file_name()?.to_string_lossy());
    let dir = path.parent()?;
    let mut old: Vec<(u64, PathBuf)> = std::fs::read_dir(dir)
        .ok()?
        .flatten()
        .filter_map(|e| {
            let name = e.file_name().to_string_lossy().to_string();
            let stamp: u64 = name.strip_prefix(&prefix)?.split('-').next()?.parse().ok()?;
            Some((stamp, e.path()))
        })
        .collect();
    if !take {
        if let Some((_, same)) = old.iter().find(|(_, p)| std::fs::read(p).ok().as_deref() == Some(bytes)) {
            return Some(same.clone());
        }
    }
    let mut dest = dir.join(format!("{prefix}{}", now_s()));
    let mut n = 1;
    while dest.exists() {
        dest = dir.join(format!("{prefix}{}-{n}", now_s()));
        n += 1;
    }
    let ok = if take { std::fs::rename(path, &dest).is_ok() } else { write_private(&dest, bytes).is_ok() };
    if !ok {
        return None;
    }
    old.push((u64::MAX, dest.clone()));
    old.sort();
    let n = old.len();
    for (_, p) in old.drain(..n.saturating_sub(KEEP_CORRUPT)) {
        let _ = std::fs::remove_file(p);
    }
    Some(dest)
}

/// The file's bytes for `doc`: the envelope first, then the body in its own order.
pub fn render(spec: &Spec, doc: &Doc) -> Vec<u8> {
    let newer = doc.newer(spec);
    let mut out = Map::new();
    out.insert("version".into(), Value::from(doc.version.max(spec.current)));
    out.insert("minReader".into(), Value::from(if newer { doc.min_reader } else { spec.min_reader }));
    // A newer file keeps naming the newer build, so an older one never claims it.
    let by = if newer && !doc.written_by.is_empty() { doc.written_by.as_str() } else { written_by() };
    out.insert("writtenBy".into(), Value::from(by));
    for (k, v) in &doc.body {
        if !ENVELOPE.contains(&k.as_str()) {
            out.insert(k.clone(), v.clone());
        }
    }
    Value::Object(out).to_string().into_bytes()
}

/// Write `doc` to `path`: refuse a read-only doc or one over the cap, write a temp file and sync
/// it, keep the current file as `.bak` when it is a good one, then rename over it and sync the folder.
pub fn save(path: &Path, spec: &Spec, doc: &Doc) -> std::io::Result<()> {
    if doc.read_only {
        return Err(std::io::Error::new(std::io::ErrorKind::PermissionDenied, "read-only: written by a newer Typist, or unreadable"));
    }
    let bytes = render(spec, doc);
    if bytes.len() > spec.cap {
        return Err(std::io::Error::new(std::io::ErrorKind::InvalidData, format!("{} bytes is over the {} byte cap", bytes.len(), spec.cap)));
    }
    let dir = path.parent().unwrap_or(Path::new("."));
    create_private_dir(dir)?;
    let tmp = tmp_path(path);
    write_private(&tmp, &bytes)?;
    if let Ok(cur) = std::fs::read(path) {
        // A damaged file never replaces the last good copy.
        if split(&cur).is_some() {
            write_private(&backup_path(path), &cur)?;
        }
    }
    std::fs::rename(&tmp, path)?;
    sync_dir(dir);
    Ok(())
}

/// `bytes` into `path`, synced to disk, readable only by the user (0600 on Unix).
pub fn write_private(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut f = opts.open(path)?;
    #[cfg(unix)]
    {
        // An existing file keeps its old mode through open(), so set it.
        use std::os::unix::fs::PermissionsExt;
        f.set_permissions(std::fs::Permissions::from_mode(0o600))?;
    }
    f.write_all(bytes)?;
    f.sync_all()
}

pub fn create_private_dir(dir: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
        std::fs::DirBuilder::new().recursive(true).mode(0o700).create(dir)?;
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))
    }
    #[cfg(not(unix))]
    {
        std::fs::create_dir_all(dir)
    }
}

fn sync_dir(dir: &Path) {
    #[cfg(unix)]
    if let Ok(d) = std::fs::File::open(dir) {
        let _ = d.sync_all();
    }
    #[cfg(not(unix))]
    let _ = dir;
}

#[cfg(any(test, feature = "test-support"))]
// Under test-support (the other crates' tests) this crate's own #[test]s are out, so helpers only they use look dead.
#[cfg_attr(not(test), allow(unused_imports, dead_code))]
pub mod tests {
    use super::*;
    use serde_json::json;

    pub fn tmp_dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("typist-store-{name}-{}", super::super::token_hex()));
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn rename_a(body: &mut Map<String, Value>, spill: &mut Map<String, Value>) -> Result<(), String> {
        if let Some(v) = body.remove("a") {
            body.insert("b".into(), v);
        }
        if let Some(v) = body.remove("moved") {
            spill.insert("moved".into(), v);
        }
        Ok(())
    }

    static V1: Spec = Spec { current: 1, min_reader: 1, cap: 4096, migrations: &[rename_a], unreadable: Unreadable::Defaults };
    static V1_BLOCK: Spec = Spec { current: 1, min_reader: 1, cap: 4096, migrations: &[rename_a], unreadable: Unreadable::ReadOnly };

    fn read(path: &Path) -> Value {
        serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap()
    }

    #[test]
    fn missing_file_is_fresh_and_round_trip_keeps_unknown_keys_in_order() {
        let p = tmp_dir("rt").join("s.json");
        let mut doc = open(&p, &V1);
        assert_eq!((doc.version, doc.read_only, doc.body.len()), (1, false, 0));
        doc.body.insert("z".into(), json!(1));
        doc.body.insert("future".into(), json!({"x": [1, 2]}));
        doc.body.insert("a2".into(), json!("k"));
        save(&p, &V1, &doc).unwrap();
        let text = String::from_utf8(std::fs::read(&p).unwrap()).unwrap();
        assert!(text.starts_with(r#"{"version":1,"minReader":1,"writtenBy":""#), "{text}");
        assert!(text.find("\"z\"").unwrap() < text.find("\"future\"").unwrap());
        let again = open(&p, &V1);
        assert_eq!(again.body, doc.body);
        save(&p, &V1, &again).unwrap();
        assert_eq!(read(&backup_path(&p))["future"], json!({"x": [1, 2]}));
    }

    #[test]
    fn v0_migrates_once_with_a_copy_of_the_original() {
        let p = tmp_dir("mig").join("s.json");
        std::fs::write(&p, r#"{"a": 5, "moved": true, "other": "kept"}"#).unwrap();
        let doc = open(&p, &V1);
        assert_eq!((doc.migrated_from, doc.version), (Some(0), 1));
        assert_eq!(Value::Object(doc.body.clone()), json!({"other": "kept", "b": 5}));
        assert_eq!(doc.spill.get("moved"), Some(&json!(true)));
        assert_eq!(read(&sibling(&p, ".v0.bak")), json!({"a": 5, "moved": true, "other": "kept"}));
        save(&p, &V1, &doc).unwrap();
        let after = open(&p, &V1);
        assert_eq!((after.migrated_from, after.body.clone()), (None, doc.body.clone()));
        assert_eq!(read(&p)["version"], 1);
    }

    #[test]
    fn newer_file_is_written_back_intact_when_min_reader_allows() {
        let p = tmp_dir("newer").join("s.json");
        std::fs::write(&p, r#"{"version": 3, "minReader": 1, "writtenBy": "1.3.0", "b": 1, "fromV3": {"deep": true}}"#).unwrap();
        let mut doc = open(&p, &V1);
        assert!(doc.newer(&V1) && !doc.read_only);
        doc.body.insert("b".into(), json!(2));
        save(&p, &V1, &doc).unwrap();
        assert_eq!(read(&p), json!({"version": 3, "minReader": 1, "writtenBy": "1.3.0", "b": 2, "fromV3": {"deep": true}}));
    }

    #[test]
    fn min_reader_above_current_never_writes() {
        let p = tmp_dir("ro").join("s.json");
        let text = r#"{"version": 2, "minReader": 2, "b": 1}"#;
        std::fs::write(&p, text).unwrap();
        let doc = open(&p, &V1);
        assert!(doc.read_only);
        assert!(save(&p, &V1, &doc).is_err());
        assert_eq!(std::fs::read_to_string(&p).unwrap(), text);
    }

    #[test]
    fn corrupt_file_is_quarantined_and_backup_restored() {
        let d = tmp_dir("corrupt");
        let p = d.join("s.json");
        let mut doc = open(&p, &V1);
        doc.body.insert("b".into(), json!("good"));
        save(&p, &V1, &doc).unwrap();
        doc.body.insert("b".into(), json!("better"));
        save(&p, &V1, &doc).unwrap();
        std::fs::write(&p, "{\"b\": \"bett").unwrap();
        let got = open(&p, &V1);
        let rec = got.recovery.clone().unwrap();
        assert_eq!((rec.from, got.body.get("b")), ("backup", Some(&json!("good"))));
        let q = rec.quarantined.unwrap();
        assert_eq!(std::fs::read_to_string(&q).unwrap(), "{\"b\": \"bett");
        // The backup was put back, so the next start reads it without a recovery.
        let next = open(&p, &V1);
        assert_eq!((next.recovery, next.body.get("b")), (None, Some(&json!("good"))));
    }

    #[test]
    fn corrupt_without_backup_gives_defaults_or_blocks() {
        let d = tmp_dir("nobak");
        let p = d.join("s.json");
        std::fs::write(&p, "[1, 2]").unwrap();
        let doc = open(&p, &V1);
        assert_eq!((doc.recovery.as_ref().unwrap().from, doc.read_only, doc.body.len()), ("defaults", false, 0));
        assert!(!p.exists(), "moved aside");

        let c = d.join("c.json");
        std::fs::write(&c, "not json").unwrap();
        let doc = open(&c, &V1_BLOCK);
        assert_eq!((doc.recovery.as_ref().unwrap().from, doc.read_only), ("blocked", true));
        assert!(save(&c, &V1_BLOCK, &doc).is_err());
        assert_eq!(std::fs::read_to_string(&c).unwrap(), "not json", "left in place");
        open(&c, &V1_BLOCK);
        let copies = std::fs::read_dir(&d).unwrap().flatten().filter(|e| e.file_name().to_string_lossy().starts_with("c.json.corrupt-")).count();
        assert_eq!(copies, 1, "one copy per distinct content");
    }

    #[test]
    fn a_bad_envelope_counts_as_corrupt_and_keeps_only_three_copies() {
        let d = tmp_dir("three");
        let p = d.join("s.json");
        for i in 0..5 {
            std::fs::write(&p, format!(r#"{{"version": "x{i}"}}"#)).unwrap();
            assert_eq!(open(&p, &V1).recovery.unwrap().from, "defaults");
        }
        let copies = std::fs::read_dir(&d).unwrap().flatten().filter(|e| e.file_name().to_string_lossy().starts_with("s.json.corrupt-")).count();
        assert_eq!(copies, KEEP_CORRUPT);
    }

    #[test]
    fn a_damaged_file_never_replaces_the_backup() {
        let p = tmp_dir("bak").join("s.json");
        let mut doc = open(&p, &V1);
        doc.body.insert("b".into(), json!(1));
        save(&p, &V1, &doc).unwrap();
        save(&p, &V1, &doc).unwrap();
        std::fs::write(&p, "garbage").unwrap();
        // A save without an open in between (another handle) must keep the good backup.
        save(&p, &V1, &doc).unwrap();
        assert_eq!(read(&backup_path(&p))["b"], 1);
    }

    #[test]
    fn interrupted_write_leaves_the_old_file_and_the_temp_is_cleared() {
        // As a crashed earlier run left it: the old file and a half-written temp.
        let p = tmp_dir("tmp").join("s.json");
        std::fs::write(&p, r#"{"version": 1, "b": "old"}"#).unwrap();
        std::fs::write(tmp_path(&p), "{\"b\": \"half").unwrap();
        let got = open(&p, &V1);
        assert_eq!(got.body.get("b"), Some(&json!("old")));
        assert!(!tmp_path(&p).exists());
    }

    #[test]
    fn remove_with_copies_leaves_other_files() {
        let d = tmp_dir("rm");
        for n in ["f.json", "f.json.bak", "f.json.v0.bak", "f.json.corrupt-1", "f.jsonx", "g.json.bak"] {
            std::fs::write(d.join(n), "x").unwrap();
        }
        remove_with_copies(&d.join("f.json"));
        let mut left: Vec<String> = std::fs::read_dir(&d).unwrap().flatten().map(|e| e.file_name().to_string_lossy().to_string()).collect();
        left.sort();
        assert_eq!(left, ["f.jsonx", "g.json.bak"]);
    }

    #[test]
    fn over_the_cap_is_refused() {
        let p = tmp_dir("cap").join("s.json");
        let mut doc = open(&p, &V1);
        doc.body.insert("b".into(), json!("x".repeat(5000)));
        assert!(save(&p, &V1, &doc).is_err());
        assert!(!p.exists());
    }

    #[cfg(unix)]
    #[test]
    fn modes_are_private() {
        use std::os::unix::fs::PermissionsExt;
        let d = tmp_dir("modes").join("inner");
        let p = d.join("s.json");
        let doc = open(&p, &V1);
        save(&p, &V1, &doc).unwrap();
        save(&p, &V1, &doc).unwrap();
        let mode = |q: &Path| std::fs::metadata(q).unwrap().permissions().mode() & 0o777;
        assert_eq!((mode(&d), mode(&p), mode(&backup_path(&p))), (0o700, 0o600, 0o600));
    }
}
