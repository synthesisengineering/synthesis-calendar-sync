use super::*;
use crate::coordination::{Envelope, Fence, Intent, Kind, Request};
use calendar_sync_providers::{Mirror, Receipt, Span};
use std::sync::{Arc, Barrier};

struct Device {
    name: &'static str,
    secret: String,
}
impl Device {
    fn new(name: &'static str) -> Result<Self> {
        Ok(Self {
            name,
            secret: nonce()?,
        })
    }
    fn send(&self, dir: &Path, when: i64, request: Request) -> Result<Value> {
        handle_at(
            dir,
            Envelope {
                device: self.name.into(),
                secret: self.secret.clone(),
                request,
            },
            Some(when),
        )
    }
}
fn snapshot() -> Value {
    json!({"version":1,"principals":{"work":"approved-physical-principal"},"routes":[],"confirmed":[]})
}
fn policy() -> String {
    crate::coordination::snapshot_digest(&snapshot()).unwrap()
}
fn claim(generation: i64) -> Request {
    Request::Claim {
        generation,
        policy: policy(),
        explicit: false,
    }
}
fn fence(generation: i64) -> Fence {
    Fence {
        generation,
        policy: policy(),
    }
}
struct Rig {
    dir: tempfile::TempDir,
    home: Device,
    travel: Device,
    viewer: Device,
}
impl Rig {
    fn new() -> Result<Self> {
        let r = Self {
            dir: tempfile::tempdir()?,
            home: Device::new("home")?,
            travel: Device::new("travel")?,
            viewer: Device::new("viewer")?,
        };
        let p = r.dir.path();
        for d in [&r.home, &r.travel, &r.viewer] {
            let state = d.send(p, 100, Request::Register { seconds: 10 })?;
            assert_eq!(state["role"], "viewer");
        }
        r.home.send(
            p,
            100,
            Request::Enroll {
                name: "home".into(),
            },
        )?;
        r.home.send(
            p,
            100,
            Request::Enroll {
                name: "travel".into(),
            },
        )?;
        r.home.send(
            p,
            100,
            Request::Observation {
                enabled: false,
                policy: policy(),
                expected: None,
                snapshot: Some(snapshot()),
            },
        )?;
        assert_eq!(r.home.send(p, 100, claim(0))?["generation"], 1);
        Ok(r)
    }
}
fn intent(kind: Kind, previous: Option<Receipt>) -> Intent {
    let route = "a".repeat(24);
    Intent {
        source_remote: None,
        mirror: Mirror {
            key: format!("scs1-{}-{}", route, "b".repeat(32)),
            title: "Busy".into(),
            span: Span::AllDay {
                start: "2027-03-16".parse().unwrap(),
                end: "2027-03-17".parse().unwrap(),
            },
            mobile_link: None,
        },
        route,
        kind,
        previous,
    }
}
fn receipt(id: &str, etag: &str) -> Receipt {
    Receipt {
        id: id.into(),
        etag: etag.into(),
    }
}
fn token(d: &Device, p: &Path, when: i64, f: &Fence, op: &Intent) -> Result<String> {
    Ok(d.send(
        p,
        when,
        Request::Reserve {
            fence: f.clone(),
            intent: op.clone(),
        },
    )?["token"]
        .as_str()
        .unwrap()
        .into())
}
fn dispatch(f: &Fence, intent: &Intent, token: &str) -> Request {
    Request::Dispatch {
        fence: f.clone(),
        key: intent.mirror.key.clone(),
        token: token.into(),
    }
}

#[test]
fn enrolled_standby_can_preview_without_claiming_or_advancing_time() -> Result<()> {
    let rig = Rig::new()?;
    let dir = rig.dir.path();
    let op = intent(Kind::Put, None);
    let permit = token(&rig.home, dir, 101, &fence(1), &op)?;
    let request = || Request::RetirementEvidence {
        route: op.route.clone(),
    };
    let preview = rig.travel.send(dir, 400, request())?;
    assert_eq!(preview, json!({"confirmed":[],"removed":[],"pending":1}));
    assert!(!preview.to_string().contains(&permit));
    assert!(rig.viewer.send(dir, 400, request()).is_err());
    let actual = rig.home.send(dir, 102, Request::Status)?;
    assert_eq!(actual["authority_time"], 102);
    assert_eq!(actual["role"], "writer");
    assert_eq!(actual["pending"], 1);
    assert_eq!(actual["in_flight"], 0);
    Ok(())
}

