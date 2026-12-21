//! Reading and searching `settings.json` for `GET /v1/settings` and
//! `GET /v1/settings/search`.
//!
//! The search reads the keys `CONFIGURATION.md` documents, as bullets of
//! the form `- \`sandbox.allowed_hosts\`: ...` in its `settings.json`
//! section, and the keys the settings have now. A key matches a query word
//! when its path, the heading it is documented under or its text holds the
//! word; half of the query's words have to match. Cold: it runs once per
//! request, and the documentation is parsed on the first one.

use std::sync::OnceLock;

use serde_json::{Map, Value, json};

use super::AGENT_LOCKED;

/// The documentation the app ships, with the settings' keys.
const DOCS: &str = include_str!("../../CONFIGURATION.md");
/// Most results a search answers with.
pub const MAX_RESULTS: usize = 50;
/// Results without `limit`.
pub const DEFAULT_RESULTS: usize = 10;
/// Most keys one read names.
pub const MAX_KEYS: usize = 64;
/// Longest documentation a result carries, in characters.
const DOC_CHARS: usize = 600;

/// A documented key.
struct Documented {
    key: String,
    section: String,
    text: String,
}

/// The keys `CONFIGURATION.md` documents, in its order.
fn documented() -> &'static [Documented] {
    static KEYS: OnceLock<Vec<Documented>> = OnceLock::new();
    KEYS.get_or_init(|| parse_docs(DOCS))
}

/// The bullets that document keys in the `settings.json` section of
/// `docs`, with the heading each is under.
fn parse_docs(docs: &str) -> Vec<Documented> {
    let mut keys: Vec<Documented> = Vec::new();
    let mut inside = false;
    let mut section = String::new();
    // Whether the lines that follow continue the last bullet.
    let mut open = false;
    for line in docs.lines() {
        if let Some(title) = line.strip_prefix("## ") {
            inside = title.trim() == "settings.json";
            open = false;
            continue;
        }
        if !inside {
            continue;
        }
        if let Some(title) = line.trim_start_matches('#').strip_prefix(' ')
            && line.starts_with("###")
        {
            section = title.trim().to_owned();
            open = false;
            continue;
        }
        if let Some(rest) = line.strip_prefix("- `")
            && let Some((key, text)) = rest.split_once("`:")
            && valid_path(key)
        {
            keys.push(Documented {
                key: key.to_owned(),
                section: section.clone(),
                text: text.trim().to_owned(),
            });
            open = true;
            continue;
        }
        match keys.last_mut() {
            Some(last) if open && line.starts_with("  ") && !line.trim().is_empty() => {
                last.text.push(' ');
                last.text.push_str(line.trim());
            }
            _ => open = false,
        }
    }
    keys
}

/// Whether `path` is a dotted key path such as `sandbox.allowed_hosts`.
/// `[]` marks the items of a list, as in `remote.fused[].hidden`.
pub fn valid_path(path: &str) -> bool {
    !path.is_empty()
        && path.len() <= 200
        && path.split('.').all(|key| {
            let key = key.strip_suffix("[]").unwrap_or(key);
            !key.is_empty()
                && key
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"_-".contains(&b))
        })
}

/// The value at dotted `path` in `settings`.
pub fn lookup<'a>(settings: &'a Value, path: &str) -> Option<&'a Value> {
    path.split('.')
        .try_fold(settings, |node, key| node.as_object()?.get(key))
}

/// The values of `keys` (comma-separated dotted paths), as an object from
/// each path to its value, `null` where the settings have none.
pub fn read(settings: &Value, keys: &str) -> Result<Value, String> {
    let keys: Vec<&str> = (keys.split(','))
        .map(str::trim)
        .filter(|key| !key.is_empty())
        .collect();
    if keys.is_empty() {
        return Err("name keys as dotted paths, such as sandbox.allowed_hosts".into());
    }
    if keys.len() > MAX_KEYS {
        return Err(format!("at most {MAX_KEYS} keys per request"));
    }
    let mut out = Map::new();
    for key in keys {
        if !valid_path(key) || key.contains("[]") {
            return Err(format!("{key:?} is not a key path"));
        }
        out.insert(
            key.to_owned(),
            lookup(settings, key).cloned().unwrap_or(Value::Null),
        );
    }
    Ok(Value::Object(out))
}

/// Every key path in `settings` down to values that are no objects, and
/// the objects on the way. Objects whose keys are not identifiers, such as
/// `keybindings`, end the walk.
fn paths(settings: &Value) -> Vec<String> {
    fn walk(prefix: &str, value: &Value, depth: usize, out: &mut Vec<String>) {
        let Some(object) = value.as_object() else {
            return;
        };
        let plain = |key: &String| {
            !key.is_empty()
                && (key.bytes()).all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
        };
        if depth > 0 && !object.keys().all(plain) {
            return;
        }
        for (key, value) in object {
            let path = if prefix.is_empty() {
                key.clone()
            } else {
                format!("{prefix}.{key}")
            };
            if depth < 3 {
                walk(&path, value, depth + 1, out);
            }
            out.push(path);
        }
    }
    let mut out = Vec::new();
    walk("", settings, 0, &mut out);
    out
}

/// The words of `text`, lowercase.
fn words(text: &str) -> Vec<String> {
    text.split(|c: char| !c.is_alphanumeric())
        .filter(|word| !word.is_empty())
        .map(str::to_lowercase)
        .collect()
}

