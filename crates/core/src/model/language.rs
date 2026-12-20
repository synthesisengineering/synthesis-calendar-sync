//! Automatic uses only the signed app's on-device helper and Calendar Lite.
//! An explicit selection never switches providers or starts a download on error.
use super::{EXAMPLES, FILE, legacy, run_child};
use crate::Category;
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{fs, io::Read, path::Path, process::Command, time::Duration};

pub const SYSTEM: &str = "apple-on-device";
pub const AUTOMATIC: &str = "automatic";
pub const BUNDLED: &str = "smollm2-135m";
pub const WEIGHTS: &str = "5af571cbf074e6d21a03528d2330792e532ca608f24ac70a143f6b369968ab8c";
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Selection {
    pub name: String,
    pub digest: String,
    pub paused: bool,
}

impl Selection {
    pub fn automatic() -> Self {
        Self {
            name: AUTOMATIC.into(),
            digest: "on-device-with-lite-v1".into(),
            paused: false,
        }
    }

    /// Only an unconfigured, verified bundled profile has an implicit choice.
    /// Never interpret a damaged, removed, paused or explicit Lite model as new.
    pub fn default_for(state: &str) -> Option<Self> {
        (cfg!(target_os = "macos") && state == "bundled").then(Self::automatic)
    }

    pub fn from_bytes(bytes: &[u8]) -> Option<Self> {
        let selected: Self = serde_json::from_slice(bytes).ok()?;
        let acceptable = if selected.name == AUTOMATIC {
            cfg!(target_os = "macos") && selected.digest == Self::automatic().digest
        } else if selected.name == SYSTEM {
            selected.digest == "system-managed"
        } else if selected.name == BUNDLED {
            selected.digest == WEIGHTS
        } else {
            valid_digest(&selected.digest) && legacy::MODELS.contains(&selected.name.as_str())
        };
        acceptable.then_some(selected)
    }
    pub fn saved(dir: &Path) -> Option<Self> {
        let path = dir.join(FILE);
        let meta = path.symlink_metadata().ok()?;
        if !meta.is_file() || meta.len() > EXAMPLES.len() as u64 {
            return None;
        }
        Self::from_bytes(&fs::read(path).ok()?)
    }
    pub fn choose(name: &str) -> Result<Self> {
        if name == AUTOMATIC && cfg!(target_os = "macos") {
            return Ok(Self::automatic());
        }
        if name == BUNDLED {
            return Ok(Self {
                name: name.into(),
                digest: WEIGHTS.into(),
                paused: false,
            });
        }
        if name == SYSTEM {
            return Ok(Self {
                name: name.into(),
                digest: "system-managed".into(),
                paused: false,
            });
        }
        // Bare model names are the existing CLI's explicit download command.
        // The graphical selector only accepts a model already installed locally.
        let (requested, fetch) = name
            .strip_prefix("installed:")
            .map_or((name, true), |s| (s, false));
        ensure!(
            legacy::MODELS.contains(&requested),
            "Choose a supported local model"
        );
        ensure!(
            !fetch || !requested.starts_with("gpt-oss:"),
            "Choose an already installed local gpt-oss model"
        );
        if fetch {
            legacy::Model::setup(requested)?;
        }
        let model = legacy::Model::discover(requested)?;
        let digest = model
            .digest
            .filter(|s| valid_digest(s))
            .context("This model is unavailable locally. Select another local option.")?;
        Ok(Self {
            name: requested.into(),
            digest,
            paused: false,
        })
    }
    pub fn classify(&self, title: &str) -> Result<Category> {
        ensure!(
            !self.paused && title.len() <= 512 && !title.chars().any(char::is_control),
            "Invalid title input"
        );
        if self.name == BUNDLED {
            ensure!(
                self.digest == WEIGHTS,
                "The language model revision changed"
            );
            return super::local::classify(
                super::PROFILE.get().context("Open a calendar profile")?,
                title,
            );
        }
        if matches!(self.name.as_str(), SYSTEM | AUTOMATIC) {
            let mut helper = apple_helper()?;
            helper.arg("infer");
            return Ok(serde_json::from_slice(&run_child(
                helper,
                title.as_bytes(),
                Duration::from_secs(12),
            )?)?);
        }
        self.request(ExternalInput::Category {
            title: title.into(),
        })
    }
    pub fn rank(
        &self,
        original: &str,
        candidates: &[(String, Vec<String>)],
    ) -> Result<Option<usize>> {
        let items = candidates
            .iter()
            .map(|(title, evidence)| {
                (
                    title.chars().take(128).collect(),
                    evidence
                        .iter()
                        .take(4)
                        .map(|v| v.chars().take(120).collect())
                        .collect(),
                )
            })
            .collect();
        self.request(ExternalInput::Rank {
            original: original.chars().take(128).collect(),
            items,
        })
    }
    fn request<T: serde::de::DeserializeOwned>(&self, input: ExternalInput) -> Result<T> {
        ensure!(!self.paused, "Suggestions paused");
        let bytes = serde_json::to_vec(&(self, input))?;
        ensure!(
            bytes.len() <= 16384,
            "Input exceeds the offline review limit"
        );
        let mut process = Command::new(std::env::current_exe()?);
        process.args(["--json", "model", "external-inference"]);
        Ok(serde_json::from_slice(&run_child(
            process,
            &bytes,
            Duration::from_secs(15),
        )?)?)
    }
}

