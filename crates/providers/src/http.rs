use crate::{ProviderKind, Receipt};
use anyhow::{Context, Result, anyhow, ensure};
use reqwest::blocking::{Client, RequestBuilder};
use reqwest::{Method, StatusCode};
use serde_json::Value;
use std::io::Read;
use std::time::Duration;
use url::Url;

pub(super) enum Auth {
    Bearer(String),
    Basic(String, String),
}

pub(super) struct Api {
    pub client: Client,
    pub root: Url,
    pub auth: Auth,
    pub kind: ProviderKind,
    pub write_guard: Option<std::rc::Rc<dyn Fn() -> Result<()>>>,
}

#[derive(Debug)]
pub(super) struct RejectedWrite(StatusCode);
impl std::fmt::Display for RejectedWrite {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "Calendar service rejected the change (HTTP {}). Check permission or refresh the event before retrying.",
            self.0.as_u16()
        )
    }
}
impl std::error::Error for RejectedWrite {}

pub(super) fn client() -> Result<Client> {
    Ok(Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .retry(reqwest::retry::never())
        .connect_timeout(Duration::from_secs(12))
        .timeout(Duration::from_secs(55))
        .user_agent(concat!("SynthesisCalendarSync/", env!("CARGO_PKG_VERSION")))
        .build()?)
}

impl Api {
    pub fn send_mutation(&self, request: RequestBuilder) -> Result<Reply> {
        if let Some(guard) = &self.write_guard {
            guard()?;
        }
        let reply = send(request)?;
        if self.write_guard.is_some()
            && matches!(
                reply.status.as_u16(),
                400 | 401 | 403 | 405 | 412 | 415 | 422 | 429
            )
        {
            return Err(RejectedWrite(reply.status).into());
        }
        Ok(reply)
    }

    pub fn trusted(&self, url: &Url) -> Result<()> {
        ensure!(
            url.username().is_empty() && url.password().is_none() && url.fragment().is_none(),
            "Invalid credential destination"
        );
        if crate::BUILD_MODE.disposable_calendars() {
            ensure!(
                url.scheme() == "http"
                    && url.host_str() == Some("127.0.0.1")
                    && url.origin() == self.root.origin(),
                "Invented calendars require the same literal loopback service"
            );
            return Ok(());
        }
        if url.origin() == self.root.origin() {
            return Ok(());
        }
        ensure!(
            self.root.scheme() == "https",
            "Local test transport requires the same origin"
        );
        let apple = url
            .host_str()
            .unwrap_or("")
            .strip_suffix("-caldav.icloud.com");
        ensure!(
            self.kind == ProviderKind::Icloud
                && url.scheme() == "https"
                && url.port().is_none()
                && apple
                    .and_then(|s| s.strip_prefix('p'))
                    .is_some_and(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit())),
            "Provider returned an unexpected destination"
        );
        Ok(())
    }

    pub fn endpoint(&self, parts: &[&str]) -> Result<Url> {
        let mut url = self.root.clone();
        {
            let mut path = url
                .path_segments_mut()
                .map_err(|_| anyhow!("Invalid provider address"))?;
            path.pop_if_empty();
            for part in parts {
                ensure!(
                    !part.is_empty() && *part != "." && *part != "..",
                    "Invalid provider identifier"
                );
                path.push(part);
            }
        }
        Ok(url)
    }

    pub fn request(&self, method: Method, url: Url) -> Result<RequestBuilder> {
        self.trusted(&url)?;
        let request = self.client.request(method, url);
        Ok(match &self.auth {
            Auth::Bearer(token) => request.bearer_auth(token),
            Auth::Basic(user, password) => request.basic_auth(user, Some(password)),
        })
    }
}

pub(super) struct Reply {
    pub status: StatusCode,
    pub etag: Option<String>,
    pub location: Option<String>,
    pub body: Vec<u8>,
}

pub(super) fn send(request: RequestBuilder) -> Result<Reply> {
    let response = request
        .send()
        .map_err(|e| e.without_url())
        .context("Could not reach the calendar service")?;
    let status = response.status();
    let read_header = |name| {
        response
            .headers()
            .get(name)
            .and_then(|v| v.to_str().ok())
            .map(str::to_owned)
    };
    let etag = read_header(reqwest::header::ETAG);
    let location = read_header(reqwest::header::LOCATION);
    const MAX_PAGE: u64 = 32 * 1024 * 1024;
    let mut body = Vec::new();
    response.take(MAX_PAGE + 1).read_to_end(&mut body)?;
    ensure!(
        body.len() as u64 <= MAX_PAGE,
        "Calendar response too large; preserving the previous snapshot"
    );
    Ok(Reply {
        status,
        etag,
        location,
        body,
    })
}

impl Reply {
    pub fn ok(&self) -> Result<&Self> {
        ensure!(
            self.status.is_success(),
            "Calendar service returned HTTP {}. {}",
            self.status.as_u16(),
            match self.status.as_u16() {
                401 => "Reconnect the account.",
                403 => "Check the calendar permission.",
                409 | 412 => "The target changed. Refresh before trying again.",
                429 | 503 => "Try the sync again after the service recovers.",
                _ => "Refresh the calendar before retrying.",
            }
        );
        Ok(self)
    }

    pub fn json(&self) -> Result<Value> {
        self.ok()?;
        serde_json::from_slice(&self.body).context("The calendar service returned invalid JSON")
    }
}

pub(super) fn field<'a>(value: &'a Value, key: &str) -> Result<&'a str> {
    value
        .get(key)
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .with_context(|| format!("Missing provider field {key}"))
}

pub(super) fn check_receipt(receipt: &Receipt) -> Result<()> {
    ensure!(
        !receipt.id.is_empty()
            && !receipt.etag.is_empty()
            && receipt.etag != "*"
            && !receipt.etag.contains(['\r', '\n']),
        "The mirror is missing a usable version"
    );
    Ok(())
}
