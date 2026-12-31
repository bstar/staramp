//! Local owner administration and single-use HTTPS enrollment. A separate
//! connection in the host sees CLI revocations without a service restart.
use std::fs::OpenOptions;
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

use anyhow::{ensure, Context, Result};
use rusqlite::{params, Connection, OptionalExtension, Row, TransactionBehavior};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use uuid::Uuid;

#[derive(clap::Subcommand)]
pub enum Command {
    /// Replace any pending invitation. The new code expires in five minutes.
    Pair {
        /// Public device label.
        #[arg(long)]
        name: String,
        /// Comma-separated grants for this device.
        #[arg(long, value_delimiter = ',', required = true)]
        allow: Vec<Grant>,
        /// Write the single-use code to a new owner-only file.
        #[arg(long)]
        code_file: PathBuf,
    },
    /// Invalidate the outstanding invitation.
    Cancel,
    /// Show paired devices and grants without credentials.
    List,
    /// Remove a paired device by ID.
    Revoke { id: Uuid },
}

#[derive(Clone, Copy, PartialEq, Eq, clap::ValueEnum, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Grant {
    Library,
    Playback,
    RemoteControl,
}

pub struct Device {
    pub id: String,
    name: String,
    pub permissions: Vec<Grant>,
}

impl Device {
    fn read(row: &Row) -> rusqlite::Result<Self> {
        let grants: String = row.get(2)?;
        Ok(Self {
            id: row.get(0)?,
            name: row.get(1)?,
            permissions: serde_json::from_str(&grants).map_err(|e| {
                rusqlite::Error::FromSqlConversionFailure(
                    2,
                    rusqlite::types::Type::Text,
                    Box::new(e),
                )
            })?,
        })
    }

    pub fn allows(&self, grant: Grant) -> bool {
        self.permissions.contains(&grant)
    }

    pub fn session(&self, instance: &str) -> Option<String> {
        self.allows(Grant::Playback).then(|| {
            let hash = blake3::hash(format!("{instance}/{}", self.id).as_bytes());
            format!("s_{}", &hash.to_hex()[..32])
        })
    }

    pub fn listing(&self, instance: &str) -> Value {
        json!({"id": self.id, "name": self.name, "session_id": self.session(instance)})
    }
}

pub struct Registry(Connection);

fn secret() -> Result<String> {
    let mut bytes = [0; 32];
    getrandom::fill(&mut bytes).map_err(|_| anyhow::anyhow!("random source unavailable"))?;
    Ok(blake3::Hash::from_bytes(bytes).to_hex().to_string())
}

impl Registry {
    pub fn open() -> Result<Self> {
        crate::paths::init_private_dirs();
        Self::at(&crate::paths::data_dir()?.join("media-devices.sqlite"))
    }

    fn at(path: &Path) -> Result<Self> {
        OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW)
            .open(path)?;
        super::check_private(path)?;
        let db = Connection::open_with_flags(
            path,
            rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE | rusqlite::OpenFlags::SQLITE_OPEN_NOFOLLOW,
        )?;
        db.execute_batch(
            "CREATE TABLE IF NOT EXISTS invitation (
                slot INTEGER PRIMARY KEY CHECK(slot=1), digest BLOB NOT NULL,
                name TEXT NOT NULL, grants TEXT NOT NULL, created INTEGER NOT NULL
             );
             CREATE TABLE IF NOT EXISTS device (
                id TEXT PRIMARY KEY NOT NULL, digest BLOB UNIQUE NOT NULL,
                name TEXT NOT NULL, grants TEXT NOT NULL
             );",
        )?;
        Ok(Self(db))
    }

    fn invite(&mut self, name: &str, grants: &[Grant], path: &Path) -> Result<()> {
        ensure!(
            !name.is_empty()
                && name.chars().count() <= 48
                && name
                    .chars()
                    .all(|c| c.is_alphanumeric() || " -_'".contains(c)),
            "use a short device label with letters, numbers, spaces, apostrophes, - or _"
        );
        ensure!(!grants.is_empty(), "select at least one permission");
        let code = secret()?;
        let tx = self
            .0
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute(
            "INSERT OR REPLACE INTO invitation VALUES(1, ?1, ?2, ?3, unixepoch())",
            params![
                blake3::hash(code.as_bytes()).as_bytes(),
                name,
                serde_json::to_string(grants)?
            ],
        )?;
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(path)
            .context("create a fresh private pairing file")?;
        writeln!(file, "{code}")?;
        tx.commit()?;
        Ok(())
    }

    pub fn redeem(&mut self, code: &str) -> Result<Option<Value>> {
        let tx = self
            .0
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let device = tx
            .query_row(
                "DELETE FROM invitation WHERE digest=?1 AND unixepoch()-created BETWEEN 0 AND 299
             RETURNING ?2, name, grants",
                params![
                    blake3::hash(code.as_bytes()).as_bytes(),
                    Uuid::new_v4().to_string()
                ],
                Device::read,
            )
            .optional()?;
        let Some(device) = device else {
            return Ok(None);
        };
        // The dot cannot occur in a legacy --token-file credential.
        let token = format!("amp1.{}", secret()?);
        tx.execute(
            "INSERT INTO device VALUES(?1, ?2, ?3, ?4)",
            params![
                device.id,
                blake3::hash(token.as_bytes()).as_bytes(),
                device.name,
                serde_json::to_string(&device.permissions)?
            ],
        )?;
        tx.commit()?;
        Ok(Some(
            json!({"device_id": device.id, "permissions": device.permissions, "credential": token}),
        ))
    }

    pub fn authenticate(&self, digest: &blake3::Hash) -> Result<Option<Device>> {
        Ok(self
            .0
            .query_row(
                "SELECT id, name, grants FROM device WHERE digest=?1",
                [digest.as_bytes()],
                Device::read,
            )
            .optional()?)
    }

    pub fn list(&self) -> Result<Vec<Device>> {
        let mut query = self
            .0
            .prepare("SELECT id, name, grants FROM device ORDER BY id")?;
        let devices = query
            .query_map([], Device::read)?
            .collect::<rusqlite::Result<_>>()?;
        Ok(devices)
    }

    fn revoke(&self, id: Uuid) -> Result<()> {
        ensure!(
            self.0
                .execute("DELETE FROM device WHERE id=?1", [id.to_string()])?
                == 1,
            "unknown device"
        );
        Ok(())
    }
}

