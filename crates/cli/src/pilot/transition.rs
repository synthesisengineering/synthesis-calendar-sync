use super::{Phase, mode_lock, phase};
use crate::{Store, coordination};
use anyhow::{Context, Result, bail, ensure};
use calendar_sync_providers::BuildMode;
use fs2::FileExt;
use rusqlite::{Connection, Transaction, TransactionBehavior};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{fs, io::Read, path::Path};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Retirement {
    group: String,
    device: String,
    generation: i64,
    policy: String,
}

fn read_witness(dir: &Path) -> Result<Retirement> {
    let path = dir.join("physical-pair-clean.json");
    let meta = fs::symlink_metadata(&path)
        .context("Finish the two-computer pilot retirement on both computers first.")?;
    ensure!(
        meta.is_file() && meta.len() <= 4096,
        "Invalid pilot completion witness"
    );
    let mut bytes = Vec::new();
    fs::File::open(path)?.take(4097).read_to_end(&mut bytes)?;
    ensure!(bytes.len() <= 4096, "Pilot completion witness is too large");
    serde_json::from_slice(&bytes).context("Invalid pilot completion witness")
}

fn verify_local(db: &Connection) -> Result<()> {
    let ready: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM settings WHERE key='migration_mode' AND value='observation')
           AND NOT EXISTS(SELECT 1 FROM accounts) AND NOT EXISTS(SELECT 1 FROM routes)
           AND NOT EXISTS(SELECT 1 FROM account_proofs) AND NOT EXISTS(SELECT 1 FROM tracked)
           AND NOT EXISTS(SELECT 1 FROM migration_relations WHERE sample=0)
           AND NOT EXISTS(SELECT 1 FROM settings WHERE key='google_coord_setup')",
        [],
        |row| row.get(0),
    )?;
    ensure!(
        ready,
        "Complete local retirement first. This profile must be observing, with no accounts, routes, owned receipts, live migration relationships or unfinished Google setup."
    );
    Ok(())
}

fn verify_shared(w: &Retirement, remote: &Value) -> Result<()> {
    let state = &remote["status"];
    let empty = json!({"version":1,"routes":[],"principals":{},"confirmations":[]});
    ensure!(
        remote["snapshot"] == empty && remote["policy"] == w.policy && state["policy"] == w.policy,
        "The current published configuration must match the completed pilot and contain no routes, account principals or migration relationships."
    );
    ensure!(
        w.generation > 0
            && state["generation"] == w.generation
            && state["device"] == w.device
            && state["enrolled"] == true
            && state["observing"] == true
            && state.get("holder") == Some(&Value::Null)
            && state.get("conflict") == Some(&Value::Null)
            && state["pending"] == 0
            && state["in_flight"] == 0
            && remote["confirmed_mirrors"] == 0,
        "The Google group must still be in settled observation at the completed pilot generation, with no holder, open ownership choice, pending writes or owned mirrors."
    );
    ensure!(
        state["devices"]
            .as_array()
            .is_some_and(|d| d.len() == 2 && d.iter().all(|member| member["enrolled"] == true)),
        "The completed pilot requires both enrolled computers in its Google group."
    );
    Ok(())
}

fn clear_caches(db: &Connection) -> Result<()> {
    // Calendar state only. Keep both the OS-vault namespace and the entire
    // separate device identity / Google rollback-checkpoint database in place.
    db.execute_batch(
        "DELETE FROM classifications; DELETE FROM previews; DELETE FROM health;
        DELETE FROM migration_evidence; DELETE FROM migration_relations WHERE sample<>0;",
    )?;
    Ok(())
}

