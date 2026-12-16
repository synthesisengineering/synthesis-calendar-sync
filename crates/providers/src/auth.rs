use crate::http::{Api, Auth, client, send};
use crate::{Account, Provider, ProviderKind};
use anyhow::{Context, Result, bail, ensure};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use keyring::Entry;
use rand::RngCore;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::thread::sleep;
use std::time::{Duration, Instant};
use url::Url;
use uuid::Uuid;

#[derive(Serialize, Deserialize)]
enum Credentials {
    OAuth {
        client_id: String,
        client_secret: Option<String>,
        refresh: String,
    },
    Apple {
        user: String,
        password: String,
    },
}

// Rotating chunks also accommodate vaults with small per-item size limits.
#[derive(Serialize, Deserialize)]
struct Manifest {
    version: String,
    chunks: usize,
}

fn entry(account: &Account, suffix: &str) -> Result<Entry> {
    ensure!(
        !account.id.trim().is_empty(),
        "Provide a local account identifier"
    );
    let id = format!(
        "{:x}",
        Sha256::digest(format!("{:?}:{}", account.provider, account.id))
    );
    Ok(Entry::new(
        "org.synthesiswork.calendar-sync",
        &format!("{id}/{suffix}"),
    )?)
}

fn manifest(account: &Account) -> Result<Option<Manifest>> {
    match entry(account, "current")?.get_secret() {
        Ok(data) => {
            let m: Manifest = serde_json::from_slice(&data)?;
            ensure!(
                Uuid::parse_str(&m.version).is_ok() && (1..=256).contains(&m.chunks),
                "Invalid OS vault record"
            );
            Ok(Some(m))
        }
        Err(keyring::Error::NoEntry) => Ok(None),
        Err(e) => Err(e).context("Unlock the operating system credential vault"),
    }
}

fn forget_chunks(account: &Account, m: &Manifest) -> Result<()> {
    for i in 0..m.chunks {
        match entry(account, &format!("{}/{i}", m.version))?.delete_credential() {
            Ok(()) | Err(keyring::Error::NoEntry) => (),
            Err(e) => return Err(e.into()),
        }
    }
    Ok(())
}

fn save(account: &Account, credentials: &Credentials) -> Result<()> {
    let old = manifest(account)?;
    let raw = serde_json::to_vec(credentials)?;
    let version = Uuid::new_v4().to_string();
    let m = Manifest {
        version,
        chunks: raw.len().div_ceil(1600),
    };
    ensure!(
        (1..=256).contains(&m.chunks),
        "Credential exceeds secure storage limits"
    );
    let write = || -> Result<()> {
        for (i, bytes) in raw.chunks(1600).enumerate() {
            entry(account, &format!("{}/{i}", m.version))?.set_secret(bytes)?;
        }
        entry(account, "current")?.set_secret(&serde_json::to_vec(&m)?)?;
        Ok(())
    };
    if let Err(e) = write() {
        let _ = forget_chunks(account, &m);
        return Err(e);
    }
    if let Some(old) = old {
        forget_chunks(account, &old)?;
    }
    Ok(())
}

fn load(account: &Account) -> Result<Credentials> {
    let m = manifest(account)?.context("This account has not been connected on this device")?;
    let mut data = Vec::new();
    for i in 0..m.chunks {
        data.extend(entry(account, &format!("{}/{i}", m.version))?.get_secret()?);
    }
    Ok(serde_json::from_slice(&data)?)
}

pub fn disconnect(account: &Account) -> Result<()> {
    if let Some(m) = manifest(account)? {
        forget_chunks(account, &m)?;
        entry(account, "current")?.delete_credential()?;
    }
    Ok(())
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

fn callback(stream: &mut TcpStream, state: &str, redirect: &Url) -> Result<Option<String>> {
    // Accepted sockets can inherit the listener's nonblocking flag on BSDs.
    stream.set_nonblocking(false)?;
    stream.set_read_timeout(Some(Duration::from_secs(3)))?;
    let mut request = String::new();
    BufReader::new(stream.try_clone()?.take(8192)).read_line(&mut request)?;
    let mut parts = request.split_whitespace();
    if parts.next() != Some("GET") {
        return Ok(None);
    }
    let Some(path) = parts.next() else {
        return Ok(None);
    };
    if !path.starts_with("/?") {
        return Ok(None);
    }
    let url = redirect.join(path)?;
    let param = |key: &str| {
        url.query_pairs()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v.into_owned())
    };
    if param("state").as_deref() != Some(state) {
        return Ok(None);
    }
    let code = param("code").filter(|v| !v.is_empty());
    let message = if code.is_some() {
        "You may close this tab and return to Calendar Sync."
    } else {
        "Sign-in was cancelled. Return to Calendar Sync."
    };
    write!(
        stream,
        "HTTP/1.1 200 OK\r\nContent-Type: text/plain; charset=utf-8\r\nCache-Control: no-store\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{}",
        message.len(),
        message
    )?;
    ensure!(
        code.is_some(),
        "The provider did not authorize this account"
    );
    Ok(code)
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
    if verify_readers {
        ensure!(
            account.provider == ProviderKind::Outlook,
            "Individual reader verification is for Microsoft work or school accounts"
        );
        let prior = manifest(account)?.map(|_| load(account)).transpose()?;
        return reader_grant(account, client_id, prior.as_ref(), observing, open_browser);
    }
    let s = calendar_grant(account.provider, observing)?;
    let (authorized, _) = grant(
        account.provider,
        &s,
        client_id,
        google_client_secret,
        open_browser,
    )?;
    save(account, &authorized)
}

