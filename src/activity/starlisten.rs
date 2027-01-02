//! Verify access and persist newly qualified owner plays before delivery.
//! Keep the verified origin, account and device together with the token.
pub(super) mod wire;
use anyhow::{ensure, Result};
use rusqlite::{params, Connection, OpenFlags};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::{Provider, QueueItem, Store};

// Local snapshot, never a request body. Keep routing separate from tags.
// A play earned without verified credentials has no automatic destination.
pub(super) const SCHEMA: &str = "
    CREATE TABLE IF NOT EXISTS starlisten_event (
        history_id INTEGER PRIMARY KEY REFERENCES play_history(id) ON DELETE CASCADE,
        event_id TEXT NOT NULL UNIQUE,
        server TEXT, owner_id TEXT, device_id TEXT,
        started_at INTEGER NOT NULL,
        artist TEXT NOT NULL, title TEXT NOT NULL, album TEXT,
        duration_ms INTEGER NOT NULL CHECK(duration_ms > 30000),
        recording_mbid TEXT, release_mbid TEXT, artist_mbid TEXT,
        source TEXT NOT NULL DEFAULT 'staramp',
        CHECK ((server IS NULL AND owner_id IS NULL AND device_id IS NULL)
            OR (server IS NOT NULL AND owner_id IS NOT NULL AND device_id IS NOT NULL))
    );";

#[derive(Default)]
pub(super) enum Qualification {
    #[default]
    Waiting,
    Pending(Box<Event>),
    Done,
}

impl Qualification {
    // Called only after the network threshold. Decide once, even if the
    // switch changes while this attempt is still playing or paused.
    pub(super) fn qualify(
        &mut self,
        store: &Store,
        id: i64,
        item: &QueueItem,
        duration_ms: i64,
        enabled: bool,
    ) {
        if !enabled {
            *self = Self::Done;
            return;
        }
        if matches!(self, Self::Waiting) {
            let credentials = super::Credentials::load().unwrap_or_default();
            *self = Self::Pending(Box::new(Event::new(
                &credentials.starlisten,
                duration_ms,
                MusicBrainz::lookup(store, item),
            )));
        }
        if let Self::Pending(event) = self {
            match event.queue(&store.conn, id) {
                Ok(()) => *self = Self::Done,
                Err(_) => tracing::warn!("cannot persist str/LISTEN event"),
            }
        }
    }
}

#[derive(Default)]
struct MusicBrainz {
    recording: Option<String>,
    release: Option<String>,
    artist: Option<String>,
}

impl MusicBrainz {
    fn lookup(store: &Store, item: &QueueItem) -> Self {
        // The playback index may be remote, missing or mid-rebuild.
        let Some(path) = &store.index else {
            return Self::default();
        };
        let Ok(db) = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY) else {
            return Self::default();
        };
        let _ = db.busy_timeout(std::time::Duration::ZERO);
        let sql = format!(
            "SELECT COALESCE(t.mb_recording_id,b.mb_recording_id),
                    COALESCE(t.mb_release_id,b.mb_release_id),
                    COALESCE(t.mb_artist_id,b.mb_artist_id)
             FROM track t {} WHERE t.uri=?1",
            crate::library::browse::CUE_BACKING_JOIN
        );
        db.query_row(&sql, [item.uri.to_string()], |row| {
            let id = |i: usize| {
                row.get::<_, String>(i)
                    .ok()
                    .and_then(|s| Uuid::parse_str(s.trim()).ok())
                    .filter(|id| !id.is_nil())
                    .map(|id| id.to_string())
            };
            Ok(Self {
                recording: id(0),
                release: id(1),
                artist: id(2),
            })
        })
        .unwrap_or_default()
    }
}

pub(super) struct Event {
    pub(super) event_id: Uuid,
    server: Option<String>,
    owner_id: Option<String>,
    device_id: Option<String>,
    duration_ms: i64,
    mb: MusicBrainz,
}

impl Event {
    #[cfg(test)]
    pub(super) fn queue_fixture(db: &Connection, id: i64, credentials: &Credentials) {
        Self::new(credentials, 180000, MusicBrainz::default())
            .queue(db, id)
            .unwrap();
    }

