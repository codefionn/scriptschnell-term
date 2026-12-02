//! A small client for the Kubernetes API: the requests the operator makes,
//! over HTTPS with the service account's token and CA, or over plain HTTP to
//! `kubectl proxy`. Blocking, like the rest of the crate.

use std::io::{self, BufRead, BufReader};
use std::path::PathBuf;
use std::time::Duration;

use serde_json::Value;

/// The service account's files inside a pod.
const ACCOUNT_DIR: &str = "/var/run/secrets/kubernetes.io/serviceaccount";
/// Who the API server records as the owner of applied fields.
pub const FIELD_MANAGER: &str = "scriptschnell-term-operator";

/// An API server and how to authenticate to it.
pub struct Kube {
    agent: ureq::Agent,
    base: String,
    /// Read for every request: projected tokens are rotated while the pod runs.
    token: Option<PathBuf>,
}

/// A status code and the JSON body, `Null` when the body was not JSON.
#[derive(Debug)]
pub struct Reply {
    pub status: u16,
    pub body: Value,
}

impl Reply {
    pub fn ok(&self) -> bool {
        (200..300).contains(&self.status)
    }

    /// The reply as an error naming `what`, with the API server's message.
    pub fn error(&self, what: &str) -> io::Error {
        let message = self.body["message"].as_str().unwrap_or("no message");
        io::Error::other(format!("{what}: HTTP {}: {message}", self.status))
    }
}

/// How a watch ended.
#[derive(Debug, PartialEq, Eq)]
pub enum WatchEnd {
    /// The server closed it, usually after its timeout. Watch again from
    /// this resource version.
    Done(String),
    /// The resource version is too old (410 Gone): list again.
    Expired,
}

impl Kube {
    /// The cluster's API server, seen from inside a pod.
    pub fn in_cluster() -> io::Result<Self> {
        let host = std::env::var("KUBERNETES_SERVICE_HOST").map_err(|_| {
            io::Error::other(
                "not in a Kubernetes pod (KUBERNETES_SERVICE_HOST is unset); pass --api-server",
            )
        })?;
        let port = std::env::var("KUBERNETES_SERVICE_PORT").unwrap_or_else(|_| "443".into());
        let host = if host.contains(':') {
            format!("[{host}]")
        } else {
            host
        };
        let dir = PathBuf::from(ACCOUNT_DIR);
        let ca = std::fs::read(dir.join("ca.crt"))?;
        Self::new(
            &format!("https://{host}:{port}"),
            Some(dir.join("token")),
            Some(&ca),
        )
    }

    /// `base` with the token in `token` and the CA certificates in `ca_pem`,
    /// else the platform's.
    pub fn new(base: &str, token: Option<PathBuf>, ca_pem: Option<&[u8]>) -> io::Result<Self> {
        let mut config = ureq::Agent::config_builder()
            .http_status_as_error(false)
            .timeout_connect(Some(Duration::from_secs(10)));
        if let Some(pem) = ca_pem {
            let certs: Vec<_> = ureq::tls::parse_pem(pem)
                .filter_map(|item| match item {
                    Ok(ureq::tls::PemItem::Certificate(cert)) => Some(cert),
                    _ => None,
                })
                .collect();
            if certs.is_empty() {
                return Err(io::Error::other("the CA file holds no PEM certificate"));
            }
            config = config.tls_config(
                ureq::tls::TlsConfig::builder()
                    .root_certs(ureq::tls::RootCerts::new_with_certs(&certs))
                    .build(),
            );
        }
        Ok(Self {
            agent: config.build().new_agent(),
            base: base.trim_end_matches('/').to_owned(),
            token,
        })
    }

    fn authorization(&self) -> io::Result<Option<String>> {
        let Some(path) = &self.token else {
            return Ok(None);
        };
        let token = std::fs::read_to_string(path)?;
        Ok(Some(format!("Bearer {}", token.trim())))
    }

    fn url(&self, path: &str) -> String {
        format!("{}{path}", self.base)
    }

