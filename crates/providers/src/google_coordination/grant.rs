use super::{Documents, Transport, valid_setup};
use anyhow::{Result, ensure};

#[cfg(any(test, not(feature = "disposable-providers")))]
use super::{DRIVE_FILE, value};
#[cfg(any(test, not(feature = "disposable-providers")))]
use crate::{
    ProviderKind,
    auth::{BrowserCode, browser_code},
    vault::Vault,
};
#[cfg(any(test, not(feature = "disposable-providers")))]
use anyhow::Context;
#[cfg(any(test, not(feature = "disposable-providers")))]
use serde::{Deserialize, Serialize};
#[cfg(any(test, not(feature = "disposable-providers")))]
use serde_json::Value;
#[cfg(any(test, not(feature = "disposable-providers")))]
use std::{
    collections::HashMap,
    sync::Mutex,
    time::{Duration, Instant},
};

#[cfg(any(test, not(feature = "disposable-providers")))]
#[derive(Default)]
struct AccessCache(Mutex<HashMap<String, (String, Instant)>>);

#[cfg(any(test, not(feature = "disposable-providers")))]
struct Fresh {
    documents: Documents,
    rotated: Option<String>,
    until: Option<Instant>,
}

#[cfg(any(test, not(feature = "disposable-providers")))]
impl AccessCache {
    fn open(
        &self,
        id: &str,
        transport: Transport,
        load: impl FnOnce(Transport) -> Result<Fresh>,
    ) -> Result<Documents> {
        let mut entries = self
            .0
            .lock()
            .map_err(|_| anyhow::anyhow!("Coordination session cache unavailable"))?;
        let now = Instant::now();
        entries.retain(|_, (_, until)| *until > now);
        if let Some((bearer, _)) = entries.get(id) {
            return Ok(Documents::new(transport, bearer.clone()));
        }
        let fresh = load(transport)?;
        if let Some(until) = fresh.until.filter(|until| *until > Instant::now()) {
            entries.insert(id.to_owned(), (fresh.documents.access.clone(), until));
        }
        Ok(fresh.documents)
    }

    fn invalidate(&self, id: &str, rejected: Option<&str>) -> Result<()> {
        let mut entries = self
            .0
            .lock()
            .map_err(|_| anyhow::anyhow!("Coordination session cache unavailable"))?;
        if entries
            .get(id)
            .is_some_and(|(bearer, _)| rejected.is_none_or(|failed| failed == bearer))
        {
            entries.remove(id);
        }
        Ok(())
    }
}

#[cfg(not(feature = "disposable-providers"))]
fn cache() -> &'static AccessCache {
    static SESSION: std::sync::OnceLock<AccessCache> = std::sync::OnceLock::new();
    SESSION.get_or_init(AccessCache::default)
}

#[cfg(not(feature = "disposable-providers"))]
pub(super) fn invalidate(id: &str, bearer: &str) -> Result<()> {
    cache().invalidate(id, Some(bearer))
}

#[cfg(not(feature = "disposable-providers"))]
const AUTHORIZE: &str = "https://accounts.google.com/o/oauth2/v2/auth";
#[cfg(not(feature = "disposable-providers"))]
const TOKEN: &str = "https://oauth2.googleapis.com/token";

#[cfg(any(test, not(feature = "disposable-providers")))]
#[derive(Serialize, Deserialize)]
struct Grant {
    owner: String,
    client_id: String,
    client_secret: Option<String>,
    refresh: String,
}

#[cfg(any(test, not(feature = "disposable-providers")))]
fn vault(id: &str) -> Result<Vault> {
    ensure!(valid_setup(id), "Invalid local coordination vault identity");
    Ok(Vault {
        service: if crate::STORE_EDITION {
            "org.synthesiswork.SynthesisCalendar.mac.coordination"
        } else {
            "org.synthesiswork.calendar-sync.google-coordination"
        },
        id: id.into(),
    })
}

