#[path = "guest_directory.rs"]
pub mod guest_directory;
use crate::http::{Api, Auth, client, send};
use crate::vault::Vault;
use crate::{Account, Provider, ProviderKind};
use anyhow::{Context, Result, bail, ensure};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use rand::RngCore;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::VecDeque;
use std::io::{ErrorKind, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::thread::sleep;
use std::time::{Duration, Instant};
use url::Url;

#[derive(Serialize, Deserialize)]
enum Credentials {
    OAuth {
        client_id: String,
        client_secret: Option<String>,
        refresh: String,
        // Only the OS vault holds the verified principal and the scopes of this grant.
        #[serde(default)]
        binding: Option<Binding>,
    },
    Apple {
        user: String,
        password: String,
    },
}

#[derive(Serialize, Deserialize, Clone)]
struct Binding {
    id: String,
    reading_only: bool,
    readers: bool,
}

pub(super) fn calendar_vault(account: &Account) -> Result<Vault> {
    ensure!(
        !account.id.trim().is_empty(),
        "Provide a local account identifier"
    );
    Ok(Vault {
        service: if crate::STORE_EDITION {
            "org.synthesiswork.SynthesisCalendar.mac.accounts"
        } else {
            "org.synthesiswork.calendar-sync"
        },
        id: format!(
            "{:x}",
            Sha256::digest(format!("{:?}:{}", account.provider, account.id))
        ),
    })
}

fn load(account: &Account) -> Result<Credentials> {
    calendar_vault(account)?
        .read()?
        .context("This account has not been connected on this device")
}

pub(super) fn owner_principal(account: &Account) -> Result<String> {
    crate::require_calendar_credentials()?;
    let Credentials::OAuth {
        binding: Some(binding),
        ..
    } = load(account)?
    else {
        bail!("Reconnect to verify the original calendar account.")
    };
    ensure!(
        !binding.reading_only && !binding.id.trim().is_empty(),
        "This account is read only."
    );
    Ok(binding.id)
}

fn save(account: &Account, credentials: &Credentials) -> Result<()> {
    calendar_vault(account)?.save(credentials)
}

pub fn disconnect(account: &Account) -> Result<()> {
    crate::require_calendar_credentials()?;
    calendar_vault(account)?.remove()
}

struct Service<'a> {
    authorize: &'a str,
    token: &'a str,
    scope: &'static str,
    root: &'a str,
}

fn service(kind: ProviderKind) -> Result<Service<'static>> {
    Ok(match kind {
        ProviderKind::Google => Service {
            authorize: "https://accounts.google.com/o/oauth2/v2/auth",
            token: "https://oauth2.googleapis.com/token",
            scope: "https://www.googleapis.com/auth/calendar.events https://www.googleapis.com/auth/calendar.calendarlist.readonly https://www.googleapis.com/auth/calendar.acls.readonly",
            root: "https://www.googleapis.com/calendar/v3/",
        },
        ProviderKind::Outlook => Service {
            authorize: "https://login.microsoftonline.com/common/oauth2/v2.0/authorize",
            token: "https://login.microsoftonline.com/common/oauth2/v2.0/token",
            scope: "offline_access User.Read Calendars.ReadWrite Calendars.ReadWrite.Shared",
            root: "https://graph.microsoft.com/v1.0/",
        },
        ProviderKind::Icloud => bail!("Use an Apple ID and an app-specific password for iCloud"),
    })
}

fn calendar_grant(kind: ProviderKind, observing: bool) -> Result<Service<'static>> {
    let mut provider = service(kind)?;
    if observing {
        provider.scope = match kind {
            ProviderKind::Google => {
                "https://www.googleapis.com/auth/calendar.events.readonly https://www.googleapis.com/auth/calendar.calendarlist.readonly https://www.googleapis.com/auth/calendar.acls.readonly"
            }
            ProviderKind::Outlook => {
                "offline_access User.Read Calendars.Read Calendars.Read.Shared"
            }
            ProviderKind::Icloud => unreachable!("service rejects iCloud OAuth"),
        };
    }
    Ok(provider)
}

fn random() -> String {
    let mut bytes = [0; 40];
    rand::rngs::OsRng.fill_bytes(&mut bytes);
    URL_SAFE_NO_PAD.encode(bytes)
}

// The browser can connect speculatively, then return the grant on a different
// connection. No one socket owns the sign-in deadline.
const MAX_PENDING: usize = 8;
const REQUEST_LIMIT: usize = 8192;

