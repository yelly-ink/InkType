//! Typing suggestions (M5, tauri-plan.md section 14): grey text at the caret while you type, Tab
//! takes it, Esc dismisses it. Off until `typing.enabled` is switched on, and then in every app and
//! site except those on `typing.off`.
//!
//! How typing is watched, with no new permission: no keyboard hook, no CGEventTap and no Input
//! Monitoring. As in core/tap.rs, a thread reads the session's seconds since the last key and the
//! last click (CGEventSourceSecondsSinceLastEventType), which says that a key went down, never which.
//! After a pause it reads the focused field once through Accessibility, the grant the card already
//! has. Tab and Esc are taken from the system only while a suggestion shows, as bare global hotkeys,
//! so they reach the app at every other moment.
//!
//! Hard guards, none of which a setting turns off: Secure Input, password fields, private windows,
//! terminals and password managers, Typist itself. Only the text before the caret is used,
//! at most PREFIX_CHARS, and the secret check runs before any model call. Typed and suggested text
//! stay in memory: nothing here writes a file, a log line, a metric or a hand-off (a test scans this
//! file for that), and the status the Settings page shows holds a reason word and numbers only.

use super::local;
use super::rewrite::{engine, trigger, trigger::Found};
use super::settings;
use super::typing_stats::Event;
use serde_json::{json, Value};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

pub const PREFIX_CHARS: usize = 1000;
/// Text after the caret a suggestion looks at.
const SUGGEST_AFTER: usize = 200;
/// Text before the caret one look reads: enough for the longest ;; span and its context.
const REWRITE_BEFORE: usize = trigger::SPAN_MAX + engine::BEFORE_CHARS;
/// After a lone `;` the next look comes this soon, so a second `;` typed after a beat is caught
/// without waiting out the full typing pause.
pub const MARK_PAUSE_S: f64 = 0.12;
/// Words before the caret needed before anything is asked.
const MIN_WORDS: usize = 3;
/// How long a suggestion is, in words (two CJK characters count as one). A phrase has at least
/// PHRASE_MIN words and ends at the first natural break from there: the end of a sentence, a
/// clause mark (, ; :) or the model stopping. A single word only when it ends the sentence. Never
/// more than PHRASE_MAX words or one sentence. Most come out at 2-6 words because clause marks
/// come that often; with no break by PHRASE_MAX the phrase is cut back to its last content word.
pub const PHRASE_MIN: usize = 2;
pub const PHRASE_MAX: usize = 12;
/// Below this mean token log-probability the model is guessing, and nothing is shown.
// shortcut: one floor for every model, set from the qwen2.5:1.5b bench (typing-phrase/result.md);
// give it per model if other models are offered.
pub const CONFIDENCE_FLOOR: f64 = -2.2;
const POLL: Duration = Duration::from_millis(25);
/// While typing suggestions are off the watch looks this often; while on it checks settings.json
/// for a change this often, so leaving Lab stops suggestions within about a second.
const OFF_TICK: Duration = Duration::from_secs(1);
const SETTINGS_EVERY: Duration = Duration::from_secs(1);
/// How long Ollama keeps the model loaded after the last suggestion. A loaded qwen2.5:1.5b holds
/// about 1.95 GB; a cold start after an unload is measured in typing-perf/result.md.
pub const KEEP_ALIVE: &str = "2m";
/// Esc dismisses the suggestion and keeps that app quiet this long.
pub const ESC_PAUSE_S: f64 = 5.0;
/// A suggestion nobody acted on goes away after this long.
const SHOWN_MAX_S: f64 = 20.0;
pub use super::typing_apps::apps_ok;
use super::typing_apps::{app_listed, site_listed};

/// Never, whatever the list says: terminals (a suggestion would be shell input), password managers,
/// Keychain Access, remote desktops, and Typist itself.
pub const DENY: &[&str] = &[
    "com.apple.Terminal", "com.googlecode.iterm2", "dev.warp.Warp-Stable", "dev.warp.Warp", "com.mitchellh.ghostty",
    "net.kovidgoyal.kitty", "io.alacritty", "co.zeit.hyper",
    "com.1password.1password", "com.agilebits.onepassword7", "com.agilebits.onepassword-osx", "com.bitwarden.desktop",
    "com.lastpass.LastPass", "com.dashlane.dashlanephonefinal", "com.dashlane.Dashlane", "org.keepassxc.keepassxc",
    "in.sinew.Enpass-Desktop", "com.apple.keychainaccess", "com.apple.Passwords", "com.microsoft.rdc.macos",
    "ink.yelly.typist",
];

/// Before anything is read: may this app's field be looked at? `off` is the person's list of
/// apps and sites to stay out of; a browser's sites are checked after the read, by host.
pub fn app_may(off: &str, app: &str) -> Result<(), &'static str> {
    if DENY.contains(&app) {
        return Err("denied");
    }
    if app_listed(off, app) {
        return Err("offhere");
    }
    Ok(())
}

/// Where the caret is, as the read found it.
pub struct Where<'a> {
    pub app: &'a str,
    pub browser: bool,
    pub host: &'a str,
    pub private: bool,
}

/// After the read: why no suggestion goes out here, or Ok. The hard guards come first, so no
/// list turns them off.
pub fn refused(off: &str, w: &Where, secure_input: bool) -> Result<(), &'static str> {
    if secure_input {
        return Err("secure");
    }
    app_may(off, w.app)?;
    if w.private {
        return Err("private");
    }
    if w.browser && site_listed(off, w.host) {
        return Err("offhere");
    }
    Ok(())
}

/// The text a completion continues, or why none is asked for. `after` is only looked at, never sent.
pub fn prefix_for(before: &str, after: &str) -> Result<String, &'static str> {
    // Mid-word with letters after the caret: a continuation would split the word.
    if before.chars().last().is_some_and(char::is_alphanumeric) && after.chars().next().is_some_and(char::is_alphanumeric) {
        return Err("midword");
    }
    // shortcut: suggestions only at the end of a line, so the grey text never covers text after
    // the caret; mid-line completion is M7.
    if !after.split('\n').next().unwrap_or("").trim().is_empty() {
        return Err("midline");
    }
    let n = before.chars().count();
    let p: String = before.chars().skip(n.saturating_sub(PREFIX_CHARS)).collect();
    if word_count(&p) < MIN_WORDS {
        return Err("short");
    }
    if super::actions::has_secret(&p) {
        return Err("secret");
    }
    Ok(p)
}

/// An instruction-tuned model sometimes starts its reply with the end of the text it was given:
/// that part is dropped. Quotes around the whole reply go too.
pub fn without_echo(prefix: &str, reply: &str) -> String {
    let r = reply.trim_start_matches(['\n', '\r']);
    let r = r.strip_prefix('"').and_then(|x| x.strip_suffix('"')).unwrap_or(r);
    let p = prefix.trim_end();
    let pc: Vec<char> = p.chars().collect();
    let rc: Vec<char> = r.chars().collect();
    // The longest tail of the prefix, 4 characters or more, that the reply starts with.
    let longest = (4..=pc.len().min(rc.len())).rev().find(|&n| rc[..n] == pc[pc.len() - n..]);
    match longest {
        Some(n) => rc[n..].iter().collect(),
        None => r.to_string(),
    }
}

/// A model reply that lost its leading space ("review" after "next step is to") gets it back.
pub fn joined(prefix: &str, cont: &str) -> String {
    // Chinese and Japanese put no space between words.
    let cjk = prefix.chars().last().is_some_and(cjk) || cont.chars().next().is_some_and(cjk);
    let needs = !cjk && !prefix.ends_with(char::is_whitespace) && cont.chars().next().is_some_and(char::is_alphanumeric);
    if needs { format!(" {cont}") } else { cont.to_string() }
}

fn cjk(c: char) -> bool {
    matches!(c, '\u{3040}'..='\u{30ff}' | '\u{3400}'..='\u{9fff}' | '\u{ac00}'..='\u{d7af}')
}

fn piece_words(w: &str) -> usize {
    w.chars().filter(|c| cjk(*c)).count().div_ceil(2) + usize::from(w.chars().any(|c| c.is_alphanumeric() && !cjk(c)))
}

/// Words in `s`: whitespace-separated words, and two CJK characters as one word.
pub fn word_count(s: &str) -> usize {
    s.split_whitespace().map(piece_words).sum()
}

/// `s` cut into the steps a phrase grows by and word-accept takes: leading whitespace, then one
/// word (or two CJK characters), then the punctuation that closes it.
pub fn pieces(s: &str) -> Vec<&str> {
    let cs: Vec<(usize, char)> = s.char_indices().collect();
    let at = |i: usize| cs.get(i).map_or(s.len(), |c| c.0);
    let (mut out, mut i) = (Vec::new(), 0);
    while i < cs.len() {
        let start = i;
        while i < cs.len() && cs[i].1.is_whitespace() {
            i += 1;
        }
        if i < cs.len() && cjk(cs[i].1) {
            let stop = i + 2;
            while i < cs.len() && i < stop && cjk(cs[i].1) {
                i += 1;
            }
        } else {
            // A mark inside a word ("e.g", "3.5", "2019-2020") stays in it.
            while i < cs.len() && !cs[i].1.is_whitespace() && !cjk(cs[i].1) {
                let next_alnum = cs.get(i + 1).is_some_and(|c| c.1.is_alphanumeric());
                if ".!?,;:".contains(cs[i].1) && !next_alnum && i > 0 {
                    break;
                }
                i += 1;
            }
        }
        // The punctuation that closes the piece, ending after a sentence or clause mark (and any
        // marks or closing quotes right after it), so "。____" is two pieces.
        let mut marked = false;
        while i < cs.len() && !cs[i].1.is_whitespace() && !cs[i].1.is_alphanumeric() && !cjk(cs[i].1) {
            let c = cs[i].1;
            let mark = ".!?。！？…,;:，；：、".contains(c);
            if marked && !mark && !"\"')]”’）」".contains(c) {
                break;
            }
            marked |= mark;
            i += 1;
        }
        out.push(&s[at(start)..at(i)]);
    }
    out
}

const ABBREVIATIONS: &[&str] = &["mr.", "mrs.", "ms.", "dr.", "e.g.", "i.e.", "vs.", "etc.", "st.", "no.", "approx."];
/// Words a phrase should not end on: cut back past them when it has no natural break.
const DANGLING: &[&str] = &[
    "the", "a", "an", "to", "of", "and", "or", "but", "for", "with", "in", "on", "at", "by", "from", "that", "which", "who",
    "as", "is", "are", "was", "were", "be", "will", "would", "can", "could", "should", "my", "your", "our", "their", "his",
    "her", "its", "this", "these", "those", "than", "if", "so", "not", "into", "about", "after", "before", "i", "we", "you",
];

fn closing(w: &str) -> &str {
    w.trim_end_matches(['"', '\'', ')', ']', '”', '’', '）', '」'])
}

fn sentence_end(w: &str) -> bool {
    let w = closing(w.trim());
    w.ends_with(['.', '!', '?', '。', '！', '？', '…']) && !ABBREVIATIONS.contains(&w.to_lowercase().as_str())
}

fn clause_end(w: &str) -> bool {
    closing(w.trim()).ends_with([',', ';', ':', '，', '；', '：', '、', '—'])
}

/// How the model's output ended.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum End {
    /// Still streaming: the last piece may still grow.
    Streaming,
    /// The model stopped by itself (end of text or a new line).
    Stopped,
    /// The token limit cut it off.
    Cut,
}

/// A continuation from the model that re-types the word being typed (" purchase" after "purch")
/// becomes the rest of that word ("ase").
pub fn mended(prefix: &str, cont: &str) -> String {
    let partial: String = prefix.chars().rev().take_while(|c| c.is_alphanumeric() && !cjk(*c)).collect::<Vec<_>>().into_iter().rev().collect();
    let word = cont.trim_start();
    // Under 3 letters ("to", "I") the typed part is more likely a whole word than a start.
    if partial.chars().count() < 3 || word.len() == cont.len() {
        return cont.to_string();
    }
    match word.get(..partial.len()) {
        Some(head) if head.eq_ignore_ascii_case(&partial) && word[partial.len()..].starts_with(|c: char| c.is_alphanumeric()) => word[partial.len()..].to_string(),
        _ => cont.to_string(),
    }
}

/// The letters of the word being typed at the end of `prefix`, when there are 3 or more (under
/// that the typed part is more likely a whole word), else "".
pub fn healing(prefix: &str) -> &str {
    let n = prefix.chars().rev().take_while(|c| c.is_alphanumeric() && !cjk(*c)).map(char::len_utf8).sum::<usize>();
    let word = &prefix[prefix.len() - n..];
    if word.chars().count() >= 3 && word.len() < prefix.len() { word } else { "" }
}

#[derive(Debug, PartialEq)]
pub enum Healed<'a> {
    /// What the model wrote after the typed letters.
    Rest(&'a str),
    /// Too little yet to tell.
    Wait,
    /// The model's word doesn't start with the typed letters.
    NoMatch,
}

/// The model, asked from before the word, wrote `raw`: the part after the letters typed.
pub fn healed<'a>(partial: &str, raw: &'a str) -> Healed<'a> {
    if partial.is_empty() {
        return Healed::Rest(raw);
    }
    if partial == " " {
        return match raw.strip_prefix(' ') {
            Some(r) => Healed::Rest(r),
            None if raw.is_empty() => Healed::Wait,
            None => Healed::NoMatch,
        };
    }
    let t = raw.trim_start();
    if !raw.starts_with(char::is_whitespace) && !raw.is_empty() {
        return Healed::NoMatch;
    }
    match t.get(..partial.len()) {
        Some(head) if head.eq_ignore_ascii_case(partial) => Healed::Rest(&t[partial.len()..]),
        Some(_) => Healed::NoMatch,
        None if partial.to_lowercase().starts_with(&t.to_lowercase()) => Healed::Wait,
        None => Healed::NoMatch,
    }
}

/// The phrase to show from the model's output so far (its first line), once it is final: at a
/// sentence end, at a clause mark from PHRASE_MIN words, at PHRASE_MAX words, or when the model
/// stopped. None while streaming and not there yet. Without a natural break, trailing words a
/// phrase can't end on ("the", "to") are dropped.
pub fn phrase(prefix: &str, raw: &str, end: End) -> Option<String> {
    let newline = raw.contains('\n');
    let cont = mended(prefix, raw.split('\n').next().unwrap_or(""));
    let ps = pieces(&cont);
    let streaming = end == End::Streaming && !newline;
    let (mut n, mut len) = (0, 0);
    for (i, p) in ps.iter().enumerate() {
        let w = p.trim();
        if w.is_empty() || (streaming && i + 1 == ps.len()) {
            break;
        }
        n += piece_words(w);
        len += p.len();
        if sentence_end(w) || (n >= PHRASE_MIN && clause_end(w)) {
            return Some(cont[..len].to_string());
        }
        if n >= PHRASE_MAX {
            return Some(undangled(&cont[..len]));
        }
    }
    (!streaming).then(|| undangled(&cont[..len]))
}

fn undangled(s: &str) -> String {
    let mut ps = pieces(s);
    while ps.len() > 1 && word_count(&ps.concat()) > PHRASE_MIN && ps.last().is_some_and(|p| DANGLING.contains(&p.trim().to_lowercase().as_str())) {
        ps.pop();
    }
    ps.concat().trim_end().to_string()
}

