//! The one prompt the typist sends through its host: the `;;` rewrite. It follows the person's
//! typing.with pick: the on-device models it allows (completions::wants_local), or the Chat API
//! only when they picked it.
//! Apple's model answers through the typist's resident helper (completions::apple_rewrite).

use crate::core::{chat_api, local, settings};
use std::sync::OnceLock;
use std::time::Duration;

/// The routes to try, in order. `local` is completions::wants_local: (Apple allowed, Ollama allowed).
pub fn routes(with: &str, local: (bool, bool)) -> Vec<&'static str> {
    if with == "chatapi" {
        return vec!["chatapi"];
    }
    let mut out = vec![];
    if local.0 {
        out.push("apple");
    }
    if local.1 {
        out.push("ollama");
    }
    out
}

fn apple() -> &'static local::Apple {
    static APPLE: OnceLock<local::Apple> = OnceLock::new();
    APPLE.get_or_init(local::Apple::default)
}

/// Apple's model state for Settings, checked only once it is allowed (no helper start otherwise).
pub fn apple_state(allowed: bool) -> serde_json::Value {
    if allowed { apple().state() } else { serde_json::json!({"ready": false, "reason": "notset"}) }
}

/// (answer, route, error key), the shape TypistHost::complete returns. Apple's model and the Chat
/// API get `rules` as their instructions; Ollama gets one prompt. Blocks.
pub fn complete(rules: &str, data: &str) -> (String, String, String) {
    let prompt = format!("{rules}\n\n{data}");
    let path = settings::default_path();
    let s = settings::load(&path);
    let with = if s.typing_enabled { s.typing_with.as_str() } else { "" };
    let routes = routes(with, typist_engine::completions::wants_local(&s, &path));
    let mut error = String::from(if routes.is_empty() { "notset" } else { "unavailable" });
    for route in routes {
        let (answer, e) = match route {
            "apple" => match typist_engine::completions::apple_rewrite(rules, data) {
                Ok(text) => (text, String::new()),
                Err(e) => (String::new(), e.to_string()),
            },
            "ollama" => {
                let stream = local::Stream::new();
                local::Ollama.run(&stream, &s.typing_model, &prompt);
                (stream.text(), stream.error())
            }
            _ => match chat_api::complete(&s.chat_api_url, &s.chat_api_model, rules, data, 1200, Duration::from_secs(60)) {
                Ok(text) => (text, String::new()),
                Err(e) => (String::new(), e.to_string()),
            },
        };
        if e.is_empty() && !answer.trim().is_empty() {
            return (answer, route.to_string(), String::new());
        }
        if !e.is_empty() {
            error = e;
        }
    }
    (String::new(), String::new(), error)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_chat_api_only_when_picked_and_never_as_a_fallback() {
        assert_eq!(routes("chatapi", (false, false)), ["chatapi"]);
        assert_eq!(routes("auto", (true, true)), ["apple", "ollama"], "Auto never reaches the Chat API");
        assert_eq!(routes("auto", (false, false)), Vec::<&str>::new(), "nothing picked: nothing is asked");
        assert_eq!(routes("ollama", (false, true)), ["ollama"]);
    }
}