struct BrowserConnection {
    stream: TcpStream,
    request: Vec<u8>,
    expires: Instant,
}

fn callback(
    request: &str,
    stream: &mut TcpStream,
    state: &str,
    redirect: &Url,
) -> Result<Option<String>> {
    let mut parts = request.split_whitespace();
    if parts.next() != Some("GET") {
        return Ok(None);
    }
    let Some(path) = parts.next() else {
        return Ok(None);
    };
    if !path.starts_with("/?") || !matches!(parts.next(), Some("HTTP/1.0" | "HTTP/1.1")) {
        return Ok(None);
    }
    let Ok(url) = redirect.join(path) else {
        return Ok(None);
    };
    let param = |key: &str| {
        let mut fields = url.query_pairs().filter(|(k, _)| k == key);
        let value = fields.next()?.1.into_owned();
        fields.next().is_none().then_some(value)
    };
    if param("state").as_deref() != Some(state) {
        return Ok(None);
    }
    let code =
        param("code").filter(|v| !v.is_empty() && !url.query_pairs().any(|(k, _)| k == "error"));
    let message = if code.is_some() {
        "You may close this tab and return to Calendar Sync."
    } else {
        "Sign-in was cancelled. Return to Calendar Sync."
    };
    // A browser closing its tab cannot invalidate an already received grant.
    let _ = write!(
        stream,
        "HTTP/1.1 200 OK\r\nContent-Type: text/plain; charset=utf-8\r\nCache-Control: no-store\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{}",
        message.len(),
        message
    );
    ensure!(
        code.is_some(),
        "The provider did not authorize this account"
    );
    Ok(code)
}

fn wait_for_return(
    listener: TcpListener,
    state: &str,
    redirect: &Url,
    deadline: Instant,
) -> Result<String> {
    listener.set_nonblocking(true)?;
    let mut pending = VecDeque::with_capacity(MAX_PENDING);
    while Instant::now() < deadline {
        // Bound the work per iteration so existing clients and expiry always run.
        for _ in 0..MAX_PENDING {
            match listener.accept() {
                Ok((stream, _)) => {
                    if stream.set_nonblocking(true).is_err() {
                        continue;
                    }
                    if pending.len() == MAX_PENDING {
                        pending.pop_front();
                    }
                    pending.push_back(BrowserConnection {
                        stream,
                        request: Vec::new(),
                        expires: Instant::now() + Duration::from_secs(3),
                    });
                }
                Err(e) if e.kind() == ErrorKind::WouldBlock => break,
                Err(e)
                    if matches!(
                        e.kind(),
                        ErrorKind::Interrupted | ErrorKind::ConnectionAborted
                    ) =>
                {
                    continue;
                }
                Err(e) => return Err(e.into()),
            }
        }
        for _ in 0..pending.len() {
            let Some(mut peer) = pending.pop_front() else {
                break;
            };
            if Instant::now() >= peer.expires {
                continue;
            }
            let mut buf = [0; REQUEST_LIMIT];
            match peer
                .stream
                .read(&mut buf[..REQUEST_LIMIT - peer.request.len()])
            {
                Ok(0) => continue,
                Ok(n) => peer.request.extend_from_slice(&buf[..n]),
                Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::Interrupted) => {
                    pending.push_back(peer);
                    continue;
                }
                Err(_) => continue,
            }
            let Some(end) = peer.request.iter().position(|b| *b == b'\n') else {
                if peer.request.len() < REQUEST_LIMIT {
                    pending.push_back(peer);
                }
                continue;
            };
            let Ok(line) = std::str::from_utf8(&peer.request[..end]) else {
                continue;
            };
            if let Some(code) = callback(line, &mut peer.stream, state, redirect)? {
                return Ok(code);
            }
            let _ = peer.stream.write_all(
                b"HTTP/1.1 400 Bad Request\r\nConnection: close\r\nContent-Length: 0\r\n\r\n",
            );
        }
        sleep(Duration::from_millis(25));
    }
    bail!("Timed out waiting for browser authorization. Start a new sign-in in Calendar Sync.")
}

