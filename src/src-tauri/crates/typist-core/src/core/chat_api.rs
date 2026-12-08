//! The Chat API: the person's own OpenAI-compatible endpoint (`POST <url>/chat/completions`),
//! asked only when they pick it under typing.with. Nothing is filled in by default, and no host is
//! built in. It is the one route that sends typing off this Mac.
//!
//! The request goes through /usr/bin/curl, so Typist needs no TLS stack of its own. The body and the
//! key reach curl on stdin as a config file, never on its argv, where other processes could read
//! them. The key lives in the login Keychain (generic password `KEYCHAIN_SERVICE`), written
//! through `security -i` on stdin for the same reason, and never in settings.json.

use serde_json::{json, Value};
use std::io::Write;
use std::process::{Command, Stdio};
use std::time::Duration;

pub const KEYCHAIN_SERVICE: &str = "ink.yelly.typist.chat-api";
const KEYCHAIN_ACCOUNT: &str = "api-key";
const MAX_KEY: usize = 400;

/// https anywhere, or http only to this Mac (a local server such as LM Studio). No user, query
/// or fragment, and no character curl's config quoting would have to escape.
pub fn url_ok(u: &str) -> bool {
    if u.is_empty() {
        return true;
    }
    if u.len() > 300 || !u.chars().all(|c| c.is_ascii_graphic()) || u.contains(['"', '\\', '@', '?', '#']) {
        return false;
    }
    let host_of = |rest: &str| {
        let auth = rest.split('/').next().unwrap_or("");
        let host = match auth.rsplit_once(':') {
            Some((h, port)) if !auth.ends_with(']') => if !port.is_empty() && port.chars().all(|c| c.is_ascii_digit()) { h } else { "" },
            _ => auth,
        };
        host.to_ascii_lowercase()
    };
    if let Some(rest) = u.strip_prefix("https://") {
        return !host_of(rest).is_empty();
    }
    u.strip_prefix("http://").is_some_and(|rest| matches!(host_of(rest).as_str(), "localhost" | "127.0.0.1" | "[::1]"))
}

pub fn model_ok(m: &str) -> bool {
    m.len() <= 120 && m.chars().all(|c| c.is_ascii_alphanumeric() || "._:/-@".contains(c))
}

/// Printable ASCII without spaces or quotes: what API keys are, and safe inside the quoted
/// `security -i` and curl config lines.
pub fn key_ok(k: &str) -> bool {
    (1..=MAX_KEY).contains(&k.len()) && k.chars().all(|c| c.is_ascii_graphic() && c != '"' && c != '\'' && c != '\\')
}

/// `<url>/chat/completions`, with one slash between.
pub fn endpoint(url: &str) -> String {
    format!("{}/chat/completions", url.trim_end_matches('/'))
}

pub fn body(model: &str, system: &str, user: &str, max_tokens: u32) -> Value {
    json!({"model": model, "stream": false, "max_tokens": max_tokens, "temperature": 0,
           "messages": [{"role": "system", "content": system}, {"role": "user", "content": user}]})
}

/// The answer text of a chat completion, or the error key.
pub fn answer(reply: &Value) -> Result<String, &'static str> {
    if !reply["error"].is_null() {
        return Err("failed");
    }
    let text = reply["choices"][0]["message"]["content"].as_str().ok_or("failed")?;
    if text.trim().is_empty() { Err("empty") } else { Ok(text.to_string()) }
}

/// A string as one double-quoted curl config value.
fn quoted(s: &str) -> String {
    format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""))
}

/// The curl config the request runs with: what goes on curl's stdin.
pub fn curl_config(url: &str, key: Option<&str>, body: &Value, timeout: Duration) -> String {
    let mut c = format!("url = {}\n", quoted(&endpoint(url)));
    c.push_str("request = \"POST\"\nheader = \"Content-Type: application/json\"\n");
    if let Some(k) = key.filter(|k| key_ok(k)) {
        c.push_str(&format!("header = {}\n", quoted(&format!("Authorization: Bearer {k}"))));
    }
    c.push_str(&format!("max-time = {}\n", timeout.as_secs().max(1)));
    c.push_str(&format!("data-binary = {}\n", quoted(&body.to_string())));
    c
}

/// One chat completion from the person's endpoint. Blocks for up to `timeout`.
pub fn complete(url: &str, model: &str, system: &str, user: &str, max_tokens: u32, timeout: Duration) -> Result<String, &'static str> {
    if url.is_empty() || !url_ok(url) {
        return Err("chatnourl");
    }
    if model.is_empty() || !model_ok(model) {
        return Err("chatnomodel");
    }
    let key = key_get();
    let config = curl_config(url, key.as_deref(), &body(model, system, user, max_tokens), timeout);
    // --proto keeps a redirect from leaving https (or the http local server) for anything else.
    let mut child = Command::new("/usr/bin/curl")
        .args(["-sS", "--proto", "=https,http", "--proto-redir", "=https", "-K", "-"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| "chatoff")?;
    child.stdin.take().ok_or("chatoff")?.write_all(config.as_bytes()).map_err(|_| "chatoff")?;
    let out = child.wait_with_output().map_err(|_| "chatoff")?;
    match out.status.code() {
        Some(0) => {}
        Some(28) => return Err("timeout"),
        _ => return Err("chatoff"),
    }
    let reply: Value = serde_json::from_slice(&out.stdout).map_err(|_| "failed")?;
    answer(&reply)
}