/// Request only access to files created or explicitly opened by this application.
/// Calendar credentials and calendar scopes are independent of this grant.
pub fn sign_in(
    vault_id: &str,
    client_id: &str,
    client_secret: Option<&str>,
    open_browser: impl FnOnce(&str) -> Result<()>,
) -> Result<()> {
    #[cfg(not(feature = "disposable-providers"))]
    {
        let storage = vault(vault_id)?;
        let prior: Option<Grant> = storage.read()?;
        let grant = authorize(
            Transport::configured()?,
            (AUTHORIZE, TOKEN),
            client_id,
            client_secret,
            prior.as_ref().map(|g| g.owner.as_str()),
            open_browser,
        )?;
        if let Some(current) = storage.read::<Grant>()? {
            ensure!(
                current.owner == grant.owner,
                "The saved coordination account changed during sign-in. Reconnect that same account."
            );
        }
        let saved = storage.save(&grant);
        cache().invalidate(vault_id, None)?;
        saved
    }
    #[cfg(feature = "disposable-providers")]
    {
        // Fixture builds do not open a browser or credential vault and cannot reach a production origin.
        let _ = (client_id, client_secret, open_browser);
        open(vault_id)?.owner()?;
        Ok(())
    }
}

/// Reauthorize the same desktop application after a previously paired grant expires.
pub fn reconnect(vault_id: &str, open_browser: impl FnOnce(&str) -> Result<()>) -> Result<()> {
    #[cfg(not(feature = "disposable-providers"))]
    {
        let grant: Grant = vault(vault_id)?
            .read()?
            .context("Enter the Google desktop registration used to create this group")?;
        sign_in(
            vault_id,
            &grant.client_id,
            grant.client_secret.as_deref(),
            open_browser,
        )
    }
    #[cfg(feature = "disposable-providers")]
    {
        sign_in(vault_id, "fixture", None, open_browser)
    }
}

pub(super) fn open(vault_id: &str) -> Result<Documents> {
    ensure!(
        valid_setup(vault_id),
        "Invalid local coordination vault identity"
    );
    #[cfg(not(feature = "disposable-providers"))]
    {
        let mut docs = cache().open(vault_id, Transport::configured()?, |transport| {
            let storage = vault(vault_id)?;
            let mut grant: Grant = storage
                .read()?
                .context("Connect Google for coordination on this device")?;
            let mut fresh = refresh(transport, TOKEN, &grant)?;
            if let Some(token) = fresh.rotated.take() {
                grant.refresh = token;
                storage.save(&grant)?;
            }
            Ok(fresh)
        })?;
        docs.vault_id = Some(vault_id.to_owned());
        Ok(docs)
    }
    #[cfg(feature = "disposable-providers")]
    {
        Ok(Documents::new(
            Transport::configured()?,
            "disposable".into(),
        ))
    }
}

#[cfg(any(test, not(feature = "disposable-providers")))]
fn exact_scope(tokens: &Value, initial: bool) -> Result<()> {
    // OAuth permits omission on refresh when scope is unchanged from the authenticated original grant.
    if !initial && tokens.get("scope").is_none() {
        return Ok(());
    }
    ensure!(
        tokens["scope"]
            .as_str()
            .is_some_and(|s| s.split_ascii_whitespace().eq([DRIVE_FILE])),
        "Google did not issue the separate app-file permission. The saved coordination connection was kept."
    );
    Ok(())
}

#[cfg(any(test, not(feature = "disposable-providers")))]
fn access_token(tokens: &Value) -> Result<String> {
    ensure!(
        tokens["token_type"]
            .as_str()
            .is_some_and(|v| v.eq_ignore_ascii_case("bearer")),
        "Google returned an unsupported coordination token"
    );
    token_field(tokens, "access_token")
}

#[cfg(any(test, not(feature = "disposable-providers")))]
fn token_field(tokens: &Value, field: &str) -> Result<String> {
    tokens[field]
        .as_str()
        .filter(|s| !s.is_empty() && s.len() <= 8192 && s.bytes().all(|c| c.is_ascii_graphic()))
        .map(str::to_owned)
        .context("Google did not return a usable coordination credential")
}

#[cfg(any(test, not(feature = "disposable-providers")))]
fn authorize(
    transport: Transport,
    endpoints: (&str, &str),
    client_id: &str,
    client_secret: Option<&str>,
    previous_owner: Option<&str>,
    launch: impl FnOnce(&str) -> Result<()>,
) -> Result<Grant> {
    let BrowserCode {
        code,
        verifier,
        redirect,
    } = browser_code(
        ProviderKind::Google,
        endpoints.0,
        DRIVE_FILE,
        client_id,
        launch,
    )?;
    let mut fields = vec![
        ("client_id", client_id),
        ("grant_type", "authorization_code"),
        ("code", &code),
        ("code_verifier", &verifier),
        ("redirect_uri", redirect.as_str()),
    ];
    if let Some(secret) = client_secret {
        fields.push(("client_secret", secret));
    }
    let tokens = value(transport.client.post(endpoints.1).form(&fields))?;
    exact_scope(&tokens, true)?;
    let access = access_token(&tokens)?;
    let refresh = token_field(&tokens, "refresh_token")?;
    let owner = Documents::new(transport, access).owner()?;
    ensure!(
        previous_owner.is_none_or(|saved| saved == owner),
        "The browser selected another Google account. The saved coordination connection was kept."
    );
    Ok(Grant {
        owner,
        refresh,
        client_id: client_id.into(),
        client_secret: client_secret.map(str::to_owned),
    })
}