/// Launch the OS browser in the callback. Never collect an identity password in the app.
pub fn connect_oauth(
    account: &Account,
    client_id: &str,
    google_client_secret: Option<&str>,
    verify_readers: bool,
    observing: bool,
    open_browser: impl FnOnce(&str) -> Result<()>,
) -> Result<()> {
    crate::require_calendar_credentials()?;
    let requested = if verify_readers {
        ensure!(
            account.provider == ProviderKind::Outlook,
            "Individual reader verification is for Microsoft work or school accounts"
        );
        work_directory(observing)
    } else {
        calendar_grant(account.provider, observing)?
    };
    let existing = calendar_vault(account)?.read()?;
    authorize_bound(
        account,
        existing.as_ref(),
        &requested,
        client_id,
        google_client_secret,
        open_browser,
    )
    .map(drop)
}

/// New connections in the desktop always begin with viewing, even after setup.
pub fn connect_viewer(
    account: &Account,
    client_id: &str,
    google_client_secret: Option<&str>,
    verify_readers: bool,
    launch: impl FnOnce(&str) -> Result<()>,
) -> Result<String> {
    crate::require_calendar_credentials()?;
    ensure!(
        calendar_vault(account)?.read::<Credentials>()?.is_none(),
        "A saved credential already uses this name. Reconnect the existing account or choose another name."
    );
    let requested = if verify_readers {
        ensure!(
            account.provider == ProviderKind::Outlook,
            "Reader verification requires Microsoft work or school sign-in"
        );
        work_directory(true)
    } else {
        calendar_grant(account.provider, true)?
    };
    authorize_bound(
        account,
        None,
        &requested,
        client_id,
        google_client_secret,
        launch,
    )
}

/// Use only previously authorized scopes. An expired token can be recovered
/// without trusting the alias or asking the invalid token for its identity.
pub fn reconnect_calendar<G>(
    account: &Account,
    observing: bool,
    launch: impl FnOnce(&str) -> Result<()>,
    verify_before_save: impl FnOnce() -> Result<G>,
) -> Result<String> {
    crate::require_calendar_credentials()?;
    let saved = load(account)?;
    let Credentials::OAuth {
        client_id,
        client_secret,
        binding,
        ..
    } = &saved
    else {
        bail!(
            "Check iCloud in Internet Accounts or replace the app-specific password in your Apple Account."
        );
    };
    let service = recovery_grant(account.provider, binding.as_ref(), observing)?;
    authorize_and_commit(
        account,
        Some(&saved),
        &service,
        client_id,
        client_secret.as_deref(),
        launch,
        verify_before_save,
    )
}

fn recovery_grant(
    kind: ProviderKind,
    prior: Option<&Binding>,
    observing: bool,
) -> Result<Service<'static>> {
    let reading_only = observing || prior.is_none_or(|b| b.reading_only);
    if prior.is_some_and(|b| b.readers) {
        ensure!(kind == ProviderKind::Outlook, "Unrecognized permission set");
        Ok(work_directory(reading_only))
    } else {
        calendar_grant(kind, reading_only)
    }
}

fn check_principal(expected: Option<&str>, selected: &str) -> Result<()> {
    ensure!(
        !selected.trim().is_empty() && expected.is_none_or(|id| selected == id),
        "The browser authorized a different account. Your saved connection was kept"
    );
    Ok(())
}

fn authorize_bound(
    account: &Account,
    prior: Option<&Credentials>,
    requested: &Service<'_>,
    client_id: &str,
    secret: Option<&str>,
    launch: impl FnOnce(&str) -> Result<()>,
) -> Result<String> {
    authorize_and_commit(account, prior, requested, client_id, secret, launch, || {
        Ok(())
    })
}

