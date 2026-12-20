//! Each fixture has two independent application directories. No native providers.
use super::super::{Agenda, Inbox, fingerprint};
use super::*;
use base64::{Engine, engine::general_purpose::STANDARD};
use ring::hmac;
use serde_json::json;
use std::sync::Arc;

fn pair() -> (tempfile::TempDir, Store, Store) {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().canonicalize().unwrap();
    let key = [38u8; 32];
    let secret = hmac::Key::new(hmac::HMAC_SHA256, &key);
    let channel: String = hmac::sign(&secret, b"folder").as_ref()[..16]
        .iter()
        .map(|x| format!("{x:02x}"))
        .collect();
    let group = "1".repeat(64);
    let cloud = dir.join("Cloud");
    fs::create_dir_all(cloud.join("Synthesis Calendar Sync").join(&channel)).unwrap();
    let make = |home: bool| {
        let device = if home { "north" } else { "south" };
        let root = dir.join(device);
        let live = root.join("paired-live");
        let health = root.join("paired-health");
        fs::create_dir_all(&health).unwrap();
        fs::create_dir_all(&live).unwrap();
        put(
            &live.join("local.json"),
            &serde_json::to_vec(&json!({"home":"north","device":device,"group":group})).unwrap(),
        )
        .unwrap();
        put(
            &health.join("reporter.json"),
            &serde_json::to_vec(
                &json!({"home":home,"channel":channel,"group":group,"key":STANDARD.encode(key)}),
            )
            .unwrap(),
        )
        .unwrap();
        let pair = cloud::Pair::at(&root, &cloud).unwrap();
        Store {
            path: root.join(format!("view-{channel}-v2.json")),
            root,
            author: u8::from(home),
            pairing: Some(Arc::new(pair)),
        }
    };
    (tmp, make(true), make(false))
}
fn choice(action: &str) -> Preference {
    Preference {
        action: action.into(),
        target: String::new(),
        at: 100,
        until: 0,
    }
}
fn window(store: &Store) -> Agenda {
    let mut a = Agenda {
        paired: true,
        loaded: true,
        review: Inbox {
            paired: true,
            ..Default::default()
        },
        ..Default::default()
    };
    a.review.updates.store = Some(store.clone());
    a.review.updates.import = true;
    a.review.ingest_queue(&json!({"history":[{"id":"test","title":"Quartet rehearsal","revision":"first","kind":"historical"}]}),&[]);
    a.review.refresh_local().unwrap();
    a
}

#[test]
fn multiple_open_windows_and_a_half_composed_invitation_keep_their_drafts() {
    let (_tmp, home, travel) = pair();
    let mut first = window(&home);
    let mut second = window(&home);
    let mut remote = window(&travel);
    remote.actions.sample_composition();
    let draft = remote.actions.composition();
    assert_eq!(draft["guest_input"], "Ave");
    let row = first.review.rows[0].clone();
    assert_eq!(remote.review.needed(), 1);
    first.review.remember(&row, "hide", String::new(), 0);
    second.review.refresh_local().unwrap();
    assert_eq!(second.review.needed(), 0);
    assert!(!second.review.visible("test"));
    assert!(!home.exchange().unwrap());
    assert!(travel.exchange().unwrap());
    remote.review.refresh_local().unwrap();
    assert!(!remote.review.visible("test"));
    assert_eq!(remote.review.needed(), 0);
    assert_eq!(remote.actions.composition(), draft);
    remote.review.remember(&row, "undo", String::new(), 0);
    travel.exchange().unwrap();
    home.exchange().unwrap();
    first.review.refresh_local().unwrap();
    second.review.refresh_local().unwrap();
    assert_eq!((first.review.needed(), second.review.needed()), (1, 1));
    assert!(second.review.visible("test"));
    assert_eq!(remote.actions.composition(), draft);
    remote.review.remember(&row, "separate", String::new(), 0);
    let mut edited = row;
    edited["revision"] = json!("second");
    assert!(remote.review.pref(&edited).is_none());
    assert!(remote.review.visible("test"));
    assert!(remote.review.waiting.is_none());
}

#[test]
fn desktop_tick_updates_visible_review_count_while_composing() {
    use crate::test_ui::Screen;
    let (_tmp, a, b) = pair();
    let mut sender = window(&a);
    let mut viewer = window(&b);
    viewer.actions.sample_composition();
    let before = viewer.actions.composition();
    let mut screen = Screen::new();
    let render = |s: &mut Screen, v: &mut Agenda| {
        s.frame(None, |ui, w| {
            v.tick_review(ui.ctx(), w);
            v.review_header(ui, &json!({}), false);
        });
    };
    render(&mut screen, &mut viewer);
    assert!(screen.has("Review  1"));
    let row = sender.review.rows[0].clone();
    sender.review.remember(&row, "separate", String::new(), 0);
    let mut other = Screen::new();
    let end = std::time::Instant::now() + std::time::Duration::from_secs(12);
    while viewer.review.needed() > 0 && std::time::Instant::now() < end {
        render(&mut other, &mut sender);
        render(&mut screen, &mut viewer);
        std::thread::sleep(std::time::Duration::from_millis(55));
    }
    assert_eq!(viewer.review.needed(), 0);
    assert!(screen.has("Review") && !screen.has("Review  1"));
    assert_eq!(viewer.actions.composition(), before);
    assert!(screen.worker.last_args.is_none() && other.worker.last_args.is_none());
}

