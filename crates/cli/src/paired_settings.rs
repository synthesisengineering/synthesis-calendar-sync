//! Front end to the paired worker. Use the same pinned software as the timer.
//! Account inputs go through a private pipe, never process arguments.
use anyhow::{Context, Result, ensure};
use ring::digest::{SHA256, digest};
use serde_json::{Value, json};
use std::{
    fs,
    io::{Read, Write},
    path::Path,
    process::{Command, Stdio},
};

fn verify(path: &Path, expected: &Value) -> Result<()> {
    ensure!(
        path.is_absolute() && path.canonicalize()? == path && path.is_file(),
        "Invalid helper"
    );
    let sum = digest(&SHA256, &fs::read(path)?);
    let hex = sum
        .as_ref()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect::<String>();
    ensure!(
        expected.as_str() == Some(hex.as_str()),
        "The paired software has changed. Verify the installation."
    );
    Ok(())
}

pub fn run(dir: &Path, action: &str) -> Result<Value> {
    let input = if matches!(action, "show" | "review" | "preview-batch") {
        json!({})
    } else {
        let mut data = vec![];
        std::io::stdin()
            .lock()
            .take(120001)
            .read_to_end(&mut data)?;
        ensure!(data.len() <= 120000, "Settings too large");
        serde_json::from_slice(&data)
            .ok()
            .context("Pass a settings object on standard input")?
    };
    invoke(dir, action, input)
}

pub(crate) fn invoke(dir: &Path, action: &str, mut input: Value) -> Result<Value> {
    let root = dir.join("paired-live");
    ensure!(
        root.canonicalize()? == root,
        "Use the local paired installation"
    );
    let cfg =
        super::local_workers::read_json(&root, "local.json").context("Missing paired settings")?;
    let hashes = super::local_workers::read_json(&root, "hashes.json")
        .context("Missing installation record")?;
    let uv = Path::new(cfg["uv"].as_str().context("Missing runtime")?);
    verify(uv, &cfg["uvHash"])?;
    ensure!(
        hashes["modules"] == cfg["modules"],
        "Module records disagree"
    );
    for name in [
        "paired.py",
        "paired_settings.py",
        "paired_guard.py",
        "paired_login.py",
        "google_mesh.py",
        "google_source.py",
        "google_direction.py",
    ] {
        verify(&root.join(name), &hashes["modules"][name])?;
    }
    let py = Path::new(cfg["python"].as_str().context("Missing interpreter")?);
    ensure!(
        py.is_absolute() && py.is_file(),
        "Missing paired interpreter"
    );
    ensure!(
        input.is_object() && input.get("action").is_none(),
        "Unexpected settings input"
    );
    input["action"] = json!(action);
    let mut command = Command::new(uv);
    command
        .args(["tool", "run", "--offline", "--python"])
        .arg(py)
        .args(["--from", "workspace-mcp@2.1.0"]);
    if cfg["access"] == "native" {
        command.args(["--with", "keyring==25.6.0"]);
    }
    let mut child = command
        .args(["python", "-E", "-s", "-B"])
        .arg(root.join("paired.py"))
        .arg("settings")
        .current_dir(&root)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    child
        .stdin
        .take()
        .context("Private settings input")?
        .write_all(&serde_json::to_vec(&input)?)?;
    let response = child.wait_with_output()?;
    let value: Value = serde_json::from_slice(&response.stdout)
        .ok()
        .context("The paired worker did not return a settings report")?;
    ensure!(
        response.status.success(),
        "{}",
        value["error"]
            .as_str()
            .unwrap_or("Could not verify paired settings")
    );
    Ok(value)
}