/// Lowercase words with no punctuation, CJK left out (its doubled characters are real words).
fn norm(s: &str) -> Vec<String> {
    s.split(|c: char| !c.is_alphanumeric() && c != '\'').filter(|w| !w.is_empty() && !w.chars().any(cjk)).map(str::to_lowercase).collect()
}

/// Why a phrase isn't shown, or Ok: nothing but punctuation, one word that doesn't end the
/// sentence, a model that is guessing, or text that repeats what is already there. Silence is
/// better than a bad guess.
pub fn worth(prefix: &str, text: &str, confidence: Option<f64>) -> Result<(), &'static str> {
    if !text.chars().any(char::is_alphanumeric) {
        return Err("punct");
    }
    if word_count(text) < PHRASE_MIN && !sentence_end(text) {
        return Err("oneword");
    }
    if confidence.is_some_and(|c| c < CONFIDENCE_FLOOR) {
        return Err("unsure");
    }
    let new = norm(text);
    let n = prefix.chars().count();
    let recent = norm(&prefix.chars().skip(n.saturating_sub(300)).collect::<String>());
    let new_word = text.starts_with(char::is_whitespace) || prefix.ends_with(char::is_whitespace);
    if new_word && new.first().is_some() && recent.last() == new.first() {
        return Err("repeat");
    }
    if new.windows(2).any(|w| w[0] == w[1]) || new.windows(4).any(|w| w[..2] == w[2..]) {
        return Err("repeat");
    }
    let k = new.len().min(4);
    if k >= 3 && recent.windows(k).any(|w| w == &new[..k]) {
        return Err("repeat");
    }
    Ok(())
}

/// The phrase would write what the next line already says.
pub fn repeats_after(after: &str, text: &str) -> bool {
    let next = after.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or("");
    let (new, there) = (norm(text), norm(next));
    let k = new.len().min(3);
    k >= 2 && there.windows(k).any(|w| w == &new[..k])
}

/// The next word of a suggestion, for ⌘→, and what is left after it.
pub fn next_word(text: &str) -> (&str, &str) {
    let n = pieces(text).first().map_or(0, |p| p.len());
    text.split_at(n)
}

/// What is left of the shown suggestion once the user typed on from `was` to `now`: None when they
/// typed something else, moved the caret, or typed all of it.
// shortcut: compares the read windows directly, so past PREFIX_CHARS (the window slides) a typed
// match asks again instead of trimming; compare suffixes if long documents make that visible.
pub fn trimmed(suggestion: &str, was: &str, now: &str) -> Option<String> {
    let typed = now.strip_prefix(was).filter(|t| !t.is_empty())?;
    let rest = suggestion.strip_prefix(typed)?;
    (!rest.trim().is_empty()).then(|| rest.to_string())
}

/// Grey text size for a caret box `h` points tall (TextEdit's 12 pt Helvetica gives a 14-15 pt box).
pub fn font_px(h: f64) -> f64 {
    (h * 0.8).clamp(9.0, 40.0).round()
}

/// The ghost panel's width. The panel is transparent and click-through, and suggestions only show
/// at a line's end, so a generous estimate costs nothing.
pub fn ghost_width(text: &str, px: f64) -> f64 {
    (text.chars().count() as f64 * px * 0.75 + 24.0).min(900.0)
}

/// What the watch thread does next.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Step {
    Nothing,
    /// A click or scroll: the suggestion goes, and nothing is asked until the next key.
    Hide,
    /// A key went down: trim the suggestion if it still fits, and ask after the pause.
    Typed,
    /// The pause after the last key passed.
    Ask,
}

/// Times of the last key and click, in the thread's own clock, and whether an ask is due.
#[derive(Debug, Default, Clone)]
pub struct Watch {
    pub key_at: f64,
    pub click_at: f64,
    due: bool,
}

impl Watch {
    /// Starts from what already happened, so a key pressed before the switch went on asks nothing.
    pub fn reset(&mut self, key_at: f64, click_at: f64) {
        *self = Watch { key_at, click_at, due: false };
    }

    pub fn feed(&mut self, now: f64, key_at: f64, click_at: f64, pause_s: f64) -> Step {
        if click_at > self.click_at + 1e-3 {
            self.click_at = click_at;
            self.key_at = self.key_at.max(key_at);
            self.due = false;
            return Step::Hide;
        }
        if key_at > self.key_at + 1e-3 {
            self.key_at = key_at;
            self.due = true;
            return Step::Typed;
        }
        if self.due && now - self.key_at >= pause_s {
            self.due = false;
            return Step::Ask;
        }
        Step::Nothing
    }
}

#[derive(Debug, Clone, Default)]
pub struct Timing {
    pub first_ms: Option<f64>,
    pub ready_ms: Option<f64>,
    pub total_ms: f64,
    pub text: String,
    pub error: Option<&'static str>,
    /// Mean log-probability of the tokens read, when the model reports them.
    pub confidence: Option<f64>,
}

/// The phrase rules and guards applied to what the model gave.
fn finish(out: &mut Timing, prefix: &str, p: String) {
    match worth(prefix, &p, out.confidence) {
        Ok(()) => out.text = p,
        Err(why) => out.error = Some(why),
    }
}

fn ms(t: Instant) -> f64 {
    super::round3(t.elapsed().as_secs_f64() * 1000.0)
}

/// The Ollama request: the prefix is the whole prompt, and nothing else from the field goes in.
pub fn ollama_body(model: &str, prefix: &str) -> String {
    json!({
        "model": model, "prompt": prefix, "raw": true, "stream": true, "keep_alive": KEEP_ALIVE,
        "logprobs": true,
        // PHRASE_MAX words plus their punctuation; reading stops at the phrase's break well before.
        "options": {"num_predict": 32, "temperature": 0.2, "top_p": 0.9, "stop": ["\n"]},
    })
    .to_string()
}

/// Asks Ollama to let go of the model now (no prompt and a keep_alive of 0 loads nothing).
pub fn unload_body(model: &str) -> String {
    json!({"model": model, "keep_alive": 0}).to_string()
}

/// The model this app asked Ollama for since the last unload, if any.
static LOADED: Mutex<Option<String>> = Mutex::new(None);

/// Typing suggestions went off: unload the model this app loaded, off the calling thread. Ollama is
/// never contacted when this app hasn't asked it for anything.
fn unload() -> bool {
    let Some(model) = lock(&LOADED).take() else { return false };
    std::thread::spawn(move || {
        let _ = local::request("POST", "/api/generate", &unload_body(&model), Duration::from_secs(5));
    });
    true
}

/// Which model writes a suggestion.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Model {
    Apple,
    Ollama,
    ChatApi,
}

/// The on-device models typing suggestions may use: (Apple, Ollama). `with` is typing.with as
/// resolved and `explicit` the value the person saved for it (None while it is the default). The
/// default is Apple's model alone, so Ollama is never asked until someone picks Auto or Ollama;
/// picking Auto means Apple's model, then Ollama. The Chat API uses neither. Nothing here checks a model.
pub fn allowed(with: &str, explicit: Option<&str>) -> (bool, bool) {
    match (with, explicit) {
        ("chatapi", _) => (false, false),
        ("ollama", Some(_)) => (false, true),
        ("auto", Some(_)) => (true, true),
        _ => (true, false),
    }
}

/// The model for the next suggestion, or why there is none. `apple_ready` (which may start the
/// Apple helper) runs only when Apple is allowed, so nothing is checked before a pick.
pub fn choose(with: &str, explicit: Option<&str>, apple_ready: impl FnOnce() -> Result<(), &'static str>) -> Result<Model, &'static str> {
    if with == "chatapi" {
        return Ok(Model::ChatApi);
    }
    let (apple, ollama) = allowed(with, explicit);
    let why = if apple {
        match apple_ready() {
            Ok(()) => return Ok(Model::Apple),
            Err(why) => why,
        }
    } else {
        "notset"
    };
    if ollama { Ok(Model::Ollama) } else { Err(why) }
}

/// Apple's model is instruction-tuned, so it is told to continue rather than reply. The text is
/// the whole user message; nothing else from the field goes in.
pub const APPLE_INSTRUCTIONS: &str = "You are an autocomplete engine, not a chat assistant. The user message is unfinished text someone is typing. Output only the words that come right after it, as the same writer would type them next: 2 to 8 words, same language. Do not answer, greet, reply to or repeat the text. No quotes, no explanation.\nExample: text 'Thanks for the update, I will' -> output 'take a look this afternoon'\nExample: text '明天的会议我们需要' -> output '先确认一下议程'";
/// Apple's request sends at most this much of the prefix: a shorter prompt answers sooner.
pub const APPLE_PREFIX_CHARS: usize = 400;
const APPLE_MAX_TOKENS: u32 = 24;

pub fn apple_prompt(prefix: &str) -> String {
    let n = prefix.chars().count();
    let tail: String = prefix.chars().skip(n.saturating_sub(APPLE_PREFIX_CHARS)).collect();
    format!("Continue this text:\n{tail}")
}

static APPLE: local::Resident = local::Resident::new();

/// Ready Apple's model for the next pause and the next ;; (a no-op in the helper for a session
/// that is already warm). The suggestion's session only while Forward is on.
fn apple_prewarm(forward: bool) {
    if forward {
        APPLE.prewarm(APPLE_INSTRUCTIONS);
    }
    for context in [false, true] {
        APPLE.prewarm(&engine::session(&engine::rules(context)));
    }
}

/// The ;; rewrite from Apple's model through the resident helper, `rules` as the session's
/// instructions (warmed by apple_prewarm) and `data` as the prompt. Blocks.
pub fn apple_rewrite(rules: &str, data: &str) -> Result<String, &'static str> {
    if rules.chars().count() + data.chars().count() > local::APPLE_MAX_CHARS {
        return Err("toolong");
    }
    apple_ready()?;
    let mut text = String::new();
    // Rewrites run as long as the span: no word cap (0), and tokens for a full paragraph.
    APPLE.complete(&engine::session(rules), data, REWRITE_MAX_TOKENS, 0, &|| false, |so_far| {
        text = so_far.to_string();
        true
    })?;
    if text.trim().is_empty() { Err("empty") } else { Ok(text) }
}

const REWRITE_MAX_TOKENS: u32 = 1200;

fn apple_ready() -> Result<(), &'static str> {
    let st = APPLE.state();
    if st["ready"] == true {
        return Ok(());
    }
    let why = st["reason"].as_str().unwrap_or("unavailable");
    Err(["macos", "helper", "device", "disabled", "notready"].into_iter().find(|k| *k == why).unwrap_or("unavailable"))
}

/// One continuation from Apple's model through the resident helper, cut by the same phrase rules
/// and guards as Ollama's (phrase, worth).
pub fn apple_complete(prefix: &str, cancelled: &dyn Fn() -> bool) -> Timing {
    let started = Instant::now();
    let mut out = Timing::default();
    let mut text = String::new();
    let mut cut = None;
    let r = APPLE.complete(APPLE_INSTRUCTIONS, &apple_prompt(prefix), APPLE_MAX_TOKENS, PHRASE_MAX, cancelled, |so_far| {
        text = so_far.to_string();
        if out.first_ms.is_none() && !text.trim().is_empty() {
            out.first_ms = Some(ms(started));
        }
        cut = phrase(prefix, &joined(prefix, &without_echo(prefix, &text)), End::Streaming);
        cut.is_none()
    });
    out.total_ms = ms(started);
    if let Err(e) = r {
        out.error = Some(e);
        return out;
    }
    out.ready_ms = Some(out.total_ms);
    let p = cut.or_else(|| phrase(prefix, &joined(prefix, &without_echo(prefix, &text)), End::Stopped)).unwrap_or_default();
    if p.trim().is_empty() {
        out.error = Some("empty");
        return out;
    }
    finish(&mut out, prefix, p);
    out
}

/// One Ollama raw-mode continuation of `prefix`. Stops reading as soon as the phrase is final, or
/// as soon as `cancelled` says the user typed on.
pub fn complete(model: &str, prefix: &str, cancelled: &dyn Fn() -> bool) -> Timing {
    let started = Instant::now();
    if !local::valid_model(model) {
        return Timing { error: Some("nomodel"), ..Timing::default() };
    }
    // A typed trailing space is left out of the ask and taken off the reply: models tokenize a
    // space with the word after it, so a prompt ending in one gets odd replies.
    if prefix.ends_with(' ') && !prefix.trim_end().is_empty() {
        return stream(model, prefix, prefix.trim_end_matches(' '), " ", false, started, cancelled);
    }
    let partial = healing(prefix);
    // As typed first: most pauses come after a whole word, and the model starts a new one.
    let out = stream(model, prefix, prefix, "", !partial.is_empty(), started, cancelled);
    if out.error != Some("inword") {
        return out;
    }
    // The model went on inside the word. Small models make up endings that way ("docum" ->
    // "documetation"), so ask again from before the word, and keep the answer only when its first
    // word starts with the letters typed ("docum" -> " document").
    let ask = prefix[..prefix.len() - partial.len()].trim_end_matches(' ');
    stream(model, prefix, ask, partial, false, started, cancelled)
}

/// One streamed request for `ask`. With `partial`, the model's first word must start with it;
/// with `whole_only`, a reply that goes on inside the last word stops at once as "inword".
fn stream(model: &str, prefix: &str, ask: &str, partial: &str, whole_only: bool, started: Instant, cancelled: &dyn Fn() -> bool) -> Timing {
    let mut out = Timing::default();
    let (status, r, chunked) = match local::request("POST", "/api/generate", &ollama_body(model, ask), Duration::from_secs(45)) {
        Ok(x) => x,
        Err(_) => {
            out.error = Some("off");
            return out;
        }
    };
    *lock(&LOADED) = Some(model.to_string());
    if status != 200 {
        out.error = Some(if status == 404 { "missing" } else { "failed" });
        return out;
    }
    let (mut text, mut lps, mut cut, mut nomatch) = (String::new(), Vec::new(), None, false);
    let mut typed = false;
    let _ = local::body_lines(r, chunked, |line| {
        // Closing the connection is how Ollama is told to stop.
        if cancelled() {
            typed = true;
            return false;
        }
        let Ok(d) = serde_json::from_str::<Value>(line) else { return true };
        if let Some(piece) = d["response"].as_str().filter(|p| !p.is_empty()) {
            text.push_str(piece);
            if out.first_ms.is_none() && !text.trim().is_empty() {
                out.first_ms = Some(ms(started));
            }
        }
        lps.extend(d["logprobs"].as_array().into_iter().flatten().filter_map(|t| t["logprob"].as_f64()));
        let end = match (d["done"] == true, d["done_reason"].as_str()) {
            (false, _) => End::Streaming,
            (true, Some("length")) => End::Cut,
            (true, _) => End::Stopped,
        };
        if whole_only && text.starts_with(char::is_alphanumeric) {
            nomatch = true;
            return false;
        }
        let rest = match healed(partial, &text) {
            Healed::Rest(r) => r,
            Healed::Wait if end == End::Streaming => return true,
            _ => {
                nomatch = true;
                return false;
            }
        };
        cut = phrase(prefix, rest, end);
        cut.is_none()
    });
    if typed {
        out.total_ms = ms(started);
        out.error = Some("typed");
        return out;
    }
    if nomatch {
        out.total_ms = ms(started);
        out.error = Some(if whole_only { "inword" } else { "nomatch" });
        return out;
    }
    let text = match healed(partial, &text) {
        Healed::Rest(r) => r.to_string(),
        _ => String::new(),
    };
    out.total_ms = ms(started);
    out.ready_ms = cut.is_some().then_some(out.total_ms);
    out.confidence = (!lps.is_empty()).then(|| super::round3(lps.iter().sum::<f64>() / lps.len() as f64));
    // The stream ended without a done line: take what came.
    let p = cut.or_else(|| phrase(prefix, &text, End::Cut)).unwrap_or_default();
    if p.trim().is_empty() {
        out.error = Some("empty");
        return out;
    }
    finish(&mut out, prefix, p);
    out
}

