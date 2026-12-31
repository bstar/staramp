//! A phone owns its listening clock. The host owns metadata, receipts and
//! provider credentials. Neither the session clock nor a stream earns credit.
use super::*;
use crate::library::db::now_secs;
use rusqlite::{OpenFlags, OptionalExtension, TransactionBehavior};
use uuid::Uuid;

pub(super) const SCHEMA: &str = "
    CREATE TABLE IF NOT EXISTS mobile_receipt (
        device_id TEXT NOT NULL,
        occurrence_id TEXT NOT NULL,
        event_id TEXT NOT NULL UNIQUE,
        track_id TEXT NOT NULL,
        history_id INTEGER NOT NULL UNIQUE REFERENCES play_history(id),
        PRIMARY KEY(device_id, occurrence_id)
    );";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Listen {
    pub device_id: String,
    pub occurrence_id: String,
    pub track_id: String,
    started_at: i64,
    listened_ms: i64,
}

#[derive(Debug, PartialEq)]
pub(crate) enum Receipt {
    Accepted(String),
    Conflict,
    Missing,
    Ineligible,
}

impl Listen {
    pub fn valid(&self) -> bool {
        Uuid::parse_str(&self.occurrence_id)
            .is_ok_and(|id| !id.is_nil() && id.to_string() == self.occurrence_id)
            && !self.track_id.is_empty()
            && self.started_at > 0
            && self.listened_ms > 0
    }

    fn existing(&self, db: &Connection) -> Result<Option<Receipt>> {
        Ok(db
            .query_row(
                "SELECT m.event_id, m.track_id=?3 AND h.started_at=?4 AND h.listened_ms=?5
             FROM mobile_receipt m JOIN play_history h ON h.id=m.history_id
             WHERE m.device_id=?1 AND m.occurrence_id=?2",
                params![
                    self.device_id,
                    self.occurrence_id,
                    self.track_id,
                    self.started_at,
                    self.listened_ms
                ],
                |r| {
                    Ok(if r.get(1)? {
                        Receipt::Accepted(r.get(0)?)
                    } else {
                        Receipt::Conflict
                    })
                },
            )
            .optional()?)
    }

    pub fn accept(
        &self,
        lookup: impl FnOnce() -> Result<Option<(QueueItem, Option<i64>)>>,
    ) -> Result<Receipt> {
        let mut store = Store::open()?;
        // A saved receipt survives a removed track, a new session and changes
        // to the host's configuration. Never hold a write lock to load tags.
        if let Some(receipt) = self.existing(&store.conn)? {
            return Ok(receipt);
        }
        let Some((item, duration)) = lookup()? else {
            return Ok(Receipt::Missing);
        };
        store.index = Some(crate::paths::index_file()?);
        let enabled = crate::config::Config::load()?.scrobble;
        let credentials = Credentials::load()?;
        self.record(&mut store, &item, duration, enabled, &credentials)
    }

