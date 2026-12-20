//! Guest search never uses the event editor or calendar grant. Each source is
//! explicitly enabled for one verified organizer and has a separate vault item.
#[path = "guest_lock.rs"]
mod guest_lock;

use super::{browser_code, service};
pub use crate::vault::SilentItem;
use crate::{
    ProviderKind,
    http::{client, field, send},
    require_calendar_credentials,
    vault::Vault,
};
use anyhow::{Context, Result, ensure};
use reqwest::blocking::Client;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DirectoryIssue {
    Expired,
    Reconnect,
    Locked,
    Busy,
    NotConnected,
}
impl std::fmt::Display for DirectoryIssue {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Expired => "Directory session expired",
            Self::Reconnect => "The provider needs a new sign-in",
            Self::Locked => "Directory credentials are locked",
            Self::Busy => "Another window is updating directory access",
            Self::NotConnected => "Connect the directory first",
        })
    }
}
impl std::error::Error for DirectoryIssue {}

fn fresh_access(reply: crate::http::Reply) -> Result<Value> {
    if matches!(reply.status.as_u16(), 400 | 401)
        && let Ok(body) = serde_json::from_slice::<Value>(&reply.body)
        && matches!(
            body["error"].as_str(),
            Some("invalid_grant" | "interaction_required" | "consent_required")
        )
    {
        return Err(DirectoryIssue::Reconnect.into());
    }
    reply.json()
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Debug)]
pub enum Book {
    GoogleContacts,
    Workspace,
    Microsoft,
}
const CONTACTS: &str = "https://www.googleapis.com/auth/contacts.readonly";
const DIRECTORY: &str = "https://www.googleapis.com/auth/directory.readonly";
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Directory {
    pub book: Book,
    pub email: String,
}
#[derive(Serialize, Deserialize)]
struct Token {
    account: Directory,
    principal: String,
    client_id: String,
    secret: Option<String>,
    refresh: String,
}
#[derive(Clone, Deserialize, Debug, PartialEq, Eq)]
pub struct Person {
    pub name: String,
    pub email: String,
}

pub fn valid_email(email: &str) -> bool {
    let Some((left, right)) = email.split_once('@') else {
        return false;
    };
    !left.is_empty()
        && !left.starts_with('.')
        && !left.ends_with('.')
        && !email.contains("..")
        && email.len() <= 254
        && !email.contains(['<', '>', ',', ';', '"', ':', '\\', '/', '[', ']', '(', ')'])
        && !email
            .chars()
            .any(|c| c.is_control() || c.is_whitespace() || invisible(c))
        && right.contains('.')
        && right.split('.').all(|d| {
            !d.is_empty()
                && !d.starts_with('-')
                && !d.ends_with('-')
                && d.chars().all(|c| c.is_alphanumeric() || c == '-')
        })
}

fn invisible(c: char) -> bool {
    matches!(c,'\u{061c}'|'\u{200b}'..='\u{200f}'|'\u{202a}'..='\u{202e}'|'\u{2060}'..='\u{206f}'|'\u{feff}')
}
pub fn valid_query(s: &str) -> bool {
    (2..=80).contains(&s.chars().count())
        && s == s.trim()
        && s.chars().any(char::is_alphanumeric)
        && s.chars()
            .all(|c| c.is_alphanumeric() || " .@-_+'’".contains(c))
        && s.matches('@').count() <= 1
        && !(s.contains('@') && s.contains(' '))
}
impl Book {
    fn kind(self) -> ProviderKind {
        if self == Self::Microsoft {
            ProviderKind::Outlook
        } else {
            ProviderKind::Google
        }
    }
    fn permission(self) -> &'static str {
        match self {
            Self::GoogleContacts => CONTACTS,
            Self::Workspace => DIRECTORY,
            Self::Microsoft => "User.ReadBasic.All",
        }
    }
    fn scope(self) -> String {
        if self == Self::Microsoft {
            "offline_access User.Read User.ReadBasic.All".into()
        } else {
            format!("openid email {}", self.permission())
        }
    }
    fn endpoint(self) -> &'static str {
        match self {
            Self::GoogleContacts => "https://people.googleapis.com/v1/people:searchContacts",
            Self::Workspace => "https://people.googleapis.com/v1/people:searchDirectoryPeople",
            Self::Microsoft => "https://graph.microsoft.com/v1.0/users",
        }
    }
}
pub(super) fn is_google_guest_scope(scope: &str) -> bool {
    scope
        .split_ascii_whitespace()
        .any(|s| s == CONTACTS || s == DIRECTORY)
}
impl Directory {
    fn vault(&self) -> Result<Vault> {
        require_calendar_credentials()?;
        ensure!(
            valid_email(&self.email),
            "Choose a verified calendar account."
        );
        Ok(Vault {
            service: crate::GUEST_SERVICE,
            id: format!(
                "{:x}",
                Sha256::digest(format!("{:?}:{}", self.book, self.email.to_lowercase()))
            ),
        })
    }
    // Hold the same lock through the grant read, network exchange, publication
    // and cleanup. Locking just the save would let two windows redeem one grant.
    fn locked_vault(&self) -> Result<(Vault, guest_lock::Guard)> {
        let vault = self.vault()?;
        let guard = guest_lock::acquire(&vault.id)?;
        Ok((vault, guard))
    }