pub fn authorize_readers(
    account: &Account,
    observing: bool,
    open_browser: impl FnOnce(&str) -> Result<()>,
) -> Result<()> {
    ensure!(
        account.provider == ProviderKind::Outlook,
        "Individual reader verification is for Microsoft work or school accounts"
    );
    let existing = load(account)?;
    let Credentials::OAuth { client_id, .. } = &existing else {
        bail!("The saved account does not use Microsoft sign-in")
    };
    reader_grant(account, client_id, Some(&existing), observing, open_browser)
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

fn reader_grant(
    account: &Account,
    client_id: &str,
    previous: Option<&Credentials>,
    observing: bool,
    launch: impl FnOnce(&str) -> Result<()>,
) -> Result<()> {
    let service = work_directory(observing);
    let (authorized, access) = grant(account.provider, &service, client_id, None, launch)?;
    let active = Api {
        write_guard: None,
        client: client()?,
        root: Url::parse(service.root)?,
        kind: account.provider,
        auth: Auth::Bearer(access.context("The provider did not return an access token")?),
    };
    let new_id = identity(&active)?;
    if let Some(prior) = previous {
        let old = from_credentials(account, prior, false)?;
        verify_identity(&old.api, &new_id)?;
    }
    save(account, &authorized)
}

/// Upgrade an existing OAuth connection only after both grants identify the same account.
pub fn authorize_writes(account: &Account, launch: impl FnOnce(&str) -> Result<()>) -> Result<()> {
    let existing = load(account)?;
    let Credentials::OAuth {
        client_id,
        client_secret,
        ..
    } = &existing
    else {
        bail!("iCloud uses the permissions on its connected CalDAV account")
    };
    let service = calendar_grant(account.provider, false)?;
    let prior = from_credentials(account, &existing, false)?;
    let (authorized, access) = grant(
        account.provider,
        &service,
        client_id,
        client_secret.as_deref(),
        launch,
    )?;
    let active = Api {
        client: client()?,
        root: Url::parse(service.root)?,
        kind: account.provider,
        write_guard: None,
        auth: Auth::Bearer(access.context("Missing provider access token")?),
    };
    verify_identity(&prior.api, &identity(&active)?)?;
    save(account, &authorized)
}

fn verify_identity(old: &Api, new_id: &str) -> Result<()> {
    ensure!(
        identity(old)? == new_id,
        "The browser authorized a different account. Your saved connection was kept"
    );
    Ok(())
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

fn grant(
    kind: ProviderKind,
    s: &Service<'_>,
    client_id: &str,
    google_client_secret: Option<&str>,
    open_browser: impl FnOnce(&str) -> Result<()>,
) -> Result<(Credentials, Option<String>)> {
    ensure!(
        !client_id.trim().is_empty(),
        "An OAuth application client ID is required"
    );
    let listener = TcpListener::bind(("127.0.0.1", 0))?;
    listener.set_nonblocking(true)?;
    let host = if kind == ProviderKind::Outlook {
        "localhost"
    } else {
        "127.0.0.1"
    };
    let redirect = Url::parse(&format!("http://{host}:{}/", listener.local_addr()?.port()))?;
    let state = random();
    let verifier = random();
    let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
    let mut url = Url::parse(s.authorize)?;
    url.query_pairs_mut().extend_pairs([
        ("client_id", client_id),
        ("response_type", "code"),
        ("redirect_uri", redirect.as_str()),
        ("scope", s.scope),
        ("state", &state),
        ("code_challenge", &challenge),
        ("code_challenge_method", "S256"),
    ]);
    if kind == ProviderKind::Google {
        url.query_pairs_mut()
            .extend_pairs([("access_type", "offline"), ("prompt", "consent")]);
    }
    open_browser(url.as_str())?;
    let deadline = Instant::now() + Duration::from_secs(240);
    let code = loop {
        ensure!(
            Instant::now() < deadline,
            "Timed out waiting for browser authorization"
        );
        match listener.accept() {
            Ok((mut stream, _)) => {
                if let Some(code) = callback(&mut stream, &state, &redirect)? {
                    break code;
                }
                let _ = stream.write_all(
                    b"HTTP/1.1 400 Bad Request\r\nConnection: close\r\nContent-Length: 0\r\n\r\n",
                );
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                sleep(Duration::from_millis(50))
            }
            Err(e) => return Err(e.into()),
        }
    };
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
        },
        tokens["access_token"].as_str().map(str::to_owned),
    ))
}

pub fn connect_icloud(account: &Account, apple_id: &str, app_password: &str) -> Result<()> {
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

#[cfg(not(feature = "disposable-providers"))]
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
