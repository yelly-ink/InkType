//! Answers from models on this Mac: Apple's on-device model and Ollama. Port of the 0.8.0
//! `backend/local.py`.
//!
//! Apple: FoundationModels is Swift-only, so `apple/typist-helper.swift` is built at release time (build.rs)
//! and ships signed inside the app as a Tauri externalBin, next to the main binary. Users no longer
//! need the Command Line Tools, and nothing unsigned runs. It streams NDJSON on stdout.
//! Ollama: its HTTP API on 127.0.0.1:11434 only (never a host from settings), over a plain socket so
//! no proxy setting can send the text elsewhere. Typist lists installed models and never pulls one.

use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// One answer as it arrives: the text so far, or the error key (reason) that ended it.
#[derive(Default)]
pub struct Stream {
    text: Mutex<String>,
    error: Mutex<String>,
    first_text_s: Mutex<Option<f64>>,
    started: Mutex<Option<Instant>>,
    cancelled: AtomicBool,
}

impl Stream {
    pub fn new() -> Arc<Stream> {
        Arc::new(Stream { started: Mutex::new(Some(Instant::now())), ..Stream::default() })
    }

    fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
        m.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::SeqCst);
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::SeqCst)
    }

    pub fn text(&self) -> String {
        Self::lock(&self.text).clone()
    }

    pub fn error(&self) -> String {
        Self::lock(&self.error).clone()
    }

    pub fn first_text_s(&self) -> Option<f64> {
        *Self::lock(&self.first_text_s)
    }

    pub fn set_local_text(&self, t: &str) {
        if !t.trim().is_empty() {
            let mut first = Self::lock(&self.first_text_s);
            if first.is_none() {
                *first = Self::lock(&self.started).map(|s| super::round3(s.elapsed().as_secs_f64()));
            }
        }
        *Self::lock(&self.text) = t.to_string();
    }

    pub fn set_error(&self, e: &str) {
        *Self::lock(&self.error) = e.to_string();
    }
}

const CHECK_TTL_S: f64 = 30.0;

/// Every time Typist asks Apple's model or Ollama anything (tests read it).
pub static CHECKS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
fn counted() {
    CHECKS.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
}
/// The Ollama share of CHECKS: Apple's model is the default, Ollama waits for a pick.
pub static OLLAMA_CHECKS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
const APPLE_FIRST_TEXT: Duration = Duration::from_secs(20);
/// A cold Ollama model loads before its first token.
const OLLAMA_FIRST_TEXT: Duration = Duration::from_secs(45);
const TOTAL_TIMEOUT: Duration = Duration::from_secs(120);
/// Apple's model has a 4,096-token context; a longer request is refused as "toolong".
pub const APPLE_MAX_CHARS: usize = 9000;

pub const INSTRUCTIONS: &str = "You are a writing and coding assistant inside a text editor helper. Answer from the text you are given only. Follow the reply format the request asks for exactly, and add no preamble.";

/// Why a local route can't answer, as the card and Settings say it.
pub fn message(key: &str) -> &'static str {
    reason(key).unwrap_or("no answer")
}

/// The reason for a known key, None for one this module never sets.
pub fn reason(key: &str) -> Option<&'static str> {
    Some(match key {
        "macos" => "needs macOS 26",
        "helper" => "the on-device helper is missing from this build",
        "device" => "this Mac can't run Apple Intelligence",
        "disabled" => "turn on Apple Intelligence in System Settings",
        "notready" => "Apple Intelligence is still downloading its model",
        "unavailable" => "Apple's model isn't available",
        "toolong" => "too long for the on-device model",
        "refused" => "the model declined",
        "language" => "the model doesn't support this language",
        "busy" => "the model is busy",
        "timeout" => "no answer in time",
        "off" => "Ollama isn't running",
        "nomodel" => "pick an Ollama model in Settings",
        "missing" => "that model isn't installed in Ollama",
        "noimage" => "it can't read pictures and no text was found in this one",
        "cancelled" => "Stopped.",
        "failed" => "no answer",
        _ => return None,
    })
}

