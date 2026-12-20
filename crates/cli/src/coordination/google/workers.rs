//! One revision and one fail-closed journal for the existing Mac provider jobs.
//! The test authority stays retired. Only the original enrolled pair may stage
//! the new, separately activated record. Polling never refreshes a lease.
use super::{
    Client, Documents, Envelope, Request, Store, WriteOutcome, authority, dispatch, snapshot,
};
use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    fs,
    io::{self, IsTerminal, Read},
};

/// All data is inside the enrolled pair's encrypted authority. Count *attempts*
/// before a send, including calls whose result is unknown on either computer.
#[derive(Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Safety {
    paused: bool,
    choices: std::collections::BTreeMap<String, String>,
    #[serde(default)]
    exceptions: std::collections::BTreeMap<String, (usize, String, [i64; 2])>,
    spend: Vec<(i64, usize, bool)>,
    bulk: Option<Batch>,
}

type Mutation = (usize, String, String, [i64; 2]);
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Batch {
    generation: i64,
    until: i64,
    ops: Vec<Mutation>,
}

impl Safety {
    fn charge(&mut self, now: i64, generation: i64, target: usize, intent: &Value) -> Result<()> {
        self.spend.retain(|(at, _, _)| now - *at < 600);
        let retire = intent["action"] == "retire";
        if let Some(batch) = &mut self.bulk {
            ensure!(
                batch.generation == generation && batch.until > now,
                "Batch approval expired"
            );
            let range = if intent["record"]["span"].is_array() {
                [
                    intent["record"]["span"][0].as_i64(),
                    intent["record"]["span"][1].as_i64(),
                ]
            } else {
                [
                    intent["period"]["start"].as_i64(),
                    intent["period"]["end"].as_i64(),
                ]
            };
            let pos = batch
                .ops
                .iter()
                .position(|(dst, action, key, [start, end])| {
                    *dst == target
                        && intent["action"] == *action
                        && intent["slot"] == *key
                        && range == [Some(*start), Some(*end)]
                })
                .context("Mutation outside approved preview")?;
            batch.ops.remove(pos);
        } else {
            let moves = self.spend.iter().filter(|entry| !entry.2).count();
            let allowed = if retire {
                self.spend.len() - moves < 2
            } else {
                moves < 12
                    && self
                        .spend
                        .iter()
                        .filter(|entry| !entry.2 && entry.1 == target)
                        .count()
                        < 5
            };
            ensure!(allowed, "Review the rolling change limit");
        }
        self.spend.push((now, target, retire));
        Ok(())
    }
}

fn same_marker(old: &Value, new: &Value) -> bool {
    if old == new {
        return true;
    }
    fn stable(tag: &Value) -> Option<&str> {
        let (base, proof) = tag.as_str()?.rsplit_once('.')?;
        let (generation, reference) = base.strip_prefix("v2.")?.split_once('.')?;
        (!generation.is_empty()
            && generation.len() <= 12
            && generation.bytes().all(|b| b.is_ascii_digit())
            && super::hash_ok(reference)
            && super::hash_ok(proof))
        .then_some(base)
    }
    stable(old).is_some_and(|base| Some(base) == stable(new))
}

#[derive(Serialize, Deserialize)]
pub(in crate::coordination) struct Jobs {
    home: String,
    origin: String,
    verified: Option<i64>,
    active: bool,
    holder: Option<String>,
    generation: i64,
    expires: i64,
    clock: i64,
    last_pass: Option<i64>,
    running: bool,
    pending: Option<Value>,
    journal: Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    proposal: Option<Proposal>,
    #[serde(default)]
    safety: Safety,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Proposal {
    by: String,
    generation: i64,
    until: i64,
    plan: Layout,
}

// Slots are append-only receipt identities. Reordering or removing a calendar
// from the view can never redirect an existing receipt to another account.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Layout {
    revision: u64,
    registered: Vec<String>,
    enabled: Vec<usize>,
    directions: Vec<[usize; 2]>,
    protected: Vec<usize>,
    kept: Vec<Vec<String>>,
    proof: String,
}

impl Layout {
    fn validate(&self) -> Result<()> {
        let n = self.registered.len();
        let canonical = |indexes: &[usize]| {
            indexes.iter().all(|&i| i < n) && indexes.windows(2).all(|p| p[0] < p[1])
        };
        ensure!(
            self.revision > 0
                && super::hash_ok(&self.proof)
                && n > 0
                && n <= 128
                && canonical(&self.enabled)
                && canonical(&self.protected)
                && self
                    .registered
                    .iter()
                    .enumerate()
                    .all(|(i, k)| super::hash_ok(k) && !self.registered[..i].contains(k))
                && self.protected.iter().all(|i| self.enabled.contains(i))
                && self.directions.len() <= 1024
                && self.directions.windows(2).all(|p| p[0] < p[1])
                && self.directions.iter().all(|[s, d]| s != d
                    && self.enabled.contains(s)
                    && (*d == n || self.enabled.contains(d)))
                && self.kept.len() == n + 1
                && self
                    .kept
                    .iter()
                    .all(|v| v.iter().all(|s| super::hash_ok(s))
                        && v.windows(2).all(|p| p[0] < p[1])),
            "Invalid paired calendar choices"
        );
        Ok(())
    }
    fn grants(&self, dst: usize) -> bool {
        self.protected.contains(&dst) || self.directions.iter().any(|p| p[1] == dst)
    }
}

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
enum Action {
    Inspect,
    Review {
        key: String,
        decision: String,
    },
    Missing {
        key: String,
        target: usize,
        slot: String,
        record: Value,
        decision: String,
    },
    HoldWrites {
        paused: bool,
    },
    ApproveBatch {
        ops: Vec<Mutation>,
    },
    Configure {
        plan: Layout,
        accept: bool,
    },
    CancelConfiguration {
        proof: String,
    },
    Stage {
        home: String,
        journal: Value,
    },
    Verify,
    Activate,
    Begin,
    Handback,
    Issue {
        intent: Value,
    },
    Confirm {
        journal: Value,
    },
    Finish {
        journal: Value,
    },
    Pause,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Update {
    sequence: Option<i64>,
    action: Action,
}
#[derive(Deserialize)]
struct Witness {
    group: String,
    device: String,
    generation: i64,
    policy: String,
}

impl Jobs {
    pub(in crate::coordination) fn public_status(&self, mut v: Value, now: i64) -> Result<Value> {
        ensure!(
            v["enrolled"] == true && now >= self.clock,
            "Check authority identity and time"
        );
        let writer =
            self.active && self.expires > now && self.holder.as_deref() == v["device"].as_str();
        v["role"] = json!(if writer { "writer" } else { "standby" });
        v["generation"] = json!(self.generation);
        v["holder"] = json!(self.holder);
        v["expires"] = json!(self.expires);
        v["home"] = json!(self.home);
        v["observing"] = json!(!self.active);
        v["pending"] = json!(usize::from(self.pending.is_some()));
        v["in_flight"] = v["pending"].clone();
        v["settling"] = json!(self.pending.is_some());
        v["can_configure"] = json!(false);
        v["last_progress"] = json!(self.last_pass);
        v["paired_jobs"] = json!(true);
        Ok(v)
    }