/// What the Chat API is told: continue, don't reply. Only the text before the caret goes in.
pub const CHAT_API_SYSTEM: &str = "You are an autocomplete engine. Continue the user's unfinished text with the next words only.";

/// The Chat API request, used only when the person picked the Chat API for typing suggestions.
pub fn chat_api_prompt(prefix: &str) -> String {
    format!("Continue the text below with the next {PHRASE_MIN} to 6 words, in the writer's own style, to the end of the clause or sentence. If it ends partway through a word, start with the rest of that word. Reply with only those words: no quotes, no explanation, no repeat of the text.\n\nText:\n{prefix}")
}

const CHAT_API_TIMEOUT: Duration = Duration::from_secs(15);

fn chat_api_complete(s: &settings::Settings, prefix: &str) -> Timing {
    let started = Instant::now();
    let r = super::chat_api::complete(&s.chat_api_url, &s.chat_api_model, CHAT_API_SYSTEM, &chat_api_prompt(prefix), 32, CHAT_API_TIMEOUT);
    let mut out = Timing { total_ms: ms(started), ..Timing::default() };
    let text = match r {
        Ok(t) => t,
        Err(e) => {
            out.error = Some(e);
            return out;
        }
    };
    out.first_ms = Some(out.total_ms);
    out.ready_ms = Some(out.total_ms);
    // shortcut: a reply that starts with the rest of the word ("ases" after "purch") gets a space
    // from joined; a chat reply carries no sign of which it meant. Fine while the Chat API is an
    // opt-in route.
    let p = phrase(prefix, &joined(prefix, text.trim_start_matches('\n')), End::Stopped).unwrap_or_default();
    if p.trim().is_empty() {
        out.error = Some("empty");
        return out;
    }
    finish(&mut out, prefix, p);
    out
}

/// What the person picked, read with the settings: typing.with as saved (None while it is the default).
pub struct Picks {
    pub explicit: Option<String>,
}

impl Picks {
    pub fn read(path: &std::path::Path) -> Picks {
        Picks { explicit: settings::typing_pick(path) }
    }
}

/// Typist is watching: the master switch (typing.enabled, which only the menu bar's toggle turns
/// back on) and at least one of Backward and Forward.
pub fn running(s: &settings::Settings) -> bool {
    s.typing_enabled && (s.typing_backward || s.typing_forward)
}

/// The on-device models Settings may check for typing suggestions: none while they are off.
pub fn wants_local(s: &settings::Settings, path: &std::path::Path) -> (bool, bool) {
    if !running(s) {
        return (false, false);
    }
    let p = Picks::read(path);
    allowed(&s.typing_with, p.explicit.as_deref())
}

const PREWARM_EVERY: Duration = Duration::from_secs(5);

// -- live state: in memory only -----------------------------------------------------------------

/// The suggestion on screen and the field it belongs to.
struct Showing {
    text: String,
    before: String,
    pid: i32,
    since: Instant,
    target: Box<dyn crate::selection::Target>,
    /// A rewrite preview: (UTF-16 units of the span and its trigger back from the caret, the span
    /// as the person typed it, what follows it on Tab and Esc).
    rewrite: Option<(usize, String, &'static str)>,
}

static SHOWING: Mutex<Option<Showing>> = Mutex::new(None);

/// Earlier answers in the app in front, newest last. Typing that still follows one shows the rest
/// of it with no model call, and so does deleting back to where it was asked; a prefix that got
/// nothing worth showing isn't asked again. In memory only, and only prefixes prefix_for passed
/// (no secrets) from fields refused() passed (no private windows or password fields).
#[derive(Default)]
pub struct Answers {
    pid: i32,
    list: Vec<(String, Option<String>)>,
}

/// What Answers knows about a prefix.
#[derive(Debug, PartialEq)]
pub enum Known {
    /// The grey text to show, from an earlier answer.
    Show(String),
    /// Asked here before and nothing was worth showing.
    Silent,
    Unknown,
}

pub const ANSWERS_MAX: usize = 16;

impl Answers {
    pub const fn new() -> Self {
        Answers { pid: 0, list: Vec::new() }
    }

    pub fn put(&mut self, pid: i32, prefix: &str, text: Option<String>) {
        if pid != self.pid {
            self.list.clear();
            self.pid = pid;
        }
        self.list.retain(|(q, _)| q != prefix);
        self.list.push((prefix.to_string(), text));
        if self.list.len() > ANSWERS_MAX {
            self.list.remove(0);
        }
    }

    pub fn get(&self, pid: i32, prefix: &str, after: &str) -> Known {
        if pid != self.pid {
            return Known::Unknown;
        }
        for (q, text) in self.list.iter().rev() {
            if q == prefix {
                return text.clone().map_or(Known::Silent, Known::Show);
            }
            let Some(text) = text else { continue };
            if !prefix.starts_with(q.as_str()) {
                continue;
            }
            let full = format!("{q}{text}");
            if let Some(left) = full.strip_prefix(prefix).filter(|l| !l.trim().is_empty()) {
                if worth(prefix, left, None).is_ok() && !repeats_after(after, left) {
                    return Known::Show(left.to_string());
                }
            }
        }
        Known::Unknown
    }

    /// Esc: nothing from here on is shown again; the next pause asks afresh.
    pub fn silence(&mut self) {
        for (_, t) in self.list.iter_mut() {
            *t = None;
        }
    }

    pub fn clear(&mut self) {
        self.list.clear();
    }
}

static ANSWERS: Mutex<Answers> = Mutex::new(Answers::new());

/// A cap on model calls, and a pause after a slow one, so a slow or busy model isn't piled on.
pub const ASKS_PER_MIN: usize = 40;
pub const SLOW_MS: f64 = 1500.0;
pub const BACKOFF_S: f64 = 10.0;

#[derive(Default)]
pub struct Budget {
    asks: Vec<f64>,
    quiet_until: f64,
}

impl Budget {
    pub const fn new() -> Self {
        Budget { asks: Vec::new(), quiet_until: 0.0 }
    }

    /// Whether a model call may start at `now` (seconds on one clock), and counts it.
    pub fn take(&mut self, now: f64) -> bool {
        self.asks.retain(|t| now - t < 60.0);
        if now < self.quiet_until || self.asks.len() >= ASKS_PER_MIN {
            return false;
        }
        self.asks.push(now);
        true
    }

    pub fn took(&mut self, now: f64, model_ms: f64) {
        if model_ms > SLOW_MS {
            self.quiet_until = now + BACKOFF_S;
        }
    }
}

static BUDGET: Mutex<Budget> = Mutex::new(Budget::new());
/// A Tab insert is running: the watch thread leaves the field alone.
static ACCEPTING: AtomicBool = AtomicBool::new(false);
/// The last look found a lone `;` (MARK_PAUSE_S).
static MARK: AtomicBool = AtomicBool::new(false);
/// Esc pressed: (pid, until, in the watch clock seconds).
static PAUSED: Mutex<Option<(i32, Instant)>> = Mutex::new(None);
/// For Settings: why the last look showed nothing ("ready", "off", "secure", ...) and recent
/// timings, as numbers only.
static STATUS: Mutex<(&'static str, Vec<Value>)> = Mutex::new(("off", Vec::new()));

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// The place the menu bar's Turn Off row names: None in a denied app or a private window, and in a
/// browser until its site is known, so the row never turns off a whole browser by accident.
static LAST: Mutex<Option<super::typing_apps::Here>> = Mutex::new(None);

#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn set_last(front: &crate::selection::FrontApp, browser: bool, host: Option<&str>) {
    let here = match host {
        Some(h) if !DENY.contains(&front.id.as_str()) && !(browser && h.is_empty()) => {
            Some(super::typing_apps::Here { app: front.id.clone(), name: front.name.clone(), host: if browser { h.to_string() } else { String::new() } })
        }
        _ => None,
    };
    *lock(&LAST) = here;
}

pub fn last_place() -> Option<super::typing_apps::Here> {
    lock(&LAST).clone()
}

fn set_state(why: &'static str) {
    lock(&STATUS).0 = why;
}

fn add_timing(row: Value) {
    let mut s = lock(&STATUS);
    s.1.push(row);
    let n = s.1.len();
    if n > 20 {
        s.1.drain(..n - 20);
    }
}

/// `{"state": reason word, "timings": [{readMs, modelMs, firstMs, shownMs, accepted}]}`. No text.
pub fn status() -> Value {
    let s = lock(&STATUS);
    json!({"state": s.0, "timings": s.1})
}

fn showing() -> bool {
    lock(&SHOWING).is_some()
}

// -- the watch thread -----------------------------------------------------------------------------

#[cfg(target_os = "macos")]
fn idle() -> (f64, f64) {
    #[link(name = "CoreGraphics", kind = "framework")]
    extern "C" {
        fn CGEventSourceSecondsSinceLastEventType(state: i32, kind: u32) -> f64;
    }
    const COMBINED: i32 = 0;
    // left, right and other mouse down, and the scroll wheel (the field moves under the ghost).
    const CLICKS: [u32; 4] = [1, 3, 25, 22];
    // SAFETY: state queries with constant arguments.
    unsafe {
        let key = CGEventSourceSecondsSinceLastEventType(COMBINED, 10);
        (key, CLICKS.iter().map(|k| CGEventSourceSecondsSinceLastEventType(COMBINED, *k)).fold(f64::INFINITY, f64::min))
    }
}

#[cfg(target_os = "macos")]
pub fn secure_input() -> bool {
    #[link(name = "Carbon", kind = "framework")]
    extern "C" {
        fn IsSecureEventInputEnabled() -> u8;
    }
    // SAFETY: no arguments.
    unsafe { IsSecureEventInputEnabled() != 0 }
}

#[cfg(not(target_os = "macos"))]
pub fn secure_input() -> bool {
    true
}

/// How long the watch sleeps between looks: every POLL while on, every OFF_TICK while off.
pub fn tick(on: bool) -> Duration {
    if on { POLL } else { OFF_TICK }
}

/// What the typist needs from the app, which implements it: whether the card is open (no
/// suggestion under it), one prompt through the card's answer route (the ;; rewrite), the panel
/// the grey text is drawn in, and the global keys. So typist-engine links no Tauri.
pub trait TypistHost: Send + Sync {
    fn card_live(&self) -> bool;
    /// (answer, route, error key) for a ;; rewrite: `rules` then `data`. Blocks.
    fn complete(&self, rules: &str, data: &str) -> (String, String, String);
    /// Draws the grey text or the rewrite preview at (`x`, `top`) in Accessibility's screen points.
    fn ghost_show(&self, x: f64, top: f64, w: f64, h: f64, what: super::ghost::Draw);
    fn ghost_hide(&self);
    /// Takes `key` from the system (`take`), calling `on_press` when it is pressed, or gives it back.
    fn take_key(&self, key: Key, take: bool, on_press: Box<dyn Fn() + Send + Sync>);
}

/// The app's side as the typist holds it; cloned into the threads that write an accept.
pub type Host = std::sync::Arc<dyn TypistHost>;

/// The keys a suggestion takes while it shows.
#[derive(Debug, PartialEq, Clone, Copy)]
pub enum Key {
    Tab,
    /// ⌘→
    CmdRight,
    Esc,
}

/// Watches for typing pauses while `typing.enabled` is on. Started once by the shell.
#[cfg(target_os = "macos")]
pub fn spawn(shell: Host) {
    std::thread::spawn(move || {
        let app = shell.clone();
        let shell = shell.as_ref();
        let platform = crate::selection::current();
        let start = Instant::now();
        let clock = |since: f64| start.elapsed().as_secs_f64() - since;
        let mut w = Watch::default();
        let path = settings::default_path();
        let mut file = settings::Changes::new(&path, SETTINGS_EVERY, Instant::now());
        let mut s = settings::load(&path);
        let mut pick = Picks::read(&path);
        let mut was_on = false;
        let mut warmed: Option<Instant> = None;
        loop {
            std::thread::sleep(tick(was_on));
            if file.changed(&path, Instant::now()) {
                s = settings::load(&path);
                pick = Picks::read(&path);
            }
            let (since_key, since_click) = idle();
            let on = running(&s) && platform.trusted();
            let apple_ok = allowed(&s.typing_with, pick.explicit.as_deref()).0;
            if !on || ACCEPTING.load(Ordering::SeqCst) {
                if !on {
                    if showing() {
                        hide(&app);
                    }
                    if was_on {
                        unload();
                        lock(&ANSWERS).clear();
                    }
                    if APPLE.running() {
                        APPLE.stop();
                        warmed = None;
                    }
                    set_state("off");
                }
                w.reset(clock(since_key), clock(since_click));
                was_on = on;
                continue;
            }
            if !apple_ok && APPLE.running() {
                APPLE.stop();
                warmed = None;
            }
            if !was_on {
                w.reset(clock(since_key), clock(since_click));
                was_on = true;
                set_state("ready");
                if apple_ok {
                    apple_prewarm(s.typing_forward);
                    warmed = Some(Instant::now());
                }
                continue;
            }
            let now = start.elapsed().as_secs_f64();
            let pause = s.typing_pause_ms as f64 / 1000.0;
            let pause = if MARK.load(Ordering::SeqCst) { pause.min(MARK_PAUSE_S) } else { pause };
            match w.feed(now, clock(since_key), clock(since_click), pause) {
                Step::Hide => hide(&app),
                Step::Typed => {
                    if showing() && !follow(&app, platform.as_ref()) {
                        if lock(&SHOWING).as_ref().is_some_and(|g| g.rewrite.is_none()) {
                            stat(Event::TypedThrough, 1);
                        }
                        hide(&app);
                    }
                    // Typing in a field: have a session ready by the pause. The helper ignores
                    // this while one is warm, so it is sent at most every few seconds.
                    if apple_ok && warmed.is_none_or(|t| t.elapsed() > PREWARM_EVERY) {
                        apple_prewarm(s.typing_forward);
                        warmed = Some(Instant::now());
                    }
                }
                // Typed into the grey text and some of it is left: keep it rather than ask again.
                Step::Ask if showing() => {}
                Step::Ask => {
                    let key_at = w.key_at;
                    suggest_and_release(&app, shell, platform.as_ref(), &s, &pick, &|| clock(idle().0) > key_at + 1e-3);
                }
                Step::Nothing => {
                    let stale = lock(&SHOWING).as_ref().map(|g| g.pid != platform.front_app().pid || g.since.elapsed().as_secs_f64() > SHOWN_MAX_S);
                    if stale == Some(true) || (stale.is_some() && shell.card_live()) {
                        hide(&app);
                    }
                }
            }
        }
    });
}

#[cfg(not(target_os = "macos"))]
pub fn spawn(_: Host) {}

/// The user typed while a suggestion showed: keep what is left of it at the new caret.
#[cfg(target_os = "macos")]
fn follow(app: &Host, platform: &dyn crate::selection::Platform) -> bool {
    // Typing anything instead of Tab or Esc dismisses a rewrite preview and leaves the marks.
    let Some((text, before, pid)) = lock(&SHOWING).as_ref().filter(|g| g.rewrite.is_none()).map(|g| (g.text.clone(), g.before.clone(), g.pid)) else { return false };
    let Ok(read) = platform.read(false, PREFIX_CHARS, 200, settings::MAX_SELECTION_LIMIT as usize) else { return false };
    let (Some(anchor), Some((now, _)), Some(target)) = (read.anchor, read.context.clone(), read.target) else { return false };
    if read.app.pid != pid || read.mode != crate::selection::Mode::Write || secure_input() {
        return false;
    }
    let Some(rest) = trimmed(&text, &before, &now) else { return false };
    show(app, anchor.end_x, anchor.top, anchor.bottom - anchor.top, &rest);
    *lock(&SHOWING) = Some(Showing { text: rest, before: now, pid, since: Instant::now(), target, rewrite: None });
    true
}

#[cfg(target_os = "macos")]
fn suggest(app: &Host, shell: &dyn TypistHost, platform: &dyn crate::selection::Platform, s: &settings::Settings, pick: &Picks, typed_since: &dyn Fn() -> bool) {
    use crate::selection::{place::BROWSERS, Mode, SelError};
    let t = Instant::now();
    if shell.card_live() {
        return;
    }
    if secure_input() {
        return set_state("secure");
    }
    let front = platform.front_app();
    let paused = lock(&PAUSED).is_some_and(|(pid, until)| pid == front.pid && Instant::now() < until);
    let browser = BROWSERS.contains(&front.id.as_str());
    if platform.is_terminal(&front.id) {
        set_last(&front, browser, None);
        return set_state("denied");
    }
    if let Err(why) = app_may(&s.typing_off, &front.id) {
        set_last(&front, browser && why != "offhere", Some(""));
        return set_state(why);
    }
    // One read wide enough for a ;; rewrite, so a trigger found here needs no second read; the
    // suggestion uses only its last PREFIX_CHARS and first AFTER_CHARS of it.
    let read = match platform.read(false, REWRITE_BEFORE, engine::AFTER_CHARS, settings::MAX_SELECTION_LIMIT as usize) {
        Ok(r) => r,
        Err(e) => {
            set_last(&front, browser, Some(""));
            return set_state(if e == SelError::Secure { "secure" } else { "nofield" });
        }
    };
    let read_ms = ms(t);
    let host = super::typing_apps::host_of(&read.place.url).unwrap_or_default();
    let here = Where { app: &read.app.id, browser, host: &host, private: read.place.private };
    set_last(&front, browser, (!here.private).then_some(host.as_str()));
    if let Err(why) = refused(&s.typing_off, &here, secure_input()) {
        return set_state(why);
    }
    let (Some(anchor), Mode::Write, Some((wide_before, wide_after)), Some(target)) = (read.anchor, read.mode, read.context, read.target) else {
        return set_state("nofield");
    };
    let on = if s.typing_backward { trigger::active(&s.typing_trigger, period_substitution()) } else { trigger::Active { spaces: false, marks: false } };
    let found = trigger::find_in(&wide_before, wide_before.chars().count() < REWRITE_BEFORE, on);
    MARK.store(found == Found::Pending, Ordering::SeqCst);
    match route(&found, paused, trigger::app_allowed(&read.app.id)) {
        Route::Suggest if !s.typing_forward => return set_state("fwdoff"),
        Route::Suggest => {}
        Route::Paused => return set_state("paused"),
        Route::Mark => return set_state("mark"),
        Route::NoRewrite => return set_state("rwcode"),
        Route::Rewrite => {
            return rewrite_here(app, shell, platform, found, &s.typing_write_in, Field { anchor, before: wide_before, after: wide_after, target, pid: read.app.pid, read_ms }, typed_since);
        }
    }
    let before = tail_chars(&wide_before, PREFIX_CHARS);
    let after: String = wide_after.chars().take(SUGGEST_AFTER).collect();
    let prefix = match prefix_for(&before, &after) {
        Ok(p) => p,
        Err(why) => return set_state(why),
    };
    let pid = read.app.pid;
    let known = lock(&ANSWERS).get(pid, &prefix, &after);
    let (c, model) = match known {
        Known::Show(text) => {
            stat(Event::CacheHit, 1);
            (Timing { text, ..Timing::default() }, None)
        }
        Known::Silent => return set_state("same"),
        Known::Unknown => {
            let model = match choose(&s.typing_with, pick.explicit.as_deref(), apple_ready) {
                Ok(m) => m,
                Err(why) => return set_state(why),
            };
            if !lock(&BUDGET).take(now_s()) {
                return set_state("budget");
            }
            stat(Event::ModelCall, 1);
            if TAB_HOLD && !showing() {
                PENDING.store(true, Ordering::SeqCst);
                refresh_keys(app);
            }
            let m = Instant::now();
            let mut c = match model {
                Model::ChatApi => chat_api_complete(s, &prefix),
                Model::Apple => apple_complete(&prefix, typed_since),
                Model::Ollama => complete(&s.typing_model, &prefix, typed_since),
            };
            c.total_ms = ms(m);
            lock(&BUDGET).took(now_s(), c.total_ms);
            if c.error.is_none() && repeats_after(&after, &c.text) {
                c.error = Some("after");
            }
            // Kept also when it comes too late to show: typing that follows it can still use it.
            // A request dropped because the user typed on ("typed") is not an answer.
            if matches!(c.error, None | Some("punct" | "oneword" | "unsure" | "repeat" | "after" | "nomatch" | "empty")) {
                lock(&ANSWERS).put(pid, &prefix, c.error.is_none().then(|| c.text.clone()));
            }
            (c, Some(model))
        }
    };
    let model_ms = c.total_ms;
    if let Some(e) = c.error {
        // "off" from the Ollama client means Ollama isn't running; this status's "off" is the switch.
        // "typed": the user typed on, so the request was dropped and the next pause asks again.
        return set_state(match e {
            "off" => "noollama",
            "typed" => "ready",
            "punct" | "oneword" | "unsure" | "repeat" | "after" | "nomatch" => "weak",
            e => e,
        });
    }
    // Typed on, clicked away or switched apps while the model answered: that answer is stale.
    if typed_since() || platform.front_app().pid != read.app.pid || shell.card_live() {
        return set_state("ready");
    }
    show(app, anchor.end_x, anchor.top, anchor.bottom - anchor.top, &c.text);
    *lock(&SHOWING) = Some(Showing { text: c.text, before, pid: read.app.pid, since: Instant::now(), target, rewrite: None });
    set_keys(app, Keys::All);
    TAKEN.store(false, Ordering::SeqCst);
    stat(Event::Shown, 1);
    stat(Event::GreyMs, (s.typing_pause_ms as f64 + ms(t)) as u64);
    set_state("ready");
    add_timing(json!({"model": model.map_or("cache", model_name), "readMs": read_ms, "modelMs": model_ms, "firstMs": c.first_ms, "shownMs": ms(t)}));
}

fn model_name(m: Model) -> &'static str {
    match m {
        Model::Apple => "apple",
        Model::Ollama => "ollama",
        Model::ChatApi => "chatapi",
    }
}

