//! A private, owner-paired Google document serves as a revision-checked authority.
mod dispatch;
pub(super) mod workers;
use super::{
    Envelope, Request, authority,
    client::{Client, database},
    snapshot::{self, Snapshot},
};
use crate::store::Store;
use anyhow::{Context, Result, bail, ensure};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use calendar_sync_core::fingerprint;
use calendar_sync_providers::google_coordination::{self as api, Documents, WriteOutcome};
use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    io::{self, IsTerminal},
    path::Path,
    time::Duration,
};

#[derive(Clone, Serialize, Deserialize, PartialEq)]
pub(super) struct Binding {
    vault: String,
    owner: String,
    document: String,
    key: String,
}
fn id_ok(s: &str) -> bool {
    (1..=256).contains(&s.len())
        && s.bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"-_".contains(&c))
}
fn hash_ok(s: &str) -> bool {
    s.len() == 64
        && s.bytes()
            .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
}
impl Binding {
    pub(super) fn group_fingerprint(&self) -> String {
        fingerprint(&["google-coordination-group-v1", &self.owner, &self.document])
    }
    pub(super) fn matches_profile(&self, store: &Store) -> Result<bool> {
        Ok(self.vault == vault(store)?
            && get(store, "google_coord_owner")?.as_deref() == Some(self.owner.as_str()))
    }
    fn verify(&self) -> Result<Vec<u8>> {
        ensure!(
            id_ok(&self.document) && hash_ok(&self.owner) && hash_ok(&self.vault),
            "Invalid Google pairing details"
        );
        let key = URL_SAFE_NO_PAD
            .decode(&self.key)
            .ok()
            .filter(|k| k.len() == 32)
            .context("Invalid Google pairing key")?;
        Ok(key)
    }
    fn associated(&self) -> String {
        format!(
            "synthesis-calendar-sync/google/1/{}/{}",
            self.owner, self.document
        )
    }
    fn pairing(&self) -> String {
        format!("SCSG1.{}.{}.{}", self.document, self.owner, self.key)
    }
    fn parse(vault: String, text: &str) -> Result<Self> {
        let parts: Vec<_> = text.split('.').collect();
        ensure!(
            parts.len() == 4 && parts[0] == "SCSG1",
            "Enter the complete private Google pairing code"
        );
        let b = Self {
            vault,
            document: parts[1].into(),
            owner: parts[2].into(),
            key: parts[3].into(),
        };
        b.verify()?;
        Ok(b)
    }
}
fn get(store: &Store, key: &str) -> Result<Option<String>> {
    Ok(store
        .db()
        .query_row("SELECT value FROM settings WHERE key=?1", [key], |r| {
            r.get(0)
        })
        .optional()?)
}
fn set(store: &Store, key: &str, value: &str) -> Result<()> {
    store.db().execute(
        "INSERT INTO settings VALUES(?1,?2) ON CONFLICT(key) DO UPDATE SET value=excluded.value",
        params![key, value],
    )?;
    Ok(())
}
fn vault(store: &Store) -> Result<String> {
    let namespace = get(store, "vault_namespace")?.context("Missing local profile identity")?;
    Ok(fingerprint(&["google-coordination-v1", &namespace]))
}
fn owner(docs: &Documents) -> Result<String> {
    Ok(fingerprint(&[
        "google-coordination-owner-v1",
        &docs.owner()?,
    ]))
}
pub(super) fn signed_in(store: &Store) -> Result<bool> {
    Ok(get(store, "google_coord_owner")?.is_some())
}
pub(super) fn sign_in(
    store: &Store,
    client_id: Option<String>,
    secret_stdin: bool,
    manual_browser: bool,
) -> Result<Value> {
    let _lock = store.lock()?;
    ensure!(
        Client::load(store)?.is_none_or(|c| c.binding().is_some()),
        "This profile already uses another coordination option"
    );
    let vault = vault(store)?;
    let launch = |url: &str| {
        if manual_browser {
            use std::io::Write;
            writeln!(io::stderr().lock(), "{url}")?;
            Ok(())
        } else {
            crate::open_auth_browser(url)
        }
    };
    if client_id.is_none() && !secret_stdin && signed_in(store)? {
        api::reconnect(&vault, launch)?;
    } else {
        let default = option_env!("SCS_GOOGLE_CLIENT_ID").filter(|s| !s.is_empty());
        let id=client_id.as_deref().or(default).filter(|s|!s.is_empty()).context("This build needs a Google desktop OAuth client ID. Enter the ID from the app registration with Drive and Docs enabled.")?;
        let entered = crate::secret(secret_stdin, false)?;
        let secret = entered
            .as_deref()
            .or(option_env!("SCS_GOOGLE_DESKTOP_SECRET").filter(|_| Some(id) == default));
        api::sign_in(&vault, id, secret, launch)?;
    }
    let account = owner(&Documents::open(&vault)?)?;
    ensure!(
        get(store, "google_coord_owner")?.is_none_or(|old| old == account),
        "Reconnect the original Google coordination account"
    );
    set(store, "google_coord_owner", &account)?;
    super::status(store)
}
fn connected(store: &Store) -> Result<(String, String, Documents)> {
    let account = get(store, "google_coord_owner")?
        .context("Sign in to Google for device coordination first")?;
    let vault = vault(store)?;
    let docs = Documents::open(&vault)?;
    ensure!(
        owner(&docs)? == account,
        "Reconnect the original Google account used for coordination"
    );
    Ok((vault, account, docs))
}
fn device_secret(store: &Store) -> Result<String> {
    if let Some(secret) = get(store, "google_coord_identity")? {
        return Ok(secret);
    }
    let value = authority::nonce()?;
    set(store, "google_coord_identity", &value)?;
    Ok(value)
}
#[derive(Serialize, Deserialize)]
struct Setup {
    id: String,
    key: String,
    name: String,
    seconds: u32,
    attempted: bool,
    document: Option<String>,
    initial_revision: Option<String>,
}
impl Setup {
    fn save(&self, store: &Store) -> Result<()> {
        set(store, "google_coord_setup", &serde_json::to_string(self)?)
    }
}
pub(super) fn create(store: &Store, device: &str, seconds: u32) -> Result<Value> {
    let _lock = store.lock()?;
    authority::name(device)?;
    if let Some(c) = Client::load(store)? {
        ensure!(
            c.device == device && c.binding().is_some(),
            "This profile already belongs to a device group"
        );
        return c.status();
    }
    let (vault, account, docs) = connected(store)?;
    let mut setup = if let Some(text) = get(store, "google_coord_setup")? {
        serde_json::from_str(&text)?
    } else {
        Setup {
            id: authority::nonce()?,
            key: URL_SAFE_NO_PAD.encode(authority::random::<32>()?),
            name: device.into(),
            seconds,
            attempted: false,
            document: None,
            initial_revision: None,
        }
    };
    ensure!(
        setup.name == device && setup.seconds == seconds,
        "Resume the original device name and lease duration to finish setup"
    );
    setup.save(store)?;
    let document = match &setup.document {
        Some(id) => id.clone(),
        None => {
            let id = if setup.attempted {
                docs.recover_create(&setup.id)?
            } else {
                let setup_id = setup.id.clone();
                let result = docs.create_with_intent(&setup_id, || {
                    setup.attempted = true;
                    setup.save(store)
                });
                if let Err(e) = &result
                    && api::definite_create_rejection(e)
                {
                    setup.attempted = false;
                    setup.save(store)?;
                }
                result?
            };
            setup.document = Some(id.clone());
            setup.save(store)?;
            id
        }
    };
    let binding = Binding {
        vault,
        owner: account,
        document,
        key: setup.key.clone(),
    };
    let secret = device_secret(store)?;
    let c = Client::google_candidate(store, device, &secret, binding);
    // Retry an interrupted first write only against the exact blank revision discovered
    // at creation. An emptied or restored document has a different Google revision.
    let mut initial_revision = |revision: &str| {
        if let Some(first) = &setup.initial_revision {
            ensure!(
                first == revision,
                "The originally blank Google document was modified. Restore its latest valid coordination revision."
            );
            return Ok(());
        }
        setup.initial_revision = Some(revision.to_owned());
        setup.save(store)
    };
    transact(
        &store.dir,
        c.binding().context("Missing Google group")?,
        Envelope {
            device: device.into(),
            secret,
            request: Request::Register { seconds },
        },
        Some(&mut initial_revision),
    )?;
    c.install()?;
    store
        .db()
        .execute("DELETE FROM settings WHERE key='google_coord_setup'", [])?;
    c.status()
}
pub(super) fn join(store: &Store, device: &str) -> Result<Value> {
    let _lock = store.lock()?;
    authority::name(device)?;
    let code = if io::stdin().is_terminal() {
        rpassword::prompt_password("Private Google pairing code: ")?
    } else {
        crate::secret(true, true)?.context("A pairing code is required")?
    };
    let (vault, account, _) = connected(store)?;
    let binding = Binding::parse(vault, code.trim())?;
    ensure!(
        binding.owner == account,
        "Use the Google account paired with this group"
    );
    if let Some(c) = Client::load(store)? {
        ensure!(
            c.device == device && c.binding() == Some(&binding),
            "This profile already belongs to a different device or authority"
        );
        return c.status();
    }
    let c = Client::google_candidate(store, device, &device_secret(store)?, binding);
    c.google_register(900)?;
    c.install()?;
    c.status()
}
pub(super) fn pair(store: &Store) -> Result<Value> {
    let c = Client::load(store)?.context("Create or join the Google coordination group first")?;
    let b = c
        .binding()
        .context("This profile uses another coordination option")?;
    ensure!(
        c.status()?["can_pair"] == true,
        "Reveal the pairing code from the enrolled computer responsible for this group"
    );
    Ok(json!({"pairing_code":b.pairing()}))
}