    fn reply(response: ureq::http::Response<ureq::Body>) -> io::Result<Reply> {
        let status = response.status().as_u16();
        let text = response
            .into_body()
            .read_to_string()
            .map_err(io::Error::other)?;
        let body = serde_json::from_str(&text).unwrap_or(Value::Null);
        Ok(Reply { status, body })
    }

    pub fn get(&self, path: &str) -> io::Result<Reply> {
        let mut request = self
            .agent
            .get(self.url(path))
            .header("Accept", "application/json");
        if let Some(auth) = self.authorization()? {
            request = request.header("Authorization", auth);
        }
        Self::reply(request.call().map_err(io::Error::other)?)
    }

    fn send(
        &self,
        method: &str,
        path: &str,
        content_type: &str,
        body: &Value,
    ) -> io::Result<Reply> {
        let url = self.url(path);
        let mut request = match method {
            "POST" => self.agent.post(url),
            "PATCH" => self.agent.patch(url),
            _ => return Err(io::Error::other(format!("no {method} requests"))),
        }
        .header("Accept", "application/json")
        .content_type(content_type);
        if let Some(auth) = self.authorization()? {
            request = request.header("Authorization", auth);
        }
        let text = serde_json::to_string(body).map_err(io::Error::other)?;
        Self::reply(request.send(text).map_err(io::Error::other)?)
    }

    /// Creates the object in `body` in the collection at `path`.
    pub fn create(&self, path: &str, body: &Value) -> io::Result<Reply> {
        self.send("POST", path, "application/json", body)
    }

    /// Server-side apply: the object at `path` gets the fields of `body`,
    /// which this operator then owns. Returns the object as stored.
    pub fn apply(&self, path: &str, body: &Value) -> io::Result<Value> {
        let path = format!("{path}?fieldManager={FIELD_MANAGER}&force=true");
        let reply = self.send("PATCH", &path, "application/apply-patch+yaml", body)?;
        if !reply.ok() {
            return Err(reply.error(&format!(
                "apply {}",
                body["kind"].as_str().unwrap_or("object")
            )));
        }
        Ok(reply.body)
    }

    /// A JSON merge patch, as for a status.
    pub fn merge_patch(&self, path: &str, body: &Value) -> io::Result<Reply> {
        self.send("PATCH", path, "application/merge-patch+json", body)
    }

    /// Watches the collection at `path` from `version` for up to `timeout`,
    /// calling `each` with every event's type and object.
    pub fn watch(
        &self,
        path: &str,
        version: &str,
        timeout: Duration,
        mut each: impl FnMut(&str, &Value),
    ) -> io::Result<WatchEnd> {
        let separator = if path.contains('?') { '&' } else { '?' };
        let url = self.url(&format!(
            "{path}{separator}watch=1&allowWatchBookmarks=true&resourceVersion={version}&timeoutSeconds={}",
            timeout.as_secs().max(1)
        ));
        let mut request = self.agent.get(url).header("Accept", "application/json");
        if let Some(auth) = self.authorization()? {
            request = request.header("Authorization", auth);
        }
        let response = request.call().map_err(io::Error::other)?;
        let status = response.status().as_u16();
        if status == 410 {
            return Ok(WatchEnd::Expired);
        }
        if !(200..300).contains(&status) {
            return Err(Self::reply(response)?.error("watch"));
        }
        let mut version = version.to_owned();
        let reader = BufReader::new(response.into_body().into_reader());
        for line in reader.lines() {
            let line = line?;
            if line.trim().is_empty() {
                continue;
            }
            let Ok(event) = serde_json::from_str::<Value>(&line) else {
                continue;
            };
            let kind = event["type"].as_str().unwrap_or_default();
            let object = &event["object"];
            if kind == "ERROR" {
                if object["code"].as_u64() == Some(410) {
                    return Ok(WatchEnd::Expired);
                }
                return Err(io::Error::other(format!(
                    "watch: {}",
                    object["message"].as_str().unwrap_or("error event")
                )));
            }
            if let Some(seen) = object["metadata"]["resourceVersion"].as_str() {
                version = seen.to_owned();
            }
            if kind != "BOOKMARK" {
                each(kind, object);
            }
        }
        Ok(WatchEnd::Done(version))
    }
}
