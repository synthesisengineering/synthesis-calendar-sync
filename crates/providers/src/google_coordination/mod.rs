//! The coordination document uses a Google Drive grant separate from every calendar grant.
use anyhow::{Context, Result, bail, ensure};
use reqwest::blocking::{Client, RequestBuilder, Response};
use reqwest::{StatusCode, header};
use serde_json::{Value, json};
use std::{
    cell::RefCell,
    fmt,
    io::Read,
    time::{Duration, Instant},
};
use url::Url;

mod document;
mod grant;
#[cfg(test)]
mod tests;

pub use document::Document;
pub use grant::{reconnect, sign_in};

pub(super) const DRIVE_FILE: &str = "https://www.googleapis.com/auth/drive.file";
/// Time for the device owner to finish the Drive consent prompt in their browser.
pub const SIGN_IN_WINDOW: Duration = Duration::from_secs(15 * 60);
const TITLE: &str = "Synthesis Calendar Sync - Device Coordination";
const DOC_TYPE: &str = "application/vnd.google-apps.document";
const MAX_RESPONSE: u64 = 4 * 1024 * 1024;
const MAX_READ_AGE: Duration = Duration::from_secs(12);
const LIST_QUERY: &str = "trashed = false and 'me' in owners and mimeType = 'application/vnd.google-apps.document' and appProperties has { key='scsCoordinator' and value='v1' }";

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum WriteOutcome {
    Applied,
    Stale,
    /// Google might already have applied the update. Read the document before taking another action.
    Unknown,
}

#[derive(Debug)]
struct RejectedCreate(String);
impl fmt::Display for RejectedCreate {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}
impl std::error::Error for RejectedCreate {}

/// The attempted POST received a definite Google refusal. A lost reply requires discovery instead.
pub fn definite_create_rejection(error: &anyhow::Error) -> bool {
    error.downcast_ref::<RejectedCreate>().is_some()
}

struct Transport {
    client: Client,
    docs: Url,
    drive: Url,
}

impl Transport {
    fn configured() -> Result<Self> {
        let builder = Client::builder()
            .connect_timeout(Duration::from_secs(5))
            .timeout(Duration::from_secs(12))
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .user_agent(concat!("SynthesisCalendarSync/", env!("CARGO_PKG_VERSION")));
        #[cfg(not(feature = "disposable-providers"))]
        {
            static HTTPS: std::sync::OnceLock<Client> = std::sync::OnceLock::new();
            let client = if let Some(shared) = HTTPS.get() {
                shared.clone()
            } else {
                let new = builder.https_only(true).build()?;
                HTTPS.get_or_init(|| new).clone()
            };
            Ok(Self {
                client,
                docs: Url::parse("https://docs.googleapis.com/v1/documents/")?,
                drive: Url::parse("https://www.googleapis.com/drive/v3/")?,
            })
        }
        #[cfg(feature = "disposable-providers")]
        {
            let port: u16 = std::env::var("SCS_DISPOSABLE_PORT")
                .context("This disposable build requires its local test server")?
                .parse()?;
            ensure!(port != 0, "Set a valid test server port");
            let mut headers = header::HeaderMap::new();
            if let Ok(device) = std::env::var("SCS_DISPOSABLE_WORKER") {
                headers.insert("x-fixture-device", device.parse()?);
            }
            let root = Url::parse(&format!("http://127.0.0.1:{port}/"))?;
            Ok(Self {
                client: builder.no_proxy().default_headers(headers).build()?,
                docs: root.join("v1/documents/")?,
                drive: root.join("drive/v3/")?,
            })
        }
    }
}

pub struct Documents {
    transport: Transport,
    access: String,
    verified_home: RefCell<Option<(String, Instant)>>,
    #[cfg(not(feature = "disposable-providers"))]
    vault_id: Option<String>,
}

impl Documents {
    fn new(transport: Transport, access: String) -> Self {
        Self {
            transport,
            access,
            verified_home: RefCell::new(None),
            #[cfg(not(feature = "disposable-providers"))]
            vault_id: None,
        }
    }

