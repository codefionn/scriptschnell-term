//! Logins with OpenID Connect for a headless server: the device
//! authorization grant (RFC 8628).
//!
//! A \`scriptschnell-term-remote\` server has no browser and no redirect URL
//! of its own, so it asks the provider for a device code ([\`start\`]), the
//! client app shows the user the verification URL and the user code, and
//! the server polls the token endpoint ([\`poll\`], [\`wait\`]) until the user
//! approves or denies the login there. The ID token's claims ([\`Claims\`])
//! then name the account.
//!
//! The ID token comes straight from the provider's token endpoint over TLS,
//! so its signature is not checked; its issuer, audience and expiry are
//! (OpenID Connect Core 1.0, section 3.1.3.7). Every URL must be https,
//! except http to \`localhost\`, \`127.0.0.1\` or \`[::1]\` for tests and local
//! providers. That holds for the issuer and for every endpoint the
//! discovery document names, since a plain http token endpoint would let
//! anyone on the path hand the server a forged ID token.

use std::io;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde::{Deserialize, Serialize};

/// Timeout of every request to the provider.
const HTTP_TIMEOUT: Duration = Duration::from_secs(15);
/// Largest response read from the provider.
const MAX_RESPONSE: u64 = 64 * 1024;
/// The polling interval when the provider names none (RFC 8628, 3.2).
const DEFAULT_INTERVAL: Duration = Duration::from_secs(5);
/// The shortest polling interval, whatever the provider says, so a provider
/// that answers 0 is not asked in a tight loop.
const MIN_INTERVAL: Duration = Duration::from_secs(1);
/// What a \`slow_down\` answer adds to the interval (RFC 8628, 3.5).
const SLOW_DOWN: Duration = Duration::from_secs(5);
/// How long a device code lasts when the provider does not say.
const DEFAULT_EXPIRY: Duration = Duration::from_secs(10 * 60);
/// Leeway for clocks that drift when checking the ID token's expiry.
const CLOCK_SKEW: u64 = 60;
const DEVICE_CODE_GRANT: &str = "urn:ietf:params:oauth:grant-type:device_code";

/// An OpenID Connect provider and this server's client there.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Provider {
    /// The issuer URL, such as \`https://accounts.example.com\`.
    pub issuer: String,
    pub client_id: String,
    /// Sent as \`client_secret_post\` when set; public clients have none.
    #[serde(default)]
    pub client_secret: Option<String>,
    /// Space-separated scopes. \`openid\` is added when missing.
    #[serde(default = "default_scopes")]
    pub scopes: String,
}

fn default_scopes() -> String {
    "openid email profile".to_owned()
}

impl Provider {
    /// [\`Self::scopes\`] with \`openid\`, without which no ID token comes.
    fn scope(&self) -> String {
        let scopes = self.scopes.split_whitespace().collect::<Vec<_>>();
        if scopes.contains(&"openid") {
            scopes.join(" ")
        } else {
            std::iter::once("openid")
                .chain(scopes)
                .collect::<Vec<_>>()
                .join(" ")
        }
    }

    /// The form fields that authenticate the client.
    fn client_fields(&self) -> Vec<(&str, &str)> {
        let mut fields = vec![("client_id", self.client_id.as_str())];
        if let Some(secret) = &self.client_secret {
            fields.push(("client_secret", secret.as_str()));
        }
        fields
    }
}

/// The parts of a provider's discovery document the device flow uses.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Discovery {
    /// The issuer as the document names it, which ID tokens must match.
    pub issuer: String,
    pub device_authorization_endpoint: String,
    pub token_endpoint: String,
}

#[derive(Deserialize)]
struct DiscoveryDocument {
    issuer: String,
    device_authorization_endpoint: Option<String>,
    token_endpoint: Option<String>,
}

