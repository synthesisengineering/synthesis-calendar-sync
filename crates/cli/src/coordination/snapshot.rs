//! Portable, encrypted representation of the authority's in-memory SQLite state.
use super::authority;
use anyhow::{Context, Result, anyhow, bail, ensure};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use flate2::{Compression, read::ZlibDecoder, write::ZlibEncoder};
use ring::aead;
use rusqlite::{
    Connection, params_from_iter,
    types::{Value as SqlValue, ValueRef},
};
use serde::{Deserialize, Serialize};
use std::{
    collections::VecDeque,
    io::{Read, Write},
};

const PREFIX: &str = "scs-coord-v1.";
pub(super) const MAX_TEXT: usize = 900_000;
const MAX_PLAIN: usize = 32 * 1024 * 1024;
// Fixed schema order. Only the body column in each of the named tables is a blob.
const TABLES: &[(&str, bool)] = &[
    ("leadership", false),
    ("devices", false),
    ("pending", true),
    ("policy_owner", false),
    ("portable", true),
    ("ownership_review", false),
    ("pending_policy", false),
    ("tombstones", false),
    ("confirmed", true),
    ("dispatch_proofs", false),
    ("write_attempts", false),
];
#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
enum Cell {
    Null,
    Number(i64),
    Text(String),
}
type Tables = Vec<Vec<Vec<Cell>>>;

#[derive(Serialize, Deserialize)]
pub(super) struct Snapshot {
    version: u32,
    pub sequence: i64,
    operations: VecDeque<String>,
    tables: Tables,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) workers: Option<super::google::workers::Jobs>,
}
impl Snapshot {
    pub fn empty() -> Result<Self> {
        let db = Connection::open_in_memory()?;
        authority::initialize(&db)?;
        Ok(Self {
            version: 1,
            sequence: 0,
            operations: VecDeque::new(),
            tables: tables(&db)?,
            workers: None,
        })
    }
    pub fn contains(&self, id: &str) -> bool {
        self.operations.iter().any(|v| v == id)
    }
    pub fn database(&self) -> Result<Connection> {
        ensure!(
            self.valid_format() && (TABLES.len() - 1..=TABLES.len()).contains(&self.tables.len()),
            "Unsupported coordination data format"
        );
        let mut db = Connection::open_in_memory()?;
        authority::initialize(&db)?;
        let tx = db.transaction()?;
        for ((table, blob), rows) in TABLES.iter().zip(&self.tables) {
            let count = tx
                .prepare(&format!("SELECT * FROM {table} LIMIT 0"))?
                .column_count();
            let fields = vec!["?"; count].join(",");
            let mut insert = tx.prepare(&format!("INSERT INTO {table} VALUES({fields})"))?;
            for row in rows {
                ensure!(row.len() == count, "Invalid coordination table shape");
                let values = row.iter().enumerate().map(|(index, cell)| match cell {
                    Cell::Null => SqlValue::Null,
                    Cell::Number(n) => SqlValue::Integer(*n),
                    Cell::Text(s) if *blob && index + 1 == count => {
                        SqlValue::Blob(s.as_bytes().to_vec())
                    }
                    Cell::Text(s) => SqlValue::Text(s.clone()),
                });
                insert.execute(params_from_iter(values))?;
            }
        }
        tx.commit()?;
        Ok(db)
    }
    fn valid_format(&self) -> bool {
        matches!(
            (self.version, self.workers.is_some()),
            (1, false) | (2, true)
        )
    }
    pub(super) fn record_workers(&mut self, id: &str) -> Result<()> {
        ensure!(self.workers.is_some(), "Missing job records");
        // Older clients reject format 2 before they can replace the job journal.
        self.version = 2;
        self.advance(id)
    }
    /// Pure polls need no new revision. The clock floor advances along with real state changes.
    pub fn record(&mut self, db: &Connection, id: &str) -> Result<bool> {
        let current = tables(db)?;
        if let (Some(old), Some(new)) = (self.tables[0].first_mut(), current[0].first()) {
            *old.last_mut().context("Missing authority clock")? =
                new.last().context("Missing authority clock")?.clone();
        }
        if current == self.tables {
            return Ok(false);
        }
        self.tables = current;
        self.advance(id)?;
        Ok(true)
    }
    fn advance(&mut self, id: &str) -> Result<()> {
        self.sequence = self
            .sequence
            .checked_add(1)
            .context("Coordination sequence exhausted")?;
        if self.operations.len() == 64 {
            self.operations.pop_front();
        }
        self.operations.push_back(id.to_owned());
        Ok(())
    }
}

