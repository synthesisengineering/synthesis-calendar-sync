use super::{
    Envelope, Fence, Intent, Journal, Kind, Pending, Request, RetirementEvidence,
    client::private_file,
};
use anyhow::{Context, Result, ensure};
use calendar_sync_core::{Tracked, fingerprint};
use ring::{
    aead,
    rand::{SecureRandom, SystemRandom},
};
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use serde::{Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
use std::{fs, io::Write, path::Path, time::Duration};

pub(super) fn name(name: &str) -> Result<()> {
    ensure!(
        !name.is_empty()
            && name.len() <= 64
            && name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"_.- ".contains(&b))
            && name.trim() == name,
        "Use a device name of up to 64 letters, numbers, spaces, hyphens or underscores"
    );
    Ok(())
}
pub(super) fn random<const N: usize>() -> Result<[u8; N]> {
    let mut bytes = [0; N];
    SystemRandom::new()
        .fill(&mut bytes)
        .map_err(|_| anyhow::anyhow!("Operating system randomness unavailable"))?;
    Ok(bytes)
}
pub(super) fn nonce() -> Result<String> {
    Ok(random::<32>()?.iter().map(|b| format!("{b:02x}")).collect())
}
// Local and SSH authorities seal individual SQLite records. The Google authority
// holds SQLite only in memory and authenticates and encrypts the entire snapshot.
enum JournalCipher {
    Local(Box<aead::LessSafeKey>),
    EncryptedSnapshot,
}
fn key(dir: Option<&Path>, tx: &Transaction<'_>) -> Result<JournalCipher> {
    let Some(dir) = dir else {
        return Ok(JournalCipher::EncryptedSnapshot);
    };
    let path = dir.join("authority-journal.key");
    if !path.try_exists()? {
        let records: i64 = tx.query_row(
            "SELECT (SELECT COUNT(*) FROM pending)+(SELECT COUNT(*) FROM confirmed)",
            [],
            |r| r.get(0),
        )?;
        ensure!(
            records == 0,
            "Restore the authority journal key from the owner's backup"
        );
        let mut options = fs::OpenOptions::new();
        options.create_new(true).write(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options.open(&path)?;
        file.write_all(&random::<32>()?)?;
        file.sync_all()?;
    }
    private_file(&path)?;
    Ok(JournalCipher::Local(Box::new(aead::LessSafeKey::new(
        aead::UnboundKey::new(&aead::AES_256_GCM, &fs::read(path)?)
            .map_err(|_| anyhow::anyhow!("Invalid authority journal key"))?,
    ))))
}
fn seal<T: Serialize>(key: &JournalCipher, identity: &str, value: &T) -> Result<Vec<u8>> {
    let mut data = serde_json::to_vec(value)?;
    let JournalCipher::Local(key) = key else {
        return Ok(data);
    };
    let nonce = random::<12>()?;
    key.seal_in_place_append_tag(
        aead::Nonce::assume_unique_for_key(nonce),
        aead::Aad::from(identity.as_bytes()),
        &mut data,
    )
    .map_err(|_| anyhow::anyhow!("Could not encrypt authority journal"))?;
    let mut out = nonce.to_vec();
    out.extend(data);
    Ok(out)
}
fn open<T: DeserializeOwned>(key: &JournalCipher, identity: &str, mut data: Vec<u8>) -> Result<T> {
    let JournalCipher::Local(key) = key else {
        return Ok(serde_json::from_slice(&data)?);
    };
    ensure!(data.len() >= 28, "Truncated encrypted authority record");
    let nonce = aead::Nonce::try_assume_unique_for_key(&data[..12])
        .map_err(|_| anyhow::anyhow!("Invalid journal nonce"))?;
    let plain = key
        .open_in_place(nonce, aead::Aad::from(identity.as_bytes()), &mut data[12..])
        .map_err(|_| anyhow::anyhow!("Authority journal authentication failed"))?;
    Ok(serde_json::from_slice(plain)?)
}
struct State {
    holder: Option<String>,
    generation: i64,
    expires: i64,
    last: Option<i64>,
    gap: Option<i64>,
    last_gap: Option<i64>,
    conflict: Option<String>,
    policy: Option<String>,
    observing: bool,
    seconds: i64,
}
fn state(tx: &Transaction<'_>) -> Result<State> {
    Ok(tx.query_row("SELECT holder,generation,expires,last_progress,gap_since,last_gap_seconds,conflict,policy,observing,seconds FROM leadership WHERE id=1",[],|r|Ok(State{
    holder:r.get(0)?,generation:r.get(1)?,expires:r.get(2)?,last:r.get(3)?,gap:r.get(4)?,last_gap:r.get(5)?,conflict:r.get(6)?,policy:r.get(7)?,observing:r.get(8)?,seconds:r.get(9)?}))?)
}
fn enrolled(tx: &Transaction<'_>, id: &str) -> Result<bool> {
    Ok(tx
        .query_row("SELECT enrolled FROM devices WHERE name=?1", [id], |r| {
            r.get(0)
        })
        .optional()?
        .unwrap_or(false))
}
/// Attempts count at dispatch, including lost replies and explicit rejections.
/// Only the authority clock advances this rolling window.
fn attempts(tx: &Transaction<'_>, now: i64) -> Result<Value> {
    let mut total = 0;
    let mut retirements = 0;
    let mut by_destination = serde_json::Map::new();
    let mut stmt=tx.prepare("SELECT destination,SUM(1-retired),SUM(retired) FROM write_attempts WHERE sent>?1 GROUP BY destination")?;
    let mut records = stmt.query([now - 600])?;
    while let Some(row) = records.next()? {
        let count: i64 = row.get(1)?;
        total += count;
        retirements += row.get::<_, i64>(2)?;
        by_destination.insert(row.get(0)?, json!(count));
    }
    Ok(json!({"total":total,"retirements":retirements,"destinations":by_destination}))
}
fn count_attempt(
    tx: &Transaction<'_>,
    cipher: &JournalCipher,
    intent: &Intent,
    token: &str,
    policy: &str,
    now: i64,
) -> Result<()> {
    let body: Vec<u8> = tx.query_row("SELECT body FROM portable WHERE id=1", [], |r| r.get(0))?;
    let snapshot: Value = open(cipher, policy, body)?;
    let destination = if let Some(routes) = snapshot["routes"].as_array() {
        let raw = routes
            .iter()
            .find(|route| route["id"] == intent.route)
            .context("The approved direction is missing")?;
        let route: calendar_sync_core::Route = serde_json::from_value(raw.clone())?;
        ensure!(
            route.protected() && intent.mirror.key.starts_with(&route.prefix()),
            "The destination marker does not match the current direction"
        );
        ensure!(
            route.enabled != matches!(intent.kind, Kind::Retire),
            "The requested action does not match the active direction"
        );
        fingerprint(&["destination-budget", &route.to.account, &route.to.calendar])
    } else {
        // The isolated authority harness has no accounts or provider connections.
        ensure!(cfg!(test), "The authority lacks a verified route snapshot");
        intent.route.clone()
    };
    if matches!(intent.kind, Kind::Redact | Kind::Retire) {
        return Ok(());
    }
    tx.execute("DELETE FROM write_attempts WHERE sent<=?1", [now - 600])?;
    let usage = attempts(tx, now)?;
    let retired = matches!(intent.kind, Kind::Delete);
    ensure!(
        if retired {
            usage["retirements"].as_i64().unwrap_or(2) < 2
        } else {
            usage["total"].as_i64().unwrap_or(12) < 12
                && usage["destinations"][&destination].as_i64().unwrap_or(0) < 5
        },
        "Ten-minute write allowance reached. Review the remaining changes"
    );
    tx.execute(
        "INSERT INTO write_attempts VALUES(?1,?2,?3,?4)",
        params![token, destination, now, retired],
    )?;
    Ok(())
}
fn status(tx: &Transaction<'_>, device: &str, now: i64) -> Result<Value> {
    let s = state(tx)?;
    let eligible = enrolled(tx, device)?;
    let owner: Option<String> = tx
        .query_row("SELECT name FROM policy_owner WHERE id=1", [], |r| r.get(0))
        .optional()?;
    let can_configure = eligible
        && (s.holder.as_deref() == Some(device) && s.expires > now
            || s.holder.is_none() && owner.as_deref().is_none_or(|v| v == device));
    let role = if !eligible {
        "viewer"
    } else if s.holder.as_deref() == Some(device) && s.expires > now {
        "writer"
    } else {
        "standby"
    };
    let pending: i64 = tx.query_row("SELECT COUNT(*) FROM pending", [], |r| r.get(0))?;
    let issued: i64 = tx.query_row("SELECT COUNT(*) FROM pending WHERE issued=1", [], |r| {
        r.get(0)
    })?;
    let devices = tx
        .prepare("SELECT name,enrolled FROM devices ORDER BY name")?
        .query_map([], |r| {
            Ok(json!({"device":r.get::<_,String>(0)?,"enrolled":r.get::<_,bool>(1)?}))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(
        json!({"attached":true,"can_configure":can_configure,"device":device,"role":role,"enrolled":eligible,"holder":s.holder,"generation":s.generation,
        "expires":s.expires,"last_progress":s.last,"gap_since":s.gap,"last_gap_seconds":s.last_gap,"authority_time":now,"lease_seconds":s.seconds,
        "conflict":s.conflict.as_deref().map(serde_json::from_str::<Value>).transpose()?,"policy":s.policy,"observing":s.observing,
        "pending":pending,"in_flight":issued,"settling":s.observing && issued>0,"devices":devices,
        "write_attempts":attempts(tx,now)?}),
    )
}
fn validate(s: &State, device: &str, f: &Fence, now: i64) -> Result<()> {
    ensure!(
        !s.observing,
        "The shared authority is observing; provider writes are disabled"
    );
    ensure!(
        s.holder.as_deref() == Some(device) && s.generation == f.generation && s.expires > now,
        "This write lease expired or belongs to another generation"
    );
    ensure!(
        s.policy.as_deref() == Some(f.policy.as_str()),
        "The approved configuration changed during this pass"
    );
    Ok(())
}
fn validate_readback(
    tx: &Transaction<'_>,
    s: &State,
    device: &str,
    f: &Fence,
    now: i64,
) -> Result<()> {
    if s.observing {
        ensure!(
            enrolled(tx, device)?
                && s.generation == f.generation
                && s.policy.as_deref() == Some(f.policy.as_str()),
            "Read-only settlement requires the enrolled device, current generation and matching approved policy"
        );
        Ok(())
    } else {
        validate(s, device, f, now)
    }
}
fn can_publish(
    tx: &Transaction<'_>,
    s: &State,
    device: &str,
    expected: Option<&str>,
    now: i64,
) -> Result<()> {
    ensure!(
        enrolled(tx, device)?,
        "Enroll this computer before publishing a shared write policy"
    );
    ensure!(
        s.holder.is_none() || (s.holder.as_deref() == Some(device) && s.expires > now),
        "Only the current syncing computer can replace the approved policy"
    );
    if s.holder.is_none() {
        let owner: Option<String> = tx
            .query_row("SELECT name FROM policy_owner WHERE id=1", [], |r| r.get(0))
            .optional()?;
        ensure!(
            owner.as_deref().is_none_or(|value| value == device),
            "Only the last syncing computer can resume a shared observation"
        );
    }
    ensure!(
        s.policy.as_deref() == expected,
        "A newer shared policy exists. Review and restore it before publishing."
    );
    Ok(())
}
fn inspect(
    tx: &Transaction<'_>,
    cipher: &JournalCipher,
    key: &str,
    token: &str,
) -> Result<Pending> {
    let (id, issued, body): (String, bool, Vec<u8>) = tx
        .query_row(
            "SELECT token,issued,body FROM pending WHERE key=?1",
            [key],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?
        .context("The write reservation is no longer open")?;
    ensure!(id == token, "A different operation owns this key");
    Ok(Pending {
        token: id,
        intent: open(cipher, key, body)?,
        issued,
    })
}
// Keep the origin beside the destination proof, inside the same authenticated
// record. Public projections, provider payloads and retirement receipts still
// use Tracked alone. Old receipts with no origin need a fresh source sighting.
#[derive(Serialize, serde::Deserialize)]
struct SealedReceipt {
    #[serde(flatten)]
    tracked: Tracked,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    source_remote: Option<String>,
}
fn track(
    tx: &Transaction<'_>,
    cipher: &JournalCipher,
    route: &str,
    key: &str,
    result: Option<&Tracked>,
    source_remote: Option<&str>,
) -> Result<()> {
    if let Some(t) = result {
        tx.execute("DELETE FROM tombstones WHERE key=?1", [key])?;
        ensure!(
            t.mirror.key == key && !t.receipt.id.is_empty() && !t.receipt.etag.is_empty(),
            "Invalid owned readback"
        );
        let record = SealedReceipt {
            tracked: t.clone(),
            source_remote: source_remote.map(str::to_owned),
        };
        tx.execute("INSERT INTO confirmed(key,route,body) VALUES(?1,?2,?3) ON CONFLICT(key) DO UPDATE SET body=excluded.body",params![key,route,seal(cipher,key,&record)?])?;
    } else {
        tx.execute(
            "INSERT OR REPLACE INTO tombstones VALUES(?1,?2)",
            params![key, route],
        )?;
        tx.execute("DELETE FROM confirmed WHERE key=?1", [key])?;
    }
    Ok(())
}
fn valid_route(id: &str) -> bool {
    id.len() == 24
        && id
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}
fn identity(route: &str, key: &str) -> Result<()> {
    ensure!(
        valid_route(route)
            && key
                .strip_prefix(&format!("scs1-{route}-"))
                .or_else(|| key
                    .strip_prefix("scs2-")?
                    .split_once('-')
                    .filter(|(p, _)| valid_route(p))
                    .map(|(_, suffix)| suffix))
                .is_some_and(|s| s.len() == 32
                    && s.bytes()
                        .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())),
        "Invalid mirror route or key"
    );
    Ok(())
}
fn valid_policy(value: &str) -> Result<()> {
    ensure!(
        value.len() == 64
            && value
                .bytes()
                .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()),
        "Invalid configuration fingerprint"
    );
    Ok(())
}
pub(super) fn matches_proof(intent: &Intent, result: Option<&Tracked>, replaced: bool) -> bool {
    match (&intent.kind, result) {
        (Kind::Delete | Kind::Retire, None) => intent.previous.is_some(),
        (Kind::Redact, None) => intent.previous.is_some(),
        (Kind::Put, Some(observed)) => {
            observed.mirror == intent.mirror
                && intent.previous.as_ref().is_none_or(|old| {
                    (old.id == observed.receipt.id && old.etag != observed.receipt.etag)
                        || (replaced && old.id != observed.receipt.id)
                })
        }
        (Kind::Redact, Some(observed)) => {
            observed.mirror.key == intent.mirror.key
                && observed.mirror.title == "Busy"
                && intent.previous.as_ref().is_some_and(|old| {
                    old.id == observed.receipt.id && old.etag != observed.receipt.etag
                })
        }
        _ => false,
    }
}
pub(super) fn handle(dir: &Path, envelope: Envelope) -> Result<Value> {
    handle_at(dir, envelope, None)
}
fn handle_at(dir: &Path, envelope: Envelope, clock: Option<i64>) -> Result<Value> {
    let db_path = dir.join("authority.sqlite");
    private_file(&db_path)?;
    let mut db = Connection::open(db_path)?;
    db.busy_timeout(Duration::from_secs(5))?;
    initialize(&db)?;
    apply(&mut db, Some(dir), envelope, clock)
}
pub(super) fn initialize(db: &Connection) -> Result<()> {
    db.execute_batch("PRAGMA synchronous=FULL;
    CREATE TABLE IF NOT EXISTS leadership(id INTEGER PRIMARY KEY CHECK(id=1),holder TEXT,generation INTEGER NOT NULL DEFAULT 0,expires INTEGER NOT NULL DEFAULT 0,last_progress INTEGER,gap_since INTEGER,last_gap_seconds INTEGER,conflict TEXT,policy TEXT,observing INTEGER NOT NULL DEFAULT 1,seconds INTEGER NOT NULL,clock_floor INTEGER NOT NULL DEFAULT 0);
    CREATE TABLE IF NOT EXISTS devices(name TEXT PRIMARY KEY,identity TEXT NOT NULL,enrolled INTEGER NOT NULL DEFAULT 0);
    CREATE TABLE IF NOT EXISTS pending(key TEXT PRIMARY KEY,route TEXT NOT NULL,token TEXT NOT NULL,generation INTEGER NOT NULL,issued INTEGER NOT NULL,body BLOB NOT NULL);
    CREATE TABLE IF NOT EXISTS policy_owner(id INTEGER PRIMARY KEY CHECK(id=1),name TEXT NOT NULL);
    CREATE TABLE IF NOT EXISTS portable(id INTEGER PRIMARY KEY CHECK(id=1),body BLOB NOT NULL);
    CREATE TABLE IF NOT EXISTS ownership_review(id INTEGER PRIMARY KEY CHECK(id=1),previous TEXT,suppressed INTEGER);
    CREATE TABLE IF NOT EXISTS pending_policy(key TEXT PRIMARY KEY,policy TEXT NOT NULL);
    CREATE TABLE IF NOT EXISTS dispatch_proofs(token TEXT PRIMARY KEY,operation TEXT NOT NULL);
    CREATE TABLE IF NOT EXISTS write_attempts(token TEXT PRIMARY KEY,destination TEXT NOT NULL,sent INTEGER NOT NULL,retired INTEGER NOT NULL CHECK(retired IN (0,1)));
    CREATE TABLE IF NOT EXISTS tombstones(key TEXT PRIMARY KEY,route TEXT NOT NULL);
    CREATE INDEX IF NOT EXISTS pending_route ON pending(route);
    CREATE TABLE IF NOT EXISTS confirmed(key TEXT PRIMARY KEY,route TEXT NOT NULL,body BLOB NOT NULL);
    CREATE INDEX IF NOT EXISTS confirmed_route ON confirmed(route);")?;
    Ok(())
}
fn settled_journal(tx: &Transaction<'_>, dir: Option<&Path>, route: &str) -> Result<Journal> {
    let receipts = tx
        .prepare("SELECT key,body FROM confirmed WHERE route=?1 ORDER BY key")?
        .query_map([route], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, Vec<u8>>(1)?))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut confirmed = Vec::with_capacity(receipts.len());
    let mut sources = std::collections::BTreeMap::new();
    if !receipts.is_empty() {
        let cipher = key(dir, tx)?;
        for (identity, body) in receipts {
            let record: SealedReceipt = open(&cipher, &identity, body)?;
            ensure!(
                record.tracked.mirror.key == identity,
                "Mismatched mirror receipt"
            );
            if let Some(remote) = record.source_remote {
                sources.insert(identity, remote);
            }
            confirmed.push(record.tracked);
        }
    }
    let removed = tx
        .prepare("SELECT key FROM tombstones WHERE route=?1 ORDER BY key")?
        .query_map([route], |row| row.get(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(Journal {
        confirmed,
        sources,
        removed,
        ..Journal::default()
    })
}
pub(super) fn apply(
    db: &mut Connection,
    dir: Option<&Path>,
    envelope: Envelope,
    clock: Option<i64>,
) -> Result<Value> {
    let Envelope {
        device,
        secret,
        request,
    } = envelope;
    name(&device)?;
    valid_policy(&secret)?;
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let hash = fingerprint(&["device-auth-v1", &secret]);
    if let Request::Register { seconds } = request {
        ensure!(
            (2..=86400).contains(&seconds),
            "Invalid authority lease duration"
        );
        tx.execute(
            "INSERT OR IGNORE INTO leadership(id,seconds) VALUES(1,?1)",
            [seconds],
        )?;
        tx.execute(
            "INSERT OR IGNORE INTO devices(name,identity) VALUES(?1,?2)",
            params![device, hash],
        )?;
    }
    let auth: Option<String> = tx
        .query_row(
            "SELECT identity FROM devices WHERE name=?1",
            [&device],
            |r| r.get(0),
        )
        .optional()?;
    ensure!(
        auth.as_deref() == Some(&hash),
        "Device identity is unknown or already belongs to another profile"
    );
    // Standbys can inspect settled receipts. This read does not advance the clock
    // floor, claim a lease, recover operations or disclose pending write permits.
    if let Request::RetirementEvidence { route } = &request {
        ensure!(
            enrolled(&tx, &device)?,
            "Only an enrolled computer can read shared receipts"
        );
        ensure!(valid_route(route), "Invalid route");
        let Journal {
            confirmed, removed, ..
        } = settled_journal(&tx, dir, route)?;
        let pending = tx.query_row(
            "SELECT COUNT(*) FROM pending WHERE route=?1",
            [route],
            |row| row.get(0),
        )?;
        return Ok(serde_json::to_value(RetirementEvidence {
            confirmed,
            removed,
            pending,
        })?);
    }
    let now: i64 = tx.query_row(
        "SELECT max(clock_floor,COALESCE(?1,unixepoch())) FROM leadership WHERE id=1",
        [clock],
        |r| r.get(0),
    )?;
    tx.execute("UPDATE leadership SET clock_floor=?1,gap_since=CASE WHEN observing=0 AND holder IS NOT NULL AND expires<=?1 THEN COALESCE(gap_since,expires) ELSE gap_since END WHERE id=1",[now])?;
    let s = state(&tx)?;
    let provider_progress = matches!(request, Request::Finish { .. } | Request::Recover { .. });
    let data = match request {
        #[cfg(any(
            feature = "google-coordination-pilot",
            feature = "disposable-providers"
        ))]
        Request::RetireFixture {
            generation,
            expected,
            evidence,
        } => {
            // Google only. Re-check the current revision inside every CAS attempt.
            ensure!(
                dir.is_none(),
                "Interrupted fixtures require Google coordination"
            );
            let current = status(&tx, &device, now)?;
            super::interrupted::idle(&current, generation)?;
            can_publish(&tx, &s, &device, Some(&expected), now)?;
            let cipher = key(dir, &tx)?;
            let data: Vec<u8> =
                tx.query_row("SELECT body FROM portable WHERE id=1", [], |r| r.get(0))?;
            let snapshot: Value = open(&cipher, &expected, data)?;
            let route = super::interrupted::fixture(&snapshot, &expected)?;
            let journal = settled_journal(&tx, dir, &route.id)?;
            let count: i64 = tx.query_row("SELECT count(*) FROM confirmed", [], |r| r.get(0))?;
            ensure!(
                count == 2 && journal.removed.is_empty(),
                "Unexpected ownership records"
            );
            let keys = super::interrupted::owned(&route, &journal.confirmed, &evidence)?;
            for k in keys {
                identity(&route.id, &k)?;
                track(&tx, &cipher, &route.id, &k, None, None)?;
            }
            let empty = super::interrupted::empty();
            let policy = super::snapshot_digest(&empty)?;
            tx.execute(
                "UPDATE portable SET body=?1 WHERE id=1",
                [seal(&cipher, &policy, &empty)?],
            )?;
            tx.execute("UPDATE leadership SET policy=?1 WHERE id=1", [policy])?;
            status(&tx, &device, now)?
        }
        Request::RetirementEvidence { .. } => unreachable!("handled before state transitions"),
        Request::Register { .. } | Request::Status => status(&tx, &device, now)?,
        Request::Enroll { name: target } => {
            name(&target)?;
            let exists: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM devices WHERE enrolled=1)",
                [],
                |r| r.get(0),
            )?;
            ensure!(
                enrolled(&tx, &device)? || (!exists && device == target),
                "An enrolled device must authorize a new standby"
            );
            ensure!(
                tx.execute("UPDATE devices SET enrolled=1 WHERE name=?1", [target])? == 1,
                "Attach that device before enrolling it"
            );
            status(&tx, &device, now)?
        }
        Request::Handback { name: target } => {
            ensure!(
                enrolled(&tx, &device)? && enrolled(&tx, &target)?,
                "Handback requires two enrolled identities"
            );
            ensure!(
                !s.observing && s.policy.is_some(),
                "Leave observation with an approved policy before handing back"
            );
            let retained = s.holder.as_deref() == Some(&target) && s.expires > now;
            // An explicit choice settles the election even if it changes the
            // holder. A passive poll from the displaced holder isn't a new bid.
            tx.execute(
                "INSERT OR REPLACE INTO ownership_review(id,previous,suppressed) VALUES(1,NULL,?1)",
                [s.generation + i64::from(!retained)],
            )?;
            if retained {
                tx.execute("UPDATE leadership SET conflict=NULL WHERE id=1", [])?;
            } else {
                tx.execute(
                    "INSERT OR REPLACE INTO policy_owner VALUES(1,?1)",
                    [&target],
                )?;
                tx.execute("UPDATE leadership SET holder=?1,generation=generation+1,expires=?2,conflict=NULL WHERE id=1",params![target,now+s.seconds])?;
            }
            status(&tx, &device, now)?
        }
        Request::Observation {
            enabled,
            expected,
            policy,
            snapshot,
        } => {
            valid_policy(&policy)?;
            if enabled {
                tx.execute("DELETE FROM pending WHERE issued=0", [])?;
                tx.execute("UPDATE leadership SET observing=1,generation=generation+CASE WHEN observing=0 THEN 1 ELSE 0 END,holder=NULL,expires=0 WHERE id=1",[])?;
            } else if !s.observing && s.policy.as_deref() == Some(&policy) {
                ensure!(
                    enrolled(&tx, &device)?,
                    "Only an enrolled computer may opt into the active policy"
                );
            } else {
                can_publish(&tx, &s, &device, expected.as_deref(), now)?;
                let data = snapshot.context("Missing approved configuration")?;
                ensure!(
                    super::snapshot_digest(&data)? == policy,
                    "Configuration bytes do not match the proposed policy"
                );
                tx.execute(
                    "INSERT OR REPLACE INTO policy_owner VALUES(1,?1)",
                    [&device],
                )?;
                tx.execute(
                    "INSERT OR REPLACE INTO portable VALUES(1,?1)",
                    [seal(&key(dir, &tx)?, &policy, &data)?],
                )?;
                tx.execute(
                    "UPDATE leadership SET observing=0,policy=?1 WHERE id=1",
                    [policy],
                )?;
            }
            status(&tx, &device, now)?
        }
        Request::Publish {
            expected,
            policy,
            snapshot,
        } => {
            valid_policy(&policy)?;
            if s.policy.as_deref() != Some(&policy) {
                can_publish(&tx, &s, &device, expected.as_deref(), now)?;
                let data = snapshot.context("Missing approved configuration")?;
                ensure!(
                    super::snapshot_digest(&data)? == policy,
                    "Configuration bytes do not match the proposed policy"
                );
                tx.execute(
                    "INSERT OR REPLACE INTO policy_owner VALUES(1,?1)",
                    [&device],
                )?;
                tx.execute(
                    "INSERT OR REPLACE INTO portable VALUES(1,?1)",
                    [seal(&key(dir, &tx)?, &policy, &data)?],
                )?;
                tx.execute("UPDATE leadership SET policy=?1 WHERE id=1", [policy])?;
            }
            status(&tx, &device, now)?
        }
        Request::Presence => {
            let returned:bool=tx.query_row("SELECT EXISTS(SELECT 1 FROM ownership_review WHERE previous=?1 AND COALESCE(suppressed,-1)<>?2)",params![device,s.generation],|r|r.get(0))?;
            if returned
                && !s.observing
                && s.holder.as_deref() != Some(&device)
                && s.expires > now
                && enrolled(&tx, &device)?
            {
                let choice = json!({"holder":s.holder,"requester":device,"generation":s.generation,"kind":"returning_device","at":now});
                tx.execute(
                    "UPDATE leadership SET conflict=COALESCE(conflict,?1) WHERE id=1",
                    [choice.to_string()],
                )?;
            }
            status(&tx, &device, now)?
        }
        Request::PullConfig => {
            ensure!(
                enrolled(&tx, &device)?,
                "Only an enrolled device can restore the approved configuration"
            );
            let policy = s
                .policy
                .as_deref()
                .context("No approved configuration has been published")?;
            let body: Vec<u8> =
                tx.query_row("SELECT body FROM portable WHERE id=1", [], |r| r.get(0))?;
            let snapshot: Value = open(&key(dir, &tx)?, policy, body)?;
            // The retirement witness, approved configuration and counts must all
            // refer to one authenticated authority revision.
            let confirmed: i64 =
                tx.query_row("SELECT COUNT(*) FROM confirmed", [], |r| r.get(0))?;
            json!({"snapshot":snapshot,"policy":policy,"status":status(&tx,&device,now)?,"confirmed_mirrors":confirmed})
        }
        Request::Claim {
            generation,
            policy,
            explicit,
        } => {
            valid_policy(&policy)?;
            ensure!(!s.observing, "The shared authority is observing");
            ensure!(
                s.policy.as_deref() == Some(&policy),
                "This device does not match the shared approved policy"
            );
            if enrolled(&tx, &device)? {
                let unresolved_bid = s
                    .conflict
                    .as_deref()
                    .map(serde_json::from_str::<Value>)
                    .transpose()?
                    .is_some_and(|c| c["kind"] != "returning_device");
                if !unresolved_bid
                    && generation == s.generation
                    && (s.holder.is_none() || s.expires <= now)
                {
                    tx.execute(
                        "INSERT OR REPLACE INTO ownership_review(id,previous) VALUES(1,?1)",
                        [s.holder.as_deref()],
                    )?;
                    tx.execute(
                        "INSERT OR REPLACE INTO policy_owner VALUES(1,?1)",
                        [&device],
                    )?;
                    tx.execute("UPDATE leadership SET holder=?1,generation=generation+1,expires=?2,conflict=NULL WHERE id=1",params![device,now+s.seconds])?;
                } else if !unresolved_bid
                    && s.holder.as_deref() != Some(&device)
                    && (explicit || generation != s.generation)
                    && ((explicit && generation == s.generation)
                        || !tx.query_row(
                            "SELECT EXISTS(SELECT 1 FROM ownership_review WHERE suppressed=?1)",
                            [s.generation],
                            |r| r.get::<_, bool>(0),
                        )?)
                {
                    let conflict = json!({"holder":s.holder,"requester":device,"generation":s.generation,"at":now});
                    tx.execute(
                        "UPDATE leadership SET conflict=?1 WHERE id=1",
                        [conflict.to_string()],
                    )?;
                }
            }
            status(&tx, &device, now)?
        }
        Request::Progress {
            fence,
            healthy,
            coverage,
        } => {
            validate(&s, &device, &fence, now)?;
            if healthy {
                tx.execute(
                    "UPDATE leadership SET expires=?1 WHERE id=1",
                    [now + s.seconds],
                )?;
            }
            match coverage {
                Some(true) => {
                    tx.execute("UPDATE leadership SET last_progress=?1,last_gap_seconds=CASE WHEN gap_since IS NULL THEN last_gap_seconds ELSE ?1-gap_since END,gap_since=NULL WHERE id=1",[now])?;
                }
                Some(false) => {
                    tx.execute(
                        "UPDATE leadership SET gap_since=COALESCE(gap_since,?1) WHERE id=1",
                        [now],
                    )?;
                }
                None => {}
            }
            Value::Null
        }
        Request::Journal { fence, route } => {
            validate_readback(&tx, &s, &device, &fence, now)?;
            ensure!(valid_route(&route), "Invalid route");
            let cipher = key(dir, &tx)?;
            let mut journal = settled_journal(&tx, dir, &route)?;
            for entry in tx
                .prepare("SELECT key,token FROM pending WHERE route=?1 ORDER BY key")?
                .query_map([&route], |r| {
                    Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
                })?
            {
                let (key, token) = entry?;
                journal.pending.push(inspect(&tx, &cipher, &key, &token)?);
            }
            serde_json::to_value(journal)?
        }
        Request::Reserve { fence, intent } => {
            validate(&s, &device, &fence, now)?;
            identity(&intent.route, &intent.mirror.key)?;
            let cipher = key(dir, &tx)?;
            let token = nonce()?;
            let inserted=tx.execute("INSERT OR IGNORE INTO pending(key,route,token,generation,issued,body) VALUES(?1,?2,?3,?4,0,?5)",
                params![intent.mirror.key,intent.route,token,s.generation,seal(&cipher,&intent.mirror.key,&intent)?])?;
            ensure!(
                inserted == 1,
                "An earlier operation for this mirror needs verified readback"
            );
            tx.execute(
                "INSERT OR REPLACE INTO pending_policy VALUES(?1,?2)",
                params![intent.mirror.key, fence.policy],
            )?;
            json!({"token":token})
        }
        Request::Dispatch {
            fence,
            key: marker,
            token,
        } => {
            validate(&s, &device, &fence, now)?;
            ensure!(
                s.conflict.is_none(),
                "Resolve the sync computer conflict before dispatch"
            );
            if marker.starts_with("scs2-") {
                let cipher = key(dir, &tx)?;
                let pending = inspect(&tx, &cipher, &marker, &token)?;
                count_attempt(&tx, &cipher, &pending.intent, &token, &fence.policy, now)?;
            }
            let key = marker;
            ensure!(tx.execute("UPDATE pending SET issued=1 WHERE key=?1 AND token=?2 AND generation=?3 AND issued=0",params![key,token,s.generation])?==1,
                "This write is fenced or has already been issued; completing a readback is required");
            Value::Null
        }
        Request::Reject { fence, key, token } => {
            validate(&s, &device, &fence, now)?;
            ensure!(
                tx.execute(
                    "DELETE FROM pending WHERE key=?1 AND token=?2 AND generation=?3 AND issued=1",
                    params![key, token, s.generation]
                )? == 1,
                "Only the issuing generation can retire a verified rejection"
            );
            Value::Null
        }
        Request::ReleaseUnsent { fence, key, token } => {
            validate_readback(&tx, &s, &device, &fence, now)?;
            ensure!(
                tx.execute(
                    "DELETE FROM pending WHERE key=?1 AND token=?2 AND issued=0",
                    params![key, token]
                )? == 1,
                "A dispatched operation requires provider readback"
            );
            Value::Null
        }
        Request::Adopt {
            fence,
            route,
            tracked,
            source_remote,
        } => {
            validate(&s, &device, &fence, now)?;
            identity(&route, &tracked.mirror.key)?;
            let occupied: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM pending WHERE key=?1)",
                [&tracked.mirror.key],
                |r| r.get(0),
            )?;
            ensure!(!occupied, "A pending operation must be settled first");
            track(
                &tx,
                &key(dir, &tx)?,
                &route,
                &tracked.mirror.key,
                Some(&tracked),
                source_remote.as_deref(),
            )?;
            Value::Null
        }
        Request::Finish {
            fence,
            key: mirror,
            token,
            result,
        } => {
            validate(&s, &device, &fence, now)?;
            let cipher = key(dir, &tx)?;
            let op = inspect(&tx, &cipher, &mirror, &token)?;
            let generation: i64 = tx.query_row(
                "SELECT generation FROM pending WHERE key=?1",
                [&mirror],
                |r| r.get(0),
            )?;
            ensure!(
                generation == s.generation,
                "Only the issuing generation can finish this reservation"
            );
            track(
                &tx,
                &cipher,
                &op.intent.route,
                &mirror,
                result.as_ref(),
                op.intent.source_remote.as_deref(),
            )?;
            tx.execute("DELETE FROM pending WHERE key=?1", [mirror])?;
            Value::Null
        }
        Request::Recover {
            fence,
            key: mirror,
            token,
            proof,
            replaced,
        } => {
            validate_readback(&tx, &s, &device, &fence, now)?;
            let cipher = key(dir, &tx)?;
            let op = inspect(&tx, &cipher, &mirror, &token)?;
            ensure!(
                op.issued && matches_proof(&op.intent, proof.as_ref(), replaced),
                "Uncertain write: the provider has not proved the exact requested result; it will not be sent again"
            );
            track(
                &tx,
                &cipher,
                &op.intent.route,
                &mirror,
                proof.as_ref(),
                op.intent.source_remote.as_deref(),
            )?;
            tx.execute("DELETE FROM pending WHERE key=?1", [mirror])?;
            Value::Null
        }
    };
    // A large initial catch-up can span several leases. Only a verified provider
    // result extends an active writer here; unsuccessful lookups never do.
    if provider_progress && !s.observing {
        tx.execute(
            "UPDATE leadership SET expires=?1 WHERE id=1 AND holder=?2",
            params![now + s.seconds, device],
        )?;
    }
    tx.execute("DELETE FROM pending_policy WHERE NOT EXISTS(SELECT 1 FROM pending WHERE pending.key=pending_policy.key)",[])?;
    tx.execute("DELETE FROM dispatch_proofs WHERE NOT EXISTS(SELECT 1 FROM pending WHERE pending.token=dispatch_proofs.token)",[])?;
    tx.commit()?;
    Ok(data)
}

#[cfg(test)]
#[path = "tests.rs"]
mod tests;