#[cfg(any(test, not(feature = "disposable-providers")))]
fn refresh(transport: Transport, endpoint: &str, grant: &Grant) -> Result<Fresh> {
    let mut fields = vec![
        ("client_id", grant.client_id.as_str()),
        ("grant_type", "refresh_token"),
        ("refresh_token", grant.refresh.as_str()),
    ];
    if let Some(secret) = grant.client_secret.as_deref() {
        fields.push(("client_secret", secret));
    }
    let started = Instant::now();
    let tokens = value(transport.client.post(endpoint).form(&fields))?;
    exact_scope(&tokens, false)?;
    let docs = Documents::new(transport, access_token(&tokens)?);
    ensure!(
        docs.owner()? == grant.owner,
        "Google identified a different coordination account. Reconnect the original account before syncing."
    );
    let rotated = tokens
        .get("refresh_token")
        .map(|_| token_field(&tokens, "refresh_token"))
        .transpose()?
        .filter(|token| *token != grant.refresh);
    let until = tokens["expires_in"]
        .as_u64()
        .and_then(|seconds| seconds.min(3600).checked_sub(60))
        .and_then(|seconds| started.checked_add(Duration::from_secs(seconds)));
    Ok(Fresh {
        documents: docs,
        rotated,
        until,
    })
}

#[cfg(test)]
mod tests {
    use super::super::tests::transport;
    use super::*;
    use crate::{
        ProviderKind,
        tests::{Mock, json as reply},
    };
    use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
    use serde_json::json;
    use sha2::{Digest, Sha256};
    use std::collections::HashMap;
    use url::Url;

    #[test]
    fn dedicated_pkce_grant_cannot_share_scopes_or_replace_a_different_account() -> Result<()> {
        let state = |scope| json!({"access_token":"invented-access", "refresh_token":"invented-refresh","token_type":"Bearer","scope":scope});
        for (scope, owner, accepted) in [
            (DRIVE_FILE, "expected", true),
            (DRIVE_FILE, "different", false),
            (
                "https://www.googleapis.com/auth/drive.file https://www.googleapis.com/auth/calendar.events",
                "ignored",
                false,
            ),
        ] {
            let mut replies = vec![reply(state(scope))];
            if scope == DRIVE_FILE {
                replies.push(reply(json!({"user":{"permissionId":owner}})));
            }
            let mock = Mock::new(ProviderKind::Google, replies);
            let authorize_url = format!("{}authorize", mock.root);
            let token_url = format!("{}token", mock.root);
            let mut challenge = String::new();
            let outcome = authorize(
                transport(&mock),
                (&authorize_url, &token_url),
                "fixture-app",
                Some("fixture-client"),
                Some("expected"),
                |url| {
                    let url = Url::parse(url)?;
                    let args: HashMap<_, _> = url.query_pairs().into_owned().collect();
                    assert_eq!(args["scope"], DRIVE_FILE);
                    assert_eq!(args["include_granted_scopes"], "false");
                    assert_eq!(args["access_type"], "offline");
                    assert_eq!(args["code_challenge_method"], "S256");
                    challenge = args["code_challenge"].clone();
                    let mut callback = Url::parse(&args["redirect_uri"])?;
                    assert_eq!(callback.host_str(), Some("127.0.0.1"));
                    callback
                        .query_pairs_mut()
                        .extend_pairs([("state", &args["state"][..]), ("code", "invented-code")]);
                    std::thread::spawn(move || {
                        let _ = reqwest::blocking::Client::builder()
                            .no_proxy()
                            .build()
                            .unwrap()
                            .get(callback)
                            .send();
                    });
                    Ok(())
                },
            );
            assert_eq!(outcome.is_ok(), accepted);
            if let Ok(grant) = outcome {
                assert_eq!(grant.owner, "expected");
                assert_eq!(grant.refresh, "invented-refresh");
            }
            let sent = mock.done();
            assert_eq!(sent[0].path, "/token");
            let form: HashMap<_, _> = url::form_urlencoded::parse(sent[0].body.as_bytes())
                .into_owned()
                .collect();
            assert_eq!(form["grant_type"], "authorization_code");
            assert_eq!(form["client_id"], "fixture-app");
            assert_eq!(form["client_secret"], "fixture-client");
            assert_eq!(
                URL_SAFE_NO_PAD.encode(Sha256::digest(form["code_verifier"].as_bytes())),
                challenge
            );
            if sent.len() > 1 {
                assert!(sent[1].path.starts_with("/drive/v3/about?"));
                assert_eq!(
                    sent[1].header("Authorization"),
                    Some("Bearer invented-access")
                );
            }
        }
        let local = "a0123456789bcdef00123456789abcde";
        let calendar = crate::auth::calendar_vault(&crate::Account {
            id: local.into(),
            provider: ProviderKind::Google,
        })?;
        let coordination = vault(local)?;
        assert_ne!(coordination.service, calendar.service);
        assert_ne!(coordination.id, calendar.id);
        assert!(vault("../someone-else").is_err());
        Ok(())
    }