/// Reads \`provider\`'s discovery document. Fails when it names another
/// issuer, when the provider does not offer the device flow, or when a URL
/// is not https.
pub fn discover(provider: &Provider) -> io::Result<Discovery> {
    check_url(&provider.issuer)?;
    let url = format!(
        "{}/.well-known/openid-configuration",
        provider.issuer.trim_end_matches('/')
    );
    let mut response = agent(&url)
        .get(&url)
        .call()
        .map_err(|e| io::Error::other(format!("{url}: {e}")))?;
    if !response.status().is_success() {
        return Err(io::Error::other(format!("{url}: {}", response.status())));
    }
    let document: DiscoveryDocument = serde_json::from_slice(&read_body(&mut response, &url)?)
        .map_err(|e| invalid(format!("{url}: {e}")))?;
    if document.issuer.trim_end_matches('/') != provider.issuer.trim_end_matches('/') {
        return Err(invalid(format!(
            "{url} names the issuer {}, not {}",
            crate::sanitize_terminal_text(&document.issuer),
            provider.issuer
        )));
    }
    let device = document.device_authorization_endpoint.ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::Unsupported,
            format!(
                "{} does not offer the device authorization grant (no \
                 device_authorization_endpoint in its discovery document); \
                 turn it on for the client at the provider",
                provider.issuer
            ),
        )
    })?;
    let token = document
        .token_endpoint
        .ok_or_else(|| invalid(format!("{url} names no token_endpoint")))?;
    check_url(&device)?;
    check_url(&token)?;
    Ok(Discovery {
        issuer: document.issuer,
        device_authorization_endpoint: device,
        token_endpoint: token,
    })
}

/// A login the provider started: what the user enters where, and the code
/// the server polls with.
#[derive(Clone)]
pub struct DeviceStart {
    /// Secret: whoever holds it gets the tokens once the user approves.
    pub device_code: String,
    /// What the user enters at [\`Self::verification_uri\`].
    pub user_code: String,
    pub verification_uri: String,
    /// [\`Self::verification_uri\`] with the user code filled in, when the
    /// provider offers one.
    pub verification_uri_complete: Option<String>,
    /// How long to wait between polls.
    pub interval: Duration,
    /// How long the device code lasts from the start.
    pub expires_in: Duration,
}

impl std::fmt::Debug for DeviceStart {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DeviceStart")
            .field("device_code", &"<hidden>")
            .field("user_code", &self.user_code)
            .field("verification_uri", &self.verification_uri)
            .field("verification_uri_complete", &self.verification_uri_complete)
            .field("interval", &self.interval)
            .field("expires_in", &self.expires_in)
            .finish()
    }
}

#[derive(Deserialize)]
struct DeviceAnswer {
    device_code: String,
    user_code: String,
    // Older Google endpoints say verification_url.
    #[serde(alias = "verification_url")]
    verification_uri: String,
    verification_uri_complete: Option<String>,
    expires_in: Option<u64>,
    interval: Option<u64>,
}

/// Asks the provider for a device code and the user code to show.
pub fn start(provider: &Provider, discovery: &Discovery) -> io::Result<DeviceStart> {
    let scope = provider.scope();
    let mut fields = provider.client_fields();
    fields.push(("scope", scope.as_str()));
    let url = &discovery.device_authorization_endpoint;
    let (status, body) = post_form(url, &fields)?;
    if !status.is_success() {
        return Err(refusal(url, status, &body));
    }
    let answer: DeviceAnswer =
        serde_json::from_slice(&body).map_err(|e| invalid(format!("{url}: {e}")))?;
    // The user sees these, so they must hold nothing a terminal acts on,
    // and the URLs must be ones a browser may open safely.
    let shown = [Some(&answer.user_code), Some(&answer.verification_uri)];
    let complete = [answer.verification_uri_complete.as_ref()];
    if shown
        .iter()
        .chain(&complete)
        .flatten()
        .any(|text| text.chars().any(char::is_control))
        || answer.user_code.is_empty()
        || answer.device_code.is_empty()
    {
        return Err(invalid(format!("{url} sent an unusable device code")));
    }
    check_url(&answer.verification_uri)?;
    if let Some(complete) = &answer.verification_uri_complete {
        check_url(complete)?;
    }
    Ok(DeviceStart {
        device_code: answer.device_code,
        user_code: answer.user_code,
        verification_uri: answer.verification_uri,
        verification_uri_complete: answer.verification_uri_complete,
        interval: answer
            .interval
            .map_or(DEFAULT_INTERVAL, Duration::from_secs)
            .max(MIN_INTERVAL),
        expires_in: answer
            .expires_in
            .map_or(DEFAULT_EXPIRY, Duration::from_secs),
    })
}

