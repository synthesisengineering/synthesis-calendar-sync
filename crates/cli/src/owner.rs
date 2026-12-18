//! Standalone interactive owner changes. Persist only short-lived proof digests
//! and a one-way record of submitted operation identities, never event data.
use crate::store::Store;
use anyhow::{Context, Result, ensure};
use calendar_sync_core::{
    Endpoint, fingerprint,
    safety::{Origin, origin},
};
use calendar_sync_providers::{Event, OwnerDraft, Provider};
use rusqlite::params;
use serde::Deserialize;
use serde_json::{Value, json};
use std::io::Read;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Envelope {
    draft: OwnerDraft,
    approval: Option<String>,
}

fn eligible(event: &Event) -> Result<()> {
    ensure!(
        origin(event) == Origin::Original && !event.evidence.altered && event.mirror_key.is_none(),
        "Review this entry before editing."
    );
    Ok(())
}

fn gate(s: &Store, proof: Option<&str>, digest: &str, operation: &str) -> Result<Option<String>> {
    let db = s.db();
    db.execute_batch("CREATE TABLE IF NOT EXISTS owner_previews(token TEXT PRIMARY KEY,digest TEXT NOT NULL,expires INTEGER NOT NULL);
    CREATE TABLE IF NOT EXISTS owner_submitted(id TEXT PRIMARY KEY);")?;
    let tx = db.unchecked_transaction()?;
    tx.execute("DELETE FROM owner_previews WHERE expires<=unixepoch()", [])?;
    ensure!(
        !tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM owner_submitted WHERE id=?1)",
            [operation],
            |r| r.get::<_, bool>(0)
        )?,
        "Already submitted. Check the original."
    );
    let result = if let Some(token) = proof {
        ensure!(
            tx.execute(
                "DELETE FROM owner_previews WHERE token=?1 AND digest=?2 AND expires>unixepoch()",
                params![token, digest]
            )? == 1,
            "Review this change again."
        );
        tx.execute("INSERT INTO owner_submitted VALUES(?1)", [operation])?;
        None
    } else {
        let token: String = tx.query_row("SELECT lower(hex(randomblob(24)))", [], |r| r.get(0))?;
        tx.execute(
            "INSERT INTO owner_previews VALUES(?1,?2,unixepoch()+180)",
            params![token, digest],
        )?;
        Some(token)
    };
    tx.commit()?;
    Ok(result)
}
// The exact draft binds the preview. A consumed revision fences *all* revisions
// of the outgoing payload until the provider proves a different event version.
fn operation(draft: &OwnerDraft, original: Option<&Event>) -> Result<String> {
    if let Some(nonce) = &draft.nonce {
        return Ok(fingerprint(&["owner-create-v1", &draft.selection, nonce]));
    }
    let e = original.context("Missing event identity.")?;
    Ok(fingerprint(&[
        "owner-change-v2",
        &draft.selection,
        &e.remote_id,
        e.etag.as_deref().context("Missing event version.")?,
    ]))
}