// -- the key, in the login Keychain --------------------------------------------------------------

pub fn key_get() -> Option<String> {
    if cfg!(not(target_os = "macos")) {
        return None;
    }
    let out = Command::new("/usr/bin/security")
        .args(["find-generic-password", "-s", KEYCHAIN_SERVICE, "-a", KEYCHAIN_ACCOUNT, "-w"])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    let k = String::from_utf8_lossy(&out.stdout).trim().to_string();
    (out.status.success() && key_ok(&k)).then_some(k)
}

pub fn key_saved() -> bool {
    key_get().is_some()
}

/// Saves the key, or removes it when `key` is empty.
pub fn key_set(key: &str) -> Result<(), String> {
    if cfg!(not(target_os = "macos")) {
        return Err("The Keychain is only on a Mac.".into());
    }
    let line = if key.is_empty() {
        format!("delete-generic-password -s {KEYCHAIN_SERVICE} -a {KEYCHAIN_ACCOUNT}\n")
    } else if key_ok(key) {
        format!("add-generic-password -U -s {KEYCHAIN_SERVICE} -a {KEYCHAIN_ACCOUNT} -w \"{key}\"\n")
    } else {
        return Err("That doesn't look like an API key.".into());
    };
    let mut child = Command::new("/usr/bin/security").arg("-i").stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::null()).spawn().map_err(|e| e.to_string())?;
    child.stdin.take().ok_or("no stdin")?.write_all(line.as_bytes()).map_err(|e| e.to_string())?;
    child.wait().map_err(|e| e.to_string())?;
    if key.is_empty() || key_saved() { Ok(()) } else { Err("Couldn't save the key in the Keychain.".into()) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls_are_https_or_this_mac() {
        for ok in ["", "https://api.example.com/v1", "https://example.com:8443/openai/v1/", "http://127.0.0.1:1234/v1", "http://localhost:11434/v1"] {
            assert!(url_ok(ok), "{ok}");
        }
        for bad in ["http://api.example.com/v1", "ftp://x", "https://", "https://u:p@x.com/v1", "https://x.com/v1?k=1", "https://x.com/\"", "https://x.com/ v1", "file:///etc"] {
            assert!(!url_ok(bad), "{bad}");
        }
        assert_eq!(endpoint("https://x.com/v1/"), "https://x.com/v1/chat/completions");
    }

    #[test]
    fn the_key_never_goes_on_argv_and_is_quoted_safely() {
        let c = curl_config("https://x.com/v1", Some("sk-abc_123"), &body("m", "sys", "say \"hi\"\\n", 8), Duration::from_secs(9));
        assert!(c.contains("header = \"Authorization: Bearer sk-abc_123\"\n"));
        assert!(c.contains("url = \"https://x.com/v1/chat/completions\"\n") && c.contains("max-time = 9\n"));
        let data = c.lines().find_map(|l| l.strip_prefix("data-binary = ")).unwrap();
        let unquoted = data[1..data.len() - 1].replace("\\\"", "\"").replace("\\\\", "\\");
        let v: Value = serde_json::from_str(&unquoted).unwrap();
        assert_eq!(v["messages"][1]["content"], "say \"hi\"\\n");
        assert!(!curl_config("https://x.com/v1", Some("bad key"), &json!({}), Duration::from_secs(1)).contains("Authorization"));
        assert!(!curl_config("https://x.com/v1", None, &json!({}), Duration::from_secs(1)).contains("Authorization"));
        assert!(key_ok("sk-proj-AbC.123_x") && !key_ok("") && !key_ok("a b") && !key_ok("a\"b") && !key_ok(&"k".repeat(MAX_KEY + 1)));
    }

    #[test]
    fn answers_and_errors() {
        assert_eq!(answer(&json!({"choices": [{"message": {"content": "next words"}}]})), Ok("next words".into()));
        assert_eq!(answer(&json!({"choices": [{"message": {"content": " "}}]})), Err("empty"));
        assert_eq!(answer(&json!({"error": {"message": "bad key"}})), Err("failed"));
        assert_eq!(complete("", "m", "", "", 8, Duration::from_secs(1)), Err("chatnourl"));
        assert_eq!(complete("https://x.com/v1", "", "", "", 8, Duration::from_secs(1)), Err("chatnomodel"));
    }
}
