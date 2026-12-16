use crate::store::Store;
use anyhow::{Context, Result, ensure};
use calendar_sync_core::{Endpoint, fingerprint};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeSet;

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Relation {
    pub id: String,
    pub route: String,
    pub source: String,
    pub destination: String,
    pub remote: String,
    pub disposition: String,
}
pub(super) struct Evidence {
    pub token: String,
    pub relation: Relation,
}

pub fn initialize(db: &Connection) -> Result<()> {
    db.execute_batch("INSERT OR IGNORE INTO settings(key,value) VALUES('migration_mode','observation');
        CREATE TABLE IF NOT EXISTS migration_evidence(
            token TEXT PRIMARY KEY, sample INTEGER NOT NULL, route TEXT NOT NULL, relation TEXT NOT NULL,
            source TEXT NOT NULL, destination TEXT NOT NULL, remote TEXT NOT NULL, seen INTEGER NOT NULL);
        CREATE INDEX IF NOT EXISTS migration_review_scope ON migration_evidence(sample,route);
        CREATE TABLE IF NOT EXISTS migration_relations(
            id TEXT PRIMARY KEY,sample INTEGER NOT NULL,route TEXT NOT NULL,source TEXT NOT NULL,
            destination TEXT NOT NULL,remote TEXT NOT NULL,disposition TEXT NOT NULL CHECK(disposition IN ('linked','independent')));
        CREATE UNIQUE INDEX IF NOT EXISTS migration_single_original ON migration_relations(sample,destination) WHERE disposition='linked';
        CREATE INDEX IF NOT EXISTS migration_remote_lookup ON migration_relations(sample,remote);
        CREATE TABLE IF NOT EXISTS migration_baselines(
            route TEXT NOT NULL, sample INTEGER NOT NULL, saved_at TEXT NOT NULL,
            window TEXT NOT NULL, occurrence_count INTEGER NOT NULL, coverage TEXT NOT NULL,
            PRIMARY KEY(route,sample));
        CREATE TRIGGER IF NOT EXISTS delete_local_migration_baseline AFTER DELETE ON routes
            BEGIN DELETE FROM migration_baselines WHERE route=OLD.id AND sample=0; END;")?;
    Ok(())
}
pub fn observing(store: &Store) -> Result<bool> {
    let mode: Option<String> = store
        .db()
        .query_row(
            "SELECT value FROM settings WHERE key='migration_mode'",
            [],
            |r| r.get(0),
        )
        .optional()?;
    Ok(mode.as_deref() != Some("managed"))
}
pub fn set_observing(store: &Store, observe: bool) -> Result<()> {
    store.db().execute("INSERT INTO settings VALUES('migration_mode',?1) ON CONFLICT(key) DO UPDATE SET value=excluded.value",
        [if observe {"observation"} else {"managed"}])?;
    Ok(())
}
pub fn status(store: &Store) -> Result<Value> {
    let observation = observing(store)?;
    let count: i64 = store.db().query_row(
        "SELECT COUNT(*) FROM migration_relations WHERE sample=0 AND disposition='linked'",
        [],
        |r| r.get(0),
    )?;
    Ok(
        json!({"mode":if observation{"observation"}else{"managed"},"observation":observation,"confirmed_count":count}),
    )
}
pub fn is_linked_destination(store: &Store, endpoint: &Endpoint, remote_id: &str) -> Result<bool> {
    let remote = remote_key(endpoint, remote_id);
    Ok(store.db().query_row("SELECT EXISTS(SELECT 1 FROM migration_relations WHERE sample=0 AND remote=?1 AND disposition='linked')",[remote],|r|r.get(0))?)
}
pub(super) fn remote_key(endpoint: &Endpoint, remote: &str) -> String {
    fingerprint(&["migration-remote", &endpoint.label(), remote])
}
pub(super) fn decisions(store: &Store, sample: bool) -> Result<Vec<Relation>> {
    let mut q=store.db().prepare("SELECT id,route,source,destination,remote,disposition FROM migration_relations WHERE sample=?1 ORDER BY id")?;
    Ok(q.query_map([sample], |r| {
        Ok(Relation {
            id: r.get(0)?,
            route: r.get(1)?,
            source: r.get(2)?,
            destination: r.get(3)?,
            remote: r.get(4)?,
            disposition: r.get(5)?,
        })
    })?
    .collect::<std::result::Result<_, _>>()?)
}
pub fn export_confirmations(store: &Store) -> Result<Value> {
    Ok(serde_json::to_value(decisions(store, false)?)?)
}
pub fn replace_confirmations(db: &Connection, value: &Value) -> Result<()> {
    ensure!(
        !db.is_autocommit(),
        "Import reviewed calendar relationships inside the configuration transaction"
    );
    let records: Vec<Relation> = serde_json::from_value(value.clone())?;
    let hex = |s: &str, len| {
        s.len() == len
            && s.bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    };
    let mut ids = BTreeSet::new();
    let mut originals = BTreeSet::new();
    let mut destinations = BTreeSet::new();
    for r in &records {
        ensure!(
            hex(&r.route, 24)
                && hex(&r.source, 64)
                && hex(&r.destination, 64)
                && hex(&r.remote, 64)
                && r.source != r.destination
                && matches!(r.disposition.as_str(), "linked" | "independent")
                && r.id
                    == fingerprint(&[
                        "migration-relation-v1",
                        "live",
                        &r.route,
                        &r.source,
                        &r.destination
                    ])
                && ids.insert(&r.id),
            "Invalid reviewed relationship in the shared configuration"
        );
        if r.disposition == "linked" {
            originals.insert(&r.source);
            ensure!(
                destinations.insert(&r.destination),
                "A shared copy has multiple originals"
            );
        }
    }
    ensure!(
        originals.is_disjoint(&destinations),
        "Shared relationships contain a chain or cycle"
    );
    db.execute("DELETE FROM migration_relations WHERE sample=0", [])?;
    db.execute("DELETE FROM migration_evidence WHERE sample=0", [])?;
    for r in &records {
        db.execute(
            "INSERT INTO migration_relations VALUES(?1,0,?2,?3,?4,?5,?6)",
            params![
                r.id,
                r.route,
                r.source,
                r.destination,
                r.remote,
                r.disposition
            ],
        )?;
    }
    Ok(())
}
pub(super) fn remember(
    store: &Store,
    route: &str,
    sample: bool,
    evidence: &[Evidence],
) -> Result<()> {
    let tx = store.db().unchecked_transaction()?;
    tx.execute(
        "DELETE FROM migration_evidence WHERE (sample=?1 AND route=?2) OR seen < unixepoch()-1800",
        params![sample, route],
    )?;
    for e in evidence {
        let r = &e.relation;
        tx.execute(
            "INSERT INTO migration_evidence VALUES(?1,?2,?3,?4,?5,?6,?7,unixepoch())",
            params![
                e.token,
                sample,
                r.route,
                r.id,
                r.source,
                r.destination,
                r.remote
            ],
        )?;
    }
    tx.commit()?;
    Ok(())
}
pub(super) fn decide(store: &Store, token: &str, sample: bool, choice: &str) -> Result<Value> {
    let _lock = store.lock()?;
    if !sample {
        crate::before_config_change(store)?;
    }
    let tx = store.db().unchecked_transaction()?;
    let (id,route,source,dest,remote):(String,String,String,String,String)=tx.query_row(
        "SELECT relation,route,source,destination,remote FROM migration_evidence WHERE token=?1 AND sample=?2 AND seen>=unixepoch()-1800",
        params![token,sample],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?,r.get(4)?))).optional()?
        .context("Review this calendar direction again. Invented examples require --sample.")?;
    if choice == "linked" {
        let conflict:bool=tx.query_row("SELECT EXISTS(SELECT 1 FROM migration_relations WHERE sample=?1 AND disposition='linked' AND
            (destination=?2 OR source=?3 OR (destination=?3 AND id<>?4)))",params![sample,source,dest,id],|r|r.get(0))?;
        ensure!(
            !conflict,
            "This selection conflicts with an existing grouping. Undo the earlier relationship first."
        );
    }
    tx.execute("INSERT INTO migration_relations VALUES(?1,?2,?3,?4,?5,?6,?7) ON CONFLICT(id) DO UPDATE SET disposition=excluded.disposition",
        params![id,sample,route,source,dest,remote,choice])?;
    tx.commit()?;
    if !sample {
        crate::publish_config(store)?;
    }
    Ok(
        json!({"relation":id,"route_id":route,"sample":sample,"disposition":choice,"provider_writes":0}),
    )
}
pub(super) fn undo(store: &Store, id: &str, sample: bool) -> Result<Value> {
    let _lock = store.lock()?;
    if !sample {
        crate::before_config_change(store)?;
    }
    let count = store.db().execute(
        "DELETE FROM migration_relations WHERE id=?1 AND sample=?2",
        params![id, sample],
    )?;
    ensure!(
        count == 1,
        "Relationship not found in this profile. Invented examples require --sample."
    );
    if !sample {
        crate::publish_config(store)?;
    }
    Ok(json!({"relation":id,"sample":sample,"undone":true,"provider_writes":0}))
}
