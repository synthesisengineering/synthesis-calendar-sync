//! Independent aggregate-only reporter. No calendar or coordination client.
//! Only the installer provisions the health-specific key. The dashboard never
//! reads that key and has no reason to open iCloud Drive.
#[path = "../paired_snapshot.rs"]
mod paired_snapshot;

use anyhow::{Context, Result, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use paired_snapshot::Check;
use ring::{
    aead,
    rand::{SecureRandom, SystemRandom},
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    fs::{self, OpenOptions},
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::mpsc,
    time::Duration,
};

const LIMIT: u64 = 32768;
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Config {
    home: bool,
    group: String,
    key: String,
    channel: String,
}

fn folder(path: &Path, private: bool) -> Result<()> {
    let meta = fs::symlink_metadata(path)?;
    ensure!(
        meta.is_dir() && path.canonicalize()? == path,
        "Invalid folder"
    );
    check_access(&meta, private)
}

fn check_access(meta: &fs::Metadata, private: bool) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        ensure!(
            !private || meta.permissions().mode() & 0o077 == 0,
            "Not a private file"
        );
    }
    #[cfg(not(unix))]
    let _ = (meta, private);
    Ok(())
}

fn read(path: &Path, private: bool) -> Result<Vec<u8>> {
    let meta = fs::symlink_metadata(path)?;
    ensure!(meta.is_file() && meta.len() <= LIMIT, "Invalid report");
    check_access(&meta, private)?;
    let mut data = Vec::new();
    fs::File::open(path)?
        .take(LIMIT + 1)
        .read_to_end(&mut data)?;
    ensure!(data.len() <= LIMIT as usize, "Oversize");
    Ok(data)
}

// A directory entry may be only a placeholder. Prefer an explicit download.
// Some File Provider locations support materialization only on open. All
// operations here, including the open after a stat, run in a bounded reader.
#[cfg(target_os = "macos")]
fn local_report(path: &Path, request: bool) -> Result<bool> {
    use objc2_foundation::{NSFileManager, NSURL};
    use std::os::macos::fs::MetadataExt;
    const SF_DATALESS: u32 = 0x4000_0000; // Darwin sys/stat.h
    let meta = fs::symlink_metadata(path)?;
    ensure!(meta.is_file() && meta.len() <= LIMIT, "Invalid report");
    if meta.st_flags() & SF_DATALESS == 0 {
        return Ok(true);
    }
    if request {
        let url = NSURL::from_file_path(path).context("Invalid report path")?;
        let manager = NSFileManager::defaultManager();
        if !manager.isUbiquitousItemAtURL(&url)
            || manager
                .startDownloadingUbiquitousItemAtURL_error(&url)
                .is_err()
        {
            // Only the two fixed encrypted paths inside the verified channel
            // reach this code. A download can stall independently of polling.
            read(path, false)?;
            return local_report(path, false);
        }
    }
    Ok(false)
}

#[cfg(not(target_os = "macos"))]
fn local_report(_: &Path, _: bool) -> Result<bool> {
    Ok(true)
}

fn cloud_bytes(
    path: &Path,
    mut ready: impl FnMut(&Path, bool) -> Result<bool>,
    mut sleep: impl FnMut(u64),
) -> Result<Vec<u8>> {
    let mut requested = false;
    let mut attempt = || {
        let available = ready(path, !requested)?;
        if !available {
            requested = true;
        }
        ensure!(available, "Status download incomplete");
        read(path, false)
    };
    let mut result = attempt();
    for delay in [300, 1200, 3500, 5000] {
        if result.is_ok() {
            break;
        }
        sleep(delay);
        result = attempt();
    }
    result
}

fn bounded_read<T: Send + 'static>(
    limit: Duration,
    operation: impl FnOnce() -> Result<T> + Send + 'static,
) -> Result<T> {
    // A file can be evicted again between the availability check and read.
    // Never give this thread a key or a path to the trusted cache. A late
    // result cannot commit anything, even if the OS eventually unblocks it.
    let (tx, rx) = mpsc::sync_channel(1);
    std::thread::Builder::new().spawn(move || {
        let _ = tx.send(operation());
    })?;
    rx.recv_timeout(limit)
        .context("Status download timed out")?
}

fn cloud_read(path: &Path) -> Result<Option<Vec<u8>>> {
    let path = path.to_owned();
    bounded_read(Duration::from_secs(14), move || {
        if !path.try_exists()? {
            return Ok(None);
        }
        cloud_bytes(&path, local_report, |ms| {
            std::thread::sleep(Duration::from_millis(ms))
        })
        .map(Some)
    })
}

fn bytes<const N: usize>() -> Result<[u8; N]> {
    let mut data = [0; N];
    SystemRandom::new()
        .fill(&mut data)
        .ok()
        .context("Random source unavailable")?;
    Ok(data)
}