    pub(super) fn record(
        &self,
        store: &mut Store,
        item: &QueueItem,
        duration: Option<i64>,
        enabled: Scrobble,
        credentials: &Credentials,
    ) -> Result<Receipt> {
        let Some(duration) = network_duration(item, duration, self.listened_ms) else {
            return Ok(Receipt::Ineligible);
        };
        let now = now_secs();
        if self.listened_ms > duration
            || self.started_at > now
            || self.listened_ms > (now - self.started_at + 1) * 1000
            || [&item.artist, &item.title, &item.album, &item.album_artist]
                .into_iter()
                .flatten()
                .any(|tag| !credentials.starlisten.public_tag(tag))
        {
            return Ok(Receipt::Ineligible);
        }
        // The host's event UUID namespaces device-local occurrences for the
        // provider's owner-wide uniqueness constraint.
        let event = starlisten::Event::mobile(store, item, duration, &credentials.starlisten);
        let event_id = event.event_id.to_string();
        let tx = store
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if let Some(receipt) = self.existing(&tx)? {
            return Ok(receipt);
        }
        let id = Store::insert_history(&tx, item, Some(duration), self.started_at)?;
        tx.execute(
            "UPDATE play_history SET listened_ms=?2,local_play=1,outcome='played',
                    ended_at=?3,updated_at=?3 WHERE id=?1",
            params![id, self.listened_ms, now],
        )?;
        tx.execute(
            "INSERT INTO mobile_receipt(device_id,occurrence_id,event_id,track_id,history_id)
                    VALUES(?1,?2,?3,?4,?5)",
            params![
                self.device_id,
                self.occurrence_id,
                event_id,
                self.track_id,
                id
            ],
        )?;
        // Offline events can arrive out of order.
        tx.execute("INSERT INTO track_stat(uri,play_count,total_played_ms,first_played_at,last_played_at,completion_ratio)
                    VALUES(?1,1,?2,?3,?3,?4) ON CONFLICT(uri) DO UPDATE SET
                    play_count=play_count+1,total_played_ms=total_played_ms+excluded.total_played_ms,
                    first_played_at=min(COALESCE(first_played_at,?3),?3),
                    last_played_at=max(COALESCE(last_played_at,?3),?3),
                    completion_ratio=CASE WHEN COALESCE(last_played_at,?3)<=?3 THEN ?4 ELSE completion_ratio END",
                    params![item.uri.to_string(),self.listened_ms,self.started_at,self.listened_ms as f64 / duration as f64])?;
        for provider in Provider::ALL {
            if enabled.enabled(provider) {
                if provider == Provider::Starlisten {
                    event.insert(&tx, id)?;
                } else {
                    Store::insert_delivery(&tx, id, provider)?;
                }
            }
        }
        tx.commit()?;
        Ok(Receipt::Accepted(event_id))
    }
}

// Never initialize or migrate an activity database just for browsing.
// A mobile receipt implies that the intake transaction installed the schema.
fn open_queue(path: &std::path::Path) -> Result<Option<Store>> {
    if !path.is_file() {
        return Ok(None);
    }
    let conn = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_WRITE)?;
    if !conn.table_exists(None, "mobile_receipt")?
        || !conn
            .prepare("SELECT 1 FROM mobile_receipt LIMIT 1")?
            .exists([])?
    {
        return Ok(None);
    }
    Ok(Some(Store { conn, index: None }))
}

// Keep the headless worker independent of playback ownership and never
// create history just for serving media. Dropping the sender stops polling.
pub(crate) fn spawn() -> Result<Sender<()>> {
    let path = crate::paths::activity_file()?;
    let (tx, rx) = crossbeam_channel::bounded(1);
    thread::Builder::new()
        .name("mobile-delivery".into())
        .spawn(move || {
            let mut channels = Provider::ALL.map(|p| (p, delivery::Channel::mobile()));
            let mut store = None;
            while let Err(crossbeam_channel::RecvTimeoutError::Timeout) =
                rx.recv_timeout(Duration::from_secs(1))
            {
                if store.is_none() {
                    store = match open_queue(&path) {
                        Ok(queue) => queue,
                        Err(_) => {
                            tracing::warn!("cannot open mobile delivery queue");
                            continue;
                        }
                    };
                }
                let Some(db) = &store else { continue };
                let settings = crate::config::Config::load()
                    .and_then(|cfg| Ok((cfg.scrobble, Arc::new(Credentials::load()?))));
                let Ok((enabled, credentials)) = settings else {
                    for (_, channel) in &mut channels {
                        let _ = channel.relinquish(db);
                    }
                    continue;
                };
                for (provider, channel) in &mut channels {
                    if channel
                        .tick(
                            db,
                            *provider,
                            enabled.enabled(*provider),
                            credentials.clone(),
                            None,
                            delivery::submit,
                        )
                        .is_err()
                    {
                        tracing::warn!(%provider, "cannot update mobile delivery queue");
                    }
                }
            }
        })?;
    Ok(tx)
}