/// /api/show's answer lists "vision" among the model's capabilities.
pub fn shows_vision(show: &Value) -> bool {
    show["capabilities"].as_array().is_some_and(|a| a.iter().any(|c| c == "vision"))
}

pub fn valid_model(name: &str) -> bool {
    (1..=100).contains(&name.len()) && name.chars().all(|c| c.is_ascii_alphanumeric() || "._:/-".contains(c))
}

pub(crate) fn macos_major() -> u32 {
    // Read once: Apple is the default answer route, so every card run asks, and an older macOS
    // would otherwise start sw_vers each time.
    static MAJOR: std::sync::OnceLock<u32> = std::sync::OnceLock::new();
    *MAJOR.get_or_init(|| {
        let out = Command::new("/usr/bin/sw_vers").arg("-productVersion").output().ok();
        out.and_then(|o| String::from_utf8_lossy(&o.stdout).split('.').next().and_then(|v| v.trim().parse().ok())).unwrap_or(0)
    })
}

/// The helper shipped beside the app's binary (Contents/MacOS/typist-helper).
pub fn helper_path() -> Option<PathBuf> {
    // The by-hand benches in tests run a helper built from apple/typist-helper.swift; the app never reads this.
    #[cfg(any(test, feature = "test-support"))]
    if let Ok(p) = std::env::var("TYPIST_TEST_HELPER") {
        return Some(PathBuf::from(p));
    }
    let p = std::env::current_exe().ok()?.parent()?.join("typist-helper");
    p.is_file().then_some(p)
}

/// Feed one answer from a child process's NDJSON into `stream`, as the 0.8.0 `_pump` did.
fn pump(stream: &Arc<Stream>, mut child: std::process::Child, request: &str, first_timeout: Duration) {
    let started = Instant::now();
    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(request.as_bytes());
    }
    let child = Arc::new(Mutex::new(child));
    let stdout = child.lock().unwrap().stdout.take();
    let watch = child.clone();
    let s2 = stream.clone();
    let done_flag = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let d2 = done_flag.clone();
    let timed_out = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let t2 = timed_out.clone();
    // Kills the helper on Stop, on no first text in time, or past the total cap.
    std::thread::spawn(move || loop {
        std::thread::sleep(Duration::from_millis(50));
        if d2.load(std::sync::atomic::Ordering::SeqCst) {
            return;
        }
        let late = (s2.first_text_s().is_none() && started.elapsed() > first_timeout) || started.elapsed() > TOTAL_TIMEOUT;
        if s2.is_cancelled() || late {
            if late {
                t2.store(true, std::sync::atomic::Ordering::SeqCst);
            }
            let _ = watch.lock().unwrap().kill();
            return;
        }
    });
    let (mut error, mut done) = (String::new(), false);
    if let Some(out) = stdout {
        for line in BufReader::new(out).lines().map_while(Result::ok) {
            let Ok(data) = serde_json::from_str::<Value>(&line) else { continue };
            match data["type"].as_str() {
                Some("text") => {
                    if let Some(t) = data["text"].as_str() {
                        stream.set_local_text(t);
                    }
                }
                Some("done") => done = true,
                Some("error") => error = data["error"].as_str().unwrap_or("failed").chars().take(20).collect(),
                _ => {}
            }
        }
    }
    done_flag.store(true, std::sync::atomic::Ordering::SeqCst);
    let _ = child.lock().unwrap().wait();
    if stream.is_cancelled() {
        stream.set_error("cancelled");
    } else if timed_out.load(std::sync::atomic::Ordering::SeqCst) {
        stream.set_error("timeout");
    } else if !error.is_empty() || !done || stream.text().trim().is_empty() {
        stream.set_error(if error.is_empty() { "failed" } else { &error });
    }
}

