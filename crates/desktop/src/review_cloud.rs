//! Two writers, one file per device. No health payload or provider capability is accepted.
use super::{State, Store, folder, hex, lock, put, read};
use anyhow::{Context, Result, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use ring::{
    aead, hmac,
    rand::{SecureRandom, SystemRandom},
};
use serde::Deserialize;
use std::path::{Path, PathBuf};
use zeroize::Zeroizing;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Config {
    channel: String,
    group: String,
    key: String,
    home: bool,
}
#[derive(Deserialize)]
struct Binding {
    group: String,
    home: String,
    device: String,
}
pub(super) struct Pair {
    pub(super) home: bool,
    pub(super) channel: String,
    group: String,
    cipher: aead::LessSafeKey,
    folder: PathBuf,
}

#[cfg(target_os = "macos")]
pub(super) fn materialize(path: &Path, m: &std::fs::Metadata) -> Result<()> {
    use objc2_foundation::{NSFileManager, NSURL};
    use std::os::macos::fs::MetadataExt;
    if m.st_flags() & 0x4000_0000 != 0 {
        let url = NSURL::from_file_path(path).context("Invalid path")?;
        let manager = NSFileManager::defaultManager();
        if manager.isUbiquitousItemAtURL(&url)
            && manager
                .startDownloadingUbiquitousItemAtURL_error(&url)
                .is_ok()
        {
            return Err(std::io::Error::from(std::io::ErrorKind::WouldBlock).into());
        }
        // File providers that hydrate on open may block only the background reader.
    }
    Ok(())
}

impl Pair {
    pub(super) fn load(root: &Path) -> Result<Self> {
        let base = directories::BaseDirs::new().context("Home directory")?;
        let cloud = base
            .home_dir()
            .join("Library/Mobile Documents/com~apple~CloudDocs");
        Self::at(root, &cloud)
    }
    pub(super) fn at(root: &Path, cloud: &Path) -> Result<Self> {
        let health = root.join("paired-health");
        let live = root.join("paired-live");
        folder(&health)?;
        folder(&live)?;
        let local: Binding = serde_json::from_slice(
            &read(&live.join("local.json"), true)?.context("No enrollment")?,
        )?;
        let cfg =
            Zeroizing::new(read(&health.join("reporter.json"), true)?.context("No reporter")?);
        let Config {
            home,
            channel,
            group,
            key,
        } = serde_json::from_slice(&cfg)?;
        let key = Zeroizing::new(key);
        ensure!(
            hex(&channel, 32)
                && hex(&group, 64)
                && local.group == group
                && !local.device.is_empty()
                && !local.home.is_empty()
                && home == (local.device == local.home)
        );
        let raw = Zeroizing::new(STANDARD.decode(key.as_str())?);
        ensure!(raw.len() == 32);
        let master = hmac::Key::new(hmac::HMAC_SHA256, &raw);
        let tag = hmac::sign(&master, b"folder");
        let expected: String = tag.as_ref()[..16]
            .iter()
            .map(|x| format!("{x:02x}"))
            .collect();
        ensure!(expected == channel);
        let derived = hmac::sign(
            &master,
            format!("scs-review-v2/{group}/{channel}").as_bytes(),
        );
        let cipher = aead::LessSafeKey::new(
            aead::UnboundKey::new(&aead::AES_256_GCM, derived.as_ref())
                .ok()
                .context("Review key")?,
        );
        let folder = cloud.join("Synthesis Calendar Sync").join(&channel);
        Ok(Self {
            home,
            group,
            channel,
            cipher,
            folder,
        })
    }
    pub(super) fn path(&self, home: bool) -> PathBuf {
        self.folder.join(if home {
            "review-1-v2.bin"
        } else {
            "review-2-v2.bin"
        })
    }
    fn aad(&self, home: bool) -> aead::Aad<Vec<u8>> {
        aead::Aad::from(
            format!("scs-review-v2/{}/{}/{home}", self.group, self.channel).into_bytes(),
        )
    }
    fn seal(&self, state: &State) -> Result<Vec<u8>> {
        state.validate()?;
        let mut nonce = [0; 12];
        SystemRandom::new().fill(&mut nonce).ok().context("Nonce")?;
        let mut body = serde_json::to_vec(state)?;
        self.cipher
            .seal_in_place_append_tag(
                aead::Nonce::assume_unique_for_key(nonce),
                self.aad(self.home),
                &mut body,
            )
            .ok()
            .context("Seal review")?;
        let mut bytes = nonce.to_vec();
        bytes.extend(body);
        Ok(bytes)
    }
    fn snapshot(&self, home: bool) -> Result<Option<State>> {
        folder(&self.folder)?;
        let Some(mut bytes) = read(&self.path(home), false)? else {
            return Ok(None);
        };
        ensure!(bytes.len() >= 28);
        let (nonce, body) = bytes.split_at_mut(12);
        let clear = self
            .cipher
            .open_in_place(
                aead::Nonce::try_assume_unique_for_key(nonce)
                    .ok()
                    .context("Nonce")?,
                self.aad(home),
                body,
            )
            .ok()
            .context("Unverified review")?;
        let state: State = serde_json::from_slice(clear)?;
        state.validate()?;
        Ok(Some(state))
    }
    pub(super) fn exchange(&self, store: &Store) -> Result<bool> {
        // Serialize publishers on this Mac, independently of the local edit lock.
        let _guard = lock(&store.path.with_extension("exchange"), false)?;
        let current = Self::at(
            &store.root,
            self.folder
                .parent()
                .and_then(Path::parent)
                .context("Cloud folder")?,
        )?;
        ensure!(
            current.channel == self.channel
                && current.group == self.group
                && current.home == self.home
        );
        let mine = self.snapshot(self.home)?;
        let peer = self.snapshot(!self.home)?;
        let joined = store.change(|s| {
            for state in mine.iter().chain(peer.iter()) {
                s.merge(state);
            }
        })?;
        if mine.as_ref() != Some(&joined) {
            put(&self.path(self.home), &self.seal(&joined)?)?;
            // Confirm our own encrypted copy before reporting a match. Never
            // hold the local edit lock while a file provider materializes data.
            ensure!(self.snapshot(self.home)?.as_ref() == Some(&joined));
        }
        // A second window can save an edit during publication.
        Ok(peer.as_ref() == Some(&joined) && store.read()? == joined)
    }

    #[cfg(target_os = "macos")]
    pub(super) fn report(&self, store: &Store) -> Result<String> {
        let local = store.read()?;
        let own = self.snapshot(self.home)?;
        let peer = self.snapshot(!self.home)?;
        Ok(format!(
            "Review choices {} · own matches {} · peer matches {} · undo records {}",
            local.choices().len(),
            own.as_ref() == Some(&local),
            peer.as_ref() == Some(&local),
            local
                .entries
                .values()
                .filter(|e| e.choice.action == "undo")
                .count()
        ))
    }
}