fn put(path: &Path, data: &[u8]) -> Result<()> {
    ensure!(data.len() <= LIMIT as usize, "Oversize");
    if let Ok(meta) = fs::symlink_metadata(path) {
        ensure!(meta.is_file(), "Unexpected target");
    }
    let tmp = path.with_file_name(format!(".health-{:016x}", u64::from_le_bytes(bytes()?)));
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut f = options.open(&tmp)?;
    f.write_all(data)?;
    f.sync_all()?;
    fs::rename(tmp, path)?;
    Ok(())
}

impl Config {
    fn cipher(&self) -> Result<aead::LessSafeKey> {
        let key = STANDARD.decode(&self.key)?;
        Ok(aead::LessSafeKey::new(
            aead::UnboundKey::new(&aead::AES_256_GCM, &key)
                .ok()
                .context("Key unavailable")?,
        ))
    }
    fn aad(&self, home: bool) -> aead::Aad<Vec<u8>> {
        aead::Aad::from(format!("health-1/{}/{home}", self.group).into_bytes())
    }
    fn seal(&self, check: &Check) -> Result<Vec<u8>> {
        let nonce = bytes::<12>()?;
        let mut payload = serde_json::to_vec(check)?;
        self.cipher()?
            .seal_in_place_append_tag(
                aead::Nonce::assume_unique_for_key(nonce),
                self.aad(self.home),
                &mut payload,
            )
            .ok()
            .context("Cannot seal")?;
        let mut data = nonce.to_vec();
        data.extend(payload);
        Ok(data)
    }
    fn open(&self, mut data: Vec<u8>, home: bool) -> Result<Check> {
        ensure!(data.len() >= 28, "Truncated");
        let (nonce, body) = data.split_at_mut(12);
        let plain = self
            .cipher()?
            .open_in_place(
                aead::Nonce::try_assume_unique_for_key(nonce)
                    .ok()
                    .context("Nonce")?,
                self.aad(home),
                body,
            )
            .ok()
            .context("Unverified health report")?;
        Ok(serde_json::from_slice(plain)?)
    }
}

fn update(base: &Path, cloud: &Path, now: i64) -> Result<()> {
    let health = base.join("paired-health");
    let live = base.join("paired-live");
    folder(&health, true)?;
    folder(&live, true)?;
    folder(cloud, false)?;
    let cfg: Config = serde_json::from_slice(&read(&health.join("reporter.json"), true)?)?;
    ensure!(
        cfg.channel.len() == 32 && cfg.channel.bytes().all(|b| b.is_ascii_hexdigit()),
        "Channel"
    );
    let shared = cloud.join("Synthesis Calendar Sync");
    let dir = shared.join(&cfg.channel);
    for p in [&shared, &dir] {
        if !p.try_exists()? {
            match fs::create_dir(p) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(e) => return Err(e.into()),
            }
        }
        folder(p, false)?;
    }
    let path = |home| dir.join(if home { "one.bin" } else { "two.bin" });
    let mine = path(cfg.home);
    let local = read(&live.join("status.json"), true)
        .and_then(|s| Ok(serde_json::from_slice::<Value>(&s)?))
        .and_then(|v| Check::scheduled(&v, cfg.home).context("Invalid scheduled report"));
    // An unavailable local report must not fabricate a new timestamp or
    // prevent us from receiving the other computer's report.
    let sent = local.and_then(|obs| {
        ensure!(obs.at <= now, "Clock mismatch");
        let previous = cloud_read(&mine)?
            .map(|bytes| cfg.open(bytes, cfg.home))
            .transpose()?;
        if let Some(prior) = &previous {
            ensure!(prior.at <= obs.at, "Refuse rollback");
        }
        if previous.as_ref() != Some(&obs) {
            put(&mine, &cfg.seal(&obs)?)?;
        }
        Ok(())
    });
    let other = path(!cfg.home);
    if let Some(bytes) = cloud_read(&other)? {
        let check = cfg.open(bytes, !cfg.home)?;
        ensure!(check.at > 0 && check.at <= now, "Invalid time");
        let target = health.join("peer.json");
        let cache = json!({"home":!cfg.home,"group":cfg.group,"check":check});
        let old = if target.try_exists()? {
            serde_json::from_slice::<Value>(&read(&target, true)?)?
        } else {
            Value::Null
        };
        if old != cache {
            if old["group"] == cfg.group {
                let old_at = old["check"]["at"].as_i64().context("Cache time")?;
                ensure!(
                    check.at > old_at
                        && check
                            .generation
                            .zip(old["check"]["generation"].as_u64())
                            .is_none_or(|(a, b)| a >= b),
                    "Stale peer report"
                );
            }
            put(&target, &serde_json::to_vec(&cache)?)?;
        }
    }
    sent
}