pub struct Apple {
    check: Mutex<(f64, String)>,
}

impl Default for Apple {
    // Never checked: a (0.0, "") start read as "ready" for the app's first CHECK_TTL_S seconds.
    fn default() -> Apple {
        Apple { check: Mutex::new((f64::NEG_INFINITY, String::new())) }
    }
}

impl Apple {
    /// {ready, reason}: macos, helper, device, disabled, notready or unavailable.
    pub fn state(&self) -> Value {
        counted();
        // Debug builds only: TYPIST_APPLE_REASON=disabled (or any reason key) plays a Mac whose
        // model isn't ready, for the fallback's live check.
        #[cfg(debug_assertions)]
        if let Some(r) = std::env::var("TYPIST_APPLE_REASON").ok().filter(|r| reason(r).is_some()) {
            return json!({"ready": false, "reason": r});
        }
        if cfg!(not(target_os = "macos")) || macos_major() < 26 {
            return json!({"ready": false, "reason": "macos"});
        }
        let Some(path) = helper_path() else { return json!({"ready": false, "reason": "helper"}) };
        let now = super::mono();
        let mut c = self.check.lock().unwrap_or_else(|e| e.into_inner());
        if now - c.0 > CHECK_TTL_S {
            *c = (now, probe(&path));
        }
        json!({"ready": c.1.is_empty(), "reason": c.1})
    }

    pub fn ready(&self) -> bool {
        self.state()["ready"] == true
    }

    /// The last answer to state(), if any, and whether it is older than CHECK_TTL_S. Asks nothing.
    pub fn last(&self) -> Option<(bool, bool)> {
        let c = self.check.lock().unwrap_or_else(|e| e.into_inner());
        c.0.is_finite().then(|| (c.1.is_empty(), super::mono() - c.0 > CHECK_TTL_S))
    }

    pub fn run(&self, stream: &Arc<Stream>, prompt: &str) {
        if prompt.chars().count() > APPLE_MAX_CHARS {
            return stream.set_error("toolong");
        }
        // A run doesn't wait on a fresh check once one was made: the helper reports its own error.
        if self.last().is_none_or(|(ready, _)| !ready) {
            let st = self.state();
            if st["ready"] != true {
                return stream.set_error(st["reason"].as_str().unwrap_or("unavailable"));
            }
        }
        let Some(path) = helper_path() else { return stream.set_error("helper") };
        let Ok(child) = Command::new(path).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn() else {
            return stream.set_error("unavailable");
        };
        pump(stream, child, &json!({"instructions": INSTRUCTIONS, "prompt": prompt}).to_string(), APPLE_FIRST_TEXT);
    }
}

/// `typist-helper serve`, kept running for typing suggestions so neither a process start nor a model
/// load sits between a typing pause and the grey text (tauri-plan.md section 14). Started on the
/// first prewarm or request, and stopped when typing suggestions turn off.
pub struct Resident {
    proc: Mutex<Option<Proc>>,
    next: std::sync::atomic::AtomicU64,
    check: Mutex<(f64, String)>,
}

struct Proc {
    child: std::process::Child,
    stdin: std::process::ChildStdin,
    rx: std::sync::mpsc::Receiver<Value>,
}

impl Drop for Proc {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// How long a typing request may wait for its first text before it is dropped.
const RESIDENT_FIRST_TEXT: Duration = Duration::from_secs(5);

impl Resident {
    pub const fn new() -> Resident {
        Resident { proc: Mutex::new(None), next: std::sync::atomic::AtomicU64::new(0), check: Mutex::new((f64::NEG_INFINITY, String::new())) }
    }

