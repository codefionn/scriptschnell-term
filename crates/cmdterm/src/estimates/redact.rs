//! Takes secrets out of command lines before the estimate table stores them
//! or another agent's lock list shows them.
//!
//! The command arrives as the words `control run` got, joined with spaces,
//! so quoting is gone. Each rule replaces a value with [`SECRET`] and keeps
//! the words around it, which still tell commands apart.

/// What a secret becomes.
pub const SECRET: &str = "<secret>";

/// The longest command the table keeps, in characters.
const MAX_CHARS: usize = 2000;

/// `command` with every value that looks like a secret replaced, its runs
/// of whitespace collapsed to one space, and at most [`MAX_CHARS`] long.
pub fn redact(command: &str) -> String {
    let words: Vec<&str> = command.split_whitespace().collect();
    let mut out: Vec<String> = Vec::with_capacity(words.len());
    // The next word is a secret: after `--token`, `Bearer` and the like.
    let mut hide_next = false;
    // After `Authorization:`, a scheme word such as `token` comes first.
    let mut after_authorization = false;
    for word in words {
        if hide_next {
            hide_next = false;
            out.push(SECRET.to_owned());
            continue;
        }
        let lower = word.to_ascii_lowercase();
        let bare = lower.trim_matches(|c| c == '\'' || c == '"');
        if after_authorization {
            after_authorization = false;
            if matches!(bare, "bearer" | "basic" | "token" | "digest" | "negotiate") {
                out.push(word.to_owned());
                hide_next = true;
            } else {
                out.push(SECRET.to_owned());
            }
            continue;
        }
        if bare.ends_with("authorization:")
            || bare.ends_with("x-api-key:")
            || bare.ends_with("cookie:")
        {
            out.push(word.to_owned());
            after_authorization = true;
            continue;
        }
        if matches!(bare, "bearer" | "basic") {
            out.push(word.to_owned());
            hide_next = true;
            continue;
        }
        if let Some(flag) = secret_flag(word) {
            match flag {
                Flag::Separate => {
                    out.push(word.to_owned());
                    hide_next = true;
                }
                Flag::Joined(name) => out.push(format!("{name}={SECRET}")),
            }
            continue;
        }
        out.push(redact_word(word));
    }
    let mut joined = out.join(" ");
    if let Some((cut, _)) = joined.char_indices().nth(MAX_CHARS) {
        joined.truncate(cut);
    }
    joined
}

enum Flag<'a> {
    /// `--token`: the value is the next word.
    Separate,
    /// `--token=VALUE`, with the part before `=`.
    Joined(&'a str),
}

/// Whether `word` is an option whose value is a secret.
fn secret_flag(word: &str) -> Option<Flag<'_>> {
    if !word.starts_with('-') {
        return None;
    }
    let (name, joined) = match word.split_once('=') {
        Some((name, _)) => (name, true),
        None => (word, false),
    };
    let lower = name.trim_start_matches('-').to_ascii_lowercase();
    // curl's -u and --user carry user:password.
    let user = matches!(name, "-u" | "--user" | "--proxy-user");
    if !user && !secret_name(&lower) {
        return None;
    }
    Some(if joined {
        Flag::Joined(name)
    } else {
        Flag::Separate
    })
}

/// Whether a variable, option or parameter called `name` (lower case) holds
/// a secret.
fn secret_name(name: &str) -> bool {
    const PARTS: [&str; 14] = [
        "token",
        "secret",
        "password",
        "passwd",
        "passphrase",
        "apikey",
        "api_key",
        "api-key",
        "credential",
        "cookie",
        "private",
        "auth",
        "bearer",
        "session",
    ];
    if PARTS.iter().any(|part| name.contains(part)) {
        return true;
    }
    // KEY on its own or at an end, such as AWS_SECRET_ACCESS_KEY, SSH_KEY
    // or --key, but not KEYMAP or --keep.
    let ends = |part: &str| {
        name == part
            || name.ends_with(&format!("_{part}"))
            || name.ends_with(&format!("-{part}"))
            || name.starts_with(&format!("{part}_"))
            || name.starts_with(&format!("{part}-"))
    };
    ends("key") || ends("pass") || ends("pw") || ends("pat")
}

