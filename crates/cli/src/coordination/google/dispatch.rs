//! A calendar adapter calls its guard immediately before the calendar HTTP send.
//! If this invocation cannot return a permit, only its own unsent operation can be withdrawn.
use super::{Binding, checkpoint, database, pacing_delay, pacing_send};
use crate::coordination::{
    Envelope, Request, authority,
    snapshot::{self, Snapshot},
};
use anyhow::{Result, anyhow, bail, ensure};
use calendar_sync_providers::google_coordination::{Document, Documents, WriteOutcome};
use rusqlite::{OptionalExtension, params};
use std::path::Path;

pub(super) struct Group<'a> {
    pub dir: &'a Path,
    pub binding: &'a Binding,
    pub docs: &'a Documents,
    pub key: &'a [u8],
    pub aad: &'a [u8],
}
impl Group<'_> {
    pub(super) fn read(&self) -> Result<(Document, Snapshot)> {
        self.docs.verify_home(&self.binding.document)?;
        let doc = self.docs.read(&self.binding.document)?;
        let state = snapshot::decode(&doc.text, self.key, self.aad)?;
        checkpoint(self.dir, self.binding, state.sequence, &doc.text)?;
        Ok((doc, state))
    }
    pub(super) fn confirm(&self, e: &Envelope, operation: &str) -> Result<()> {
        let Request::Dispatch { fence, key, token } = &e.request else {
            bail!("Expected a calendar dispatch");
        };
        let (doc, state) = self.read()?;
        let mut db = state.database()?;
        let status = authority::apply(
            &mut db,
            None,
            Envelope {
                device: e.device.clone(),
                secret: e.secret.clone(),
                request: Request::Status,
            },
            Some(doc.server_time),
        )?;
        ensure!(
            status["role"] == "writer"
                && status["generation"] == fence.generation
                && status["policy"] == fence.policy
                && status["observing"] == false,
            "Ownership or observation changed before the calendar send"
        );
        let valid: bool = db.query_row(
            "SELECT EXISTS(SELECT 1 FROM pending p
             JOIN dispatch_proofs d ON d.token=p.token
             WHERE p.key=?1 AND p.token=?2 AND p.generation=?3 AND p.issued=1 AND d.operation=?4)",
            params![key, token, fence.generation, operation],
            |row| row.get(0),
        )?;
        ensure!(valid, "Google has not confirmed this exact calendar send");
        Ok(())
    }
    pub(super) fn unsent(&self, e: &Envelope, op: &str, error: anyhow::Error) -> anyhow::Error {
        let Request::Dispatch { fence, key, token } = &e.request else {
            return error;
        };
        // The guard has not returned: the provider cannot have sent on this permit.
        let saved = (|| -> Result<()> {
            database(self.dir)?.execute(
                "INSERT OR IGNORE INTO unsent_google(document,operation,key,token,generation)
                 VALUES(?1,?2,?3,?4,?5)",
                params![self.binding.document, op, key, token, fence.generation],
            )?;
            self.settle()
        })();
        match saved {
            Ok(()) => error.context("Calendar send stopped before it left this computer"),
            Err(recovery) => anyhow!(
                "Calendar send stopped before it left this computer: {error}. Coordination recovery: {recovery}"
            ),
        }
    }
    pub(super) fn settle(&self) -> Result<()> {
        let local = database(self.dir)?;
        let outstanding = local
            .prepare("SELECT operation,key,token,generation FROM unsent_google WHERE document=?1")?
            .query_map([&self.binding.document], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, i64>(3)?,
                ))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        for (op, key, token, generation) in outstanding {
            self.withdraw(&op, &key, &token, generation)?;
            local.execute(
                "DELETE FROM unsent_google WHERE document=?1 AND operation=?2",
                params![self.binding.document, op],
            )?;
        }
        Ok(())
    }
    fn withdraw(&self, op: &str, key: &str, token: &str, generation: i64) -> Result<()> {
        for _ in 0..5 {
            pacing_delay();
            let (doc, mut state) = self.read()?;
            let db = state.database()?;
            let pending: Option<(bool, Option<String>)> = db
                .query_row(
                    "SELECT p.issued,d.operation FROM pending p
                 LEFT JOIN dispatch_proofs d ON d.token=p.token
                 WHERE p.key=?1 AND p.token=?2 AND p.generation=?3",
                    params![key, token, generation],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .optional()?;
            match pending {
                None => return Ok(()),
                Some((true, other)) if other.as_deref() != Some(op) => return Ok(()),
                _ => {}
            }
            db.execute(
                "DELETE FROM pending WHERE key=?1 AND token=?2",
                params![key, token],
            )?;
            db.execute("DELETE FROM pending_policy WHERE key=?1", [key])?;
            db.execute("DELETE FROM dispatch_proofs WHERE token=?1", [token])?;
            state.record(&db, &authority::nonce()?)?;
            let encoded = snapshot::encode(&state, self.key, self.aad)?;
            pacing_send();
            match self.docs.replace(&self.binding.document, &doc, &encoded)? {
                WriteOutcome::Applied => {
                    checkpoint(self.dir, self.binding, state.sequence, &encoded)?;
                    return Ok(());
                }
                // Read again before any conditional cleanup. Only the exact pending token
                // can be retired, and a different sender's committed permit survives.
                WriteOutcome::Stale | WriteOutcome::Unknown => continue,
            }
        }
        bail!("Google could not yet verify withdrawal of the unsent calendar operation")
    }
}