/// What one poll of the token endpoint found.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Poll {
    /// The user has not answered yet.
    Pending,
    /// Poll less often: add 5 seconds to the interval.
    SlowDown,
    /// The user approved; the ID token passed its checks.
    Done(Claims),
    /// The user denied the login.
    Denied,
    /// The device code expired; start over.
    Expired,
}

/// Asks the token endpoint once whether the user approved the login.
pub fn poll(provider: &Provider, discovery: &Discovery, device_code: &str) -> io::Result<Poll> {
    let mut fields = provider.client_fields();
    fields.push(("grant_type", DEVICE_CODE_GRANT));
    fields.push(("device_code", device_code));
    let url = &discovery.token_endpoint;
    let (status, body) = post_form(url, &fields)?;
    if !status.is_success() {
        let error = serde_json::from_slice::<serde_json::Value>(&body)
            .ok()
            .and_then(|v| v["error"].as_str().map(str::to_owned));
        return match error.as_deref() {
            Some("authorization_pending") => Ok(Poll::Pending),
            Some("slow_down") => Ok(Poll::SlowDown),
            Some("access_denied") => Ok(Poll::Denied),
            Some("expired_token") => Ok(Poll::Expired),
            _ => Err(refusal(url, status, &body)),
        };
    }
    let answer: serde_json::Value =
        serde_json::from_slice(&body).map_err(|e| invalid(format!("{url}: {e}")))?;
    let id_token = answer["id_token"].as_str().ok_or_else(|| {
        invalid(format!(
            "{url} sent no ID token; is openid among the scopes?"
        ))
    })?;
    check_id_token(id_token, &discovery.issuer, &provider.client_id, now())
        .map(Poll::Done)
        .map_err(invalid)
}

/// Polls at [\`DeviceStart::interval\`] until the user approves, and returns
/// their claims. Fails with \`PermissionDenied\` when the user denies the
/// login, \`TimedOut\` when the device code expires and \`Interrupted\` once
/// \`cancel\` is set.
pub fn wait(
    provider: &Provider,
    discovery: &Discovery,
    start: &DeviceStart,
    cancel: &AtomicBool,
) -> io::Result<Claims> {
    wait_with(provider, discovery, start, cancel, SLOW_DOWN)
}

fn wait_with(
    provider: &Provider,
    discovery: &Discovery,
    start: &DeviceStart,
    cancel: &AtomicBool,
    slow_down: Duration,
) -> io::Result<Claims> {
    let deadline = Instant::now() + start.expires_in;
    let mut interval = start.interval;
    loop {
        sleep(
            interval.min(deadline.saturating_duration_since(Instant::now())),
            cancel,
        )?;
        if Instant::now() >= deadline {
            return Err(expired());
        }
        match poll(provider, discovery, &start.device_code)? {
            Poll::Pending => {}
            Poll::SlowDown => interval += slow_down,
            Poll::Done(claims) => return Ok(claims),
            Poll::Denied => {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "the login was denied at the provider",
                ));
            }
            Poll::Expired => return Err(expired()),
        }
    }
}

fn expired() -> io::Error {
    io::Error::new(
        io::ErrorKind::TimedOut,
        "the login code expired before the user approved it",
    )
}

