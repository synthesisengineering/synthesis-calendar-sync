mod authority;
mod client;
mod google;
#[cfg(any(
    feature = "google-coordination-pilot",
    feature = "disposable-providers"
))]
pub(crate) mod interrupted;
mod snapshot;

use crate::store::Store;
use anyhow::{Context, Result, ensure};
use calendar_sync_core::{Tracked, fingerprint};
use calendar_sync_providers::{Event, Mirror, Receipt};
use clap::Subcommand;
use client::Client;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    io::{self, Read},
    path::PathBuf,
    rc::Rc,
};

#[derive(Subcommand)]
pub enum Command {
    /// Attach as a viewer to one independent authority controlled by the owner.
    Attach {
        #[arg(long)]
        device: String,
        #[arg(long, required_unless_present = "ssh", conflicts_with = "ssh")]
        local: Option<PathBuf>,
        #[arg(long)]
        ssh: Option<String>,
        #[arg(long, default_value_t=900, value_parser=clap::value_parser!(u32).range(2..=86400))]
        lease_seconds: u32,
    },
    /// Sign in to the separate Google app-file connection for device coordination.
    GoogleSignIn {
        #[arg(long)]
        client_id: Option<String>,
        #[arg(long)]
        secret_stdin: bool,
        /// Send the sign-in URL to stderr to open in a chosen browser on this computer.
        #[arg(long)]
        manual_browser: bool,
    },
    /// Create the private coordination group on the first computer.
    GoogleCreate {
        #[arg(long)]
        device: String,
        #[arg(long, default_value_t=900, value_parser=clap::value_parser!(u32).range(2..=86400))]
        lease_seconds: u32,
    },
    /// Join the existing Google group using a private pairing code on standard input.
    GoogleJoin {
        #[arg(long)]
        device: String,
    },
    /// Explicitly reveal the private pairing code for another computer.
    GooglePairCode,
    /// Make a registered viewer eligible for automatic takeover.
    Enroll {
        device: String,
    },
    /// Explicitly transfer responsibility to an enrolled computer.
    Handback {
        device: String,
    },
    /// Explicitly request ownership. Simultaneous contenders are recorded for the owner.
    Claim,
    /// Restore confirmed policy and migration relationships from the authority.
    Pull,
    /// Verify outstanding provider results without leaving shared read-only observation.
    Settle,
    Status,
    /// Show the saved device and transport even when the authority is offline.
    Profile,
    /// Private pipe between the two scheduled Mac workers and their paired authority.
    #[command(hide = true)]
    Workers,
    /// Serve one authenticated coordination request on standard input.
    #[command(hide = true)]
    Serve,
}

#[derive(Clone, Serialize, Deserialize)]
struct Fence {
    generation: i64,
    policy: String,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(super) enum Kind {
    Put,
    Delete,
    Retire,
    Redact,
}

#[derive(Clone, Serialize, Deserialize)]
pub(super) struct Intent {
    pub route: String,
    // Kept in the sealed journal. Never pass this to the destination provider.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_remote: Option<String>,
    pub mirror: Mirror,
    pub previous: Option<Receipt>,
    pub kind: Kind,
}
#[derive(Clone, Serialize, Deserialize)]
pub(super) struct Pending {
    pub token: String,
    pub intent: Intent,
    pub issued: bool,
}
#[derive(Default, Serialize, Deserialize)]
pub(super) struct Journal {
    pub confirmed: Vec<Tracked>,
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub sources: std::collections::BTreeMap<String, String>,
    pub pending: Vec<Pending>,
    pub removed: Vec<String>,
}
#[derive(Default, Serialize, Deserialize)]
pub(super) struct RetirementEvidence {
    pub confirmed: Vec<Tracked>,
    pub removed: Vec<String>,
    pub pending: usize,
}
#[derive(Clone, Serialize, Deserialize)]
struct Envelope {
    device: String,
    secret: String,
    request: Request,
}
#[derive(Clone, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
enum Request {
    #[cfg(any(
        feature = "google-coordination-pilot",
        feature = "disposable-providers"
    ))]
    RetireFixture {
        generation: i64,
        expected: String,
        evidence: String,
    },
    Register {
        seconds: u32,
    },
    Status,
    Enroll {
        name: String,
    },
    Handback {
        name: String,
    },
    Observation {
        enabled: bool,
        expected: Option<String>,
        policy: String,
        snapshot: Option<Value>,
    },
    Publish {
        expected: Option<String>,
        policy: String,
        snapshot: Option<Value>,
    },
    PullConfig,
    RetirementEvidence {
        route: String,
    },
    Presence,
    Claim {
        generation: i64,
        policy: String,
        explicit: bool,
    },
    Progress {
        fence: Fence,
        healthy: bool,
        coverage: Option<bool>,
    },
    Journal {
        fence: Fence,
        route: String,
    },
    Reserve {
        fence: Fence,
        intent: Intent,
    },
    Dispatch {
        fence: Fence,
        key: String,
        token: String,
    },
    Finish {
        fence: Fence,
        key: String,
        token: String,
        result: Option<Tracked>,
    },
    Recover {
        fence: Fence,
        key: String,
        token: String,
        proof: Option<Tracked>,
        replaced: bool,
    },
    Reject {
        fence: Fence,
        key: String,
        token: String,
    },
    ReleaseUnsent {
        fence: Fence,
        key: String,
        token: String,
    },
    Adopt {
        fence: Fence,
        route: String,
        tracked: Tracked,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        source_remote: Option<String>,
    },
}