#[test]
fn migration_limits_import_to_matching_versions_and_keeps_all_twenty_after_reopening() {
    let (_tmp, a, b) = pair();
    let mut old: Choices = (0..20)
        .map(|i| (format!("{i:064x}"), choice("separate")))
        .collect();
    let keys = old.keys().cloned().collect();
    old.insert("a".repeat(64), choice("hide"));
    let bytes = serde_json::to_vec(&old).unwrap();
    put(&a.root.join("view-v1.json"), &bytes).unwrap();
    assert_eq!(a.import(&keys).unwrap().choices().len(), 20);
    a.exchange().unwrap();
    b.exchange().unwrap();
    assert!(a.exchange().unwrap());
    assert_eq!(b.read().unwrap().choices().len(), 20);
    b.decide("0".repeat(64), choice("undo")).unwrap();
    b.exchange().unwrap();
    a.exchange().unwrap();
    assert_eq!(a.import(&keys).unwrap().choices().len(), 19);
    assert_eq!(
        read(&a.root.join("view-v1.json"), true).unwrap().unwrap(),
        bytes
    );
}

#[test]
fn health_tracks_two_seeded_macs_offline_undo_and_another_window_without_reloading() {
    use crate::test_ui::Screen;
    use std::time::{Duration, Instant};
    let (_tmp, home, travel) = pair();
    let mut viewer = window(&home);
    viewer.actions.sample_composition();
    let draft = viewer.actions.composition();
    let row = viewer.review.rows[0].clone();
    let id = fingerprint(&row);
    let mut keys: BTreeSet<_> = (1..20).map(|n| format!("{n:064x}")).collect();
    keys.insert(id.clone());
    for (index, store) in [&home, &travel].into_iter().enumerate() {
        let saved: Choices = keys
            .iter()
            .map(|key| {
                (
                    key.clone(),
                    Preference {
                        at: 100 + index as i64,
                        ..choice("separate")
                    },
                )
            })
            .collect();
        put(
            &store.root.join("view-v1.json"),
            &serde_json::to_vec(&saved).unwrap(),
        )
        .unwrap();
        assert_eq!(store.import(&keys).unwrap().choices().len(), 20);
    }
    assert!(!travel.exchange().unwrap());
    let guard = lock(&home.path.with_extension("exchange"), false).unwrap();
    let mut screen = Screen::new();
    let render = |ui: &mut eframe::egui::Ui, worker: &mut crate::client::Worker, v: &mut Agenda| {
        v.tick_review(ui.ctx(), worker);
        v.review_health(ui);
    };
    let wait_for = |screen: &mut Screen, v: &mut Agenda, label: &str| {
        let until = Instant::now() + Duration::from_secs(10);
        loop {
            screen.frame(None, |ui, w| render(ui, w, v));
            if screen.has(label) {
                break;
            }
            assert!(Instant::now() < until, "Review never displayed {label}");
            std::thread::sleep(Duration::from_millis(35));
        }
        assert!(screen.worker.last_args.is_none());
        assert_eq!(v.actions.composition(), draft);
    };
    wait_for(
        &mut screen,
        &mut viewer,
        "Another window is checking Review",
    );
    assert!(!screen.has("Couldn’t verify"));
    assert!(screen.has("20 saved choices"));
    drop(guard);
    wait_for(&mut screen, &mut viewer, "Review choices match");
    assert!(screen.has("Last match"));
    assert_eq!(viewer.review.needed(), 0);
    let folder = home
        .pairing
        .as_ref()
        .unwrap()
        .path(true)
        .parent()
        .unwrap()
        .to_owned();
    let paused = folder.with_extension("offline");
    fs::rename(&folder, &paused).unwrap();
    screen.frame(Some("Check Review again"), |ui, w| {
        render(ui, w, &mut viewer)
    });
    wait_for(&mut screen, &mut viewer, "iCloud Drive is unavailable");
    travel.decide(id.clone(), choice("undo")).unwrap();
    assert_eq!(home.read().unwrap().choices().len(), 20);
    fs::rename(&paused, &folder).unwrap();
    travel.exchange().unwrap();
    // No click on reconnect. The normal background poll must resume on its own.
    wait_for(&mut screen, &mut viewer, "19 saved choices");
    assert_eq!(viewer.review.needed(), 1);
    assert_eq!(home.import(&keys).unwrap().choices().len(), 19);
    assert_eq!(home.read().unwrap(), travel.read().unwrap());
    assert!(!screen.has(&id));
}