fn execute(s: &Store, input: Envelope, confirm: bool) -> Result<Value> {
    ensure!(
        confirm == input.approval.is_some(),
        "Review the change before confirmation."
    );
    let _account = s.account_lock()?;
    let _lock = s.lock()?;
    crate::require_original_edit(s)?;
    ensure!(
        !s.dir.join("paired-live").try_exists()?,
        "The paired profile is separate."
    );
    let draft = input.draft;
    ensure!(
        draft.zone == iana_time_zone::get_timezone()?,
        "Refresh after a time zone change."
    );
    let ep = Endpoint::parse(&draft.account)?;
    if let Some(event) = &draft.event {
        ensure!(
            !crate::migration::is_linked_destination(s, &ep, event)?,
            "Use the original calendar."
        );
        for route in s.routes()?.iter().filter(|r| r.to == ep) {
            ensure!(
                !s.tracked(&route.id)?
                    .values()
                    .any(|t| t.receipt.id == *event),
                "Tracked copies cannot be edited."
            );
        }
    }
    let account = s.provider_account(&ep.account)?;
    let provider = Provider::open(&account)?;
    let cal = provider.owner_calendar(&account, &ep.calendar)?;
    let prepared = cal.prepare(&draft)?;
    if let Some(e) = prepared.original() {
        eligible(e)?;
    }
    eligible(prepared.projected())?;
    let digest = fingerprint(&[
        "owner-approval-v1",
        &account.id,
        &serde_json::to_string(&draft)?,
        &prepared.fingerprint(),
    ]);
    let operation = operation(&draft, prepared.original())?;
    if let Some(token) = gate(s, input.approval.as_deref(), &digest, &operation)? {
        return Ok(
            json!({"state":"prepared","approval":token,"account":draft.account,"provider":account.provider,"notify":prepared.recipients(),"mode":draft.mode}),
        );
    }
    let committed = match prepared.commit() {
        Ok(saved) => saved,
        // Only a definite provider rejection is an error. A transport failure
        // or inconclusive readback returns Ok(false) and keeps the fence.
        Err(e) => {
            s.db()
                .execute("DELETE FROM owner_submitted WHERE id=?1", [operation])?;
            return Err(e);
        }
    };
    if committed {
        Ok(json!({"state":"saved","mode":draft.mode}))
    } else {
        Ok(
            json!({"state":"uncertain","error":"Delivery could not be verified. Check the original calendar. This operation will not be repeated."}),
        )
    }
}
pub fn run(s: &Store, confirm: bool) -> Result<Value> {
    let mut data = vec![];
    std::io::stdin().take(120001).read_to_end(&mut data)?;
    ensure!(data.len() <= 120000, "The event is too large.");
    let input = serde_json::from_slice(&data)
        .context("Unsupported event changes. Use the original calendar.")?;
    Ok(execute(s,input,confirm).unwrap_or_else(|_|json!({"state":"conflict","error":"Unable to verify this change. Keep the draft, refresh the calendar and compare the account, access and event revision."})))
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn changed_payload_cannot_bypass_a_consumed_occurrence_revision() {
        let mut e:Event=serde_json::from_value(json!({"id":"instance","remote_id":"provider-id","etag":"v1",
        "title":"Piano","notes":"","free":false,"declined":false,"span":calendar_sync_providers::Span::AllDay {
            start:"2027-03-16".parse().unwrap(),end:"2027-03-17".parse().unwrap()}})).unwrap();
        let draft = |mode: &str| {
            serde_json::from_value::<OwnerDraft>(json!({"account":"user/primary","selection":"address","mode":mode,"zone":"UTC","notify":true})).unwrap()
        };
        let sent = operation(&draft("respond"), Some(&e)).unwrap();
        assert_eq!(sent, operation(&draft("propose"), Some(&e)).unwrap());
        e.etag = Some("v2".into());
        assert_ne!(sent, operation(&draft("respond"), Some(&e)).unwrap());
    }
    #[test]
    fn owner_preview_is_content_bound_expires_and_never_replays() {
        let tmp = tempfile::tempdir().unwrap();
        let s = Store::open(tmp.path()).unwrap();
        let token = gate(&s, None, "one", "op").unwrap().unwrap();
        assert!(gate(&s, Some(&token), "two", "op").is_err());
        s.db()
            .execute("UPDATE owner_previews SET expires=1", [])
            .unwrap();
        assert!(gate(&s, Some(&token), "one", "op").is_err());
        let token = gate(&s, None, "one", "op").unwrap().unwrap();
        assert_eq!(gate(&s, Some(&token), "one", "op").unwrap(), None);
        assert!(gate(&s, Some(&token), "one", "op").is_err());
        assert!(gate(&s, None, "changed", "op").is_err());
    }
}
