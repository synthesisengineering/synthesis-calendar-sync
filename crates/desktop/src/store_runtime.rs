//! App Store login and scheduling. No system installer, daemon, or cross-profile discovery.
use crate::client::{Client, words};
use serde_json::{Value, json};
use std::{
    fs::File,
    path::{Path, PathBuf},
    sync::mpsc,
    time::Duration,
};

#[cfg(not(test))]
fn control(action: i32) -> i32 {
    unsafe extern "C" {
        fn scs_store_service(action: i32) -> i32;
    }
    // SAFETY: Only small command/status integers cross the synchronous Objective-C boundary.
    unsafe { scs_store_service(action) }
}
#[cfg(test)]
fn control(_: i32) -> i32 {
    panic!("Tests cannot change login items")
}

fn root() -> Result<PathBuf, String> {
    calendar_sync_providers::profile_dirs()
        .map(|x| x.data_local_dir().to_owned())
        .ok_or_else(|| "The Calendar container is unavailable.".into())
}
fn enabled(folder: &Path) -> bool {
    std::fs::read(folder.join("login-consent")).is_ok_and(|v| v == b"five-minutes-v1")
}
fn change(folder: &Path, action: &str, call: impl Fn(i32) -> i32) -> Result<Value, String> {
    let fail =
        "Could not update startup. Check Calendar in System Settings → General → Login Items.";
    let marker = folder.join("login-consent");
    let code = match action {
        "status" => 0,
        "install" => 1,
        "uninstall" => {
            // Stop scheduling even if the user has to finish removal in System Settings.
            match std::fs::remove_file(&marker) {
                Ok(()) => (),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
                Err(_) => return Err(fail.into()),
            }
            2
        }
        _ => return Err("Unsupported startup request.".into()),
    };
    let state = call(code);
    if !(0..=2).contains(&state) || (code == 2 && state != 0) || (code == 1 && state == 0) {
        return Err(fail.into());
    }
    if code == 1 {
        std::fs::create_dir_all(folder).map_err(|_| fail)?;
        std::fs::write(marker, b"five-minutes-v1").map_err(|_| fail)?;
    }
    let consent = enabled(folder);
    Ok(
        json!({"matches_installation":true,"registered":state==1 && consent,
        "installed":state!=0 || consent,"requires_approval":state==2,
        "interval":300,"active_while_open":true}),
    )
}

pub fn service(action: &str, isolated: bool) -> Result<Value, String> {
    if isolated {
        return if action == "status" {
            Ok(json!({"registered":false,"installed":false,"matches_installation":false}))
        } else {
            Err("Startup is unavailable in an isolated profile.".into())
        };
    }
    change(&root()?, action, control)
}

fn lease(folder: &Path) -> Option<File> {
    let lock = File::options()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(folder.join("store-scheduler.lock"))
        .ok()?;
    lock.try_lock().ok()?;
    Some(lock)
}

// A single main app owns the timer. A sleeping or minimized UI does not control
// the loop. Re-read macOS consent before every pass and never queue a catch-up burst.
pub struct Scheduler(mpsc::Sender<()>);
impl Scheduler {
    pub fn start(client: &Client) -> Option<Self> {
        if cfg!(test) || client.data_dir.is_some() {
            return None;
        }
        let client = client.clone();
        let folder = root().ok()?;
        let (tx, rx) = mpsc::channel();
        std::thread::Builder::new()
            .name("calendar-login".into())
            .spawn(move || {
                let mut lock = None;
                loop {
                    if client.replaced() {
                        break;
                    }
                    let mut timeout = Duration::from_secs(15);
                    if enabled(&folder) && control(0) == 1 {
                        if lock.is_none() {
                            lock = lease(&folder);
                        }
                        if lock.is_some() {
                            // The normal route engine enforces preview approval and writer fencing.
                            let _ = client.execute(words(&["sync"]), None);
                            timeout = Duration::from_secs(300);
                        }
                    } else {
                        lock = None;
                    }
                    if !matches!(
                        rx.recv_timeout(timeout),
                        Err(mpsc::RecvTimeoutError::Timeout)
                    ) {
                        break;
                    }
                }
            })
            .ok()?;
        Some(Self(tx))
    }
}
impl Drop for Scheduler {
    fn drop(&mut self) {
        let _ = self.0.send(());
    }
}