    fn stage(home: String, journal: Value, status: &Value, now: i64) -> Result<Self> {
        let device = status["device"].as_str().context("Missing origin")?;
        ensure!(
            home != device
                && status["devices"]
                    .as_array()
                    .is_some_and(|devices| devices.len() == 2
                        && devices.iter().any(|v| v["device"] == home)
                        && devices.iter().all(|v| v["enrolled"] == true)),
            "Pair both Macs first"
        );
        validate_journal(&journal)?;
        Ok(Self {
            home,
            origin: device.into(),
            verified: None,
            active: false,
            holder: None,
            generation: status["generation"]
                .as_i64()
                .context("Missing generation")?,
            expires: 0,
            clock: now,
            last_pass: None,
            running: false,
            pending: None,
            proposal: None,
            safety: Safety::default(),
            journal,
        })
    }

    fn elect(&mut self, device: &str, now: i64, seconds: i64) -> Result<()> {
        self.generation = self
            .generation
            .checked_add(1)
            .context("Generation exhausted")?;
        self.proposal = None;
        self.safety.bulk = None;
        self.holder = Some(device.into());
        self.expires = now.checked_add(seconds).context("Invalid lease")?;
        self.running = false;
        Ok(())
    }

    fn apply(&mut self, device: &str, now: i64, seconds: i64, action: Action) -> Result<()> {
        ensure!(
            now >= self.clock && (120..=3600).contains(&seconds),
            "Check coordination time and lease"
        );
        ensure!(
            device == self.home || device == self.origin,
            "Different device"
        );
        let current = self.holder.as_deref() == Some(device) && self.expires > now;
        if self
            .safety
            .bulk
            .as_ref()
            .is_some_and(|b| b.until <= now || self.generation != b.generation)
        {
            self.safety.bulk = None;
        }
        match action {
            Action::Missing {
                key,
                target,
                slot,
                record,
                decision,
            } => {
                ensure!(
                    self.pending.is_none()
                        && !self.running
                        && super::hash_ok(&key)
                        && target < google_count(&self.journal)?
                        && matches!(decision.as_str(), "suppress" | "restore"),
                    "Invalid missing block decision"
                );
                if let Some((dst, prior, _)) = self.safety.exceptions.get(&key) {
                    ensure!(
                        *dst == target && *prior == slot && decision == "restore",
                        "Different exception"
                    );
                    self.safety.exceptions.remove(&key);
                } else {
                    let span: [i64; 2] = serde_json::from_value(record["span"].clone())?;
                    ensure!(
                        span[1] > now
                            && receipts(&self.journal, target)?.get(&slot) == Some(&record)
                            && record["etag"].is_string(),
                        "Changed block"
                    );
                    let state = &mut self.journal["google"][target];
                    let generation = state["generation"][&slot]
                        .as_u64()
                        .unwrap_or_default()
                        .checked_add(1)
                        .context("Invalid generation")?;
                    state["owned"]
                        .as_object_mut()
                        .context("No ownership")?
                        .remove(&slot);
                    state["absent"]
                        .as_object_mut()
                        .context("No observation")?
                        .remove(&slot);
                    state["generation"][&slot] = json!(generation);
                    if decision == "suppress" {
                        self.safety.exceptions.insert(key, (target, slot, span));
                    }
                }
                self.safety.bulk = None;
                self.proposal = None;
            }
            Action::Review { key, decision } => {
                ensure!(
                    !self.running && self.pending.is_none() && super::hash_ok(&key),
                    "Review changed"
                );
                if decision == "undo" {
                    ensure!(
                        self.safety.choices.remove(&key).is_some(),
                        "No current decision"
                    );
                } else {
                    ensure!(
                        matches!(decision.as_str(), "original" | "copy" | "local")
                            && (self.safety.choices.len() < 2000
                                || self.safety.choices.contains_key(&key)),
                        "Invalid review"
                    );
                    self.safety.choices.insert(key, decision);
                }
                self.safety.bulk = None;
                self.proposal = None;
            }
            Action::ApproveBatch { ops } => {
                let max = google_count(&self.journal)?;
                ensure!(
                    self.active
                        && !self.safety.paused
                        && !self.running
                        && self.pending.is_none()
                        && !ops.is_empty()
                        && ops.len() <= 60
                        && ops.iter().all(|(dst, act, key, [a, b])| *dst <= max
                            && matches!(act.as_str(), "create" | "move" | "retire")
                            && !key.is_empty()
                            && key.len() <= 128
                            && a < b)
                        && ops
                            .iter()
                            .map(|(dst, _, key, _)| (dst, key))
                            .collect::<std::collections::BTreeSet<_>>()
                            .len()
                            == ops.len(),
                    "Invalid batch approval"
                );
                // A large plan fails preflight *before* Begin can renew an expired
                // lease. The approved list and the next generation must be stored
                // in one conditional write, or elect() would discard the approval.
                // No pass has begun. Home must recheck the exact list on its tick.
                if self.expires <= now {
                    ensure!(
                        self.proposal.as_ref().is_none_or(|p| p.until <= now)
                            && self.safety.bulk.is_none(),
                        "Check outstanding settings or approvals"
                    );
                    self.elect(&self.home.clone(), now, seconds)?;
                }
                self.safety.bulk = Some(Batch {
                    generation: self.generation,
                    until: now
                        .checked_add(600)
                        .context("Invalid approval time")?
                        .min(self.expires),
                    ops,
                });
            }
            Action::HoldWrites { paused } => {
                ensure!(
                    self.pending.is_none()
                        && !self.running
                        && self.active == paused
                        && self.safety.paused != paused,
                    "Wait for a settled job or check pause owner"
                );
                self.safety.paused = paused;
                self.safety.bulk = None;
                self.proposal = None;
                self.verified = None;
                if paused {
                    self.holder = None;
                    self.expires = 0;
                } else {
                    self.elect(&self.home.clone(), now, seconds)?;
                }
                self.active = !paused;
            }
            Action::Configure { plan, accept } => {
                ensure!(
                    self.active && self.expires > now && !self.running && self.pending.is_none(),
                    "Wait for a settled active writer"
                );
                plan.validate()?;
                let old = &self.journal["policy"]["routing"];
                let n = google_count(&self.journal)?;
                let prior = old["revision"].as_u64().unwrap_or_default();
                ensure!(
                    prior.checked_add(1) == Some(plan.revision)
                        && plan.registered.len() >= n
                        && (old.is_null() || old["registered"] == json!(&plan.registered[..n])),
                    "Stale settings or reassigned account"
                );
                if !accept {
                    ensure!(
                        self.proposal.as_ref().is_none_or(|p| p.until <= now),
                        "A change already awaits review"
                    );
                    self.proposal = Some(Proposal {
                        by: device.into(),
                        generation: self.generation,
                        until: now.checked_add(1800).context("Clock")?,
                        plan,
                    });
                } else {
                    let p = self
                        .proposal
                        .as_ref()
                        .context("Missing settings proposal")?;
                    ensure!(
                        p.by != device
                            && p.generation == self.generation
                            && now < p.until
                            && p.plan == plan,
                        "Other Mac must approve the same fresh preview"
                    );
                    let mut next = self.journal.clone();
                    for _ in n..plan.registered.len() {
                        next["google"]
                            .as_array_mut()
                            .context("Missing ownership")?
                            .push(json!({"owned":{},"absent":{},"generation":{}}));
                        for key in ["before", "series"] {
                            next["policy"][key]
                                .as_array_mut()
                                .context("Missing baseline")?
                                .push(json!({}));
                        }
                    }
                    // Invalidate legacy readers even for a change with the same account count.
                    next["policy"]["accounts"] = json!(plan.proof);
                    next["policy"]["routing"] = serde_json::to_value(&plan)?;
                    validate_journal(&next)?;
                    self.journal = next;
                    self.proposal = None;
                }
            }
            Action::CancelConfiguration { proof } => {
                ensure!(
                    self.proposal
                        .as_ref()
                        .is_some_and(|p| p.plan.proof == proof),
                    "Proposal already changed"
                );
                self.proposal = None;
            }
            Action::Verify => {
                ensure!(
                    !self.active
                        && !self.safety.paused
                        && device == self.home
                        && self.pending.is_none(),
                    "Home must verify the staged receipts"
                );
                self.verified = Some(now);
            }
            Action::Activate => {
                ensure!(
                    !self.active
                        && !self.safety.paused
                        && device == self.origin
                        && self.pending.is_none()
                        && self.verified.is_some_and(|t| now - t < seconds),
                    "Require fresh Home verification and a stopped origin"
                );
                self.elect(&self.home.clone(), now, seconds)?;
                self.active = true;
                self.verified = None;
            }
            Action::Begin => {
                ensure!(
                    self.active && self.pending.is_none(),
                    "Paused or awaiting provider proof"
                );
                if self.expires <= now {
                    self.elect(device, now, seconds)?;
                } else {
                    ensure!(current && !self.running, "Another pass owns the group");
                }
                self.running = true;
            }
            Action::Handback => {
                ensure!(
                    self.active
                        && device == self.home
                        && !current
                        && !self.running
                        && self.pending.is_none(),
                    "Finish the current pass before returning to Home"
                );
                self.elect(device, now, seconds)?;
            }
            Action::Issue { intent } => {
                ensure!(
                    self.active
                        && current
                        && self.running
                        && self.pending.is_none()
                        && self.expires - now > 60,
                    "No current send permit"
                );
                let target = intent_target(&self.journal, &intent)?;
                if !self.journal["policy"]["routing"].is_null() {
                    let layout: Layout =
                        serde_json::from_value(self.journal["policy"]["routing"].clone())?;
                    ensure!(layout.grants(target), "Direction disabled");
                }
                ensure!(
                    intent.is_object()
                        && matches!(
                            intent["action"].as_str(),
                            Some("create" | "move" | "retire")
                        )
                        && serde_json::to_vec(&intent)?.len() <= 8192,
                    "Invalid calendar intent"
                );
                self.safety.charge(now, self.generation, target, &intent)?;
                self.pending = Some(intent);
            }
            Action::Confirm { journal } => {
                // A positive readback can resolve a lost reply after expiry.
                // Neither expiry, pause, nor handback alone clears an issued intent.
                ensure!(
                    self.pending.is_some() && (current || self.expires <= now),
                    "No outstanding write for this computer"
                );
                verify_delta(&self.journal, &journal, self.pending.as_ref(), now)?;
                self.replace(journal)?;
                self.pending = None;
                if !current {
                    self.running = false;
                }
            }
            Action::Finish { journal } => {
                ensure!(
                    self.active && current && self.running && self.pending.is_none(),
                    "Pass is not settled"
                );
                verify_delta(&self.journal, &journal, None, now)?;
                self.replace(journal)?;
                self.running = false;
                self.safety.bulk = None;
                self.last_pass = Some(now);
                self.expires = now.checked_add(seconds).context("Invalid expiry")?;
            }
            Action::Pause => {
                self.proposal = None;
                self.safety.bulk = None;
                self.safety.paused = false;
                self.active = false;
                self.running = false;
                self.verified = None;
                self.holder = None;
                self.expires = 0;
                self.generation = self
                    .generation
                    .checked_add(1)
                    .context("Invalid generation")?;
            }
            _ => bail!("Invalid job transition"),
        }
        self.clock = now;
        Ok(())
    }