/// Sleeps for \`duration\`, waking early with \`Interrupted\` once \`cancel\`
/// is set.
fn sleep(duration: Duration, cancel: &AtomicBool) -> io::Result<()> {
    let until = Instant::now() + duration;
    loop {
        if cancel.load(Ordering::Relaxed) {
            return Err(io::Error::new(
                io::ErrorKind::Interrupted,
                "the login was cancelled",
            ));
        }
        let left = until.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Ok(());
        }
        std::thread::sleep(left.min(Duration::from_millis(100)));
    }
}

/// What the provider says about the user.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Claims {
    pub issuer: String,
    pub subject: String,
    /// Lowercased.
    pub email: Option<String>,
    pub email_verified: bool,
    pub name: Option<String>,
    pub preferred_username: Option<String>,
}

/// Reads and checks an ID token's claims.
fn check_id_token(token: &str, issuer: &str, client_id: &str, now: u64) -> Result<Claims, String> {
    let payload = token.split('.').nth(1).ok_or("the ID token is not a JWT")?;
    let bytes = URL_SAFE_NO_PAD
        .decode(payload.trim_end_matches('='))
        .map_err(|_| "the ID token is not a JWT")?;
    let claims: serde_json::Value =
        serde_json::from_slice(&bytes).map_err(|_| "the ID token is not a JWT")?;
    if claims["iss"].as_str() != Some(issuer) {
        return Err("the ID token comes from another issuer".into());
    }
    let audiences: Vec<&str> = match &claims["aud"] {
        serde_json::Value::String(aud) => vec![aud.as_str()],
        serde_json::Value::Array(list) => list.iter().filter_map(|a| a.as_str()).collect(),
        _ => Vec::new(),
    };
    if !audiences.contains(&client_id) {
        return Err("the ID token is for another client".into());
    }
    if audiences.len() > 1 && claims["azp"].as_str() != Some(client_id) {
        return Err("the ID token is for another client".into());
    }
    if claims["exp"]
        .as_u64()
        .is_none_or(|exp| exp.saturating_add(CLOCK_SKEW) < now)
    {
        return Err("the ID token expired".into());
    }
    let subject = claims["sub"]
        .as_str()
        .filter(|s| !s.is_empty())
        .ok_or("the ID token names no user")?;
    let email_verified = match &claims["email_verified"] {
        serde_json::Value::Bool(v) => *v,
        // Some providers send a string.
        serde_json::Value::String(v) => v == "true",
        _ => false,
    };
    let text = |key: &str| claims[key].as_str().map(str::to_owned);
    Ok(Claims {
        issuer: issuer.to_owned(),
        subject: subject.to_owned(),
        email: claims["email"].as_str().map(str::to_lowercase),
        email_verified,
        name: text("name"),
        preferred_username: text("preferred_username"),
    })
}

/// Fails unless \`url\` is https, or http to this machine.
pub fn check_url(url: &str) -> io::Result<()> {
    let refuse = |why: &str| {
        Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("{}: {why}", crate::sanitize_terminal_text(url)),
        ))
    };
    if url.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return refuse("not a URL");
    }
    let Ok(uri) = url.parse::<ureq::http::Uri>() else {
        return refuse("not a URL");
    };
    let Some(host) = uri.host().filter(|h| !h.is_empty()) else {
        return refuse("the URL names no host");
    };
    match uri.scheme_str().map(str::to_ascii_lowercase).as_deref() {
        Some("https") => Ok(()),
        Some("http") if is_loopback(host) => Ok(()),
        Some("http") => refuse("only https is allowed, or http to localhost"),
        _ => refuse("only https URLs are allowed"),
    }
}

fn is_loopback(host: &str) -> bool {
    host.eq_ignore_ascii_case("localhost") || host == "127.0.0.1" || host == "[::1]"
}

