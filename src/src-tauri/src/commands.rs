//! The commands Typist's Settings window calls. Only Typist's own keys are read or written here.

use crate::core::{chat_api, grant, local, settings};
use serde_json::{json, Map, Value};

fn entries() -> Vec<Value> {
    settings::schema().as_array().into_iter().flatten().filter(|e| e["section"] == settings::SECTION).cloned().collect()
}

fn keys() -> Vec<String> {
    entries().iter().filter_map(|e| e["key"].as_str().map(String::from)).collect()
}

/// {entries, values, readOnly}: the Typist rows and their current values only.
pub fn view() -> Value {
    let full = settings::view(&settings::default_path());
    let keys = keys();
    let values: Map<String, Value> = full["values"].as_object().into_iter().flatten().filter(|(k, _)| keys.contains(k)).map(|(k, v)| (k.clone(), v.clone())).collect();
    json!({"entries": entries(), "values": values, "readOnly": full["readOnly"]})
}

/// {set: {key: value or null}}: all or nothing, and only Typist's own keys.
pub fn set(data: &Value) -> Result<Value, Value> {
    let empty = Map::new();
    let set = data.get("set").and_then(Value::as_object).unwrap_or(&empty);
    let keys = keys();
    if let Some(k) = set.keys().find(|k| !keys.contains(k)) {
        return Err(json!({"error": "invalid", "message": format!("{k} is not a Typist setting")}));
    }
    settings::update(&settings::default_path(), set).map_err(|message| json!({"error": "invalid", "message": message}))?;
    Ok(view())
}

pub fn status(trusted: bool) -> Value {
    let path = settings::default_path();
    let s = settings::load(&path);
    let (apple, ollama) = typist_engine::completions::wants_local(&s, &path);
    json!({
        "version": env!("CARGO_PKG_VERSION"),
        "accessibility": trusted,
        "typing": typist_engine::completions::status(),
        "typingWeek": typist_engine::typing_stats::summary(),
        "local": {
            "apple": crate::answer::apple_state(apple),
            "ollama": if ollama { local::Ollama.models() } else { json!({"running": false, "models": [], "notset": true}) },
        },
        // Whether a key is saved, never the key itself.
        "chatApi": {"keySaved": s.typing_with == "chatapi" && chat_api::key_saved()},
        "periodSub": typist_engine::completions::period_substitution(),
        "pack": if s.typing_backward && s.typing_write_in != "same" { typist_engine::completions::translate_pack(&s.typing_write_in) } else { Value::Null },
    })
}

/// Saves the Chat API key in the login Keychain, or removes it when `key` is empty.
pub fn chat_api_key(key: &str) -> Result<(), String> {
    chat_api::key_set(key.trim())
}

/// Opens System Settings at Privacy & Security > Accessibility. It never changes a grant.
pub fn open_accessibility() -> Result<(), String> {
    std::process::Command::new("/usr/bin/open").arg(grant::Kind::Accessibility.pane()).status().map(|_| ()).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_typist_rows_are_shown() {
        let keys = keys();
        assert!(keys.contains(&"typing.enabled".to_string()) && keys.contains(&"typing.with".to_string()));
        assert!(keys.iter().all(|k| k.starts_with("typing.")), "{keys:?}");
        assert!(!keys.iter().any(|k| k.starts_with("lab.")), "Typist has no Lab");
    }

    #[test]
    fn a_key_outside_typist_is_refused_before_anything_is_written() {
        let e = set(&json!({"set": {"typing.pauseMs": 600, "answer.with": "apple"}})).unwrap_err();
        assert_eq!(e["message"], "answer.with is not a Typist setting");
    }
}