    fn guard(&self) -> std::sync::MutexGuard<'_, Option<Proc>> {
        self.proc.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The running helper, started if needed.
    fn ensure<'a>(&self, g: &'a mut std::sync::MutexGuard<'_, Option<Proc>>) -> Result<&'a mut Proc, &'static str> {
        if let Some(p) = g.as_mut() {
            if matches!(p.child.try_wait(), Ok(None)) {
                return Ok(g.as_mut().expect("checked above"));
            }
            **g = None;
        }
        if cfg!(not(target_os = "macos")) || macos_major() < 26 {
            return Err("macos");
        }
        let path = helper_path().ok_or("helper")?;
        let mut child = Command::new(path).arg("serve").stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn().map_err(|_| "unavailable")?;
        let (stdin, stdout) = (child.stdin.take().ok_or("unavailable")?, child.stdout.take().ok_or("unavailable")?);
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                if let Ok(v) = serde_json::from_str::<Value>(&line) {
                    if tx.send(v).is_err() {
                        return;
                    }
                }
            }
        });
        **g = Some(Proc { child, stdin, rx });
        Ok(g.as_mut().expect("just set"))
    }

    fn send(p: &mut Proc, v: &Value) -> Result<(), &'static str> {
        let line = format!("{v}\n");
        p.stdin.write_all(line.as_bytes()).and_then(|_| p.stdin.flush()).map_err(|_| "unavailable")
    }

    /// {ready, reason} as Apple::state gives it, asked of the resident helper and cached for CHECK_TTL_S.
    pub fn state(&self) -> Value {
        counted();
        let now = super::mono();
        let mut c = self.check.lock().unwrap_or_else(|e| e.into_inner());
        if now - c.0 > CHECK_TTL_S {
            *c = (now, self.ask_check());
        }
        json!({"ready": c.1.is_empty(), "reason": c.1})
    }

    fn ask_check(&self) -> String {
        let mut g = self.guard();
        let p = match self.ensure(&mut g) {
            Ok(p) => p,
            Err(e) => return e.into(),
        };
        if Self::send(p, &json!({"op": "check"})).is_err() {
            return "unavailable".into();
        }
        let end = Instant::now() + Duration::from_secs(5);
        while let Some(left) = end.checked_duration_since(Instant::now()) {
            match p.rx.recv_timeout(left) {
                Ok(v) if v["op"] == "check" => {
                    return if v["available"] == true { String::new() } else { v["reason"].as_str().unwrap_or("unavailable").chars().take(20).collect() };
                }
                Ok(_) => continue,
                Err(_) => break,
            }
        }
        "unavailable".into()
    }

    /// Readies a session so the next request skips the model's setup.
    pub fn prewarm(&self, instructions: &str) {
        counted();
        let mut g = self.guard();
        if let Ok(p) = self.ensure(&mut g) {
            let _ = Self::send(p, &json!({"op": "prewarm", "instructions": instructions}));
        }
    }

    /// One completion. `each` gets the text so far and returns false to stop early; `cancelled`
    /// is polled while waiting, and a true stops the request in the helper at once.
    pub fn complete(&self, instructions: &str, prompt: &str, max_tokens: u32, max_words: usize, cancelled: &dyn Fn() -> bool, mut each: impl FnMut(&str) -> bool) -> Result<(), &'static str> {
        counted();
        let mut g = self.guard();
        let p = self.ensure(&mut g)?;
        while p.rx.try_recv().is_ok() {}
        let id = self.next.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
        Self::send(p, &json!({"op": "complete", "id": id, "instructions": instructions, "prompt": prompt, "maxTokens": max_tokens, "maxWords": max_words}))?;
        let started = Instant::now();
        let mut got_text = false;
        loop {
            if cancelled() {
                let _ = Self::send(p, &json!({"op": "cancel", "id": id}));
                return Err("typed");
            }
            if !got_text && started.elapsed() > RESIDENT_FIRST_TEXT {
                let _ = Self::send(p, &json!({"op": "cancel", "id": id}));
                return Err("timeout");
            }
            let v = match p.rx.recv_timeout(Duration::from_millis(10)) {
                Ok(v) => v,
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => continue,
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                    *g = None;
                    return Err("failed");
                }
            };
            if v["id"] != json!(id) {
                continue;
            }
            match v["type"].as_str() {
                Some("text") => {
                    got_text = true;
                    if !each(v["text"].as_str().unwrap_or("")) {
                        let _ = Self::send(p, &json!({"op": "cancel", "id": id}));
                        return Ok(());
                    }
                }
                Some("done") => return Ok(()),
                _ => {
                    return Err(static_key(v["error"].as_str().unwrap_or("failed")));
                }
            }
        }
    }

    /// One reply to `op` with a fresh id, within `wait`: Ok(the reply) when its type is `ok`.
    fn ask(&self, mut req: Value, ok: &str, wait: Duration) -> Result<Value, &'static str> {
        counted();
        let mut g = self.guard();
        let p = self.ensure(&mut g)?;
        while p.rx.try_recv().is_ok() {}
        let id = self.next.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
        req["id"] = json!(id);
        Self::send(p, &req)?;
        let end = Instant::now() + wait;
        while let Some(left) = end.checked_duration_since(Instant::now()) {
            match p.rx.recv_timeout(left) {
                Ok(v) if v["id"] == json!(id) => {
                    return if v["type"] == ok { Ok(v) } else { Err(translate_key(v["error"].as_str().unwrap_or("failed"))) };
                }
                Ok(_) => continue,
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => break,
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                    *g = None;
                    return Err("failed");
                }
            }
        }
        Err("timeout")
    }

    /// `text` in `target` (a BCP 47 code) by Apple's Translation, from installed languages only:
    /// the helper never downloads a language. Err "same" when `text` is already in `target`,
    /// "nopack" when a language of the pair isn't installed, "unsupported" when Apple has no such pair.
    pub fn translate(&self, text: &str, target: &str) -> Result<String, &'static str> {
        let v = self.ask(json!({"op": "translate", "text": text, "target": target}), "translated", Duration::from_secs(10))?;
        Ok(v["text"].as_str().unwrap_or("").to_string())
    }

    /// Whether translating into `target` from this Mac's first preferred language is installed:
    /// "installed", "supported" (needs a download, which only the person starts) or "unsupported".
    pub fn pack(&self, target: &str) -> Result<(String, String), &'static str> {
        let v = self.ask(json!({"op": "pack", "target": target}), "pack", Duration::from_secs(5))?;
        Ok((v["status"].as_str().unwrap_or("unsupported").to_string(), v["source"].as_str().unwrap_or("").to_string()))
    }

    /// Ends the helper, so nothing of Typist stays resident once typing suggestions are off.
    pub fn stop(&self) {
        self.guard().take();
        *self.check.lock().unwrap_or_else(|e| e.into_inner()) = (f64::NEG_INFINITY, String::new());
    }

    pub fn running(&self) -> bool {
        self.guard().is_some()
    }
}

