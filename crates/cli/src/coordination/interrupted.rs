//! Observer-only retirement for one interrupted paired trial. This module
//! is absent in the shipping build. It never opens a calendar provider.
use super::{Client, Request, snapshot_digest};
use crate::Store;
use anyhow::{Context, Result, ensure};
use calendar_sync_core::{Policy, Route, Tracked, fingerprint};
use calendar_sync_providers::{Account, ProviderKind};
use serde_json::{Value, json};

pub(super) fn empty() -> Value {
    json!({"version":1,"routes":[],"principals":{},"confirmations":[]})
}

pub(super) fn idle(s: &Value, generation: i64) -> Result<()> {
    ensure!(
        generation >= 2
            && s["generation"] == generation
            && s["observing"] == true
            && s.get("holder") == Some(&Value::Null)
            && s.get("conflict") == Some(&Value::Null)
            && s["expires"] == 0
            && s["pending"] == 0
            && s["in_flight"] == 0
            && s["enrolled"] == true
            && s["devices"]
                .as_array()
                .is_some_and(|d| d.len() == 2 && d.iter().all(|v| v["enrolled"] == true)),
        "Expected both enrolled pilots in settled observation at the specified generation"
    );
    Ok(())
}

pub(super) fn fixture(value: &Value, expected: &str) -> Result<Route> {
    ensure!(
        snapshot_digest(value)? == expected
            && value["version"] == 1
            && value["confirmations"] == json!([])
            && value["routes"].as_array().is_some_and(|a| a.len() == 1),
        "Expected only the interrupted direction"
    );
    let r: Route = serde_json::from_value(value["routes"][0].clone())?;
    let scope = r
        .from
        .account
        .strip_prefix("pair-")
        .and_then(|s| s.strip_suffix("-google"))
        .context("Expected a fixture source")?;
    ensure!(
        scope.len() == 12
            && scope
                .bytes()
                .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
            && r.to.account == format!("pair-{scope}-outlook")
            && r.from.calendar == "studio"
            && r.to.calendar == "office"
            && r.enabled
            && r.approved.is_some()
            && r.policy == Policy::default()
            && r.excluded.is_empty()
            && r.overrides.is_empty()
            && value["principals"].as_object().is_some_and(|a| a.len() == 2
                && a.contains_key(&r.from.account)
                && a.contains_key(&r.to.account))
            && Route::new(r.from.clone(), r.to.clone(), Policy::default())?.id == r.id,
        "The active direction is not an unmodified pair fixture"
    );
    Ok(r)
}

fn verify_keys(route: &Route, keys: &mut [String], evidence: &str) -> Result<()> {
    keys.sort();
    ensure!(
        keys.len() == 2
            && keys[0] != keys[1]
            && keys
                .iter()
                .all(|k| k.starts_with(&format!("scs1-{}-", route.id)))
            && fingerprint(&["interrupted-fixture-v1", &route.id, &keys[0], &keys[1]]) == evidence,
        "The two owned keys do not match the archived provider"
    );
    Ok(())
}

pub(super) fn owned(route: &Route, confirmed: &[Tracked], evidence: &str) -> Result<Vec<String>> {
    let mut pairs: Vec<_> = confirmed
        .iter()
        .map(|t| (t.receipt.id.as_str(), t.receipt.etag.as_str()))
        .collect();
    pairs.sort();
    ensure!(
        pairs == [("outlook-item-3", "\"v3\""), ("outlook-item-4", "\"v4\"")]
            && confirmed.iter().all(|t| t.mirror.title == "Busy"),
        "Expected both original and unedited fixture receipts"
    );
    let mut keys: Vec<_> = confirmed.iter().map(|t| t.mirror.key.clone()).collect();
    verify_keys(route, &mut keys, evidence)?;
    Ok(keys)
}

pub(crate) fn retire(
    store: &Store,
    group: &str,
    device: &str,
    generation: i64,
    evidence: &str,
    apply: bool,
) -> Result<Value> {
    let client = Client::load(store)?.context("Missing original enrollment")?;
    client.verify_google_retirement(store, group, device)?;
    let local = crate::portable_config(store)?;
    let expected = snapshot_digest(&local)?;
    let route = fixture(&local, &expected)?;
    ensure!(
        store.accounts()?
            == vec![
                Account {
                    id: route.from.account.clone(),
                    provider: ProviderKind::Google
                },
                Account {
                    id: route.to.account.clone(),
                    provider: ProviderKind::Outlook
                }
            ],
        "Unrelated pilot accounts"
    );
    let tracked = store.tracked(&route.id)?;
    if !tracked.is_empty() {
        let keys = owned(
            &route,
            &tracked.values().cloned().collect::<Vec<_>>(),
            evidence,
        )?;
        ensure!(keys.iter().eq(tracked.keys()), "Inconsistent local keys");
    }
    let before = client.call(Request::PullConfig)?;
    idle(&before["status"], generation)?;
    let active = before["snapshot"] == local;
    let owner = before["status"]["can_configure"] == true;
    let journal = super::retirement_evidence(store, &route.id)?;
    ensure!(journal.pending == 0, "Unsettled operations");
    if active {
        ensure!(
            before["policy"] == expected
                && client.seen.as_deref() == Some(&expected)
                && before["confirmed_mirrors"] == 2
                && journal.removed.is_empty(),
            "Unexpected remote policy or receipts"
        );
        owned(&route, &journal.confirmed, evidence)?;
        if apply {
            ensure!(
                owner && tracked.len() == 2,
                "The last writer with both receipts must close this fixture first"
            );
            client.call(Request::RetireFixture {
                generation,
                expected,
                evidence: evidence.into(),
            })?;
        }
    }
    if !apply && active {
        return Ok(
            json!({"changed":false,"owner":owner,"generation":generation,"observation":true,"verified":2,"retired":false}),
        );
    }
    // Recover an interrupted reply or finish the second computer. Do not
    // clear a local row until the empty policy and both tombstones agree.
    let mut journal = super::retirement_evidence(store, &route.id)?;
    verify_keys(&route, &mut journal.removed, evidence)?;
    ensure!(
        journal.pending == 0 && journal.confirmed.is_empty(),
        "Shared receipts remain"
    );
    let after = client.call(Request::PullConfig)?;
    idle(&after["status"], generation)?;
    let policy = snapshot_digest(&empty())?;
    ensure!(
        after["snapshot"] == empty()
            && after["policy"] == policy
            && after["confirmed_mirrors"] == 0,
        "Shared observation was not retired"
    );
    if apply {
        store.forget_route(&route.id)?;
        store.forget_account(&route.from.account)?;
        store.forget_account(&route.to.account)?;
        client.remember_policy(store, Some(&policy))?;
    }
    Ok(
        json!({"changed":apply,"owner":owner,"generation":generation,"observation":true,"verified":2,"retired":true}),
    )
}
