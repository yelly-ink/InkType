//! Text checks the typist runs before asking any model: is it code, does it hold a secret, and
//! the answer without a fence or quotes around it. Pure functions only. Port of the 0.8.0
//! `backend/actions.py`; `golden/golden.json` holds the Python's own outputs, which the tests
//! below must match.

use regex::Regex;
use std::sync::OnceLock;

/// Front apps whose selections are code regardless of how the text looks.
const CODE_BUNDLES: &[&str] = &[
    "com.microsoft.VSCode", "com.microsoft.VSCodeInsiders", "com.visualstudio.code.oss", "com.todesktop.230313mzl4w4u92",
    "com.apple.dt.Xcode", "com.sublimetext.4", "dev.zed.Zed",
    "com.apple.Terminal", "com.googlecode.iterm2", "dev.warp.Warp-Stable", "com.mitchellh.ghostty", "net.kovidgoyal.kitty",
];
const CODE_BUNDLE_PREFIXES: &[&str] = &["com.jetbrains.", "com.google.android.studio"];

/// Commands whose name is not an English word, so a short line starting with one is a command.
const SHELL_TOOLS: &[&str] = &[
    "git", "npm", "npx", "pnpm", "yarn", "node", "python", "python3", "pip", "pip3", "brew", "docker", "kubectl", "aws",
    "ssh", "scp", "sudo", "cargo", "rustc", "mvn", "gradle", "kinit", "curl", "wget", "grep", "sed", "awk", "ls", "mkdir", "chmod", "chown", "rm", "mv", "cp",
    "tar", "unzip", "jq", "cd",
];

fn re(cell: &'static OnceLock<Regex>, pat: &str) -> &'static Regex {
    cell.get_or_init(|| Regex::new(pat).expect("static regex"))
}

fn keywords() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    re(&R, r"\b(def|class|return|import|from|function|const|let|var|if|else|elif|for|while|public|private|static|void|int|func|fn|struct|impl|package|namespace|async|await|try|catch|except|lambda|raise|throw|SELECT|FROM|WHERE)\b")
}
fn symbols() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    re(&R, r"[{}\[\]=<>]|;|=>|->|::|\w\(")
}
fn prose_semicolon() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    re(&R, r"^\s+[a-z]")
}
fn indent() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    re(&R, r"^(\t| {2,})\S")
}
fn prompt() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    re(&R, r"^[$%] \S")
}
fn shell_syntax() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    re(&R, r"(^|\s)--?\w|[|&<>/~]")
}
/// Lines that are code by how they start: imports, includes, comments, fences, stack traces.
fn code_start() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    re(&R, r#"^(import [\w.]+|from [\w.]+ import |#include\b|package [\w.]+;?$|using [\w.]+;|// |/\*|\*/|#!|```|Traceback \(most recent call last\)|File ".+", line \d+|\w+(Error|Exception): |at [\w.$]+\()"#)
}
/// A code browser's selection starts each line with its number.
fn line_number() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    re(&R, r"^\s*\d{1,5}(\t| {2,})")
}
fn inline_code() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    re(&R, r"`[^`\n]+`")
}
/// Footnote marks: "list.[14]", "ft[b]", "[citation needed]" on Wikipedia and most reference pages.
fn footnote() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    re(&R, r"\[(?:\d{1,3}|[a-z]|citation needed|note \d{1,3})\]")
}

/// A line of sentences: 8 words or more with a sentence end in it, after footnote marks are dropped.
fn without_footnotes(s: &str) -> Option<String> {
    let t = footnote().replace_all(s, "");
    let t = t.trim();
    let sentence = t.contains(". ") || t.ends_with(['.', '!', '?', '"', '\u{201d}', ')']);
    (t.split_whitespace().count() >= 8 && sentence && t.len() < s.trim().len()).then(|| t.to_string())
}
fn secrets() -> &'static [Regex; 3] {
    static R: OnceLock<[Regex; 3]> = OnceLock::new();
    R.get_or_init(|| {
        [
            Regex::new(r"\b(AKIA|ASIA)[0-9A-Z]{16}\b").unwrap(),
            Regex::new(r"-----BEGIN [A-Z ]*PRIVATE KEY-----").unwrap(),
            Regex::new(r#"(?i)\b(password|passwd|pwd|secret|token|api[_-]?key|access[_-]?key)\b\s*[:=]\s*['"]?[^\s'"]{12,}"#).unwrap(),
        ]
    })
}

fn symbol_count(s: &str) -> usize {
    symbols().find_iter(s).filter(|m| !(m.as_str() == ";" && prose_semicolon().is_match(&s[m.end()..]))).count()
}

/// A command line: a prompt, or a known tool with flags, paths or pipes, or a few bare words, and no sentence ending.
pub fn shell_line(s: &str) -> bool {
    if prompt().is_match(s) {
        return true;
    }
    let words: Vec<&str> = s.split_whitespace().collect();
    if words.is_empty() || !SHELL_TOOLS.contains(&words[0]) || s.ends_with(['.', '!', '?', ',']) || s.contains(", ") {
        return false;
    }
    shell_syntax().is_match(s) || words.len() <= 4
}