/// A helper error key from the translate and pack ops.
fn translate_key(key: &str) -> &'static str {
    const KEYS: &[&str] = &["same", "nopack", "unsupported", "language", "macos", "helper", "timeout", "failed"];
    KEYS.iter().find(|k| **k == key).copied().unwrap_or("failed")
}

/// A helper error key as the &'static str reason() knows it.
fn static_key(key: &str) -> &'static str {
    const KEYS: &[&str] = &["macos", "helper", "device", "disabled", "notready", "unavailable", "toolong", "refused", "language", "busy", "timeout", "cancelled", "failed"];
    KEYS.iter().find(|k| **k == key).copied().unwrap_or("failed")
}

fn probe(path: &PathBuf) -> String {
    let out = Command::new(path).arg("check").stdin(Stdio::null()).stderr(Stdio::null()).output();
    let Ok(out) = out else { return "unavailable".into() };
    let Ok(data) = serde_json::from_slice::<Value>(&out.stdout) else { return "unavailable".into() };
    if data["available"] == true { String::new() } else { data["reason"].as_str().unwrap_or("unavailable").chars().take(20).collect() }
}

// -- Ollama --------------------------------------------------------------------------------------

fn addr() -> SocketAddr {
    SocketAddr::from(([127, 0, 0, 1], 11434))
}