/// One word with its secrets replaced: `NAME=value` assignments, user
/// information and secret parameters in URLs, and values that look like
/// tokens.
fn redact_word(word: &str) -> String {
    // NAME=value, also behind env or export.
    if let Some((name, value)) = word.split_once('=')
        && !name.is_empty()
        && !value.is_empty()
        && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
        && secret_name(&name.to_ascii_lowercase())
    {
        return format!("{name}={SECRET}");
    }
    let mut word = word.to_owned();
    if word.contains("://") {
        word = redact_url(&word);
    }
    redact_tokens(&word)
}

/// Replaces the user information of `scheme://user:password@host` and the
/// values of secret query parameters.
fn redact_url(word: &str) -> String {
    let mut out = word.to_owned();
    if let Some(start) = out.find("://").map(|i| i + 3) {
        let rest = &out[start..];
        let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
        if let Some(at) = rest[..end].rfind('@') {
            out.replace_range(start..start + at, SECRET);
        }
    }
    let Some(query) = out.find('?') else {
        return out;
    };
    let (head, tail) = out.split_at(query + 1);
    let params: Vec<String> = tail
        .split('&')
        .map(|param| match param.split_once('=') {
            Some((name, _)) if secret_name(&name.to_ascii_lowercase()) || name == "sig" => {
                format!("{name}={SECRET}")
            }
            _ => param.to_owned(),
        })
        .collect();
    format!("{head}{}", params.join("&"))
}

/// Known token prefixes, matched at the start of a run of token characters.
const PREFIXES: [&str; 22] = [
    "ghp_",
    "gho_",
    "ghu_",
    "ghs_",
    "ghr_",
    "github_pat_",
    "glpat-",
    "gldt-",
    "glrt-",
    "xoxb-",
    "xoxp-",
    "xoxa-",
    "xapp-",
    "sk-",
    "sk_live_",
    "rk_live_",
    "npm_",
    "pypi-",
    "hf_",
    "akia",
    "asia",
    "aiza",
];

/// Replaces runs of token characters that look like secrets: those with a
/// known prefix, JSON web tokens, private keys, and long random strings.
fn redact_tokens(word: &str) -> String {
    if word.contains("-----BEGIN") {
        return SECRET.to_owned();
    }
    let token_char =
        |c: char| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '+' | '=' | '.');
    let mut out = String::with_capacity(word.len());
    let mut rest = word;
    while !rest.is_empty() {
        let start = rest.find(token_char).unwrap_or(rest.len());
        out.push_str(&rest[..start]);
        rest = &rest[start..];
        let end = rest.find(|c: char| !token_char(c)).unwrap_or(rest.len());
        let run = &rest[..end];
        if secret_run(run) {
            out.push_str(SECRET);
        } else {
            out.push_str(run);
        }
        rest = &rest[end..];
    }
    out
}

fn secret_run(run: &str) -> bool {
    let lower = run.to_ascii_lowercase();
    if run.len() >= 16 && PREFIXES.iter().any(|prefix| lower.starts_with(prefix)) {
        return true;
    }
    // header.payload.signature, each base64url, the first two JSON.
    if run.starts_with("eyJ") && run.matches('.').count() == 2 && run.len() >= 32 {
        return true;
    }
    // Dots split file names and versions, which are not secrets.
    run.split('.').any(random)
}

/// Whether `part` looks like a random key: a long hex string, or a long
/// string of mixed case letters and digits with few separators and high
/// entropy.
fn random(part: &str) -> bool {
    let part = part.trim_end_matches('=');
    if part.len() >= 32 && part.bytes().all(|b| b.is_ascii_hexdigit()) {
        return true;
    }
    if part.len() < 24 {
        return false;
    }
    let separators = part.bytes().filter(|b| matches!(b, b'_' | b'-')).count();
    let upper = part.bytes().any(|b| b.is_ascii_uppercase());
    let lower = part.bytes().any(|b| b.is_ascii_lowercase());
    let digit = part.bytes().any(|b| b.is_ascii_digit());
    separators <= 2 && upper && lower && digit && entropy(part) >= 4.0
}