#[test]
fn automatic_takeover_discards_an_older_generations_return_prompt() -> Result<()> {
    let rig = Rig::new()?;
    let dir = rig.dir.path();
    rig.travel.send(dir, 111, claim(1))?;
    let home = rig.home.send(dir, 122, claim(2))?;
    let generation = home["generation"].as_i64().unwrap();
    let old = rig.travel.send(dir, 123, Request::Presence)?;
    assert_eq!(old["conflict"]["requester"], "travel");
    assert_eq!(old["conflict"]["generation"], generation);

    let takeover = rig.travel.send(dir, 133, claim(generation))?;
    assert_eq!(takeover["holder"], "travel");
    assert_eq!(takeover["generation"], generation + 1);
    assert!(takeover["conflict"].is_null());
    let returned = rig.home.send(dir, 134, Request::Presence)?;
    assert_eq!(returned["conflict"]["requester"], "home");
    assert_eq!(returned["conflict"]["holder"], "travel");
    assert_eq!(returned["conflict"]["generation"], generation + 1);
    assert_eq!(
        returned["conflict"],
        rig.home.send(dir, 135, Request::Presence)?["conflict"]
    );
    Ok(())
}

#[test]
fn explicit_choice_survives_passive_polls_but_a_new_bid_stops_writes() -> Result<()> {
    for keep_holder in [true, false] {
        let r = Rig::new()?;
        let dir = r.dir.path();
        let bid = |generation| Request::Claim {
            generation,
            explicit: true,
            policy: policy(),
        };
        assert!(r.travel.send(dir, 101, bid(0))?["conflict"].is_object());
        let (writer, standby, name, generation) = if keep_holder {
            (&r.home, &r.travel, "home", 1)
        } else {
            (&r.travel, &r.home, "travel", 2)
        };
        let choose = || Request::Handback { name: name.into() };
        let chosen = r.home.send(dir, 102, choose())?;
        assert_eq!(chosen["generation"], generation);
        for request in [
            Request::Presence,
            claim(0),
            claim(generation),
            Request::Presence,
        ] {
            let read = standby.send(dir, 103, request)?;
            assert_eq!(read["holder"], name);
            assert!(read["conflict"].is_null());
        }
        let op = intent(Kind::Put, None);
        let f = fence(generation);
        let permit = token(writer, dir, 104, &f, &op)?;
        let contested = standby.send(dir, 105, bid(generation))?;
        assert!(contested["conflict"].is_object());
        assert!(writer.send(dir, 106, dispatch(&f, &op, &permit)).is_err());
        let expired = standby.send(dir, 120, claim(generation))?;
        assert_eq!(expired["generation"], generation);
        assert_eq!(expired["conflict"], contested["conflict"]);
        let settled = writer.send(dir, 121, choose())?;
        assert_eq!(settled["generation"], generation + 1);
        assert!(settled["conflict"].is_null());
        assert!(writer.send(dir, 122, dispatch(&f, &op, &permit)).is_err());
    }
    Ok(())
}