pub fn manage(command: Command) -> Result<()> {
    let mut registry = Registry::open()?;
    match command {
        Command::Pair {
            name,
            allow,
            code_file,
        } => {
            let mut grants = Vec::new();
            for grant in allow {
                if !grants.contains(&grant) {
                    grants.push(grant);
                }
            }
            registry.invite(name.trim(), &grants, &code_file)?;
        }
        Command::Cancel => {
            registry.0.execute("DELETE FROM invitation", [])?;
        }
        Command::List => {
            for device in registry.list()? {
                println!(
                    "{}",
                    json!({"id": device.id, "name": device.name, "permissions":device.permissions})
                );
            }
        }
        Command::Revoke { id } => registry.revoke(id)?,
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn private_storage_and_live_revocation() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("devices.sqlite");
        let invitation = dir.path().join("invite");
        let mut owner = Registry::at(&path)?;
        let mut server = Registry::at(&path)?;
        owner.invite("Speaker", &[Grant::Playback], &invitation)?;
        let code = std::fs::read_to_string(&invitation)?;
        let code = code.trim();
        let stored: Vec<u8> = server
            .0
            .query_row("SELECT digest FROM invitation", [], |r| r.get(0))?;
        assert!(stored == blake3::hash(code.as_bytes()).as_bytes());
        // A failed exclusive file creation cannot invalidate a pending code.
        assert!(owner
            .invite("Other", &[Grant::Library], &invitation)
            .is_err());
        let enrollment = server.redeem(code)?.unwrap();
        assert!(server.redeem(code)?.is_none());
        let token = enrollment["credential"].as_str().unwrap();
        let digest = blake3::hash(token.as_bytes());
        let stored: Vec<u8> = owner
            .0
            .query_row("SELECT digest FROM device", [], |r| r.get(0))?;
        assert!(stored == digest.as_bytes());
        assert!(server
            .authenticate(&blake3::hash(code.as_bytes()))?
            .is_none());
        let device = server.authenticate(&digest)?.unwrap();
        assert!(device.allows(Grant::Playback));
        assert!(!device.allows(Grant::Library));
        assert!(!device.allows(Grant::RemoteControl));
        owner.revoke(device.id.parse()?)?;
        assert!(server.authenticate(&digest)?.is_none());
        Ok(())
    }

    #[test]
    fn refuse_shared_database_or_symlink() -> Result<()> {
        use std::os::unix::fs::{symlink, PermissionsExt};
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("shared");
        std::fs::File::create(&path)?.set_permissions(std::fs::Permissions::from_mode(0o644))?;
        assert!(Registry::at(&path).is_err());
        let link = dir.path().join("link");
        symlink(&path, &link)?;
        assert!(Registry::at(&link).is_err());
        Ok(())
    }
}