    #[test]
    fn cache_is_local_to_one_vault_uses_early_expiry_and_invalidates_rejected_tokens() -> Result<()>
    {
        let lifetime = [3600_u64, 3600, 3600, 50, 50];
        let mut responses = Vec::new();
        for (i, expires) in lifetime.into_iter().enumerate() {
            responses.push(reply(json!({"token_type":"bearer","access_token":format!("access-{i}"),"expires_in":expires})));
            responses.push(reply(json!({"user":{"permissionId":"bound-owner"}})));
        }
        let mock = Mock::new(ProviderKind::Google, responses);
        let cache = AccessCache::default();
        let grant = Grant {
            client_id: "fixture".into(),
            client_secret: None,
            refresh: "saved".into(),
            owner: "bound-owner".into(),
        };
        let fetch = |id: &str| {
            cache.open(id, transport(&mock), |transport| {
                refresh(transport, &format!("{}token", mock.root), &grant)
            })
        };
        for _ in 0..100 {
            assert_eq!(fetch("first")?.access, "access-0");
        }
        assert_eq!(fetch("other")?.access, "access-1");
        cache.invalidate("first", Some("previously-discarded-token"))?;
        assert_eq!(fetch("first")?.access, "access-0");
        cache.invalidate("first", Some("access-0"))?;
        assert_eq!(fetch("first")?.access, "access-2");
        cache.invalidate("first", None)?;
        assert_eq!(fetch("first")?.access, "access-3");
        assert_eq!(fetch("first")?.access, "access-4");
        assert_eq!(fetch("other")?.access, "access-1");
        assert_eq!(mock.done().iter().filter(|r| r.path == "/token").count(), 5);
        Ok(())
    }

    #[test]
    fn refresh_preserves_identity_rejects_excess_scopes_and_saves_only_verified_rotations()
    -> Result<()> {
        let grant = Grant {
            client_id: "fixture".into(),
            client_secret: None,
            refresh: "prior".into(),
            owner: "bound-owner".into(),
        };
        for (scope, owner, valid) in [
            (None, "bound-owner", true),
            (None, "other-person", false),
            (
                Some("https://www.googleapis.com/auth/drive"),
                "other-person",
                false,
            ),
        ] {
            let mut tokens = json!({"token_type":"Bearer","access_token":"updated-access","refresh_token":"rotated"});
            if let Some(scope) = scope {
                tokens["scope"] = json!(scope);
            }
            let mut responses = vec![reply(tokens)];
            if scope.is_none() {
                responses.push(reply(json!({"user":{"permissionId":owner}})));
            }
            let mock = Mock::new(ProviderKind::Google, responses);
            let result = refresh(transport(&mock), &format!("{}token", mock.root), &grant);
            assert_eq!(result.is_ok(), valid);
            if let Ok(fresh) = result {
                assert_eq!(fresh.rotated.as_deref(), Some("rotated"));
            }
            let requests = mock.done();
            let args: HashMap<_, _> = url::form_urlencoded::parse(requests[0].body.as_bytes())
                .into_owned()
                .collect();
            assert_eq!(args["refresh_token"], "prior");
            assert_eq!(args["grant_type"], "refresh_token");
        }
        assert!(exact_scope(&json!({}), true).is_err());
        assert!(exact_scope(&json!({"scope":""}), false).is_err());
        Ok(())
    }
}