    fn replace(&mut self, journal: Value) -> Result<()> {
        validate_journal(&journal)?;
        ensure!(
            journal["policy"] == self.journal["policy"],
            "Route identity changed"
        );
        self.journal = journal;
        Ok(())
    }
}

fn google_count(v: &Value) -> Result<usize> {
    Ok(v["google"]
        .as_array()
        .context("Missing calendar registry")?
        .len())
}

fn intent_target(v: &Value, op: &Value) -> Result<usize> {
    let n = google_count(v)?;
    let i = usize::try_from(op["target"].as_u64().context("Missing destination")?)?;
    // The signed EventKit helper speaks the original numeric wire format.
    // Journal v2 always disambiguates the provider before consulting any slot.
    match op.get("provider") {
        Some(s) if s == "google" && i < n => Ok(i),
        Some(s) if s == "icloud" && i == 3 => Ok(n),
        None if v["policy"]["routing"].is_null() && n == 3 && i <= n => Ok(i),
        _ => bail!("Invalid calendar target"),
    }
}

fn receipts(v: &Value, i: usize) -> Result<&serde_json::Map<String, Value>> {
    let map = if i == google_count(v)? {
        &v["personal"]["receipts"]
    } else {
        &v["google"][i]["owned"]
    };
    map.as_object().context("Missing ownership map")
}

fn verify_delta(old: &Value, new: &Value, pending: Option<&Value>, now: i64) -> Result<()> {
    let cloud = google_count(old)?;
    ensure!(google_count(new)? == cloud, "Receipt set changed");
    let expected = if let Some(op) = pending {
        let target = intent_target(old, op)?;
        let slot = op["slot"].as_str().context("Missing occurrence")?;
        ensure!(!slot.is_empty(), "Invalid intent");
        let before = receipts(old, target)?.get(slot);
        let after = receipts(new, target)?.get(slot);
        match op["action"].as_str() {
            Some("retire") => ensure!(before.is_some() && after.is_none(), "Unresolved retirement"),
            Some("create" | "move") => {
                ensure!(
                    (op["action"] == "create") == before.is_none(),
                    "Wrong operation"
                );
                let row = after.context("Missing verified receipt")?;
                if target == cloud {
                    ensure!(
                        row["period"] == op["period"]
                            && row["uid"].as_str().is_some_and(super::hash_ok)
                            && before.is_none_or(
                                |v| v["uid"] == row["uid"] && v["uid"] == op["previous"]
                            ),
                        "iCloud identity or interval changed"
                    );
                } else {
                    ensure!(
                        ["id", "tag", "span"]
                            .iter()
                            .all(|k| !row[k].is_null() && row[k] == op["record"][k])
                            && row["etag"].as_str().is_some_and(|s| !s.is_empty())
                            && before.is_none_or(
                                |v| v["id"] == row["id"] && same_marker(&v["tag"], &row["tag"])
                            ),
                        "Google receipt differs from the approved operation"
                    );
                }
            }
            _ => bail!("Unknown write"),
        }
        Some((target, slot))
    } else {
        None
    };
    for i in 0..=cloud {
        let a = receipts(old, i)?;
        let b = receipts(new, i)?;
        for slot in a.keys().chain(b.keys()) {
            if expected == Some((i, slot.as_str())) || a.get(slot) == b.get(slot) {
                continue;
            }
            let prior = a.get(slot).context("Unissued ownership")?;
            let same = i == cloud
                && b.get(slot).is_some_and(|row| {
                    row["uid"] == prior["uid"] && row["period"] == prior["period"]
                });
            let expired = i == cloud
                && !b.contains_key(slot)
                && prior["period"]["end"].as_i64().is_some_and(|e| e <= now);
            ensure!(same || expired, "An unrelated ownership record changed");
        }
    }
    Ok(())
}

fn validate_journal(v: &Value) -> Result<()> {
    let n = if v["policy"]["routing"].is_null() {
        3
    } else {
        let layout: Layout = serde_json::from_value(v["policy"]["routing"].clone())?;
        layout.validate()?;
        ensure!(
            v["policy"]["accounts"] == layout.proof
                && ["before", "series"].iter().all(|k| v["policy"][k]
                    .as_array()
                    .is_some_and(|a| a.len() == layout.registered.len())),
            "Different calendar registry"
        );
        layout.registered.len()
    };
    ensure!(
        v.as_object().is_some_and(|row| row.len() == 3)
            && v["policy"].is_object()
            && v["google"]
                .as_array()
                .is_some_and(|s| s.len() == n && s.iter().all(|row| row["owned"].is_object()))
            && v["personal"]["receipts"].is_object(),
        "Invalid portable receipts"
    );
    Ok(())
}

// An inspection never commits the prefix it reads, issues a permit, or
// extends a lease. Group::read still verifies the encrypted document and its
// monotonic checkpoint. A later write must lock and match the exact revision.
fn mutation_lock(store: &Store, action: &Action) -> Result<Option<fs::File>> {
    match action {
        Action::Inspect => Ok(None),
        _ => store.lock().map(Some),
    }
}

// Never print receipts on a terminal or take keys / unprotected data via argv.
pub(in crate::coordination) fn run(store: &Store) -> Result<Value> {
    ensure!(
        !io::stdin().is_terminal() && !io::stdout().is_terminal(),
        "Use the paired Mac job"
    );
    let mut bytes = Vec::new();
    io::stdin().lock().take(2_000_001).read_to_end(&mut bytes)?;
    ensure!(bytes.len() <= 2_000_000, "Job update is too large");
    let Update { sequence, action } = serde_json::from_slice(&bytes)
        .ok()
        .context("Invalid job request")?;
    let _lock = mutation_lock(store, &action)?;
    ensure!(
        fs::symlink_metadata(store.dir.join(".standard-after-calendar-pilot"))?.is_file(),
        "An independently retired pilot is required"
    );
    let w: Witness =
        serde_json::from_slice(&fs::read(store.dir.join("physical-pair-clean.json"))?)?;
    let c = Client::load(store)?.context("No enrolled computer")?;
    c.verify_google_retirement(store, &w.group, &w.device)?;
    let b = c.binding().context("Google required")?;
    let local:bool=store.db().query_row(
        "SELECT NOT EXISTS(SELECT 1 FROM accounts) AND NOT EXISTS(SELECT 1 FROM routes)
         AND NOT EXISTS(SELECT 1 FROM tracked) AND EXISTS(SELECT 1 FROM settings WHERE key='migration_mode' AND value='observation')",
         [],|row|row.get(0))?;
    ensure!(
        local && c.seen.as_deref() == Some(w.policy.as_str()),
        "Use the original retired profile"
    );
    let docs = Documents::open(&b.vault)?;
    ensure!(super::owner(&docs)? == b.owner, "Google account changed");
    let raw = b.verify()?;
    let aad = b.associated();
    let group = dispatch::Group {
        dir: &store.dir,
        binding: b,
        docs: &docs,
        key: &raw,
        aad: aad.as_bytes(),
    };
    let (doc, mut state) = group.read()?;
    let now = doc.server_time;
    let mut db = state.database()?;
    let auth = authority::apply(
        &mut db,
        None,
        Envelope {
            device: c.device.clone(),
            secret: c.secret.clone(),
            request: Request::PullConfig,
        },
        Some(now),
    )?;
    let status = &auth["status"];
    ensure!(
        w.generation > 0
            && status["generation"] == w.generation
            && status["policy"] == w.policy
            && status["enrolled"] == true
            && status["holder"] == Value::Null
            && status["observing"] == true
            && status["conflict"].is_null()
            && status["pending"] == 0
            && status["in_flight"] == 0
            && auth["confirmed_mirrors"] == 0
            && auth["snapshot"]
                == json!({"version":1,"routes":[],"principals":{},"confirmations":[]}),
        "The original group is no longer retired"
    );
    let seconds = status["lease_seconds"].as_i64().context("Missing lease")?;
    let issuing = matches!(action, Action::Issue { .. });
    let settling = matches!(action, Action::Confirm { .. } | Action::Pause);
    let mut observed = now;
    if !matches!(action, Action::Inspect) {
        ensure!(
            sequence == Some(state.sequence),
            "Another computer advanced the journal"
        );
        if let Action::Stage { home, journal } = action {
            if let Some(old) = &state.workers {
                ensure!(
                    !old.active
                        && old.origin == c.device
                        && old.home == home
                        && old.pending.is_none()
                        && old.generation == w.generation,
                    "An active or previously active group cannot be restaged"
                );
            }
            state.workers = Some(Jobs::stage(home, journal, status, now)?);
        } else {
            state
                .workers
                .as_mut()
                .context("No verified transfer")?
                .apply(&c.device, now, seconds, action)?;
        }
        let op = authority::nonce()?;
        state.record_workers(&op)?;
        let encoded = snapshot::encode(&state, &raw, aad.as_bytes())?;
        ensure!(
            encoded.len() <= snapshot::MAX_TEXT * 9 / 10 || settling,
            "Too little space for a safe transfer"
        );
        ensure!(
            docs.replace(&b.document, &doc, &encoded)? != WriteOutcome::Stale,
            "Ownership changed"
        );
        // Even a successful ACK can arrive after the group changed. Never retry
        // a mutation against a different revision in the same provider pass.
        let (actual, confirmed) = group.read()?;
        ensure!(
            confirmed.sequence == state.sequence
                && confirmed.contains(&op)
                && actual.text == encoded,
            "The job change has not been verified. Reconcile before proceeding."
        );
        observed = actual.server_time;
        if issuing {
            let jobs = confirmed.workers.as_ref().context("Missing job")?;
            ensure!(
                observed >= now
                    && jobs.expires - observed > 30
                    && jobs.pending.is_some()
                    && jobs.holder.as_ref() == Some(&c.device),
                "Send window expired"
            );
        }
    }
    let info = match &state.workers {
        Some(j) => j.public_status(status.clone(), observed)?,
        None => status.clone(),
    };
    Ok(
        json!({"sequence":state.sequence,"now":observed,"group":w.group,
        "device":c.device,"status":info,"jobs":state.workers}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn inspection_cannot_occupy_the_writer_slot_in_either_order() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let reader = Store::open(temp.path())?;
        let writer = Store::open(temp.path())?;
        let first = mutation_lock(&reader, &Action::Inspect)?;
        let busy = mutation_lock(&writer, &Action::Begin)?;
        assert!(busy.is_some() && first.is_none());
        assert!(mutation_lock(&reader, &Action::Inspect)?.is_none());
        for action in [
            Action::Begin,
            Action::Handback,
            Action::Issue {
                intent: Value::Null,
            },
            Action::Confirm {
                journal: Value::Null,
            },
            Action::Finish {
                journal: Value::Null,
            },
            Action::Pause,
        ] {
            assert!(mutation_lock(&reader, &action).is_err());
        }
        drop(busy);
        assert!(mutation_lock(&reader, &Action::Begin)?.is_some());
        Ok(())
    }

    fn fixture() -> Jobs {
        Jobs::stage("home".into(),json!({"policy":{"zone":"UTC"},"google":[{"owned":{}},{"owned":{}},{"owned":{}}],"personal":{"receipts":{}}}),
            &json!({"device":"travel","generation":22,"devices":[{"device":"home","enrolled":true},{"device":"travel","enrolled":true}]}),10).unwrap()
    }
    fn active() -> Jobs {
        let mut j = fixture();
        j.apply("home", 11, 900, Action::Verify).unwrap();
        j.apply("travel", 12, 900, Action::Activate).unwrap();
        j
    }
    #[test]
    fn review_and_pause_survive_both_macs() {
        let mut j = active();
        let key = "a".repeat(64);
        j.apply(
            "travel",
            13,
            900,
            Action::Review {
                key: key.clone(),
                decision: "original".into(),
            },
        )
        .unwrap();
        j.apply("travel", 14, 900, Action::HoldWrites { paused: true })
            .unwrap();
        assert!(j.apply("home", 15, 900, Action::Begin).is_err());
        j.apply("home", 16, 900, Action::HoldWrites { paused: false })
            .unwrap();
        let mut j: Jobs = serde_json::from_slice(&serde_json::to_vec(&j).unwrap()).unwrap();
        assert_eq!(j.safety.choices[&key], "original");
        j.apply(
            "travel",
            17,
            900,
            Action::Review {
                key,
                decision: "undo".into(),
            },
        )
        .unwrap();
        assert!(j.safety.choices.is_empty());
        j.apply("home", 18, 900, Action::Begin).unwrap();
        assert!(
            j.apply("travel", 19, 900, Action::HoldWrites { paused: true })
                .is_err()
        );
    }

    #[test]
    fn attempts_count_after_restart_even_when_provider_response_is_lost() {
        let mut guard = Safety::default();
        let op = json!({"action":"create","slot":"x","record":{"span":[1,2]}});
        for t in 1..=5 {
            guard.charge(t, 1, 0, &op).unwrap();
        }
        let mut guard: Safety =
            serde_json::from_slice(&serde_json::to_vec(&guard).unwrap()).unwrap();
        assert!(guard.charge(600, 2, 0, &op).is_err());
        guard.charge(601, 2, 0, &op).unwrap();
        guard.bulk = Some(Batch {
            generation: 2,
            until: 700,
            ops: vec![(0, "create".into(), "x".into(), [1, 2])],
        });
        assert!(guard.charge(601, 2, 1, &op).is_err());
        guard.charge(602, 2, 0, &op).unwrap();
        assert!(guard.charge(603, 2, 0, &op).is_err());
        guard.bulk = None;
        for t in 606..=607 {
            guard.charge(t, 2, 0, &json!({"action":"retire"})).unwrap();
        }
        assert!(
            guard
                .charge(608, 2, 2, &json!({"action":"retire"}))
                .is_err()
        );
    }

    fn future_creates() -> Vec<Mutation> {
        (0..9)
            .map(|i| {
                let start = 29 * 86400 + 3600 * i;
                let target = if i < 7 { 0 } else { (i - 6) as usize };
                (
                    target,
                    "create".into(),
                    format!("slot-{i}"),
                    [start, start + 1800],
                )
            })
            .collect()
    }

    #[test]
    fn paused_then_resumed_pair_accepts_only_the_reviewed_nine_creates() {
        let mut j = active();
        let now = j.expires + 100;
        let prior = j.generation;
        let original = j.journal.clone();
        let last_pass = j.last_pass;
        let ops = future_creates();
        j.apply("travel", now, 900, Action::HoldWrites { paused: true })
            .unwrap();
        assert!(!j.active && j.safety.paused && j.holder.is_none());
        j.apply("travel", now + 1, 900, Action::HoldWrites { paused: false })
            .unwrap();
        assert!(j.active && !j.safety.paused);
        assert_eq!(j.generation, prior + 1);
        assert_eq!(j.holder.as_deref(), Some("home"));
        assert_eq!(j.journal, original);
        assert_eq!(j.last_pass, last_pass);
        j.apply(
            "travel",
            now + 2,
            900,
            Action::ApproveBatch { ops: ops.clone() },
        )
        .unwrap();
        assert!(j.apply("travel", now + 3, 900, Action::Begin).is_err());
        j.apply("home", now + 310, 900, Action::Begin).unwrap();
        for (dst, act, slot, span) in ops {
            let op = json!({"action":act,"slot":slot,"record":{"span":span}});
            let guard = &mut j.safety;
            assert!(guard.charge(now + 315, j.generation, dst + 1, &op).is_err());
            guard.charge(now + 315, j.generation, dst, &op).unwrap();
            assert!(guard.charge(now + 316, j.generation, dst, &op).is_err());
        }
        assert_eq!(j.safety.spend.len(), 9);
        assert!(j.safety.bulk.unwrap().ops.is_empty());
    }

    #[test]
    fn approved_batch_after_expiry_restores_home_without_starting_a_pass() {
        let mut j = active();
        let now = j.expires + 100;
        let prior = j.generation;
        let original = j.journal.clone();
        let last_pass = j.last_pass;
        let ops = future_creates();
        j.apply(
            "travel",
            now,
            900,
            Action::ApproveBatch { ops: ops.clone() },
        )
        .unwrap();
        assert!(j.active && !j.running && j.pending.is_none());
        assert_eq!(j.holder.as_deref(), Some("home"));
        assert_eq!(j.generation, prior + 1);
        assert_eq!(j.expires, now + 900);
        assert_eq!(j.journal, original);
        assert_eq!(j.last_pass, last_pass);
        let approved = j.safety.bulk.as_ref().unwrap();
        assert_eq!(approved.generation, j.generation);
        assert_eq!(approved.ops, ops);
        assert_eq!(approved.until, now + 600);
        assert!(j.apply("travel", now + 1, 900, Action::Begin).is_err());
        j.apply("home", now + 300, 900, Action::Begin).unwrap();
        assert!(j.running);
    }

    #[test]
    fn invalid_or_unsettled_approval_never_takes_a_lease() {
        for case in 0..7 {
            let mut j = active();
            let now = j.expires;
            let mut ops = future_creates();
            match case {
                0 => j.running = true,
                1 => j.pending = Some(json!({"intent":"unsettled"})),
                2 => j.active = false,
                3 => j.safety.paused = true,
                4 => ops.clear(),
                5 => ops.push(ops[0].clone()),
                _ => ops[0].0 = 4,
            }
            let before = serde_json::to_value(&j).unwrap();
            assert!(
                j.apply("home", now, 900, Action::ApproveBatch { ops })
                    .is_err()
            );
            assert_eq!(serde_json::to_value(&j).unwrap(), before);
        }
    }

    #[test]
    fn live_writer_stays_in_charge_and_approval_cannot_cross_lease_boundary() {
        let mut j = active();
        let now = j.expires + 1;
        j.elect("travel", now, 120).unwrap();
        let generation = j.generation;
        j.apply(
            "home",
            now + 1,
            900,
            Action::ApproveBatch {
                ops: future_creates(),
            },
        )
        .unwrap();
        assert_eq!(j.generation, generation);
        assert_eq!(j.holder.as_deref(), Some("travel"));
        assert_eq!(j.safety.bulk.as_ref().unwrap().until, j.expires);
        j.apply("home", j.expires, 900, Action::Begin).unwrap();
        assert_eq!(j.generation, generation + 1);
        assert!(j.safety.bulk.is_none());
    }

    fn graph() -> Layout {
        Layout {
            revision: 1,
            registered: (0..4).map(|k| format!("{k:064x}")).collect(),
            enabled: vec![0, 1, 2, 3],
            directions: vec![[0, 3], [0, 4], [3, 1]],
            protected: vec![],
            kept: vec![vec![]; 5],
            proof: "f".repeat(64),
        }
    }
    fn prepare_graph(j: &mut Jobs) {
        j.journal["policy"]["before"] = json!([{}, {}, {}]);
        j.journal["policy"]["series"] = json!([{}, {}, {}]);
    }
    #[test]
    fn settings_need_an_identical_review_by_the_other_idle_mac() {
        let mut j = active();
        prepare_graph(&mut j);
        let old = j.journal.clone();
        let proposal = |accept| Action::Configure {
            plan: graph(),
            accept,
        };
        j.apply("travel", 15, 900, proposal(false)).unwrap();
        assert_eq!(j.journal, old);
        assert!(j.apply("travel", 16, 900, proposal(true)).is_err());
        let mut altered = graph();
        altered.directions.pop();
        assert!(
            j.apply(
                "home",
                17,
                900,
                Action::Configure {
                    plan: altered,
                    accept: true
                }
            )
            .is_err()
        );
        j.apply("home", 18, 900, Action::Begin).unwrap();
        assert!(j.apply("home", 19, 900, proposal(true)).is_err());
        j.apply(
            "home",
            20,
            900,
            Action::Finish {
                journal: old.clone(),
            },
        )
        .unwrap();
        j.apply("home", 21, 900, proposal(true)).unwrap();
        assert!(j.proposal.is_none());
        assert_eq!(j.generation, 23);
        assert_eq!(
            j.journal["google"].as_array().unwrap()[..3],
            old["google"].as_array().unwrap()[..]
        );
        assert_eq!(j.journal["personal"], old["personal"]);
        assert_eq!(j.journal["google"][3]["owned"], json!({}));
        assert!(j.apply("travel", 22, 900, proposal(false)).is_err());
        assert_eq!(
            intent_target(&j.journal, &json!({"target":3,"provider":"google"})).unwrap(),
            3
        );
        assert_eq!(
            intent_target(&j.journal, &json!({"target":3,"provider":"icloud"})).unwrap(),
            4
        );
        assert!(intent_target(&j.journal, &json!({"target":3})).is_err());
        j.apply("home", 23, 900, Action::Begin).unwrap();
        assert!(
            j.apply(
                "home",
                24,
                900,
                Action::Issue {
                    intent: json!({"target":2,"provider":"google","action":"create","slot":"x"})
                }
            )
            .is_err()
        );
        let rec = json!({"id":"id","span":[100,200],"tag":"tag"});
        j.apply("home",25,900,Action::Issue{intent:json!({"target":3,"provider":"google","action":"create","slot":"x","record":rec})}).unwrap();
        let mut next = j.journal.clone();
        next["google"][3]["owned"]["x"] = rec;
        next["google"][3]["owned"]["x"]["etag"] = json!("v");
        j.apply("home", 26, 900, Action::Confirm { journal: next })
            .unwrap();
        assert!(
            j.journal["personal"]["receipts"]
                .as_object()
                .unwrap()
                .is_empty()
        );
    }
    #[test]
    fn a_new_primary_cannot_activate_an_old_proposal() {
        let mut j = active();
        prepare_graph(&mut j);
        j.apply(
            "home",
            15,
            900,
            Action::Configure {
                plan: graph(),
                accept: false,
            },
        )
        .unwrap();
        j.apply("travel", 920, 900, Action::Begin).unwrap();
        assert!(j.proposal.is_none());
        j.apply(
            "travel",
            921,
            900,
            Action::Finish {
                journal: j.journal.clone(),
            },
        )
        .unwrap();
        assert!(
            j.apply(
                "travel",
                922,
                900,
                Action::Configure {
                    plan: graph(),
                    accept: true
                }
            )
            .is_err()
        );
        let mut bad = graph();
        bad.enabled.retain(|i| *i != 3);
        assert!(bad.validate().is_err());
        let mut bad = graph();
        bad.registered[0] = bad.registered[1].clone();
        assert!(bad.validate().is_err());
    }

    #[test]
    fn encrypted_handoff_keeps_one_receipt_and_rejects_unrelated_loss() {
        let mut j = active();
        j.apply("home", 14, 900, Action::Begin).unwrap();
        let record = json!({"id":"example","tag":"owned","span":[100,150]});
        j.apply(
            "home",
            15,
            900,
            Action::Issue {
                intent: json!({"target":0,"slot":"slot","action":"create","record":record}),
            },
        )
        .unwrap();
        let mut state = snapshot::Snapshot::empty().unwrap();
        state.workers = Some(j);
        state.record_workers("one").unwrap();
        let encoded = snapshot::encode(&state, &[19; 32], b"group").unwrap();
        assert!(!encoded.contains("example"));
        let mut j = snapshot::decode(&encoded, &[19; 32], b"group")
            .unwrap()
            .workers
            .unwrap();
        assert!(j.apply("travel", 913, 900, Action::Begin).is_err());
        let mut updated = j.journal.clone();
        updated["google"][0]["owned"]["slot"] = record;
        updated["google"][0]["owned"]["slot"]["etag"] = json!("one");
        let mut wrong = updated.clone();
        wrong["google"][0]["owned"]["slot"]["tag"] = json!("foreign");
        assert!(
            j.apply("travel", 914, 900, Action::Confirm { journal: wrong })
                .is_err()
        );
        j.apply(
            "travel",
            915,
            900,
            Action::Confirm {
                journal: updated.clone(),
            },
        )
        .unwrap();
        j.apply("travel", 916, 900, Action::Begin).unwrap();
        let mut lost = updated.clone();
        lost["google"][0]["owned"] = json!({});
        assert!(
            j.apply("travel", 917, 900, Action::Finish { journal: lost })
                .is_err()
        );
        j.apply(
            "travel",
            918,
            900,
            Action::Finish {
                journal: updated.clone(),
            },
        )
        .unwrap();
        j.apply("home", 919, 900, Action::Handback).unwrap();
        assert_eq!(j.journal, updated);
    }
    #[test]
    fn verified_pair_only() {
        let mut j = fixture();
        assert!(j.apply("travel", 20, 900, Action::Activate).is_err());
        assert!(j.apply("travel", 20, 900, Action::Verify).is_err());
        j.apply("home", 20, 900, Action::Verify).unwrap();
        assert!(j.apply("travel", 920, 900, Action::Activate).is_err());
        assert!(j.apply("home", 10, 900, Action::Begin).is_err());
    }
    #[test]
    fn failure_takeover_and_return_without_stealing_an_active_pass() {
        let mut j = active();
        assert_eq!(j.generation, 23);
        j.apply("home", 15, 900, Action::Begin).unwrap();
        assert!(j.apply("travel", 911, 900, Action::Begin).is_err());
        j.apply("travel", 912, 900, Action::Begin).unwrap();
        assert_eq!(j.generation, 24);
        assert!(j.apply("home", 913, 900, Action::Begin).is_err());
        assert!(
            j.apply(
                "home",
                913,
                900,
                Action::Issue {
                    intent: json!({"target":0,"action":"create"})
                }
            )
            .is_err()
        );
        j.apply(
            "travel",
            914,
            900,
            Action::Finish {
                journal: j.journal.clone(),
            },
        )
        .unwrap();
        assert!(j.apply("home", 915, 900, Action::Begin).is_err());
        j.apply("home", 915, 900, Action::Handback).unwrap();
        j.apply("home", 915, 900, Action::Begin).unwrap();
        assert_eq!(j.generation, 25);
        assert_eq!(j.holder.as_deref(), Some("home"));
        assert!(j.apply("travel", 916, 900, Action::Begin).is_err());
    }
    #[test]
    fn pending_survives_expiry_restart_and_pause() {
        let mut j = active();
        j.apply("home", 14, 900, Action::Begin).unwrap();
        j.apply(
            "home",
            15,
            900,
            Action::Issue {
                intent: json!({"target":3,"action":"create","slot":"example"}),
            },
        )
        .unwrap();
        let mut j: Jobs = serde_json::from_value(serde_json::to_value(j).unwrap()).unwrap();
        assert!(j.apply("travel", 913, 900, Action::Begin).is_err());
        assert!(j.apply("home", 914, 900, Action::Begin).is_err());
        j.apply("travel", 920, 900, Action::Pause).unwrap();
        assert!(j.pending.is_some());
        assert!(j.apply("home", 921, 900, Action::Verify).is_err());
        assert!(j.apply("travel", 922, 900, Action::Activate).is_err());
    }
    #[test]
    fn one_send_per_receipt_and_no_renewal_until_complete() {
        let mut j = active();
        j.apply("home", 14, 900, Action::Begin).unwrap();
        let send = || Action::Issue {
            intent: json!({"target":0,"action":"move"}),
        };
        j.apply("home", 18, 900, send()).unwrap();
        assert!(j.apply("home", 19, 900, send()).is_err());
        assert!(
            j.apply(
                "travel",
                20,
                900,
                Action::Confirm {
                    journal: j.journal.clone()
                }
            )
            .is_err()
        );
        assert_eq!(j.expires, 912);
        let mut changed = j.journal.clone();
        changed["policy"]["zone"] = json!("different");
        assert!(
            j.apply("home", 25, 900, Action::Confirm { journal: changed })
                .is_err()
        );
        assert!(j.pending.is_some());
    }
}