    // Stable across upgrades. A focus check needs only the OS item selector.
    pub fn credential_selector(&self) -> Result<(&'static str, String)> {
        let vault = self.vault()?;
        Ok((vault.service, format!("{}/current", vault.id)))
    }
    pub fn connected(&self) -> Result<bool> {
        let (vault, _guard) = self.locked_vault()?;
        Ok(vault.read::<Token>()?.is_some_and(|t| t.account == *self))
    }
    pub fn forget(&self) -> Result<()> {
        let (vault, _guard) = self.locked_vault()?;
        vault.remove()
    }

    /// Called only by a deliberate Connect click. Never request calendar access.
    pub fn connect(
        &self,
        id: String,
        secret: Option<String>,
        launch: impl FnOnce(&str) -> Result<()>,
    ) -> Result<()> {
        let (vault, _guard) = self.locked_vault()?;
        let kind = self.book.kind();
        let svc = service(kind)?;
        let scope = self.book.scope();
        let auth = browser_code(kind, svc.authorize, &scope, &id, launch)?;
        let mut body = vec![
            ("client_id", id.as_str()),
            ("grant_type", "authorization_code"),
            ("code", &auth.code),
            ("redirect_uri", auth.redirect.as_str()),
            ("code_verifier", &auth.verifier),
        ];
        if let Some(s) = secret.as_deref() {
            body.push(("client_secret", s));
        }
        let http = client()?;
        let tokens = send(http.post(svc.token).form(&body))?.json()?;
        ensure!(
            super::scopes_granted(&tokens, self.book.permission()),
            "Directory permission missing"
        );
        let access = field(&tokens, "access_token")?;
        let principal = self.identity(&http, access)?;
        let token = Token {
            account: self.clone(),
            principal,
            client_id: id,
            secret,
            refresh: field(&tokens, "refresh_token")?.into(),
        };
        vault.save(&token)
    }
    fn principal(&self, who: &Value) -> Result<String> {
        let ms = self.book == Book::Microsoft;
        let verified = if ms {
            ["mail", "userPrincipalName"].iter().any(|k| {
                who[k]
                    .as_str()
                    .is_some_and(|e| e.eq_ignore_ascii_case(&self.email))
            })
        } else {
            who["email_verified"] == true && field(who, "email")?.eq_ignore_ascii_case(&self.email)
        };
        ensure!(verified, "Use the calendar's own account");
        Ok(field(who, if ms { "id" } else { "sub" })?.to_owned())
    }
    fn identity(&self, http: &Client, access: &str) -> Result<String> {
        let endpoint = if self.book == Book::Microsoft {
            "https://graph.microsoft.com/v1.0/me?$select=id,mail,userPrincipalName"
        } else {
            "https://openidconnect.googleapis.com/v1/userinfo"
        };
        let me = send(
            http.get(endpoint)
                .bearer_auth(access)
                .timeout(Duration::from_secs(6)),
        )?
        .json()?;
        self.principal(&me)
    }
    pub fn session(&self) -> Result<Session> {
        let (vault, _guard) = self.locked_vault()?;
        let token = vault
            .read::<Token>()?
            .context(DirectoryIssue::NotConnected)?;
        self.renew(
            token,
            |updated| vault.save(updated),
            |token| self.exchange(token),
        )
    }

