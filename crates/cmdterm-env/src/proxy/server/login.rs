//! Agents' logins in sandboxes (see [`LoginRule`]).
//!
//! A request to a login's token endpoint goes upstream with the fakes in its
//! body replaced by the real values, `Accept-Encoding: identity` and
//! `Connection: close`, and arms the connection's [`LoginHook`]. The
//! answer that follows is read whole, up to [`MAX_ANSWER`], before any of
//! it reaches the sandbox: every token in a field the rule names is kept by
//! the proxy (`Shared::learn`) and replaced by its fake, named after the
//! endpoint's scope, the login and the field, so the next token for the same
//! field gets the same fake. An answer the proxy cannot read, such as a
//! compressed one, a body that is neither JSON nor a form, or one too large,
//! becomes a `502`, since passing it on could hand the sandbox a real token.
//! Answers other than `2xx` pass unchanged.
//!
//! Clients send their next request on a connection after the answer to the
//! last one, so the first answer after the armed request is its answer. The
//! request asks to close the connection after it, so no later answer is
//! read as the login's.

use std::sync::{Arc, Mutex};

use super::Shared;
use crate::proxy::rules::{LoginRule, SecretRule, login_fake};

/// Longest answer of a token endpoint the proxy reads.
pub(super) const MAX_ANSWER: usize = 1024 * 1024;

/// A token the proxy took out of a login's answer, for whoever keeps
/// logins (see [`super::NetworkProxy::set_login_sink`]).
#[derive(Clone, PartialEq, Eq)]
pub struct LoginToken {
    /// The scope of the endpoint the sandbox used.
    pub scope: Option<String>,
    /// [`LoginRule::id`].
    pub login: String,
    /// The field it came in, such as `refresh_token`.
    pub field: String,
    /// What the sandbox got.
    pub fake: String,
    pub real: String,
    /// Where the real value goes, [`LoginRule::hosts`].
    pub hosts: Vec<String>,
}

impl std::fmt::Debug for LoginToken {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LoginToken")
            .field("scope", &self.scope)
            .field("login", &self.login)
            .field("field", &self.field)
            .field("fake", &self.fake)
            .field("real", &"<hidden>")
            .field("hosts", &self.hosts)
            .finish()
    }
}

/// Gets every token the proxy keeps from a sandbox.
pub type LoginSink = Arc<dyn Fn(&LoginToken) + Send + Sync>;

/// The name a login token's fake goes by.
pub fn login_fake_name(scope: Option<&str>, login: &str, field: &str) -> String {
    format!("login:{}:{login}:{field}", scope.unwrap_or("-"))
}

/// The login whose answer comes next on a connection.
#[derive(Clone)]
pub(super) struct Armed {
    rule: LoginRule,
    scope: Option<Arc<str>>,
}

/// Shared by the two directions of one connection: the request filter arms
/// it, the answer filter takes it.
#[derive(Clone, Default)]
pub(super) struct LoginHook(Arc<Mutex<Option<Armed>>>);

impl LoginHook {
    pub(super) fn arm(&self, rule: &LoginRule, scope: Option<Arc<str>>) {
        if let Ok(mut armed) = self.0.lock() {
            *armed = Some(Armed {
                rule: rule.clone(),
                scope,
            });
        }
    }

    fn take(&self) -> Option<Armed> {
        self.0.lock().ok().and_then(|mut armed| armed.take())
    }
}

/// Reads what comes back on a connection whose requests a filter reads. It
/// passes everything on unchanged until a login's answer comes.
pub(in crate::proxy) struct AnswerFilter {
    shared: Arc<Shared>,
    hook: LoginHook,
    /// The login whose answer is being read, and what came of it so far.
    reading: Option<(Armed, Vec<u8>)>,
    /// After a login's answer: the connection closes, nothing more passes.
    done: bool,
}

impl AnswerFilter {
    pub(super) fn new(shared: Arc<Shared>, hook: LoginHook) -> Self {
        Self {
            shared,
            hook,
            reading: None,
            done: false,
        }
    }