/// An HTTP/1.1 request to Ollama; (status, body reader positioned after the headers, chunked?).
pub fn request(method: &str, path: &str, body: &str, timeout: Duration) -> std::io::Result<(u16, BufReader<TcpStream>, bool)> {
    counted();
    OLLAMA_CHECKS.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    let mut s = TcpStream::connect_timeout(&addr(), Duration::from_millis(1500))?;
    s.set_read_timeout(Some(timeout))?;
    write!(
        s,
        "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:11434\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )?;
    let mut r = BufReader::new(s);
    let mut status_line = String::new();
    r.read_line(&mut status_line)?;
    let status = status_line.split_whitespace().nth(1).and_then(|c| c.parse().ok()).unwrap_or(0);
    let mut chunked = false;
    loop {
        let mut h = String::new();
        if r.read_line(&mut h)? == 0 || h == "\r\n" {
            break;
        }
        let l = h.to_ascii_lowercase();
        if l.starts_with("transfer-encoding:") && l.contains("chunked") {
            chunked = true;
        }
    }
    Ok((status, r, chunked))
}

/// The response body as lines, decoding chunked transfer encoding.
pub fn body_lines(mut r: BufReader<TcpStream>, chunked: bool, mut each: impl FnMut(&str) -> bool) -> std::io::Result<()> {
    let mut pending = String::new();
    let mut feed = |bytes: &[u8], pending: &mut String| -> bool {
        pending.push_str(&String::from_utf8_lossy(bytes));
        while let Some(i) = pending.find('\n') {
            let line: String = pending.drain(..=i).collect();
            if !each(line.trim()) {
                return false;
            }
        }
        true
    };
    if !chunked {
        let mut buf = [0u8; 4096];
        loop {
            let n = r.read(&mut buf)?;
            if n == 0 || !feed(&buf[..n], &mut pending) {
                break;
            }
        }
    } else {
        loop {
            let mut size = String::new();
            if r.read_line(&mut size)? == 0 {
                break;
            }
            let n = usize::from_str_radix(size.trim().split(';').next().unwrap_or("0"), 16).unwrap_or(0);
            if n == 0 {
                break;
            }
            let mut chunk = vec![0u8; n + 2];
            r.read_exact(&mut chunk)?;
            if !feed(&chunk[..n], &mut pending) {
                break;
            }
        }
    }
    if !pending.trim().is_empty() {
        each(pending.trim());
    }
    Ok(())
}

pub struct Ollama;

impl Ollama {
    /// {running, models} from /api/tags; never pulls.
    pub fn models(&self) -> Value {
        let mut text = String::new();
        let ok = request("GET", "/api/tags", "", Duration::from_millis(1500))
            .and_then(|(status, r, chunked)| {
                if status != 200 {
                    return Err(std::io::Error::other("status"));
                }
                body_lines(r, chunked, |l| {
                    text.push_str(l);
                    text.len() < 1024 * 1024
                })
            })
            .is_ok();
        if !ok {
            return json!({"running": false, "models": []});
        }
        let data: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
        let mut names: Vec<String> = data["models"].as_array().map(|a| a.iter().filter_map(|m| m["name"].as_str()).filter(|n| valid_model(n)).map(String::from).collect()).unwrap_or_default();
        names.sort();
        names.truncate(50);
        json!({"running": true, "models": names})
    }

    /// Whether an installed model reads pictures: "vision" in /api/show's capabilities (Ollama 0.6+).
    /// Asked only when Ollama is the picked route and the card is on a picture; never pulls.
    pub fn has_vision(&self, model: &str) -> bool {
        if !valid_model(model) {
            return false;
        }
        let mut text = String::new();
        let ok = request("POST", "/api/show", &json!({"model": model}).to_string(), Duration::from_millis(1500))
            .and_then(|(status, r, chunked)| {
                if status != 200 {
                    return Err(std::io::Error::other("status"));
                }
                body_lines(r, chunked, |l| {
                    text.push_str(l);
                    text.len() < 4 * 1024 * 1024
                })
            })
            .is_ok();
        ok && shows_vision(&serde_json::from_str(&text).unwrap_or(Value::Null))
    }

    pub fn run(&self, stream: &Arc<Stream>, model: &str, prompt: &str) {
        self.run_with(stream, model, prompt, &[])
    }

    /// *images* are base64 pictures for a model `has_vision` said yes for.
    pub fn run_with(&self, stream: &Arc<Stream>, model: &str, prompt: &str, images: &[&str]) {
        if !valid_model(model) {
            return stream.set_error("nomodel");
        }
        let mut user = json!({"role": "user", "content": prompt});
        if !images.is_empty() {
            user["images"] = json!(images);
        }
        let body = json!({"model": model, "stream": true, "messages": [{"role": "system", "content": INSTRUCTIONS}, user]}).to_string();
        let started = Instant::now();
        let (status, r, chunked) = match request("POST", "/api/chat", &body, OLLAMA_FIRST_TEXT) {
            Ok(x) => x,
            Err(e) if e.kind() == std::io::ErrorKind::ConnectionRefused => return stream.set_error("off"),
            Err(e) if matches!(e.kind(), std::io::ErrorKind::TimedOut | std::io::ErrorKind::WouldBlock) => return stream.set_error("timeout"),
            Err(_) => return stream.set_error("off"),
        };
        if status == 404 {
            return stream.set_error("missing");
        }
        if status != 200 {
            return stream.set_error("failed");
        }
        let (mut so_far, mut done, mut error) = (String::new(), false, String::new());
        let read = body_lines(r, chunked, |line| {
            if stream.is_cancelled() {
                return false;
            }
            if started.elapsed() > TOTAL_TIMEOUT {
                error = "timeout".into();
                return false;
            }
            let Ok(d) = serde_json::from_str::<Value>(line) else { return true };
            if !d["error"].is_null() {
                error = "failed".into();
                return false;
            }
            if let Some(piece) = d["message"]["content"].as_str().filter(|p| !p.is_empty()) {
                so_far.push_str(piece);
                stream.set_local_text(&so_far);
            }
            if d["done"] == true {
                done = true;
                return false;
            }
            true
        });
        if stream.is_cancelled() {
            stream.set_error("cancelled");
        } else if read.is_err() && error.is_empty() {
            stream.set_error("timeout");
        } else if !error.is_empty() || !done || stream.text().trim().is_empty() {
            stream.set_error(if error.is_empty() { "failed" } else { &error });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn apple_is_never_ready_before_it_was_checked() {
        let a = Apple::default();
        assert_eq!(a.last(), None);
        *a.check.lock().unwrap() = (super::super::mono(), String::new());
        assert_eq!(a.last(), Some((true, false)));
        *a.check.lock().unwrap() = (super::super::mono() - CHECK_TTL_S - 1.0, "disabled".into());
        assert_eq!(a.last(), Some((false, true)));
    }

    #[test]
    fn vision_comes_from_show_capabilities() {
        assert!(shows_vision(&json!({"capabilities": ["completion", "vision"]})));
        assert!(!shows_vision(&json!({"capabilities": ["completion"]})));
        assert!(!shows_vision(&json!({})));
    }

    #[test]
    fn model_names_and_messages() {
        assert!(valid_model("llama3.2:3b") && valid_model("hf.co/x/y-1"));
        assert!(!valid_model("") && !valid_model("a b") && !valid_model(&"x".repeat(101)));
        assert_eq!(message("off"), "Ollama isn't running");
        assert_eq!(message("whatever"), "no answer");
    }
}