/// Run inside the actual app sandbox, with a fresh disposable data directory.
/// This entry point never starts login items or asks EventKit for access.
pub fn verify() -> Result<(), String> {
    use std::process::{Command, Stdio};
    let id = calendar_sync_providers::APP_ID;
    let root = root()?;
    if !root
        .to_string_lossy()
        .contains(&format!("/Library/Containers/{id}/Data/"))
    {
        return Err("The calendar profile is outside the Store container.".into());
    }
    let folder = tempfile::tempdir().map_err(|e| e.to_string())?;
    let client = Client::installed(Some(folder.path().to_owned()))?;
    let run = |args: &[&str]| client.execute(words(args), None);
    let status = run(&["status"])?;
    let model = run(&["model", "status"])?;
    let empty = |v: &Value| v.as_array().is_some_and(Vec::is_empty);
    if !empty(&status["accounts"])
        || !empty(&status["routes"])
        || !empty(&status["local_workers"])
        || model["signed"] != true
        || model["pack"]["manifest"] != true
        || model["pack"]["packaged"] != true
        || run(&["service", "status"])?["registered"] != false
    {
        return Err("Store profile, startup or bundled model check failed.".into());
    }
    for tool in ["MacCalendarReader", "CalendarLanguageModel"] {
        let path = std::env::current_exe()
            .map_err(|e| e.to_string())?
            .with_file_name(tool);
        let result = Command::new(path)
            .arg("self-check")
            .stdin(Stdio::null())
            .output()
            .map_err(|e| e.to_string())?;
        if !result.status.success() {
            return Err(format!("Bundled {tool} failed its isolated check."));
        }
    }
    let examples = run(&["demo"])?;
    let agenda = run(&["agenda", "--sample", "--from", "2027-03-15", "--days", "7"])?;
    run(&["migration", "baseline", "--sample"])?;
    let result = run(&["migration", "compare", "--sample", "--simulate-unblock"])?;
    let rows = examples["rows"].as_array().map_or(0, Vec::len);
    let events = agenda["items"].as_array().map_or(0, Vec::len);
    if rows == 0
        || events == 0
        || result["provider_writes"] != 0
        || result["summary"]["coverage_changed"] != 1
        || !agenda["items"].as_array().is_some_and(|items| {
            items
                .iter()
                .any(|e| e["copies"].as_array().is_some_and(|a| !a.is_empty()))
        })
    {
        return Err("Invented calendar verification failed.".into());
    }
    println!(
        "{}",
        json!({"bundle":id,"store":true,"events":events,"projections":rows,"provider_writes":0,"model":true,"startup":false})
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn consent_and_apple_status_are_both_required() {
        let t = tempfile::tempdir().unwrap();
        let f = t.path();
        assert_eq!(
            change(f, "status", |c| {
                assert_eq!(c, 0);
                1
            })
            .unwrap()["registered"],
            false
        );
        assert!(!enabled(f));
        assert!(change(f, "install", |_| -1).is_err());
        assert!(!enabled(f));
        let waiting = change(f, "install", |_| 2).unwrap();
        assert_eq!(waiting["requires_approval"], true);
        assert_eq!(waiting["registered"], false);
        assert_eq!(change(f, "status", |_| 1).unwrap()["registered"], true);
        assert!(change(f, "uninstall", |_| -1).is_err());
        assert!(!enabled(f));
        assert!(service("install", true).is_err());
        assert!(service("status", true).is_ok());
    }
    #[test]
    fn only_one_independent_window_can_own_a_timer() {
        let t = tempfile::tempdir().unwrap();
        let guard = lease(t.path()).unwrap();
        assert!(lease(t.path()).is_none());
        drop(guard);
        assert!(lease(t.path()).is_some());
    }
}