    /// Appends to `out` what goes to the client for `data`, the next
    /// bytes from upstream. True once the connection should close.
    pub(in crate::proxy) fn feed(&mut self, data: &[u8], out: &mut Vec<u8>) -> bool {
        if self.done {
            return true;
        }
        if self.reading.is_none() {
            match self.hook.take() {
                Some(armed) => self.reading = Some((armed, Vec::new())),
                None => {
                    out.extend_from_slice(data);
                    return false;
                }
            }
        }
        let Some((_, buffer)) = self.reading.as_mut() else {
            return false;
        };
        buffer.extend_from_slice(data);
        if buffer.len() > MAX_ANSWER {
            out.extend_from_slice(&unreadable("the answer is too large"));
            self.reading = None;
            self.done = true;
            return true;
        }
        match parse(buffer, false) {
            Parsed::More => false,
            Parsed::Interim(len) => {
                // A 1xx answer passes; the final one follows.
                out.extend_from_slice(&buffer[..len]);
                buffer.drain(..len);
                false
            }
            Parsed::Done(answer) => {
                let (armed, _) = self.reading.take().expect("an answer being read");
                out.extend_from_slice(&self.rewrite(&armed, answer));
                self.done = true;
                true
            }
            Parsed::Bad(why) => {
                out.extend_from_slice(&unreadable(why));
                self.reading = None;
                self.done = true;
                true
            }
        }
    }

    /// Called when upstream closed: an answer whose body runs to the end of
    /// the connection is complete now.
    pub(in crate::proxy) fn finish(&mut self, out: &mut Vec<u8>) {
        let Some((armed, buffer)) = self.reading.take() else {
            return;
        };
        self.done = true;
        match parse(&buffer, true) {
            Parsed::Done(answer) => out.extend_from_slice(&self.rewrite(&armed, answer)),
            Parsed::Bad(why) => out.extend_from_slice(&unreadable(why)),
            Parsed::More | Parsed::Interim(_) => {
                out.extend_from_slice(&unreadable("the answer ended early"));
            }
        }
    }

    /// The answer as the sandbox gets it: tokens replaced by fakes.
    fn rewrite(&self, armed: &Armed, answer: Answer) -> Vec<u8> {
        if !(200..300).contains(&answer.status) {
            return answer.whole();
        }
        if answer.encoded {
            return unreadable("the answer is compressed");
        }
        let scope = armed.scope.as_deref();
        let mut kept = Vec::new();
        let mut conceal = |field: &str, real: &str| -> String {
            let name = login_fake_name(scope, &armed.rule.id, field);
            let fake = login_fake(&name, real);
            kept.push(LoginToken {
                scope: scope.map(str::to_owned),
                login: armed.rule.id.clone(),
                field: field.to_owned(),
                fake: fake.clone(),
                real: real.to_owned(),
                hosts: armed.rule.hosts(),
            });
            fake
        };
        let body = match conceal_body(&answer.body, &armed.rule.fields, &mut conceal) {
            Ok(body) => body,
            Err(why) => return unreadable(why),
        };
        for token in &kept {
            self.shared.learn(token);
        }
        answer.with_body(&body)
    }
}

/// `body` with the values of `fields` replaced through `conceal`, read as
/// JSON or as a form. A body that is neither, but names one of the fields,
/// is refused.
fn conceal_body(
    body: &[u8],
    fields: &[String],
    conceal: &mut dyn FnMut(&str, &str) -> String,
) -> Result<Vec<u8>, &'static str> {
    if body.iter().all(u8::is_ascii_whitespace) {
        return Ok(body.to_vec());
    }
    if let Ok(mut json) = serde_json::from_slice::<serde_json::Value>(body) {
        if conceal_json(&mut json, fields, conceal) {
            return serde_json::to_vec(&json).map_err(|_| "the answer cannot be written");
        }
        return Ok(body.to_vec());
    }
    let text = std::str::from_utf8(body).map_err(|_| "the answer is not text")?;
    if is_form(text) {
        let mut changed = false;
        let pairs: Vec<String> = text
            .split('&')
            .map(|pair| {
                let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
                let name = form_decode(key);
                if fields.contains(&name) && !value.is_empty() {
                    changed = true;
                    let fake = conceal(&name, &form_decode(value));
                    format!("{key}={}", form_encode(&fake))
                } else {
                    pair.to_owned()
                }
            })
            .collect();
        return Ok(if changed {
            pairs.join("&").into_bytes()
        } else {
            body.to_vec()
        });
    }
    if fields.iter().any(|field| text.contains(field.as_str())) {
        return Err("the answer is neither JSON nor a form");
    }
    Ok(body.to_vec())
}