/// A keyword alone is not code ("for the Seattle warehouse"); it needs syntax or indentation with it.
pub fn code_line(line: &str) -> bool {
    let stripped = line_number().replace(line, "").into_owned();
    let mut line = stripped;
    let mut s = line.trim().to_string();
    if shell_line(&s) || code_start().is_match(&s) {
        return true;
    }
    // Prose with `inline code` is judged on its words, so a backticked foo() or rows[] doesn't make it code.
    if inline_code().is_match(&s) && inline_code().replace_all(&s, "").split_whitespace().count() >= 3 {
        s = inline_code().replace_all(&s, "x").into_owned();
        line = s.clone();
    }
    // Footnote marks in prose aren't index brackets: two of them made a Wikipedia paragraph code.
    if let Some(t) = without_footnotes(&s) {
        s = t;
    }
    let n = symbol_count(&s);
    let indented = indent().is_match(&line);
    if s.ends_with(';') || s.ends_with('{') || s.ends_with('}') || n >= 2 {
        return true;
    }
    keywords().is_match(&s) && (n >= 1 || s.ends_with(':') || indented)
}

/// Share of non-blank lines that look like code.
pub fn code_score(text: &str) -> f64 {
    let lines: Vec<&str> = text.split('\n').filter(|l| !l.trim().is_empty()).collect();
    if lines.is_empty() {
        return 0.0;
    }
    lines.iter().filter(|l| code_line(l)).count() as f64 / lines.len() as f64
}

/// "code" or "text" for a selection, from the app it came from or its shape.
pub fn classify(text: &str, bundle_id: &str) -> &'static str {
    let known = CODE_BUNDLES.contains(&bundle_id) || (!bundle_id.is_empty() && CODE_BUNDLE_PREFIXES.iter().any(|p| bundle_id.starts_with(p)));
    if known || code_score(text) >= 0.6 {
        "code"
    } else {
        "text"
    }
}

pub fn has_secret(text: &str) -> bool {
    secrets().iter().any(|p| p.is_match(text))
}

/// Does a closing fence (`fence`, then only blanks, then end of line) start at byte `i`?
fn closer_at(s: &str, i: usize, fence: &str) -> bool {
    if !s[i..].starts_with(fence) {
        return false;
    }
    let rest = s[i + fence.len()..].trim_start_matches([' ', '\t']);
    rest.is_empty() || rest.starts_with('\n')
}

/// The fenced code blocks in an answer, in order, without their fences.
/// Same matches as the Python regex ``^(`{3,})[^\n`]*\n(.*?)\n?\1[ \t]*$`` (multiline, dot-all).
pub fn code_blocks(markdown: &str) -> Vec<String> {
    let s = markdown;
    let mut out = Vec::new();
    let mut pos = 0usize; // the next line start to look at
    while pos <= s.len() {
        let line_end = s[pos..].find('\n').map(|n| pos + n);
        let line = &s[pos..line_end.unwrap_or(s.len())];
        let ticks = line.len() - line.trim_start_matches('`').len();
        let next = line_end.map(|e| e + 1);
        if ticks >= 3 && !line[ticks..].contains('`') && line_end.is_some() {
            let fence = &line[..ticks];
            let body_start = line_end.unwrap() + 1;
            let mut found = None;
            let mut j = body_start;
            while j <= s.len() {
                if closer_at(s, j, fence) {
                    found = Some((j, j));
                    break;
                }
                if s[j..].starts_with('\n') && closer_at(s, j + 1, fence) {
                    found = Some((j, j + 1));
                    break;
                }
                match s[j..].chars().next() {
                    Some(c) => j += c.len_utf8(),
                    None => break,
                }
            }
            if let Some((body_end, close_at)) = found {
                out.push(s[body_start..body_end].to_string());
                // Resume at the next line start after the closing fence's line.
                let after = close_at + fence.len();
                match s[after..].find('\n') {
                    Some(n) => {
                        pos = after + n + 1;
                        continue;
                    }
                    None => break,
                }
            }
        }
        match next {
            Some(n) => pos = n,
            None => break,
        }
    }
    out
}

