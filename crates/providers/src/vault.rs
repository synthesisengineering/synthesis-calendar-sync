use anyhow::{Context, Result, ensure};
use keyring::Entry;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use uuid::Uuid;

pub(super) struct Vault {
    pub service: &'static str,
    pub id: String,
}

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

    fn manifest(&self) -> Result<Option<Manifest>> {
        match self.entry("current")?.get_secret() {
            Ok(data) => {
                let m: Manifest = serde_json::from_slice(&data)?;
                ensure!(
                    Uuid::parse_str(&m.version).is_ok() && (1..=256).contains(&m.chunks),
                    "Invalid OS vault record"
                );
                Ok(Some(m))
            }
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
