//! By-hand bench: keystrokes and effective typing speed with typing suggestions, and the design
//! variants compared in typing-perf/result.md. Run against a running Ollama:
//! `TYPIST_SPIKE_MODEL=qwen2.5:1.5b cargo test keystroke_bench -- --ignored --nocapture --test-threads 1`
//!
//! A simulated typist types each target text exactly. After each space or new line it pauses for a
//! gap drawn from a fixed seeded list. When the gap reaches the pause setting, the suggestion is
//! asked (real model, one cached answer per prefix so every variant sees the same answers). If the
//! grey text is on screen before the gap ends, the typist takes the longest run of whole words that
//! match the target, with the fewest keys the accept design allows; a suggestion whose first word is
//! wrong is typed through (no extra key). Keys and time are counted with and without suggestions.

use super::*;
use std::collections::HashMap;

/// (context already in the field, target the typist types, text after the caret).
const TARGETS: &[(&str, &str, &str)] = &[
    ("Hi team, thanks for joining the review yesterday. As discussed, the next step is to", " review the vendor list and confirm the delivery dates by Friday.", ""),
    ("The forecast for the Seattle fulfillment center shows inbound volume rising by", " about ten percent next week, mostly from the new vendors.", ""),
    ("I looked into the failed deployment and the root cause seems to be", " a missing permission on the new role. I will fix it today.", ""),
    ("Could you please send me the latest version of the ", "slides before the meeting tomorrow, so I can add my notes.", ""),
    ("Thanks for the quick reply. I will update the document and send it over by Friday.", " Please let me know if you have any questions.", ""),
    ("The meeting is moved to Thursday at 2 pm.", " Please let me know if that time does not work for you.", ""),
    ("Let me know if you have any questions. Thanks for your", " help, and have a great weekend.", ""),
    ("If the vendor confirms the shipment today,", " we can ship the order on Monday and update the customer.", ""),
    ("Hi Priya, thanks for the update on the inventory plan,", " I will review it today and send you my comments.", ""),
    ("We checked the inbound queue, the replenishment job,", " and the outbound sync, and all of them look healthy now.", ""),
    ("Our goal for this quarter is to reduce the number of stuck purch", "ase orders by half before the end of the year.", ""),
    ("Before the sync, please review the attached docum", "ent and send me your comments by Monday.", ""),
    ("I think the main risk with this appr", "oach is that the vendors may not have enough time.", ""),
    ("Once I hear back I will send the upd", "ated plan to the whole team.", ""),
    ("Dear Mr. Chen,\n\nThank you for your email regarding the delayed order. We are", " sorry for the delay and will ship your order tomorrow.", ""),
    ("Hello all,\n\nPlease find attached the weekly inventory report. The key highlights are", " lower inbound volume and fewer stuck purchase orders.", ""),
    ("Please let me know if you need anything else. Looking forward to", " hearing from you soon.", ""),
    ("hey, can you take a look at my CR when you get", " a chance? Thanks!", ""),
    ("lol yeah that build broke again, I think it's the", " new lint rule from yesterday.", ""),
    ("sounds good, I'll ping", " you when it is ready.", ""),
    ("// Retry the request up to three times because the upstream service", " is not available during deployments.", ""),
    ("# TODO: remove this flag once the migration", " is complete in all regions.", ""),
    ("/* Returns the number of", " items in the list that match the filter. */", ""),
    ("Action items from today:\n- Chao will send the OIH numbers\n- Yingxi will", " send the updated forecast by Friday", "\n- Yuliang will book the follow-up"),
    ("", "Hi Priya,\n\nThanks for the update on the inventory plan. I reviewed the numbers and they look good to me. Could you send me the final version by Friday so I can share it with the team?\n\nThanks,\nYuliang", ""),
    ("", "Dear Mr. Chen,\n\nThank you for your patience while we looked into your order. The warehouse missed a scan, so the order was delayed. It will ship tomorrow, and you will receive the tracking number by 5 pm.\n\nKind regards,\nYuliang", ""),
    ("", "Hello all,\n\nPlease find attached the weekly inventory report. The key highlights are lower inbound volume and fewer stuck purchase orders. Let me know if you have any questions.\n\nBest,\nYuliang", ""),
    ("", "hey, can you take a look at my CR when you get a chance? it fixes the flaky test in the build.", ""),
    ("", "sounds good, I will ping the team and let you know once the fix is deployed.", ""),
    ("", "Quick update: the deploy is done and the alarms are green. I will keep an eye on it for the next hour.", ""),
];