fn snapshot_digest(value: &Value) -> Result<String> {
    Ok(fingerprint(&[
        "device-policy-v1",
        &serde_json::to_string(value)?,
    ]))
}
fn digest(store: &Store) -> Result<String> {
    snapshot_digest(&crate::portable_config(store)?)
}
pub fn attached(store: &Store) -> Result<bool> {
    Ok(Client::load(store)?.is_some())
}
#[cfg(any(
    feature = "google-coordination-pilot",
    feature = "disposable-providers"
))]
pub(crate) fn retired_snapshot(store: &Store, group: &str, device: &str) -> Result<Value> {
    let c = Client::load(store)?.context("This pilot has no enrolled Google device")?;
    c.verify_google_retirement(store, group, device)?;
    let response = c.call(Request::PullConfig)?;
    let policy = response["policy"]
        .as_str()
        .context("Missing published pilot policy")?;
    ensure!(
        snapshot_digest(&response["snapshot"])? == policy && c.seen.as_deref() == Some(policy),
        "Restore the published retirement configuration on this computer before transitioning."
    );
    Ok(response)
}
pub fn status(store: &Store) -> Result<Value> {
    match Client::load(store)? {
        Some(c) => c.status(),
        None => Ok(
            json!({"attached":false,"transport":null,"can_pair":false,"google_signed_in":google::signed_in(store)?,"device":null,"role":"viewer","holder":null,"generation":0,
            "expires":null,"last_progress":null,"gap_since":null,"conflict":null,"pending":0,"observing":true}),
        ),
    }
}
pub(super) fn retirement_evidence(store: &Store, route: &str) -> Result<RetirementEvidence> {
    let Some(client) = Client::load(store)? else {
        return Ok(RetirementEvidence::default());
    };
    Ok(serde_json::from_value(client.call(
        Request::RetirementEvidence {
            route: route.into(),
        },
    )?)?)
}
pub fn require_current_config(store: &Store) -> Result<()> {
    if let Some(c) = Client::load(store)? {
        let status = c.call(Request::Status)?;
        let remote = status["policy"].as_str();
        if remote.is_some() {
            ensure!(
                status["can_configure"] == true,
                "Only the current sync computer can change an active shared configuration"
            );
        }
        if let Some(remote) = remote {
            ensure!(
                remote == digest(store)?,
                "This device has different approved settings. Restore the current settings before changing shared policy."
            );
        }
        c.remember_policy(store, remote)?;
    }
    Ok(())
}
pub fn publish(store: &Store) -> Result<()> {
    if let Some(c) = Client::load(store)? {
        let policy = digest(store)?;
        c.call(Request::Publish {
            expected: c.seen.clone(),
            policy: policy.clone(),
            snapshot: Some(crate::portable_config(store)?),
        })?;
        c.remember_policy(store, Some(&policy))?;
    }
    Ok(())
}
pub fn set_observing(store: &Store, observing: bool) -> Result<()> {
    if let Some(c) = Client::load(store)? {
        let policy = if observing {
            fingerprint(&["observation"])
        } else {
            digest(store)?
        };
        let state = c.call(Request::Observation {
            enabled: observing,
            expected: c.seen.clone(),
            policy,
            snapshot: if observing {
                None
            } else {
                Some(crate::portable_config(store)?)
            },
        })?;
        c.remember_policy(store, state["policy"].as_str())?;
    }
    Ok(())
}
pub fn run(store: &Store, command: Command) -> Result<Value> {
    match command {
        Command::GoogleSignIn {
            client_id,
            secret_stdin,
            manual_browser,
        } => google::sign_in(store, client_id, secret_stdin, manual_browser),
        Command::GoogleCreate {
            device,
            lease_seconds,
        } => google::create(store, &device, lease_seconds),
        Command::GoogleJoin { device } => google::join(store, &device),
        Command::GooglePairCode => google::pair(store),
        Command::Workers => google::workers::run(store),
        Command::Serve => {
            let mut bytes = Vec::new();
            io::stdin().lock().take(8_388_609).read_to_end(&mut bytes)?;
            ensure!(
                bytes.len() <= 8_388_608,
                "Authority request exceeds its limit"
            );
            let request: Envelope = serde_json::from_slice(&bytes)?;
            let result = authority::handle(&store.dir, request);
            Ok(match result {
                Ok(data) => json!({"ok":true,"data":data}),
                Err(e) => json!({"ok":false,"error":e.to_string()}),
            })
        }
        Command::Attach {
            device,
            local,
            ssh,
            lease_seconds,
        } => Client::attach(store, device, local, ssh, lease_seconds),
        Command::Profile => {
            let client = Client::load(store)?;
            Ok(
                json!({"attached":client.is_some(),"device":client.as_ref().map(|c|&c.device),
                "transport":client.as_ref().map(Client::transport),"google_signed_in":google::signed_in(store)?,
                "google_sign_in_seconds":calendar_sync_providers::google_coordination::SIGN_IN_WINDOW.as_secs(),
                "group_fingerprint":client.as_ref().and_then(Client::binding).map(google::Binding::group_fingerprint)}),
            )
        }
        Command::Status => status(store),
        Command::Settle => crate::engine::settle_observation(store),
        Command::Pull => {
            let _lock = store.lock()?;
            pull(store)?;
            status(store)
        }
        other => {
            let c =
                Client::load(store)?.context("Attach this computer to a shared authority first")?;
            let result = match other {
                Command::Enroll { device } => c.call(Request::Enroll { name: device }),
                Command::Handback { device } => c.call(Request::Handback { name: device }),
                Command::Claim => {
                    ensure!(
                        !crate::migration::observing(store)?,
                        "Leave local observation before requesting ownership"
                    );
                    let generation = c.call(Request::Status)?["generation"]
                        .as_i64()
                        .context("Invalid authority generation")?;
                    c.call(Request::Claim {
                        generation,
                        policy: digest(store)?,
                        explicit: true,
                    })
                }
                _ => unreachable!(),
            }?;
            Ok(result)
        }
    }
}

