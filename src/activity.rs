//! Permanent local listening history and optional network scrobbling.
//!
//! Activity is deliberately separate from the library index. An index is a
//! rebuildable description of files (and a remote index is replaced by the
//! next download); listening history is user data and must survive both.

use std::fmt;
use std::io::{self, Write};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use crossbeam_channel::{unbounded, Receiver, Sender};
use rusqlite::{params, Connection};
use serde::{Deserialize, Serialize};

use crate::audio::player::PlayState;
use crate::config::Scrobble;
use crate::playlist::queue::QueueItem;

mod delivery;
pub(crate) mod mobile;
pub mod starlisten;
use delivery::{Failure, Outcome};

const SCHEMA: &str = r#"
PRAGMA journal_mode = WAL;
PRAGMA synchronous = NORMAL;
PRAGMA busy_timeout = 5000;
CREATE TABLE IF NOT EXISTS track_stat (
  uri              TEXT PRIMARY KEY,
  play_count       INTEGER NOT NULL DEFAULT 0,
  skip_count       INTEGER NOT NULL DEFAULT 0,
  last_played_at   INTEGER,
  first_played_at  INTEGER,
  total_played_ms  INTEGER NOT NULL DEFAULT 0,
  completion_ratio REAL,
  rating           INTEGER,
  loved            INTEGER NOT NULL DEFAULT 0
);
CREATE INDEX IF NOT EXISTS stat_play_idx ON track_stat(play_count DESC);
CREATE INDEX IF NOT EXISTS stat_last_idx ON track_stat(last_played_at DESC);
CREATE TABLE IF NOT EXISTS play_history (
  id           INTEGER PRIMARY KEY,
  uri          TEXT NOT NULL,
  artist       TEXT,
  title        TEXT,
  album        TEXT,
  year         INTEGER,
  album_artist TEXT,
  track_no     INTEGER,
  started_at   INTEGER NOT NULL,
  ended_at     INTEGER,
  duration_ms  INTEGER,
  listened_ms  INTEGER NOT NULL DEFAULT 0,
  outcome      TEXT NOT NULL DEFAULT 'playing',
  local_play   INTEGER NOT NULL DEFAULT 0,
  updated_at   INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS history_started_idx ON play_history(started_at DESC);
CREATE TABLE IF NOT EXISTS scrobble_delivery (
  history_id   INTEGER NOT NULL REFERENCES play_history(id) ON DELETE CASCADE,
  provider     TEXT NOT NULL,
  state        TEXT NOT NULL DEFAULT 'pending',
  attempts     INTEGER NOT NULL DEFAULT 0,
  next_retry_at INTEGER NOT NULL DEFAULT 0,
  submitted_at INTEGER,
  last_error   TEXT,
  PRIMARY KEY (history_id, provider)
);
CREATE INDEX IF NOT EXISTS delivery_retry_idx
  ON scrobble_delivery(provider, state, next_retry_at);
CREATE TABLE IF NOT EXISTS journey_feedback (
  id         INTEGER PRIMARY KEY,
  uri        TEXT NOT NULL,
  signal     INTEGER NOT NULL CHECK(signal IN (-1, 1)),
  created_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS journey_feedback_uri_idx
  ON journey_feedback(uri, created_at DESC);
"#;

const ATTACHED_SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS activity.track_stat (
  uri TEXT PRIMARY KEY, play_count INTEGER NOT NULL DEFAULT 0,
  skip_count INTEGER NOT NULL DEFAULT 0, last_played_at INTEGER,
  first_played_at INTEGER, total_played_ms INTEGER NOT NULL DEFAULT 0,
  completion_ratio REAL, rating INTEGER, loved INTEGER NOT NULL DEFAULT 0
);
CREATE INDEX IF NOT EXISTS activity.stat_play_idx ON track_stat(play_count DESC);
CREATE INDEX IF NOT EXISTS activity.stat_last_idx ON track_stat(last_played_at DESC);
"#;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, clap::ValueEnum)]
pub enum Provider {
    Lastfm,
    Listenbrainz,
    Starlisten,
}

impl Provider {
    pub const ALL: [Self; 3] = [Self::Lastfm, Self::Listenbrainz, Self::Starlisten];

    pub fn from_key(key: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|p| p.key() == key)
    }

    pub fn key(self) -> &'static str {
        match self {
            Provider::Lastfm => "lastfm",
            Provider::Listenbrainz => "listenbrainz",
            Provider::Starlisten => "starlisten",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Provider::Lastfm => "Last.fm",
            Provider::Listenbrainz => "ListenBrainz",
            Provider::Starlisten => "str/LISTEN",
        }
    }
}

impl Scrobble {
    pub fn enabled(self, provider: Provider) -> bool {
        match provider {
            Provider::Lastfm => self.lastfm,
            Provider::Listenbrainz => self.listenbrainz,
            Provider::Starlisten => self.starlisten,
        }
    }

    pub fn set(&mut self, provider: Provider, on: bool) {
        match provider {
            Provider::Lastfm => self.lastfm = on,
            Provider::Listenbrainz => self.listenbrainz = on,
            Provider::Starlisten => self.starlisten = on,
        }
    }
}

impl fmt::Display for Provider {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.key())
    }
}

#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
struct Credentials {
    lastfm: LastfmCredentials,
    listenbrainz: ListenbrainzCredentials,
    starlisten: starlisten::Credentials,
}

#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
struct LastfmCredentials {
    api_key: String,
    api_secret: String,
    session_key: String,
    username: String,
}

#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
struct ListenbrainzCredentials {
    token: String,
    username: String,
}

// Legacy now-playing transports share the same metadata.
enum Transport<'a> {
    Lastfm(&'a LastfmCredentials),
    Listenbrainz(&'a ListenbrainzCredentials),
}

impl Credentials {
    fn transport(&self, provider: Provider) -> Option<Transport<'_>> {
        match provider {
            Provider::Lastfm => Some(Transport::Lastfm(&self.lastfm)),
            Provider::Listenbrainz => Some(Transport::Listenbrainz(&self.listenbrainz)),
            Provider::Starlisten => None,
        }
    }

    // An unreadable or malformed file must never become an empty credential
    // set on the next login or logout. TOML diagnostics can include secrets.
    fn load() -> Result<Self> {
        Self::read(&crate::paths::credentials_file()?)
    }

    fn read(path: &std::path::Path) -> Result<Self> {
        match std::fs::read_to_string(path) {
            Ok(text) => {
                toml::from_str(&text).map_err(|_| anyhow::anyhow!("invalid credentials.toml"))
            }
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
                ) =>
            {
                Ok(Self::default())
            }
            Err(e) => Err(e).context("reading credentials.toml"),
        }
    }

    fn configured(&self, p: Provider) -> bool {
        match p {
            Provider::Lastfm => {
                !self.lastfm.api_key.is_empty()
                    && !self.lastfm.api_secret.is_empty()
                    && !self.lastfm.session_key.is_empty()
            }
            Provider::Listenbrainz => !self.listenbrainz.token.is_empty(),
            Provider::Starlisten => self.starlisten.configured(),
        }
    }

    fn username(&self, p: Provider) -> &str {
        match p {
            Provider::Lastfm => &self.lastfm.username,
            Provider::Listenbrainz => &self.listenbrainz.username,
            Provider::Starlisten => "",
        }
    }

    fn save(&self) -> Result<()> {
        let path = crate::paths::credentials_file()?;
        starcore::fs::write_private(&path, toml::to_string_pretty(self)?.as_bytes())
    }
}

