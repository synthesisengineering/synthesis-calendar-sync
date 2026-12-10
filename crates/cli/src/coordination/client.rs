use super::{Envelope, Request, authority, google};
use crate::store::Store;
use anyhow::{Context, Result, anyhow, bail, ensure};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    fs,
    io::{Read, Write},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};

pub(super) fn private_file(path: &Path) -> Result<()> {
    let mut options = fs::OpenOptions::new();
    options.create_new(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    match options.open(path) {
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(e) => return Err(e.into()),
    }
    let meta = fs::symlink_metadata(path)?;
    ensure!(
        meta.is_file(),
        "Coordination storage must be a regular file"
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        ensure!(
            meta.permissions().mode() & 0o077 == 0,
            "Coordination storage must be private to your user"
        );
    }
    Ok(())
}
pub(super) fn database(dir: &Path) -> Result<Connection> {
    let path = dir.join("device-coordination.sqlite");
    private_file(&path)?;
    let db = Connection::open(path)?;
    db.busy_timeout(Duration::from_secs(5))?;
    db.execute_batch("PRAGMA synchronous=FULL; CREATE TABLE IF NOT EXISTS local_profile(id INTEGER PRIMARY KEY CHECK(id=1), settings TEXT NOT NULL, seen TEXT);
    CREATE TABLE IF NOT EXISTS unsent_google(document TEXT NOT NULL,operation TEXT PRIMARY KEY,key TEXT NOT NULL,token TEXT NOT NULL,generation INTEGER NOT NULL);")?;
    Ok(db)
}
#[derive(Clone, Serialize, Deserialize, PartialEq)]
enum Transport {
    Local(PathBuf),
    Ssh(String),
    Google(google::Binding),
}
#[derive(Clone, Serialize, Deserialize)]
pub(super) struct Client {
    pub device: String,
    secret: String,
    transport: Transport,
    #[serde(skip)]
    pub seen: Option<String>,
    #[serde(skip)]
    dir: PathBuf,
}
impl Client {
    #[cfg(test)]
    pub fn for_test(path: &Path) -> Result<Self> {
        Ok(Self {
            device: "home".into(),
            secret: authority::nonce()?,
            transport: Transport::Local(path.to_path_buf()),
            seen: None,
            dir: PathBuf::new(),
        })
    }
    pub fn attach(
        store: &Store,
        device: String,
        local: Option<PathBuf>,
        ssh: Option<String>,
        seconds: u32,
    ) -> Result<Value> {
        authority::name(&device)?;
        let transport = match (local, ssh) {
            (Some(path), None) => {
                ensure!(
                    path.is_absolute(),
                    "Choose an absolute independent authority directory"
                );
                fs::create_dir_all(&path)?;
                let path = path.canonicalize()?;
                ensure!(
                    path != store.dir.canonicalize()?,
                    "Use an authority directory separate from the device's data"
                );
                Transport::Local(path)
            }
            (None, Some(host)) => {
                ensure!(
                    host.len() <= 253
                        && !host.is_empty()
                        && !host.starts_with('-')
                        && host
                            .bytes()
                            .all(|b| b.is_ascii_alphanumeric() || b"_.-@".contains(&b)),
                    "Choose a trusted OpenSSH host alias, optionally user@host"
                );
                Transport::Ssh(host)
            }
            _ => bail!("Choose one authority transport"),
        };
        // Persist the identity first so an interrupted registration can be retried with the same secret.
        let db = database(&store.dir)?;
        let tx = db.unchecked_transaction()?;
        let proposed = Self {
            device: device.clone(),
            secret: authority::nonce()?,
            transport: transport.clone(),
            seen: None,
            dir: store.dir.clone(),
        };
        tx.execute(
            "INSERT OR IGNORE INTO local_profile(id,settings) VALUES(1,?1)",
            [serde_json::to_string(&proposed)?],
        )?;
        let text: String =
            tx.query_row("SELECT settings FROM local_profile WHERE id=1", [], |r| {
                r.get(0)
            })?;
        let mut c: Self = serde_json::from_str(&text)?;
        c.dir = store.dir.clone();
        ensure!(
            c.transport == transport && c.device == device,
            "This profile already has a different device or authority"
        );
        tx.commit()?;
        c.call(Request::Register { seconds })
    }
    pub fn load(store: &Store) -> Result<Option<Self>> {
        if !store.dir.join("device-coordination.sqlite").try_exists()? {
            return Ok(None);
        }
        let db = database(&store.dir)?;
        let row: Option<(String, Option<String>)> = db
            .query_row(
                "SELECT settings,seen FROM local_profile WHERE id=1",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        row.map(|(text, seen)| {
            let mut client: Self = serde_json::from_str(&text)?;
            client.seen = seen;
            client.dir = store.dir.clone();
            Ok(client)
        })
        .transpose()
    }
    pub fn google_candidate(
        store: &Store,
        device: &str,
        secret: &str,
        binding: google::Binding,
    ) -> Self {
        Self {
            device: device.to_owned(),
            secret: secret.to_owned(),
            transport: Transport::Google(binding),
            dir: store.dir.clone(),
            seen: None,
        }
    }
    pub fn install(&self) -> Result<()> {
        let db = database(&self.dir)?;
        let saved = serde_json::to_string(self)?;
        db.execute(
            "INSERT OR IGNORE INTO local_profile(id,settings) VALUES(1,?1)",
            [&saved],
        )?;
        let actual: String =
            db.query_row("SELECT settings FROM local_profile WHERE id=1", [], |r| {
                r.get(0)
            })?;
        ensure!(
            actual == saved,
            "This profile is already attached to another device or authority"
        );
        Ok(())
    }
    pub fn binding(&self) -> Option<&google::Binding> {
        match &self.transport {
            Transport::Google(b) => Some(b),
            _ => None,
        }
    }
    #[cfg(any(
        feature = "google-coordination-pilot",
        feature = "disposable-providers"
    ))]
    pub fn verify_google_retirement(&self, store: &Store, group: &str, device: &str) -> Result<()> {
        let binding = self
            .binding()
            .context("The pilot requires an enrolled Google coordination profile")?;
        ensure!(
            self.device == device
                && binding.group_fingerprint() == group
                && binding.matches_profile(store)?,
            "The completed pilot belongs to a different Google group, device or vault."
        );
        let matches: bool = store.db().query_row(
            "SELECT EXISTS(SELECT 1 FROM settings WHERE key='google_coord_identity' AND value=?1)",
            [&self.secret],
            |r| r.get(0),
        )?;
        ensure!(
            matches,
            "The completed pilot differs from the locally registered device identity."
        );
        let pending: bool = database(&store.dir)?.query_row(
            "SELECT EXISTS(SELECT 1 FROM unsent_google)",
            [],
            |r| r.get(0),
        )?;
        ensure!(
            !pending,
            "Settle outstanding Google dispatches before verifying pilot retirement."
        );
        Ok(())
    }
    pub fn transport(&self) -> &'static str {
        match self.transport {
            Transport::Local(_) => "local",
            Transport::Ssh(_) => "ssh",
            Transport::Google(_) => "google",
        }
    }
    pub fn status(&self) -> Result<Value> {
        let mut result = self.call(Request::Status)?;
        result["transport"] = Value::from(self.transport());
        result["can_pair"] =
            Value::from(self.binding().is_some() && result["can_configure"] == true);
        result["google_signed_in"] = Value::from(self.binding().is_some());
        Ok(result)
    }
    pub fn google_register(&self, seconds: u32) -> Result<Value> {
        google::call(
            &self.dir,
            self.binding().context("Expected Google coordination")?,
            Envelope {
                device: self.device.clone(),
                secret: self.secret.clone(),
                request: Request::Register { seconds },
            },
        )
    }
    pub fn remember_policy(&self, store: &Store, policy: Option<&str>) -> Result<()> {
        database(&store.dir)?.execute(
            "UPDATE local_profile SET seen=?1 WHERE id=1",
            params![policy],
        )?;
        Ok(())
    }
    pub fn call(&self, request: Request) -> Result<Value> {
        let envelope = Envelope {
            device: self.device.clone(),
            secret: self.secret.clone(),
            request,
        };
        #[cfg(test)]
        if let Transport::Local(path) = &self.transport {
            return authority::handle(path, envelope);
        }
        let mut cmd = match &self.transport {
            Transport::Google(binding) => return google::call(&self.dir, binding, envelope),
            Transport::Local(path) => {
                let mut c = Command::new(std::env::current_exe()?);
                c.arg("--json")
                    .arg("--data-dir")
                    .arg(path)
                    .args(["coordination", "serve"]);
                c
            }
            Transport::Ssh(host) => {
                let mut c = Command::new("ssh");
                c.args([
                    "-T",
                    "-o",
                    "BatchMode=yes",
                    "-o",
                    "StrictHostKeyChecking=yes",
                    "-o",
                    "ConnectTimeout=7",
                    "-o",
                    "ServerAliveInterval=5",
                    "-o",
                    "ServerAliveCountMax=2",
                    "--",
                    host,
                    "synthesis-calendar-sync --json coordination serve",
                ]);
                c
            }
        };
        let mut child = cmd
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .context("Could not start the independent authority connection")?;
        let mut input = child.stdin.take().context("Missing authority input")?;
        let written = serde_json::to_writer(&mut input, &envelope)
            .and_then(|_| input.flush().map_err(serde_json::Error::io));
        drop(input);
        let out = child.stdout.take().context("Missing authority output")?;
        let reader = thread::spawn(move || {
            let mut bytes = Vec::new();
            out.take(8_388_609).read_to_end(&mut bytes).map(|_| bytes)
        });
        let until = Instant::now() + Duration::from_secs(25);
        let status = loop {
            if let Some(status) = child.try_wait()? {
                break status;
            }
            if Instant::now() >= until {
                let _ = child.kill();
                let _ = child.wait();
                bail!(
                    "The authority did not answer before the deadline. Provider writes are blocked."
                )
            }
            thread::sleep(Duration::from_millis(10));
        };
        ensure!(
            status.success(),
            "The independent authority could not be reached. Check its installed CLI and trusted SSH identity."
        );
        written?;
        let bytes = reader
            .join()
            .map_err(|_| anyhow!("Authority reader stopped"))??;
        ensure!(
            bytes.len() <= 8_388_608,
            "Authority reply exceeds its limit"
        );
        let mut result: Value =
            serde_json::from_slice(&bytes).context("Invalid authority response")?;
        ensure!(
            result["ok"] == true,
            "{}",
            result["error"]
                .as_str()
                .unwrap_or("Authority declined the request")
        );
        Ok(result["data"].take())
    }
}