fn tables(db: &Connection) -> Result<Tables> {
    let mut result = Vec::with_capacity(TABLES.len());
    for (table, _) in TABLES {
        let mut stmt = db.prepare(&format!("SELECT * FROM {table} ORDER BY 1"))?;
        let cols = stmt.column_count();
        let mut rows = stmt.query([])?;
        let mut entries = Vec::new();
        while let Some(row) = rows.next()? {
            let mut cells = Vec::with_capacity(cols);
            for i in 0..cols {
                cells.push(match row.get_ref(i)? {
                    ValueRef::Null => Cell::Null,
                    ValueRef::Integer(n) => Cell::Number(n),
                    ValueRef::Text(s) | ValueRef::Blob(s) => {
                        Cell::Text(std::str::from_utf8(s)?.to_owned())
                    }
                    ValueRef::Real(_) => bail!("Unexpected floating point coordination field"),
                });
            }
            entries.push(cells);
        }
        result.push(entries);
    }
    // Unchanged groups without standalone attempts keep their original shape.
    // A previous client rejects a table it cannot understand instead of dropping the limit.
    if result.last().is_some_and(Vec::is_empty) {
        result.pop();
    }
    Ok(result)
}

pub(super) fn encode(state: &Snapshot, raw_key: &[u8], associated: &[u8]) -> Result<String> {
    let plain = serde_json::to_vec(state)?;
    ensure!(
        plain.len() <= MAX_PLAIN,
        "Coordination history has reached its capacity. Sync is paused."
    );
    let mut zip = ZlibEncoder::new(Vec::new(), Compression::fast());
    zip.write_all(&plain)?;
    let mut data = zip.finish()?;
    let nonce = authority::random::<12>()?;
    cipher(raw_key)?
        .seal_in_place_append_tag(
            aead::Nonce::assume_unique_for_key(nonce),
            aead::Aad::from(associated),
            &mut data,
        )
        .map_err(|_| anyhow!("Could not seal the coordination document"))?;
    let mut bytes = nonce.to_vec();
    bytes.extend(data);
    let text = format!("{PREFIX}{}", URL_SAFE_NO_PAD.encode(bytes));
    ensure!(
        text.len() <= MAX_TEXT,
        "Google coordination history has reached the document size limit. Provider writes are paused."
    );
    Ok(text)
}
pub(super) fn decode(text: &str, raw_key: &[u8], associated: &[u8]) -> Result<Snapshot> {
    ensure!(
        text.len() <= MAX_TEXT,
        "Oversize Google coordination document"
    );
    let mut bytes = URL_SAFE_NO_PAD
        .decode(
            text.strip_prefix(PREFIX)
                .context("The paired document has no initialized coordination data")?,
        )
        .context("Invalid encrypted coordination document")?;
    ensure!(bytes.len() >= 28, "Truncated Google coordination document");
    let (nonce, data) = bytes.split_at_mut(12);
    let compressed = cipher(raw_key)?
        .open_in_place(
            aead::Nonce::try_assume_unique_for_key(nonce)
                .map_err(|_| anyhow!("Invalid document nonce"))?,
            aead::Aad::from(associated),
            data,
        )
        .map_err(|_| {
            anyhow!("The pairing key or Google coordination document could not be verified")
        })?;
    let mut plain = Vec::new();
    ZlibDecoder::new(&*compressed)
        .take(MAX_PLAIN as u64 + 1)
        .read_to_end(&mut plain)?;
    ensure!(
        plain.len() <= MAX_PLAIN,
        "Oversize Google coordination journal"
    );
    let snapshot: Snapshot =
        serde_json::from_slice(&plain).context("Invalid coordination history")?;
    ensure!(
        snapshot.valid_format()
            && snapshot.sequence > 0
            && (1..=64).contains(&snapshot.operations.len()),
        "Invalid Google coordination history"
    );
    Ok(snapshot)
}
fn cipher(key: &[u8]) -> Result<aead::LessSafeKey> {
    aead::UnboundKey::new(&aead::AES_256_GCM, key)
        .map(aead::LessSafeKey::new)
        .map_err(|_| anyhow!("Invalid coordination pairing key"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::coordination::{Envelope, Request};
    fn command(request: Request) -> Envelope {
        Envelope {
            device: "home".into(),
            secret: "e".repeat(64),
            request,
        }
    }
    #[test]
    fn snapshot_is_private_bound_to_one_document_and_keeps_sql_types() -> Result<()> {
        let mut state = Snapshot::empty()?;
        let mut db = state.database()?;
        authority::apply(
            &mut db,
            None,
            command(Request::Register { seconds: 900 }),
            Some(300),
        )?;
        let blob = br#"{"title":"Family appointment"}"#;
        db.execute(
            "INSERT INTO confirmed VALUES('item','route',?1)",
            [&blob[..]],
        )?;
        assert!(state.record(&db, "initial")?);
        let key = authority::random::<32>()?;
        let encrypted = encode(&state, &key, b"first-account/first-document")?;
        assert!(!encrypted.contains("home") && !encrypted.contains("Family appointment"));
        assert!(decode(&encrypted, &key, b"another-account/first-document").is_err());
        assert!(decode(&encrypted, &key, b"first-account/copied-document").is_err());
        assert!(decode(&encrypted, &[0; 32], b"first-account/first-document").is_err());
        let recovered = decode(&encrypted, &key, b"first-account/first-document")?;
        assert!(recovered.contains("initial"));
        let mut db = recovered.database()?;
        let body: Vec<u8> =
            db.query_row("SELECT body FROM confirmed WHERE key='item'", [], |r| {
                r.get(0)
            })?;
        assert_eq!(body, blob);
        // Read-only time passing does not consume a Google Docs revision.
        authority::apply(&mut db, None, command(Request::Status), Some(500))?;
        assert!(!state.record(&db, "clock-only")?);
        assert_eq!(state.sequence, 1);
        Ok(())
    }
    #[test]
    fn sample_journal_with_thousands_of_distinct_occurrences_fits() -> Result<()> {
        let mut state = Snapshot::empty()?;
        let mut db = state.database()?;
        authority::apply(
            &mut db,
            None,
            command(Request::Register { seconds: 900 }),
            Some(300),
        )?;
        let tx = db.transaction()?;
        {
            let mut stmt = tx.prepare("INSERT INTO confirmed VALUES(?1,'example-route',?2)")?;
            for i in 0..3000_u32 {
                let marker = authority::nonce()?;
                let receipt = serde_json::to_vec(
                    &serde_json::json!({"mirror":{"key":marker,"title":"Busy","span":{"start":i,"end":i+1}},"receipt":{"id":authority::nonce()?,"etag":authority::nonce()?}}),
                )?;
                stmt.execute(rusqlite::params![marker, receipt])?;
            }
        }
        tx.commit()?;
        assert!(state.record(&db, "bulk")?);
        let sealed = encode(&state, &[7; 32], b"group")?;
        assert!(sealed.len() < MAX_TEXT * 9 / 10);
        let n: i64 = decode(&sealed, &[7; 32], b"group")?.database()?.query_row(
            "SELECT count(*) FROM confirmed",
            [],
            |r| r.get(0),
        )?;
        assert_eq!(n, 3000);
        Ok(())
    }
}