    fn send(&self, request: RequestBuilder) -> Result<Response> {
        let response = send(request)?;
        #[cfg(not(feature = "disposable-providers"))]
        if response.status() == StatusCode::UNAUTHORIZED
            && let Some(vault) = &self.vault_id
        {
            grant::invalidate(vault, &self.access)?;
        }
        Ok(response)
    }

    fn value(&self, request: RequestBuilder) -> Result<Value> {
        body(check(self.send(request)?)?)
    }

    /// Refresh only the coordination grant and check its independently verified Google account.
    pub fn open(vault: &str) -> Result<Self> {
        grant::open(vault)
    }

    /// The provider's account-specific permission ID, stable across this user's devices.
    pub fn owner(&self) -> Result<String> {
        let url = self.transport.drive.join("about")?;
        let user = self.value(self.get(url).query(&[("fields", "user(permissionId)")]))?;
        let owner = user
            .pointer("/user/permissionId")
            .and_then(Value::as_str)
            .filter(|s| valid_id(s))
            .context("Google did not identify this coordination account")?;
        Ok(owner.to_owned())
    }

    fn get(&self, url: Url) -> RequestBuilder {
        self.transport
            .client
            .get(url)
            .bearer_auth(&self.access)
            .header(header::CACHE_CONTROL, "no-cache, no-store, max-age=0")
            .header(header::PRAGMA, "no-cache")
    }

    /// Discover only files already visible to this app and owned by the signed-in user.
    fn homes(&self) -> Result<Vec<(String, String)>> {
        let page = self.value(self.get(self.transport.drive.join("files")?).query(&[
            ("q", LIST_QUERY),
            ("spaces", "drive"),
            ("pageSize", "2"),
            (
                "fields",
                "nextPageToken,incompleteSearch,files(id,appProperties)",
            ),
        ]))?;
        ensure!(
            page.get("nextPageToken").is_none()
                && page
                    .get("incompleteSearch")
                    .is_none_or(|flag| flag == false),
            "Google returned an incomplete list of coordination documents. Resolve duplicate groups or retry discovery before syncing."
        );
        let files = page["files"]
            .as_array()
            .context("Google returned an invalid coordination file list")?;
        ensure!(
            files.len() <= 1,
            "Several Calendar Sync coordination documents exist in this account. Resolve the duplicate groups before syncing."
        );
        files
            .iter()
            .map(|file| {
                ensure!(
                    file.pointer("/appProperties/scsCoordinator")
                        .and_then(Value::as_str)
                        == Some("v1"),
                    "Google returned an unmarked coordination document"
                );
                let id = file["id"]
                    .as_str()
                    .filter(|s| valid_id(s))
                    .context("Google returned an invalid coordination document ID")?;
                let setup = file
                    .pointer("/appProperties/scsSetup")
                    .and_then(Value::as_str)
                    .filter(|s| valid_setup(s))
                    .context("Coordination document is missing its setup identity")?;
                Ok((id.to_owned(), setup.to_owned()))
            })
            .collect()
    }

    pub fn verify_home(&self, id: &str) -> Result<()> {
        self.verified_home.take();
        let started = Instant::now();
        ensure!(valid_id(id), "Invalid coordination document ID");
        ensure!(
            self.homes()?.first().is_some_and(|(found, _)| found == id),
            "The paired document is unavailable in this Google account. Check its ownership and access before syncing."
        );
        ensure!(
            started.elapsed() <= MAX_READ_AGE,
            "Google's ownership check expired. Verify the paired document again."
        );
        self.verified_home.replace(Some((id.to_owned(), started)));
        Ok(())
    }

    fn consume_home_check(&self, id: &str) -> Result<()> {
        if self
            .verified_home
            .take()
            .is_some_and(|(found, at)| found == id && at.elapsed() <= MAX_READ_AGE)
        {
            return Ok(());
        }
        self.verify_home(id)?;
        self.verified_home.take();
        Ok(())
    }

    /// Discover an earlier setup attempt without issuing another file creation.
    pub fn recover_create(&self, setup_id: &str) -> Result<String> {
        self.find_setup(setup_id)?.context(
            "The earlier creation has no visible result yet. Retry discovery in the same account.",
        )
    }