// A local monotonic checkpoint detects Google Doc restores already observed by this device.
// Never use the checkpoint to elect a writer or authorize an offline calendar operation.
fn checkpoint(dir: &Path, b: &Binding, sequence: i64, content: &str) -> Result<()> {
    let db = database(dir)?;
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS google_checkpoint(
            document TEXT PRIMARY KEY,sequence INTEGER NOT NULL,digest TEXT NOT NULL)",
    )?;
    let digest = fingerprint(&[content]);
    let advanced = db.execute(
        "INSERT INTO google_checkpoint VALUES(?1,?2,?3)
         ON CONFLICT(document) DO UPDATE SET sequence=excluded.sequence,digest=excluded.digest
         WHERE excluded.sequence>google_checkpoint.sequence OR
            (excluded.sequence=google_checkpoint.sequence AND excluded.digest=google_checkpoint.digest)",
        params![b.document, sequence, digest],
    )?;
    ensure!(
        advanced == 1,
        "Google returned an older or conflicting coordination history. Sync paused. Restore the latest document revision."
    );
    Ok(())
}
pub(super) fn call(dir: &Path, b: &Binding, e: Envelope) -> Result<Value> {
    transact(dir, b, e, None)
}
// The usual writer stays below Google's per-user Docs write rate while catching
// up on many new events. This clock only paces requests. Ownership uses Google time.
#[cfg(not(feature = "disposable-providers"))]
mod pacing {
    use std::{
        sync::Mutex,
        thread,
        time::{Duration, Instant},
    };
    static PREVIOUS: Mutex<Option<Instant>> = Mutex::new(None);
    pub(super) fn wait_before_read() {
        let previous = *PREVIOUS.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(last) = previous {
            thread::sleep(Duration::from_millis(1_250).saturating_sub(last.elapsed()));
        }
    }
    pub(super) fn sending() {
        *PREVIOUS.lock().unwrap_or_else(|e| e.into_inner()) = Some(Instant::now());
    }
}
fn pacing_delay() {
    #[cfg(not(feature = "disposable-providers"))]
    pacing::wait_before_read();
}
fn pacing_send() {
    #[cfg(not(feature = "disposable-providers"))]
    pacing::sending();
}
type InitializeDocument<'a> = Option<&'a mut dyn FnMut(&str) -> Result<()>>;
fn transact(
    dir: &Path,
    b: &Binding,
    e: Envelope,
    mut initialize: InitializeDocument<'_>,
) -> Result<Value> {
    let raw = b.verify()?;
    let aad = b.associated();
    let docs = Documents::open(&b.vault)?;
    ensure!(
        owner(&docs)? == b.owner,
        "The paired Google account differs from the signed-in account"
    );
    let group = dispatch::Group {
        dir,
        binding: b,
        docs: &docs,
        key: &raw,
        aad: aad.as_bytes(),
    };
    // A status request cannot initiate settlement. Leave pending dispatches
    // visible to the authorized worker until its next reconciliation.
    if !matches!(
        e.request,
        Request::Status | Request::RetirementEvidence { .. }
    ) {
        group.settle()?;
    }
    let op = authority::nonce()?;
    let read_only = matches!(
        e.request,
        Request::Status
            | Request::PullConfig
            | Request::Journal { .. }
            | Request::RetirementEvidence { .. }
    );
    for attempt in 0..7 {
        if !read_only {
            pacing_delay();
        }
        docs.verify_home(&b.document)?;
        let old = docs.read(&b.document)?;
        let bootstrap = old.text.is_empty()
            && initialize.is_some()
            && matches!(e.request, Request::Register { .. });
        let mut state = if bootstrap {
            Snapshot::empty()?
        } else {
            let s = snapshot::decode(&old.text, &raw, aad.as_bytes())?;
            checkpoint(dir, b, s.sequence, &old.text)?;
            s
        };
        let mut db = state.database()?;
        if let Some(workers) = &state.workers {
            ensure!(
                matches!(e.request, Request::Status),
                "This group is dedicated to the paired Mac jobs. Use their joint controls."
            );
            let current = authority::apply(&mut db, None, e, Some(old.server_time))?;
            return workers.public_status(current, old.server_time);
        }
        let mut result = authority::apply(&mut db, None, e.clone(), Some(old.server_time))?;
        if bootstrap {
            result = authority::apply(
                &mut db,
                None,
                Envelope {
                    device: e.device.clone(),
                    secret: e.secret.clone(),
                    request: Request::Enroll {
                        name: e.device.clone(),
                    },
                },
                Some(old.server_time),
            )?;
        }
        if let Request::Dispatch { token, .. } = &e.request {
            db.execute(
                "INSERT INTO dispatch_proofs(token,operation) VALUES(?1,?2)",
                params![token, op],
            )?;
        }
        if read_only || !state.record(&db, &op)? {
            return Ok(result);
        }
        let next = snapshot::encode(&state, &raw, aad.as_bytes())?;
        // Keep room to finish in-flight requests and hand back before the document reaches its limit.
        ensure!(
            !matches!(e.request, Request::Reserve { .. })
                || next.len() <= snapshot::MAX_TEXT * 9 / 10,
            "The Google coordination document is near capacity. New calendar operations are paused."
        );
        if bootstrap && let Some(mark) = initialize.as_mut() {
            mark(&old.revision)?;
        }
        pacing_send();
        let outcome = docs.replace(&b.document, &old, &next)?;
        if outcome == WriteOutcome::Stale {
            std::thread::sleep(Duration::from_millis(15 * (attempt + 1)));
            continue;
        }
        if matches!(e.request, Request::Dispatch { .. }) {
            // A successful ACK can itself be delayed across an election. Read the
            // current fence and the exact permit before the calendar adapter sees it.
            group
                .confirm(&e, &op)
                .map_err(|err| group.unsent(&e, &op, err))?;
        } else if outcome == WriteOutcome::Applied {
            checkpoint(dir, b, state.sequence, &next)?;
        } else {
            let (_, actual) = group.read().context(
                "Google did not confirm the write and readback is unavailable. Sync paused.",
            )?;
            ensure!(
                actual.contains(&op),
                "The Google coordination write could not be confirmed. Sync paused without reissuing the write."
            );
        }
        return Ok(result);
    }
    bail!("Google coordination kept changing. Sync paused until a fresh ownership check.")
}
