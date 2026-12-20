//! Display decisions are a per-occurrence register, independent of the calendar writer.
//! Merge before every edit. Undo has a version too, so a delayed copy cannot restore a hold.
use super::Preference;
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File, OpenOptions},
    io::{ErrorKind, Read, Write},
    path::{Path, PathBuf},
};
#[cfg(any(target_os = "macos", test))]
#[path = "review_cloud.rs"]
mod cloud;
const LIMIT: u64 = 4 * 1024 * 1024;
type Choices = BTreeMap<String, Preference>;

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Entry {
    version: u64,
    author: u8,
    choice: Preference,
}

impl Entry {
    // Simultaneous decisions at the same revision favor reopening, then keeping
    // an item visible. Device order breaks remaining ties without relying on clocks.
    #[cfg(any(target_os = "macos", test))]
    fn rank(&self) -> (u64, u8, u8, &Preference) {
        let visible = match self.choice.action.as_str() {
            "undo" => 3,
            "separate" => 2,
            "later" => 1,
            _ => 0,
        };
        (self.version, visible, self.author, &self.choice)
    }
}

#[derive(Default, Debug, Clone, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct State {
    entries: BTreeMap<String, Entry>,
    // Cues for a fresh, read-only review of the existing authority. Never decisions.
    pub(super) checks: [u64; 2],
}

fn hex(s: &str, n: usize) -> bool {
    s.len() == n
        && s.bytes()
            .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
}

impl State {
    fn validate(&self) -> Result<()> {
        ensure!(self.checks.iter().all(|n| *n < i64::MAX as u64));
        for (id, e) in &self.entries {
            let p = &e.choice;
            ensure!(hex(id, 64) && e.author <= 1 && e.version < i64::MAX as u64);
            ensure!(p.at >= 0 && p.at < 253402300800);
            ensure!(match p.action.as_str() {
                "later" => p.target.is_empty() && p.at <= p.until && p.until < 253402300800,
                "link" => hex(&p.target, 64) && p.target != *id && p.until == 0,
                "separate" | "hide" | "undo" => p.target.is_empty() && p.until == 0,
                _ => false,
            });
        }
        Ok(())
    }

    #[cfg(any(target_os = "macos", test))]
    fn merge(&mut self, peer: &Self) {
        for (id, e) in &peer.entries {
            if self.entries.get(id).is_none_or(|old| e.rank() > old.rank()) {
                self.entries.insert(id.clone(), e.clone());
            }
        }
        for (n, other) in self.checks.iter_mut().zip(peer.checks) {
            *n = (*n).max(other);
        }
    }

    pub(super) fn choices(&self) -> Choices {
        self.entries
            .iter()
            .filter(|(_, e)| e.choice.action != "undo")
            .map(|(id, e)| (id.clone(), e.choice.clone()))
            .collect()
    }
}

fn folder(path: &Path) -> Result<()> {
    ensure!(path.symlink_metadata()?.is_dir() && path.canonicalize()? == path);
    Ok(())
}
fn private(meta: &fs::Metadata) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        ensure!(meta.permissions().mode() & 0o077 == 0 && meta.nlink() == 1);
    }
    #[cfg(not(unix))]
    let _ = meta;
    Ok(())
}
fn read(path: &Path, local: bool) -> Result<Option<Vec<u8>>> {
    let meta = match path.symlink_metadata() {
        Ok(m) => m,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.into()),
    };
    ensure!(meta.is_file() && meta.len() <= LIMIT);
    if local {
        private(&meta)?;
    }
    #[cfg(target_os = "macos")]
    if !local {
        cloud::materialize(path, &meta)?;
    }
    let mut bytes = Vec::new();
    File::open(path)?.take(LIMIT + 1).read_to_end(&mut bytes)?;
    ensure!(bytes.len() as u64 <= LIMIT);
    Ok(Some(bytes))
}
fn put(path: &Path, bytes: &[u8]) -> Result<()> {
    ensure!(bytes.len() as u64 <= LIMIT);
    let dir = path.parent().context("Folder missing")?;
    folder(dir)?;
    let mut tmp = tempfile::NamedTempFile::new_in(dir)?;
    tmp.write_all(bytes)?;
    tmp.as_file().sync_all()?;
    tmp.persist(path)?;
    Ok(())
}
fn lock(path: &Path, wait: bool) -> Result<File> {
    let mut opts = OpenOptions::new();
    opts.read(true).write(true).create(true).truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let f = opts.open(path)?;
    ensure!(path.symlink_metadata()?.is_file());
    private(&f.metadata()?)?;
    if wait {
        f.lock()?;
    } else {
        f.try_lock()?;
    }
    Ok(f)
}

