//! One listener per library, including an explicitly started "serve" process.
//! The kernel lease dies with its owner. The registry holds the durable opt-in
//! and a generation so an old worker cannot publish over disable or retry.
use std::fs::{File, TryLockError};
use std::os::unix::fs::OpenOptionsExt;
use std::process::{Command, Stdio};

use crossbeam_channel::{Receiver, Sender, TryRecvError};
use rusqlite::{params, OptionalExtension, TransactionBehavior};

use super::{devices::Registry, *};

pub struct Status {
    pub enabled: bool,
    pub stopping: bool,
    pub headless: bool,
    pub address: Option<SocketAddr>,
    pub error: Option<String>,
    pub generation: i64,
}

fn lease() -> Result<Option<File>> {
    let file = File::options()
        .create(true)
        .append(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(crate::paths::data_dir()?.join("media-host.lock"))?;
    match file.try_lock() {
        Ok(()) => Ok(Some(file)),
        Err(TryLockError::WouldBlock) => Ok(None),
        Err(e) => Err(e.into()),
    }
}

impl Registry {
    pub fn status(&self) -> Result<Status> {
        let mut status = self.0.query_row(
            "SELECT enabled,headless,address,error,generation FROM hosting WHERE slot=1",
            [],
            |row| {
                Ok(Status {
                    enabled: row.get(0)?,
                    stopping: false,
                    headless: row.get(1)?,
                    address: row
                        .get::<_, Option<String>>(2)?
                        .and_then(|a| a.parse().ok()),
                    error: row.get(3)?,
                    generation: row.get(4)?,
                })
            },
        )?;
        // Never display a cached endpoint from a previous process.
        if lease()?.is_some() {
            status.address = None;
            status.headless = false;
        } else if !status.enabled && !status.headless && status.address.is_none() {
            status.stopping = true;
        }
        Ok(status)
    }

    pub fn set_hosting(&mut self, generation: i64, enabled: bool) -> Result<()> {
        let tx = self
            .0
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        ensure!(
            tx.execute(
                "UPDATE hosting SET enabled=?1,generation=generation+1,address=NULL,
             headless=0,error=NULL WHERE generation=?2",
                params![enabled, generation],
            )? == 1,
            "Hosting changed. Refresh and try again."
        );
        if !enabled {
            tx.execute("DELETE FROM invitation", [])?;
        }
        tx.commit()?;
        Ok(())
    }
}

pub(super) struct Owner<'a> {
    db: &'a Registry,
    generation: i64,
    desktop: Option<&'a Receiver<()>>,
    _lease: File,
}

impl Owner<'_> {
    pub fn ready(&self, addr: SocketAddr) -> Result<()> {
        ensure!(
            self.db.0.execute(
                "UPDATE hosting SET address=?1 WHERE generation=?2",
                params![addr.to_string(), self.generation],
            )? == 1,
            "hosting cancelled"
        );
        if self.desktop.is_none() {
            println!("https://{addr}");
        }
        Ok(())
    }

    pub fn running(&self) -> Result<bool> {
        if self
            .desktop
            .is_some_and(|rx| rx.try_recv() == Err(TryRecvError::Disconnected))
        {
            return Ok(false);
        }
        Ok(self
            .db
            .0
            .query_row("SELECT generation FROM hosting", [], |row| {
                row.get::<_, i64>(0)
            })?
            == self.generation)
    }
}

pub fn headless(options: Options) -> Result<()> {
    let db = Registry::open()?;
    let lock = lease()?.context("media server already running for this library")?;
    let generation = db.0.query_row(
        "UPDATE hosting SET generation=generation+1,headless=1,address=NULL,error=NULL
         RETURNING generation",
        [],
        |row| row.get(0),
    )?;
    let owner = Owner {
        db: &db,
        generation,
        desktop: None,
        _lease: lock,
    };
    run(options, &owner)
}

