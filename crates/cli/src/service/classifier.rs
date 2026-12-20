use super::*;
use crate::ModelCommand;
use calendar_sync_core::{
    Category,
    model::{
        self, EXAMPLES, FILE, NAME,
        language::{AUTOMATIC, Selection},
    },
};
use fs2::FileExt;
use std::{
    fs::OpenOptions,
    io::{Read, Write},
    time::Instant,
};

/// Publish a checked copy with one rename. A failed verification or write
/// leaves the previous model intact, even on an interrupted update.
fn replace(dir: &Path, bytes: &[u8]) -> Result<()> {
    let path = dir.join(FILE);
    if let Ok(meta) = path.symlink_metadata() {
        ensure!(
            meta.is_file(),
            "Remove the unexpected link or folder at the model location"
        );
    }
    let stage = dir.join(format!(".{FILE}.{}.new", std::process::id()));
    let mut file = OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(&stage)?;
    let result = (|| -> Result<()> {
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        let staged = fs::read(&stage)?;
        ensure!(staged == bytes, "Could not read back the staged model");
        if !matches!(staged.as_slice(), b"paused" | b"removed")
            && Selection::from_bytes(&staged).is_none()
        {
            model::verify(&staged)?;
        }
        fs::rename(&stage, &path)?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(stage);
    }
    result
}

pub(crate) fn model(dir: Option<&Path>, command: ModelCommand) -> Result<Value> {
    if matches!(command, ModelCommand::ExternalInference) {
        return model::language::external_inference();
    }
    if matches!(command, ModelCommand::Infer) {
        let mut title = String::new();
        std::io::stdin().take(513).read_to_string(&mut title)?;
        return Ok(serde_json::to_value(model::infer(&title)?)?);
    }
    let dir = match dir {
        Some(value) => value.to_path_buf(),
        None => calendar_sync_providers::profile_dirs()
            .context("Could not find the calendar profile")?
            .data_local_dir()
            .to_path_buf(),
    };
    if matches!(command, ModelCommand::LocalInference) {
        return managed::serve(&dir);
    }
    if matches!(command, ModelCommand::Fetch) {
        return managed::fetch(&dir);
    }
    if matches!(command, ModelCommand::ClearDownload) {
        ensure!(
            !Selection::saved(&dir).is_some_and(|s| s.name == model::language::BUNDLED),
            "Choose Calendar Lite or remove the active model before clearing downloaded files"
        );
        managed::clear(&dir)?;
        return Ok(managed::status(&dir));
    }
    model::Model::profile(&dir)?;
    let mut report = run_model(&dir, command, model::isolated)?;
    report["pack"] = managed::status(&dir);
    Ok(report)
}

fn run_model(
    dir: &Path,
    command: ModelCommand,
    test: impl FnOnce(&str) -> Result<Category>,
) -> Result<Value> {
    let start = Instant::now();
    let current = model::state(dir);
    let old = Selection::saved(dir);
    let mut provider = old.clone().or_else(|| Selection::default_for(current));
    // Serialize activation with removal without holding the scheduled sync lock
    // while loading weights or running inference.
    let _model_lock = if matches!(&command, ModelCommand::Setup{model} if model == model::language::BUNDLED)
        || (matches!(&command, ModelCommand::Resume)
            && provider
                .as_ref()
                .is_some_and(|p| p.name == model::language::BUNDLED))
    {
        Some(managed::lock(dir)?)
    } else {
        None
    };
    let action = match command {
        ModelCommand::Setup { model } if model != NAME => {
            let chosen = Selection::choose(&model)?;
            provider = Some(chosen.clone());
            Some(serde_json::to_vec(&chosen)?)
        }
        ModelCommand::Setup { .. } => {
            provider = None;
            Some(EXAMPLES.to_vec())
        }
        ModelCommand::Pause | ModelCommand::Resume => {
            let paused = matches!(command, ModelCommand::Pause);
            if let Some(choice) = &mut provider {
                choice.paused = paused;
                Some(serde_json::to_vec(choice)?)
            } else if paused {
                Some(b"paused".to_vec())
            } else {
                Some(EXAMPLES.to_vec())
            }
        }
        ModelCommand::Remove => {
            provider = None;
            Some(b"removed".to_vec())
        }
        ModelCommand::Status => None,
        ModelCommand::Infer
        | ModelCommand::ExternalInference
        | ModelCommand::Fetch
        | ModelCommand::ClearDownload
        | ModelCommand::LocalInference => unreachable!(),
    };
    // Run the invented check before taking the lock. A slow model cannot
    // block the worker. Passive status never talks to an external model.
    let automatic = provider.as_ref().is_some_and(|p| p.name == AUTOMATIC);
    let active = provider.as_ref().filter(|choice| !choice.paused);
    if let Some(choice) = active
        && !automatic
        && action.is_some()
    {
        ensure!(
            matches!(choice.classify("Deep work"), Ok(Category::Focus)),
            "Language model unavailable or the example was uncertain. The previous setting is unchanged. Check device support or choose Calendar Lite."
        );
    }
    let needs_test = (automatic && active.is_some())
        || action
            .as_deref()
            .map_or(matches!(current, "bundled" | "installed"), |bytes| {
                bytes == EXAMPLES
            });
    let passed = needs_test
        && model::verify(EXAMPLES).is_ok()
        && matches!(test("Deep work"), Ok(Category::Focus));
    let lock = if action.is_some() {
        fs::create_dir_all(dir)?;
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(dir.join("sync.lock"))?;
        FileExt::try_lock_exclusive(&file)
            .context("A check is in progress. Try again when it finishes.")?;
        Some(file)
    } else {
        None
    };
    if let Some(bytes) = action.as_deref() {
        ensure!(
            Selection::saved(dir) == old && current == model::state(dir),
            "The selected model changed. Review settings again."
        );
        ensure!(
            !needs_test || passed,
            "The example failed. The previous local model is unchanged."
        );
        if bytes == EXAMPLES {
            ensure!(
                fs2::available_space(dir)? >= EXAMPLES.len() as u64,
                "Free space for the local model and try again"
            );
        }
        replace(dir, bytes)?;
    }
    let state = model::state(dir);
    drop(lock);
    if automatic {
        return Ok(
            json!({"model":AUTOMATIC, "state":state, "inference":"local",
            "selected":true, "preferred":model::language::SYSTEM, "fallback":NAME,
            "available":passed, "signed":model::verify(EXAMPLES).is_ok(), "download":0,
            "fallback_example_passed":passed, "elapsed_ms":start.elapsed().as_millis()}),
        );
    }
    if let Some(choice) = &provider {
        return Ok(
            json!({"model":choice.name,"state":state,"inference":"local","selected":true,
            "example_passed":active.is_some() && action.is_some(),
            "elapsed_ms":start.elapsed().as_millis()}),
        );
    }
    let available = passed && matches!(state, "bundled" | "installed");
    Ok(
        json!({"available":available,"model":NAME,"state":state,"signed":model::verify(EXAMPLES).is_ok(),
        "license":"Apache-2.0","bytes":EXAMPLES.len(),"download":0,"example_passed":passed,
        "elapsed_ms":start.elapsed().as_millis(),"inference":"local","supported":[NAME]}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(target_os = "macos")]
    #[test]
    fn automatic_respects_lite_apple_pause_removal_and_custom_models() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let run = |action| run_model(dir.path(), action, model::infer);
        let status = run(ModelCommand::Status)?;
        assert_eq!(status["model"], AUTOMATIC);
        assert_eq!(status["preferred"], model::language::SYSTEM);
        assert_eq!(status["fallback"], NAME);
        assert!(!dir.path().join(FILE).exists());
        assert_eq!(
            run(ModelCommand::Setup { model: NAME.into() })?["model"],
            NAME
        );
        assert_eq!(run(ModelCommand::Status)?["model"], NAME);
        assert_eq!(
            run(ModelCommand::Setup {
                model: AUTOMATIC.into()
            })?["model"],
            AUTOMATIC
        );
        assert_eq!(run(ModelCommand::Pause)?["state"], "paused");
        assert_eq!(run(ModelCommand::Resume)?["model"], AUTOMATIC);
        assert_eq!(run(ModelCommand::Remove)?["available"], false);
        assert_eq!(run(ModelCommand::Status)?["state"], "removed");
        for name in [model::language::SYSTEM, "gpt-oss:20b", "gpt-oss:120b"] {
            let item = Selection {
                name: name.into(),
                digest: if name == model::language::SYSTEM {
                    "system-managed".into()
                } else {
                    "b".repeat(64)
                },
                paused: false,
            };
            replace(dir.path(), &serde_json::to_vec(&item)?)?;
            assert_eq!(run(ModelCommand::Status)?["model"], name);
        }
        Ok(())
    }
    #[test]
    fn passive_status_and_pausing_never_call_a_language_model() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let item = Selection {
            name: "qwen2.5:1.5b".into(),
            digest: "a".repeat(64),
            paused: false,
        };
        replace(dir.path(), &serde_json::to_vec(&item)?)?;
        let check = |action| {
            run_model(dir.path(), action, |_| {
                panic!("No inference during status or pause")
            })
        };
        assert_eq!(check(ModelCommand::Status)?["state"], "selected");
        assert_eq!(check(ModelCommand::Pause)?["state"], "paused");
        assert!(Selection::saved(dir.path()).unwrap().paused);
        assert_eq!(check(ModelCommand::Remove)?["state"], "removed");
        Ok(())
    }
    #[test]
    fn model_lifecycle_is_local_and_failed_updates_leave_the_prior_version() -> Result<()> {
        use ModelCommand::*;
        let root = tempfile::tempdir()?;
        let dir = root.path().join("test");
        let run = |action| run_model(&dir, action, model::infer);
        assert_eq!(run(Status)?["state"], "bundled");
        assert!(!dir.exists());
        assert_eq!(run(Pause)?["available"], false);
        assert_eq!(run(Resume)?["available"], true);
        assert!(replace(&dir, b"damaged").is_err());
        assert!(run_model(&dir, Resume, |_| Ok(Category::Unknown)).is_err());
        let resumed = run(Status)?;
        if cfg!(target_os = "macos") {
            assert_eq!(resumed["model"], AUTOMATIC);
            assert_eq!(resumed["state"], "selected");
        } else {
            assert_eq!(resumed["state"], "installed");
        }
        fs::write(dir.join(FILE), b"corrupt")?;
        assert_eq!(run(Status)?["state"], "damaged");
        assert_eq!(run(Setup { model: NAME.into() })?["available"], true);
        assert_eq!(run(Remove)?["state"], "removed");
        assert_eq!(run(Status)?["available"], false);
        assert!(!dir.join("state.sqlite").exists());
        Ok(())
    }
}