#[derive(Clone)]
pub(super) struct Store {
    root: PathBuf,
    path: PathBuf,
    author: u8,
    #[cfg(any(target_os = "macos", test))]
    pairing: Option<std::sync::Arc<cloud::Pair>>,
}

impl Store {
    pub(super) fn open(root: PathBuf, paired: bool) -> Result<Self> {
        fs::create_dir_all(&root)?;
        folder(&root)?;
        let store = Self {
            path: root.join("view-local-v2.json"),
            root,
            author: 0,
            #[cfg(any(target_os = "macos", test))]
            pairing: None,
        };
        if paired {
            #[cfg(any(target_os = "macos", test))]
            {
                let mut store = store;
                let pair = cloud::Pair::load(&store.root)?;
                store.path = store.root.join(format!("view-{}-v2.json", pair.channel));
                store.author = u8::from(pair.home);
                store.pairing = Some(std::sync::Arc::new(pair));
                return Ok(store);
            }
            #[cfg(not(any(target_os = "macos", test)))]
            anyhow::bail!("Pairing unavailable");
        }
        Ok(store)
    }

    pub(super) fn read(&self) -> Result<State> {
        let Some(bytes) = read(&self.path, true)? else {
            return Ok(State::default());
        };
        let data: State = serde_json::from_slice(&bytes)?;
        data.validate()?;
        Ok(data)
    }
    // Hold this lock only for a local read/merge/atomic replace. Never wait on
    // iCloud Drive, a provider, an editor or the scheduled worker under it.
    fn change(&self, edit: impl FnOnce(&mut State)) -> Result<State> {
        let _guard = lock(&self.path.with_extension("lock"), true)?;
        let mut data = self.read()?;
        let old = data.clone();
        edit(&mut data);
        if data != old {
            data.validate()?;
            put(&self.path, &serde_json::to_vec(&data)?)?;
        }
        Ok(data)
    }

    pub(super) fn import(&self, rows: &BTreeSet<String>) -> Result<State> {
        // The previous unscoped file stays intact. Only proven row fingerprints
        // from this profile may enter its channel. Existing v2 entries always win.
        let Some(bytes) = read(&self.root.join("view-v1.json"), true)? else {
            return self.read();
        };
        let saved: Choices = serde_json::from_slice(&bytes)?;
        self.change(|state| {
            for (id, choice) in saved {
                if rows.contains(&id) {
                    state.entries.entry(id).or_insert(Entry {
                        version: 0,
                        author: 0,
                        choice,
                    });
                }
            }
        })
    }
    pub(super) fn decide(&self, id: String, choice: Preference) -> Result<State> {
        self.change(|s| {
            let version = s.entries.get(&id).map_or(1, |old| old.version + 1);
            s.entries.insert(
                id,
                Entry {
                    version,
                    author: self.author,
                    choice,
                },
            );
        })
    }
    pub(super) fn notify(&self) -> Result<State> {
        self.change(|s| s.checks[self.author as usize] += 1)
    }
    #[cfg(not(any(target_os = "macos", test)))]
    pub(super) fn exchange(&self) -> Result<bool> {
        anyhow::bail!("Paired folders require macOS")
    }
    #[cfg(any(target_os = "macos", test))]
    pub(super) fn exchange(&self) -> Result<bool> {
        self.pairing.as_ref().context("No pairing")?.exchange(self)
    }
}
#[cfg(test)]
#[path = "review_exchange_tests.rs"]
mod tests;
#[cfg(target_os = "macos")]
pub(super) fn diagnostic(root: PathBuf) -> Result<String> {
    let store = Store::open(root, true)?;
    store.pairing.as_ref().context("No pairing")?.report(&store)
}
