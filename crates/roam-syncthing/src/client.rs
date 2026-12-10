//! The blocking HTTP layer: one request, one JSON answer, clear errors.

use crate::error::{Error, Result};
use serde_json::Value;
use std::time::Duration;

/// Timeout of ordinary calls. Config writes can wait on folder restarts.
pub(crate) const DEFAULT_TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Method {
    Get,
    Post,
    Put,
    Patch,
    Delete,
}

impl Method {
    pub(crate) fn name(self) -> &'static str {
        match self {
            Method::Get => "GET",
            Method::Post => "POST",
            Method::Put => "PUT",
            Method::Patch => "PATCH",
            Method::Delete => "DELETE",
        }
    }
}

pub(crate) struct Reply {
    pub status: u16,
    pub text: String,
}

pub(crate) struct Client {
    agent: ureq::Agent,
    pub(crate) base: String,
    key: String,
}

impl Client {
    pub(crate) fn new(base: String, key: String) -> Client {
        let agent: ureq::Agent = ureq::Agent::config_builder()
            // Statuses are handled here, with Syncthing's own message.
            .http_status_as_error(false)
            // Never send localhost calls through a proxy from the environment.
            .proxy(None)
            .build()
            .into();
        Client { agent, base, key }
    }

    /// Send one request. Any status comes back as a `Reply`, except 401 and
    /// 403, which always mean a bad key.
    pub(crate) fn send(
        &self,
        method: Method,
        path: &str,
        query: &[(&str, &str)],
        body: Option<&Value>,
        timeout: Duration,
    ) -> Result<Reply> {
        let mut url = format!("{}{}", self.base, path);
        for (i, (key, value)) in query.iter().enumerate() {
            url.push(if i == 0 { '?' } else { '&' });
            url.push_str(&encode(key));
            url.push('=');
            url.push_str(&encode(value));
        }
        let result = match method {
            Method::Get | Method::Delete => {
                let request = if method == Method::Get {
                    self.agent.get(&url)
                } else {
                    self.agent.delete(&url)
                };
                request
                    .header("X-API-Key", &self.key)
                    .config()
                    .timeout_global(Some(timeout))
                    .build()
                    .call()
            }
            Method::Post | Method::Put | Method::Patch => {
                let request = match method {
                    Method::Post => self.agent.post(&url),
                    Method::Put => self.agent.put(&url),
                    _ => self.agent.patch(&url),
                };
                let request = request
                    .header("X-API-Key", &self.key)
                    .config()
                    .timeout_global(Some(timeout))
                    .build();
                match body {
                    Some(json) => request
                        .header("Content-Type", "application/json")
                        .send(json.to_string()),
                    None => request.send_empty(),
                }
            }
        };
        let transport_error = |e: ureq::Error| match e {
            ureq::Error::Timeout(_) => Error::Timeout {
                method: method.name(),
                path: path.to_string(),
                seconds: timeout.as_secs(),
            },
            ureq::Error::Io(io) if io.kind() == std::io::ErrorKind::TimedOut => Error::Timeout {
                method: method.name(),
                path: path.to_string(),
                seconds: timeout.as_secs(),
            },
            other => Error::NotRunning {
                url: self.base.clone(),
                detail: other.to_string(),
            },
        };
        let mut response = result.map_err(transport_error)?;
        let status = response.status().as_u16();
        let text = response
            .body_mut()
            .with_config()
            .limit(256 * 1024 * 1024)
            .read_to_string()
            .map_err(transport_error)?;
        if status == 401 || status == 403 {
            return Err(Error::Unauthorized {
                url: self.base.clone(),
                status,
            });
        }
        Ok(Reply { status, text })
    }

    pub(crate) fn api_error(method: Method, path: &str, reply: &Reply) -> Error {
        // Syncthing answers errors as plain text or as {"error": "..."}.
        let message = serde_json::from_str::<Value>(&reply.text)
            .ok()
            .and_then(|v| v.get("error").and_then(Value::as_str).map(str::to_string))
            .unwrap_or_else(|| reply.text.trim().to_string());
        Error::Api {
            method: method.name(),
            path: path.to_string(),
            status: reply.status,
            message,
        }
    }

    fn parse(path: &str, text: &str) -> Result<Value> {
        serde_json::from_str(text).map_err(|e| Error::protocol(path, format!("invalid JSON: {e}")))
    }

    /// GET a JSON document.
    pub(crate) fn get(&self, path: &str, query: &[(&str, &str)]) -> Result<Value> {
        self.get_with_timeout(path, query, DEFAULT_TIMEOUT)
    }

    pub(crate) fn get_with_timeout(
        &self,
        path: &str,
        query: &[(&str, &str)],
        timeout: Duration,
    ) -> Result<Value> {
        let reply = self.send(Method::Get, path, query, None, timeout)?;
        if !(200..300).contains(&reply.status) {
            return Err(Self::api_error(Method::Get, path, &reply));
        }
        Self::parse(path, &reply.text)
    }

    /// GET a JSON document; a 404 is `None`.
    pub(crate) fn get_opt(&self, path: &str, query: &[(&str, &str)]) -> Result<Option<Value>> {
        let reply = self.send(Method::Get, path, query, None, DEFAULT_TIMEOUT)?;
        match reply.status {
            404 => Ok(None),
            200..300 => Self::parse(path, &reply.text).map(Some),
            _ => Err(Self::api_error(Method::Get, path, &reply)),
        }
    }

    /// A call made for its effect. Returns the status, which is 2xx, or 404
    /// when `allow_missing` is set.
    pub(crate) fn write(
        &self,
        method: Method,
        path: &str,
        query: &[(&str, &str)],
        body: Option<&Value>,
        allow_missing: bool,
    ) -> Result<u16> {
        let reply = self.send(method, path, query, body, DEFAULT_TIMEOUT)?;
        match reply.status {
            200..300 => Ok(reply.status),
            404 if allow_missing => Ok(404),
            _ => Err(Self::api_error(method, path, &reply)),
        }
    }
}

/// Percent-encode a query value or a path segment.
pub(crate) fn encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for byte in s.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            out.push(char::from(byte));
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}
