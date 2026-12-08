//! Typist's core: the modules typist-engine and the Typist app reach.

pub mod actions;
pub mod chat_api;
pub mod grant;
pub mod local;
pub mod settings;
pub mod store;
pub mod typing_apps;

/// The version the engine reports and saved data is stamped with (`store::written_by`, exports).
pub const VERSION: &str = "0.8.0";

use std::collections::hash_map::RandomState;
use std::hash::{BuildHasher, Hasher};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::OnceLock;
use std::time::Instant;

/// 32 hex characters from the OS-seeded hasher, the clock and a counter. A handle, not a credential:
/// ids never leave the app's own process and window.
pub fn token_hex() -> String {
    static N: AtomicU64 = AtomicU64::new(0);
    let mut out = String::with_capacity(32);
    for _ in 0..2 {
        let mut h = RandomState::new().build_hasher();
        h.write_u64(N.fetch_add(1, Ordering::Relaxed));
        h.write_u128(std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0));
        out.push_str(&format!("{:016x}", h.finish()));
    }
    out
}

/// Seconds on a monotonic clock, from the first call.
pub fn mono() -> f64 {
    static START: OnceLock<Instant> = OnceLock::new();
    START.get_or_init(Instant::now).elapsed().as_secs_f64()
}

pub fn round3(x: f64) -> f64 {
    (x * 1000.0).round() / 1000.0
}

pub fn home_dir() -> PathBuf {
    std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")).map(PathBuf::from).unwrap_or_else(|| PathBuf::from("."))
}

/// tauri/src-tauri, the app package, whose golden/, tests/, ui/ and src/ tests read. typist-core's
/// manifest is two folders below it, so tests in any crate use this rather than CARGO_MANIFEST_DIR.
#[doc(hidden)]
pub fn app_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

/// `tauri/tests/fixtures`: the case tables the Rust and JS tests share, and `golden/` (the 0.8.0
/// Python's recorded outputs). Read at test time, so moving a test file never breaks a path.
#[cfg(any(test, feature = "test-support"))]
pub fn fixtures_dir() -> PathBuf {
    app_dir().join("../tests/fixtures")
}

/// One file under `fixtures_dir()`, as text.
#[cfg(any(test, feature = "test-support"))]
pub fn fixture(name: &str) -> String {
    let path = fixtures_dir().join(name);
    std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("fixture {}: {e}", path.display()))
}
