use anyhow::{Context, Result, ensure};
use keyring::Entry;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use uuid::Uuid;

pub(super) struct Vault {
    pub service: &'static str,
    pub id: String,
}

/// Every operation involved in refreshing a grant uses the same noninteractive
/// channel, including rollback and cleanup. Only explicit user actions may open
/// the ordinary credential UI.
pub enum SilentItem<'a> {
    Read,
    Add(&'a [u8]),
    Replace(&'a [u8]),
    Delete,
}

pub(super) struct Snapshot(Vec<u8>);

// Rotating chunks also accommodate vaults with small per-item size limits.
#[derive(Serialize, Deserialize)]
struct Manifest {
    version: String,
    chunks: usize,
}

impl Vault {
    fn entry(&self, suffix: &str) -> Result<Entry> {
        Ok(Entry::new(self.service, &format!("{}/{suffix}", self.id))?)
    }

    fn decode_manifest(data: &[u8]) -> Result<Manifest> {
        let m: Manifest = serde_json::from_slice(data)?;
        ensure!(
            Uuid::parse_str(&m.version).is_ok() && (1..=256).contains(&m.chunks),
            "Invalid OS vault record"
        );
        Ok(m)
    }
    fn manifest(&self) -> Result<Option<Manifest>> {
        match self.entry("current")?.get_secret() {
            Ok(data) => Ok(Some(Self::decode_manifest(&data)?)),
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(e) => Err(e).context("Unlock the operating system credential vault"),
        }
    }

    fn forget_chunks(&self, m: &Manifest) -> Result<()> {
        for i in 0..m.chunks {
            match self
                .entry(&format!("{}/{i}", m.version))?
                .delete_credential()
            {
                Ok(()) | Err(keyring::Error::NoEntry) => (),
                Err(e) => return Err(e.into()),
            }
        }
        Ok(())
    }

    pub fn save(&self, credentials: &impl Serialize) -> Result<()> {
        let old = self.manifest()?;
        let raw = serde_json::to_vec(credentials)?;
        let version = Uuid::new_v4().to_string();
        let m = Manifest {
            version,
            chunks: raw.len().div_ceil(1600),
        };
        ensure!(
            (1..=256).contains(&m.chunks),
            "Credential exceeds secure storage limits"
        );
        let write = || -> Result<()> {
            for (i, bytes) in raw.chunks(1600).enumerate() {
                self.entry(&format!("{}/{i}", m.version))?
                    .set_secret(bytes)?;
            }
            self.entry("current")?
                .set_secret(&serde_json::to_vec(&m)?)?;
            Ok(())
        };
        if let Err(e) = write() {
            let _ = self.forget_chunks(&m);
            return Err(e);
        }
        if let Some(old) = old {
            self.forget_chunks(&old)?;
        }
        Ok(())
    }

    pub(super) fn read_silently<T: DeserializeOwned>(
        &self,
        mut get: impl FnMut(&str, &str) -> Result<Vec<u8>>,
    ) -> Result<(T, Snapshot)> {
        let snapshot = Snapshot(get(self.service, &format!("{}/current", self.id))?);
        let manifest = Self::decode_manifest(&snapshot.0)?;
        let mut data = Vec::new();
        for index in 0..manifest.chunks {
            let part = get(
                self.service,
                &format!("{}/{}/{index}", self.id, manifest.version),
            )?;
            ensure!(
                (1..=1600).contains(&part.len()),
                "Incorrect credential length"
            );
            data.extend(part);
        }
        Ok((serde_json::from_slice(&data)?, snapshot))
    }

    // Never recreate a disconnected account or publish a pointer to incomplete
    // chunks. A failed cleanup must not roll back a successful token rotation.
    pub(super) fn rotate_silently(
        &self,
        snapshot: Snapshot,
        credentials: &impl Serialize,
        mut access: impl FnMut(&str, &str, SilentItem<'_>) -> Result<Vec<u8>>,
    ) -> Result<()> {
        let old = Self::decode_manifest(&snapshot.0)?;
        let current = format!("{}/current", self.id);
        let raw = serde_json::to_vec(credentials)?;
        let next = Manifest {
            version: Uuid::new_v4().to_string(),
            chunks: raw.len().div_ceil(1600),
        };
        ensure!(
            (1..=256).contains(&next.chunks),
            "Credential exceeds secure storage limits"
        );
        let key = |version: &str, n: usize| format!("{}/{version}/{n}", self.id);
        let mut written = 0;
        let mut publish = || -> Result<()> {
            for (index, chunk) in raw.chunks(1600).enumerate() {
                access(
                    self.service,
                    &key(&next.version, index),
                    SilentItem::Add(chunk),
                )?;
                written += 1;
            }
            ensure!(
                access(self.service, &current, SilentItem::Read)? == snapshot.0,
                "Directory grant changed during refresh"
            );
            access(
                self.service,
                &current,
                SilentItem::Replace(&serde_json::to_vec(&next)?),
            )?;
            Ok(())
        };
        let result = publish();
        let (version, count) = if result.is_ok() {
            (&old.version, old.chunks)
        } else {
            (&next.version, written)
        };
        let mut cleanup = Ok(());
        for i in 0..count {
            let deleted = access(self.service, &key(version, i), SilentItem::Delete);
            cleanup = cleanup.and(deleted.map(|_| ()));
        }
        result.and(cleanup)
    }

    pub fn read<T: DeserializeOwned>(&self) -> Result<Option<T>> {
        let Some(m) = self.manifest()? else {
            return Ok(None);
        };
        let mut data = Vec::new();
        for i in 0..m.chunks {
            data.extend(self.entry(&format!("{}/{i}", m.version))?.get_secret()?);
        }
        Ok(Some(serde_json::from_slice(&data)?))
    }

    pub fn remove(&self) -> Result<()> {
        if let Some(m) = self.manifest()? {
            self.forget_chunks(&m)?;
            self.entry("current")?.delete_credential()?;
        }
        Ok(())
    }
}