pub(super) fn interrupted(
    dir: &Path,
    mode: BuildMode,
    generation: i64,
    evidence: &str,
    confirm: bool,
) -> Result<Value> {
    let expected = match mode {
        BuildMode::GoogleCoordinationPilot => Phase::Pilot,
        BuildMode::Disposable => Phase::Fixture,
        BuildMode::Standard => bail!("A live profile cannot retire a test"),
    };
    ensure!(dir.join("state.sqlite").is_file(), "Missing original pilot");
    let gate = mode_lock(dir)?;
    FileExt::try_lock_exclusive(&gate).context("Close every pilot worker first")?;
    ensure!(phase(dir)? == Some(expected), "Wrong pilot profile");
    let old = read_witness(dir)?;
    ensure!(
        old.generation > 0 && old.generation.checked_add(2) == Some(generation),
        "Expected the observation immediately following a single interrupted writer"
    );
    let s = Store::open(dir)?;
    let _sync = s.lock()?;
    let tx = Transaction::new_unchecked(s.db(), TransactionBehavior::Immediate)?;
    let eligible: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM settings WHERE key='migration_mode' AND value='observation')
        AND NOT EXISTS(SELECT 1 FROM migration_relations WHERE sample=0)
        AND NOT EXISTS(SELECT 1 FROM settings WHERE key='google_coord_setup')
        AND (SELECT count(*) FROM account_proofs)=2
        AND NOT EXISTS(SELECT 1 FROM pragma_foreign_key_check)",
        [],
        |r| r.get(0),
    )?;
    ensure!(
        eligible,
        "Expected local observation with only the trial principals"
    );
    let result = coordination::interrupted::retire(
        &s,
        &old.group,
        &old.device,
        generation,
        evidence,
        confirm,
    )?;
    if confirm {
        verify_local(&tx)?;
        let remote = coordination::retired_snapshot(&s, &old.group, &old.device)?;
        verify_shared(&Retirement { generation, ..old }, &remote)?;
        tx.commit()?;
    }
    // Leave the historical witness alone. This is not a passed handback.
    Ok(result)
}

pub(super) fn run(dir: &Path, mode: BuildMode) -> Result<Value> {
    let (from, to) = match mode {
        BuildMode::GoogleCoordinationPilot => (Phase::Pilot, Phase::Standard),
        BuildMode::Disposable => (Phase::Fixture, Phase::RetiredFixture),
        BuildMode::Standard => bail!("Use the pilot build for this transition."),
    };
    ensure!(
        dir.join("state.sqlite").is_file(),
        "Choose the enrolled pilot's existing profile directory."
    );
    let gate = mode_lock(dir)?;
    FileExt::try_lock_exclusive(&gate)
        .context("Stop the pilot watch and close other profile commands before transitioning.")?;
    match phase(dir)? {
        Some(current) if current == to => {
            return Ok(json!({"already_transitioned":true,"changed":false}));
        }
        Some(current) if current == from => (),
        _ => bail!(
            "This profile was not created by this pilot build. Choose its original enrolled directory."
        ),
    }
    let s = Store::open(dir)?;
    let _sync = s.lock()?;
    let witness = read_witness(dir)?;
    let tx = Transaction::new_unchecked(s.db(), TransactionBehavior::Immediate)?;
    verify_local(&tx)?;
    let remote = coordination::retired_snapshot(&s, &witness.group, &witness.device)?;
    verify_shared(&witness, &remote)?;
    clear_caches(&tx)?;
    tx.commit()?;
    // The rename is the cutover. A crash before it leaves a clean pilot whose
    // verifier can be run again. After it, even older pilot builds refuse
    // the existing database because the physical pilot marker is gone.
    finish(dir, from, to)?;
    Ok(
        json!({"changed":true, "profile_mode":if to == Phase::Standard {"standard"} else {"disposable"},
        "observation":true,"group_fingerprint":witness.group,"device":witness.device,"enrolled":true,
        "accounts":0,"routes":0,"pending":0,"in_flight":0,"confirmed_mirrors":0}),
    )
}