pub fn pull(store: &Store) -> Result<()> {
    let c = Client::load(store)?.context("Attach and enroll this device first")?;
    let response = c.call(Request::PullConfig)?;
    let policy = response["policy"].as_str().context("No approved policy")?;
    ensure!(
        snapshot_digest(&response["snapshot"])? == policy,
        "The supplied authority configuration has an invalid digest"
    );
    crate::import_config(store, &response["snapshot"])?;
    ensure!(
        digest(store)? == policy,
        "Imported settings do not match the authority's approved policy"
    );
    c.remember_policy(store, Some(policy))
}
pub(super) fn refresh_standby(store: &Store, status: &Value) -> Result<()> {
    if status["enrolled"] == true
        && status["role"] != "writer"
        && status["policy"]
            .as_str()
            .is_some_and(|s| Some(s) != digest(store).ok().as_deref())
    {
        pull(store)?;
    }
    Ok(())
}

pub fn standby_present(store: &Store) -> Result<Value> {
    Client::load(store)?
        .context("Missing coordination profile")?
        .call(Request::Presence)
}
pub(super) struct Lease {
    client: Client,
    fence: Fence,
}
impl Lease {
    pub fn observer(store: &Store, status: &Value) -> Result<Self> {
        ensure!(
            status["observing"] == true && status["enrolled"] == true,
            "Readback requires an enrolled device and shared observation"
        );
        let policy = digest(store)?;
        ensure!(
            status["policy"].as_str() == Some(&policy),
            "Restore the current approved settings before verifying outstanding writes"
        );
        Ok(Self {
            client: Client::load(store)?.context("Missing authority")?,
            fence: Fence {
                generation: status["generation"]
                    .as_i64()
                    .context("Missing authority generation")?,
                policy,
            },
        })
    }
    /// A status read before the provider readiness checks supplies the expected generation.
    pub fn acquire(store: &Store, observed: &Value) -> Result<Option<Self>> {
        let Some(client) = Client::load(store)? else {
            return Ok(None);
        };
        let policy = digest(store)?;
        let response = client.call(Request::Claim {
            generation: observed["generation"]
                .as_i64()
                .context("Invalid authority generation")?,
            policy: policy.clone(),
            explicit: false,
        })?;
        if response["role"] != "writer" {
            return Ok(None);
        }
        client.remember_policy(store, Some(&policy))?;
        Ok(Some(Self {
            client,
            fence: Fence {
                generation: response["generation"]
                    .as_i64()
                    .context("Missing generation")?,
                policy,
            },
        }))
    }
    pub fn refresh_policy(&mut self, store: &Store) -> Result<()> {
        publish(store)?;
        self.fence.policy = digest(store)?;
        Ok(())
    }
    pub fn progress(&self, healthy: bool, coverage: Option<bool>) -> Result<()> {
        self.client.call(Request::Progress {
            fence: self.fence.clone(),
            healthy,
            coverage,
        })?;
        Ok(())
    }
    pub fn journal(&self, route: &str) -> Result<Journal> {
        Ok(serde_json::from_value(self.client.call(
            Request::Journal {
                fence: self.fence.clone(),
                route: route.into(),
            },
        )?)?)
    }
    pub fn reserve(&self, intent: Intent) -> Result<Reservation> {
        let key = intent.mirror.key.clone();
        let value = self.client.call(Request::Reserve {
            fence: self.fence.clone(),
            intent,
        })?;
        let token = value["token"]
            .as_str()
            .context("Missing write reservation")?
            .to_owned();
        Ok(Reservation {
            client: self.client.clone(),
            fence: self.fence.clone(),
            key,
            token,
        })
    }
    pub fn recover(&self, pending: &Pending, proof: Option<Tracked>, replaced: bool) -> Result<()> {
        self.client.call(Request::Recover {
            fence: self.fence.clone(),
            key: pending.intent.mirror.key.clone(),
            token: pending.token.clone(),
            proof,
            replaced,
        })?;
        Ok(())
    }
    pub fn release_unsent(&self, pending: &Pending) -> Result<()> {
        self.client.call(Request::ReleaseUnsent {
            fence: self.fence.clone(),
            key: pending.intent.mirror.key.clone(),
            token: pending.token.clone(),
        })?;
        Ok(())
    }
    pub fn adopt(
        &self,
        route: &str,
        tracked: &Tracked,
        source_remote: Option<String>,
    ) -> Result<()> {
        self.client.call(Request::Adopt {
            fence: self.fence.clone(),
            route: route.into(),
            tracked: tracked.clone(),
            source_remote,
        })?;
        Ok(())
    }
}
pub(super) struct Reservation {
    client: Client,
    fence: Fence,
    key: String,
    token: String,
}
impl Reservation {
    pub fn guard(&self) -> Rc<dyn Fn() -> Result<()>> {
        let (client, fence, key, token) = (
            self.client.clone(),
            self.fence.clone(),
            self.key.clone(),
            self.token.clone(),
        );
        Rc::new(move || {
            client.call(Request::Dispatch {
                fence: fence.clone(),
                key: key.clone(),
                token: token.clone(),
            })?;
            Ok(())
        })
    }
    pub fn observed<T>(&self, result: Result<T>) -> Result<T> {
        if let Err(ref error) = result
            && calendar_sync_providers::definite_write_rejection(error)
        {
            self.client.call(Request::Reject {
                fence: self.fence.clone(),
                key: self.key.clone(),
                token: self.token.clone(),
            })?;
        }
        result
    }
    pub fn finish(&self, result: Option<Tracked>) -> Result<()> {
        self.client.call(Request::Finish {
            fence: self.fence.clone(),
            key: self.key.clone(),
            token: self.token.clone(),
            result,
        })?;
        Ok(())
    }
}
#[cfg(test)]
pub(super) fn testing_lease(dir: &std::path::Path) -> Result<Lease> {
    let client = Client::for_test(dir)?;
    client.call(Request::Register { seconds: 30 })?;
    client.call(Request::Enroll {
        name: client.device.clone(),
    })?;
    let policy = snapshot_digest(&json!({"version":1}))?;
    client.call(Request::Observation {
        enabled: false,
        expected: None,
        policy: policy.clone(),
        snapshot: Some(json!({"version":1})),
    })?;
    client.call(Request::Claim {
        generation: 0,
        policy: policy.clone(),
        explicit: false,
    })?;
    Ok(Lease {
        client,
        fence: Fence {
            generation: 1,
            policy,
        },
    })
}
pub(super) fn proves(intent: &Intent, proof: Option<&Tracked>, replaced: bool) -> bool {
    authority::matches_proof(intent, proof, replaced)
}
pub(super) fn witness(event: Event) -> Result<Tracked> {
    ensure!(
        !event.free && !event.declined,
        "A free or declined resource cannot prove a busy write"
    );
    Ok(Tracked {
        receipt: Receipt {
            id: event.remote_id,
            etag: event.etag.context("Readback is missing a version")?,
        },
        mirror: Mirror {
            key: event
                .mirror_key
                .context("Readback is missing its ownership marker")?,
            title: event.title,
            span: event.span,
            mobile_link: event.mobile_link,
        },
    })
}
