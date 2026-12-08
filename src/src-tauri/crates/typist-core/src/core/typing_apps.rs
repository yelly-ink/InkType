//! `typing.off`, the apps and sites Typist stays out of, and its check. The settings registry
//! names the check, so it sits in typist-core; typist-engine's completions gate on it and the
//! menu bar's Turn Off row edits it.
//!
//! `typing.apps`, the old opt-in list, is no longer in the registry. An allow list can't be turned
//! into an off list, so `typing.off` starts empty and a saved `typing.apps` stays in the file, unread.

/// A comma-separated list of app bundle ids and site hosts.
pub fn apps_ok(s: &str) -> bool {
    s.len() <= 4000
        && s.split(',').filter(|i| !i.trim().is_empty()).count() <= 100
        && s.split(',').all(|i| i.trim().chars().all(|c| c.is_ascii_alphanumeric() || "._-".contains(c)))
}

pub fn items(list: &str) -> impl Iterator<Item = &str> {
    list.split(',').map(str::trim).filter(|i| !i.is_empty())
}

pub fn app_listed(list: &str, app: &str) -> bool {
    !app.is_empty() && items(list).any(|i| i == app)
}

/// The lower-cased host of an http(s) URL, without port or trailing dot; None for anything else.
pub fn host_of(url: &str) -> Option<String> {
    let lower = url.trim().to_ascii_lowercase();
    let rest = lower.strip_prefix("https://").or_else(|| lower.strip_prefix("http://"))?;
    let netloc = &rest[..rest.find(['/', '?', '#']).unwrap_or(rest.len())];
    if netloc.contains('@') {
        return None;
    }
    let host = if netloc.starts_with('[') { netloc } else { netloc.split(':').next().unwrap_or("") };
    let host = host.trim_end_matches('.');
    (!host.is_empty()).then(|| host.to_string())
}

/// A listed site covers its subdomains: example.com also turns off docs.example.com.
pub fn site_listed(list: &str, host: &str) -> bool {
    let host = host.to_ascii_lowercase();
    !host.is_empty() && items(list).any(|i| i.contains('.') && (host == i.to_ascii_lowercase() || host.ends_with(&format!(".{}", i.to_ascii_lowercase()))))
}

/// The list with `item` added, or taken out when it is there already.
pub fn toggled(list: &str, item: &str) -> String {
    if items(list).any(|i| i == item) {
        items(list).filter(|i| *i != item).collect::<Vec<_>>().join(",")
    } else {
        items(list).chain([item]).collect::<Vec<_>>().join(",")
    }
}

/// The app (and, in a browser, the site) Typist last looked at for a suggestion.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Here {
    pub app: String,
    pub name: String,
    pub host: String,
}

/// The menu bar's row for `here`: its label and the list item a click toggles. A site is turned
/// back on through the entry that covers it, which may be its parent domain.
pub fn menu_row(off: &str, here: &Here) -> (String, String) {
    if !here.host.is_empty() {
        let host = here.host.to_ascii_lowercase();
        return match items(off).find(|i| site_listed(i, &host)) {
            Some(i) => (format!("Use Again on {i}"), i.to_string()),
            None => (format!("Turn Off on {host}"), host),
        };
    }
    let name = if here.name.is_empty() { &here.app } else { &here.name };
    let verb = if app_listed(off, &here.app) { "Use Again in" } else { "Turn Off in" };
    (format!("{verb} {name}"), here.app.clone())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_menu_row_names_the_app_or_site_and_flips() {
        let te = Here { app: "com.apple.TextEdit".into(), name: "TextEdit".into(), host: String::new() };
        assert_eq!(menu_row("", &te), ("Turn Off in TextEdit".into(), "com.apple.TextEdit".into()));
        assert_eq!(menu_row("com.apple.TextEdit", &te).0, "Use Again in TextEdit");
        let docs = Here { app: "com.google.Chrome".into(), name: "Google Chrome".into(), host: "Docs.Example.com".into() };
        assert_eq!(menu_row("", &docs), ("Turn Off on docs.example.com".into(), "docs.example.com".into()));
        assert_eq!(menu_row("a.b,example.com", &docs), ("Use Again on example.com".into(), "example.com".into()));
        assert_eq!(toggled("a.b,example.com", &menu_row("a.b,example.com", &docs).1), "a.b", "a click undoes the covering entry");
    }

    #[test]
    fn toggled_adds_then_removes() {
        assert_eq!(toggled("", "com.apple.TextEdit"), "com.apple.TextEdit");
        assert_eq!(toggled("a.b, com.apple.TextEdit", "com.apple.TextEdit"), "a.b");
        assert_eq!(toggled("a.b", "example.com"), "a.b,example.com");
    }

    #[test]
    fn sites_match_by_host_and_subdomain_only() {
        assert!(site_listed("example.com", "docs.Example.com"));
        assert!(site_listed("Example.com", "example.com"));
        assert!(!site_listed("example.com", "notexample.com"));
        assert!(!site_listed("example.com", ""));
        assert!(!app_listed("", ""));
    }
}