fn paths() -> Result<(PathBuf, PathBuf)> {
    let home = directories::BaseDirs::new().context("No user")?;
    let library = home.home_dir().join("Library");
    Ok((
        library.join("Application Support/org.Synthesis-Work.Calendar-Sync"),
        library.join("Mobile Documents/com~apple~CloudDocs"),
    ))
}

fn main() -> std::process::ExitCode {
    if !cfg!(target_os = "macos") || std::env::args_os().count() != 1 {
        return std::process::ExitCode::FAILURE;
    }
    if paths()
        .and_then(|(base, cloud)| update(&base, &cloud, chrono::Utc::now().timestamp()))
        .is_ok()
    {
        std::process::ExitCode::SUCCESS
    } else {
        eprintln!("Health report exchange unavailable. Calendar sync is independent.");
        std::process::ExitCode::FAILURE
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn stalled_download_cannot_block_the_other_direction_or_commit_late() {
        let (resume, wait) = mpsc::channel();
        let result = bounded_read(Duration::from_millis(20), move || {
            wait.recv_timeout(Duration::from_secs(3))?;
            Ok(b"late".to_vec())
        });
        assert!(result.is_err());
        let next = bounded_read(Duration::from_secs(2), || Ok(b"next".to_vec())).unwrap();
        assert_eq!(next, b"next");
        resume.send(()).unwrap();
    }

    #[test]
    fn download_a_placeholder_once_and_bound_the_wait() {
        let dir = tempfile::tempdir().unwrap();
        let report = dir.path().join("one.bin");
        let mut calls = Vec::new();
        let mut delays = Vec::new();
        let bytes = cloud_bytes(
            &report,
            |path, request| {
                calls.push(request);
                if calls.len() == 3 {
                    put(path, b"complete")?;
                    return Ok(true);
                }
                Ok(false)
            },
            |ms| delays.push(ms),
        )
        .unwrap();
        assert_eq!(bytes, b"complete");
        assert_eq!(calls, [true, false, false]);
        assert_eq!(delays, [300, 1200]);
        let mut waited = 0;
        // Even a readable old byte stream must stay unavailable when the new
        // encrypted report is only a placeholder.
        assert!(cloud_bytes(&report, |_, _| Ok(false), |ms| waited += ms).is_err());
        assert_eq!(waited, 10_000);
    }
    #[test]
    fn two_profiles_only_exchange_encrypted_counts() {
        let dir = tempfile::tempdir().unwrap();
        let cloud = dir.path().canonicalize().unwrap();
        let channel = "a".repeat(32);
        let make = |home: bool| {
            let base = cloud.join(if home { "h" } else { "t" });
            for suffix in ["paired-health", "paired-live"] {
                let p = base.join(suffix);
                fs::create_dir_all(&p).unwrap();
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    fs::set_permissions(&p, fs::Permissions::from_mode(0o700)).unwrap();
                }
            }
            put(&base.join("paired-health/reporter.json"),&serde_json::to_vec(&json!({"group":"pair","home":home,"key":STANDARD.encode([41u8;32]),"channel":channel})).unwrap()).unwrap();
            put(
                &base.join("paired-live/status.json"),
                br#"{"mode":"sync","at":500,"error":"sample private title"}"#,
            )
            .unwrap();
            base
        };
        let h = make(true);
        let t = make(false);
        let part = cloud.join("Synthesis Calendar Sync").join(channel);
        update(&h, &cloud, 501).unwrap();
        let original = fs::read(part.join("one.bin")).unwrap();
        assert!(!String::from_utf8_lossy(&original).contains("sample"));
        assert!(!h.join("paired-health/peer.json").exists());
        update(&t, &cloud, 501).unwrap();
        update(&h, &cloud, 502).unwrap();
        assert_eq!(fs::read(part.join("one.bin")).unwrap(), original);
        let cache = t.join("paired-health/peer.json");
        let known = fs::read_to_string(&cache).unwrap();
        assert!(!known.contains("sample") && known.contains("failed"));
        let reflected = fs::read(part.join("two.bin")).unwrap();
        put(&part.join("one.bin"), &reflected).unwrap();
        assert!(update(&t, &cloud, 503).is_err());
        let mut corrupt = original.clone();
        corrupt[14] ^= 1;
        put(&part.join("one.bin"), &corrupt).unwrap();
        assert!(update(&t, &cloud, 504).is_err());
        put(&part.join("one.bin"), &original).unwrap();
        put(
            &h.join("paired-live/status.json"),
            br#"{"mode":"sync","at":600,"error":"hidden"}"#,
        )
        .unwrap();
        update(&h, &cloud, 600).unwrap();
        update(&t, &cloud, 601).unwrap();
        put(&part.join("one.bin"), &original).unwrap();
        assert!(update(&t, &cloud, 602).is_err());
        let current: Value = serde_json::from_slice(&fs::read(cache).unwrap()).unwrap();
        assert_eq!(current["check"]["at"], 600);
        assert_eq!(current["home"], true);
    }
}
