//! One isolated, short-lived inference process per preview thread. Its only
//! input from an event is the title. The child has no inherited environment.
use crate::Category;
use anyhow::{Context, Result, ensure};
use std::{
    cell::RefCell,
    io::{BufRead, BufReader, Read, Write},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::mpsc::{Receiver, sync_channel},
    time::Duration,
};

struct Session {
    child: Child,
    replies: Receiver<Category>,
    root: PathBuf,
}
impl Drop for Session {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}
impl Session {
    fn start(root: &Path) -> Result<Self> {
        let mut cmd = Command::new(std::env::current_exe()?);
        cmd.env_clear()
            .env("RAYON_NUM_THREADS", "4")
            .env("CANDLE_NUM_THREADS", "4")
            .args(["--json", "--data-dir"])
            .arg(root)
            .args(["model", "local-inference"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(0x08000000);
            if let Some(root) = std::env::var_os("SystemRoot") {
                cmd.env("SystemRoot", root);
            }
        }
        let mut child = cmd.spawn()?;
        let stdout = child.stdout.take().context("Missing local model channel")?;
        let (tx, replies) = sync_channel(1);
        std::thread::spawn(move || {
            let mut reader = BufReader::new(stdout);
            loop {
                let mut line = Vec::new();
                if !matches!(
                    reader.by_ref().take(65).read_until(b'\n', &mut line),
                    Ok(1..=64)
                ) {
                    break;
                }
                let Ok(value) = serde_json::from_slice::<Category>(&line) else {
                    break;
                };
                if tx.send(value).is_err() {
                    break;
                }
            }
        });
        Ok(Self {
            child,
            replies,
            root: root.to_owned(),
        })
    }
    fn classify(&mut self, title: &str) -> Result<Category> {
        let pipe = self.child.stdin.as_mut().context("Local model stopped")?;
        serde_json::to_writer(&mut *pipe, title)?;
        pipe.write_all(b"\n")?;
        pipe.flush()?;
        Ok(self.replies.recv_timeout(Duration::from_secs(18))?)
    }
}
thread_local! { static SESSION:RefCell<Option<Session>>=const {RefCell::new(None)}; }
pub(super) fn classify(root: &Path, title: &str) -> Result<Category> {
    ensure!(
        title.len() <= 512 && !title.chars().any(char::is_control),
        "Unsupported title"
    );
    SESSION.with(|session| {
        let mut state = session.borrow_mut();
        if state.as_ref().is_none_or(|s| s.root != root) {
            *state = Some(Session::start(root)?);
        }
        let result = state
            .as_mut()
            .context("Local model unavailable")?
            .classify(title);
        if result.is_err() {
            *state = None;
        }
        result
    })
}