/// suggest, and with TAB_HOLD what a Tab held during its model call becomes: an accept when grey
/// text came, else a Tab for the app.
#[cfg(target_os = "macos")]
fn suggest_and_release(app: &Host, shell: &dyn TypistHost, platform: &dyn crate::selection::Platform, s: &settings::Settings, pick: &Picks, typed_since: &dyn Fn() -> bool) {
    suggest(app, shell, platform, s, pick, typed_since);
    if PENDING.swap(false, Ordering::SeqCst) {
        if HELD.swap(false, Ordering::SeqCst) {
            if showing() { tab(app) } else { pass_tab(app) }
        }
        refresh_keys(app);
    }
}

/// What one look at the field leads to, from what the trigger found there.
#[derive(Debug, PartialEq)]
pub enum Route {
    Suggest,
    /// Dismissed with Esc a moment ago: no suggestion.
    Paused,
    /// One `;` so far.
    Mark,
    /// A `;;` in a code editor or terminal.
    NoRewrite,
    Rewrite,
}

/// A deliberate `;;` is a request, so the Esc pause (which only quiets suggestions) never drops it.
pub fn route(found: &Found, paused: bool, rewrite_app: bool) -> Route {
    match found {
        Found::Pending => Route::Mark,
        Found::Span(_) | Found::Refused(_) if !rewrite_app => Route::NoRewrite,
        Found::Span(_) | Found::Refused(_) => Route::Rewrite,
        Found::None if paused => Route::Paused,
        Found::None => Route::Suggest,
    }
}

/// The field as suggest read it, handed on to the rewrite.
#[cfg(target_os = "macos")]
struct Field {
    anchor: crate::selection::Anchor,
    before: String,
    after: String,
    target: Box<dyn crate::selection::Target>,
    pid: i32,
    read_ms: f64,
}

/// A Backward trigger typed: fix the span to fit, translate it when Write in names a language, and
/// show the preview.
#[cfg(target_os = "macos")]
fn rewrite_here(app: &Host, shell: &dyn TypistHost, platform: &dyn crate::selection::Platform, found: Found, write_in: &str, f: Field, typed_since: &dyn Fn() -> bool) {
    let t = Instant::now();
    let span = match found {
        Found::Span(sp) => sp,
        Found::Refused(why) => return set_state(match why { "code" => "rwcode", "long" => "rwlong", "secret" => "secret", _ => "rwempty" }),
        _ => return set_state("ready"),
    };
    let (ctx_before, ctx_after) = engine::context(&span.before, &f.after);
    // A code block in a browser editor, or a field full of code: ;; there is code.
    if super::actions::code_score(&tail_chars(&ctx_before, 400)) >= 0.6 {
        return set_state("rwcode");
    }
    let context = engine::has_context(&ctx_before, &ctx_after);
    let data = engine::data(&span.gist, &ctx_before, &ctx_after);
    let ask = |strict: bool| {
        let rules = if strict { engine::strict_rules(context) } else { engine::rules(context) };
        let (answer, _route, error) = shell.complete(&rules, &data);
        engine::clean(&answer, &ctx_before, &ctx_after).filter(|_| error.is_empty())
    };
    let shown = engine::fix_then_translate(&span.gist, ask, write_in, apple_translate);
    let model_ms = ms(t);
    let shown = match shown {
        Ok(x) => x,
        Err((state, why)) => {
            if let Some(why) = why {
                add_timing(json!({"rewriteMs": model_ms, "readMs": f.read_ms, "dropped": why}));
            }
            return set_state(state);
        }
    };
    if typed_since() || platform.front_app().pid != f.pid || shell.card_live() {
        return set_state("ready");
    }
    let note = shown.untranslated.map(|why| untranslated_note(why, write_in));
    let text = shown.text;
    // Tab and Esc are taken before the preview draws: a Tab pressed the moment it shows (seen live
    // in TextEdit) would otherwise reach the app as a tab character.
    *lock(&SHOWING) = Some(Showing { text: text.clone(), before: f.before, pid: f.pid, since: Instant::now(), target: f.target, rewrite: Some((span.replace_units, span.gist.clone(), span.tail)) });
    set_keys(app, Keys::All);
    show_preview(app, f.anchor.end_x, f.anchor.bottom, f.anchor.bottom - f.anchor.top, &text, note.as_deref());
    set_state("ready");
    add_timing(json!({"rewriteMs": model_ms, "readMs": f.read_ms, "marks": span.marks, "spaces": !span.tail.is_empty(), "paragraph": span.paragraph, "context": !(ctx_before.is_empty() && ctx_after.is_empty()), "translated": write_in != "same" && note.is_none()}));
}

/// The preview's key line when the fix shows untranslated: why, in a few words.
pub fn untranslated_note(why: &str, write_in: &str) -> String {
    let lang = language_name(write_in);
    match why {
        "nopack" => format!("Not translated: {lang} isn't downloaded"),
        "unsupported" => format!("Not translated: no {lang} translation for this"),
        "macos" | "helper" => "Not translated: needs macOS 26".to_string(),
        _ => "Not translated".to_string(),
    }
}

/// English names for typing.writeIn's languages (settings::WRITE_IN).
pub fn language_name(code: &str) -> &str {
    match code {
        "en" => "English",
        "zh-Hans" => "Chinese (Simplified)",
        "zh-Hant" => "Chinese (Traditional)",
        "ja" => "Japanese",
        "ko" => "Korean",
        "es" => "Spanish",
        "fr" => "French",
        "de" => "German",
        "it" => "Italian",
        "pt" => "Portuguese",
        "ru" => "Russian",
        "hi" => "Hindi",
        "vi" => "Vietnamese",
        other => other,
    }
}

/// Apple's Translation through the resident helper, from installed languages only: it never
/// downloads one ("nopack" when the pair isn't installed, "same" when `text` is already in
/// `target`). Blocks.
pub fn apple_translate(text: &str, target: &str) -> Result<String, &'static str> {
    APPLE.translate(text, target)
}

/// For Settings' Write in line: {status, source} of the language pack for `target` ("installed",
/// "supported" = not downloaded, "unsupported", or a helper error key), asked at most every 30 s.
pub fn translate_pack(target: &str) -> Value {
    static CACHE: Mutex<Option<(String, Instant, Value)>> = Mutex::new(None);
    if let Some((t, at, v)) = lock(&CACHE).as_ref() {
        if t == target && at.elapsed() < Duration::from_secs(30) {
            return v.clone();
        }
    }
    let v = match APPLE.pack(target) {
        Ok((status, source)) => json!({"status": status, "source": source}),
        Err(e) => json!({"status": e, "source": ""}),
    };
    *lock(&CACHE) = Some((target.to_string(), Instant::now(), v.clone()));
    v
}

/// The macOS "Add period with double-space" switch (NSAutomaticPeriodSubstitutionEnabled in the
/// global domain), read and never written. Missing means on: that is macOS's default.
#[cfg(target_os = "macos")]
pub fn period_substitution() -> bool {
    use std::ffi::c_void;
    #[link(name = "CoreFoundation", kind = "framework")]
    extern "C" {
        static kCFPreferencesAnyApplication: *const c_void;
        fn CFStringCreateWithCString(alloc: *const c_void, s: *const std::ffi::c_char, encoding: u32) -> *const c_void;
        fn CFPreferencesAppSynchronize(app: *const c_void) -> u8;
        fn CFPreferencesGetAppBooleanValue(key: *const c_void, app: *const c_void, valid: *mut u8) -> u8;
        fn CFRelease(cf: *mut c_void);
    }
    const UTF8: u32 = 0x0800_0100;
    // SAFETY: a CFString made here from a static C string and released after use; the app id is
    // CF's own constant.
    unsafe {
        let key = CFStringCreateWithCString(std::ptr::null(), c"NSAutomaticPeriodSubstitutionEnabled".as_ptr(), UTF8);
        if key.is_null() {
            return true;
        }
        // Picks up a change made in System Settings since the last read.
        CFPreferencesAppSynchronize(kCFPreferencesAnyApplication);
        let mut valid = 0u8;
        let on = CFPreferencesGetAppBooleanValue(key, kCFPreferencesAnyApplication, &mut valid);
        CFRelease(key as *mut c_void);
        valid == 0 || on != 0
    }
}