fn authorize_and_commit<G>(
    account: &Account,
    prior: Option<&Credentials>,
    requested: &Service<'_>,
    client_id: &str,
    secret: Option<&str>,
    launch: impl FnOnce(&str) -> Result<()>,
    verify_before_save: impl FnOnce() -> Result<G>,
) -> Result<String> {
    let expected = match prior {
        Some(Credentials::OAuth {binding: Some(b), ..}) => Some(b.id.clone()),
        Some(previous) => Some(identity(&from_credentials(account, previous, false)
            .context("The previous account identity cannot be verified. No new account was connected.")?.api)?),
        None => None,
    };
    let (mut authorized, access) = grant(account.provider, requested, client_id, secret, launch)?;
    let api = Api {
        write_guard: None,
        client: client()?,
        root: Url::parse(requested.root)?,
        kind: account.provider,
        auth: Auth::Bearer(access.context("The provider did not return an access token")?),
    };
    let (id, label) = if account.provider == ProviderKind::Outlook {
        let mut url = api.endpoint(&["me"])?;
        url.query_pairs_mut()
            .append_pair("$select", "id,mail,userPrincipalName");
        let body = send(api.request(reqwest::Method::GET, url)?)?.json()?;
        let id = crate::http::field(&body, "id")?.to_owned();
        let label = ["mail", "userPrincipalName"]
            .iter()
            .find_map(|k| body[*k].as_str().filter(|s| !s.is_empty()))
            .context("Microsoft did not return a signed-in account name")?
            .to_owned();
        (id, label)
    } else {
        let id = identity(&api)?;
        (id.clone(), id)
    };
    check_principal(expected.as_deref(), &id)?;
    let Credentials::OAuth { binding, .. } = &mut authorized else {
        bail!("Expected browser authorization")
    };
    let scopes = requested.scope.split_ascii_whitespace().collect::<Vec<_>>();
    *binding = Some(Binding {
        id,
        reading_only: !scopes
            .iter()
            .any(|s| *s == "Calendars.ReadWrite" || s.ends_with("/calendar.events")),
        readers: scopes.contains(&"User.ReadBasic.All"),
    });
    let _guard = verify_before_save()?;
    save(account, &authorized)?;
    Ok(label)
}

pub fn authorize_readers(
    account: &Account,
    observing: bool,
    open_browser: impl FnOnce(&str) -> Result<()>,
) -> Result<()> {
    crate::require_calendar_credentials()?;
    ensure!(
        account.provider == ProviderKind::Outlook,
        "Individual reader verification is for Microsoft work or school accounts"
    );
    let existing = load(account)?;
    let Credentials::OAuth { client_id, .. } = &existing else {
        bail!("The saved account does not use Microsoft sign-in")
    };
    // Directory consent alone must never promote a read grant to write access.
    let write_granted =
        matches!(&existing, Credentials::OAuth{binding: Some(b), ..} if !b.reading_only);
    authorize_bound(
        account,
        Some(&existing),
        &work_directory(observing || !write_granted),
        client_id,
        None,
        open_browser,
    )
    .map(drop)
}

fn work_directory(observing: bool) -> Service<'static> {
    Service {
        authorize: "https://login.microsoftonline.com/organizations/oauth2/v2.0/authorize",
        token: "https://login.microsoftonline.com/organizations/oauth2/v2.0/token",
        scope: if observing {
            "offline_access User.Read Calendars.Read Calendars.Read.Shared User.ReadBasic.All"
        } else {
            "offline_access User.Read Calendars.ReadWrite Calendars.ReadWrite.Shared User.ReadBasic.All"
        },
        root: "https://graph.microsoft.com/v1.0/",
    }
}

pub(super) fn identity(api: &Api) -> Result<String> {
    if api.kind == ProviderKind::Google {
        let url = api.endpoint(&["users", "me", "calendarList", "primary"])?;
        return Ok(crate::http::field(
            &send(api.request(reqwest::Method::GET, url)?)?.json()?,
            "id",
        )?
        .to_owned());
    }
    let mut url = api.endpoint(&["me"])?;
    url.query_pairs_mut().append_pair("$select", "id");
    Ok(crate::http::field(
        &send(api.request(reqwest::Method::GET, url)?)?.json()?,
        "id",
    )?
    .to_owned())
}

/// Upgrade an existing OAuth connection only after both grants identify the same account.
pub fn authorize_writes(account: &Account, launch: impl FnOnce(&str) -> Result<()>) -> Result<()> {
    crate::require_calendar_credentials()?;
    let existing = load(account)?;
    let Credentials::OAuth {
        client_id,
        client_secret,
        ..
    } = &existing
    else {
        bail!("iCloud uses the permissions on its connected CalDAV account")
    };
    let readers = matches!(&existing, Credentials::OAuth{binding: Some(b), ..} if b.readers);
    let service = if readers {
        work_directory(false)
    } else {
        calendar_grant(account.provider, false)?
    };
    authorize_bound(
        account,
        Some(&existing),
        &service,
        client_id,
        client_secret.as_deref(),
        launch,
    )
    .map(drop)
}

#[cfg(test)]
fn verify_identity(old: &Api, new_id: &str) -> Result<()> {
    check_principal(Some(&identity(old)?), new_id)
}