fn valid_digest(value: &str) -> bool {
    let hash = value.strip_prefix("sha256:").unwrap_or(value);
    hash.len() == 64 && hash.bytes().all(|c| c.is_ascii_hexdigit())
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
enum ExternalInput {
    Category {
        title: String,
    },
    Rank {
        original: String,
        items: Vec<(String, Vec<String>)>,
    },
}

pub fn external_inference() -> Result<Value> {
    let mut bytes = Vec::new();
    std::io::stdin().take(16385).read_to_end(&mut bytes)?;
    ensure!(bytes.len() <= 16384, "Invalid inference request");
    let (provider, task): (Selection, ExternalInput) = serde_json::from_slice(&bytes)?;
    ensure!(
        !provider.paused
            && legacy::MODELS.contains(&provider.name.as_str())
            && valid_digest(&provider.digest),
        "Invalid local model"
    );
    let model = legacy::Model::discover(&provider.name)?;
    ensure!(
        model.digest.as_ref() == Some(&provider.digest),
        "Local model changed. Check the model again."
    );
    match task {
        ExternalInput::Category { title } => {
            ensure!(
                title.len() <= 512 && !title.chars().any(char::is_control),
                "Invalid title"
            );
            let decision = model.classify(&title);
            ensure!(
                matches!(
                    decision.status.as_str(),
                    "Local model" | "Uncertain classification"
                ),
                "Local inference failed"
            );
            Ok(json!(decision.category))
        }
        ExternalInput::Rank { original, items } => {
            Ok(json!(model.suggest_legacy(&original, &items)?))
        }
    }
}

#[cfg(target_os = "macos")]
fn apple_helper() -> Result<Command> {
    use std::process::Stdio;
    let exe = std::env::current_exe()?.canonicalize()?;
    let bin = exe.parent().context("Invalid installation")?;
    let app = bin
        .parent()
        .and_then(Path::parent)
        .context("Invalid app bundle")?;
    let helper = bin.join("CalendarLanguageModel");
    ensure!(
        bin.ends_with("Contents/MacOS")
            && app.extension().is_some_and(|s| s == "app")
            && helper.symlink_metadata().is_ok_and(|m| m.is_file())
            && Command::new("/usr/bin/codesign")
                .args(["--verify", "--strict", "--deep"])
                .arg(app)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()?
                .success(),
        "Install the complete signed application to use the on-device language model"
    );
    Ok(Command::new(helper))
}
#[cfg(not(target_os = "macos"))]
fn apple_helper() -> Result<Command> {
    anyhow::bail!("Apple on-device inference requires a supported Mac")
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn default_applies_only_to_unused_apple_profiles() {
        for state in ["paused", "removed", "damaged", "installed", "selected"] {
            assert!(Selection::default_for(state).is_none());
        }
        assert_eq!(
            Selection::default_for("bundled").is_some(),
            cfg!(target_os = "macos")
        );
        for tag in [
            "gpt-oss:20b",
            "gpt-oss:120b",
            "installed:gpt-oss:120b-cloud",
        ] {
            assert!(Selection::choose(tag).is_err());
        }
    }
    #[test]
    fn backend_records_are_bounded_and_explicit() {
        let item = Selection {
            name: "qwen2.5:1.5b".into(),
            digest: "b".repeat(64),
            paused: true,
        };
        assert_eq!(
            Selection::from_bytes(&serde_json::to_vec(&item).unwrap()),
            Some(item.clone())
        );
        for invalid in [
            Selection {
                name: "unreviewed-model".into(),
                ..item.clone()
            },
            Selection {
                digest: "changed".into(),
                ..item
            },
        ] {
            assert!(Selection::from_bytes(&serde_json::to_vec(&invalid).unwrap()).is_none());
        }
    }
}