/// The agent for requests to \`url\`. Requests to this machine skip any
/// proxy, redirects are not followed, so an endpoint cannot send the
/// request on to a URL [\`check_url\`] would refuse.
fn agent(url: &str) -> ureq::Agent {
    let loopback = url
        .parse::<ureq::http::Uri>()
        .ok()
        .and_then(|uri| uri.host().map(is_loopback))
        .unwrap_or(false);
    let mut config = ureq::Agent::config_builder()
        .timeout_global(Some(HTTP_TIMEOUT))
        .http_status_as_error(false)
        .max_redirects(0)
        .tls_config(
            ureq::tls::TlsConfig::builder()
                .root_certs(ureq::tls::RootCerts::PlatformVerifier)
                .build(),
        );
    if loopback {
        config = config.proxy(None);
    }
    config.build().new_agent()
}

/// Posts \`fields\` as a form and reads the answer, bounded.
fn post_form(url: &str, fields: &[(&str, &str)]) -> io::Result<(ureq::http::StatusCode, Vec<u8>)> {
    check_url(url)?;
    let mut response = agent(url)
        .post(url)
        .header("Accept", "application/json")
        .content_type("application/x-www-form-urlencoded")
        .send(form(fields))
        .map_err(|e| io::Error::other(format!("{url}: {e}")))?;
    let body = read_body(&mut response, url)?;
    Ok((response.status(), body))
}

fn read_body(response: &mut ureq::http::Response<ureq::Body>, url: &str) -> io::Result<Vec<u8>> {
    response
        .body_mut()
        .with_config()
        .limit(MAX_RESPONSE)
        .read_to_vec()
        .map_err(|e| invalid(format!("{url}: {e}")))
}

/// The error of a refused request, with the provider's reason when it sent
/// one.
fn refusal(url: &str, status: ureq::http::StatusCode, body: &[u8]) -> io::Error {
    let value = serde_json::from_slice::<serde_json::Value>(body).unwrap_or_default();
    let reason = value["error_description"]
        .as_str()
        .or(value["error"].as_str())
        .map(|reason| crate::sanitize_terminal_text(&reason.chars().take(300).collect::<String>()))
        .unwrap_or_else(|| status.to_string());
    io::Error::new(io::ErrorKind::PermissionDenied, format!("{url}: {reason}"))
}