    pub fn session_silently(
        &self,
        access: impl FnMut(&str, &str, SilentItem<'_>) -> Result<Vec<u8>>,
    ) -> Result<Session> {
        self.silent_with(access, |token| self.exchange(token))
    }

    fn silent_with(
        &self,
        mut access: impl FnMut(&str, &str, SilentItem<'_>) -> Result<Vec<u8>>,
        exchange: impl FnOnce(&Token) -> Result<(Client, Value)>,
    ) -> Result<Session> {
        let (vault, _guard) = self.locked_vault()?;
        let (token, snapshot) =
            vault.read_silently::<Token>(|name, key| access(name, key, SilentItem::Read))?;
        self.renew(
            token,
            |updated| vault.rotate_silently(snapshot, updated, access),
            exchange,
        )
    }

    fn exchange(&self, token: &Token) -> Result<(Client, Value)> {
        let svc = service(self.book.kind())?;
        let http = client()?;
        let mut body = vec![
            ("client_id", token.client_id.as_str()),
            ("grant_type", "refresh_token"),
            ("refresh_token", token.refresh.as_str()),
        ];
        if let Some(s) = token.secret.as_deref() {
            body.push(("client_secret", s));
        }
        let fresh = fresh_access(send(
            http.post(svc.token)
                .form(&body)
                .timeout(Duration::from_secs(8)),
        )?)?;
        ensure!(
            self.identity(&http, field(&fresh, "access_token")?)? == token.principal,
            "Directory account changed"
        );
        Ok((http, fresh))
    }

    fn renew(
        &self,
        mut token: Token,
        save: impl FnOnce(&Token) -> Result<()>,
        exchange: impl FnOnce(&Token) -> Result<(Client, Value)>,
    ) -> Result<Session> {
        ensure!(token.account == *self, "Account changed");
        let (http, fresh) = exchange(&token)?;
        let lifetime = fresh["expires_in"].as_u64().unwrap_or(3600).clamp(1, 86400);
        let access = field(&fresh, "access_token")?.to_owned();
        if let Some(new) = fresh["refresh_token"]
            .as_str()
            .filter(|v| !v.is_empty() && *v != token.refresh)
        {
            token.refresh = new.into();
            save(&token)?;
        }
        Ok(Session {
            http,
            access,
            book: self.book,
            owner: self.email.clone(),
            valid_until: Instant::now() + Duration::from_secs(lifetime.saturating_sub(30)),
            warm: false,
        })
    }
}
pub struct Session {
    http: Client,
    access: String,
    book: Book,
    warm: bool,
    owner: String,
    valid_until: Instant,
}
impl Session {
    /// Reuse a session only on its original account, and retry an unauthorized
    /// read once. Temporary provider errors never initiate OAuth or clear a grant.
    pub fn lookup(
        cache: &mut Option<Self>,
        directory: &Directory,
        q: &str,
        renew: impl FnOnce() -> Result<Self>,
    ) -> Result<Vec<Person>> {
        Self::lookup_with(cache, directory, q, renew, Self::search)
    }
    fn lookup_with(
        cache: &mut Option<Self>,
        directory: &Directory,
        q: &str,
        renew: impl FnOnce() -> Result<Self>,
        mut fetch: impl FnMut(&mut Self, &str) -> Result<Vec<Person>>,
    ) -> Result<Vec<Person>> {
        ensure!(valid_query(q), "Enter part of one name or address");
        let matches = |s: &Self| s.book == directory.book && s.owner == directory.email;
        if let Some(s) = cache
            .as_mut()
            .filter(|s| matches(s) && Instant::now() < s.valid_until)
        {
            match fetch(s, q) {
                Err(e) if e.downcast_ref::<DirectoryIssue>() == Some(&DirectoryIssue::Expired) => {}
                result => return result,
            }
        }
        *cache = None;
        let mut fresh = renew()?;
        ensure!(matches(&fresh), "Directory account changed");
        let hits = fetch(&mut fresh, q)?;
        *cache = Some(fresh);
        Ok(hits)
    }
    pub fn search(&mut self, query: &str) -> Result<Vec<Person>> {
        ensure!(valid_query(query), "Enter a name or part of one address");
        let url = self.book.endpoint();
        if self.book == Book::GoogleContacts && !self.warm {
            self.fetch(url, "")?;
            self.warm = true;
        }
        self.fetch(url, query)
    }
    fn fetch(&self, url: &str, q: &str) -> Result<Vec<Person>> {
        let req = self
            .http
            .get(url)
            .bearer_auth(&self.access)
            .timeout(Duration::from_secs(5));
        let req = match self.book {
            Book::GoogleContacts => req.query(&[
                ("query", q),
                ("readMask", "names,emailAddresses"),
                ("pageSize", "20"),
            ]),
            Book::Workspace => req.query(&[
                ("query", q),
                ("readMask", "names,emailAddresses"),
                ("pageSize", "25"),
                ("sources", "DIRECTORY_SOURCE_TYPE_DOMAIN_CONTACT"),
                ("sources", "DIRECTORY_SOURCE_TYPE_DOMAIN_PROFILE"),
            ]),
            Book::Microsoft => {
                let safe = q.replace('\'', "''");
                let filter = ["displayName", "givenName", "surname", "mail"]
                    .map(|key| format!("startsWith({key},'{safe}')"))
                    .join(" or ");
                req.query(&[
                    ("$filter", filter.as_str()),
                    ("$select", "displayName,mail"),
                    ("$top", "25"),
                ])
            }
        };
        let reply = send(req)?;
        if reply.status.as_u16() == 401 {
            return Err(DirectoryIssue::Expired.into());
        }
        let result = reply.json()?;
        decode(self.book, &result)
    }
}

fn decode(book: Book, response: &Value) -> Result<Vec<Person>> {
    let tag = match book {
        Book::Workspace => "people",
        Book::GoogleContacts => "results",
        Book::Microsoft => "value",
    };
    let empty = vec![];
    let people = match response.get(tag) {
        None if response.is_object()
            && response.get("error").is_none()
            && book != Book::Microsoft =>
        {
            &empty
        }
        Some(Value::Array(v)) => v,
        _ => anyhow::bail!("Incomplete search result"),
    };
    let mut hits = Vec::new();
    for person in people.iter().take(50) {
        let p = if book == Book::GoogleContacts {
            &person["person"]
        } else {
            person
        };
        let name = if book == Book::Microsoft {
            &p["displayName"]
        } else {
            &p["names"][0]["displayName"]
        };
        let name = name
            .as_str()
            .unwrap_or_default()
            .chars()
            .filter(|c| !c.is_control() && !invisible(*c))
            .take(120)
            .collect::<String>();
        let mut append = |s: &Value| {
            if let Some(email) = s.as_str().map(str::trim).filter(|s| valid_email(s)) {
                hits.push(Person {
                    name: name.clone(),
                    email: email.to_owned(),
                });
            }
        };
        if book == Book::Microsoft {
            append(&p["mail"])
        } else if let Some(list) = p["emailAddresses"].as_array() {
            for e in list.iter().take(8) {
                append(&e["value"]);
            }
        }
    }
    Ok(hits)
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::{Mock, json as reply};
    use serde_json::json;
    #[test]
    fn directory_sign_in_uses_an_independent_local_callback_and_account_choice() {
        for book in [Book::GoogleContacts, Book::Workspace] {
            let mut checked = false;
            let svc = service(book.kind()).unwrap();
            let result = browser_code(
                book.kind(),
                svc.authorize,
                &book.scope(),
                "fixture-client",
                |url| {
                    let url = url::Url::parse(url)?;
                    let params: std::collections::HashMap<_, _> =
                        url.query_pairs().into_owned().collect();
                    let redirect = url::Url::parse(&params["redirect_uri"])?;
                    assert_eq!(redirect.host_str(), Some("127.0.0.1"));
                    assert!(redirect.port().is_some());
                    assert_eq!(params["prompt"], "select_account consent");
                    assert_eq!(params["include_granted_scopes"], "false");
                    assert_eq!(params["code_challenge_method"], "S256");
                    assert_eq!(params["scope"], book.scope());
                    checked = true;
                    anyhow::bail!("No browser in fixture")
                },
            );
            assert!(checked && result.is_err());
        }
    }

    #[test]
    fn separate_verified_organizers_and_read_only_permissions() {
        let mut d = Directory {
            book: Book::Workspace,
            email: "owner@example.invalid".into(),
        };
        let mut who = json!({"email":"owner@example.invalid","email_verified":true,"sub":"one"});
        assert_eq!(d.principal(&who).unwrap(), "one");
        who["email_verified"] = json!(false);
        assert!(d.principal(&who).is_err());
        who["email_verified"] = json!(true);
        who["email"] = json!("elsewhere@example.invalid");
        assert!(d.principal(&who).is_err());
        d.book = Book::Microsoft;
        assert!(
            d.principal(&json!({"id":"one","mail":"other@example.invalid"}))
                .is_err()
        );
        assert!(
            d.principal(&json!({"id":"one","mail":"OWNER@example.invalid"}))
                .is_ok()
        );
        for b in [Book::Workspace, Book::GoogleContacts, Book::Microsoft] {
            let s = b.scope().to_lowercase();
            assert!(!s.contains("calendar") && !s.contains("write") && !s.contains("drive"));
        }
    }
    #[test]
    fn scoped_search_uses_only_one_endpoint_and_handles_multiple_addresses() {
        let person = json!({"names":[{"displayName":"Avery Lane"}],"emailAddresses":[{"value":"al@example.invalid"},{"value":"lane@example.invalid"},{"value":"a@b.invalid,other@b.invalid"}]});
        for (book, data) in [
            (Book::Workspace, json!({"people":[person]})),
            (Book::GoogleContacts, json!({"results":[{"person":person}]})),
            (
                Book::Microsoft,
                json!({"value":[{"displayName":"Avery Lane","mail":"al@example.invalid"},{"displayName":"Other","mail":null}]}),
            ),
        ] {
            let mock = Mock::new(book.kind(), vec![reply(data)]);
            let s = Session {
                http: mock.provider.api.client.clone(),
                access: "fixture".into(),
                owner: "owner@example.invalid".into(),
                valid_until: Instant::now() + Duration::from_secs(300),
                book,
                warm: false,
            };
            let rows = s.fetch(&mock.root, "O'Neil").unwrap();
            assert_eq!(rows.len(), if book == Book::Microsoft { 1 } else { 2 });
            assert_eq!(rows[0].name, "Avery Lane");
            let requests = mock.done();
            let req = &requests[0];
            assert_eq!(req.method, "GET");
            assert!(req.body.is_empty());
            assert_eq!(req.header("Authorization"), Some("Bearer fixture"));
            let url = url::Url::parse(&format!("http://localhost{}", req.path)).unwrap();
            let pairs: Vec<_> = url.query_pairs().collect();
            if book == Book::Microsoft {
                assert!(
                    pairs
                        .iter()
                        .any(|(k, v)| k == "$filter" && v.contains("O''Neil"))
                );
            } else {
                assert!(pairs.iter().any(|(k, v)| k == "query" && v == "O'Neil"));
                assert_eq!(
                    pairs.iter().filter(|(k, _)| k == "sources").count(),
                    if book == Book::Workspace { 2 } else { 0 }
                );
            }
        }
    }
    // Fixture builds must stop before opening the system vault, requesting
    // sign-in, or trying to redeem a directory grant.
    #[cfg(any(
        feature = "disposable-providers",
        feature = "google-coordination-pilot"
    ))]
    #[test]
    fn isolated_directories_refuse_credentials_before_any_callback() {
        for book in [Book::GoogleContacts, Book::Workspace, Book::Microsoft] {
            let directory = Directory {
                book,
                email: "host@example.invalid".into(),
            };
            let disabled = |e: anyhow::Error| {
                assert!(e.to_string().contains("credential changes are disabled"));
            };
            disabled(directory.credential_selector().unwrap_err());
            disabled(directory.locked_vault().err().unwrap());
            disabled(
                directory
                    .connect("fixture".into(), None, |_| panic!("opened a browser"))
                    .unwrap_err(),
            );
            disabled(
                directory
                    .silent_with(
                        |_, _, _| panic!("accessed a credential"),
                        |_| panic!("contacted a directory"),
                    )
                    .err()
                    .unwrap(),
            );
        }
    }

    #[cfg(not(any(
        feature = "disposable-providers",
        feature = "google-coordination-pilot"
    )))]
    #[test]
    fn preview_record_survives_cold_start_and_changed_build_on_the_same_account() {
        let d = Directory {
            book: Book::Workspace,
            email: "host@example.invalid".into(),
        };
        let id = format!("{:x}", Sha256::digest(b"Workspace:host@example.invalid"));
        let service = crate::GUEST_SERVICE;
        let version = uuid::Uuid::new_v4().to_string();
        let saved = serde_json::to_vec(
            &json!({"account":{"book":"Workspace","email":"host@example.invalid"},
            "principal":"invented","client_id":"demo","secret":null,"refresh":"fixture"}),
        )
        .unwrap();
        for _launch in ["cold", "changed-desktop"] {
            let selector = d.credential_selector().unwrap();
            assert_eq!(selector, (service, format!("{id}/current")));
            let mut reads = vec![];
            let (record, _): (Token, _) = d
                .vault()
                .unwrap()
                .read_silently(|name, key| {
                    assert_eq!(name, service);
                    reads.push(key.to_string());
                    if key == selector.1 {
                        return Ok(serde_json::to_vec(&json!({"version":version,"chunks":2}))?);
                    }
                    if key == format!("{id}/{version}/0") {
                        return Ok(saved[..40].to_vec());
                    }
                    assert_eq!(key, format!("{id}/{version}/1"));
                    Ok(saved[40..].to_vec())
                })
                .unwrap();
            assert_eq!(reads.len(), 3);
            assert!(record.account == d);
            assert_eq!(record.client_id, "demo");
        }
        let other = Directory {
            email: "different@example.invalid".into(),
            ..d.clone()
        };
        assert_ne!(
            other.credential_selector().unwrap(),
            d.credential_selector().unwrap()
        );
        let denied = d
            .session_silently(|_, _, _| Err(DirectoryIssue::Locked.into()))
            .err()
            .unwrap();
        assert_eq!(
            denied.downcast_ref::<DirectoryIssue>(),
            Some(&DirectoryIssue::Locked)
        );
    }

    #[cfg(not(any(
        feature = "disposable-providers",
        feature = "google-coordination-pilot"
    )))]
    fn assert_contender_waits(directory: &Directory) {
        let attempt = directory.silent_with(
            |_, _, _| panic!("contender reached the vault before the first operation finished"),
            |_| panic!("contender reached the provider"),
        );
        assert_eq!(
            attempt.err().unwrap().downcast_ref::<DirectoryIssue>(),
            Some(&DirectoryIssue::Busy)
        );
    }

    #[cfg(not(any(
        feature = "disposable-providers",
        feature = "google-coordination-pilot"
    )))]
    #[test]
    fn same_grant_cannot_be_redeemed_by_a_second_window() {
        let d = Directory {
            book: Book::Workspace,
            email: "host@example.invalid".into(),
        };
        let (_vault, guard) = d.locked_vault().unwrap();
        assert_contender_waits(&d);
        assert_contender_waits(&Directory {
            email: "HOST@example.invalid".into(),
            ..d.clone()
        });
        let _independent_account = Directory {
            email: "other@example.invalid".into(),
            ..d.clone()
        }
        .locked_vault()
        .unwrap();
        let _independent_source = Directory {
            book: Book::GoogleContacts,
            ..d.clone()
        }
        .locked_vault()
        .unwrap();
        drop(guard);
        let _recovered = d.locked_vault().unwrap();
    }

    #[cfg(not(any(
        feature = "disposable-providers",
        feature = "google-coordination-pilot"
    )))]
    #[test]
    fn silent_rotation_never_uses_an_interactive_vault_even_on_failure() {
        let directory = Directory {
            book: Book::Workspace,
            email: "host@example.invalid".into(),
        };
        let (service, current) = directory.credential_selector().unwrap();
        let prefix = current.strip_suffix("current").unwrap();
        let id = uuid::Uuid::new_v4().to_string();
        let old_key = format!("{prefix}{id}/0");
        let manifest = serde_json::to_vec(&json!({"version":id, "chunks":1})).unwrap();
        let original = serde_json::to_vec(&json!({
            "account":directory, "principal":"invented", "client_id":"sample",
            "secret":null,"refresh":"original"
        }))
        .unwrap();
        for case in [
            "success",
            "no_rotation",
            "add_locked",
            "write_locked",
            "rollback_locked",
            "read_locked",
            "changed",
            "cleanup_locked",
        ] {
            let mut db = std::collections::HashMap::from([
                (current.clone(), manifest.clone()),
                (old_key.clone(), original.clone()),
            ]);
            let mut creates = 0;
            let mut writes = 0;
            let mut deletes = 0;
            let rotated = "next".repeat(430);
            let result = directory.silent_with(
                |name, key, op| {
                    assert_eq!(name, service);
                    // Retry the actual silent entry point at every boundary, including
                    // the final pointer read, replacement, rollback and old chunk cleanup.
                    assert_contender_waits(&directory);
                    assert!(key.starts_with(prefix));
                    let locked = || anyhow::Error::new(DirectoryIssue::Locked);
                    match op {
                        SilentItem::Read => {
                            if case == "read_locked" {
                                return Err(locked());
                            }
                            if key == current && creates > 0 && case == "changed" {
                                return Ok(b"changed".to_vec());
                            }
                            return Ok(db[key].clone());
                        }
                        SilentItem::Add(value) => {
                            if creates == 1 && case == "add_locked" {
                                return Err(locked());
                            }
                            assert!((1..=1600).contains(&value.len()));
                            assert!(db.insert(key.to_string(), value.to_vec()).is_none());
                            creates += 1;
                        }
                        SilentItem::Replace(value) => {
                            assert_eq!(key, current);
                            if matches!(case, "write_locked" | "rollback_locked") {
                                return Err(locked());
                            }
                            assert_eq!(
                                db.insert(key.to_string(), value.to_vec()).unwrap(),
                                manifest
                            );
                            writes += 1;
                        }
                        SilentItem::Delete => {
                            assert_ne!(key, current);
                            if matches!(case, "cleanup_locked" | "rollback_locked") {
                                return Err(locked());
                            }
                            assert!(db.remove(key).is_some());
                            deletes += 1;
                        }
                    }
                    Ok(vec![])
                },
                |token| {
                    assert_contender_waits(&directory);
                    assert_eq!(token.refresh, "original");
                    let refreshed = if case == "no_rotation" {
                        "original"
                    } else {
                        &rotated
                    };
                    Ok((
                        client()?,
                        json!({"access_token":"invented", "refresh_token":refreshed}),
                    ))
                },
            );
            if case.ends_with("_locked") {
                assert_eq!(
                    result.err().unwrap().downcast_ref::<DirectoryIssue>(),
                    Some(&DirectoryIssue::Locked)
                );
            } else {
                assert_eq!(result.is_ok(), case != "changed");
            }
            let (readback, _): (Token, _) = directory
                .vault()
                .unwrap()
                .read_silently(|_, key| Ok(db[key].clone()))
                .unwrap();
            if matches!(case, "success" | "cleanup_locked") {
                assert_eq!(readback.refresh, rotated);
                assert_eq!((creates, writes), (2, 1));
                assert_eq!(deletes, usize::from(case == "success"));
                assert_eq!(db.contains_key(&old_key), case == "cleanup_locked");
                let next = directory
                    .silent_with(
                        |_, key, op| {
                            assert!(matches!(op, SilentItem::Read));
                            Ok(db[key].clone())
                        },
                        |saved| {
                            assert_eq!(saved.refresh, rotated);
                            Ok((client()?, json!({"access_token":"following"})))
                        },
                    )
                    .unwrap();
                assert_eq!(next.access, "following");
                assert_eq!(db.len(), if case == "success" { 3 } else { 4 });
            } else if case == "rollback_locked" {
                // Access was denied even for removing unreferenced staged chunks.
                // Only the old grant may be selected when the vault opens again.
                assert_eq!(readback.refresh, "original");
                assert_eq!((creates, writes, deletes, db.len()), (2, 0, 0, 4));
            } else {
                assert_eq!(readback.refresh, "original");
                assert_eq!((db.len(), writes, creates), (2, 0, deletes));
                if matches!(case, "no_rotation" | "read_locked") {
                    assert_eq!(creates, 0);
                }
            }
        }
    }

    #[test]
    fn stale_directory_session_refreshes_once_without_auth_or_cross_account_search() {
        let directory = Directory {
            book: Book::Workspace,
            email: "host@example.invalid".into(),
        };
        let make = |value: &str| Session {
            book: Book::Workspace,
            owner: directory.email.clone(),
            warm: false,
            valid_until: Instant::now() + Duration::from_secs(300),
            http: client().unwrap(),
            access: value.into(),
        };
        let mock = Mock::new(
            directory.book.kind(),
            vec![
                crate::tests::Response(401, "{}".into(), vec![]),
                reply(
                    json!({"people":[{"names":[{"displayName":"Avery Lane"}],"emailAddresses":[{"value":"avery@example.invalid"}]}]}),
                ),
            ],
        );
        let mut cache = Some(make("old"));
        let rows = Session::lookup_with(
            &mut cache,
            &directory,
            "Avery",
            || Ok(make("new")),
            |s, q| s.fetch(&mock.root, q),
        )
        .unwrap();
        assert_eq!(rows.len(), 1);
        let reqs = mock.done();
        assert_eq!(reqs.len(), 2);
        assert_eq!(reqs[0].header("Authorization"), Some("Bearer old"));
        assert_eq!(reqs[1].header("Authorization"), Some("Bearer new"));
        let mut attempts = 0;
        assert!(
            Session::lookup_with(
                &mut cache,
                &directory,
                "Avery",
                || Ok(make("newer")),
                |_, _| {
                    attempts += 1;
                    Err(DirectoryIssue::Expired.into())
                }
            )
            .is_err()
        );
        assert_eq!(attempts, 2);
        assert!(cache.is_none());
        for stale_owner in [true, false] {
            let mut old = make("stale");
            if stale_owner {
                old.owner = "second@example.invalid".into()
            } else {
                old.valid_until = Instant::now();
            }
            cache = Some(old);
            Session::lookup_with(
                &mut cache,
                &directory,
                "Avery",
                || Ok(make("fresh")),
                |s, _| {
                    assert_eq!(s.access, "fresh");
                    Ok(vec![])
                },
            )
            .unwrap();
        }
        assert!(
            Session::lookup_with(
                &mut cache,
                &directory,
                "Avery",
                || panic!("network failures must not reconnect"),
                |_, _| anyhow::bail!("temporarily offline")
            )
            .is_err()
        );
        assert!(cache.is_some());
    }

    #[test]
    fn expired_grant_and_network_errors_need_different_actions() {
        for (code, error, reconnect) in [
            (400, "invalid_grant", true),
            (400, "interaction_required", true),
            (401, "invalid_client", false),
            (429, "throttled", false),
            (503, "unavailable", false),
        ] {
            let value = crate::http::Reply {
                status: reqwest::StatusCode::from_u16(code).unwrap(),
                etag: None,
                location: None,
                body: serde_json::to_vec(&json!({"error":error})).unwrap(),
            };
            assert_eq!(
                fresh_access(value)
                    .unwrap_err()
                    .downcast_ref::<DirectoryIssue>()
                    == Some(&DirectoryIssue::Reconnect),
                reconnect
            );
        }
    }

    #[test]
    fn reject_invitation_lists_and_unsafe_addresses_before_lookup() {
        for text in [
            "x",
            "one@a.invalid, two",
            "one@a.invalid two",
            "a;selected",
            "a\nb",
            "a@x@y",
            "a\u{202e}b",
        ] {
            assert!(!valid_query(text));
        }
        for text in ["first last", "o'neil", "a@b", "林一"] {
            assert!(valid_query(text));
        }
        for text in [
            "one",
            "Name <a@b.invalid>",
            "a@b.invalid;c@d.invalid",
            "a@b.invalid\n",
            "a@@b.invalid",
            "a@b.",
            "a@b..invalid",
            "a\u{202e}@b.invalid",
        ] {
            assert!(!valid_email(text));
        }
        assert!(valid_email("a+tag@b.invalid"));
        assert!(decode(Book::Workspace, &json!({"error":{}})).is_err());
    }
}
