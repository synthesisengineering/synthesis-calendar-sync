use anyhow::{Context, Result, ensure};
use calendar_sync_core::{Route, Tracked};
use calendar_sync_providers::Account;
use fs2::FileExt;
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    fs::{self, File, OpenOptions},
    path::{Path, PathBuf},
    time::Duration,
};

pub struct Store {
    db: Connection,
    pub dir: PathBuf,
}
impl Store {
    pub fn open(dir: &Path) -> Result<Self> {
        fs::create_dir_all(dir)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            // Set permissions on newly created data files without modifying the caller's directory.
            let path = dir.join("state.sqlite");
            let mut opts = OpenOptions::new();
            opts.write(true).create_new(true);
            use std::os::unix::fs::OpenOptionsExt;
            match opts.mode(0o600).open(&path) {
                Ok(_) => {}
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(e) => return Err(e.into()),
            }
            ensure!(
                fs::metadata(&path)?.permissions().mode() & 0o077 == 0,
                "The state database must be private to your user"
            );
        }
        let db = Connection::open(dir.join("state.sqlite"))?;
        db.busy_timeout(Duration::from_secs(5))?;
        db.execute_batch("PRAGMA foreign_keys=ON; PRAGMA synchronous=FULL;
         CREATE TABLE IF NOT EXISTS accounts(id TEXT PRIMARY KEY,value TEXT NOT NULL);
         CREATE TABLE IF NOT EXISTS account_proofs(account TEXT PRIMARY KEY REFERENCES accounts(id) ON DELETE CASCADE,digest TEXT NOT NULL);
         CREATE TABLE IF NOT EXISTS routes(id TEXT PRIMARY KEY,value TEXT NOT NULL);
         CREATE TABLE IF NOT EXISTS tracked(route TEXT NOT NULL REFERENCES routes(id) ON DELETE CASCADE,key TEXT NOT NULL,value TEXT NOT NULL,PRIMARY KEY(route,key));
         CREATE TABLE IF NOT EXISTS retirement_previews(
            route TEXT PRIMARY KEY REFERENCES routes(id) ON DELETE CASCADE,
            digest TEXT NOT NULL,expires INTEGER NOT NULL);
         CREATE TABLE IF NOT EXISTS source_proofs(
            route TEXT NOT NULL REFERENCES routes(id) ON DELETE CASCADE,
            key TEXT NOT NULL,remote TEXT NOT NULL,missing_since INTEGER,PRIMARY KEY(route,key));
         CREATE TABLE IF NOT EXISTS coexistence(
            route TEXT NOT NULL REFERENCES routes(id) ON DELETE CASCADE,
            digest TEXT NOT NULL,PRIMARY KEY(route,digest));
         CREATE TABLE IF NOT EXISTS health(route TEXT PRIMARY KEY REFERENCES routes(id) ON DELETE CASCADE,value TEXT NOT NULL);
         CREATE TABLE IF NOT EXISTS previews(route TEXT PRIMARY KEY REFERENCES routes(id) ON DELETE CASCADE,token TEXT NOT NULL,digest TEXT NOT NULL,expires INTEGER NOT NULL);
         CREATE TABLE IF NOT EXISTS settings(key TEXT PRIMARY KEY,value TEXT NOT NULL);
         INSERT OR IGNORE INTO settings VALUES('vault_namespace',lower(hex(randomblob(16))));
         CREATE TABLE IF NOT EXISTS classifications(key TEXT PRIMARY KEY,value TEXT NOT NULL,seen INTEGER NOT NULL);")?;
        crate::migration::initialize(&db)?;
        Ok(Self {
            db,
            dir: dir.to_path_buf(),
        })
    }
    pub(crate) fn db(&self) -> &Connection {
        &self.db
    }
    pub fn lock(&self) -> Result<File> {
        self.operation_lock("sync.lock")
    }
    // Browser consent may take minutes. Serialize setup separately so it
    // cannot starve an already authorized calendar's scheduled pass.
    pub fn account_lock(&self) -> Result<File> {
        self.operation_lock("accounts.lock")
    }
    fn operation_lock(&self, name: &str) -> Result<File> {
        let f = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(self.dir.join(name))?;
        FileExt::try_lock_exclusive(&f)
            .context("Another update is running. Retry when it finishes.")?;
        Ok(f)
    }
    fn list<T: DeserializeOwned>(&self, sql: &str) -> Result<Vec<T>> {
        let mut statement = self.db.prepare(sql)?;
        statement
            .query_map([], |r| r.get::<_, String>(0))?
            .map(|v| Ok(serde_json::from_str(&v?)?))
            .collect()
    }
    pub fn accounts(&self) -> Result<Vec<Account>> {
        self.list("SELECT value FROM accounts ORDER BY id")
    }
    pub fn routes(&self) -> Result<Vec<Route>> {
        self.list("SELECT value FROM routes ORDER BY id")
    }
    pub fn account(&self, id: &str) -> Result<Account> {
        self.accounts()?
            .into_iter()
            .find(|a| a.id == id)
            .context("Account not found. Connect it first.")
    }
    pub fn vault(&self, a: &Account) -> Result<Account> {
        let namespace: String = self.db.query_row(
            "SELECT value FROM settings WHERE key='vault_namespace'",
            [],
            |r| r.get(0),
        )?;
        Ok(Account {
            id: calendar_sync_core::fingerprint(&["vault-v1", &namespace, &a.id]),
            provider: a.provider,
        })
    }
    pub fn provider_account(&self, id: &str) -> Result<Account> {
        self.vault(&self.account(id)?)
    }
    /// Compare the same provider principal on both computers without exporting its identity.
    pub(crate) fn account_proof(&self, alias: &str) -> Result<String> {
        let cached: Option<String> = self
            .db
            .query_row(
                "SELECT digest FROM account_proofs WHERE account=?1",
                [alias],
                |r| r.get(0),
            )
            .optional()?;
        if let Some(digest) = cached {
            return Ok(digest);
        }
        let account = self.provider_account(alias)?;
        let identity = calendar_sync_providers::Provider::open(&account)?.account_identity()?;
        let provider = serde_json::to_string(&account.provider)?;
        let digest =
            calendar_sync_core::fingerprint(&["provider-principal-v1", &provider, &identity]);
        self.db.execute(
            "INSERT INTO account_proofs(account,digest) VALUES(?1,?2)",
            params![alias, digest],
        )?;
        Ok(digest)
    }
    pub fn decision(&self, key: &str) -> Result<Option<calendar_sync_core::Decision>> {
        let v: Option<String> = self
            .db
            .query_row(
                "SELECT value FROM classifications WHERE key=?1 AND seen>=unixepoch()-7776000",
                [key],
                |r| r.get(0),
            )
            .optional()?;
        v.map(|text| serde_json::from_str(&text).map_err(Into::into))
            .transpose()
    }
    pub fn cache(&self, key: &str, value: &calendar_sync_core::Decision) -> Result<()> {
        self.db.execute("INSERT INTO classifications VALUES(?1,?2,unixepoch()) ON CONFLICT(key) DO UPDATE SET value=excluded.value,seen=excluded.seen",params![key,serde_json::to_string(value)?])?;
        Ok(())
    }
    pub fn prune_cache(&self) -> Result<()> {
        self.db.execute(
            "DELETE FROM classifications WHERE seen<unixepoch()-7776000",
            [],
        )?;
        Ok(())
    }
    pub fn route(&self, id: &str) -> Result<Route> {
        self.routes()?
            .into_iter()
            .find(|r| r.id == id)
            .context("Route not found")
    }
    pub fn add_account(&self, a: &Account) -> Result<()> {
        self.db.execute(
            "INSERT INTO accounts(id,value) VALUES(?1,?2)",
            params![a.id, serde_json::to_string(a)?],
        )?;
        Ok(())
    }
    pub fn forget_account(&self, id: &str) -> Result<()> {
        self.db.execute("DELETE FROM accounts WHERE id=?1", [id])?;
        Ok(())
    }
    pub fn save_route(&self, r: &Route) -> Result<()> {
        self.db.execute(
            "INSERT INTO routes VALUES(?1,?2) ON CONFLICT(id) DO UPDATE SET value=excluded.value",
            params![r.id, serde_json::to_string(r)?],
        )?;
        Ok(())
    }
    pub fn add_missing_routes(&self, routes: &[Route]) -> Result<usize> {
        let tx = self.db.unchecked_transaction()?;
        let mut added = 0;
        for route in routes {
            added += tx.execute(
                "INSERT INTO routes(id,value) VALUES(?1,?2) ON CONFLICT(id) DO NOTHING",
                params![route.id, serde_json::to_string(route)?],
            )?;
        }
        tx.commit()?;
        Ok(added)
    }
    pub fn forget_route(&self, id: &str) -> Result<()> {
        self.db.execute("DELETE FROM routes WHERE id=?1", [id])?;
        Ok(())
    }
    pub fn tracked(&self, route: &str) -> Result<BTreeMap<String, Tracked>> {
        let mut stmt = self
            .db
            .prepare("SELECT key,value FROM tracked WHERE route=?1")?;
        stmt.query_map([route], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
        })?
        .map(|v| {
            let (k, s) = v?;
            Ok((k, serde_json::from_str(&s)?))
        })
        .collect()
    }
    pub fn remember(&self, route: &str, t: &Tracked) -> Result<()> {
        self.db.execute("INSERT INTO tracked VALUES(?1,?2,?3) ON CONFLICT(route,key) DO UPDATE SET value=excluded.value",
             params![route,t.mirror.key,serde_json::to_string(t)?])?;
        Ok(())
    }
    pub fn source_remote(&self, route: &str, key: &str) -> Result<Option<String>> {
        Ok(self
            .db
            .query_row(
                "SELECT remote FROM source_proofs WHERE route=?1 AND key=?2",
                params![route, key],
                |row| row.get(0),
            )
            .optional()?)
    }
    /// A returning writer must never check a superseded source identifier
    /// before deleting a copy. Import the ID with its confirmed receipt.
    pub fn import_receipt(&self, route: &str, t: &Tracked, remote: Option<&str>) -> Result<()> {
        let tx = self.db.unchecked_transaction()?;
        let key = &t.mirror.key;
        let changed = tx.execute(
            "INSERT INTO tracked VALUES(?1,?2,?3) ON CONFLICT(route,key) DO UPDATE
             SET value=excluded.value WHERE tracked.value<>excluded.value",
            params![route, key, serde_json::to_string(t)?],
        )? != 0;
        if let Some(id) = remote {
            ensure!(
                !id.trim().is_empty() && !id.chars().any(char::is_control),
                "Invalid original event reference"
            );
            // Repeated reads of the same receipt must allow the independent
            // absence check to mature. A move starts a new verification.
            tx.execute(
                "INSERT INTO source_proofs VALUES(?1,?2,?3,NULL)
                 ON CONFLICT(route,key) DO UPDATE SET remote=excluded.remote,missing_since=NULL
                 WHERE source_proofs.remote<>excluded.remote OR ?4",
                params![route, key, id, changed],
            )?;
        } else {
            tx.execute(
                "DELETE FROM source_proofs WHERE route=?1 AND key=?2",
                params![route, key],
            )?;
        }
        tx.commit()?;
        Ok(())
    }
    pub fn note_origin(&self, route: &str, key: &str, remote: &str) -> Result<()> {
        self.db.execute("INSERT INTO source_proofs VALUES(?1,?2,?3,NULL) ON CONFLICT(route,key) DO UPDATE SET remote=excluded.remote,missing_since=NULL",params![route,key,remote])?;
        Ok(())
    }
    /// Never infer absence from a single successful listing. The source must
    /// remain absent across independent completed scans and a direct lookup.
    pub fn missing_origin(&self, route: &str, key: &str, now: i64) -> Result<Option<String>> {
        self.db.execute("UPDATE source_proofs SET missing_since=COALESCE(missing_since,?3) WHERE route=?1 AND key=?2",params![route,key,now])?;
        Ok(self
            .db
            .query_row(
                "SELECT remote FROM source_proofs WHERE route=?1 AND key=?2 AND missing_since<=?3",
                params![route, key, now - 60],
                |row| row.get(0),
            )
            .optional()?)
    }
    pub fn observe_copy(&self, route: &str, digest: &str, preview: bool) -> Result<bool> {
        if preview {
            self.db.execute(
                "INSERT OR IGNORE INTO coexistence VALUES(?1,?2)",
                params![route, digest],
            )?;
        }
        Ok(self.db.query_row(
            "SELECT EXISTS(SELECT 1 FROM coexistence WHERE route=?1 AND digest=?2)",
            params![route, digest],
            |row| row.get(0),
        )?)
    }
    pub fn forget(&self, route: &str, key: &str) -> Result<()> {
        self.db.execute(
            "DELETE FROM source_proofs WHERE route=?1 AND key=?2",
            params![route, key],
        )?;
        self.db.execute(
            "DELETE FROM tracked WHERE route=?1 AND key=?2",
            params![route, key],
        )?;
        Ok(())
    }
    pub fn report(&self, id: &str, state: &str, message: impl Serialize) -> Result<()> {
        let value = json!({"at":chrono::Utc::now(),"state":state,"message":message});
        self.db.execute("INSERT INTO health VALUES(?1,?2) ON CONFLICT(route) DO UPDATE SET value=excluded.value",params![id,value.to_string()])?;
        Ok(())
    }
    pub fn health(&self, id: &str) -> Result<Value> {
        let s: Option<String> = self
            .db
            .query_row("SELECT value FROM health WHERE route=?1", [id], |r| {
                r.get(0)
            })
            .optional()?;
        Ok(match s {
            Some(s) => serde_json::from_str(&s)?,
            None => json!({"state":"never_synced"}),
        })
    }
    pub fn preview_receipt(&self, route: &str, digest: &str) -> Result<String> {
        let token: String = self
            .db
            .query_row("SELECT lower(hex(randomblob(24)))", [], |r| r.get(0))?;
        self.db.execute("INSERT INTO previews VALUES(?1,?2,?3,unixepoch()+1800) ON CONFLICT(route) DO UPDATE SET token=excluded.token,digest=excluded.digest,expires=excluded.expires",params![route,token,digest])?;
        Ok(token)
    }
    pub fn consume_approval(&self, route: &mut Route, token: &str, digest: &str) -> Result<()> {
        let tx = self.db.unchecked_transaction()?;
        let count=tx.execute("DELETE FROM previews WHERE route=?1 AND token=?2 AND digest=?3 AND expires>=unixepoch()",params![route.id,token,digest])?;
        ensure!(
            count == 1,
            "The preview expired or the route or audience changed. Preview again."
        );
        route.enabled = true;
        route.approved = Some(digest.into());
        tx.execute(
            "UPDATE routes SET value=?2 WHERE id=?1",
            params![route.id, serde_json::to_string(route)?],
        )?;
        tx.commit()?;
        Ok(())
    }
}