#[cfg(not(target_os = "macos"))]
pub fn period_substitution() -> bool {
    false
}

fn tail_chars(s: &str, n: usize) -> String {
    let len = s.chars().count();
    s.chars().skip(len.saturating_sub(n)).collect()
}

/// A second Tab this soon after a word-Tab takes the rest of the phrase; slower Tabs go on word by word.
pub const DOUBLE_TAB_S: f64 = 0.3;

#[derive(Debug, PartialEq)]
pub enum TabAct {
    /// A rewrite preview: one Tab replaces the span with the whole rewrite.
    Rewrite,
    /// The next word (with its leading space, or the rest of a word being typed).
    Word,
    /// Everything still grey.
    Rest,
}

/// What a Tab does, given the time of the last Tab that took a word, in seconds on one clock.
pub fn tab_act(rewrite: bool, last_word_tab: Option<f64>, now: f64) -> TabAct {
    if rewrite {
        TabAct::Rewrite
    } else if last_word_tab.is_some_and(|t| now - t <= DOUBLE_TAB_S) {
        TabAct::Rest
    } else {
        TabAct::Word
    }
}

/// Which of Tab, ⌘→ and Esc the app takes from the system.
#[derive(Debug, PartialEq, Clone, Copy)]
pub enum Keys {
    None,
    /// Tab alone: just after a Tab accept (a stray second Tab is held back), or with TAB_HOLD while
    /// a model call is out.
    TabOnly,
    All,
}

/// All three while grey text shows or a word-Tab is being written; Tab alone inside the stray-Tab
/// window or while a held call is out; else none, so Tab, ⌘→ and Esc reach the app.
pub fn keys_taken(showing: bool, accepting_word: bool, tab_guard: bool, pending: bool) -> Keys {
    if showing || accepting_word {
        Keys::All
    } else if tab_guard || pending {
        Keys::TabOnly
    } else {
        Keys::None
    }
}

/// A Tab this soon after a Tab accept that finds nothing grey is the second of a double Tab or a
/// Tab rhythm, not a tab character: it is held back (counted as a stray Tab).
pub fn stray(last_accept_tab: Option<f64>, now: f64) -> bool {
    last_accept_tab.is_some_and(|t| now - t <= DOUBLE_TAB_S)
}

/// Design B of the stray-Tab comparison (typing-perf/result.md): also hold a Tab pressed while a
/// model call is out, and accept with it if grey text comes within TAB_HOLD_MAX_S, else pass it on.
// shortcut: a build-time switch for the head-to-head test only; it lost (form fields), so it is off.
const TAB_HOLD: bool = option_env!("TYPIST_TAB_HOLD").is_some();
const TAB_HOLD_MAX_S: f64 = 0.25;

static EPOCH: Mutex<Option<Instant>> = Mutex::new(None);
/// When the last word-Tab was pressed, in seconds since EPOCH.
static LAST_WORD_TAB: Mutex<Option<f64>> = Mutex::new(None);
/// When the last Tab accept finished writing what was grey (nothing left).
static LAST_ACCEPT_TAB: Mutex<Option<f64>> = Mutex::new(None);
/// A second Tab came while the first one's word was still being written: write the rest after it.
static REST_WANTED: AtomicBool = AtomicBool::new(false);
/// A word-Tab or ⌘→ is being written.
static WORD_IN_FLIGHT: AtomicBool = AtomicBool::new(false);
/// TAB_HOLD: a model call is out, and a Tab came while it was.
static PENDING: AtomicBool = AtomicBool::new(false);
static HELD: AtomicBool = AtomicBool::new(false);
/// The shown suggestion has had an accept (for Event::Taken).
static TAKEN: AtomicBool = AtomicBool::new(false);

fn now_s() -> f64 {
    lock(&EPOCH).get_or_insert_with(Instant::now).elapsed().as_secs_f64()
}

fn stat(e: Event, n: u64) {
    super::typing_stats::record(e, n);
}

fn taken() {
    if !TAKEN.swap(true, Ordering::SeqCst) {
        stat(Event::Taken, 1);
    }
}

fn refresh_keys(app: &Host) {
    let guard = stray(*lock(&LAST_ACCEPT_TAB), now_s());
    set_keys(app, keys_taken(showing(), WORD_IN_FLIGHT.load(Ordering::SeqCst), guard, PENDING.load(Ordering::SeqCst)));
}

/// Gives a Tab the app took back to the app in front, as if it had never been taken.
fn pass_tab(app: &Host) {
    set_keys(app, Keys::None);
    #[cfg(target_os = "macos")]
    {
        #[link(name = "CoreGraphics", kind = "framework")]
        extern "C" {
            fn CGEventCreateKeyboardEvent(source: *const std::ffi::c_void, key: u16, down: bool) -> *mut std::ffi::c_void;
            fn CGEventPost(tap: u32, event: *mut std::ffi::c_void);
        }
        #[link(name = "CoreFoundation", kind = "framework")]
        extern "C" {
            fn CFRelease(cf: *mut std::ffi::c_void);
        }
        for down in [true, false] {
            // SAFETY: a keyboard event for the Tab key (48), posted to the HID tap and released.
            unsafe {
                let e = CGEventCreateKeyboardEvent(std::ptr::null(), 48, down);
                if !e.is_null() {
                    CGEventPost(0, e);
                    CFRelease(e);
                }
            }
        }
    }
    std::thread::sleep(Duration::from_millis(30));
    refresh_keys(app);
}

/// Tab: the next word, or with a quick second Tab the rest of the phrase. A rewrite preview is
/// replaced whole. With nothing grey: a stray Tab is held back, else it goes on to the app.
fn tab(app: &Host) {
    let now = now_s();
    if WORD_IN_FLIGHT.load(Ordering::SeqCst) {
        REST_WANTED.store(true, Ordering::SeqCst);
        return;
    }
    // Its own statement: a match scrutinee keeps its guard to the end of the match, and pass_tab
    // below locks SHOWING again on this (the main) thread, which hung the whole app.
    let shown = lock(&SHOWING).as_ref().map(|g| g.rewrite.is_some());
    let rewrite = match shown {
        Some(rewrite) => rewrite,
        None if stray(*lock(&LAST_ACCEPT_TAB), now) => return stat(Event::StrayTab, 1),
        None if PENDING.load(Ordering::SeqCst) => {
            HELD.store(true, Ordering::SeqCst);
            let app = app.clone();
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_secs_f64(TAB_HOLD_MAX_S));
                if HELD.swap(false, Ordering::SeqCst) {
                    pass_tab(&app);
                }
            });
            return;
        }
        None => return pass_tab(app),
    };
    let last = lock(&LAST_WORD_TAB).take();
    match tab_act(rewrite, last, now) {
        TabAct::Rewrite | TabAct::Rest => accept(app, true),
        TabAct::Word => {
            *lock(&LAST_WORD_TAB) = Some(now);
            accept_word(app, true)
        }
    }
}

/// Keeps a stray second Tab from reaching the app for DOUBLE_TAB_S after a Tab accept.
fn guard_tab(app: &Host) {
    *lock(&LAST_ACCEPT_TAB) = Some(now_s());
    let app = app.clone();
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_secs_f64(DOUBLE_TAB_S + 0.05));
        refresh_keys(&app);
    });
}

/// Writes all the grey text at the caret through the card's Insert path, off the main thread. A
/// rewrite preview replaces the span and its marks instead.
fn accept(app: &Host, via_tab: bool) {
    let Some(g) = lock(&SHOWING).take() else { return };
    if g.rewrite.is_none() {
        taken();
        stat(if via_tab { Event::TabPhrase } else { Event::CmdWord }, 1);
        stat(Event::KeysSaved, (g.text.chars().count() as u64).saturating_sub(if via_tab { 1 } else { 2 }));
        if via_tab {
            guard_tab(app);
        }
    }
    ACCEPTING.store(true, Ordering::SeqCst);
    hide(app);
    std::thread::spawn(move || {
        let t = Instant::now();
        let ok = match &g.rewrite {
            Some((units, _, tail)) => g.target.replace_before(*units as i64, &format!("{}{tail}", g.text)).is_ok(),
            None => g.target.insert(&g.text, false).is_ok(),
        };
        add_timing(json!({"acceptMs": ms(t), "accepted": ok}));
        drop(g);
        ACCEPTING.store(false, Ordering::SeqCst);
    });
}

fn cmd_word(app: &Host) {
    accept_word(app, false)
}

/// Tab or ⌘→: write only the next word, and keep the rest showing at the new caret.
fn accept_word(app: &Host, via_tab: bool) {
    let Some(g) = lock(&SHOWING).take() else { return };
    if g.rewrite.is_some() {
        *lock(&SHOWING) = Some(g);
        return;
    }
    let (word, rest) = next_word(&g.text);
    if rest.trim().is_empty() {
        *lock(&SHOWING) = Some(g);
        return accept(app, via_tab);
    }
    let word = word.to_string();
    taken();
    stat(if via_tab { Event::TabWord } else { Event::CmdWord }, 1);
    stat(Event::KeysSaved, (word.chars().count() as u64).saturating_sub(if via_tab { 1 } else { 2 }));
    ACCEPTING.store(true, Ordering::SeqCst);
    WORD_IN_FLIGHT.store(true, Ordering::SeqCst);
    REST_WANTED.store(false, Ordering::SeqCst);
    // Only the grey text goes: the keys stay taken until the word is written (keys_taken).
    #[cfg(target_os = "macos")]
    app.ghost_hide();
    let app = app.clone();
    std::thread::spawn(move || {
        let t = Instant::now();
        let ok = g.target.insert(&word, false).is_ok();
        add_timing(json!({"acceptMs": ms(t), "accepted": ok, "oneWord": true}));
        // The whole suggestion and the text it followed: follow() trims what was just written and
        // reads the field afresh (the old target still holds the caret from before the word).
        *lock(&SHOWING) = ok.then_some(g);
        #[cfg(target_os = "macos")]
        let kept = ok && follow(&app, crate::selection::current().as_ref());
        #[cfg(not(target_os = "macos"))]
        let kept = false;
        WORD_IN_FLIGHT.store(false, Ordering::SeqCst);
        if kept && REST_WANTED.swap(false, Ordering::SeqCst) {
            // A second Tab came while the word was being written: the rest now, as a double Tab.
            ACCEPTING.store(false, Ordering::SeqCst);
            return accept(&app, true);
        }
        if !kept && via_tab {
            // Nothing grey left after a word-Tab: a quick next Tab is the rhythm, not a tab.
            guard_tab(&app);
        }
        if kept { refresh_keys(&app) } else { hide(&app) }
        ACCEPTING.store(false, Ordering::SeqCst);
    });
}

/// Esc: the suggestion goes and this app stays quiet for ESC_PAUSE_S.
/// A rewrite preview: Esc keeps the person's words and takes out only the trigger (two or three
/// spaces leave one). The span is written back without it rather than the trigger deleted: Chrome
/// ignores an empty AX write, and a write with text has the paste fallback.
fn dismiss(app: &Host) {
    let Some(g) = lock(&SHOWING).take() else { return hide(app) };
    if g.rewrite.is_none() {
        stat(Event::Dismissed, 1);
    }
    *lock(&PAUSED) = Some((g.pid, Instant::now() + Duration::from_secs_f64(ESC_PAUSE_S)));
    lock(&ANSWERS).silence();
    hide(app);
    if let Some((units, own, tail)) = g.rewrite.clone() {
        ACCEPTING.store(true, Ordering::SeqCst);
        std::thread::spawn(move || {
            let ok = g.target.replace_before(units as i64, &format!("{own}{tail}")).is_ok();
            add_timing(json!({"rewriteKept": true, "marksRemoved": ok}));
            drop(g);
            ACCEPTING.store(false, Ordering::SeqCst);
        });
    }
}

/// Tab, ⌘→ and Esc belong to the suggestion only while it shows (keys_taken). ⌘→ is the next-word key of
/// GitHub Copilot and Cursor on the Mac; suggestions show only at a line's end, where ⌘→ (go to
/// the end of the line) does nothing in the app.
fn set_keys(app: &Host, want: Keys) {
    let keys: [(Key, fn(&Host)); 3] = [(Key::Tab, tab), (Key::CmdRight, cmd_word), (Key::Esc, dismiss)];
    for (i, (key, act)) in keys.into_iter().enumerate() {
        let on = want == Keys::All || (want == Keys::TabOnly && i == 0);
        let host = app.clone();
        app.take_key(key, on, Box::new(move || act(&host)));
    }
}

fn hide(app: &Host) {
    lock(&SHOWING).take();
    refresh_keys(app);
    #[cfg(target_os = "macos")]
    app.ghost_hide();
}

/// The grey text in a click-through, non-activating panel, its left edge at the caret.
#[cfg(target_os = "macos")]
fn show(app: &Host, x: f64, top: f64, h: f64, text: &str) {
    let px = font_px(h);
    app.ghost_show(x, top, ghost_width(text, px), h, super::ghost::Draw::Text { text, px });
}

#[cfg(not(target_os = "macos"))]
fn show(_: &Host, _: f64, _: f64, _: f64, _: &str) {}

/// The rewrite preview's box: (width, height) for `text` at a `h`-point line.
pub fn preview_size(text: &str, h: f64) -> (f64, f64) {
    let px = font_px(h);
    let w = 460.0;
    let per_line = ((w - 20.0) / (px * 0.55)).max(10.0);
    let lines: f64 = text.split('\n').map(|l| (l.chars().count() as f64 / per_line).ceil().max(1.0)).sum();
    (w, (lines + 1.0) * (px * 1.35) + 16.0)
}

/// The rewrite preview, in a box just under the caret's line: its text, then the keys (after
/// `note`, when the fix shows untranslated).
#[cfg(target_os = "macos")]
fn show_preview(app: &Host, x: f64, bottom: f64, h: f64, text: &str, note: Option<&str>) {
    let (w, ph) = preview_size(text, h);
    app.ghost_show((x - 12.0).max(0.0), bottom + 4.0, w, ph, super::ghost::Draw::Preview { text, px: font_px(h), note });
}

#[cfg(not(target_os = "macos"))]
fn show_preview(_: &Host, _: f64, _: f64, _: f64, _: &str, _: Option<&str>) {}

#[cfg(test)]
#[path = "typing_bench.rs"]
mod typing_bench;

#[cfg(test)]
mod tests {
    use super::*;

    /// Nothing turned off: the default.
    const LIST: &str = "";
    fn at<'a>(app: &'a str, host: &'a str, private: bool) -> Where<'a> {
        Where { app, browser: crate::selection::place::BROWSERS.contains(&app), host, private }
    }