/// Prose without a fence or quotes wrapped around all of it.
pub fn strip_wrapping(text: &str) -> String {
    let mut s = text.trim().to_string();
    let blocks = code_blocks(&s);
    if blocks.len() == 1 && s.starts_with("```") && s.ends_with("```") {
        s = blocks[0].clone();
    }
    let mut chars = s.chars();
    if let (Some(first), Some(last)) = (chars.next(), s.chars().next_back()) {
        if s.chars().count() >= 2 && (first == '"' || first == '\u{201c}') && (last == '"' || last == '\u{201d}') {
            let inner: String = s.chars().skip(1).take(s.chars().count() - 2).collect();
            if !inner.contains(['"', '\u{201c}', '\u{201d}']) {
                s = inner;
            }
        }
    }
    s.trim().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;

    #[test]
    fn footnote_marks_in_prose_are_not_code() {
        let wiki = [
            "Due to its high probability of an eruption in the near future and proximity to a major urban area, Mount Rainier is considered one of the most dangerous volcanoes in the world, and it is on the Decade Volcano list.[14] The large amount of glacial ice means that Mount Rainier could produce massive lahars that could threaten the entire Puyallup River valley and other river valleys draining Mount Rainier, including the Carbon, White, Nisqually, and Cowlitz (above Riffe Lake).[15] According to the United States Geological Survey's 2008 report, \"about 80,000 people and their homes are at risk in Mount Rainier's lahar-hazard zones.\"[16]",
            "Mount Rainier, also known as Tahoma,[a] is a large, active stratovolcano in the Cascade Range of the Pacific Northwest in the United States. At 14,406 ft[b] (4,391 m) it is the highest mountain in the U.S. state of Washington.[3]",
            "Between 1950 and 2022, 471,792 people attempted to climb Mount Rainier according to NPS statistics.[17][18][citation needed]",
        ];
        for t in wiki {
            assert_eq!(classify(t, "com.google.Chrome"), "text", "{t}");
        }
        for code in ["total = values[1] + values[2] + values[3] + values[4] + values[5] + values[6]", "rows[0] = first;", "if (a[1] > b[2]) {", "return [x[0] for x in pairs if x[1]]"] {
            assert_eq!(classify(code, "com.google.Chrome"), "code", "{code}");
        }
    }

    #[test]
    fn known_editor_is_code_even_for_prose() {
        assert_eq!(classify("just a sentence", "com.microsoft.VSCode"), "code");
        assert_eq!(classify("just a sentence", "com.jetbrains.intellij"), "code");
    }

    #[test]
    fn shape() {
        let code = "def page(rows, n):\n    for i in range(len(rows) - 1):\n        yield rows[i]\n";
        assert_eq!(classify(code, ""), "code");
        assert_eq!(classify("if x {\n  return y;\n}", ""), "code");
        assert_eq!(classify("The shipment is late because the carrier has no trucks.", ""), "text");
        assert_eq!(classify("Hi team,\n\nThanks for the review. I'll look tomorrow.\n", ""), "text");
        // Keywords inside prose are not code.
        assert_eq!(classify("Our weekly forecast for the Seattle warehouse looks stable, but if trucks are late, call me.", ""), "text");
        assert_eq!(classify("Use the helper (see the wiki) for this.", ""), "text");
        assert_eq!(classify("SELECT id FROM orders WHERE qty > 0;", ""), "code");
        assert_eq!(classify("x = compute(a, b)", ""), "code");
    }

    // TranslateTest
    #[test]
    fn secret_hits() {
        assert!(has_secret("key = AKIAABCDEFGHIJKLMNOP"));
        assert!(has_secret("-----BEGIN RSA PRIVATE KEY-----\nabc"));
        assert!(has_secret("password = 'hunter2hunter2xx'"));
        assert!(has_secret("API_KEY: \"0123456789abcdef0123\""));
    }

    #[test]
    fn secret_misses() {
        assert!(!has_secret("the password field is empty"));
        assert!(!has_secret("token = x"));
        assert!(!has_secret("def add(a, b): return a + b"));
    }

    // BlocksTest
    #[test]
    fn block_counts() {
        assert!(code_blocks("no code here").is_empty());
        assert_eq!(code_blocks("```python\nx = 1\n```"), vec!["x = 1"]);
        assert_eq!(code_blocks("a\n```\nx\n```\nb\n```js\ny\n```"), vec!["x", "y"]);
    }

    #[test]
    fn wrapping_fences_and_quotes_come_off() {
        assert_eq!(strip_wrapping("```\nThe truck is late.\n```"), "The truck is late.");
        assert_eq!(strip_wrapping("\u{201c}The truck is late.\u{201d}"), "The truck is late.");
        assert_eq!(strip_wrapping("\"a\" and \"b\""), "\"a\" and \"b\"", "quotes inside stay");
    }

    // Golden: the 0.8.0 Python's own outputs, recorded once into golden/golden.json.
    fn golden() -> &'static Value {
        static G: OnceLock<Value> = OnceLock::new();
        G.get_or_init(|| serde_json::from_str(&crate::core::fixture("golden/golden.json")).unwrap())
    }
    fn s<'a>(v: &'a Value, k: &str) -> &'a str {
        v[k].as_str().unwrap_or("")
    }

    #[test]
    fn golden_classify_and_lines() {
        for c in golden()["classify"].as_array().unwrap() {
            assert_eq!(classify(s(c, "text"), s(c, "bundle")), s(c, "kind"), "{c}");
            assert!((code_score(s(c, "text")) - c["code_score"].as_f64().unwrap()).abs() < 1e-9, "{c}");
        }
        for c in golden()["code_line"].as_array().unwrap() {
            assert_eq!(code_line(s(c, "line")), c["code"].as_bool().unwrap(), "{c}");
        }
        for c in golden()["has_secret"].as_array().unwrap() {
            assert_eq!(has_secret(s(c, "text")), c["secret"].as_bool().unwrap(), "{c}");
        }
    }
}
