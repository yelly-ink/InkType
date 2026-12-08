//! Where a selection came from: app, window title, page URL, local file, and whether the window
//! is private. Port of `context_from` and its helpers in the 0.8.0 `backend/handoff.py`. Read
//! through Accessibility only (AXURL, AXTitle, AXDocument), so no Automation prompt appears.
//! Titles and URLs are untrusted text; they are cleaned to one line and never parsed as markup.

use regex::Regex;
use serde_json::{json, Value};
use std::sync::OnceLock;

/// Browsers whose focused web area carries the page URL, by bundle id.
pub const BROWSERS: &[&str] = &[
    "com.apple.Safari", "com.apple.SafariTechnologyPreview", "com.google.Chrome", "com.google.Chrome.canary",
    "com.microsoft.edgemac", "org.mozilla.firefox", "com.brave.Browser", "company.thebrowser.Browser",
];
const MAX_TITLE: usize = 200;
const MAX_URL: usize = 2000;

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Place {
    pub app: String,
    pub title: String,
    pub url: String,
    pub file: String,
    pub private: bool,
}

impl Place {
    pub fn to_value(&self) -> Value {
        json!({"app": self.app, "title": self.title, "url": self.url, "file": self.file, "private": self.private})
    }
}

/// Words a private window's title carries in these browsers, in English and the most common UI languages.
// shortcut: Accessibility exposes no private-mode flag, so this reads the localized title, and a
// page title with "private" in it also counts (the safe direction: its URL is left out). A UI
// language not listed here is not detected; add its word when one is reported.
fn private_words() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    R.get_or_init(|| {
        Regex::new(r"(?i)\b(incognito|inprivate|private|privat|privado|privada|privé|privée|privato|inkognito|anonym)\b|無痕|无痕|隐身|隱私|시크릿|シークレット|プライベート").unwrap()
    })
}

/// One line, no control characters: a title can't start a new line of a message.
fn clean(text: &str, cap: usize) -> String {
    let s: String = text.chars().map(|c| if (c as u32) < 0x20 || c == '\u{7f}' { ' ' } else { c }).collect();
    s.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(cap).collect()
}

/// (scheme lower-cased, netloc, path) the way Python's `urlsplit` cuts them; None for no scheme.
fn split(url: &str) -> Option<(String, String, String)> {
    let colon = url.find(':')?;
    let scheme = &url[..colon];
    let mut chars = scheme.chars();
    if !chars.next().is_some_and(|c| c.is_ascii_alphabetic()) || !chars.all(|c| c.is_ascii_alphanumeric() || "+-.".contains(c)) {
        return None;
    }
    let rest = &url[colon + 1..];
    let (netloc, after) = match rest.strip_prefix("//") {
        Some(r) => {
            let end = r.find(['/', '?', '#']).unwrap_or(r.len());
            (&r[..end], &r[end..])
        }
        None => ("", rest),
    };
    let path = &after[..after.find(['?', '#']).unwrap_or(after.len())];
    Some((scheme.to_ascii_lowercase(), netloc.to_string(), path.to_string()))
}

/// `url` when it is an http(s) or file URL without credentials, else "".
pub fn safe_url(url: &str) -> String {
    let s = clean(url, MAX_URL);
    match split(&s) {
        Some((scheme, netloc, _)) if matches!(scheme.as_str(), "http" | "https" | "file") && !netloc.contains('@') => s,
        _ => String::new(),
    }
}

fn unquote(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() {
            let hex = |c: u8| (c as char).to_digit(16);
            if let (Some(h), Some(l)) = (hex(b[i + 1]), hex(b[i + 2])) {
                out.push((h * 16 + l) as u8);
                i += 3;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// The absolute local path a file:// URL names (percent-decoded, no host), else "". A path with a
/// control character is refused, not cleaned: a changed path names another file.
pub fn file_path(url: &str) -> String {
    if url.chars().count() > MAX_URL {
        return String::new();
    }
    match split(url) {
        Some((scheme, netloc, path)) if scheme == "file" && (netloc.is_empty() || netloc == "localhost") => {
            let p = unquote(&path);
            let bad = p.chars().any(|c| (c as u32) < 0x20 || matches!(c, '\u{7f}' | '\u{85}' | '\u{2028}' | '\u{2029}'));
            if p.starts_with('/') && !bad { p } else { String::new() }
        }
        _ => String::new(),
    }
}

/// The context to send, from what Accessibility gave. `file` is the local path of the app's
/// document, or of a browser's file:// page.
pub fn context_from(app: &str, bundle: &str, title: &str, url: &str, document: &str) -> Place {
    let t = clean(title, MAX_TITLE);
    let browser = BROWSERS.contains(&bundle);
    let private = browser && private_words().is_match(&t);
    let app = clean(app, 120);
    Place {
        app: if app.is_empty() { "the app".into() } else { app },
        url: if !browser || private { String::new() } else { safe_url(url) },
        file: if private { String::new() } else { file_path(if browser { url } else { document }) },
        title: t,
        private,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn golden_context() {
        let g: Value = serde_json::from_str(&crate::core::fixture("golden/golden.json")).unwrap();
        for c in g["context_from"].as_array().unwrap() {
            let s = |k: &str| c[k].as_str().unwrap_or("").to_string();
            let got = context_from(&s("app"), &s("bundle"), &s("title"), &s("url"), &s("document"));
            assert_eq!(got.to_value(), c["context"], "{c}");
        }
    }

    #[test]
    fn urls() {
        assert_eq!(safe_url("https://user:pw@a.com/x"), "");
        assert_eq!(safe_url("ftp://a.com"), "");
        assert_eq!(file_path("file:///a%20b/c.txt"), "/a b/c.txt");
        assert_eq!(file_path("file://host/a"), "");
        assert_eq!(file_path("file:///a%0Ab"), "");
        assert_eq!(file_path("file:///a%2"), "/a%2");
    }
}