fn finish(dir: &Path, from: Phase, to: Phase) -> Result<()> {
    fs::rename(dir.join(from.marker()), dir.join(to.marker()))?;
    #[cfg(unix)]
    fs::File::open(dir)?.sync_all()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pilot;

    fn retired() -> (Retirement, Value) {
        let w = Retirement {
            group: "group".into(),
            device: "home".into(),
            generation: 8,
            policy: "empty-policy".into(),
        };
        let snapshot = json!({"version":1,"routes":[],"principals":{},"confirmations":[]});
        let status = json!({"generation":8,"enrolled":true,"device":"home","observing":true,
            "holder":null,"conflict":null,"policy":"empty-policy","pending":0,"in_flight":0,
            "devices":[{"device":"home","enrolled":true},{"device":"travel","enrolled":true}]});
        (
            w,
            json!({"policy":"empty-policy","status":status,"snapshot":snapshot,"confirmed_mirrors":0}),
        )
    }

    #[test]
    fn rejects_unretired_authority_revisions() -> Result<()> {
        let (w, good) = retired();
        verify_shared(&w, &good)?;
        for (path, changed) in [
            ("/status/observing", json!(false)),
            ("/status/pending", json!(1)),
            ("/status/in_flight", json!(1)),
            ("/confirmed_mirrors", json!(1)),
            ("/status/holder", json!("home")),
            ("/status/conflict", json!({})),
            ("/status/device", json!("other")),
            ("/status/enrolled", json!(false)),
            ("/status/devices/1/enrolled", json!(false)),
            ("/status/devices", json!([])),
            ("/status/generation", json!(9)),
            ("/policy", Value::Null),
            ("/snapshot/routes", json!([{}])),
            ("/snapshot/principals", json!({"a":"b"})),
            ("/snapshot/confirmations", json!([{}])),
        ] {
            let mut modified = good.clone();
            *modified.pointer_mut(path).unwrap() = changed;
            assert!(verify_shared(&w, &modified).is_err(), "{path}");
        }
        Ok(())
    }

    #[test]
    fn residual_owned_state_or_managed_local_mode_blocks_the_cutover() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let s = Store::open(tmp.path())?;
        verify_local(s.db())?;
        for sql in [
            "UPDATE settings SET value='managed' WHERE key='migration_mode'",
            "INSERT INTO accounts VALUES('example','{}')",
            "INSERT INTO routes VALUES('sample','{}')",
            "INSERT INTO settings VALUES('google_coord_setup','unfinished')",
            "INSERT INTO migration_relations VALUES('example',0,'route','source','dest','remote','linked')",
        ] {
            let tx = s.db().unchecked_transaction()?;
            tx.execute(sql, [])?;
            assert!(verify_local(&tx).is_err());
            tx.rollback()?;
        }
        s.db().execute_batch(
            "PRAGMA foreign_keys=OFF; INSERT INTO tracked VALUES('orphan','key','{}');",
        )?;
        assert!(verify_local(s.db()).is_err());
        Ok(())
    }

    #[test]
    fn only_the_atomic_cutover_admits_a_standard_profile() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let dir = tmp.path();
        let (gate, s) = pilot::open(dir, BuildMode::GoogleCoordinationPilot)?;
        let competing = mode_lock(dir)?;
        assert!(FileExt::try_lock_exclusive(&competing).is_err());
        assert!(pilot::open(dir, BuildMode::Standard).is_err());
        // Interrupted after cleaning but before the rename: unambiguously a
        // pilot, and another invocation can repeat the checks and finish it.
        let tx = s.db().unchecked_transaction()?;
        clear_caches(&tx)?;
        tx.commit()?;
        drop(s);
        drop(gate);
        assert!(pilot::open(dir, BuildMode::Standard).is_err());
        {
            let lock = mode_lock(dir)?;
            FileExt::try_lock_exclusive(&lock)?;
            assert!(pilot::open(dir, BuildMode::GoogleCoordinationPilot).is_err());
            finish(dir, Phase::Pilot, Phase::Standard)?;
        }
        assert!(!dir.join(Phase::Pilot.marker()).exists());
        assert!(pilot::open(dir, BuildMode::GoogleCoordinationPilot).is_err());
        assert!(pilot::open(dir, BuildMode::Disposable).is_err());
        let (_gate, reopened) = pilot::open(dir, BuildMode::Standard)?;
        verify_local(reopened.db())?;
        Ok(())
    }
}