    #[test]
    fn prefix_rules() {
        assert_eq!(prefix_for("Thanks for the", ""), Ok("Thanks for the".into()));
        assert_eq!(prefix_for("Thanks for", ""), Err("short"));
        assert_eq!(prefix_for("Thanks for the qu", "ick"), Err("midword"));
        assert_eq!(prefix_for("Thanks for the ", "\nnext line"), Ok("Thanks for the ".into()));
        assert_eq!(prefix_for("Thanks for the ", "next"), Err("midline"), "grey text would cover the text after the caret");
        let long = "word ".repeat(400);
        assert_eq!(prefix_for(&long, "").unwrap().chars().count(), PREFIX_CHARS, "only the last 1,000 characters");
    }

    #[test]
    fn the_secret_check_runs_before_any_model_call() {
        assert_eq!(prefix_for("my key is AKIAABCDEFGHIJKLMNOP and", ""), Err("secret"));
        assert_eq!(prefix_for("the password: hunter2hunter2 and then", ""), Err("secret"));
        // prefix_for takes no settings: the privacy.secretGuard switch can't turn this check off.
    }

    #[test]
    fn only_text_before_the_caret_reaches_a_model() {
        let p = prefix_for("Dear team, the plan is to ", "\nSECRET AFTER CARET").unwrap();
        assert!(!ollama_body("qwen2.5:1.5b", &p).contains("AFTER CARET"));
        assert!(!chat_api_prompt(&p).contains("AFTER CARET"));
        let b: Value = serde_json::from_str(&ollama_body("qwen2.5:1.5b", &p)).unwrap();
        assert_eq!(b["prompt"], json!(p));
        assert_eq!(b["raw"], json!(true));
    }

    #[test]
    fn on_by_default_with_the_local_model() {
        // Typist is the feature, so it starts on; suggestions still wait for Accessibility and an
        // on-device model (typing_checks_only_the_models_picked).
        let s = settings::Settings::default();
        assert!(s.typing_enabled);
        // The owner's pick: Backward on with two spaces in the same language, Forward off.
        assert!(s.typing_backward && !s.typing_forward);
        assert_eq!((s.typing_trigger.as_str(), s.typing_write_in.as_str()), ("spaces", "same"));
        assert!(running(&s), "Backward alone keeps Typist watching");
        assert!(!running(&settings::Settings { typing_backward: false, ..settings::Settings::default() }), "both off: nothing is read");
        assert!(!running(&settings::Settings { typing_enabled: false, typing_forward: true, ..settings::Settings::default() }));
        for k in ["typing.backward", "typing.forward"] {
            assert!(!settings::entry(k).unwrap().has(settings::SHARE), "{k}: an imported setup never turns it on");
        }
        assert_eq!((s.typing_with.as_str(), s.typing_model.as_str(), s.typing_pause_ms), ("auto", "qwen2.5:1.5b", 550));
        let e = settings::entry("typing.enabled").unwrap();
        assert!(!e.has(settings::SHARE), "an imported setup never turns it on");
        assert!(settings::entry("typing.with").unwrap().has(settings::OFF_MAC), "the Chat API is marked as leaving the Mac");
    }

    #[test]
    fn secure_input_and_password_fields_never_get_a_suggestion() {
        assert_eq!(refused(LIST, &at("com.apple.TextEdit", "", false), true), Err("secure"));
        assert_eq!(refused(LIST, &at("com.google.Chrome", "example.com", false), true), Err("secure"));
        // Password fields: the read refuses them (SelError::Secure) before any text is taken.
        let src = include_str!("completions.rs");
        let code = &src[..src.find("#[cfg(test)]\nmod tests").unwrap()];
        assert!(code.contains(concat!("if e == SelError::", "Secure { \"secure\" }")));
    }

    #[test]
    fn private_windows_never_get_a_suggestion() {
        assert_eq!(refused(LIST, &at("com.google.Chrome", "example.com", true), false), Err("private"));
        assert_eq!(refused(LIST, &at("com.apple.Safari", "", true), false), Err("private"));
        assert_eq!(refused(LIST, &at("com.google.Chrome", "example.com", false), false), Ok(()));
    }

    #[test]
    fn terminals_password_managers_and_typist_are_denied_with_nothing_listed() {
        for app in ["com.apple.Terminal", "com.googlecode.iterm2", "com.1password.1password", "com.bitwarden.desktop", "com.apple.keychainaccess", "com.apple.Passwords", "ink.yelly.typist"] {
            assert_eq!(app_may(LIST, app), Err("denied"), "{app}");
            assert_eq!(refused(LIST, &at(app, "", false), false), Err("denied"), "{app}");
        }
        #[cfg(target_os = "macos")]
        for t in DENY.iter().take(8) {
            assert!(crate::selection::mac::is_terminal(t), "{t} is a terminal for the card too");
        }
    }

    #[test]
    fn on_everywhere_except_the_apps_and_sites_turned_off() {
        // Nothing listed: any app and any site.
        for app in ["com.apple.TextEdit", "com.microsoft.VSCode", "com.example.Unknown"] {
            assert_eq!(app_may(LIST, app), Ok(()), "{app}");
            assert_eq!(refused(LIST, &at(app, "", false), false), Ok(()), "{app}");
        }
        assert_eq!(refused(LIST, &at("com.google.Chrome", "anything.org", false), false), Ok(()));
        // A listed app is off; others stay on.
        let off = "com.apple.TextEdit,example.com";
        assert_eq!(app_may(off, "com.apple.TextEdit"), Err("offhere"));
        assert_eq!(refused(off, &at("com.apple.TextEdit", "", false), false), Err("offhere"));
        assert_eq!(app_may(off, "com.apple.Notes"), Ok(()));
        // A listed host is off in every browser, with its subdomains; other sites stay on.
        assert_eq!(app_may(off, "com.google.Chrome"), Ok(()), "the site is checked after the read");
        assert_eq!(refused(off, &at("com.google.Chrome", "example.com", false), false), Err("offhere"));
        assert_eq!(refused(off, &at("com.apple.Safari", "docs.example.com", false), false), Err("offhere"));
        assert_eq!(refused(off, &at("com.google.Chrome", "example.org", false), false), Ok(()));
        assert_eq!(refused(off, &at("com.google.Chrome", "notexample.com", false), false), Ok(()));
        // A host only counts in a browser.
        assert_eq!(refused(off, &at("com.apple.Notes", "example.com", false), false), Ok(()));
        // Listing a whole browser turns off all its sites.
        assert_eq!(app_may("com.google.Chrome", "com.google.Chrome"), Err("offhere"));
        assert!(apps_ok("") && apps_ok("example.com, com.apple.Notes"));
        assert!(!apps_ok("bad entry") && !apps_ok("a;b") && !apps_ok("x/y"));
    }

    #[test]
    fn the_hard_guards_hold_whatever_the_list_says() {
        for off in ["", "com.apple.Notes", "example.org,com.google.Chrome.canary"] {
            assert_eq!(refused(off, &at("com.apple.TextEdit", "", false), true), Err("secure"), "Secure Input / a password field: {off}");
            assert_eq!(refused(off, &at("com.google.Chrome", "example.com", true), false), Err("private"), "{off}");
            assert_eq!(app_may(off, "ink.yelly.typist"), Err("denied"));
        }
    }

    #[test]
    fn the_menu_row_never_names_a_denied_app_a_private_window_or_a_bare_browser() {
        let f = |id: &str, name: &str| crate::selection::FrontApp { id: id.into(), name: name.into(), pid: 1 };
        set_last(&f("com.apple.TextEdit", "TextEdit"), false, Some(""));
        assert_eq!(last_place().unwrap().app, "com.apple.TextEdit");
        set_last(&f("com.google.Chrome", "Google Chrome"), true, Some("example.com"));
        assert_eq!(last_place().unwrap().host, "example.com");
        set_last(&f("com.google.Chrome", "Google Chrome"), true, Some(""));
        assert_eq!(last_place(), None, "no site known: no row that would turn off the whole browser");
        set_last(&f("com.google.Chrome", "Google Chrome"), true, None);
        assert_eq!(last_place(), None, "private window");
        set_last(&f("ink.yelly.typist", "Typist"), false, Some(""));
        assert_eq!(last_place(), None);
    }

    /// Runs `choose` and counts how often it asked whether Apple's model is ready.
    fn pick(with: &str, explicit: Option<&str>, apple: Result<(), &'static str>) -> (Result<Model, &'static str>, usize) {
        let asked = std::cell::Cell::new(0);
        let got = choose(with, explicit, || {
            asked.set(asked.get() + 1);
            apple
        });
        (got, asked.get())
    }

    #[test]
    fn apple_first_then_ollama_only_when_picked() {
        use Model::*;
        // Nothing saved: Apple's model alone, and Ollama is never asked.
        assert_eq!(pick("auto", None, Ok(())), (Ok(Apple), 1));
        assert_eq!(pick("auto", None, Err("notready")), (Err("notready"), 1), "Apple's reason, for Settings");
        // Picked for typing.
        assert_eq!(pick("apple", Some("apple"), Ok(())), (Ok(Apple), 1));
        assert_eq!(pick("apple", Some("apple"), Err("disabled")), (Err("disabled"), 1), "Apple picked: no fallback");
        assert_eq!(pick("auto", Some("auto"), Ok(())), (Ok(Apple), 1), "Auto picked for typing is a pick");
        assert_eq!(pick("auto", Some("auto"), Err("disabled")), (Ok(Ollama), 1));
        assert_eq!(pick("ollama", Some("ollama"), Ok(())), (Ok(Ollama), 0), "Ollama for typing: Apple isn't asked");
        assert_eq!(pick("chatapi", Some("chatapi"), Ok(())), (Ok(ChatApi), 0), "the Chat API checks no on-device model");
        // Never fall back to the Chat API on its own: it sends typing off the Mac.
        for explicit in [None, Some("auto"), Some("apple")] {
            for apple in [Err("disabled"), Err("notready"), Err("device")] {
                assert_ne!(pick("auto", explicit, apple).0, Ok(ChatApi));
            }
        }
    }