fn scopes_granted(tokens: &serde_json::Value, expected: &str) -> bool {
    let granted = tokens["scope"].as_str().unwrap_or("");
    expected
        .split_ascii_whitespace()
        .filter(|s| *s != "offline_access")
        .all(|wanted| {
            granted.split_ascii_whitespace().any(|s| {
                s.strip_prefix("https://graph.microsoft.com/")
                    .unwrap_or(s)
                    .eq_ignore_ascii_case(wanted)
            })
        })
}

pub(super) struct BrowserCode {
    pub code: String,
    pub redirect: Url,
    pub verifier: String,
}

fn browser_window(scope: &str) -> Duration {
    if scope == crate::google_coordination::DRIVE_FILE {
        crate::google_coordination::SIGN_IN_WINDOW
    } else {
        Duration::from_secs(240)
    }
}

pub(super) fn browser_code(
    kind: ProviderKind,
    authorize: &str,
    scope: &str,
    client_id: &str,
    open_browser: impl FnOnce(&str) -> Result<()>,
) -> Result<BrowserCode> {
    ensure!(
        !client_id.trim().is_empty(),
        "An OAuth application client ID is required"
    );
    let listener = TcpListener::bind(("127.0.0.1", 0))?;
    let host = if kind == ProviderKind::Outlook {
        "localhost"
    } else {
        "127.0.0.1"
    };
    let redirect = Url::parse(&format!("http://{host}:{}/", listener.local_addr()?.port()))?;
    let state = random();
    let verifier = random();
    let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
    let mut url = Url::parse(authorize)?;
    url.query_pairs_mut().extend_pairs([
        ("client_id", client_id),
        ("response_type", "code"),
        ("redirect_uri", redirect.as_str()),
        ("scope", scope),
        ("state", &state),
        ("code_challenge", &challenge),
        ("code_challenge_method", "S256"),
    ]);
    let guests = kind == ProviderKind::Google && guest_directory::is_google_guest_scope(scope);
    if kind == ProviderKind::Google {
        let prompt = if guests {
            "select_account consent"
        } else {
            "consent"
        };
        url.query_pairs_mut()
            .extend_pairs([("access_type", "offline"), ("prompt", prompt)]);
    }
    if guests || scope == crate::google_coordination::DRIVE_FILE {
        url.query_pairs_mut()
            .append_pair("include_granted_scopes", "false");
    }
    open_browser(url.as_str())?;
    let deadline = Instant::now() + browser_window(scope);
    let code = wait_for_return(listener, &state, &redirect, deadline)?;
    Ok(BrowserCode {
        code,
        redirect,
        verifier,
    })
}

fn grant(
    kind: ProviderKind,
    s: &Service<'_>,
    client_id: &str,
    google_client_secret: Option<&str>,
    open_browser: impl FnOnce(&str) -> Result<()>,
) -> Result<(Credentials, Option<String>)> {
    let BrowserCode {
        code,
        redirect,
        verifier,
    } = browser_code(kind, s.authorize, s.scope, client_id, open_browser)?;
    let mut fields = vec![
        ("client_id", client_id),
        ("grant_type", "authorization_code"),
        ("code", &code),
        ("redirect_uri", redirect.as_str()),
        ("code_verifier", &verifier),
    ];
    let secret = google_client_secret.filter(|_| kind == ProviderKind::Google);
    if let Some(secret) = secret {
        fields.push(("client_secret", secret));
    }
    let tokens = send(client()?.post(s.token).form(&fields))?.json()?;
    if s.scope
        .split_ascii_whitespace()
        .any(|s| s == "User.ReadBasic.All")
    {
        ensure!(
            scopes_granted(&tokens, s.scope),
            "Microsoft did not grant the requested calendar and individual reader permissions. Your saved connection was kept"
        );
    }
    let refresh = crate::http::field(&tokens, "refresh_token")?.to_owned();
    Ok((
        Credentials::OAuth {
            client_id: client_id.into(),
            client_secret: secret.map(str::to_owned),
            refresh,
            binding: None,
        },
        tokens["access_token"].as_str().map(str::to_owned),
    ))
}

