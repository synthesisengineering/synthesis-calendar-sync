//! Profile boundaries for the physical pilot and its disposable rehearsal.
use crate::Store;
use anyhow::{Context, Result, ensure};
use calendar_sync_providers::BuildMode;
use clap::Subcommand;
use fs2::FileExt;
use serde_json::Value;
use std::{
    fs::{self, File, OpenOptions},
    io::ErrorKind,
    path::Path,
};

#[cfg(any(
    feature = "google-coordination-pilot",
    feature = "disposable-providers"
))]
mod transition;

#[derive(Subcommand)]
pub enum Command {
    #[cfg(any(
        feature = "google-coordination-pilot",
        feature = "disposable-providers"
    ))]
    /// Verify and retire an aborted two-block test without resuming synchronization.
    RetireInterrupted {
        #[arg(long)]
        generation: i64,
        /// Digest of the closed disposable provider's original two block keys.
        #[arg(long)]
        evidence: String,
        /// Update the pilot only after the disposable service has stopped.
        #[arg(long)]
        confirm: bool,
    },
    /// Keep this computer's Google enrollment and open its retired pilot in standard observation.
    Transition {
        /// Verify the completed two-computer retirement and switch this local profile.
        #[arg(long)]
        confirm: bool,
    },
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Phase {
    Pilot,
    Standard,
    Fixture,
    RetiredFixture,
}
impl Phase {
    fn marker(self) -> &'static str {
        match self {
            Self::Pilot => ".google-coordination-pilot",
            Self::Standard => ".standard-after-calendar-pilot",
            Self::Fixture => ".disposable-calendar-fixture",
            Self::RetiredFixture => ".retired-disposable-calendar-fixture",
        }
    }
}

fn phase(dir: &Path) -> Result<Option<Phase>> {
    let mut found = None;
    for state in [
        Phase::Pilot,
        Phase::Standard,
        Phase::Fixture,
        Phase::RetiredFixture,
    ] {
        match fs::symlink_metadata(dir.join(state.marker())) {
            Ok(meta) => {
                ensure!(
                    meta.is_file() && meta.len() == 0 && found.is_none(),
                    "Invalid calendar profile marker. The profile is locked."
                );
                found = Some(state);
            }
            Err(e) if e.kind() == ErrorKind::NotFound => (),
            Err(e) => return Err(e.into()),
        }
    }
    Ok(found)
}

fn admit(mode: BuildMode, state: Option<Phase>) -> Result<()> {
    match state {
        Some(Phase::Pilot) => ensure!(
            mode == BuildMode::GoogleCoordinationPilot,
            "Open this dedicated profile with the Google coordination pilot build."
        ),
        Some(Phase::Standard) => ensure!(
            mode == BuildMode::Standard,
            "This computer completed its pilot transition. Open the same directory with the standard application."
        ),
        Some(Phase::Fixture | Phase::RetiredFixture) => ensure!(
            mode == BuildMode::Disposable,
            "This profile contains invented rehearsal data. Open it only with the disposable build."
        ),
        None => ensure!(
            mode != BuildMode::GoogleCoordinationPilot,
            "Choose a new dedicated profile. This directory already contains a calendar database."
        ),
    }
    Ok(())
}

fn mode_lock(dir: &Path) -> Result<File> {
    Ok(OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .open(dir.join("profile-mode.lock"))?)
}

pub fn check_service_profile(dir: &Path, mode: BuildMode) -> Result<()> {
    admit(mode, phase(dir)?)
}

pub fn open(dir: &Path, mode: BuildMode) -> Result<(File, Store)> {
    fs::create_dir_all(dir)?;
    let gate = mode_lock(dir)?;
    FileExt::try_lock_shared(&gate).context("A profile transition is in progress")?;
    let db_path = dir.join("state.sqlite");
    if !db_path.try_exists()? && phase(dir)?.is_none() {
        FileExt::unlock(&gate)?;
        FileExt::try_lock_exclusive(&gate)
            .context("Another process is opening this new profile. Retry when it finishes.")?;
        if !db_path.try_exists()? && phase(dir)?.is_none() {
            let marker = match mode {
                BuildMode::GoogleCoordinationPilot => Some(Phase::Pilot),
                BuildMode::Disposable => Some(Phase::Fixture),
                BuildMode::Standard => None,
            };
            if let Some(marker) = marker {
                OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .open(dir.join(marker.marker()))?
                    .sync_all()?;
            }
            Store::open(dir)?;
        }
        FileExt::unlock(&gate)?;
        FileExt::try_lock_shared(&gate).context("A profile transition is in progress")?;
    }
    let state = phase(dir)?;
    admit(mode, state)?;
    ensure!(
        state.is_none() || db_path.is_file(),
        "This marked profile is missing its calendar database. Restore the original profile."
    );
    Ok((gate, Store::open(dir)?))
}

pub fn run(dir: &Path, mode: BuildMode, action: Command) -> Result<Value> {
    let confirm = match action {
        Command::Transition { confirm } => confirm,
        #[cfg(any(
            feature = "google-coordination-pilot",
            feature = "disposable-providers"
        ))]
        Command::RetireInterrupted {
            generation,
            evidence,
            confirm,
        } => return transition::interrupted(dir, mode, generation, &evidence, confirm),
    };
    ensure!(
        confirm,
        "Pass --confirm to transition this computer after both pilot participants finish retirement."
    );
    #[cfg(any(
        feature = "google-coordination-pilot",
        feature = "disposable-providers"
    ))]
    return transition::run(dir, mode);
    #[cfg(not(any(
        feature = "google-coordination-pilot",
        feature = "disposable-providers"
    )))]
    {
        let _ = (dir, mode);
        anyhow::bail!("Use the Google coordination pilot build for this transition.")
    }
}