    fn new(credentials: &Credentials, duration_ms: i64, mb: MusicBrainz) -> Self {
        let verified = credentials.configured().then_some(credentials);
        Self {
            event_id: Uuid::new_v4(),
            server: verified.map(|c| c.server.clone()),
            owner_id: verified.map(|c| c.owner_id.clone()),
            device_id: verified.map(|c| c.device_id.clone()),
            duration_ms,
            mb,
        }
    }

    pub(super) fn mobile(
        store: &Store,
        item: &QueueItem,
        duration: i64,
        credentials: &Credentials,
    ) -> Self {
        Self::new(credentials, duration, MusicBrainz::lookup(store, item))
    }

    fn queue(&self, db: &Connection, id: i64) -> Result<()> {
        let tx = db.unchecked_transaction()?;
        self.insert(&tx, id)?;
        tx.commit()?;
        Ok(())
    }

    pub(super) fn insert(&self, tx: &Connection, id: i64) -> Result<()> {
        // Never replace a snapshot or synthesize one for a legacy delivery.
        if Store::insert_delivery(tx, id, Provider::Starlisten)? {
            let inserted = tx.execute(
                "INSERT INTO starlisten_event
                 (history_id,event_id,server,owner_id,device_id,started_at,artist,title,album,
                  duration_ms,recording_mbid,release_mbid,artist_mbid)
                 SELECT id,?2,?3,?4,?5,started_at,artist,title,album,?6,?7,?8,?9
                 FROM play_history WHERE id=?1",
                params![
                    id,
                    self.event_id.to_string(),
                    self.server,
                    self.owner_id,
                    self.device_id,
                    self.duration_ms,
                    self.mb.recording,
                    self.mb.release,
                    self.mb.artist
                ],
            )?;
            ensure!(inserted == 1, "missing str/LISTEN playback attempt");
        }
        Ok(())
    }
}

#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Credentials {
    server: String,
    token: String,
    owner_id: String,
    device_id: String,
}

#[derive(Deserialize)]
struct Identity {
    owner_id: String,
    device_id: String,
}

fn valid_id(value: &str) -> bool {
    Uuid::parse_str(value).is_ok_and(|id| !id.is_nil())
}

fn valid_token(token: &str) -> bool {
    token.len() == 64 && token.bytes().all(|b| b.is_ascii_hexdigit())
}

pub fn origin(input: &str) -> Result<String> {
    let input = input.trim();
    let url =
        url::Url::parse(input).map_err(|_| anyhow::anyhow!("enter an HTTPS server address"))?;
    ensure!(
        input.starts_with("https://")
            && url.scheme() == "https"
            && url.host().is_some()
            && url.username().is_empty()
            && url.password().is_none()
            && url.path() == "/"
            && url.query().is_none()
            && url.fragment().is_none(),
        "enter only the HTTPS server and optional port"
    );
    Ok(url.origin().ascii_serialization())
}

impl Credentials {
    pub(super) fn server(&self) -> Option<String> {
        // Never display the raw contents of a hand-edited credentials file.
        origin(&self.server).ok()
    }

    pub(super) fn public_tag(&self, tag: &str) -> bool {
        wire::public_tag(tag, &self.token)
    }

    pub(super) fn configured(&self) -> bool {
        valid_token(&self.token)
            && valid_id(&self.owner_id)
            && valid_id(&self.device_id)
            && self.server().is_some()
    }

    pub fn check(server: &str, token: &str) -> Result<Self> {
        let server = origin(server)?;
        let token = token.trim();
        ensure!(
            valid_token(token),
            "expected a 64-digit hexadecimal device token"
        );
        Self::request(&agent(&server)?, server, token)
    }

    pub(super) fn delivery_agent(&self) -> Result<ureq::Agent> {
        agent(&self.server)
    }

    pub(super) fn request(agent: &ureq::Agent, server: String, token: &str) -> Result<Self> {
        let mut response = agent
            .post(format!("{server}/v1/auth/check"))
            .header("Authorization", format!("Bearer {token}"))
            .send_empty()
            .map_err(|_| anyhow::anyhow!("could not reach the HTTPS server"))?;
        match response.status().as_u16() {
            200 => (),
            401 => anyhow::bail!("invalid or revoked device token"),
            403 => anyhow::bail!("device token lacks write access"),
            code => anyhow::bail!("write access check failed (HTTP {code})"),
        }
        let identity: Identity = response
            .body_mut()
            .with_config()
            .limit(4096)
            .read_json()
            .map_err(|_| anyhow::anyhow!("invalid device response"))?;
        ensure!(
            valid_id(&identity.owner_id) && valid_id(&identity.device_id),
            "invalid device identity"
        );
        Ok(Self {
            server,
            token: token.into(),
            owner_id: identity.owner_id,
            device_id: identity.device_id,
        })
    }