#[test]
fn authority_clock_concurrent_cas_and_return_prompt() -> Result<()> {
    let r = Rig::new()?;
    let dir = r.dir.path();
    assert_eq!(r.viewer.send(dir, 110, claim(1))?["role"], "viewer");
    assert!(
        r.viewer
            .send(
                dir,
                110,
                Request::Enroll {
                    name: "viewer".into()
                }
            )
            .is_err()
    );
    let other = Device::new("other")?;
    other.send(dir, 110, Request::Register { seconds: 400 })?;
    r.home.send(
        dir,
        110,
        Request::Enroll {
            name: "other".into(),
        },
    )?;
    let barrier = Arc::new(Barrier::new(2));
    let results = std::thread::scope(|scope| {
        [&r.travel, &other]
            .into_iter()
            .map(|device| {
                let barrier = Arc::clone(&barrier);
                scope.spawn(move || {
                    barrier.wait();
                    device.send(dir, 111, claim(1))
                })
            })
            .collect::<Vec<_>>()
            .into_iter()
            .map(|j| j.join().unwrap())
            .collect::<Result<Vec<_>>>()
    })?;
    assert_eq!(results.iter().filter(|v| v["role"] == "writer").count(), 1);
    let active = r.home.send(dir, 111, Request::Status)?;
    assert_eq!(active["generation"], 2);
    assert!(active["conflict"].is_object());
    let holder = active["holder"].as_str().unwrap();
    let before = active["conflict"].clone();
    for _ in 0..3 {
        assert_eq!(
            r.home.send(dir, 111, Request::Presence)?["conflict"],
            before
        );
    }
    let writer = if holder == "travel" {
        &r.travel
    } else {
        &other
    };
    let kept = writer.send(
        dir,
        111,
        Request::Handback {
            name: holder.into(),
        },
    )?;
    assert_eq!(kept["generation"], 2);
    assert!(kept["conflict"].is_null());
    assert!(r.home.send(dir, 111, Request::Presence)?["conflict"].is_null());
    assert!(
        r.home
            .send(
                dir,
                111,
                Request::Progress {
                    fence: fence(1),
                    healthy: true,
                    coverage: Some(true)
                }
            )
            .is_err()
    );
    let back = writer.send(
        dir,
        111,
        Request::Handback {
            name: "home".into(),
        },
    )?;
    assert_eq!(back["holder"], "home");
    assert_eq!(back["generation"], 3);
    assert_eq!(
        r.home.send(dir, 50, Request::Status)?["authority_time"],
        111
    );
    Ok(())
}
#[test]
fn healthy_pending_polls_keep_travel_until_explicit_return_and_preserve_gap() -> Result<()> {
    let r = Rig::new()?;
    let p = r.dir.path();
    let next = r.travel.send(p, 111, claim(1))?;
    assert_eq!(next["gap_since"], 110);
    for t in [115, 120, 125] {
        r.travel.send(
            p,
            t,
            Request::Progress {
                fence: fence(2),
                healthy: true,
                coverage: Some(false),
            },
        )?;
    }
    let returned = r.home.send(p, 127, Request::Presence)?;
    assert_eq!(returned["holder"], "travel");
    assert_eq!(returned["generation"], 2);
    assert_eq!(returned["conflict"]["kind"], "returning_device");
    assert_eq!(returned["gap_since"], 110);
    r.travel.send(
        p,
        127,
        Request::Progress {
            fence: fence(2),
            healthy: false,
            coverage: None,
        },
    )?;
    assert_eq!(r.travel.send(p, 128, Request::Status)?["gap_since"], 110);
    r.travel.send(
        p,
        129,
        Request::Progress {
            fence: fence(2),
            healthy: true,
            coverage: Some(true),
        },
    )?;
    let covered = r.travel.send(p, 129, Request::Status)?;
    assert_eq!(covered["last_progress"], 129);
    assert_eq!(covered["last_gap_seconds"], 19);
    assert!(covered["gap_since"].is_null());
    Ok(())
}
#[test]
fn expired_writer_delayed_dispatch_and_100_unknown_replies_are_fenced() -> Result<()> {
    let rig = Rig::new()?;
    let p = rig.dir.path();
    let mut op = intent(Kind::Put, Some(receipt("r", "old")));
    op.source_remote = Some("moved-original".into());
    let key = op.mirror.key.clone();
    let id = token(&rig.home, p, 101, &fence(1), &op)?;
    rig.home.send(p, 101, dispatch(&fence(1), &op, &id))?;
    assert!(
        rig.home
            .send(p, 101, dispatch(&fence(1), &op, &id))
            .is_err()
    );
    rig.travel.send(p, 111, claim(1))?;
    for _ in 0..100 {
        assert!(
            rig.home
                .send(p, 111, dispatch(&fence(1), &op, &id))
                .is_err()
        );
        assert!(
            rig.travel
                .send(
                    p,
                    111,
                    Request::Reserve {
                        fence: fence(2),
                        intent: op.clone()
                    }
                )
                .is_err()
        );
        assert!(
            rig.travel
                .send(
                    p,
                    111,
                    Request::Recover {
                        fence: fence(2),
                        key: key.clone(),
                        token: id.clone(),
                        proof: None,
                        replaced: false
                    }
                )
                .is_err()
        );
    }
    let unchanged = Tracked {
        mirror: op.mirror.clone(),
        receipt: receipt("r", "old"),
    };
    assert!(
        rig.travel
            .send(
                p,
                111,
                Request::Recover {
                    fence: fence(2),
                    key: key.clone(),
                    token: id.clone(),
                    proof: Some(unchanged),
                    replaced: false
                }
            )
            .is_err()
    );
    let exact = Tracked {
        mirror: op.mirror.clone(),
        receipt: receipt("r", "changed"),
    };
    rig.travel.send(
        p,
        111,
        Request::Recover {
            fence: fence(2),
            key: key.clone(),
            token: id.clone(),
            proof: Some(exact.clone()),
            replaced: false,
        },
    )?;
    let journal: Journal = serde_json::from_value(rig.travel.send(
        p,
        111,
        Request::Journal {
            fence: fence(2),
            route: op.route.clone(),
        },
    )?)?;
    assert!(journal.pending.is_empty());
    assert_eq!(journal.confirmed[0].receipt, exact.receipt);
    assert_eq!(
        journal.sources.get(&key).map(String::as_str),
        Some("moved-original")
    );
    assert!(!serde_json::to_string(&journal.confirmed)?.contains("moved-original"));
    assert!(
        rig.home
            .send(p, 111, dispatch(&fence(1), &op, &id))
            .is_err()
    );
    let next = token(&rig.travel, p, 111, &fence(2), &op)?;
    assert_ne!(next, id);
    Ok(())
}
#[test]
fn unknown_deletion_and_redaction_and_positive_replacement_proofs_are_distinct() -> Result<()> {
    let r = Rig::new()?;
    let p = r.dir.path();
    let f = fence(1);
    for kind in [Kind::Redact, Kind::Delete] {
        let op = intent(kind, Some(receipt("r", "old")));
        let id = token(&r.home, p, 101, &f, &op)?;
        r.home.send(p, 101, dispatch(&f, &op, &id))?;
        let wrong = Tracked {
            receipt: receipt("another", "new"),
            mirror: op.mirror.clone(),
        };
        assert!(
            r.home
                .send(
                    p,
                    101,
                    Request::Recover {
                        fence: f.clone(),
                        key: op.mirror.key.clone(),
                        token: id.clone(),
                        proof: Some(wrong),
                        replaced: false
                    }
                )
                .is_err()
        );
        r.home.send(
            p,
            101,
            Request::Recover {
                fence: f.clone(),
                key: op.mirror.key.clone(),
                token: id,
                proof: None,
                replaced: false,
            },
        )?;
        let j: Journal = serde_json::from_value(r.home.send(
            p,
            101,
            Request::Journal {
                fence: f.clone(),
                route: op.route.clone(),
            },
        )?)?;
        assert!(j.removed.contains(&op.mirror.key));
    }
    let op = intent(Kind::Put, Some(receipt("r", "old")));
    let new = Tracked {
        receipt: receipt("new-object", "first"),
        mirror: op.mirror.clone(),
    };
    assert!(!matches_proof(&op, Some(&new), false));
    assert!(matches_proof(&op, Some(&new), true));
    Ok(())
}
#[test]
fn shutdown_blocks_delayed_sends_and_approval_replication_requires_authenticated_enrollment()
-> Result<()> {
    let r = Rig::new()?;
    let p = r.dir.path();
    let f = fence(1);
    let op = intent(Kind::Put, None);
    let id = token(&r.home, p, 101, &f, &op)?;
    r.home.send(p, 101, dispatch(&f, &op, &id))?;
    assert!(r.viewer.send(p, 101, Request::PullConfig).is_err());
    assert_eq!(
        r.travel.send(p, 101, Request::PullConfig)?["snapshot"],
        snapshot()
    );
    let stolen = Device::new("home")?;
    assert!(stolen.send(p, 101, Request::Status).is_err());
    let stopped = r.travel.send(
        p,
        101,
        Request::Observation {
            enabled: true,
            expected: None,
            policy: policy(),
            snapshot: None,
        },
    )?;
    assert_eq!(stopped["settling"], true);
    assert_eq!(stopped["in_flight"], 1);
    assert!(r.home.send(p, 101, dispatch(&f, &op, &id)).is_err());
    assert!(
        r.travel
            .send(
                p,
                101,
                Request::Observation {
                    enabled: false,
                    expected: Some(policy()),
                    policy: policy(),
                    snapshot: Some(snapshot())
                }
            )
            .is_err()
    );
    let stopped_fence = fence(stopped["generation"].as_i64().unwrap());
    assert!(token(&r.travel, p, 101, &stopped_fence, &op).is_err());
    let recover = |proof| Request::Recover {
        fence: stopped_fence.clone(),
        key: op.mirror.key.clone(),
        token: id.clone(),
        proof,
        replaced: false,
    };
    assert!(r.travel.send(p, 101, recover(None)).is_err());
    r.travel.send(
        p,
        101,
        recover(Some(Tracked {
            receipt: receipt("settled", "etag-1"),
            mirror: op.mirror.clone(),
        })),
    )?;
    let passive = r.home.send(p, 101, Request::Status)?;
    assert_eq!(passive["observing"], true);
    assert_eq!(passive["settling"], false);
    assert_eq!(passive["in_flight"], 0);
    for file in ["authority.sqlite", "authority-journal.key"] {
        let b = std::fs::read(p.join(file))?;
        assert!(
            !b.windows("approved-physical-principal".len())
                .any(|a| a == b"approved-physical-principal")
        );
    }
    Ok(())
}