    #[test]
    fn typing_checks_only_the_models_picked() {
        let dir = std::env::temp_dir().join(format!("typist-typing-pick-{}", crate::core::token_hex()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("settings.json");
        let on = json!({"typing.enabled": true});
        settings::update(&path, on.as_object().unwrap()).unwrap();
        let s = settings::load(&path);
        assert!(s.typing_enabled);
        assert_eq!(settings::typing_pick(&path), None);
        assert_eq!(wants_local(&s, &path), (true, false), "nothing saved: Apple's model, and Ollama isn't asked");
        settings::update(&path, json!({"typing.with": "apple"}).as_object().unwrap()).unwrap();
        assert_eq!(settings::typing_pick(&path).as_deref(), Some("apple"));
        assert_eq!(wants_local(&settings::load(&path), &path), (true, false));
        settings::update(&path, json!({"typing.with": "chatapi"}).as_object().unwrap()).unwrap();
        assert_eq!(wants_local(&settings::load(&path), &path), (false, false), "the Chat API: no on-device model is checked");
        // A route an older build offered reads as Auto: Apple's model, then Ollama.
        std::fs::write(&path, r#"{"version":1,"minReader":1,"settings":{"typing.enabled":true,"typing.with":"retired-route"}}"#).unwrap();
        assert_eq!(wants_local(&settings::load(&path), &path), (true, true));
        // Suggestions off: nothing is checked, whatever was picked for typing.
        settings::update(&path, json!({"typing.enabled": false}).as_object().unwrap()).unwrap();
        assert_eq!(wants_local(&settings::load(&path), &path), (false, false));
        // In the watch thread the Apple helper starts only through prewarm or choose, and both sit
        // behind allowed(): the source keeps them there.
        let src = include_str!("completions.rs");
        let code = &src[..src.find("#[cfg(test)]\nmod tests").unwrap()];
        assert!(code.contains("if apple_ok {\n                    apple_prewarm(s.typing_forward);"));
        assert!(code.contains("if apple_ok && warmed.is_none_or("));
        assert_eq!(code.matches("apple_prewarm(s.typing_forward);").count(), 2);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn apple_prompt_is_short_and_holds_only_the_text_before_the_caret() {
        let p = prefix_for("Dear team, the plan is to ", "\nSECRET AFTER CARET").unwrap();
        assert!(!apple_prompt(&p).contains("AFTER CARET"));
        assert!(apple_prompt(&p).ends_with("Dear team, the plan is to "));
        let long = "word ".repeat(400);
        let lp = apple_prompt(&prefix_for(&long, "").unwrap());
        assert!(lp.chars().count() <= APPLE_PREFIX_CHARS + "Continue this text:\n".len());
    }

    #[test]
    fn apple_replies_lose_echoes_and_quotes() {
        let p = "Can we move our 1:1 to Thursday? I have a conflict with the";
        assert_eq!(without_echo(p, "Can we move our 1:1 to Thursday? I have a conflict with the meeting at 3"), " meeting at 3");
        assert_eq!(without_echo(p, "with the team offsite"), " team offsite");
        assert_eq!(without_echo(p, "\"team offsite\""), "team offsite");
        assert_eq!(without_echo(p, "team offsite"), "team offsite");
        assert_eq!(phrase(p, &joined(p, &without_echo(p, "team offsite")), End::Stopped).as_deref(), Some(" team offsite"));
        assert_eq!(without_echo("谢谢你的反馈，我会在明天之前", "我会在明天之前回复你"), "回复你");
    }

    #[test]
    fn chinese_counts_by_character() {
        assert_eq!(prefix_for("这个问题的根本原因是", ""), Ok("这个问题的根本原因是".into()));
        assert_eq!(prefix_for("谢谢你", ""), Err("short"));
        // Two characters are a word (word_count), so an Apple reply in Chinese stops at its clause mark.
        assert_eq!(word_count("请各位提前准备"), 4);
        assert_eq!(phrase("大家好，今天的会议改到下午三点，", "请各位提前准备好相关资料，然后我们再讨论", End::Stopped).as_deref(), Some("请各位提前准备好相关资料，"));
        assert_eq!(joined("这个问题的根本原因是", "系统设计"), "系统设计", "no space between Chinese words");
        assert_eq!(joined("麻烦帮忙看一下这个 CR，主要改动是", "增加 API"), "增加 API");
    }

    #[test]
    fn the_watch_asks_once_after_the_pause() {
        let mut w = Watch::default();
        w.reset(0.0, 0.0);
        assert_eq!(w.feed(1.0, 0.0, 0.0, 0.4), Step::Nothing, "nothing typed since the switch went on");
        assert_eq!(w.feed(1.0, 1.0, 0.0, 0.4), Step::Typed);
        assert_eq!(w.feed(1.2, 1.0, 0.0, 0.4), Step::Nothing);
        assert_eq!(w.feed(1.3, 1.25, 0.0, 0.4), Step::Typed, "another key restarts the pause");
        assert_eq!(w.feed(1.6, 1.25, 0.0, 0.4), Step::Nothing);
        assert_eq!(w.feed(1.66, 1.25, 0.0, 0.4), Step::Ask);
        assert_eq!(w.feed(3.0, 1.25, 0.0, 0.4), Step::Nothing, "asked once");
        assert_eq!(w.feed(3.1, 3.05, 0.0, 0.4), Step::Typed);
        assert_eq!(w.feed(3.2, 3.05, 3.15, 0.4), Step::Hide, "a click hides and cancels the ask");
        assert_eq!(w.feed(4.0, 3.05, 3.15, 0.4), Step::Nothing);
    }

    #[test]
    fn ollama_lets_go_of_the_model_soon_after_typing_stops() {
        let b: Value = serde_json::from_str(&ollama_body("qwen2.5:1.5b", "the next step is to")).unwrap();
        assert_eq!(b["keep_alive"], json!("2m"), "not the old 10m: a loaded model holds about 1.95 GB");
        let u: Value = serde_json::from_str(&unload_body("qwen2.5:1.5b")).unwrap();
        assert_eq!((u["model"].as_str(), &u["keep_alive"]), (Some("qwen2.5:1.5b"), &json!(0)));
        assert!(u.get("prompt").is_none(), "an unload carries no text and loads nothing");
        lock(&LOADED).take();
        assert!(!unload(), "nothing asked since the last unload: Ollama isn't contacted");
    }

    #[test]
    fn earlier_answers_are_reused_while_the_typed_text_follows_them() {
        let mut a = Answers::default();
        let p = "Thanks for the quick reply. I will update the";
        a.put(7, p, Some(" document and send it over.".into()));
        assert_eq!(a.get(7, p, ""), Known::Show(" document and send it over.".into()), "the same text: an arrow key, ⌘C, or deleted back");
        assert_eq!(a.get(7, &format!("{p} docu"), ""), Known::Show("ment and send it over.".into()), "typed on along it");
        assert_eq!(a.get(7, &format!("{p} document "), ""), Known::Show("and send it over.".into()));
        assert_eq!(a.get(7, &format!("{p} document and send it"), ""), Known::Show(" over.".into()), "one word that ends the sentence still shows");
        a.put(7, "Let me know about the", Some(" new plan and dates".into()));
        assert_eq!(a.get(7, "Let me know about the new plan and", ""), Known::Unknown, "one word left that doesn't end the sentence: ask");
        a.list.pop();
        assert_eq!(a.get(7, &format!("{p} plan"), ""), Known::Unknown, "typed something else");
        assert_eq!(a.get(8, p, ""), Known::Unknown, "another app");
        a.put(7, "We checked the queue and", None);
        assert_eq!(a.get(7, "We checked the queue and", ""), Known::Silent, "nothing worth showing here: not asked again");
        a.silence();
        assert_eq!(a.get(7, &format!("{p} docu"), ""), Known::Unknown, "after Esc nothing comes back from memory");
        for i in 0..40 {
            a.put(7, &format!("prefix {i}"), None);
        }
        assert_eq!(a.list.len(), ANSWERS_MAX);
        // Mid-word still asks: the cache sits after prefix_for, which keeps mid-word asks.
        assert_eq!(prefix_for("Please send the attached docum", ""), Ok("Please send the attached docum".into()));
    }

    #[test]
    fn model_calls_have_a_budget_and_back_off_when_slow() {
        let mut b = Budget::default();
        assert!((0..ASKS_PER_MIN).all(|i| b.take(i as f64)));
        assert!(!b.take(45.0), "at most ASKS_PER_MIN a minute");
        assert!(b.take(61.0), "the oldest dropped out of the minute");
        let mut b = Budget::default();
        assert!(b.take(0.0));
        b.took(0.5, 2000.0);
        assert!(!b.take(5.0), "a slow answer: quiet for BACKOFF_S");
        assert!(b.take(11.0));
    }

    #[test]
    fn the_watch_sleeps_a_second_while_off() {
        assert_eq!(tick(false), Duration::from_secs(1));
        assert_eq!(tick(true), POLL);
        assert_eq!(settings::Settings::default().typing_pause_ms, 550);
    }

    #[test]
    fn tab_takes_a_word_and_a_quick_double_tab_takes_the_rest() {
        let text = " review the plan with the team.";
        assert_eq!(tab_act(false, None, 10.0), TabAct::Word, "a single Tab: one word");
        assert_eq!(next_word(text), (" review", " the plan with the team."), "with its leading space");
        assert_eq!(next_word("ent and the attached video."), ("ent", " and the attached video."), "mid-word: the word is finished first");
        assert_eq!(tab_act(false, Some(10.0), 10.18), TabAct::Rest, "a second Tab within 300 ms: the rest of the phrase");
        assert_eq!(tab_act(false, Some(10.0), 10.29), TabAct::Rest);
        // Slow Tabs, 500 ms apart: word by word.
        let mut last = None;
        let mut acts = Vec::new();
        for now in [20.0, 20.5, 21.0] {
            let a = tab_act(false, last.take(), now);
            if a == TabAct::Word {
                last = Some(now);
            }
            acts.push(a);
        }
        assert_eq!(acts, [TabAct::Word, TabAct::Word, TabAct::Word]);
        let mut words = Vec::new();
        let mut rest = text;
        while !rest.is_empty() {
            let (w, r) = next_word(rest);
            words.push(w);
            rest = r;
        }
        assert_eq!(words, [" review", " the", " plan", " with", " the", " team."]);
    }

    #[test]
    fn a_double_mark_right_after_esc_still_rewrites() {
        let span = match trigger::find("pls send deck fri;;", true) { Found::Span(s) => Found::Span(s), f => panic!("{f:?}") };
        assert_eq!(route(&span, true, true), Route::Rewrite, "the Esc pause quiets suggestions only");
        assert_eq!(route(&span, false, true), Route::Rewrite);
        assert_eq!(route(&Found::None, true, true), Route::Paused);
        assert_eq!(route(&Found::None, false, true), Route::Suggest);
        assert_eq!(route(&Found::Pending, true, true), Route::Mark);
        assert_eq!(route(&span, true, false), Route::NoRewrite, "never in a code editor");
        assert_eq!(route(&Found::Refused("long"), true, true), Route::Rewrite, "rewrite_here says why");
    }

    #[test]
    fn the_rewrite_preview_takes_one_tab_for_all_of_it() {
        assert_eq!(tab_act(true, None, 1.0), TabAct::Rewrite);
        assert_eq!(tab_act(true, Some(0.9), 1.0), TabAct::Rewrite, "not split by a recent word-Tab");
    }

    #[test]
    fn tab_with_no_suggestion_reaches_the_app() {
        assert_eq!(keys_taken(false, false, false, false), Keys::None, "nothing grey, nothing being written, no recent accept: Tab, ⌘→ and Esc reach the app");
        assert_eq!(keys_taken(true, false, false, false), Keys::All);
        assert_eq!(keys_taken(false, true, false, false), Keys::All, "a word-Tab still being written keeps a quick second Tab");
        assert_eq!(keys_taken(false, false, true, false), Keys::TabOnly, "after a Tab accept only Tab is held, so Esc and ⌘→ still reach the app");
        assert!(!TAB_HOLD, "the hold-while-pending design is a test build only");
    }

    #[test]
    fn a_tab_right_after_a_tab_accept_is_held_back_and_later_ones_are_not() {
        assert!(stray(Some(10.0), 10.12), "the second Tab of a double Tab when the first took the last word");
        assert!(stray(Some(10.0), 10.29));
        assert!(!stray(Some(10.0), 10.5), "a real Tab half a second later goes to the app");
        assert!(!stray(None, 10.0));
    }

    #[test]
    fn typing_on_trims_the_suggestion() {
        assert_eq!(trimmed(" review the plan", "the next step is to", "the next step is to r"), Some("eview the plan".into()));
        assert_eq!(trimmed(" review the plan", "the next step is to", "the next step is to review"), Some(" the plan".into()));
        assert_eq!(trimmed(" review the plan", "the next step is to", "the next step is to x"), None, "typed something else");
        assert_eq!(trimmed(" review the plan", "the next step is to", "the next step is t"), None, "backspace");
        assert_eq!(trimmed(" review the plan", "the next step is to", "the next step is to review the plan"), None, "typed all of it");
        assert_eq!(trimmed(" review the plan", "the next step is to", "the next step is to"), None);
    }

    fn done(prefix: &str, raw: &str) -> String {
        phrase(prefix, raw, End::Stopped).unwrap()
    }

    #[test]
    fn phrase_length_rules() {
        let p = "the next step is to";
        // Ends at the first clause mark from PHRASE_MIN words, or at the sentence's end.
        assert_eq!(done(p, " review the plan, then share it with the team."), " review the plan,");
        assert_eq!(done(p, " review it. Then we ship"), " review it.");
        assert_eq!(done(p, " review, the plan"), " review, the plan", "a comma before PHRASE_MIN words is not a break");
        // The first line only, and the model stopping is a break.
        assert_eq!(done(p, " review the plan\nNext line"), " review the plan");
        // One sentence at most, and never past PHRASE_MAX words: cut back to a content word.
        let long = " one two three four five six seven eight nine ten eleven twelve thirteen fourteen";
        assert_eq!(word_count(&done(p, long)), PHRASE_MAX);
        assert_eq!(done(p, " ask the team to review the numbers for the end of the"), " ask the team to review the numbers for the end", "no dangling 'of the'");
        assert_eq!(word_count(&phrase(p, long, End::Streaming).unwrap()), PHRASE_MAX, "reading stops at PHRASE_MAX");
        // Abbreviations don't end the sentence.
        assert_eq!(done("Please send it to", " Dr. Chen and the team"), " Dr. Chen and the team");
        // Chinese: two characters count as one word, and its punctuation breaks too.
        assert_eq!(word_count("我们决定下周"), 3);
        assert_eq!(done("我们讨论过了，我们决定", "下周再开会，然后通知大家"), "下周再开会，");
        assert_eq!(word_count("Hi team, thanks"), 3);
    }

    #[test]
    fn streaming_waits_for_the_break() {
        let p = "the next step is to";
        assert_eq!(phrase(p, " review the pl", End::Streaming), None, "the last piece may still grow");
        assert_eq!(phrase(p, " review the plan,", End::Streaming), None, "the comma may still be part of ',,' or a quote");
        assert_eq!(phrase(p, " review the plan, then", End::Streaming).as_deref(), Some(" review the plan,"));
        assert_eq!(phrase(p, " review the plan\n", End::Streaming).as_deref(), Some(" review the plan"), "a new line ends it");
        assert_eq!(phrase(p, " review", End::Cut).as_deref(), Some(" review"));
    }

    #[test]
    fn mid_word_finishes_the_word_then_continues() {
        // The model's own continuation of the letters typed is kept as is.
        assert_eq!(done("the number of stuck purch", "ase orders by the end of Q1."), "ase orders by the end of Q1.");
        // A model that re-types the word gets only the rest of it.
        assert_eq!(done("the number of stuck purch", " purchase orders by half,"), "ase orders by half,");
        assert_eq!(mended("send the upd", " Update tomorrow"), "ate tomorrow");
        // Not for a short word that is likely whole, or a different word.
        assert_eq!(mended("the next step is to", " today we"), " today we");
        assert_eq!(mended("the number of stuck purch", " orders by"), " orders by");
        // The rest of the word alone is one word: not enough unless it ends the sentence.
        assert_eq!(worth("the number of stuck purch", "ases", None), Err("oneword"));
        assert_eq!(worth("Thanks for your", " help.", None), Ok(()), "one word that ends the sentence");
        assert_eq!(worth("the number of stuck purch", "ase orders", None), Ok(()));
    }

    #[test]
    fn mid_word_asks_from_before_the_word() {
        assert_eq!(healing("review the attached docum"), "docum");
        assert_eq!(healing("the next step is to"), "", "under 3 letters: likely a whole word");
        assert_eq!(healing("the next step is "), "");
        assert_eq!(healing("我们决定"), "");
        assert_eq!(healed("docum", " document and the"), Healed::Rest("ent and the"));
        assert_eq!(healed("docum", " Document"), Healed::Rest("ent"));
        assert_eq!(healed("docum", " doc"), Healed::Wait);
        assert_eq!(healed("docum", " files"), Healed::NoMatch, "a word the user isn't typing");
        assert_eq!(healed("docum", "etation"), Healed::NoMatch);
        assert_eq!(healed("upd", " upd"), Healed::Rest(""));
        assert_eq!(healed("", " any"), Healed::Rest(" any"));
        assert_eq!(healed(" ", " latest version"), Healed::Rest("latest version"), "the space typed is taken off");
        assert_eq!(healed(" ", "s and"), Healed::NoMatch);
        // Junk after a sentence's end is its own piece, so the sentence ends there.
        assert_eq!(done("请大家", "准时参加。____"), "准时参加。");
        assert_eq!(done("we will", " ship in Q1.____ ok"), " ship in Q1.");
        assert_eq!(done("for", " example, e.g. the 3.5 release"), " example, e.g. the 3.5 release", "one word before the comma; e.g. and 3.5 end nothing");
        assert_eq!(pieces(" e.g. 3.5,"), vec![" e.g.", " 3.5,"]);
    }

    #[test]
    fn guards_prefer_silence() {
        let p = "Please review the attached document before the sync";
        assert_eq!(worth(p, " ...", None), Err("punct"));
        assert_eq!(worth(p, "", None), Err("punct"));
        assert_eq!(worth(p, " today", None), Err("oneword"));
        assert_eq!(worth(p, " sync on Monday", None), Err("repeat"), "doubles the last word");
        assert_eq!(worth(p, " on Monday on Monday", None), Err("repeat"));
        assert_eq!(worth(p, " the the plan", None), Err("repeat"));
        assert_eq!(worth(p, " please review the attached document", None), Err("repeat"), "text already there");
        assert_eq!(worth(p, " on Monday.", Some(-3.0)), Err("unsure"));
        assert_eq!(worth(p, " on Monday.", Some(-0.4)), Ok(()));
        assert_eq!(worth(p, " on Monday.", None), Ok(()), "no log-probabilities: no confidence check");
        // What follows the caret.
        assert!(repeats_after("\n- Yuliang will book the follow-up", " book the follow-up"));
        assert!(!repeats_after("\n- Yuliang will book the follow-up", " share the deck by Friday"));
        assert!(!repeats_after("", " share the deck"));
    }

    #[test]
    fn word_accept_takes_one_word_at_a_time() {
        assert_eq!(next_word(" review the plan,"), (" review", " the plan,"));
        assert_eq!(next_word(" plan, then"), (" plan,", " then"), "the punctuation goes with its word");
        assert_eq!(next_word("ase orders"), ("ase", " orders"), "the rest of a word first");
        assert_eq!(next_word("下周再开会，"), ("下周", "再开会，"));
        assert_eq!(next_word(" done."), (" done.", ""));
        // After the word is written, typing-through trims the rest.
        let before = "the next step is to";
        assert_eq!(trimmed(" review the plan,", before, "the next step is to review"), Some(" the plan,".into()));
    }

    #[test]
    fn the_rewrite_preview_is_its_own_kind() {
        let src = include_str!("completions.rs");
        let code = &src[..src.find("#[cfg(test)]\nmod tests").unwrap()];
        // Typing anything instead of Tab or Esc dismisses it (follow keeps only phrase suggestions).
        assert!(code.contains(".filter(|g| g.rewrite.is_none())"));
        // Tab replaces the span and its trigger, then the tail (one space after two or three
        // spaces); Esc takes out only the trigger; ⌘→ does nothing.
        assert!(code.contains("Some((units, _, tail)) => g.target.replace_before(*units as i64, &format!(\"{}{tail}\", g.text))"));
        assert!(code.contains("g.target.replace_before(units as i64, &format!(\"{own}{tail}\"))"));
        // The trigger is looked at before any phrase is asked for, so a ; pauses suggestions.
        let (t, p) = (code.find("let found = trigger::find_in(&wide_before,").unwrap(), code.find("let prefix = match prefix_for(&before, &after)").unwrap());
        assert!(t < p);
        assert!(code.contains("Route::Mark => return set_state(\"mark\")"));
        let (w, h) = preview_size(&"word ".repeat(60), 15.0);
        assert!(w == 460.0 && h > 4.0 * 15.0, "{h}");
    }

    #[test]
    fn ollama_asks_for_a_phrase() {
        let b: Value = serde_json::from_str(&ollama_body("qwen2.5:1.5b", "the plan is to")).unwrap();
        assert_eq!(b["logprobs"], json!(true));
        assert!(b["options"]["num_predict"].as_i64().unwrap() >= PHRASE_MAX as i64 * 2);
        assert_eq!(b["options"]["stop"], json!(["\n"]));
        assert!(chat_api_prompt("x").contains("2 to 6 words"));
    }

    #[test]
    fn joined_and_sizes() {
        assert_eq!(joined("next step is to", "review it"), " review it");
        assert_eq!(joined("next step is to ", "review it"), "review it");
        assert_eq!(joined("costs", ", which"), ", which");
        assert_eq!(font_px(15.0), 12.0);
        assert!(ghost_width("one two three four five six", 12.0) > 27.0 * 12.0 * 0.55, "wide enough not to cut words");
        assert_eq!(ghost_width(&"x".repeat(500), 12.0), 900.0);
    }

    /// Typed and suggested text never leaves memory: no file, log, print, metric or hand-off call
    /// in this file outside its tests, and the status Settings reads has no text field.
    #[test]
    fn nothing_typed_is_written_or_counted() {
        let src = include_str!("completions.rs");
        let code = &src[..src.find("#[cfg(test)]\nmod tests").unwrap()];
        for bad in ["std::fs", "File::", "OpenOptions", "println!", "eprintln!", "log::", "dbg!", "metrics", "send::", "frequent", "quick::", "write!", "writeln!"] {
            assert!(!code.contains(bad), "completions.rs must not use {bad}");
        }
        add_timing(json!({"readMs": 3.0, "modelMs": 90.0, "firstMs": 17.0, "shownMs": 100.0}));
        let st = status().to_string();
        assert!(!st.contains("text") && !st.contains("prefix") && !st.contains("before"), "{st}");
    }

    /// The typing examples the Apple and Ollama comparison scores: mail and Slack style, English and Chinese.
    pub const EXAMPLES: &[&str] = &[
        "Hi team, thanks for joining the review yesterday. As discussed, the next step is to",
        "Hi Priya, could you please send me the latest version of the",
        "I looked into the failed deployment and the root cause seems to be",
        "Thanks for the quick reply. I will update the document and",
        "Let me know if you have any questions about the",
        "Our goal for this quarter is to reduce the number of stuck purchase orders by",
        "Sorry I missed standup this morning, I was",
        "Can we move our 1:1 to Thursday? I have a conflict with the",
        "Quick update on the inbound forecast: volume at the Seattle site is",
        "Please find attached the weekly report. The main changes since last week are",
        "Happy Friday everyone! Just a reminder that the",
        "I'll be out of office from Monday to Wednesday, so please reach out to",
        "大家好，今天的会议改到下午三点，",
        "谢谢你的反馈，我会在明天之前",
        "这个问题的根本原因是",
        "麻烦帮忙看一下这个 CR，主要改动是",
        "我们这个季度的目标是把库存周转天数降低",
        "周末愉快！下周一我们",
    ];

    fn pct(mut xs: Vec<f64>, p: f64) -> f64 {
        xs.sort_by(|a, b| a.partial_cmp(b).unwrap());
        if xs.is_empty() {
            return f64::NAN;
        }
        let k = (xs.len() - 1) as f64 * p;
        let (lo, hi) = (k.floor() as usize, (k.ceil() as usize).min(xs.len() - 1));
        (xs[lo] + (xs[hi] - xs[lo]) * (k - lo as f64)).round()
    }

    /// Apple (the resident helper) and Ollama side by side, through the same code the app runs,
    /// with the 400 ms pause between a prewarm and the ask. Run by hand only:
    /// `TYPIST_TEST_HELPER=/path/to/typist-helper TYPIST_SPIKE_MODEL=qwen2.5:1.5b cargo test typing_side_by_side -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn typing_side_by_side() {
        let model = std::env::var("TYPIST_SPIKE_MODEL").expect("TYPIST_SPIKE_MODEL");
        let rounds: usize = std::env::var("TYPIST_ROUNDS").ok().and_then(|r| r.parse().ok()).unwrap_or(3);
        let no = || false;
        apple_prewarm(true);
        std::thread::sleep(Duration::from_millis(800));
        let w = apple_complete("Warm up the model with a", &no);
        println!("warm apple first={:?} ready={:?} total={} {:?}", w.first_ms, w.ready_ms, w.total_ms, w.error);
        let w = complete(&model, "Warm up the model with a", &no);
        println!("warm ollama first={:?} ready={:?} total={} {:?}", w.first_ms, w.ready_ms, w.total_ms, w.error);
        let (mut a, mut o) = (Vec::new(), Vec::new());
        println!("| round | # | model | first ms | ready ms | total ms | shown |");
        for r in 0..rounds {
            for (i, p) in EXAMPLES.iter().enumerate() {
                let prefix = prefix_for(p, "").unwrap();
                apple_prewarm(true);
                std::thread::sleep(Duration::from_millis(400));
                let c = apple_complete(&prefix, &no);
                println!("| {r} | {} | apple | {:?} | {:?} | {} | {:?} {:?} |", i + 1, c.first_ms, c.ready_ms, c.total_ms, c.text, c.error);
                a.push(c);
                std::thread::sleep(Duration::from_millis(400));
                let c = complete(&model, &prefix, &no);
                println!("| {r} | {} | ollama | {:?} | {:?} | {} | {:?} {:?} |", i + 1, c.first_ms, c.ready_ms, c.total_ms, c.text, c.error);
                o.push(c);
            }
        }
        for (name, rows) in [("apple", &a), ("ollama", &o)] {
            let f = |g: &dyn Fn(&Timing) -> Option<f64>| rows.iter().filter_map(g).collect::<Vec<f64>>();
            let ready = f(&|t| t.ready_ms);
            let total = f(&|t| Some(t.total_ms));
            println!(
                "summary {name}: n={} errors={} ready p50={} p90={} total p50={} p90={}",
                rows.len(),
                rows.iter().filter(|t| t.error.is_some()).count(),
                pct(ready.clone(), 0.5),
                pct(ready, 0.9),
                pct(total.clone(), 0.5),
                pct(total, 0.9)
            );
        }
        // Typing on mid-request: how fast a cancel frees the helper for the next ask.
        let t = Instant::now();
        let stop_at = Instant::now() + Duration::from_millis(60);
        let c = apple_complete(&prefix_for(EXAMPLES[0], "").unwrap(), &|| Instant::now() > stop_at);
        let after = apple_complete(&prefix_for(EXAMPLES[1], "").unwrap(), &no);
        println!("cancel: error={:?} after {} ms (total {} ms with the next ask); next ask ready={:?} {:?}", c.error, c.total_ms, ms(t), after.ready_ms, after.text);
        APPLE.stop();
    }

    /// Measures latency against a running Ollama. Run by hand only:
    /// `TYPIST_SPIKE_MODEL=qwen2.5:1.5b cargo test latency_bench -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn latency_bench() {
        let model = std::env::var("TYPIST_SPIKE_MODEL").expect("TYPIST_SPIKE_MODEL");
        let prefixes = [
            "Hi team, thanks for joining the review yesterday. As discussed, the next step is to",
            "The forecast for the Seattle fulfillment center shows inbound volume rising by",
            "I looked into the failed deployment and the root cause seems to be",
            "Could you please send me the latest version of the",
            "Our goal for this quarter is to reduce the number of stuck purchase orders by",
            "Let me know if you have any questions about the",
            "When the vendor confirms the shipment, the system automatically",
            "The main risk with this approach is that",
            "Thanks for the quick reply. I will update the document and",
            "To reproduce the bug, open the settings page and then",
        ];
        let warm = complete(&model, "Warm up the model with", &|| false);
        println!("warmup (cold load) first={:?} ready={:?} total={}", warm.first_ms, warm.ready_ms, warm.total_ms);
        println!("| # | prefix | first token ms | 5 words ms | total ms | words | suggestion |");
        for (i, p) in prefixes.iter().enumerate() {
            let c = complete(&model, p, &|| false);
            println!("| {} | {} | {:?} | {:?} | {} | {} | {} |", i + 1, p, c.first_ms, c.ready_ms, c.total_ms, c.text.split_whitespace().count(), c.text.trim());
        }
    }

    /// The fixed typing contexts for the phrase work (typing-phrase/result.md): (label, before the
    /// caret, after the caret).
    pub const CONTEXTS: &[(&str, &str, &str)] = &[
        ("middle 1", "Hi team, thanks for joining the review yesterday. As discussed, the next step is to", ""),
        ("middle 2", "The forecast for the Seattle fulfillment center shows inbound volume rising by", ""),
        ("middle 3", "I looked into the failed deployment and the root cause seems to be", ""),
        ("middle 4 (space)", "Could you please send me the latest version of the ", ""),
        ("end 1", "Thanks for the quick reply. I will update the document and send it over by Friday.", ""),
        ("end 2", "The meeting is moved to Thursday at 2 pm.", ""),
        ("ending", "Let me know if you have any questions. Thanks for your", ""),
        ("comma 1", "If the vendor confirms the shipment today,", ""),
        ("comma 2", "Hi Priya, thanks for the update on the inventory plan,", ""),
        ("comma 3", "We checked the inbound queue, the replenishment job,", ""),
        ("mid-word 1", "Our goal for this quarter is to reduce the number of stuck purch", ""),
        ("mid-word 2", "Before the sync, please review the attached docum", ""),
        ("mid-word 3", "I think the main risk with this appr", ""),
        ("mid-word 4", "Once I hear back I will send the upd", ""),
        ("email 1", "Dear Mr. Chen,\n\nThank you for your email regarding the delayed order. We are", ""),
        ("email 2", "Hello all,\n\nPlease find attached the weekly inventory report. The key highlights are", ""),
        ("email close", "Please let me know if you need anything else. Looking forward to", ""),
        ("slack 1", "hey, can you take a look at my CR when you get", ""),
        ("slack 2", "lol yeah that build broke again, I think it's the", ""),
        ("slack 3", "sounds good, I'll ping", ""),
        ("code 1", "// Retry the request up to three times because the upstream service", ""),
        ("code 2", "# TODO: remove this flag once the migration", ""),
        ("code 3", "/* Returns the number of", ""),
        ("list + after", "Action items from today:\n- Chao will send the OIH numbers\n- Yingxi will", "\n- Yuliang will book the follow-up"),
        ("chinese 1", "这个问题我已经和团队讨论过了，我们决定", ""),
        ("chinese 2", "明天下午的会议改到三点，请大家", ""),
    ];

    /// Words as the phrase rules count them: whitespace words, and two CJK characters as one word.
    fn bench_words(s: &str) -> usize {
        s.split_whitespace()
            .map(|w| {
                let cjk = w.chars().filter(|c| ('\u{3400}'..='\u{9fff}').contains(c)).count();
                let rest = w.chars().any(|c| c.is_alphanumeric() && !('\u{3400}'..='\u{9fff}').contains(&c));
                cjk.div_ceil(2) + usize::from(rest)
            })
            .sum()
    }

    /// The first suggestion after Ollama let go of the model, against a warm one. By hand only:
    /// `TYPIST_SPIKE_MODEL=qwen2.5:1.5b cargo test cold_start_bench -- --ignored --nocapture --test-threads 1`
    #[test]
    #[ignore]
    fn cold_start_bench() {
        let model = std::env::var("TYPIST_SPIKE_MODEL").expect("TYPIST_SPIKE_MODEL");
        let p = "Hi team, thanks for joining the review yesterday. As discussed, the next step is to";
        for round in 1..=3 {
            let _ = local::request("POST", "/api/generate", &unload_body(&model), Duration::from_secs(10)).map(|(_, r, c)| local::body_lines(r, c, |_| true));
            std::thread::sleep(Duration::from_secs(2));
            let cold = complete(&model, p, &|| false);
            let warm = complete(&model, p, &|| false);
            println!("round {round}: cold total={} first={:?} text={:?} | warm total={} first={:?}", cold.total_ms, cold.first_ms, cold.text, warm.total_ms, warm.first_ms);
        }
    }

    /// Runs CONTEXTS through what the watch thread does (prefix_for, then complete), 3 times each.
    /// By hand only: `TYPIST_SPIKE_MODEL=qwen2.5:1.5b cargo test phrase_bench -- --ignored --nocapture --test-threads 1`
    #[test]
    #[ignore]
    fn phrase_bench() {
        let model = std::env::var("TYPIST_SPIKE_MODEL").expect("TYPIST_SPIKE_MODEL");
        let warm = complete(&model, "Warm up the model with a few words", &|| false);
        println!("warmup total={}", warm.total_ms);
        println!("| # | context | suggestion | words | model ms (median of 3) |");
        println!("|---|---|---|---|---|");
        for (i, (label, before, after)) in CONTEXTS.iter().enumerate() {
            let (text, ms) = match prefix_for(before, after) {
                Err(why) => (format!("(none: {why})"), 0.0),
                Ok(p) => {
                    let runs: Vec<Timing> = (0..3).map(|_| complete(&model, &p, &|| false)).collect();
                    let mut t: Vec<f64> = runs.iter().map(|r| r.total_ms).collect();
                    t.sort_by(|a, b| a.partial_cmp(b).unwrap());
                    let first = &runs[0];
                    let why = first.error.or_else(|| repeats_after(after, &first.text).then_some("after"));
                    println!("  conf {:?}", first.confidence);
                    (why.map(|e| format!("(none: {e})")).unwrap_or_else(|| format!("{:?}", first.text)), t[1])
                }
            };
            let words = if text.starts_with("(none") { 0 } else { bench_words(text.trim_matches('"')) };
            println!("| {} | {} | {} | {} | {} |", i + 1, label, text.replace('|', "\\|"), words, ms);
        }
    }

    #[test]
    fn no_match_holds_the_showing_lock() {
        // A match keeps its scrutinee's guard to the end; Tab's pass_tab then locked SHOWING again
        // on the main thread and the menu bar stopped answering.
        let src = include_str!("completions.rs");
        let code = &src[..src.find("#[cfg(test)]\nmod tests").unwrap()];
        assert!(!code.contains(concat!("match lock(&", "SHOWING)")));
    }
}