pub fn connect_icloud(account: &Account, apple_id: &str, app_password: &str) -> Result<()> {
    crate::require_calendar_credentials()?;
    ensure!(
        account.provider == ProviderKind::Icloud,
        "Expected an iCloud account"
    );
    ensure!(
        !apple_id.is_empty() && !app_password.is_empty(),
        "An Apple ID and app-specific password are required"
    );
    let credentials = Credentials::Apple {
        user: apple_id.into(),
        password: app_password.into(),
    };
    from_credentials(account, &credentials, true)?.calendars()?;
    save(account, &credentials)
}

#[cfg(not(any(
    feature = "disposable-providers",
    feature = "google-coordination-pilot"
)))]
pub(super) fn open(account: &Account) -> Result<Provider> {
    from_credentials(account, &load(account)?, true)
}

fn from_credentials(
    account: &Account,
    credentials: &Credentials,
    store_rotated: bool,
) -> Result<Provider> {
    let client = client()?;
    let (root, auth) = match credentials {
        Credentials::Apple { user, password } => {
            ensure!(
                account.provider == ProviderKind::Icloud,
                "Wrong type of saved credentials"
            );
            (
                "https://caldav.icloud.com/",
                Auth::Basic(user.clone(), password.clone()),
            )
        }
        Credentials::OAuth {
            client_id,
            client_secret,
            refresh,
            binding,
        } => {
            let s = service(account.provider)?;
            let mut fields = vec![
                ("client_id", client_id.as_str()),
                ("grant_type", "refresh_token"),
                ("refresh_token", refresh.as_str()),
            ];
            if let Some(secret) = client_secret {
                fields.push(("client_secret", secret));
            }
            let value = send(client.post(s.token).form(&fields))?.json()?;
            let token = crate::http::field(&value, "access_token")?.to_owned();
            if store_rotated
                && let Some(rotated) = value["refresh_token"].as_str().filter(|v| *v != refresh)
            {
                save(
                    account,
                    &Credentials::OAuth {
                        client_id: client_id.clone(),
                        client_secret: client_secret.clone(),
                        refresh: rotated.into(),
                        binding: binding.clone(),
                    },
                )?;
            }
            (s.root, Auth::Bearer(token))
        }
    };
    Ok(Provider {
        api: Api {
            write_guard: None,
            client,
            root: Url::parse(root)?,
            auth,
            kind: account.provider,
        },
        kind: account.provider,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::{Mock, json};
    use serde_json::json;
    use std::collections::HashMap;
    use std::thread;

    #[test]
    fn recovery_binds_the_selected_identity_and_cannot_promote_a_read_grant() {
        let prior = Binding {
            id: "one".into(),
            reading_only: true,
            readers: false,
        };
        assert!(check_principal(Some(&prior.id), "two").is_err());
        assert!(check_principal(Some(&prior.id), "one").is_ok());
        assert!(check_principal(None, "").is_err());
        for previous in [None, Some(&prior)] {
            let microsoft = recovery_grant(ProviderKind::Outlook, previous, false).unwrap();
            assert!(
                !microsoft.scope.contains("ReadWrite") && !microsoft.scope.contains("Basic.All")
            );
            assert!(
                recovery_grant(ProviderKind::Google, previous, false)
                    .unwrap()
                    .scope
                    .contains("events.readonly")
            );
        }
        let prior = Binding {
            reading_only: false,
            readers: true,
            ..prior
        };
        assert!(
            recovery_grant(ProviderKind::Outlook, Some(&prior), false)
                .unwrap()
                .scope
                .contains("ReadWrite")
        );
        assert!(
            !recovery_grant(ProviderKind::Outlook, Some(&prior), true)
                .unwrap()
                .scope
                .contains("ReadWrite")
        );
        assert!(recovery_grant(ProviderKind::Google, Some(&prior), false).is_err());
    }

    #[test]
    fn longer_device_approval_window_is_confined_to_drive_sign_in() {
        assert_eq!(
            browser_window(crate::google_coordination::DRIVE_FILE).as_secs(),
            900
        );
        for provider in [ProviderKind::Google, ProviderKind::Outlook] {
            assert_eq!(
                browser_window(service(provider).unwrap().scope).as_secs(),
                240
            );
        }
    }

    #[test]
    fn idle_browser_does_not_extend_the_authorization_deadline() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let addr = listener.local_addr().unwrap();
        let _idle = TcpStream::connect(addr).unwrap();
        let redirect = Url::parse(&format!("http://{addr}/")).unwrap();
        let deadline = Instant::now() + Duration::from_millis(120);
        let error = wait_for_return(listener, "fixture", &redirect, deadline).unwrap_err();
        assert!(error.to_string().contains("Timed out waiting"));
        assert!(Instant::now() >= deadline);
    }

    #[test]
    fn a_duplicate_state_or_an_unfinished_request_cannot_complete_sign_in() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let addr = listener.local_addr().unwrap();
        let redirect = Url::parse(&format!("http://{addr}/")).unwrap();
        let mut partial = TcpStream::connect(addr).unwrap();
        partial
            .write_all(b"GET /?state=fixture&code=partial HTTP/1.1")
            .unwrap();
        drop(partial);
        let mut repeated = TcpStream::connect(addr).unwrap();
        repeated
            .write_all(b"GET /?state=fixture&state=unrelated&code=unexpected HTTP/1.1\r\n\r\n")
            .unwrap();
        let mut valid = TcpStream::connect(addr).unwrap();
        valid
            .write_all(b"GET /?state=fixture&code=complete HTTP/1.1\r\n\r\n")
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(3);
        assert_eq!(
            wait_for_return(listener, "fixture", &redirect, deadline).unwrap(),
            "complete"
        );
        let mut response = String::new();
        repeated.read_to_string(&mut response).unwrap();
        assert!(response.starts_with("HTTP/1.1 400"));
    }

    #[test]
    fn browser_return_survives_an_idle_preconnection_and_split_request() {
        let mut idle = None;
        let mut browser = None;
        let result = browser_code(
            ProviderKind::Google,
            service(ProviderKind::Google).unwrap().authorize,
            crate::google_coordination::DRIVE_FILE,
            "fixture-client",
            |url| {
                let params: HashMap<_, _> = Url::parse(url)?.query_pairs().into_owned().collect();
                let target = Url::parse(&params["redirect_uri"])?;
                let address = ("127.0.0.1", target.port().unwrap());
                idle = Some(TcpStream::connect(address)?);
                let mut returning = TcpStream::connect(address)?;
                returning.set_read_timeout(Some(Duration::from_secs(5)))?;
                browser = Some(thread::spawn(move || -> std::io::Result<String> {
                    returning.write_all(b"GET /?state=")?;
                    sleep(Duration::from_millis(100));
                    write!(
                        returning,
                        "{}&code=fixture-code HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n",
                        params["state"]
                    )?;
                    let mut response = String::new();
                    returning.read_to_string(&mut response)?;
                    Ok(response)
                }));
                Ok(())
            },
        );
        let reply = browser.unwrap().join().unwrap();
        assert_eq!(result.unwrap().code, "fixture-code");
        let reply = reply.unwrap();
        assert!(reply.starts_with("HTTP/1.1 200 OK"));
        assert!(!reply.contains("fixture-code"));
    }

    #[test]
    fn native_sign_in_exchanges_a_state_bound_pkce_code() {
        for kind in [ProviderKind::Google, ProviderKind::Outlook] {
            let server = Mock::new(kind, vec![json(json!({"refresh_token":"fixture-refresh"}))]);
            let token = format!("{}token", server.root);
            let s = Service {
                token: &token,
                ..service(kind).unwrap()
            };
            let mut challenge = String::new();
            let mut redirect = String::new();
            let mut browser = None;
            let result = grant(
                kind,
                &s,
                "fixture-client",
                Some("desktop-client-value"),
                |u| {
                    let u = Url::parse(u)?;
                    let args: HashMap<_, _> = u.query_pairs().into_owned().collect();
                    assert_eq!(args["client_id"], "fixture-client");
                    assert_eq!(args["code_challenge_method"], "S256");
                    assert_eq!(args["scope"], s.scope);
                    challenge = args["code_challenge"].clone();
                    redirect = args["redirect_uri"].clone();
                    let mut target = Url::parse(&redirect)?;
                    let host = if kind == ProviderKind::Google {
                        "127.0.0.1"
                    } else {
                        "localhost"
                    };
                    assert_eq!(target.host_str(), Some(host));
                    target.query_pairs_mut().extend_pairs([
                        ("state", args["state"].as_str()),
                        ("code", "fixture-code"),
                    ]);
                    browser = Some(thread::spawn(move || {
                        reqwest::blocking::Client::builder()
                            .no_proxy()
                            .build()
                            .unwrap()
                            .get(target)
                            .send()
                            .unwrap()
                            .status()
                    }));
                    Ok(())
                },
            )
            .unwrap();
            assert!(browser.unwrap().join().unwrap().is_success());
            let Credentials::OAuth {
                client_id,
                client_secret,
                refresh,
                ..
            } = result.0
            else {
                panic!("Expected an OAuth grant");
            };
            assert_eq!(client_id, "fixture-client");
            assert_eq!(refresh, "fixture-refresh");
            let expected_secret = (kind == ProviderKind::Google).then_some("desktop-client-value");
            assert_eq!(client_secret.as_deref(), expected_secret);
            let requests = server.done();
            assert_eq!(requests.len(), 1);
            assert_eq!(requests[0].method, "POST");
            assert_eq!(requests[0].path, "/token");
            let params: HashMap<_, _> = url::form_urlencoded::parse(requests[0].body.as_bytes())
                .into_owned()
                .collect();
            assert_eq!(params["grant_type"], "authorization_code");
            assert_eq!(params["client_id"], "fixture-client");
            assert_eq!(params["code"], "fixture-code");
            assert_eq!(params["redirect_uri"], redirect);
            assert_eq!(
                params.get("client_secret").map(String::as_str),
                expected_secret
            );
            assert_eq!(
                URL_SAFE_NO_PAD.encode(Sha256::digest(params["code_verifier"].as_bytes())),
                challenge
            );
        }
    }

    #[test]
    fn native_sign_in_ignores_wrong_state_then_respects_denial() {
        let s = service(ProviderKind::Google).unwrap();
        let mut browser = None;
        let result = grant(ProviderKind::Google, &s, "fixture-client", None, |u| {
            let u = Url::parse(u)?;
            let args: HashMap<_, _> = u.query_pairs().into_owned().collect();
            let redirect = Url::parse(&args["redirect_uri"])?;
            let mut unrelated = redirect.clone();
            unrelated
                .query_pairs_mut()
                .extend_pairs([("state", "another-grant"), ("code", "unrelated")]);
            let mut denied = redirect;
            denied.query_pairs_mut().extend_pairs([
                ("state", args["state"].as_str()),
                ("error", "access_denied"),
            ]);
            browser = Some(thread::spawn(move || {
                let http = reqwest::blocking::Client::builder()
                    .no_proxy()
                    .build()
                    .unwrap();
                assert_eq!(http.get(unrelated).send().unwrap().status(), 400);
                assert!(
                    http.get(denied)
                        .send()
                        .unwrap()
                        .text()
                        .unwrap()
                        .contains("cancelled")
                );
            }));
            Ok(())
        });
        assert!(
            result
                .err()
                .unwrap()
                .to_string()
                .contains("did not authorize")
        );
        browser.unwrap().join().unwrap();
    }

    #[test]
    fn directory_consent_requires_all_delegated_scopes_and_the_same_account() {
        let work = work_directory(false);
        let read = work_directory(true);
        assert!(read.scope.contains("Calendars.Read.Shared") && !read.scope.contains("ReadWrite"));
        let google = calendar_grant(ProviderKind::Google, true).unwrap();
        assert!(
            google
                .scope
                .split_whitespace()
                .all(|s| s.ends_with(".readonly"))
        );
        assert!(work.authorize.contains("/organizations/"));
        let default = service(ProviderKind::Outlook).unwrap();
        assert!(
            default.authorize.contains("/common/") && !default.scope.contains("User.ReadBasic.All")
        );
        let scopes = "https://graph.microsoft.com/Calendars.ReadWrite.Shared Calendars.ReadWrite User.ReadBasic.All User.Read";
        assert!(scopes_granted(&json!({"scope":scopes}), work.scope));
        for missing in [
            "User.ReadBasic.All",
            "Calendars.ReadWrite.Shared",
            "User.Read",
        ] {
            let reduced = scopes
                .split_ascii_whitespace()
                .filter(|s| !s.ends_with(missing))
                .collect::<Vec<_>>()
                .join(" ");
            assert!(!scopes_granted(&json!({"scope":reduced}), work.scope));
        }
        assert!(!scopes_granted(&json!({}), work.scope));
        for (id, expected) in [("same", true), ("different", false)] {
            let s = Mock::new(ProviderKind::Outlook, vec![json(json!({"id":"same"}))]);
            assert_eq!(verify_identity(&s.provider.api, id).is_ok(), expected);
            let req = s.done();
            assert!(req[0].path.starts_with("/me?"));
        }
    }
}