/// The keys that match `query`, best first, at most `limit`: each with
/// its current value where the settings have one, the heading it is
/// documented under, its documentation and whether agents may suggest it.
pub fn search(settings: &Value, query: &str, limit: usize) -> Vec<Value> {
    let wanted = words(query);
    if wanted.is_empty() {
        return Vec::new();
    }
    let whole = query.trim().to_lowercase();
    let docs = documented();
    let mut candidates: Vec<(&str, &str, &str)> = (docs.iter())
        .map(|doc| (doc.key.as_str(), doc.section.as_str(), doc.text.as_str()))
        .collect();
    let present = paths(settings);
    for path in &present {
        if !docs.iter().any(|doc| doc.key == *path) {
            candidates.push((path, "", ""));
        }
    }
    let mut found: Vec<(usize, usize, &str, &str, &str)> = Vec::new();
    for (key, section, text) in candidates {
        let (key_words, section_lower, text_lower) =
            (words(key), section.to_lowercase(), text.to_lowercase());
        let (mut matched, mut score) = (0, 0);
        for word in &wanted {
            let points = if key_words.iter().any(|k| k.starts_with(word.as_str())) {
                4
            } else if key.to_lowercase().contains(word.as_str()) {
                3
            } else if section_lower.contains(word.as_str()) {
                2
            } else if text_lower.contains(word.as_str()) {
                1
            } else {
                0
            };
            if points > 0 {
                matched += 1;
                score += points;
            }
        }
        if key == whole {
            score += 100;
        }
        if matched > 0 && matched * 2 >= wanted.len() {
            found.push((matched, score, key, section, text));
        }
    }
    found.sort_by(|a, b| b.0.cmp(&a.0).then(b.1.cmp(&a.1)).then(a.2.cmp(b.2)));
    found.truncate(limit.min(MAX_RESULTS));
    found
        .into_iter()
        .map(|(_, _, key, section, text)| {
            let top = key.split('.').next().unwrap_or(key);
            let mut entry = json!({
                "key": key,
                "locked": AGENT_LOCKED.contains(&top),
            });
            let object = entry.as_object_mut().expect("an object");
            if let Some(value) = lookup(settings, key) {
                object.insert("value".into(), value.clone());
            }
            if !section.is_empty() {
                object.insert("section".into(), json!(section));
            }
            if !text.is_empty() {
                let mut doc: String = text.chars().take(DOC_CHARS).collect();
                if doc.len() < text.len() {
                    doc.push_str(" ...");
                }
                object.insert("doc".into(), json!(doc));
            }
            entry
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn settings() -> Value {
        serde_json::to_value(crate::state::Settings::default()).unwrap()
    }

    #[test]
    fn the_docs_name_the_keys_of_the_settings() {
        let docs = documented();
        for key in [
            "font_size",
            "sandbox.allowed_hosts",
            "sandbox.intercept_tls",
            "remote.serve",
        ] {
            assert!(docs.iter().any(|doc| doc.key == key), "{key}");
        }
        let hosts = docs
            .iter()
            .find(|doc| doc.key == "sandbox.allowed_hosts")
            .unwrap();
        assert_eq!(hosts.section, "Sandboxes and containers");
        // The bullet's text goes on over its indented lines.
        assert!(hosts.text.len() > 120, "{}", hosts.text);
        // Every documented key without list items is one the settings know
        // or one left out while it has its default.
        for doc in docs.iter().filter(|doc| !doc.key.contains("[]")) {
            assert!(valid_path(&doc.key), "{}", doc.key);
        }
    }

    #[test]
    fn a_search_finds_keys_by_name_and_by_what_their_docs_say() {
        let settings = settings();
        let found = search(&settings, "allowed hosts", 5);
        assert_eq!(found[0]["key"], "sandbox.allowed_hosts", "{found:?}");
        assert!(found[0]["value"].is_array());
        assert_eq!(found[0]["locked"], false);
        assert!(found[0]["doc"].as_str().unwrap().contains("*.example.com"));

        let found = search(&settings, "font_size", 5);
        assert_eq!(found[0]["key"], "font_size");
        assert_eq!(found[0]["value"], json!(settings["font_size"]));

        // Words only the documentation holds.
        let found = search(&settings, "decrypts HTTPS", 5);
        assert!(
            found.iter().any(|f| f["key"] == "sandbox.intercept_tls"),
            "{found:?}"
        );

        let found = search(&settings, "serve", 10);
        let serve = found.iter().find(|f| f["key"] == "remote.serve").unwrap();
        assert_eq!(serve["locked"], true);

        assert!(search(&settings, "", 5).is_empty());
        assert!(search(&settings, "zzqqxx", 5).is_empty());
        assert_eq!(search(&settings, "sandbox", 3).len(), 3);
    }

    #[test]
    fn reads_name_keys_and_answer_null_for_missing_ones() {
        let settings = settings();
        let read = read(&settings, "font_size, sandbox.network,nope.nothing").unwrap();
        assert_eq!(read["font_size"], settings["font_size"]);
        assert_eq!(read["sandbox.network"], settings["sandbox"]["network"]);
        assert_eq!(read["nope.nothing"], Value::Null);
        assert!(super::read(&settings, "a..b").is_err());
        assert!(super::read(&settings, " , ").is_err());
        assert!(super::read(&settings, "x[].y").is_err());
    }
}
