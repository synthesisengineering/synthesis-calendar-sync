//! Merge two independent observations. This module never calls the coordinator,
//! the health exchange, a calendar provider or the service manager.
use super::{
    local_workers::read_json,
    paired_snapshot::{Check, Signal},
};
use chrono::DateTime;
use serde_json::{Value, json};
use std::path::Path;

const FRESH: i64 = 900;

fn stamp(at: i64) -> Option<String> {
    Some(DateTime::from_timestamp(at, 0)?.to_rfc3339())
}
fn name(home: bool) -> &'static str {
    if home { "Home" } else { "Travel" }
}

fn device_state(c: &Check, now: i64) -> &'static str {
    if c.at <= 0 || c.at > now || stamp(c.at).is_none() {
        return "invalid";
    }
    if now - c.at >= FRESH {
        return "stale";
    }
    if c.signal == Signal::Failed {
        return "failed";
    }
    if c.signal == Signal::Paused {
        return "paused";
    }
    if c.expires.is_none_or(|e| e <= now) {
        return "expired";
    }
    match c.signal {
        Signal::Checked => "primary",
        Signal::Standby => "standby",
        Signal::Pending => "pending",
        Signal::Settling => "checking",
        _ => "invalid",
    }
}

fn dashboard(here: Option<bool>, devices: [Option<Check>; 2], now: i64, labels: &Value) -> Value {
    // Independently reject malformed peer data, even for an authenticated envelope.
    let devices = devices.map(|d| {
        d.filter(|c| {
            c.routing.as_ref().is_none_or(|r| r.valid())
                && c.coverage
                    .as_ref()
                    .is_none_or(|v| v.google.len() == c.routing.as_ref().map_or(3, |r| r.calendars))
        })
    });
    let mut primary = None;
    let mut generation = 0;
    let mut expires = None;
    let mut conflict = false;
    let mut latest = None;
    for c in devices
        .iter()
        .flatten()
        .filter(|c| c.at > 0 && c.at <= now && now - c.at < FRESH)
    {
        let Some(g) = c.generation else { continue };
        if g > generation {
            generation = g;
            primary = None;
            conflict = false;
            expires = None;
            latest = None;
        }
        if g != generation {
            continue;
        }
        if let Some(p) = c.primary {
            if primary.is_some_and(|old| old != p) {
                conflict = true;
            }
            primary = Some(p);
            expires = expires.max(c.expires);
        }
        if latest.is_none_or(|l: &Check| c.at >= l.at) {
            latest = Some(c);
        }
    }
    if conflict
        || expires.is_none_or(|e| e <= now)
        || latest.is_some_and(|c| c.signal == Signal::Paused)
    {
        primary = None;
    }
    let mut standby_ready = false;
    let macs: Vec<_> = devices
        .iter()
        .enumerate()
        .map(|(i, obs)| {
            let home = i == 0;
            let mut state = obs.as_ref().map_or("missing", |c| device_state(c, now));
            if let Some(c) = obs
                && matches!(state, "primary" | "standby" | "checking" | "pending")
            {
                if conflict {
                    state = "conflict";
                } else if c.generation != Some(generation) || primary != c.primary {
                    state = "previous";
                } else if state == "standby" && primary == Some(!home) {
                    standby_ready = true;
                }
            }
            json!({"name":name(home),"here":here==Some(home),"state":state,
            "at":obs.as_ref().and_then(|c|stamp(c.at))})
        })
        .collect();
    let writer = primary
        .and_then(|p| devices[usize::from(!p)].as_ref())
        .filter(|c| c.generation == Some(generation) && c.primary == primary);
    let pending = latest.is_some_and(|c| c.signal == Signal::Pending);
    let check = writer.filter(|c| !pending && device_state(c, now) == "primary");
    let routing = devices
        .iter()
        .flatten()
        .filter_map(|c| c.routing.as_ref())
        .max_by_key(|g| g.revision);
    let mismatch = routing.is_some()
        && devices
            .iter()
            .flatten()
            .any(|c| c.routing.as_ref() != routing);
    let coverage = check
        .filter(|c| c.routing.as_ref() == routing)
        .and_then(|c| c.coverage.as_ref());
    let mut issue = if conflict {
        "conflict"
    } else if pending {
        "pending"
    } else if latest.is_some_and(|c| c.signal == Signal::Paused) {
        "paused"
    } else if let Some(obs) = writer {
        device_state(obs, now)
    } else if macs.iter().any(|m| m["state"] == "failed") {
        "failed"
    } else if macs
        .iter()
        .any(|m| m["state"] == "expired" || m["state"] == "stale")
    {
        "stale"
    } else {
        "waiting"
    };
    let mut healthy = 0;
    let mut total = 0u64;
    let mut missing = 0u64;
    let mut duplicates = 0u64;
    let mut returned = 0u64;
    let mut overlap = 0u64;
    if let Some(data) = coverage {
        total = u64::from(data.personal);
        for r in &data.google {
            total += u64::from(r.owned);
            missing += u64::from(r.missing);
            duplicates += u64::from(r.new_duplicate_count);
            returned += u64::from(r.return_copies);
            overlap = overlap.saturating_add(r.owned_overlap_seconds);
        }
        issue = "current";
    }
    let cloud = routing.map_or(3, |r| r.calendars);
    let label = |i: usize| {
        // The final installed display label belongs to EventKit, even when
        // extra Google primaries have been added since installation.
        let last = labels.as_array().map_or(0, |v| v.len().saturating_sub(1));
        let raw = if i == cloud {
            labels.get(last)
        } else if i < last {
            labels.get(i)
        } else {
            None
        };
        raw.and_then(Value::as_str)
            .filter(|s| {
                !s.trim().is_empty()
                    && s.chars().count() <= 24
                    && !s.contains('@')
                    && !s.chars().any(char::is_control)
            })
            .map(str::to_owned)
            .unwrap_or_else(|| {
                if i == cloud {
                    "iCloud".into()
                } else {
                    format!("Calendar {}", i + 1)
                }
            })
    };
    let pairs = if let Some(r) = routing {
        if mismatch {
            standby_ready = false;
        }
        r.directions
            .iter()
            .map(|&[s, d]| (s, d))
            .collect::<Vec<_>>()
    } else {
        // Decode the pre-settings report only. New reports contain the
        // effective graph and can never acquire a direction from a default.
        let mut prior = vec![(0, 1), (1, 0), (0, 2), (1, 2)];
        if devices.iter().flatten().any(|c| c.third_outbound) {
            prior.extend([(2, 0), (2, 1)]);
            if devices.iter().flatten().any(|c| !c.third_outbound) {
                standby_ready = false;
            }
        }
        prior.push((0, cloud));
        prior
    };
    let mut sources = vec![0_u32; cloud + 1];
    for &(_, to) in &pairs {
        sources[to] += 1;
    }
    // A failed pass often has no routing data. It is not evidence that the
    // owner edited settings. Preserve the error, pause or expired lease first.
    if mismatch && coverage.is_none() && matches!(issue, "primary" | "waiting") {
        issue = "settings_pending";
    }
    if routing.is_some_and(|r| r.directions.is_empty() && r.protected.is_empty())
        && issue == "current"
    {
        issue = "no_directions";
    }
    let directions: Vec<_> = pairs
        .into_iter()
        .map(|(from, to)| {
            let mut row = json!({"from":label(from),"to":label(to),"state":"unknown",
                    "shared":sources[to]>1});
            if routing.is_none() && from == 2 && !writer.is_some_and(|c| c.third_outbound) {
                return row;
            }
            if let Some(data) = coverage {
                let (state, count) = if to == cloud {
                    (
                        if data.delayed > 0 {
                            "pending"
                        } else if data.review > 0 {
                            "review"
                        } else {
                            "current"
                        },
                        data.personal,
                    )
                } else {
                    let g = &data.google[to];
                    (
                        if g.new_duplicate_count > 0
                            || g.return_copies > 0
                            || g.owned_overlap_seconds > 0
                        {
                            "review"
                        } else if g.missing > 0 {
                            "gap"
                        } else {
                            "current"
                        },
                        g.owned,
                    )
                };
                let state = if state == "current" && data.review_routes.contains(&[from, to]) {
                    "review"
                } else {
                    state
                };
                if state == "current" {
                    healthy += 1;
                } else {
                    issue = "review";
                }
                row["state"] = json!(state);
                row["holds"] = json!(count);
            }
            row
        })
        .collect();
    if issue == "current" && !standby_ready {
        issue = "standby_attention";
    }
    json!({"kind":"paired","revision":routing.map_or(0,|r|r.revision),"directions":directions.len(),"primary": primary.map(name),"devices":macs,"state":issue,
        "expires":primary.and(expires).and_then(stamp),"checked_at":check.and_then(|c|stamp(c.at)),
        "healthy":healthy,"routes":directions,"holds":coverage.map(|_|total),
        "missing":coverage.map(|_|missing),"duplicates":coverage.map(|_|duplicates),
        "returned":coverage.map(|_|returned),"overlap_seconds":coverage.map(|_|overlap),
        "protected":coverage.map(|r|r.protected),"review":coverage.map(|r|r.review),
        "excluded":coverage.map(|r|r.excluded),"unresolved":coverage.map(|r|r.unresolved),
        "gap_minutes":coverage.map(|r|r.gap_minutes),"delayed":coverage.map(|r|r.delayed)})
}