    fn find_setup(&self, setup_id: &str) -> Result<Option<String>> {
        ensure!(valid_setup(setup_id), "Invalid coordination setup identity");
        let Some((id, setup)) = self.homes()?.pop() else {
            return Ok(None);
        };
        ensure!(
            setup == setup_id,
            "A Calendar Sync coordination group already exists in this account. Get a pairing code from its enrolled device."
        );
        Ok(Some(id))
    }

    /// Call once for a new setup. A lost reply can be recovered by its setup ID.
    pub fn create(&self, setup_id: &str) -> Result<String> {
        self.create_with_intent(setup_id, || Ok(()))
    }

    /// Persist a local intent after discovery and immediately before the outbound creation.
    pub fn create_with_intent(
        &self,
        setup_id: &str,
        before_create: impl FnOnce() -> Result<()>,
    ) -> Result<String> {
        if let Some(id) = self.find_setup(setup_id)? {
            return Ok(id);
        }
        // Creating the native document and marking it are a single Drive write.
        let create = self
            .transport
            .client
            .post(self.transport.drive.join("files")?)
            .bearer_auth(&self.access)
            .query(&[("fields", "id")])
            .json(&json!({
                "name":TITLE, "mimeType": DOC_TYPE,
                "appProperties":{"scsCoordinator":"v1","scsSetup":setup_id}
            }));
        let unknown = "Google may have created the coordination document. Resume this same setup to discover its result.";
        before_create()?;
        let reply = self.send(create).context(unknown)?;
        if matches!(
            reply.status().as_u16(),
            400 | 401 | 403 | 404 | 405 | 412 | 413 | 415 | 422 | 429
        ) {
            let rejection = check(reply).expect_err("A 4xx response is a rejection");
            return Err(RejectedCreate(rejection.to_string()).into());
        }
        if reply.status().is_server_error() || reply.status() == StatusCode::REQUEST_TIMEOUT {
            bail!(unknown);
        }
        let reply = check(reply)?;
        let created = body(reply).context(unknown)?;
        let id = created["id"]
            .as_str()
            .filter(|s| valid_id(s))
            .context(unknown)?;
        Ok(id.to_owned())
    }
}

fn valid_id(s: &str) -> bool {
    (1..=256).contains(&s.len())
        && s.bytes()
            .all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_')
}

fn valid_setup(s: &str) -> bool {
    (16..=96).contains(&s.len()) && valid_id(s)
}

fn send(request: RequestBuilder) -> Result<Response> {
    request
        .send()
        .map_err(|e| e.without_url())
        .context("Could not reach the Google coordination service")
}

fn body(reply: Response) -> Result<Value> {
    let mut data = Vec::new();
    reply
        .take(MAX_RESPONSE + 1)
        .read_to_end(&mut data)
        .context("Could not read the Google response")?;
    ensure!(
        data.len() as u64 <= MAX_RESPONSE,
        "Google coordination response exceeded its size limit"
    );
    serde_json::from_slice(&data).context("Google returned an invalid coordination response")
}

#[cfg(any(test, not(feature = "disposable-providers")))]
fn value(request: RequestBuilder) -> Result<Value> {
    body(check(send(request)?)?)
}

fn check(reply: Response) -> Result<Response> {
    if reply.status().is_success() {
        return Ok(reply);
    }
    let status = reply.status().as_u16();
    let wait = reply
        .headers()
        .get(header::RETRY_AFTER)
        .and_then(|h| h.to_str().ok())
        .and_then(|s| s.parse::<u32>().ok());
    match status {
        401 => bail!("Google coordination sign-in expired. Reconnect the same Google account."),
        403 => bail!(
            "Google refused coordination access. Check access to this app's file and the Drive and Docs APIs. If Google is limiting requests, wait before retrying."
        ),
        404 | 410 => bail!(
            "The paired coordination document is unavailable. Check the signed-in account and restore access to the original file."
        ),
        429 | 503 => {
            if let Some(seconds) = wait {
                bail!(
                    "Google paused coordination requests. Wait at least {seconds} seconds before trying again."
                )
            } else {
                bail!(
                    "Google paused coordination requests. Wait for the service's quota or availability to recover before trying again."
                )
            }
        }
        _ => bail!(
            "Google refused the coordination request (HTTP {status}). Refresh the document and check Google account access."
        ),
    }
}