/// Replaces the string values of `fields` at any depth. True when one was.
fn conceal_json(
    value: &mut serde_json::Value,
    fields: &[String],
    conceal: &mut dyn FnMut(&str, &str) -> String,
) -> bool {
    let mut changed = false;
    match value {
        serde_json::Value::Object(map) => {
            for (key, inner) in map.iter_mut() {
                if let serde_json::Value::String(real) = inner
                    && fields.iter().any(|field| field == key)
                    && !real.is_empty()
                {
                    *real = conceal(key, real);
                    changed = true;
                } else {
                    changed |= conceal_json(inner, fields, conceal);
                }
            }
        }
        serde_json::Value::Array(items) => {
            for item in items {
                changed |= conceal_json(item, fields, conceal);
            }
        }
        _ => {}
    }
    changed
}

fn is_form(text: &str) -> bool {
    !text.trim().is_empty()
        && text.split('&').all(|pair| {
            pair.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"%+-._~=*".contains(&b))
        })
}

fn form_decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => out.push(b' '),
            b'%' if i + 2 < bytes.len() => {
                let hex = std::str::from_utf8(&bytes[i + 1..i + 3]).unwrap_or("");
                match u8::from_str_radix(hex, 16) {
                    Ok(byte) => {
                        out.push(byte);
                        i += 2;
                    }
                    Err(_) => out.push(b'%'),
                }
            }
            byte => out.push(byte),
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn form_encode(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || b"-._~".contains(&byte) {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

/// A `502` in place of an answer the proxy could not read.
fn unreadable(why: &str) -> Vec<u8> {
    let body = format!(
        "cmdterm sandbox: the login's answer cannot pass, since it may hold a token: {why}\n"
    );
    format!(
        "HTTP/1.1 502 Bad Gateway\r\nContent-Type: text/plain\r\nContent-Length: {}\r\n\
         Connection: close\r\n\r\n{body}",
        body.len()
    )
    .into_bytes()
}

/// A whole answer.
struct Answer {
    status: u16,
    /// The status line.
    first: String,
    /// Headers other than the framing ones and `Connection`.
    headers: Vec<(String, String)>,
    body: Vec<u8>,
    encoded: bool,
    /// The bytes as they came, for answers that pass unchanged.
    raw: Vec<u8>,
}

impl Answer {
    fn whole(self) -> Vec<u8> {
        self.raw
    }

    fn with_body(&self, body: &[u8]) -> Vec<u8> {
        let mut out = Vec::with_capacity(body.len() + 512);
        out.extend_from_slice(self.first.as_bytes());
        out.extend_from_slice(b"\r\n");
        for (name, value) in &self.headers {
            out.extend_from_slice(name.as_bytes());
            out.extend_from_slice(b": ");
            out.extend_from_slice(value.as_bytes());
            out.extend_from_slice(b"\r\n");
        }
        out.extend_from_slice(format!("Content-Length: {}\r\n", body.len()).as_bytes());
        out.extend_from_slice(b"Connection: close\r\n\r\n");
        out.extend_from_slice(body);
        out
    }
}

enum Parsed {
    More,
    /// A whole 1xx answer of this many bytes.
    Interim(usize),
    Done(Answer),
    Bad(&'static str),
}

/// Reads one answer from `buffer`. With `ended`, the connection closed
/// after it, which ends a body without framing.
fn parse(buffer: &[u8], ended: bool) -> Parsed {
    let Some(at) = buffer.windows(4).position(|w| w == b"\r\n\r\n") else {
        return if buffer.len() > 64 * 1024 {
            Parsed::Bad("the answer's head is too large")
        } else {
            Parsed::More
        };
    };
    let head_len = at + 4;
    let Ok(head) = std::str::from_utf8(&buffer[..at]) else {
        return Parsed::Bad("the answer's head is not text");
    };
    let mut lines = head.split("\r\n");
    let first = lines.next().unwrap_or_default().to_owned();
    let status = first
        .split(' ')
        .nth(1)
        .and_then(|code| code.parse::<u16>().ok());
    let Some(status) = status else {
        return Parsed::Bad("the answer has no status");
    };
    if (100..200).contains(&status) {
        return Parsed::Interim(head_len);
    }
    let mut headers = Vec::new();
    let mut length: Option<usize> = None;
    let mut chunked = false;
    let mut encoded = false;
    for line in lines {
        let Some((name, value)) = line.split_once(':') else {
            return Parsed::Bad("the answer has a bad header");
        };
        let value = value.trim();
        if name.eq_ignore_ascii_case("content-length") {
            match value.parse() {
                Ok(n) => length = Some(n),
                Err(_) => return Parsed::Bad("the answer has a bad Content-Length"),
            }
        } else if name.eq_ignore_ascii_case("transfer-encoding") {
            chunked = value.to_ascii_lowercase().ends_with("chunked");
        } else if name.eq_ignore_ascii_case("connection") || name.eq_ignore_ascii_case("keep-alive")
        {
        } else {
            if name.eq_ignore_ascii_case("content-encoding") {
                encoded |= !value.eq_ignore_ascii_case("identity");
            }
            headers.push((name.to_owned(), value.to_owned()));
        }
    }
    let rest = &buffer[head_len..];
    let (body, used) = if chunked {
        match dechunk(rest) {
            Some(Ok(done)) => done,
            Some(Err(why)) => return Parsed::Bad(why),
            None if ended => return Parsed::Bad("the answer ended early"),
            None => return Parsed::More,
        }
    } else if let Some(length) = length {
        if rest.len() < length {
            return if ended {
                Parsed::Bad("the answer ended early")
            } else {
                Parsed::More
            };
        }
        (rest[..length].to_vec(), length)
    } else if status == 204 || status == 304 {
        (Vec::new(), 0)
    } else if ended {
        (rest.to_vec(), rest.len())
    } else {
        return Parsed::More;
    };
    Parsed::Done(Answer {
        status,
        first,
        headers,
        body,
        encoded,
        raw: buffer[..head_len + used].to_vec(),
    })
}

/// The body of a chunked answer and the bytes it took, `None` while it
/// is not all there.
fn dechunk(mut rest: &[u8]) -> Option<Result<(Vec<u8>, usize), &'static str>> {
    let total = rest.len();
    let mut body = Vec::new();
    loop {
        let at = rest.windows(2).position(|w| w == b"\r\n")?;
        let Ok(line) = std::str::from_utf8(&rest[..at]) else {
            return Some(Err("the answer has a bad chunk"));
        };
        let size = line.split(';').next().unwrap_or_default().trim();
        let Ok(size) = usize::from_str_radix(size, 16) else {
            return Some(Err("the answer has a bad chunk"));
        };
        rest = &rest[at + 2..];
        if size == 0 {
            // Trailers, up to an empty line.
            loop {
                let at = rest.windows(2).position(|w| w == b"\r\n")?;
                rest = &rest[at + 2..];
                if at == 0 {
                    return Some(Ok((body, total - rest.len())));
                }
            }
        }
        if rest.len() < size + 2 {
            return None;
        }
        body.extend_from_slice(&rest[..size]);
        if &rest[size..size + 2] != b"\r\n" {
            return Some(Err("the answer has a bad chunk"));
        }
        rest = &rest[size + 2..];
        if body.len() > MAX_ANSWER {
            return Some(Err("the answer is too large"));
        }
    }
}

/// The secret a kept token becomes.
pub(super) fn secret(token: &LoginToken) -> SecretRule {
    SecretRule {
        fake: token.fake.clone(),
        real: token.real.clone(),
        hosts: token.hosts.clone(),
    }
}