pub fn report(base: &Path, now: i64) -> Option<Value> {
    let root = base.join("paired-live");
    if matches!(root.symlink_metadata(),Err(e) if e.kind()==std::io::ErrorKind::NotFound) {
        return None;
    }
    let health = base.join("paired-health");
    let config = read_json(&root, "local.json").unwrap_or_default();
    let labels = read_json(&health, "labels.json").unwrap_or_default();
    let here = config["device"]
        .as_str()
        .zip(config["home"].as_str())
        .filter(|(a, b)| !a.is_empty() && !b.is_empty())
        .map(|(a, b)| a == b);
    let mut devices = [None, None];
    if let Some(home) = here {
        devices[usize::from(!home)] =
            read_json(&root, "status.json").and_then(|r| Check::scheduled(&r, home));
        if let Some(remote) = read_json(&health, "peer.json")
            && remote["home"] == !home
            && config["group"].is_string()
            && remote["group"] == config["group"]
        {
            devices[usize::from(home)] = serde_json::from_value(remote["check"].clone()).ok();
        }
    }
    Some(dashboard(here, devices, now, &labels))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn observation(home: bool, primary: bool, gen_id: u64) -> Check {
        let data = json!({"missing":0,"owned":3,"new_duplicate_count":0,"return_copies":0,"owned_overlap_seconds":0});
        let role = if home == primary { "writer" } else { "standby" };
        let mut raw = json!({"mode":"sync","primary":primary,"role":role,"at":100,"expires":1000,"generation":gen_id,"observing":false,"pending":0});
        if role == "writer" {
            raw["google"] = json!([data, data, data]);
            for (k, v) in [
                ("writes", 0),
                ("personal", 5),
                ("protected", 2),
                ("delayed", 0),
                ("review", 0),
            ] {
                raw[k] = json!(v);
            }
        }
        Check::scheduled(&raw, home).unwrap()
    }
    #[test]
    fn failed_check_and_expired_standby_do_not_look_like_changed_settings() {
        use super::super::paired_snapshot::Routing;
        let mut t = observation(false, true, 24);
        t.routing = Some(Routing {
            revision: 0,
            calendars: 3,
            directions: vec![[0, 1], [0, 2], [0, 3], [1, 0], [1, 2], [2, 0], [2, 1]],
            protected: vec![0, 1, 2],
        });
        t.expires = Some(180);
        let h =
            Check::scheduled(&json!({"at":190,"mode":"sync","error":"redacted"}), true).unwrap();
        let failed = screen(h, t.clone());
        assert_eq!(failed["state"], "failed");
        assert_eq!(failed["directions"], 7);
        assert_eq!(failed["healthy"], 0);
        assert!(failed["primary"].is_null() && failed["holds"].is_null());
        let mut recovered = observation(true, true, 25);
        recovered.routing = t.routing.clone();
        let repairing = screen(recovered.clone(), t.clone());
        assert_eq!(repairing["state"], "standby_attention");
        assert_eq!(repairing["healthy"], 7);
        t.generation = Some(25);
        t.expires = Some(1000);
        assert_eq!(screen(recovered, t)["state"], "current");
    }
    #[test]
    fn missing_routing_on_either_failed_primary_is_never_a_settings_change() {
        use super::super::paired_snapshot::Routing;
        for primary in [true, false] {
            let mut good = observation(!primary, primary, 7);
            good.routing = Some(Routing {
                revision: 3,
                calendars: 2,
                directions: vec![[0, 1], [1, 0]],
                protected: vec![],
            });
            let bad = Check::scheduled(&json!({"at":197,"mode":"sync","error":"fixture"}), primary)
                .unwrap();
            let report = if primary {
                screen(bad, good)
            } else {
                screen(good, bad)
            };
            assert_eq!(report["state"], "failed");
            assert_eq!(report["healthy"], 0);
            assert_eq!(report["directions"], 2);
            assert!(report["holds"].is_null());
            // The standby still confirms a live lease. The failed owner has
            // no verified coverage, even while that lease remains valid.
            assert_eq!(report["primary"], name(primary));
            assert_eq!(report["devices"][usize::from(!primary)]["state"], "failed");
        }
    }

    #[test]
    fn dynamic_directions_use_current_settings_and_count_the_cloud_once() {
        use super::super::paired_snapshot::Routing;
        let mut h = observation(true, true, 5);
        let mut t = observation(false, true, 5);
        h.routing = Some(Routing {
            revision: 1,
            calendars: 4,
            directions: vec![[0, 3], [1, 3], [3, 4]],
            protected: vec![],
        });
        let data = h.coverage.as_mut().unwrap();
        data.google.push(data.google[0].clone());
        let partial = screen(h.clone(), t.clone());
        assert_eq!(partial["state"], "standby_attention");
        t.routing = h.routing.clone();
        let data = dashboard(
            Some(true),
            [Some(h.clone()), Some(t.clone())],
            200,
            &json!(["One", "Two", "Three", "Cloud"]),
        );
        assert_eq!(data["healthy"], 3);
        assert_eq!(data["holds"], 17);
        assert_eq!(data["routes"][0]["to"], "Calendar 4");
        assert_eq!(data["routes"][0]["shared"], true);
        assert_eq!(data["routes"][2]["to"], "Cloud");
        t.routing.as_mut().unwrap().revision = 2;
        let next = screen(h.clone(), t);
        assert_eq!(next["healthy"], 0);
        assert_eq!(next["state"], "settings_pending");
        h.routing.as_mut().unwrap().directions.push([9, 9]);
        assert_eq!(
            dashboard(Some(true), [Some(h), None], 200, &Value::Null)["healthy"],
            0
        );
    }
    fn screen(h: Check, t: Check) -> Value {
        dashboard(
            Some(false),
            [Some(h), Some(t)],
            200,
            &json!(["Personal", "Work", "Shared", "iCloud"]),
        )
    }
    #[test]
    fn paired_checks_survive_a_change_of_primary_without_counting_the_shared_target_twice() {
        for home in [true, false] {
            let row = screen(observation(true, home, 5), observation(false, home, 5));
            assert_eq!(row["state"], "current");
            assert_eq!(row["primary"], name(home));
            assert_eq!(row["healthy"], 5);
            assert_eq!(row["holds"], 14);
            assert_eq!(row["devices"][1]["here"], true);
            assert_eq!(row["routes"][2]["shared"], true);
            assert_eq!(row["routes"][3]["shared"], true);
            assert_eq!(row["routes"][4]["holds"], 5);
        }
        let row = screen(observation(true, true, 4), observation(false, false, 5));
        assert_eq!(row["primary"], "Travel");
        assert_eq!(row["devices"][0]["state"], "previous");
        assert_eq!(row["state"], "standby_attention");
        let split = screen(observation(true, true, 4), observation(false, false, 4));
        assert!(split["primary"].is_null());
        assert_eq!(split["state"], "conflict");
        assert_eq!(split["healthy"], 0);
    }
    #[test]
    fn expanded_coverage_follows_the_writer_and_counts_each_destination_once() {
        for primary in [true, false] {
            let mut h = observation(true, primary, 4);
            let mut t = observation(false, primary, 4);
            t.third_outbound = true;
            let staged = screen(h.clone(), t.clone());
            assert_eq!(staged["state"], "standby_attention");
            if primary {
                assert_eq!(staged["healthy"], 5);
                assert_eq!(staged["routes"][4]["state"], "unknown");
            }
            h.third_outbound = true;
            let r = screen(h.clone(), t.clone());
            assert_eq!(r["state"], "current");
            assert_eq!(r["healthy"], 7);
            assert_eq!(r["directions"], 7);
            assert_eq!(r["holds"], 14);
            assert_eq!(r["routes"][4]["from"], "Shared");
            assert_eq!(r["routes"][4]["to"], "Personal");
            assert_eq!(r["routes"][5]["to"], "Work");
            assert_eq!(r["routes"][6]["to"], "iCloud");
            let writer = if primary { &mut h } else { &mut t };
            writer.coverage.as_mut().unwrap().google[1].missing = 1;
            let issue = screen(h, t);
            assert_eq!(issue["healthy"], 5);
            assert_eq!(issue["missing"], 1);
            assert_eq!(issue["routes"][5]["state"], "gap");
        }
    }
    #[test]
    fn never_infer_coverage_from_standby_or_from_an_expired_or_incomplete_check() {
        let h = observation(true, true, 5);
        let t = observation(false, true, 5);
        let stale = dashboard(None, [Some(h.clone()), Some(t.clone())], 1000, &Value::Null);
        assert!(stale["primary"].is_null());
        assert_eq!(stale["healthy"], 0);
        for signal in [
            Signal::Failed,
            Signal::Pending,
            Signal::Paused,
            Signal::Settling,
        ] {
            let row = screen(
                Check {
                    signal,
                    ..h.clone()
                },
                t.clone(),
            );
            assert_eq!(row["healthy"], 0);
            assert!(row["holds"].is_null());
        }
        let row = screen(
            Check {
                at: 201,
                ..h.clone()
            },
            t.clone(),
        );
        assert_eq!(row["healthy"], 0);
        let row = dashboard(None, [None, Some(t.clone())], 200, &Value::Null);
        assert_eq!(row["primary"], "Home");
        assert_eq!(row["healthy"], 0);
        let row = screen(
            h.clone(),
            Check {
                at: 110,
                signal: Signal::Pending,
                ..t.clone()
            },
        );
        assert_eq!(row["state"], "pending");
        assert_eq!(row["healthy"], 0);
        let row = screen(h, observation(false, true, 6));
        assert_eq!(row["healthy"], 0);
    }
    #[test]
    fn per_destination_checks_include_both_shared_directions_and_icloud_review() {
        let mut h = observation(true, true, 5);
        let data = h.coverage.as_mut().unwrap();
        data.google[2].missing = 1;
        data.review = 1;
        let row = screen(h, observation(false, true, 5));
        assert_eq!(row["healthy"], 2);
        assert_eq!(row["missing"], 1);
        assert_eq!(row["state"], "review");
        assert_eq!(row["routes"][3]["state"], "gap");
        assert_eq!(row["routes"][4]["state"], "review");
    }
    #[cfg(unix)]
    #[test]
    fn ignores_retired_local_jobs_and_another_pairs_cache() {
        use super::super::local_workers::reports;
        use std::fs;
        use std::os::unix::fs::PermissionsExt;
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let write = |dir: &str, f: &str, v: Value| {
            let d = root.join(dir);
            fs::create_dir_all(&d).unwrap();
            fs::set_permissions(&d, fs::Permissions::from_mode(0o700)).unwrap();
            let p = d.join(f);
            fs::write(&p, v.to_string()).unwrap();
            fs::set_permissions(p, fs::Permissions::from_mode(0o600)).unwrap();
        };
        write(
            "personal-direction",
            "status.json",
            json!({"at":100,"enabled":false,"mode":"sync"}),
        );
        write(
            "paired-live",
            "local.json",
            json!({"device":"private-host","home":"other-host","group":"right"}),
        );
        write(
            "paired-live",
            "status.json",
            json!({"at":100,"expires":1000,"role":"standby","primary":true,"generation":9,"pending":0,"mode":"sync","observing":false}),
        );
        write(
            "paired-health",
            "peer.json",
            json!({"group":"wrong","home":true,"check":observation(true,true,9)}),
        );
        let out = reports(root, 200);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0]["kind"], "paired");
        assert_eq!(out[0]["healthy"], 0);
        write(
            "paired-health",
            "peer.json",
            json!({"group":"right","home":true,"check":observation(true,true,9)}),
        );
        let out = reports(root, 200);
        assert_eq!(out[0]["healthy"], 5);
        assert!(!out[0].to_string().contains("private-host"));
        assert!(!out[0].to_string().contains("other-host"));
    }
}