    pub fn save(self) -> Result<()> {
        let mut credentials = super::Credentials::load()?;
        credentials.starlisten = self;
        credentials.save()
    }

    fn verify_identity(&self, checked: &Self) -> Result<()> {
        ensure!(
            self.owner_id == checked.owner_id && self.device_id == checked.device_id,
            "account or device changed, reconnect str/LISTEN"
        );
        Ok(())
    }
}

/// Probe write access without replacing credentials or changing delivery state.
pub fn test_saved() -> Result<()> {
    let saved = super::Credentials::load()?.starlisten;
    ensure!(saved.configured(), "connect str/LISTEN first");
    let checked = Credentials::check(&saved.server, &saved.token)?;
    saved.verify_identity(&checked)
}

fn agent(server: &str) -> Result<ureq::Agent> {
    let ca = std::env::var_os("STARAMP_LISTEN_LOCAL_CA");
    agent_with_ca(server, ca.as_deref().map(std::path::Path::new))
}

fn agent_with_ca(server: &str, ca: Option<&std::path::Path>) -> Result<ureq::Agent> {
    use ureq::tls::{Certificate, RootCerts, TlsConfig};

    let mut builder = starcore::net::builder(concat!("staramp/", env!("CARGO_PKG_VERSION")))
        .https_only(true)
        .max_redirects(0);
    // The local test service has its own private CA. Never trust it for a
    // DNS name, even one that currently resolves to a loopback address.
    if let Some(path) = ca {
        let url = url::Url::parse(server)?;
        let loopback = match url.host() {
            Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
            Some(url::Host::Ipv6(ip)) => ip.is_loopback(),
            _ => false,
        };
        if url.scheme() == "https" && loopback {
            let pem = std::fs::read(path)
                .map_err(|_| anyhow::anyhow!("cannot read the local str/LISTEN CA"))?;
            let cert = Certificate::from_pem(&pem)
                .map_err(|_| anyhow::anyhow!("invalid local str/LISTEN CA"))?;
            builder = builder.proxy(None).tls_config(
                TlsConfig::builder()
                    .root_certs(RootCerts::from([cert]))
                    .build(),
            );
        }
    }
    Ok(builder.build().into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader, Write};

    #[test]
    fn event_and_delivery_commit_together_and_first_snapshot_wins() {
        let mut conn = Connection::open_in_memory().unwrap();
        super::super::migrate_schema(&mut conn).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let index = dir.path().join("index.sqlite");
        let db = Connection::open(&index).unwrap();
        db.execute_batch("CREATE TABLE track(uri, file_id, cue_ordinal, mb_recording_id, mb_release_id, mb_artist_id);").unwrap();
        let recording = Uuid::new_v4().to_string();
        let release = Uuid::new_v4().to_string();
        db.execute(
            "INSERT INTO track VALUES('song.flac',1,NULL,?1,?2,'invalid')",
            params![recording, release],
        )
        .unwrap();
        let store = Store {
            conn,
            index: Some(index),
        };
        let mut item = QueueItem::new(crate::playlist::uri::TrackUri::parse("song.flac"));
        item.artist = Some("Artist".into());
        item.title = Some("Title".into());
        let id = store.start(&item, None, 123).unwrap();
        let event = Event::new(
            &Credentials::default(),
            180001,
            MusicBrainz::lookup(&store, &item),
        );
        let db = &store.conn;
        db.execute_batch(
            "CREATE TRIGGER fail BEFORE INSERT ON starlisten_event
            BEGIN SELECT RAISE(ABORT, 'test'); END;",
        )
        .unwrap();
        assert!(event.queue(db, id).is_err());
        assert_eq!(store.recent(1).unwrap()[0].deliveries, 0);
        db.execute_batch("DROP TRIGGER fail").unwrap();
        event.queue(db, id).unwrap();
        let replacement = Event::new(&Credentials::default(), 240000, MusicBrainz::default());
        replacement.queue(db, id).unwrap();
        assert_eq!(store.recent(1).unwrap()[0].deliveries, 1);
        assert!(db
            .prepare(
                "SELECT 1 FROM starlisten_event WHERE event_id=?1 AND duration_ms=180001
                AND recording_mbid=?2 AND release_mbid=?3 AND artist_mbid IS NULL"
            )
            .unwrap()
            .exists(params![event.event_id.to_string(), recording, release])
            .unwrap());
    }

    #[test]
    fn local_ca_is_opt_in_and_only_for_loopback_ip_addresses() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("missing.pem");
        for server in ["https://127.0.0.1:18443", "https://[::1]:18443"] {
            assert!(agent_with_ca(server, None).is_ok());
            assert!(agent_with_ca(server, Some(&missing)).is_err());
        }
        for server in [
            "https://127.0.0.1.example.invalid",
            "https://localhost",
            "https://192.0.2.1",
            "https://[2001:db8::1]",
            "http://127.0.0.1",
        ] {
            let agent = agent_with_ca(server, Some(&missing)).unwrap();
            assert!(matches!(
                agent.config().tls_config().root_certs(),
                ureq::tls::RootCerts::WebPki
            ));
        }
    }

    #[test]
    fn accepts_only_a_server_origin_and_never_redirects_credentials() {
        let agent = agent("https://example.invalid").unwrap();
        assert!(agent.config().https_only());
        assert_eq!(agent.config().max_redirects(), 0);
        for invalid in [
            "http://example.invalid",
            "https://user@example.invalid",
            "https://example.invalid/api",
            "https://example.invalid?token=x",
            "https://example.invalid/#x",
        ] {
            assert!(origin(invalid).is_err());
        }
        assert_eq!(
            origin("https://example.invalid:8443/").unwrap(),
            "https://example.invalid:8443"
        );
        assert!(Credentials::check("https://example.invalid", "invalid").is_err());
    }

    #[test]
    fn checks_write_access_before_saving_a_device() {
        // Only this loopback fixture uses HTTP. Production requires verified TLS.
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let server = format!("http://{}", listener.local_addr().unwrap());
        let worker = std::thread::spawn(move || {
            let owner = Uuid::new_v4();
            let device = Uuid::new_v4();
            for (status, owner_id, device_id) in [
                (200, owner, device),
                (200, owner, device),
                (200, Uuid::new_v4(), device),
                (200, owner, Uuid::new_v4()),
                (401, owner, device),
                (403, owner, device),
            ] {
                let (mut socket, _) = listener.accept().unwrap();
                let headers: Vec<_> = BufReader::new(&socket)
                    .lines()
                    .map(|line| line.unwrap().to_ascii_lowercase())
                    .take_while(|s| !s.is_empty())
                    .collect();
                assert_eq!(headers[0], "post /v1/auth/check http/1.1");
                assert_eq!(
                    headers
                        .iter()
                        .filter(|h| h.starts_with("authorization:"))
                        .count(),
                    1
                );
                assert!(headers.contains(&format!("authorization: bearer {}", "a".repeat(64))));
                let body =
                    serde_json::json!({"owner_id":owner_id, "device_id":device_id}).to_string();
                write!(socket,"HTTP/1.1 {status} Test\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",body.len()).unwrap();
            }
        });
        let local: ureq::Agent = ureq::Agent::config_builder()
            .proxy(None)
            .http_status_as_error(false)
            .build()
            .into();
        let check = || Credentials::request(&local, server.clone(), &"a".repeat(64));
        let device = check().unwrap();
        assert!(valid_id(&device.device_id) && valid_id(&device.owner_id));
        device.verify_identity(&check().unwrap()).unwrap();
        assert!(device.verify_identity(&check().unwrap()).is_err());
        assert!(device.verify_identity(&check().unwrap()).is_err());
        assert_eq!(
            check().err().unwrap().to_string(),
            "invalid or revoked device token"
        );
        assert_eq!(
            check().err().unwrap().to_string(),
            "device token lacks write access"
        );
        worker.join().unwrap();
    }
}