/// Create or migrate the permanent activity store before a read-only library
/// connection tries to attach it.
pub fn ensure_store() -> Result<()> {
    Store::open().map(|_| ())
}

/// Remember an explicit journey preference in permanent local activity data.
/// This is intentionally independent of network scrobbling and survives an
/// index rebuild.
pub fn record_journey_feedback(uri: &str, signal: i8) -> Result<()> {
    ensure_store()?;
    let conn = Connection::open(crate::paths::activity_file()?)?;
    conn.execute(
        "INSERT INTO journey_feedback(uri,signal,created_at) VALUES (?1,?2,?3)",
        params![uri, signal.clamp(-1, 1), crate::library::db::now_secs()],
    )?;
    Ok(())
}

fn migrate_schema(conn: &mut Connection) -> Result<()> {
    conn.execute_batch(SCHEMA)?;
    let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    let version: i64 = tx.pragma_query_value(None, "user_version", |r| r.get(0))?;
    let has_year: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM pragma_table_info('play_history') WHERE name='year')",
        [],
        |r| r.get(0),
    )?;
    if !has_year {
        tx.execute("ALTER TABLE play_history ADD COLUMN year INTEGER", [])?;
    }
    // v2 already keys deliveries by (history_id, provider) with unrestricted
    // TEXT keys. Never rebuild it or rewrite retry state just to add a key.
    if version < 3 {
        tx.execute_batch(
            "CREATE INDEX IF NOT EXISTS delivery_outstanding_idx
            ON scrobble_delivery(provider) WHERE state != 'sent';
            PRAGMA user_version = 3;",
        )?;
    }
    if version < 4 {
        // Earlier queued rows have no verified destination or event ID.
        // Leave them intact. Only live qualification may create an event.
        tx.execute_batch(starlisten::SCHEMA)?;
        tx.pragma_update(None, "user_version", 4)?;
    }
    if version < 5 {
        tx.execute_batch(delivery::SCHEMA)?;
        tx.pragma_update(None, "user_version", 5)?;
    }
    if version < 6 {
        tx.execute_batch(mobile::SCHEMA)?;
        tx.pragma_update(None, "user_version", 6)?;
    }
    tx.commit()?;
    Ok(())
}

/// Attach the permanent activity statistics to a library connection.
pub fn attach(conn: &Connection, memory: bool, initialize: bool) -> Result<()> {
    if memory {
        conn.execute("ATTACH DATABASE ':memory:' AS activity", [])?;
    } else {
        let path = crate::paths::activity_file()?;
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        conn.execute(
            "ATTACH DATABASE ?1 AS activity",
            [path.to_string_lossy().as_ref()],
        )?;
    }
    if initialize {
        conn.execute_batch(ATTACHED_SCHEMA)?;
    }
    // Preserve hand-entered stats from builds predating the activity store.
    let has_legacy: bool = conn
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM main.sqlite_master WHERE type='table' AND name='track_stat')",
            [],
            |r| r.get(0),
        )
        .unwrap_or(false);
    if has_legacy && initialize {
        conn.execute_batch(
            "INSERT OR IGNORE INTO activity.track_stat
             SELECT * FROM main.track_stat;",
        )?;
    }
    Ok(())
}

struct Store {
    conn: Connection,
    index: Option<std::path::PathBuf>,
}

#[derive(Debug, Clone)]
struct Submission {
    id: i64,
    artist: String,
    title: String,
    album: Option<String>,
    album_artist: Option<String>,
    track_no: Option<u32>,
    duration_secs: Option<i64>,
    started_at: i64,
    single: bool,
}

impl Store {
    fn open() -> Result<Self> {
        let path = crate::paths::activity_file()?;
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let mut conn = Connection::open(&path)
            .with_context(|| format!("opening activity at {}", path.display()))?;
        migrate_schema(&mut conn)?;
        Ok(Self { conn, index: None })
    }

    fn reap_stale(&self) -> Result<()> {
        // Reap only stale attempts. Another Staramp window may have opened
        // this database while the playback owner is still checkpointing.
        self.conn.execute(
            "UPDATE play_history SET outcome='interrupted', ended_at=updated_at
             WHERE ended_at IS NULL AND updated_at < ?1",
            [crate::library::db::now_secs() - 15],
        )?;
        Ok(())
    }

    fn start(&self, item: &QueueItem, duration_ms: Option<i64>, now: i64) -> Result<i64> {
        Self::insert_history(&self.conn, item, duration_ms, now)
    }