/// Shannon entropy of `text`'s bytes, in bits per byte.
fn entropy(text: &str) -> f64 {
    let mut counts = [0u32; 256];
    for b in text.bytes() {
        counts[usize::from(b)] += 1;
    }
    let n = text.len() as f64;
    counts
        .iter()
        .filter(|&&c| c > 0)
        .map(|&c| {
            let p = f64::from(c) / n;
            -p * p.log2()
        })
        .sum()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_commands_stay_as_they_are() {
        for command in [
            "cargo test -p cmdterm --lib",
            "npm run build -- --mode production",
            "cargo test the_tasks_panel_lists_panels_of_every_worktree_and_the_threads",
            "make -j16 all",
            "python3 -m pytest tests/test_api.py::test_login -x",
            "git log --oneline -1 1110a24",
            "docker build -t app:1.2.3 .",
            "cargo build --keep-going",
            "ls ~/Documents/prog/cmdterm/crates/cmdterm-env/src/cpu.rs",
        ] {
            assert_eq!(redact(command), command);
        }
    }

    #[test]
    fn secrets_are_replaced_and_the_rest_kept() {
        let cases = [
            (
                "GITHUB_TOKEN=abc123 gh pr list",
                "GITHUB_TOKEN=<secret> gh pr list",
            ),
            (
                "env PGPASSWORD=hunter2 psql -h db",
                "env PGPASSWORD=<secret> psql -h db",
            ),
            (
                "AWS_SECRET_ACCESS_KEY=x aws s3 ls",
                "AWS_SECRET_ACCESS_KEY=<secret> aws s3 ls",
            ),
            (
                "deploy --token abc --env prod",
                "deploy --token <secret> --env prod",
            ),
            (
                "deploy --api-key=abc --env prod",
                "deploy --api-key=<secret> --env prod",
            ),
            (
                "mysql --password=hunter2 db",
                "mysql --password=<secret> db",
            ),
            (
                "curl -u me:pass https://x.org",
                "curl -u <secret> https://x.org",
            ),
            (
                "curl -H Authorization: Bearer abc.def https://api.x.org/v1",
                "curl -H Authorization: Bearer <secret> https://api.x.org/v1",
            ),
            (
                "curl -H 'Authorization: token abc' https://api.x.org",
                "curl -H 'Authorization: token <secret> https://api.x.org",
            ),
            (
                "git clone https://me:ghp_secret@github.com/a/b.git",
                "git clone https://<secret>@github.com/a/b.git",
            ),
            (
                "curl https://x.org/file?name=a&access_token=abc&v=2",
                "curl https://x.org/file?name=a&access_token=<secret>&v=2",
            ),
            (
                "echo ghp_A1b2C3d4E5f6G7h8I9j0K1l2M3n4O5p6Q7r8",
                "echo <secret>",
            ),
            (
                "npm publish --//registry.npmjs.org/:_authToken=npm_abcdefghijklmnopqrstuvwxyz0123456789",
                "npm publish --//registry.npmjs.org/:_authToken=<secret>",
            ),
            (
                "run eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxMjM0In0.c2lnbmF0dXJlc2lnbmF0dXJl",
                "run <secret>",
            ),
            (
                "tool --header=X-Thing:Q2hhbmdlTWUxMjM0NTY3ODkwQWJjZGVmZ2hpams",
                "tool --header=X-Thing:<secret>",
            ),
        ];
        for (command, want) in cases {
            assert_eq!(redact(command), want, "{command}");
        }
    }

    #[test]
    fn whitespace_collapses_and_long_commands_are_cut() {
        assert_eq!(redact("  cargo \t test\n -p  x "), "cargo test -p x");
        let long = "a ".repeat(3000);
        assert_eq!(redact(&long).chars().count(), MAX_CHARS);
    }
}