/// The worker does no catalog or TLS work while hosting is off. A mirror
/// can take over if the first desktop exits. No playback lease is involved.
pub fn watch() -> Result<Sender<()>> {
    let (tx, rx) = crossbeam_channel::bounded(1);
    std::thread::Builder::new()
        .name("media-host".into())
        .spawn(move || {
            let mut registry = None;
            loop {
                if registry.is_none()
                    && crate::paths::data_dir()
                        .is_ok_and(|dir| dir.join("media-devices.sqlite").exists())
                {
                    registry = Registry::open().ok();
                }
                if let Some(db) = &registry {
                    if supervise(db, &rx).is_err() {
                        registry = None;
                    }
                }
                if rx.recv_timeout(Duration::from_millis(500))
                    != Err(crossbeam_channel::RecvTimeoutError::Timeout)
                {
                    break;
                }
            }
        })?;
    Ok(tx)
}

fn supervise(db: &Registry, rx: &Receiver<()>) -> Result<()> {
    if !db
        .0
        .prepare_cached("SELECT 1 FROM hosting WHERE enabled AND error IS NULL")?
        .exists([])?
    {
        return Ok(());
    }
    let Some(lock) = lease()? else { return Ok(()) };
    let Some(generation) =
        db.0.query_row(
            "UPDATE hosting SET generation=generation+1,headless=0,address=NULL
         WHERE enabled AND error IS NULL RETURNING generation",
            [],
            |row| row.get(0),
        )
        .optional()?
    else {
        return Ok(());
    };
    let owner = Owner {
        db,
        generation,
        desktop: Some(rx),
        _lease: lock,
    };
    if let Err(error) = options().and_then(|options| run(options, &owner)) {
        // Show only our fixed remediation text, never a parser's input,
        // credentials, file contents, paths or the underlying error chain.
        let message = if error
            .downcast_ref::<std::io::Error>()
            .is_some_and(|e| e.kind() == std::io::ErrorKind::AddrInUse)
        {
            "Port busy. Free it or edit media_server.bind"
        } else {
            error
                .downcast_ref::<&'static str>()
                .copied()
                .unwrap_or("Check media files and permissions")
        };
        db.0.execute(
            "UPDATE hosting SET error=?1,address=NULL WHERE generation=?2",
            params![message, generation],
        )?;
    }
    Ok(())
}

fn options() -> Result<Options> {
    let cfg = crate::config::Config::load()
        .context("Check config.toml syntax")?
        .media_server;
    let bind: SocketAddr = cfg
        .bind
        .as_deref()
        .unwrap_or("127.0.0.1:8765")
        .parse()
        .context("Set media_server.bind to private IP:port")?;
    ensure!(private(bind.ip()), "Use a loopback or private IP");
    let (cert, key) = match (cfg.cert, cfg.key) {
        (Some(cert), Some(key)) => (cert, key),
        (None, None) => identity(bind.ip()).context("Install OpenSSL or set TLS cert and key")?,
        _ => return Err(anyhow::Error::msg("Set both media_server.cert and key")),
    };
    Ok(Options {
        bind,
        cert,
        key,
        token_file: None,
    })
}

// Keep the same certificate across restarts. Publish the pair together and
// never overwrite an existing identity when either file is damaged.
fn identity(ip: IpAddr) -> Result<(PathBuf, PathBuf)> {
    let base = crate::paths::data_dir()?;
    let dir = base.join(format!("media-tls-{ip}"));
    if !dir.try_exists()? {
        let tmp = tempfile::Builder::new()
            .prefix(".media-tls-")
            .tempdir_in(base)?;
        let result = Command::new(option_env!("STARAMP_OPENSSL").unwrap_or("openssl"))
            .current_dir(tmp.path())
            .args([
                "req",
                "-x509",
                "-newkey",
                "ec",
                "-pkeyopt",
                "ec_paramgen_curve:prime256v1",
                "-nodes",
                "-days",
                "365",
                "-subj",
                "/CN=starAMP",
                "-addext",
                &format!("subjectAltName=IP:{ip}"),
                "-addext",
                "basicConstraints=critical,CA:FALSE",
                "-keyout",
                "host.key",
                "-out",
                "host.pem",
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()?;
        ensure!(result.success(), "TLS setup failed");
        check_private(&tmp.path().join("host.key"))?;
        std::fs::rename(tmp.path(), &dir)?;
    }
    Ok((dir.join("host.pem"), dir.join("host.key")))
}