#[test]
fn delayed_replay_offline_conflicts_and_authority_signals_converge() {
    let (_tmp, a, b) = pair();
    let id = "c".repeat(64);
    a.decide(id.clone(), choice("separate")).unwrap();
    a.exchange().unwrap();
    b.exchange().unwrap();
    let path = b.pairing.as_ref().unwrap().path(false);
    let old = fs::read(&path).unwrap();
    a.decide(id.clone(), choice("undo")).unwrap();
    b.decide(id.clone(), choice("hide")).unwrap();
    a.notify().unwrap();
    b.notify().unwrap();
    a.decide("a".repeat(64), choice("separate")).unwrap();
    b.decide("b".repeat(64), choice("link")).unwrap_err();
    b.decide(
        "b".repeat(64),
        Preference {
            action: "link".into(),
            target: "e".repeat(64),
            ..choice("link")
        },
    )
    .unwrap();
    b.exchange().unwrap();
    a.exchange().unwrap();
    b.exchange().unwrap();
    assert!(a.exchange().unwrap());
    let joined = a.read().unwrap();
    assert_eq!(joined, b.read().unwrap());
    assert_eq!(joined.checks, [1, 1]);
    assert!(!joined.choices().contains_key(&id));
    assert_eq!(joined.choices().len(), 2);
    put(&path, &old).unwrap();
    assert!(!a.exchange().unwrap());
    b.exchange().unwrap();
    assert!(a.exchange().unwrap());
    assert_eq!(joined, a.read().unwrap());
    let stable = fs::read(&path).unwrap();
    assert!(b.exchange().unwrap());
    assert_eq!(fs::read(&path).unwrap(), stable);
}

#[test]
fn changed_ciphertext_role_swap_wrong_channel_and_unsafe_fields_are_rejected() {
    let (_tmp, a, b) = pair();
    let entry =
        json!({"title":"Private rehearsal","calendar":"original@example.invalid","id":"event-9"});
    let id = fingerprint(&entry);
    a.decide(id.clone(), choice("separate")).unwrap();
    let before = a.read().unwrap();
    for bad in ["arbitrary", "rename", "send", "remove"] {
        assert!(a.decide(id.clone(), choice(bad)).is_err());
    }
    assert!(
        a.decide("private@example.invalid".into(), choice("hide"))
            .is_err()
    );
    assert!(
        a.decide(
            id.clone(),
            Preference {
                target: "raw".into(),
                ..choice("link")
            }
        )
        .is_err()
    );
    let fields = serde_json::to_string(&before).unwrap();
    assert!(!fields.contains("rehearsal") && !fields.contains("example.invalid"));
    a.exchange().unwrap();
    let c = a.pairing.as_ref().unwrap();
    let raw = fs::read(c.path(true)).unwrap();
    assert!(!String::from_utf8_lossy(&raw).contains(&id));
    put(&c.path(false), &raw).unwrap();
    assert!(b.exchange().is_err());
    let mut changed = raw;
    changed[17] ^= 1;
    put(&c.path(true), &changed).unwrap();
    assert!(a.exchange().is_err());
    assert_eq!(a.read().unwrap(), before);
    assert_eq!(b.read().unwrap(), State::default());
    put(
        &a.root.join("paired-live/local.json"),
        &serde_json::to_vec(&json!({"home":"north","device":"north","group":"2".repeat(64)}))
            .unwrap(),
    )
    .unwrap();
    assert!(cloud::Pair::at(&a.root, &a.root).is_err());
}

#[test]
fn concurrent_windows_preserve_every_save_even_while_icloud_is_blocked() {
    let (_tmp, a, b) = pair();
    let _busy = lock(&a.path.with_extension("exchange"), false).unwrap();
    assert!(a.exchange().is_err());
    std::thread::scope(|scope| {
        for i in 0..12 {
            let a = &a;
            scope.spawn(move || {
                a.decide(format!("{i:064x}"), choice("hide")).unwrap();
            });
        }
    });
    assert_eq!(a.read().unwrap().choices().len(), 12);
    assert!(b.read().unwrap().choices().is_empty());
    let mut ui = window(&a);
    let row = ui.review.rows[0].clone();
    let id = fingerprint(&row);
    let at = chrono::Utc::now().timestamp();
    a.decide(
        id,
        Preference {
            at: at - 20,
            until: at - 10,
            ..choice("later")
        },
    )
    .unwrap();
    ui.review.refresh_local().unwrap();
    assert_eq!(ui.review.needed(), 1);
}