fn invalid(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message.into())
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// Percent-encodes \`value\` for a form.
fn encode(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

fn form(pairs: &[(&str, &str)]) -> String {
    pairs
        .iter()
        .map(|(k, v)| format!("{}={}", encode(k), encode(v)))
        .collect::<Vec<_>>()
        .join("&")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::TcpListener;
    use std::sync::{Arc, Mutex};

    /// The requests the mock provider saw: path and form body.
    type Seen = Arc<Mutex<Vec<(String, String)>>>;

    /// What the mock provider answers.
    #[derive(Default)]
    struct Script {
        /// Replaces the discovery document.
        discovery: Option<serde_json::Value>,
        /// Answers of the token endpoint, in order; the last repeats.
        tokens: Vec<(u16, serde_json::Value)>,
    }

    /// A provider on 127.0.0.1 that answers one request per connection.
    /// \`script\` gets the provider's base URL, which is its issuer.
    fn mock(script: impl FnOnce(&str) -> Script) -> (Provider, Seen) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://127.0.0.1:{}", listener.local_addr().unwrap().port());
        let script = script(&base);
        let seen: Seen = Arc::default();
        let log = seen.clone();
        let discovery = script
            .discovery
            .unwrap_or_else(|| {
                serde_json::json!({
                    "issuer": base,
                    "authorization_endpoint": format!("{base}/auth"),
                    "device_authorization_endpoint": format!("{base}/device"),
                    "token_endpoint": format!("{base}/token"),
                })
            })
            .to_string();
        let device = serde_json::json!({
            "device_code": "dev-123",
            "user_code": "ABCD-EFGH",
            "verification_uri": format!("{base}/activate"),
            "verification_uri_complete": format!("{base}/activate?code=ABCD-EFGH"),
            "expires_in": 600,
        })
        .to_string();
        let mut tokens = script.tokens.into_iter().collect::<VecDeque<_>>();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { continue };
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                let path = line.split(' ').nth(1).unwrap_or_default().to_owned();
                let mut length = 0;
                loop {
                    let mut header = String::new();
                    reader.read_line(&mut header).unwrap();
                    if header.trim().is_empty() {
                        break;
                    }
                    if let Some((name, value)) = header.split_once(':')
                        && name.eq_ignore_ascii_case("content-length")
                    {
                        length = value.trim().parse().unwrap();
                    }
                }
                let mut body = vec![0; length];
                reader.read_exact(&mut body).unwrap();
                log.lock()
                    .unwrap()
                    .push((path.clone(), String::from_utf8(body).unwrap()));
                let (status, answer) = match path.as_str() {
                    "/.well-known/openid-configuration" => (200, discovery.clone()),
                    "/device" => (200, device.clone()),
                    "/token" => {
                        let answer = if tokens.len() > 1 {
                            tokens.pop_front()
                        } else {
                            tokens.front().cloned()
                        };
                        answer.map_or((500, "{}".to_owned()), |(s, v)| (s, v.to_string()))
                    }
                    _ => (404, "{}".to_owned()),
                };
                let _ = write!(
                    stream,
                    "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\n\
                     Content-Length: {}\r\nConnection: close\r\n\r\n{answer}",
                    answer.len()
                );
            }
        });
        let provider = Provider {
            issuer: base,
            client_id: "remote".to_owned(),
            client_secret: Some("s3cret&=".to_owned()),
            scopes: "email profile".to_owned(),
        };
        (provider, seen)
    }

    fn id_token(claims: &serde_json::Value) -> String {
        let header = URL_SAFE_NO_PAD.encode(br#"{"alg":"RS256"}"#);
        let body = URL_SAFE_NO_PAD.encode(claims.to_string());
        format!("{header}.{body}.sig")
    }

    /// A token endpoint answer whose ID token has good claims, changed by
    /// \`change\`.
    fn signed_in(issuer: &str, change: serde_json::Value) -> (u16, serde_json::Value) {
        let mut claims = serde_json::json!({
            "iss": issuer, "aud": "remote", "exp": now() + 300, "sub": "42",
            "email": "Me@Example.com", "email_verified": true, "name": "Me",
            "preferred_username": "me",
        });
        for (k, v) in change.as_object().unwrap() {
            claims[k] = v.clone();
        }
        let answer = serde_json::json!({
            "access_token": "at", "token_type": "Bearer", "id_token": id_token(&claims),
        });
        (200, answer)
    }

    fn error(code: &str) -> (u16, serde_json::Value) {
        (400, serde_json::json!({"error": code}))
    }

    /// Discovers and starts a login at \`provider\`, polling every 5 ms.
    fn begin(provider: &Provider) -> (Discovery, DeviceStart) {
        let discovery = discover(provider).unwrap();
        let mut start = start(provider, &discovery).unwrap();
        start.interval = Duration::from_millis(5);
        (discovery, start)
    }

    fn login(tokens: impl FnOnce(&str) -> Vec<(u16, serde_json::Value)>) -> io::Result<Claims> {
        let (provider, _) = mock(|base| Script {
            tokens: tokens(base),
            ..Script::default()
        });
        let (discovery, start) = begin(&provider);
        wait(&provider, &discovery, &start, &AtomicBool::new(false))
    }

    #[test]
    fn a_login_goes_from_pending_to_the_claims() {
        let (provider, seen) = mock(|base| Script {
            tokens: vec![
                error("authorization_pending"),
                error("authorization_pending"),
                signed_in(base, serde_json::json!({})),
            ],
            ..Script::default()
        });
        let (discovery, start) = begin(&provider);
        assert_eq!(discovery.issuer, provider.issuer);
        assert_eq!(
            discovery.token_endpoint,
            format!("{}/token", provider.issuer)
        );
        assert_eq!(start.user_code, "ABCD-EFGH");
        assert_eq!(
            start.verification_uri,
            format!("{}/activate", provider.issuer)
        );
        assert!(start.verification_uri_complete.is_some());
        assert_eq!(start.expires_in, Duration::from_secs(600));
        assert!(
            !format!("{start:?}").contains("dev-123"),
            "debug hides the code"
        );

        let claims = wait(&provider, &discovery, &start, &AtomicBool::new(false)).unwrap();
        assert_eq!(
            claims,
            Claims {
                issuer: provider.issuer.clone(),
                subject: "42".to_owned(),
                email: Some("me@example.com".to_owned()),
                email_verified: true,
                name: Some("Me".to_owned()),
                preferred_username: Some("me".to_owned()),
            }
        );

        let seen = seen.lock().unwrap();
        let device = &seen.iter().find(|(path, _)| path == "/device").unwrap().1;
        assert_eq!(
            device,
            "client_id=remote&client_secret=s3cret%26%3D&scope=openid%20email%20profile"
        );
        let polls: Vec<_> = seen.iter().filter(|(path, _)| path == "/token").collect();
        assert_eq!(polls.len(), 3);
        assert!(polls[0].1.contains(
            "grant_type=urn%3Aietf%3Aparams%3Aoauth%3Agrant-type%3Adevice_code&device_code=dev-123"
        ));
    }

    #[test]
    fn slow_down_lengthens_the_interval() {
        let (provider, _) = mock(|base| Script {
            tokens: vec![
                error("slow_down"),
                error("slow_down"),
                signed_in(base, serde_json::json!({})),
            ],
            ..Script::default()
        });
        let (discovery, start) = begin(&provider);
        assert_eq!(
            poll(&provider, &discovery, &start.device_code).unwrap(),
            Poll::SlowDown
        );
        let began = Instant::now();
        let step = Duration::from_millis(200);
        let cancel = AtomicBool::new(false);
        wait_with(&provider, &discovery, &start, &cancel, step).unwrap();
        assert!(
            began.elapsed() >= step,
            "the poll after slow_down waits longer"
        );
    }

    #[test]
    fn denied_and_expired_logins_fail() {
        let denied = login(|_| vec![error("authorization_pending"), error("access_denied")]);
        assert_eq!(denied.unwrap_err().kind(), io::ErrorKind::PermissionDenied);
        let expired = login(|_| vec![error("expired_token")]);
        assert_eq!(expired.unwrap_err().kind(), io::ErrorKind::TimedOut);

        let (provider, _) = mock(|_| Script {
            tokens: vec![error("access_denied")],
            ..Script::default()
        });
        let (discovery, start) = begin(&provider);
        let answer = poll(&provider, &discovery, &start.device_code).unwrap();
        assert_eq!(answer, Poll::Denied);

        let other = login(|_| vec![(400, serde_json::json!({"error": "invalid_client"}))]);
        assert!(other.unwrap_err().to_string().contains("invalid_client"));
    }

    #[test]
    fn a_code_that_runs_out_or_a_cancel_stops_the_wait() {
        let (provider, _) = mock(|_| Script {
            tokens: vec![error("authorization_pending")],
            ..Script::default()
        });
        let (discovery, mut start) = begin(&provider);
        start.expires_in = Duration::from_millis(50);
        let cancel = AtomicBool::new(false);
        let error = wait(&provider, &discovery, &start, &cancel).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::TimedOut);

        start.expires_in = Duration::from_secs(600);
        cancel.store(true, Ordering::Relaxed);
        let error = wait(&provider, &discovery, &start, &cancel).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::Interrupted);
    }

    #[test]
    fn id_tokens_from_others_or_expired_are_refused() {
        let wrong_issuer = login(|_| vec![signed_in("https://evil", serde_json::json!({}))]);
        assert!(
            wrong_issuer
                .unwrap_err()
                .to_string()
                .contains("another issuer")
        );
        let wrong_audience =
            login(|base| vec![signed_in(base, serde_json::json!({"aud": "other"}))]);
        assert!(
            wrong_audience
                .unwrap_err()
                .to_string()
                .contains("another client")
        );
        let several = login(|base| {
            vec![signed_in(
                base,
                serde_json::json!({"aud": ["remote", "other"]}),
            )]
        });
        assert!(several.unwrap_err().to_string().contains("another client"));
        let with_azp = login(|base| {
            vec![signed_in(
                base,
                serde_json::json!({"aud": ["remote", "other"], "azp": "remote"}),
            )]
        });
        assert!(with_azp.is_ok());
        let expired = login(|base| vec![signed_in(base, serde_json::json!({"exp": now() - 120}))]);
        assert!(expired.unwrap_err().to_string().contains("expired"));
        let skewed = login(|base| vec![signed_in(base, serde_json::json!({"exp": now() - 30}))]);
        assert!(skewed.is_ok(), "a minute of clock skew is allowed");
        let no_user = login(|base| vec![signed_in(base, serde_json::json!({"sub": ""}))]);
        assert!(no_user.is_err());
        let no_token = login(|_| vec![(200, serde_json::json!({"access_token": "at"}))]);
        assert!(no_token.unwrap_err().to_string().contains("no ID token"));
        assert!(check_id_token("garbage", "https://sso", "remote", 0).is_err());
    }

    #[test]
    fn discovery_checks_the_issuer_and_the_device_endpoint() {
        let (provider, _) = mock(|_| Script {
            discovery: Some(serde_json::json!({
                "issuer": "https://evil.example",
                "device_authorization_endpoint": "https://evil.example/device",
                "token_endpoint": "https://evil.example/token",
            })),
            ..Script::default()
        });
        let error = discover(&provider).unwrap_err();
        assert!(error.to_string().contains("names the issuer"), "{error}");

        let (provider, _) = mock(|base| Script {
            discovery: Some(serde_json::json!({
                "issuer": base,
                "token_endpoint": format!("{base}/token"),
            })),
            ..Script::default()
        });
        let error = discover(&provider).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::Unsupported);
        assert!(error.to_string().contains("device_authorization_endpoint"));

        let (provider, _) = mock(|base| Script {
            discovery: Some(serde_json::json!({
                "issuer": base,
                "device_authorization_endpoint": format!("{base}/device"),
                "token_endpoint": "http://evil.example/token",
            })),
            ..Script::default()
        });
        let error = discover(&provider).unwrap_err();
        assert!(error.to_string().contains("only https"), "{error}");

        let (provider, _) = mock(|base| Script {
            discovery: Some(serde_json::json!({
                "issuer": base,
                "padding": "x".repeat(MAX_RESPONSE as usize),
            })),
            ..Script::default()
        });
        assert!(discover(&provider).is_err(), "large answers are refused");
    }

    #[test]
    fn only_https_or_local_http_is_allowed() {
        for good in [
            "https://sso.example.com",
            "https://sso.example.com:8443/realms/x",
            "http://localhost:8080",
            "http://127.0.0.1:9000/x",
            "http://[::1]:9000",
            "HTTP://LOCALHOST",
        ] {
            assert!(check_url(good).is_ok(), "{good}");
        }
        for bad in [
            "http://example.com",
            "http://127.0.0.2",
            "http://localhost.evil.com",
            "http://evil.com/?localhost",
            "ftp://example.com",
            "javascript:alert(1)",
            "https://",
            "/relative",
            "https://exa mple.com",
        ] {
            assert!(check_url(bad).is_err(), "{bad}");
        }
        let provider = Provider {
            issuer: "http://example.com".to_owned(),
            client_id: "remote".to_owned(),
            client_secret: None,
            scopes: default_scopes(),
        };
        let error = discover(&provider).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
    }

    #[test]
    fn providers_read_with_default_scopes() {
        let provider: Provider =
            serde_json::from_str(r#"{"issuer": "https://sso", "client_id": "remote"}"#).unwrap();
        assert_eq!(provider.scopes, "openid email profile");
        assert_eq!(provider.client_secret, None);
        assert_eq!(provider.scope(), "openid email profile");
        assert_eq!(provider.client_fields(), vec![("client_id", "remote")]);
    }
}