#[derive(Clone, Copy, PartialEq, Debug)]
enum Accept {
    /// The owner's: Tab = next word, a quick double Tab = the phrase, ⌘→ = next word.
    TabWordDoubleTab,
    /// 21732fa: Tab = the phrase, ⌘→ = next word.
    TabPhrase,
    /// Tab = next word, ⇧Tab = the phrase.
    TabWordShiftTab,
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Stop {
    Clause,
    Sentence,
    Words4,
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Pause {
    Fixed(f64),
    /// 1.6 × the median of the typist's last 10 word gaps, 350-900 ms.
    Adaptive,
}

struct Typist {
    name: &'static str,
    key_ms: f64,
    gap_ms: f64,
}

const TYPISTS: &[Typist] = &[
    Typist { name: "fast (~75 wpm)", key_ms: 150.0, gap_ms: 230.0 },
    Typist { name: "average (~55 wpm)", key_ms: 200.0, gap_ms: 330.0 },
    Typist { name: "slow (~35 wpm)", key_ms: 280.0, gap_ms: 500.0 },
];

/// Reading the grey text and deciding, once it shows.
const DECIDE_MS: f64 = 300.0;

#[derive(Clone)]
struct Answer {
    /// The model's first line, after the typed trailing space was taken off.
    rest: String,
    end: End,
    /// (token text, log-probability), the leading space token included.
    toks: Vec<(String, f64)>,
    lead: usize,
    ms: f64,
    /// When the clause-stop phrase was final while streaming: the model time the app waits for.
    ms_clause: f64,
    /// Ollama's prompt_eval_count and prompt_eval_duration (ms): how much of the prompt it re-read.
    prompt_tokens: u64,
    prompt_ms: f64,
}

fn fetch(model: &str, prefix: &str) -> Option<Answer> {
    let t = Instant::now();
    let space = prefix.ends_with(' ');
    let ask = if space { prefix.trim_end_matches(' ') } else { prefix };
    let (status, r, chunked) = local::request("POST", "/api/generate", &ollama_body(model, ask), Duration::from_secs(45)).ok()?;
    if status != 200 {
        return None;
    }
    let (mut text, mut toks, mut end) = (String::new(), Vec::new(), End::Stopped);
    let (mut ms_clause, mut prompt_tokens, mut prompt_ms) = (None, 0, 0.0);
    let _ = local::body_lines(r, chunked, |line| {
        let Ok(d) = serde_json::from_str::<Value>(line) else { return true };
        text.push_str(d["response"].as_str().unwrap_or(""));
        if ms_clause.is_none() {
            let body = if space { text.strip_prefix(' ').unwrap_or("") } else { text.as_str() };
            let e = if d["done"] == true { End::Stopped } else { End::Streaming };
            if phrase(prefix, body, e).is_some() || d["done"] == true {
                ms_clause = Some(ms(t));
            }
        }
        prompt_tokens = d["prompt_eval_count"].as_u64().unwrap_or(prompt_tokens);
        prompt_ms = d["prompt_eval_duration"].as_f64().map_or(prompt_ms, |n| n / 1e6);
        for tk in d["logprobs"].as_array().into_iter().flatten() {
            toks.push((tk["token"].as_str().unwrap_or("").to_string(), tk["logprob"].as_f64().unwrap_or(0.0)));
        }
        if d["done"] == true {
            end = if d["done_reason"] == "length" { End::Cut } else { End::Stopped };
            return false;
        }
        true
    });
    let line = text.split('\n').next().unwrap_or("").to_string();
    let (rest, lead) = if space {
        match line.strip_prefix(' ') {
            Some(r) => (r.to_string(), 1),
            None => return Some(Answer { rest: String::new(), end, toks, lead: 0, ms: ms(t), ms_clause: ms_clause.unwrap_or(ms(t)), prompt_tokens, prompt_ms }),
        }
    } else {
        (line, 0)
    };
    let total = ms(t);
    Some(Answer { rest, end, toks, lead, ms: total, ms_clause: ms_clause.unwrap_or(total), prompt_tokens, prompt_ms })
}

fn cut(prefix: &str, a: &Answer, stop: Stop) -> Option<String> {
    match stop {
        Stop::Clause => phrase(prefix, &a.rest, a.end),
        Stop::Sentence | Stop::Words4 => {
            let cont = mended(prefix, &a.rest);
            let (mut n, mut len) = (0, 0);
            for p in pieces(&cont) {
                let w = p.trim();
                if w.is_empty() {
                    break;
                }
                n += piece_words(w);
                len += p.len();
                if (stop == Stop::Sentence && (sentence_end(w) || n >= 20)) || (stop == Stop::Words4 && n >= 4) {
                    return Some(cont[..len].to_string());
                }
            }
            Some(undangled(&cont[..len]))
        }
    }
}

fn confidence(a: &Answer, chars: usize) -> Option<f64> {
    let (mut seen, mut lps) = (0, Vec::new());
    for (t, lp) in &a.toks {
        if seen >= a.lead + chars {
            break;
        }
        seen += t.len();
        lps.push(*lp);
    }
    (!lps.is_empty()).then(|| lps.iter().sum::<f64>() / lps.len() as f64)
}

/// The suggestion shown at `prefix`, or None when it is held back.
fn shown(prefix: &str, after: &str, a: &Answer, stop: Stop, floor: f64) -> Option<String> {
    let s = cut(prefix, a, stop)?;
    if s.trim().is_empty() || worth(prefix, &s, None).is_err() || repeats_after(after, &s) {
        return None;
    }
    if confidence(a, s.len()).is_some_and(|c| c < floor) {
        return None;
    }
    Some(s)
}

/// The rest of an earlier suggestion that `prefix` still follows, when it is still worth showing.
fn reuse(seen: &mut [(String, Option<String>)], prefix: &str, after: &str) -> Option<String> {
    seen.iter().rev().find_map(|(q, s)| {
        let full = format!("{q}{}", s.as_ref()?);
        let left = full.strip_prefix(prefix).filter(|_| prefix.starts_with(q.as_str()) && prefix.len() > q.len())?;
        let left = left.trim_start_matches(' ');
        (!left.trim().is_empty() && worth(prefix, left, None).is_ok() && !repeats_after(after, left)).then(|| left.to_string())
    })
}

/// Whole pieces of `s` that the target goes on with: (matched text, pieces matched, pieces in all).
fn matched(s: &str, target: &str) -> (String, usize, usize) {
    let ps = pieces(s);
    let mut got = String::new();
    let mut m = 0;
    for p in &ps {
        let next = format!("{got}{p}");
        if !target.starts_with(&next) {
            break;
        }
        got = next;
        m += 1;
    }
    (got, m, ps.len())
}

/// Keys and milliseconds to take `m` of `n` pieces.
fn accept_cost(how: Accept, m: usize, n: usize) -> (usize, f64) {
    let all = m == n;
    match how {
        Accept::TabWordDoubleTab if all && n > 1 => (2, 200.0),
        Accept::TabWordShiftTab if all && n > 1 => (2, 250.0),
        Accept::TabPhrase if all => (1, 120.0),
        Accept::TabPhrase => (m + 1, 250.0 + 150.0 * m as f64),
        // Word by word: the owner's design needs Tabs at least 300 ms apart so they aren't a double Tab.
        Accept::TabWordDoubleTab => (m, 120.0 + 350.0 * (m - 1) as f64),
        Accept::TabWordShiftTab => (m, 120.0 + 180.0 * (m - 1) as f64),
    }
}

struct Lcg(u64);
impl Lcg {
    fn unit(&mut self) -> f64 {
        self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        ((self.0 >> 11) as f64 + 0.5) / (1u64 << 53) as f64
    }
    /// A standard normal draw (Box-Muller).
    fn normal(&mut self) -> f64 {
        let (u, v) = (self.unit(), self.unit());
        (-2.0 * u.ln()).sqrt() * (std::f64::consts::TAU * v).cos()
    }
}

#[derive(Default, Debug, Clone)]
struct Tally {
    chars: usize,
    keys: usize,
    ms_without: f64,
    ms_with: f64,
    asks: usize,
    shown: usize,
    accepted: usize,
    wrong: usize,
    full: usize,
    single: usize,
    paced: usize,
    grey_ms: Vec<f64>,
    missed_late: usize,
    hits: usize,
}

struct Design {
    accept: Accept,
    pause: Pause,
    stop: Stop,
    floor: f64,
    /// Reuse an earlier answer while the typed text still follows it (no model call).
    cache: bool,
    /// Ask this many ms before the pause ends and show at the pause (speculation).
    early_ms: f64,
}

/// The typist's pause after the space or new line at `i` (chars[..i] typed): the same for every
/// design, so designs differ only in what they do with it.
fn gap_at(ty: &Typist, target: usize, chars: &[char], i: usize) -> f64 {
    let mut rng = Lcg(0x5eed ^ ((target as u64) << 20) ^ (i as u64));
    rng.unit();
    let prev = if i >= 2 { chars[i - 2] } else { ' ' };
    let scale = if ".!?\n".contains(prev) || chars[i - 1] == '\n' { 2.5 } else if prev == ',' { 1.6 } else { 1.0 };
    (ty.gap_ms * scale * (0.5 * rng.normal()).exp()).max(ty.key_ms)
}

fn run(model: &str, cache: &mut HashMap<String, Option<Answer>>, d: &Design, ty: &Typist) -> Tally {
    let mut t = Tally::default();
    let mut recent: Vec<f64> = Vec::new();
    for (ti, (context, target, after)) in TARGETS.iter().enumerate() {
        let mut seen: Vec<(String, Option<String>)> = Vec::new();
        let chars: Vec<char> = target.chars().collect();
        t.chars += chars.len();
        for i in 1..=chars.len() {
            let b = (chars[i - 1] == ' ' || chars[i - 1] == '\n') && i < chars.len();
            t.ms_without += if b { gap_at(ty, ti, &chars, i) } else { ty.key_ms };
        }
        let mut i = 0;
        while i < chars.len() {
            let c = chars[i];
            t.keys += 1;
            i += 1;
            let boundary = c == ' ' || c == '\n';
            if !boundary || i == chars.len() {
                t.ms_with += ty.key_ms;
                continue;
            }
            let gap = gap_at(ty, ti, &chars, i);
            if c == ' ' && !".!?,".contains(if i >= 2 { chars[i - 2] } else { ' ' }) {
                recent.push(gap);
                if recent.len() > 10 {
                    recent.remove(0);
                }
            }
            let pause = match d.pause {
                Pause::Fixed(p) => p,
                Pause::Adaptive => {
                    let mut r = recent.clone();
                    r.sort_by(|a, b| a.partial_cmp(b).unwrap());
                    if r.len() < 3 { 700.0 } else { (1.6 * r[r.len() / 2]).clamp(350.0, 900.0) }
                }
            };
            let typed: String = chars[..i].iter().collect();
            let before = format!("{context}{typed}");
            let rest: String = chars[i..].iter().collect();
            let start = (pause - d.early_ms).max(150.0);
            if gap < start || prefix_for(&before, after).is_err() {
                t.ms_with += gap;
                continue;
            }
            let prefix = prefix_for(&before, after).unwrap();
            // A cached answer the typed text still follows: no model call.
            let hit = d.cache.then(|| reuse(&mut seen, &prefix, after)).flatten();
            let (s, model_ms) = match hit {
                Some(s) => {
                    t.hits += 1;
                    (Some(s), 2.0)
                }
                None if d.cache && seen.iter().any(|(q, s)| q == &prefix && s.is_none()) => (None, 0.0),
                None => {
                    t.asks += 1;
                    let a = cache.entry(prefix.clone()).or_insert_with(|| fetch(model, &prefix)).clone();
                    let s = a.as_ref().and_then(|a| shown(&prefix, after, a, d.stop, d.floor));
                    if d.cache {
                        seen.push((prefix.clone(), s.clone()));
                    }
                    (s, a.map_or(0.0, |a| if d.stop == Stop::Clause { a.ms_clause } else { a.ms }))
                }
            };
            if gap < pause {
                // Asked early and the typist went on: only the cache can still use it.
                t.ms_with += gap;
                continue;
            }
            let Some(s) = s else {
                t.ms_with += gap;
                continue;
            };
            let grey = pause.max(start + model_ms);
            t.grey_ms.push(grey);
            if grey > gap {
                // The typist went on before it showed: typing hides it.
                t.missed_late += 1;
                t.ms_with += gap;
                continue;
            }
            t.shown += 1;
            let (got, m, n) = matched(&s, &rest);
            if m == 0 {
                t.wrong += 1;
                t.ms_with += gap;
                continue;
            }
            let (k, ams) = accept_cost(d.accept, m, n);
            t.accepted += 1;
            if m == n {
                t.full += 1;
            }
            if m == 1 || n == 1 {
                t.single += 1;
            } else if m < n {
                t.paced += 1;
            }
            t.keys += k;
            t.ms_with += grey + DECIDE_MS + ams;
            i += got.chars().count();
        }
    }
    t
}

fn cpm(chars: usize, ms: f64) -> f64 {
    (chars as f64 / (ms / 60000.0) * 10.0).round() / 10.0
}

fn row(label: &str, t: &Tally) -> String {
    let saved = t.chars as i64 - t.keys as i64;
    let mut g = t.grey_ms.clone();
    g.sort_by(|a, b| a.partial_cmp(b).unwrap());
    let med = if g.is_empty() { 0.0 } else { g[g.len() / 2] };
    let looks = t.asks + t.hits;
    format!(
        "| {label} | {saved} ({:.1}%) | {:.1} | {} → {} | {:.1} | {:.0}% | {} | {} | {} | {:.0} | {} | {} |",
        100.0 * saved as f64 / t.chars as f64,
        if t.accepted > 0 { saved as f64 / t.accepted as f64 } else { 0.0 },
        cpm(t.chars, t.ms_without),
        cpm(t.chars, t.ms_with),
        100.0 * t.asks as f64 / t.chars as f64,
        if looks > 0 { 100.0 * t.hits as f64 / looks as f64 } else { 0.0 },
        t.shown,
        t.accepted,
        t.wrong,
        med,
        t.missed_late,
        format!("{} full / {} one word / {} paced", t.full, t.single, t.paced),
    )
}

const HEAD: &str = "| design | keys saved (of 1,938) | saved per accept | chars/min without → with | model calls per 100 chars | cache hits | shown in time | accepted | wrong (typed through) | grey ms after the last key, median | showed after the typist went on | accepts |\n|---|---|---|---|---|---|---|---|---|---|---|---|";

#[test]
#[ignore]
fn keystroke_bench() {
    let model = std::env::var("TYPIST_SPIKE_MODEL").expect("TYPIST_SPIKE_MODEL");
    let _ = fetch(&model, "Warm up the model with a few words");
    let mut cache = HashMap::new();
    let avg = &TYPISTS[1];
    let d = |accept, pause, stop, floor, c, e| Design { accept, pause, stop, floor, cache: c, early_ms: e };
    let (own, cl, fl) = (Accept::TabWordDoubleTab, Stop::Clause, CONFIDENCE_FLOOR);
    let p = |ms| Pause::Fixed(ms);
    let mut out = |title: String, rows: Vec<(String, Design, &Typist)>| {
        println!("\n## {title}\n{HEAD}");
        for (label, d, ty) in rows {
            println!("{}", row(&label, &run(&model, &mut cache, &d, ty)));
        }
    };
    out(format!("Architecture ({}, owner's Tab keys, clause stop)", avg.name), vec![
        ("21732fa: ask after each pause, 400 ms, Tab = phrase".into(), d(Accept::TabPhrase, p(400.0), cl, fl, false, 0.0), avg),
        ("today on this branch: ask after each pause, 700 ms".into(), d(own, p(700.0), cl, fl, false, 0.0), avg),
        ("A: + cache of earlier answers, 700 ms".into(), d(own, p(700.0), cl, fl, true, 0.0), avg),
        ("B: cache + speculation (ask 250 ms before the pause ends), 700 ms".into(), d(own, p(700.0), cl, fl, true, 250.0), avg),
        ("A at 550 ms".into(), d(own, p(550.0), cl, fl, true, 0.0), avg),
        ("B at 550 ms (ask at 300 ms)".into(), d(own, p(550.0), cl, fl, true, 250.0), avg),
        ("A at 400 ms".into(), d(own, p(400.0), cl, fl, true, 0.0), avg),
        ("no cache at 550 ms".into(), d(own, p(550.0), cl, fl, false, 0.0), avg),
        ("no cache at 400 ms".into(), d(own, p(400.0), cl, fl, false, 0.0), avg),
    ]);
    let mut rows = Vec::new();
    for ty in TYPISTS {
        for (label, pa) in [("400 ms", p(400.0)), ("550 ms", p(550.0)), ("700 ms", p(700.0)), ("adaptive 1.6 × median gap", Pause::Adaptive)] {
            rows.push((format!("{} · {label}", ty.name), d(own, pa, cl, fl, true, 0.0), ty));
        }
    }
    out("Pause, with the cache (owner's Tab keys, clause stop)".into(), rows);
    for pa in [550.0, 700.0] {
        out(format!("Accept keys (cache, {pa} ms, {})", avg.name), vec![
            ("Tab = word, double Tab = phrase (owner)".into(), d(own, p(pa), cl, fl, true, 0.0), avg),
            ("Tab = phrase, ⌘→ = word (21732fa)".into(), d(Accept::TabPhrase, p(pa), cl, fl, true, 0.0), avg),
            ("Tab = word, ⇧Tab = phrase".into(), d(Accept::TabWordShiftTab, p(pa), cl, fl, true, 0.0), avg),
        ]);
        out(format!("Where the phrase stops (cache, {pa} ms, {})", avg.name), vec![
            ("next clause break (shipped)".into(), d(own, p(pa), cl, fl, true, 0.0), avg),
            ("sentence end".into(), d(own, p(pa), Stop::Sentence, fl, true, 0.0), avg),
            ("fixed 4 words".into(), d(own, p(pa), Stop::Words4, fl, true, 0.0), avg),
        ]);
        out(format!("When to stay silent (cache, {pa} ms, {})", avg.name), [-1.5, -2.2, -3.0, -99.0].iter().map(|f| (format!("floor {f}"), d(own, p(pa), cl, *f, true, 0.0), avg)).collect());
    }
    let all: Vec<&Answer> = cache.values().flatten().collect();
    let q = |mut v: Vec<f64>| {
        v.sort_by(|a, b| a.partial_cmp(b).unwrap());
        (v[v.len() / 2], v[v.len() * 9 / 10])
    };
    let (m50, m90) = q(all.iter().map(|a| a.ms).collect());
    let (c50, c90) = q(all.iter().map(|a| a.ms_clause).collect());
    let (p50, p90) = q(all.iter().map(|a| a.prompt_ms).collect());
    let (t50, _) = q(all.iter().map(|a| a.prompt_tokens as f64).collect());
    println!("\nmodel calls: {}; to the clause break median {c50:.0} ms (p90 {c90:.0}); to the end of the line {m50:.0} ms (p90 {m90:.0}); prompt re-read median {t50:.0} tokens in {p50:.1} ms (p90 {p90:.1} ms)", all.len());
}

#[test]
fn bench_accept_costs_and_matching() {
    assert_eq!(accept_cost(Accept::TabWordDoubleTab, 3, 3).0, 2, "double Tab");
    assert_eq!(accept_cost(Accept::TabWordDoubleTab, 1, 1).0, 1);
    assert_eq!(accept_cost(Accept::TabWordDoubleTab, 2, 5).0, 2, "two slow Tabs");
    assert_eq!(accept_cost(Accept::TabPhrase, 3, 3).0, 1);
    assert_eq!(accept_cost(Accept::TabPhrase, 2, 5).0, 3, "⌘ and two →");
    assert_eq!(matched(" review the plan today.", " review the vendor list"), (" review the".into(), 2, 4));
    assert_eq!(matched(" help.", " help, and"), (String::new(), 0, 1), "a piece carries its punctuation");
}
