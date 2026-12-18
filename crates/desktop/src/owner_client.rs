//! User-initiated commands use the app's own signed resource. Never invoke a sync command.
use ring::digest::{SHA256, digest};
use serde_json::Value;
use std::{
    fs,
    io::Write,
    os::unix::fs::PermissionsExt,
    path::Path,
    process::{Command, Stdio},
};
use zeroize::Zeroizing;

fn runtime(binary: &Path) -> Option<Command> {
    let data = directories::ProjectDirs::from("org", "Synthesis Work", "Calendar Sync")?;
    let root = data.data_local_dir().join("paired-live");
    let config = root.join("local.json");
    let script = binary.parent()?.parent()?.join("Resources/owner_events.py");
    if root.canonicalize().ok()? != root
        || config.canonicalize().ok()? != config
        || script.canonicalize().ok()? != script
        || [&root, &config].iter().any(|p| {
            !p.metadata()
                .is_ok_and(|m| m.permissions().mode() & 0o077 == 0)
        })
        || config.metadata().ok()?.len() > 32768
        || fs::read(&script).ok()?.as_slice() != include_bytes!("../../../macos/owner_events.py")
    {
        return None;
    }
    let cfg: Value = serde_json::from_slice(&fs::read(config).ok()?).ok()?;
    let uv = Path::new(cfg["uv"].as_str()?);
    let python = Path::new(cfg["python"].as_str()?);
    if !uv.is_absolute()
        || uv.canonicalize().ok()? != uv
        || !python.is_absolute()
        || !python.is_file()
    {
        return None;
    }
    let sum = digest(&SHA256, &fs::read(uv).ok()?);
    let hash = sum
        .as_ref()
        .iter()
        .map(|v| format!("{v:02x}"))
        .collect::<String>();
    if cfg["uvHash"] != hash {
        return None;
    }
    let mut child = Command::new(uv);
    child
        .args(["tool", "run", "--offline", "--python"])
        .arg(python)
        .args(["--from", "workspace-mcp@2.1.0"]);
    match cfg["access"].as_str()? {
        "native" => {
            child.args(["--with", "keyring==25.6.0"]);
        }
        "workspace" => {}
        _ => return None,
    }
    child
        .args(["python", "-I", "-B"])
        .arg(script)
        .current_dir(root)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    Some(child)
}

pub(super) fn submit(binary: &Path, request: &str) -> Result<Value, String> {
    let uncertain = "No confirmation received. Refresh the calendar before trying again.";
    let mut command =
        runtime(binary).ok_or("The calendar editor has changed or is unavailable. Keep this draft, then reopen the updated app. No change was sent.")?;
    let mut child = command
        .spawn()
        .map_err(|_| "Could not start the event editor. No change was sent.")?;
    let sent = child
        .stdin
        .take()
        .ok_or(uncertain)?
        .write_all(request.as_bytes());
    let result = child.wait_with_output().map_err(|_| uncertain)?;
    if sent.is_err() || !result.status.success() {
        return Err(uncertain.into());
    }
    let output = Zeroizing::new(result.stdout);
    serde_json::from_slice(&output).map_err(|_| uncertain.into())
}