    fn insert_history(
        db: &Connection,
        item: &QueueItem,
        duration_ms: Option<i64>,
        now: i64,
    ) -> Result<i64> {
        db.execute(
            "INSERT INTO play_history
             (uri, artist, title, album, year, album_artist, track_no, started_at,
              duration_ms, updated_at) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?8)",
            params![
                item.uri.to_string(),
                item.artist,
                item.title,
                item.album,
                item.year,
                item.album_artist,
                item.track_no,
                now,
                duration_ms
            ],
        )?;
        Ok(db.last_insert_rowid())
    }

    fn checkpoint(&self, id: i64, listened_ms: i64, duration_ms: Option<i64>) -> Result<()> {
        self.conn.execute(
            "UPDATE play_history SET listened_ms=?2, duration_ms=COALESCE(?3,duration_ms),
             updated_at=?4 WHERE id=?1",
            params![id, listened_ms, duration_ms, crate::library::db::now_secs()],
        )?;
        Ok(())
    }

    fn mark_play(&self, id: i64, uri: &str, ratio: Option<f64>) -> Result<()> {
        let now = crate::library::db::now_secs();
        let tx = self.conn.unchecked_transaction()?;
        tx.execute("UPDATE play_history SET local_play=1 WHERE id=?1", [id])?;
        tx.execute(
            "INSERT INTO track_stat
             (uri,play_count,last_played_at,first_played_at,completion_ratio)
             VALUES (?1,1,?2,?2,?3)
             ON CONFLICT(uri) DO UPDATE SET
               play_count=play_count+1, last_played_at=excluded.last_played_at,
               first_played_at=COALESCE(first_played_at,excluded.first_played_at),
               completion_ratio=excluded.completion_ratio",
            params![uri, now, ratio],
        )?;
        tx.commit()?;
        Ok(())
    }

    fn finish(
        &self,
        id: i64,
        uri: &str,
        listened_ms: i64,
        duration_ms: Option<i64>,
        outcome: &str,
        skip: bool,
    ) -> Result<()> {
        let now = crate::library::db::now_secs();
        let ratio = duration_ms
            .filter(|d| *d > 0)
            .map(|d| (listened_ms as f64 / d as f64).clamp(0.0, 1.0));
        let tx = self.conn.unchecked_transaction()?;
        tx.execute(
            "UPDATE play_history SET ended_at=?2, listened_ms=?3,
             duration_ms=COALESCE(?4,duration_ms), outcome=?5, updated_at=?2 WHERE id=?1",
            params![id, now, listened_ms, duration_ms, outcome],
        )?;
        tx.execute(
            "INSERT INTO track_stat (uri,total_played_ms,completion_ratio)
             VALUES (?1,?2,?3) ON CONFLICT(uri) DO UPDATE SET
             total_played_ms=total_played_ms+excluded.total_played_ms,
             completion_ratio=excluded.completion_ratio",
            params![uri, listened_ms, ratio],
        )?;
        if skip {
            tx.execute(
                "UPDATE track_stat SET skip_count=skip_count+1 WHERE uri=?1",
                [uri],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    fn insert_delivery(conn: &Connection, id: i64, provider: Provider) -> Result<bool> {
        // Old two-provider workers send *any* unfamiliar pending key to
        // ListenBrainz. Keep staged str/LISTEN rows out of that dispatch
        // path, including when an older window still shares this database.
        let state = match provider {
            Provider::Lastfm | Provider::Listenbrainz => "pending",
            Provider::Starlisten => "queued",
        };
        Ok(conn.execute(
            "INSERT INTO scrobble_delivery(history_id,provider,state)
             VALUES (?1,?2,?3) ON CONFLICT(history_id,provider) DO NOTHING",
            params![id, provider.key(), state],
        )? == 1)
    }

    fn pending(&self, provider: Provider, mobile: bool) -> Result<Vec<Submission>> {
        let now = crate::library::db::now_secs();
        let mut stmt = self.conn.prepare(
            "SELECT h.id,h.artist,h.title,h.album,h.album_artist,h.track_no,
                    h.duration_ms,h.started_at,d.state='single'
             FROM scrobble_delivery d JOIN play_history h ON h.id=d.history_id
             WHERE d.provider=?2 AND d.state IN ('pending','retry','single') AND d.next_retry_at<=?1
               AND EXISTS (SELECT 1 FROM mobile_receipt WHERE history_id=h.id)=?3
             ORDER BY h.started_at,h.id LIMIT 50",
        )?;
        let rows = stmt.query_map(params![now, provider.key(), mobile], |r| {
            Ok(Submission {
                id: r.get(0)?,
                artist: r.get(1)?,
                title: r.get(2)?,
                album: r.get(3)?,
                album_artist: r.get(4)?,
                track_no: r.get::<_, Option<u32>>(5)?,
                duration_secs: r.get::<_, Option<i64>>(6)?.map(|v| v / 1000),
                started_at: r.get(7)?,
                single: r.get(8)?,
            })
        })?;
        let mut batch = Vec::new();
        for entry in rows {
            let entry = entry?;
            if entry.single && !batch.is_empty() {
                break;
            }
            let single = entry.single;
            batch.push(entry);
            if single {
                break;
            }
        }
        Ok(batch)
    }

    fn retry_all(&self) -> Result<()> {
        let tx = self.conn.unchecked_transaction()?;
        for provider in Provider::ALL {
            tx.execute(
                "UPDATE scrobble_pause SET retry_at=0 WHERE provider=?1",
                [provider.key()],
            )?;
            tx.execute(
                "UPDATE scrobble_delivery SET
                    state=CASE WHEN state='blocked' THEN 'pending' ELSE state END,
                    next_retry_at=0
                 WHERE provider=?1 AND state IN ('retry','blocked','queued','single')
                 AND (next_retry_at>0 OR state='blocked')
                 AND (provider!='starlisten' OR state IN ('queued','single'))",
                [provider.key()],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    fn recent(&self, n: usize) -> Result<Vec<Recent>> {
        let mut stmt = self.conn.prepare(
            "SELECT h.artist,h.title,h.album,h.year,h.uri,h.outcome,h.listened_ms,
                    SUM(d.state='sent'),COUNT(d.history_id),
                    SUM(d.state IN ('retry','blocked','rejected','single')
                        OR (d.state='queued' AND d.last_error IS NOT NULL)),h.id
             FROM play_history h LEFT JOIN scrobble_delivery d ON d.history_id=h.id
             GROUP BY h.id ORDER BY h.started_at DESC, h.id DESC LIMIT ?1",
        )?;
        let rows = stmt.query_map([n as i64], |r| {
            Ok(Recent {
                artist: r.get(0)?,
                title: r.get(1)?,
                album: r.get(2)?,
                year: r.get(3)?,
                uri: r.get(4)?,
                outcome: r.get(5)?,
                listened_ms: r.get(6)?,
                sent: r.get::<_, i64>(7).unwrap_or(0),
                deliveries: r.get(8)?,
                errors: r.get::<_, i64>(9).unwrap_or(0),
                id: r.get(10)?,
            })
        })?;
        Ok(rows.flatten().collect())
    }

    // Read all counts in one snapshot. Unknown destinations still count
    // toward the historical total, but never belong to a known account.
    fn provider_status(
        &self,
        enabled: Scrobble,
        creds: &Credentials,
    ) -> Result<(Vec<ProviderStatus>, i64)> {
        let mut providers: Vec<_> = Provider::ALL
            .into_iter()
            .map(|provider| {
                Ok(ProviderStatus {
                    provider,
                    enabled: enabled.enabled(provider),
                    configured: creds.authenticated(&self.conn, provider)?,
                    username: creds.username(provider).to_string(),
                    server: match provider {
                        Provider::Starlisten => creds.starlisten.server(),
                        _ => None,
                    },
                    pending: 0,
                })
            })
            .collect::<Result<_>>()?;
        let mut stmt = self.conn.prepare_cached(
            "SELECT provider,COUNT(*) FROM scrobble_delivery WHERE state!='sent' GROUP BY provider",
        )?;
        let mut rows = stmt.query([])?;
        let mut total = 0;
        while let Some(row) = rows.next()? {
            let key: String = row.get(0)?;
            let count: i64 = row.get(1)?;
            total += count;
            if let Some(status) = providers.iter_mut().find(|s| s.provider.key() == key) {
                status.pending = count;
            }
        }
        Ok((providers, total))
    }
}

#[derive(Debug, Clone, Default)]
pub struct Recent {
    /// The listen's row in `play_history`: what keeps a selection on the same
    /// listen while newer ones push it down the list.
    pub id: i64,
    pub artist: Option<String>,
    pub title: Option<String>,
    pub album: Option<String>,
    pub year: Option<i64>,
    pub uri: String,
    pub outcome: String,
    pub listened_ms: i64,
    pub sent: i64,
    pub deliveries: i64,
    pub errors: i64,
}

impl Recent {
    pub fn name(&self) -> String {
        let mut name = match (&self.artist, &self.title) {
            (Some(a), Some(t)) if !a.trim().is_empty() && !t.trim().is_empty() => {
                format!("{a} — {t}")
            }
            (_, Some(t)) if !t.trim().is_empty() => t.clone(),
            _ => self.uri.clone(),
        };
        if let Some(album) = self.album.as_deref().filter(|v| !v.trim().is_empty()) {
            name.push_str(&format!(" ({album})"));
        }
        if let Some(year) = self.year.filter(|v| *v > 0) {
            name.push_str(&format!(" · {year}"));
        }
        name
    }

    pub fn state(&self) -> String {
        if self.outcome == "playing" {
            return "playing".into();
        }
        if self.errors > 0 {
            return "error".into();
        }
        if self.deliveries > 0 && self.sent == self.deliveries {
            return "sent".into();
        }
        if self.deliveries > 0 {
            return if self.sent > 0 { "partial" } else { "queued" }.into();
        }
        self.outcome.clone()
    }
}

#[derive(Debug, Clone)]
pub struct ProviderStatus {
    pub provider: Provider,
    pub enabled: bool,
    pub configured: bool,
    pub username: String,
    pub server: Option<String>,
    pub pending: i64,
}

#[derive(Debug, Clone, Default)]
pub struct Snapshot {
    pub providers: Vec<ProviderStatus>,
    pub recent: Vec<Recent>,
    pub pending: i64,
}

/// A handoff continues an attempt, including its existing qualification.
/// Position is deliberately independent of time actually heard.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ListenClock {
    pub occurrence_id: String,
    pub started_at: i64,
    pub listened_ms: i64,
    pub credited: bool,
}

enum Message {
    Adopt(u64, ListenClock),
    Release(u64, Sender<ListenClock>),
    Observe {
        owner: bool,
        revision: u64,
        state: PlayState,
        item: Option<Box<QueueItem>>,
        position: f64,
        duration: f64,
        at: Instant,
    },
    ManualEnd {
        /// Stop/next/previous may be followed by one stale observation of the
        /// old revision. A seek deliberately starts a fresh attempt on that
        /// same revision, so it must not suppress it.
        suppress_revision: bool,
    },
    Enabled(Provider, bool, Instant),
    Retry,
    Shutdown,
}

#[derive(Clone)]
pub struct Control {
    tx: Sender<Message>,
}

impl Control {
    pub(crate) fn adopt(&self, revision: u64, clock: ListenClock) -> bool {
        self.tx.send(Message::Adopt(revision, clock)).is_ok()
    }

    pub(crate) fn release(&self, revision: u64) -> Option<ListenClock> {
        // Rendezvous: a timeout cannot leave an unclaimed transfer in flight.
        let (tx, rx) = crossbeam_channel::bounded(0);
        self.tx.send(Message::Release(revision, tx)).ok()?;
        rx.recv_timeout(Duration::from_millis(750)).ok()
    }

    pub fn manual_end(&self) {
        let _ = self.tx.send(Message::ManualEnd {
            suppress_revision: true,
        });
    }

    pub fn seek_end(&self) {
        let _ = self.tx.send(Message::ManualEnd {
            suppress_revision: false,
        });
    }

    pub fn set_enabled(&self, provider: Provider, enabled: bool) {
        let _ = self
            .tx
            .send(Message::Enabled(provider, enabled, Instant::now()));
    }
}

pub struct Handle {
    tx: Sender<Message>,
    snapshot: Arc<Mutex<Snapshot>>,
    worker: Option<JoinHandle<()>>,
    last_sent: Instant,
    last_owner: bool,
    last_revision: u64,
    last_state: PlayState,
}

impl Handle {
    /// Auditions never open the history store or drain pending submissions.
    pub fn inactive() -> Self {
        let (tx, _) = unbounded();
        Self {
            tx,
            snapshot: Arc::new(Mutex::new(Snapshot::default())),
            worker: None,
            last_sent: Instant::now(),
            last_owner: false,
            last_revision: u64::MAX,
            last_state: PlayState::Stopped,
        }
    }

    pub fn spawn(enabled: Scrobble, index: Option<std::path::PathBuf>) -> Result<Self> {
        // Open synchronously so startup reports an unusable activity store.
        let mut store = Store::open()?;
        store.index = index;
        store.reap_stale()?;
        let (tx, rx) = unbounded();
        let snapshot = Arc::new(Mutex::new(Snapshot::default()));
        publish(&store, enabled, &snapshot);
        let published = Arc::clone(&snapshot);
        let worker = thread::Builder::new()
            .name("staramp-scrobbler".into())
            .spawn(move || run(rx, store, enabled, published))?;
        Ok(Self {
            tx,
            snapshot,
            worker: Some(worker),
            last_sent: Instant::now(),
            last_owner: false,
            last_revision: u64::MAX,
            last_state: PlayState::Stopped,
        })
    }

    pub fn observe(
        &mut self,
        owner: bool,
        revision: u64,
        state: PlayState,
        item: Option<QueueItem>,
        position: f64,
        duration: f64,
    ) {
        let now = Instant::now();
        if owner == self.last_owner
            && revision == self.last_revision
            && state == self.last_state
            && now.duration_since(self.last_sent) < Duration::from_millis(250)
        {
            return;
        }
        self.last_sent = now;
        self.last_owner = owner;
        self.last_revision = revision;
        self.last_state = state;
        let _ = self.tx.send(Message::Observe {
            owner,
            revision,
            state,
            item: item.map(Box::new),
            position,
            duration,
            at: now,
        });
    }

    pub fn manual_end(&self) {
        self.control().manual_end();
    }

    pub fn seek_end(&self) {
        self.control().seek_end();
    }

    pub fn set_enabled(&self, provider: Provider, enabled: bool) {
        self.control().set_enabled(provider, enabled);
    }

    pub fn retry(&self) {
        let _ = self.tx.send(Message::Retry);
    }

    pub fn snapshot(&self) -> Snapshot {
        self.snapshot.lock().map(|s| s.clone()).unwrap_or_default()
    }

    pub fn control(&self) -> Control {
        Control {
            tx: self.tx.clone(),
        }
    }
}

impl Drop for Handle {
    fn drop(&mut self) {
        let _ = self.tx.send(Message::Shutdown);
        if let Some(w) = self.worker.take() {
            let _ = w.join();
        }
    }
}

struct Active {
    started_at: i64,
    occurrence_id: String,
    id: i64,
    revision: u64,
    item: QueueItem,
    listened_ms: i64,
    duration_ms: Option<i64>,
    last: Instant,
    state: PlayState,
    local_play: bool,
    queued: Scrobble,
    starlisten: starlisten::Qualification,
    now_playing: Scrobble,
    last_checkpoint: Instant,
}

/// Whether an observation is the old track lingering after an explicit end.
///
/// The suppression expires when the player acknowledges stop or advances its
/// revision. Until then, restarting the same revision would manufacture a
/// second history row between the UI command and the audio thread handling it.
fn suppresses_start(suppressed: &mut Option<u64>, revision: u64, state: PlayState) -> bool {
    match *suppressed {
        Some(old) if state == PlayState::Stopped || revision != old => {
            *suppressed = None;
            false
        }
        Some(_) => true,
        None => false,
    }
}

fn run(rx: Receiver<Message>, store: Store, enabled: Scrobble, out: Arc<Mutex<Snapshot>>) {
    run_with(rx, store, enabled, out, delivery::submit)
}

fn run_with(
    rx: Receiver<Message>,
    store: Store,
    mut enabled: Scrobble,
    out: Arc<Mutex<Snapshot>>,
    send: fn(Provider, &Credentials, delivery::Job) -> delivery::Reply,
) {
    let mut channels = Provider::ALL.map(|provider| (provider, delivery::Channel::default()));
    // The worker starts before the window knows whether it is a mirror.
    // Even old, pending rows belong to the elected playback owner.
    let mut owns_playback = false;
    let mut active: Option<Active> = None;
    let mut suppressed_revision: Option<u64> = None;
    let mut inherited: Option<(u64, ListenClock)> = None;
    let mut stop = false;
    while !stop {
        match rx.recv_timeout(Duration::from_millis(500)) {
            Ok(Message::Adopt(revision, clock)) => {
                inherited = Some((revision, clock));
            }
            Ok(Message::Release(revision, reply)) => {
                if let Some((_, clock)) = inherited.as_ref().filter(|(rev, _)| *rev == revision) {
                    if reply.send(clock.clone()).is_ok() {
                        inherited = None;
                        suppressed_revision = Some(revision);
                    }
                } else if active.as_ref().is_some_and(|a| a.revision == revision) {
                    accrue(active.as_mut(), Instant::now());
                    qualify(&store, active.as_mut(), enabled);
                    let a = active.as_ref().unwrap();
                    let clock = ListenClock {
                        occurrence_id: a.occurrence_id.clone(),
                        started_at: a.started_at,
                        listened_ms: a.listened_ms,
                        credited: a.local_play,
                    };
                    if reply.send(clock).is_ok() {
                        suppressed_revision = Some(revision);
                        finish_active(&store, &mut active, "interrupted", false, enabled);
                    }
                }
            }
            Ok(Message::Observe {
                owner,
                revision,
                state,
                item,
                position,
                duration,
                at,
            }) => {
                accrue(active.as_mut(), at);
                owns_playback = owner;
                if !owner {
                    finish_active(
                        &store,
                        &mut active,
                        "interrupted",
                        false,
                        Scrobble::default(),
                    );
                } else {
                    let suppress_start =
                        suppresses_start(&mut suppressed_revision, revision, state);
                    let changed = active.as_ref().is_some_and(|a| a.revision != revision);
                    if changed {
                        finish_active(&store, &mut active, "played", true, enabled);
                    }
                    // A credited occurrence already has a history row and delivery
                    // owner. Keep its clock for a return trip without inserting another.
                    if inherited.as_ref().is_some_and(|(rev, _)| {
                        *rev < revision || (*rev == revision && state == PlayState::Stopped)
                    }) {
                        inherited = None;
                    }
                    let seed = inherited
                        .as_ref()
                        .filter(|(rev, _)| *rev == revision)
                        .map(|(_, c)| c);
                    if active.is_none()
                        && state != PlayState::Stopped
                        && !suppress_start
                        && !seed.is_some_and(|c| c.credited)
                    {
                        if let Some(item) = item {
                            let item = *item;
                            let duration_ms =
                                (duration > 0.0).then_some((duration * 1000.0) as i64);
                            let started_at =
                                seed.map_or_else(crate::library::db::now_secs, |c| c.started_at);
                            match store.start(&item, duration_ms, started_at) {
                                Ok(id) => {
                                    let clock = seed.cloned();
                                    if clock.is_some() {
                                        inherited = None;
                                    }
                                    active = Some(Active {
                                        started_at,
                                        occurrence_id: clock
                                            .as_ref()
                                            .map(|c| c.occurrence_id.clone())
                                            .unwrap_or_else(|| uuid::Uuid::new_v4().to_string()),
                                        id,
                                        revision,
                                        item,
                                        listened_ms: clock.map_or(0, |c| c.listened_ms),
                                        duration_ms,
                                        last: at,
                                        state,
                                        local_play: false,
                                        queued: Scrobble::default(),
                                        starlisten: starlisten::Qualification::default(),
                                        now_playing: Scrobble::default(),
                                        last_checkpoint: at,
                                    })
                                }
                                Err(e) => tracing::error!("cannot record play: {e}"),
                            }
                        }
                    }
                    if let Some(a) = active.as_mut() {
                        a.state = state;
                        if duration > 0.0 {
                            a.duration_ms = Some((duration * 1000.0) as i64);
                        }
                        if state == PlayState::Stopped {
                            let natural = duration > 0.0 && position >= duration - 0.75;
                            finish_active(
                                &store,
                                &mut active,
                                if natural { "played" } else { "interrupted" },
                                natural,
                                enabled,
                            );
                        }
                    }
                    qualify(&store, active.as_mut(), enabled);
                }
            }
            Ok(Message::ManualEnd { suppress_revision }) => {
                accrue(active.as_mut(), Instant::now());
                if suppress_revision {
                    suppressed_revision = active.as_ref().map(|a| a.revision);
                }
                finish_active(&store, &mut active, "skipped", false, enabled);
            }
            Ok(Message::Enabled(Provider::Starlisten, on, at)) => {
                // Settle the interval under the old switch, even if the
                // threshold fell between playback observations.
                accrue(active.as_mut(), at);
                qualify(&store, active.as_mut(), enabled);
                enabled.starlisten = on;
            }
            Ok(Message::Enabled(p, on, _)) => {
                enabled.set(p, on);
                qualify(&store, active.as_mut(), enabled);
            }
            Ok(Message::Retry) if !owns_playback => (),
            Ok(Message::Retry) => {
                if let Err(e) = store.retry_all() {
                    tracing::warn!("cannot retry scrobbles: {e}");
                }
            }
            Ok(Message::Shutdown) => {
                accrue(active.as_mut(), Instant::now());
                finish_active(&store, &mut active, "interrupted", false, enabled);
                stop = true;
            }
            Err(crossbeam_channel::RecvTimeoutError::Disconnected) => break,
            Err(crossbeam_channel::RecvTimeoutError::Timeout) => {
                accrue(active.as_mut(), Instant::now());
                qualify(&store, active.as_mut(), enabled);
            }
        }

        let credentials = Credentials::load().ok().map(Arc::new);
        for (provider, channel) in &mut channels {
            let result = if !owns_playback {
                channel.relinquish(&store)
            } else if let Some(creds) = &credentials {
                channel.tick(
                    &store,
                    *provider,
                    !stop && enabled.enabled(*provider),
                    Arc::clone(creds),
                    active.as_mut(),
                    send,
                )
            } else {
                channel.relinquish(&store)
            };
            if result.is_err() {
                tracing::warn!(%provider, "cannot update delivery queue");
            }
        }
        publish(&store, enabled, &out);
    }
}

fn accrue(active: Option<&mut Active>, now: Instant) {
    let Some(a) = active else { return };
    if a.state == PlayState::Playing {
        a.listened_ms += now.duration_since(a.last).as_millis().min(i64::MAX as u128) as i64;
    }
    a.last = now;
}

fn local_threshold(duration_ms: Option<i64>) -> i64 {
    duration_ms.map(|d| (d / 2).min(240_000)).unwrap_or(240_000)
}

fn network_duration(item: &QueueItem, duration: Option<i64>, listened: i64) -> Option<i64> {
    duration.filter(|&d| {
        d > 30_000
            && listened >= local_threshold(duration)
            && [&item.artist, &item.title]
                .iter()
                .all(|s| s.as_deref().is_some_and(|v| !v.trim().is_empty()))
    })
}

fn qualify(store: &Store, active: Option<&mut Active>, enabled: Scrobble) {
    let Some(a) = active else { return };
    if !a.local_play && a.listened_ms >= local_threshold(a.duration_ms) {
        let ratio = a
            .duration_ms
            .filter(|d| *d > 0)
            .map(|d| (a.listened_ms as f64 / d as f64).clamp(0.0, 1.0));
        if store
            .mark_play(a.id, &a.item.uri.to_string(), ratio)
            .is_ok()
        {
            a.local_play = true;
        }
    }
    if let Some(duration_ms) = network_duration(&a.item, a.duration_ms, a.listened_ms) {
        for p in Provider::ALL {
            if p == Provider::Starlisten {
                a.starlisten
                    .qualify(store, a.id, &a.item, duration_ms, enabled.starlisten);
            } else if enabled.enabled(p)
                && !a.queued.enabled(p)
                && Store::insert_delivery(&store.conn, a.id, p).is_ok()
            {
                a.queued.set(p, true);
            }
        }
    }
    if a.last_checkpoint.elapsed() >= Duration::from_secs(5) {
        let _ = store.checkpoint(a.id, a.listened_ms, a.duration_ms);
        a.last_checkpoint = Instant::now();
    }
}

fn finish_active(
    store: &Store,
    active: &mut Option<Active>,
    outcome: &str,
    natural: bool,
    enabled: Scrobble,
) {
    let Some(mut a) = active.take() else { return };
    if natural && !a.local_play {
        let ratio = a
            .duration_ms
            .filter(|d| *d > 0)
            .map(|d| (a.listened_ms as f64 / d as f64).clamp(0.0, 1.0));
        if store
            .mark_play(a.id, &a.item.uri.to_string(), ratio)
            .is_ok()
        {
            a.local_play = true;
        }
    }
    qualify(store, Some(&mut a), enabled);
    let skip = outcome == "skipped" && !a.local_play;
    let final_outcome = if a.local_play { "played" } else { outcome };
    let _ = store.finish(
        a.id,
        &a.item.uri.to_string(),
        a.listened_ms,
        a.duration_ms,
        final_outcome,
        skip,
    );
}

fn publish(store: &Store, enabled: Scrobble, out: &Arc<Mutex<Snapshot>>) {
    let creds = Credentials::load().unwrap_or_default();
    let Ok((providers, pending)) = store.provider_status(enabled, &creds) else {
        return;
    };
    let snap = Snapshot {
        providers,
        // Five are visible at once; retain enough in the lightweight snapshot
        // for the History module to be useful as a scrollable recent log.
        recent: store.recent(100).unwrap_or_default(),
        pending,
    };
    if let Ok(mut held) = out.lock() {
        *held = snap;
    }
}

fn submit_now_playing(
    item: &QueueItem,
    duration_ms: Option<i64>,
    transport: Transport<'_>,
) -> std::result::Result<(), Failure> {
    let artist = item.artist.as_deref().unwrap_or_default();
    let title = item.title.as_deref().unwrap_or_default();
    match transport {
        Transport::Lastfm(c) => {
            let mut fields = vec![
                ("api_key".into(), c.api_key.clone()),
                ("artist".into(), artist.into()),
                ("method".into(), "track.updateNowPlaying".into()),
                ("sk".into(), c.session_key.clone()),
                ("track".into(), title.into()),
            ];
            if let Some(v) = &item.album {
                fields.push(("album".into(), v.clone()));
            }
            if let Some(v) = &item.album_artist {
                fields.push(("albumArtist".into(), v.clone()));
            }
            if let Some(v) = item.track_no {
                fields.push(("trackNumber".into(), v.to_string()));
            }
            if let Some(v) = duration_ms {
                fields.push(("duration".into(), (v / 1000).to_string()));
            }
            lastfm_call(fields, &c.api_secret).map(|_| ())
        }
        Transport::Listenbrainz(c) => {
            let payload = serde_json::json!({
                "listen_type": "playing_now",
                "payload": [{
                    "track_metadata": {
                        "artist_name": artist,
                        "track_name": title,
                        "release_name": item.album,
                        "additional_info": {
                            "duration_ms": duration_ms,
                            "tracknumber": item.track_no,
                            "release_artist_name": item.album_artist,
                            "media_player": "staramp",
                            "submission_client": "staramp",
                            "submission_client_version": env!("CARGO_PKG_VERSION")
                        }
                    }
                }]
            });
            listenbrainz_call(&payload, c)
        }
    }
}

fn http_agent() -> ureq::Agent {
    starcore::net::agent(concat!("staramp/", env!("CARGO_PKG_VERSION")))
}

fn lastfm_signature(fields: &[(String, String)], secret: &str) -> String {
    let mut sorted = fields.to_vec();
    sorted.sort_by(|a, b| a.0.cmp(&b.0));
    let mut text = String::new();
    for (k, v) in sorted {
        text.push_str(&k);
        text.push_str(&v);
    }
    text.push_str(secret);
    format!("{:x}", md5::compute(text))
}

fn lastfm_call(
    mut fields: Vec<(String, String)>,
    secret: &str,
) -> std::result::Result<serde_json::Value, Failure> {
    let sig = lastfm_signature(&fields, secret);
    fields.push(("api_sig".into(), sig));
    fields.push(("format".into(), "json".into()));
    let response = http_agent()
        .post("https://ws.audioscrobbler.com/2.0/")
        .send_form(fields.iter().map(|(k, v)| (k.as_str(), v.as_str())))
        .map_err(|_| Failure::Temporary(None))?;
    // Last.fm may use HTTP 400 for an invalid session. Check its service
    // code before deciding to isolate the request.
    let status = Failure::check(&response);
    if let Err(error @ (Failure::Temporary(_) | Failure::Credentials)) = status {
        return Err(error);
    }
    let body: serde_json::Value = response
        .into_body()
        .read_json()
        .map_err(|_| status.err().unwrap_or(Failure::Temporary(None)))?;
    if let Some(error) = body.get("error") {
        return Err(match error.as_i64() {
            Some(4 | 9 | 10 | 13 | 26) => Failure::Credentials,
            Some(6) => Failure::Rejected,
            _ => Failure::Temporary(None),
        });
    }
    status?;
    Ok(body)
}

fn lastfm_scrobble_batch(batch: &[Submission], c: &LastfmCredentials) -> delivery::Reply {
    let mut f = vec![
        ("api_key".into(), c.api_key.clone()),
        ("method".into(), "track.scrobble".into()),
        ("sk".into(), c.session_key.clone()),
    ];
    for (i, s) in batch.iter().enumerate() {
        f.push((format!("artist[{i}]"), s.artist.clone()));
        f.push((format!("timestamp[{i}]"), s.started_at.to_string()));
        f.push((format!("track[{i}]"), s.title.clone()));
        if let Some(v) = &s.album {
            f.push((format!("album[{i}]"), v.clone()));
        }
        if let Some(v) = &s.album_artist {
            f.push((format!("albumArtist[{i}]"), v.clone()));
        }
        if let Some(v) = s.track_no {
            f.push((format!("trackNumber[{i}]"), v.to_string()));
        }
        if let Some(v) = s.duration_secs {
            f.push((format!("duration[{i}]"), v.to_string()));
        }
    }
    let body = lastfm_call(f, &c.api_secret)?;
    lastfm_outcomes(&body, batch.len())
}

fn lastfm_outcomes(body: &serde_json::Value, count: usize) -> delivery::Reply {
    let invalid = Failure::Temporary(None);
    let rows = body.pointer("/scrobbles/scrobble").ok_or(invalid)?;
    let rows = rows
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_else(|| std::slice::from_ref(rows));
    if rows.len() != count {
        return Err(invalid);
    }
    rows.iter()
        .map(|row| {
            let code = row.pointer("/ignoredMessage/code").ok_or(invalid)?;
            match code.as_u64().or_else(|| code.as_str()?.parse().ok()) {
                Some(0) => Ok(Outcome::Sent),
                Some(_) => Ok(Outcome::Rejected("Last.fm ignored the scrobble")),
                None => Err(invalid),
            }
        })
        .collect()
}

fn listenbrainz_scrobble_batch(
    batch: &[Submission],
    c: &ListenbrainzCredentials,
) -> std::result::Result<(), Failure> {
    let listens: Vec<_> = batch
        .iter()
        .map(|s| {
            serde_json::json!({
                "listened_at": s.started_at,
                "track_metadata": {
                    "artist_name": s.artist,
                    "track_name": s.title,
                    "release_name": s.album,
                    "additional_info": {
                        "duration_ms": s.duration_secs.map(|v| v * 1000),
                        "tracknumber": s.track_no,
                        "release_artist_name": s.album_artist,
                        "media_player": "staramp",
                        "submission_client": "staramp",
                        "submission_client_version": env!("CARGO_PKG_VERSION")
                    }
                }
            })
        })
        .collect();
    let payload = serde_json::json!({
        "listen_type": if batch.len() == 1 { "single" } else { "import" },
        "payload": listens
    });
    listenbrainz_call(&payload, c)
}

fn listenbrainz_call(
    payload: &serde_json::Value,
    c: &ListenbrainzCredentials,
) -> std::result::Result<(), Failure> {
    let response = http_agent()
        .post("https://api.listenbrainz.org/1/submit-listens")
        .header("Authorization", format!("Token {}", c.token))
        .send_json(payload)
        .map_err(|_| Failure::Temporary(None))?;
    Failure::check(&response)
}

fn prompt(label: &str, hidden: bool) -> Result<String> {
    if hidden {
        return rpassword::prompt_password(format!("{label}: ")).context("reading secret");
    }
    print!("{label}: ");
    io::stdout().flush()?;
    let mut value = String::new();
    io::stdin().read_line(&mut value)?;
    Ok(value.trim().to_string())
}

#[derive(Clone)]
pub struct LastfmPending {
    api_key: String,
    api_secret: String,
    token: String,
    pub url: String,
}

pub fn begin_lastfm(api_key: String, api_secret: String) -> Result<LastfmPending> {
    anyhow::ensure!(
        !api_key.trim().is_empty() && !api_secret.trim().is_empty(),
        "API key and shared secret are required"
    );
    let api_key = api_key.trim().to_string();
    let api_secret = api_secret.trim().to_string();
    let token = lastfm_call(
        vec![
            ("api_key".into(), api_key.clone()),
            ("method".into(), "auth.getToken".into()),
        ],
        &api_secret,
    )
    .map_err(|e| anyhow::anyhow!(e.message()))?
    .get("token")
    .and_then(|v| v.as_str())
    .context("Last.fm returned no token")?
    .to_string();
    let url = format!("https://www.last.fm/api/auth/?api_key={api_key}&token={token}");
    let _ = webbrowser::open(&url);
    Ok(LastfmPending {
        api_key,
        api_secret,
        token,
        url,
    })
}

pub fn complete_lastfm(pending: &LastfmPending) -> Result<String> {
    let session = lastfm_call(
        vec![
            ("api_key".into(), pending.api_key.clone()),
            ("method".into(), "auth.getSession".into()),
            ("token".into(), pending.token.clone()),
        ],
        &pending.api_secret,
    )
    .map_err(|e| anyhow::anyhow!(e.message()))?;
    let session = session
        .get("session")
        .context("Last.fm returned no session")?;
    let username = session
        .get("name")
        .and_then(|v| v.as_str())
        .unwrap_or_default()
        .to_string();
    let mut creds = Credentials::load()?;
    creds.lastfm = LastfmCredentials {
        api_key: pending.api_key.clone(),
        api_secret: pending.api_secret.clone(),
        session_key: session
            .get("key")
            .and_then(|v| v.as_str())
            .context("Last.fm returned no session key")?
            .into(),
        username: username.clone(),
    };
    creds.save()?;
    Ok(username)
}

pub fn authenticate_listenbrainz(token: String) -> Result<String> {
    let token = token.trim().to_string();
    anyhow::ensure!(!token.is_empty(), "token is required");
    let response = http_agent()
        .get("https://api.listenbrainz.org/1/validate-token")
        .header("Authorization", format!("Token {token}"))
        .call()?;
    let status = response.status().as_u16();
    let body: serde_json::Value = response.into_body().read_json()?;
    anyhow::ensure!(
        status == 200 && body.get("valid").and_then(|v| v.as_bool()) == Some(true),
        "ListenBrainz rejected that token"
    );
    let username = body
        .get("user_name")
        .and_then(|v| v.as_str())
        .unwrap_or_default()
        .to_string();
    let mut creds = Credentials::load()?;
    creds.listenbrainz = ListenbrainzCredentials {
        token,
        username: username.clone(),
    };
    creds.save()?;
    Ok(username)
}

pub fn auth(provider: Provider) -> Result<()> {
    match provider {
        Provider::Lastfm => {
            let api_key = prompt("Last.fm API key", false)?;
            let api_secret = prompt("Last.fm shared secret", true)?;
            let pending = begin_lastfm(api_key, api_secret)?;
            println!("Authorize Staramp here:\n{}", pending.url);
            let _ = prompt("Press Enter after authorizing", false)?;
            complete_lastfm(&pending)?;
        }
        Provider::Listenbrainz => {
            let token = prompt("ListenBrainz user token", true)?;
            authenticate_listenbrainz(token)?;
        }
        Provider::Starlisten => {
            let server = prompt("str/LISTEN HTTPS server", false)?;
            let token = prompt("str/LISTEN device token", true)?;
            starlisten::Credentials::check(&server, &token)?.save()?;
        }
    }
    println!("{} authenticated", provider.label());
    Ok(())
}

pub fn logout(provider: Provider) -> Result<()> {
    let mut creds = Credentials::load()?;
    match provider {
        Provider::Lastfm => creds.lastfm = LastfmCredentials::default(),
        Provider::Listenbrainz => creds.listenbrainz = ListenbrainzCredentials::default(),
        Provider::Starlisten => creds.starlisten = starlisten::Credentials::default(),
    }
    creds.save()?;
    let path = crate::paths::config_file()?;
    crate::config::edit::set(
        &path,
        "scrobble",
        provider.key(),
        &crate::config::edit::Value::Bool(false),
    )?;
    println!("{} credentials removed", provider.label());
    Ok(())
}

pub fn print_status() -> Result<()> {
    let cfg = crate::config::Config::load()?;
    let creds = Credentials::load()?;
    let store = Store::open()?;
    let (providers, pending) = store.provider_status(cfg.scrobble, &creds)?;
    for status in providers {
        let p = status.provider;
        let who = status.username;
        println!(
            "{:<12} {:<8} {}{} · {} pending",
            p.label(),
            if status.enabled {
                "enabled"
            } else {
                "disabled"
            },
            if status.configured {
                "authenticated"
            } else {
                "not authenticated"
            },
            if let Some(server) = status.server {
                format!(" at {server}")
            } else if who.is_empty() {
                String::new()
            } else {
                format!(" as {who}")
            },
            status.pending
        );
    }
    println!("pending      {pending}");
    Ok(())
}

pub fn print_snapshot() -> Result<()> {
    let cfg = crate::config::Config::load()?;
    let creds = Credentials::load()?;
    let store = Store::open()?;
    let (statuses, pending) = store.provider_status(cfg.scrobble, &creds)?;
    let providers: Vec<_> = statuses
        .into_iter()
        .map(|s| {
            let mut provider = serde_json::json!({
                "name": s.provider.label(),
                "enabled": s.enabled,
                "authenticated": s.configured,
                "username": s.username,
                "pending": s.pending,
            });
            if let Some(server) = s.server {
                provider["server"] = server.into();
            }
            provider
        })
        .collect();
    let recent: Vec<_> = store
        .recent(5)?
        .iter()
        .map(|r| {
            serde_json::json!({
                "title": r.title,
                "artist": r.artist,
                "album": r.album,
                "state": r.state(),
                "outcome": r.outcome,
            })
        })
        .collect();
    println!(
        "{}",
        serde_json::json!({
            "version": env!("CARGO_PKG_VERSION"),
            "protocol": crate::ipc::INTEGRATION_PROTOCOL,
            "providers": providers,
            "pending": pending,
            "recent": recent,
        })
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    mod eligibility;
    mod new_plays;

    fn memory_store() -> Store {
        let mut conn = Connection::open_in_memory().unwrap();
        migrate_schema(&mut conn).unwrap();
        Store { conn, index: None }
    }

    #[test]
    fn legacy_player_resetting_the_version_does_not_prevent_reopening() {
        let mut store = memory_store();
        store.conn.pragma_update(None, "user_version", 2).unwrap();
        migrate_schema(&mut store.conn).unwrap();
        let version: i64 = store
            .conn
            .pragma_query_value(None, "user_version", |row| row.get(0))
            .unwrap();
        assert_eq!(version, 6);
    }

    #[test]
    fn pending_is_limited_per_destination_and_never_guesses_a_provider() {
        let store = memory_store();
        let mut item = QueueItem::new(crate::playlist::uri::TrackUri::parse("test.flac"));
        item.artist = Some("Artist".into());
        item.title = Some("Title".into());
        for i in 0..55 {
            let id = store.start(&item, Some(180_000), i).unwrap();
            Store::insert_delivery(&store.conn, id, Provider::Lastfm).unwrap();
        }
        let id = store.start(&item, Some(180_000), 56).unwrap();
        for p in Provider::ALL {
            Store::insert_delivery(&store.conn, id, p).unwrap();
            Store::insert_delivery(&store.conn, id, p).unwrap();
        }
        store
            .conn
            .execute(
                "INSERT INTO scrobble_delivery(history_id,provider) VALUES (?1,'unknown')",
                [id],
            )
            .unwrap();
        store.retry_all().unwrap();
        assert_eq!(store.pending(Provider::Lastfm, false).unwrap().len(), 50);
        let batch = store.pending(Provider::Listenbrainz, false).unwrap();
        assert_eq!(batch.len(), 1);
        assert_eq!(batch[0].id, id);
        let mut credentials = Credentials::default();
        credentials.listenbrainz.token = "fixture".into();
        let mut channel = delivery::Channel::default();
        channel
            .tick(
                &store,
                Provider::Listenbrainz,
                true,
                Arc::new(credentials),
                None,
                |_, _, _| Ok(vec![Outcome::Sent]),
            )
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(2);
        while !store
            .pending(Provider::Listenbrainz, false)
            .unwrap()
            .is_empty()
        {
            assert!(Instant::now() < deadline);
            channel.relinquish(&store).unwrap();
            thread::yield_now();
        }
        let (providers, total) = store
            .provider_status(Scrobble::default(), &Credentials::default())
            .unwrap();
        assert_eq!(total, 58);
        assert_eq!(
            providers.iter().map(|s| s.pending).collect::<Vec<_>>(),
            [56, 0, 1]
        );
        // Even a legacy worker must not select a staged str/LISTEN row.
        let legacy: i64 = store
            .conn
            .query_row(
                "SELECT count(*) FROM scrobble_delivery
            WHERE provider='starlisten' AND state IN ('pending','retry')",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(legacy, 0);
    }

    #[test]
    fn malformed_credentials_cannot_be_overwritten_or_echoed() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("credentials.toml");
        std::fs::write(&file, "[lastfm]\napi_key = private-value").unwrap();
        let err = Credentials::read(&file).err().unwrap();
        assert_eq!(format!("{err:#}"), "invalid credentials.toml");
    }

    #[test]
    fn import_auditions_have_no_activity_receiver() {
        let mut handle = Handle::inactive();
        let item = QueueItem::new(crate::playlist::uri::TrackUri::parse("audition.flac"));
        handle.observe(true, 1, PlayState::Playing, Some(item), 90.0, 180.0);
        assert!(handle.tx.send(Message::Retry).is_err());
        assert!(handle.worker.is_none());
    }

    #[test]
    fn local_threshold_is_half_or_four_minutes() {
        assert_eq!(local_threshold(Some(60_000)), 30_000);
        assert_eq!(local_threshold(Some(600_000)), 240_000);
        assert_eq!(local_threshold(None), 240_000);
    }

    #[test]
    fn lastfm_signature_sorts_fields() {
        let f = vec![
            ("track".into(), "Song".into()),
            ("artist".into(), "Artist".into()),
        ];
        assert_eq!(
            lastfm_signature(&f, "secret"),
            format!("{:x}", md5::compute("artistArtisttrackSongsecret"))
        );
    }

    #[test]
    fn recent_names_fall_back_to_uri() {
        let r = Recent {
            uri: "A/B.flac".into(),
            ..Recent::default()
        };
        assert_eq!(r.name(), "A/B.flac");
    }

    #[test]
    fn recent_names_include_the_album_and_year() {
        let r = Recent {
            artist: Some("Artist".into()),
            title: Some("Track".into()),
            album: Some("Record".into()),
            year: Some(1999),
            uri: "record/track.flac".into(),
            ..Recent::default()
        };
        assert_eq!(r.name(), "Artist — Track (Record) · 1999");
    }

    #[test]
    fn equally_timed_history_keeps_the_newest_attempt_on_top() {
        let store = memory_store();
        let first = QueueItem::new(crate::playlist::uri::TrackUri::parse("first.flac"));
        let second = QueueItem::new(crate::playlist::uri::TrackUri::parse("second.flac"));
        store.start(&first, Some(90_000), 100).unwrap();
        store.start(&second, Some(90_000), 100).unwrap();

        let recent = store.recent(2).unwrap();
        assert_eq!(recent[0].uri, "second.flac");
        assert_eq!(recent[1].uri, "first.flac");
    }

    #[test]
    fn an_ended_revision_cannot_restart_from_a_stale_observation() {
        let mut suppressed = Some(7);
        assert!(suppresses_start(&mut suppressed, 7, PlayState::Playing));
        assert_eq!(suppressed, Some(7));

        assert!(!suppresses_start(&mut suppressed, 8, PlayState::Playing));
        assert_eq!(suppressed, None);

        let mut stopped = Some(7);
        assert!(!suppresses_start(&mut stopped, 7, PlayState::Stopped));
        assert_eq!(stopped, None);
    }

    #[test]
    fn a_qualified_play_credits_the_full_listen_exactly_once() {
        let store = memory_store();
        let item = QueueItem::new(crate::playlist::uri::TrackUri::parse("Album/song.flac"));
        let id = store.start(&item, Some(600_000), 100).unwrap();
        store.mark_play(id, "Album/song.flac", Some(0.5)).unwrap();
        store
            .finish(
                id,
                "Album/song.flac",
                420_000,
                Some(600_000),
                "played",
                false,
            )
            .unwrap();
        let stat: (i64, i64, i64) = store
            .conn
            .query_row(
                "SELECT play_count,skip_count,total_played_ms FROM track_stat WHERE uri=?1",
                ["Album/song.flac"],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .unwrap();
        assert_eq!(stat, (1, 0, 420_000));
    }

    #[test]
    fn an_early_manual_end_is_a_skip_not_a_play() {
        let store = memory_store();
        let item = QueueItem::new(crate::playlist::uri::TrackUri::parse("Album/song.flac"));
        let id = store.start(&item, Some(600_000), 100).unwrap();
        store
            .finish(
                id,
                "Album/song.flac",
                10_000,
                Some(600_000),
                "skipped",
                true,
            )
            .unwrap();
        let stat: (i64, i64, i64) = store
            .conn
            .query_row(
                "SELECT play_count,skip_count,total_played_ms FROM track_stat WHERE uri=?1",
                ["Album/song.flac"],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .unwrap();
        assert_eq!(stat, (0, 1, 10_000));
    }
}
