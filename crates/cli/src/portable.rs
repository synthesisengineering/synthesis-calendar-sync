use crate::{migration, store::Store};
use anyhow::{Result, ensure};
use calendar_sync_core::Route;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Snapshot {
    version: u8,
    principals: BTreeMap<String, String>,
    routes: Vec<Route>,
    confirmations: Value,
}

fn principals(store: &Store, routes: &[Route]) -> Result<BTreeMap<String, String>> {
    let names: BTreeSet<_> = routes
        .iter()
        .flat_map(|r| [&r.from.account, &r.to.account])
        .collect();
    names
        .into_iter()
        .map(|name| Ok((name.clone(), store.account_proof(name)?)))
        .collect()
}

pub(crate) fn portable_config(store: &Store) -> Result<Value> {
    let routes = store.routes()?;
    Ok(serde_json::to_value(Snapshot {
        version: 1,
        principals: principals(store, &routes)?,
        routes,
        confirmations: migration::export_confirmations(store)?,
    })?)
}

pub(crate) fn import_config(store: &Store, value: &Value) -> Result<()> {
    let snapshot: Snapshot = serde_json::from_value(value.clone())?;
    ensure!(
        snapshot.version == 1,
        "Unrecognized shared configuration version"
    );
    let mut ids = BTreeSet::new();
    for route in &snapshot.routes {
        let expected = Route::new(route.from.clone(), route.to.clone(), route.policy.clone())?;
        ensure!(
            expected.id == route.id && ids.insert(&route.id),
            "Invalid or repeated shared calendar direction"
        );
    }
    // Every alias is bound to its own independently signed-in provider principal before replacing policy.
    ensure!(
        principals(store, &snapshot.routes)? == snapshot.principals,
        "A connected account differs from the approved provider identity. Verify this device's connections before continuing."
    );
    let tx = store.db().unchecked_transaction()?;
    for current in store.routes()? {
        if !ids.contains(&current.id) {
            store.forget_route(&current.id)?;
        }
    }
    for route in &snapshot.routes {
        store.save_route(route)?;
    }
    migration::replace_confirmations(store.db(), &snapshot.confirmations)?;
    tx.execute("DELETE FROM previews", [])?;
    tx.commit()?;
    Ok(())
}
