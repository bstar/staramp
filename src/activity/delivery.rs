//! Only the activity worker touches SQLite. Give each provider at most one
//! outstanding HTTP call. A slow response can never hold the playback clock,
//! a database transaction, another provider, or shutdown.
use super::*;
use crate::library::db::now_secs;
use rusqlite::OptionalExtension;
use starlisten::wire;
use uuid::Uuid;

pub(super) const SCHEMA: &str = "
    CREATE TABLE IF NOT EXISTS scrobble_pause (
        provider TEXT PRIMARY KEY,
        failures INTEGER NOT NULL DEFAULT 0,
        retry_at INTEGER NOT NULL DEFAULT 0,
        server_until INTEGER NOT NULL DEFAULT 0,
        invalid_auth TEXT
    );";

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Failure {
    Temporary(Option<i64>),
    Credentials,
    Rejected,
}

fn retry_after(header: &str) -> Option<i64> {
    if let Ok(seconds) = header.trim().parse::<u64>() {
        // Round up because the database clock uses whole seconds.
        return Some(
            now_secs()
                .saturating_add(1)
                .saturating_add(i64::try_from(seconds).unwrap_or(i64::MAX)),
        );
    }
    let date = httpdate::parse_http_date(header).ok()?;
    Some(date.duration_since(std::time::UNIX_EPOCH).ok()?.as_secs() as i64)
}

impl Failure {
    pub(super) fn check(response: &ureq::http::Response<ureq::Body>) -> Result<(), Self> {
        match response.status().as_u16() {
            200..=299 => Ok(()),
            401 | 403 => Err(Self::Credentials),
            400 | 413 | 422 => Err(Self::Rejected),
            _ => Err(Self::Temporary(
                response
                    .headers()
                    .get("Retry-After")
                    .and_then(|v| v.to_str().ok())
                    .and_then(retry_after)
                    // Even an undated 429 on now playing applies to uploads.
                    .or_else(|| (response.status().as_u16() == 429).then_some(0)),
            )),
        }
    }

    pub(super) fn message(self) -> &'static str {
        match self {
            Self::Temporary(_) => "provider temporarily unavailable",
            Self::Credentials => "authentication required",
            Self::Rejected => "submission rejected",
        }
    }
}

#[derive(Debug, PartialEq)]
pub(super) enum Outcome {
    Sent,
    Rejected(&'static str),
}
pub(super) type Reply = Result<Vec<Outcome>, Failure>;

impl Credentials {
    // Only a change to this provider's authorization releases a 401/403.
    // Persist no bearer tokens, server response bodies or request metadata.
    fn fingerprint(&self, p: Provider) -> String {
        let bytes = match p {
            Provider::Lastfm => serde_json::to_vec(&self.lastfm),
            Provider::Listenbrainz => serde_json::to_vec(&self.listenbrainz),
            Provider::Starlisten => serde_json::to_vec(&self.starlisten),
        }
        .expect("credentials contain only strings");
        blake3::hash(&bytes).to_hex().to_string()
    }

    pub(super) fn authenticated(&self, db: &Connection, p: Provider) -> Result<bool> {
        Ok(self.configured(p)
            && !db
                .prepare_cached(
                    "SELECT 1 FROM scrobble_pause WHERE provider=?1 AND invalid_auth=?2",
                )?
                .exists(params![p.key(), self.fingerprint(p)])?)
    }
}

struct Attempt {
    provider: Provider,
    auth: String,
    ids: Vec<i64>,
}

impl Attempt {
    fn record(&self, db: &Connection, now: i64, result: &Reply) -> Result<()> {
        // Presence is ephemeral. A failed heartbeat must not starve a durable
        // listen, or a successful one reset the listen's backoff. Only share
        // provider-wide restrictions with the durable queue.
        if self.ids.is_empty()
            && !matches!(
                result,
                Err(Failure::Credentials | Failure::Temporary(Some(_)))
            )
        {
            return Ok(());
        }
        let tx = db.unchecked_transaction()?;
        let key = self.provider.key();
        let mut retry_at = 0;
        match result {
            Err(Failure::Temporary(until)) => {
                let failures: i64 = tx
                    .query_row(
                        "SELECT failures FROM scrobble_pause WHERE provider=?1",
                        [key],
                        |r| r.get(0),
                    )
                    .optional()?
                    .unwrap_or(0);
                let delay = (30_i64 << failures.clamp(0, 7)).min(3600);
                retry_at = (now + delay).max(until.unwrap_or(0));
                tx.execute(
                    "INSERT OR REPLACE INTO scrobble_pause(provider,failures,retry_at,server_until)
                            VALUES(?1,?2,?3,?4)",
                    params![key, failures + 1, retry_at, until.unwrap_or(0)],
                )?;
            }
            Err(Failure::Credentials) => {
                tx.execute(
                    "INSERT OR REPLACE INTO scrobble_pause(provider,invalid_auth) VALUES(?1,?2)",
                    params![key, self.auth],
                )?;
            }
            _ => {
                tx.execute("DELETE FROM scrobble_pause WHERE provider=?1", [key])?;
            }
        }
        for (i, id) in self.ids.iter().enumerate() {
            let (state, error) = match result {
                Ok(results) => match results[i] {
                    Outcome::Sent => ("sent", None),
                    Outcome::Rejected(reason) => ("rejected", Some(reason)),
                },
                // A request-level rejection cannot identify a bad row.
                // Retry each separately, including after a restart.
                Err(Failure::Rejected) if self.ids.len() > 1 => {
                    ("single", Some("retry separately"))
                }
                Err(Failure::Rejected) => ("rejected", Some("submission rejected")),
                Err(e) => (
                    if self.provider == Provider::Starlisten {
                        "queued"
                    } else {
                        "retry"
                    },
                    Some(e.message()),
                ),
            };
            tx.prepare_cached(
                "UPDATE scrobble_delivery SET
                state=CASE WHEN state='single' AND ?3 IN ('queued','retry') THEN 'single' ELSE ?3 END,
                attempts=attempts+1, next_retry_at=?4, last_error=?5, submitted_at=?6
                WHERE provider=?1 AND history_id=?2 AND state!='sent'",
            )?.execute(params![
                key, id, state, retry_at, error, (state == "sent").then_some(now)
            ])?;
        }
        tx.commit()?;
        Ok(())
    }
}

pub(super) enum Job {
    Playing(Box<QueueItem>, Option<i64>),
    Legacy(Vec<Submission>),
    Starlisten(wire::Request),
}

pub(super) fn submit(p: Provider, credentials: &Credentials, job: Job) -> Reply {
    match job {
        Job::Starlisten(request) => {
            let agent = credentials
                .starlisten
                .delivery_agent()
                .map_err(|_| Failure::Temporary(None))?;
            credentials.starlisten.send(&agent, request)
        }
        Job::Legacy(batch) => match p {
            Provider::Lastfm => lastfm_scrobble_batch(&batch, &credentials.lastfm),
            Provider::Listenbrainz => {
                listenbrainz_scrobble_batch(&batch, &credentials.listenbrainz)
                    .map(|()| batch.iter().map(|_| Outcome::Sent).collect())
            }
            Provider::Starlisten => unreachable!(),
        },
        Job::Playing(item, duration) => {
            submit_now_playing(&item, duration, credentials.transport(p).unwrap()).map(|()| vec![])
        }
    }
}

struct Presence {
    history_id: i64,
    session: Uuid,
    auth: String,
    heartbeat: Instant,
}

#[derive(Default)]
pub(super) struct Channel {
    mobile: bool,
    pending: Option<(Attempt, Receiver<Reply>, Option<std::fs::File>)>,
    presence: Option<Presence>,
    reconnect: Option<Instant>,
}

impl Channel {
    pub(super) fn mobile() -> Self {
        Self {
            mobile: true,
            ..Self::default()
        }
    }

    fn presence_update(
        &mut self,
        active: Option<&Active>,
        credentials: &starlisten::Credentials,
        auth: &str,
    ) -> Option<Job> {
        if self.presence.as_ref().is_some_and(|s| s.auth != auth) {
            self.presence = None;
        }
        if let Some(current) = &mut self.presence {
            if active.is_none_or(|a| a.id != current.history_id) {
                let old = self.presence.take()?;
                return Some(Job::Starlisten(wire::update("stop", old.session)));
            }
            if Instant::now() >= current.heartbeat {
                current.heartbeat = Instant::now() + Duration::from_secs(15);
                return Some(Job::Starlisten(wire::update("heartbeat", current.session)));
            }
            return None;
        }
        let active = active?;
        if self.reconnect.is_some_and(|at| Instant::now() < at) {
            return None;
        }
        let session = Uuid::new_v4();
        let request = credentials.start(
            session,
            active.item.artist.as_deref()?,
            active.item.title.as_deref()?,
        )?;
        self.presence = Some(Presence {
            history_id: active.id,
            session,
            auth: auth.into(),
            heartbeat: Instant::now() + Duration::from_secs(15),
        });
        Some(Job::Starlisten(request))
    }

    fn poll(&mut self, db: &Connection) -> Result<()> {
        if let Some((attempt, rx, _lease)) = &self.pending {
            let result = match rx.try_recv() {
                Err(crossbeam_channel::TryRecvError::Empty) => return Ok(()),
                Ok(Ok(items)) if items.len() == attempt.ids.len() => Ok(items),
                Ok(Err(error)) => Err(error),
                _ => Err(Failure::Temporary(None)),
            };
            if result.is_err() && attempt.ids.is_empty() {
                self.presence = None;
                self.reconnect = Some(Instant::now() + Duration::from_secs(15));
            }
            attempt.record(db, now_secs(), &result)?;
            self.pending = None;
        }
        Ok(())
    }

    pub(super) fn tick(
        &mut self,
        store: &Store,
        provider: Provider,
        enabled: bool,
        credentials: Arc<Credentials>,
        active: Option<&mut Active>,
        send: fn(Provider, &Credentials, Job) -> Reply,
    ) -> Result<()> {
        let db = &store.conn;
        self.poll(db)?;
        if self.pending.is_some() || (!enabled && self.presence.is_none()) {
            return Ok(());
        }
        let key = provider.key();
        // Desktop and host own disjoint rows but share provider-wide pauses.
        // Also exclude a second host on another port until the reply commits.
        let lease = if let Some(path) = db.path().filter(|p| !p.is_empty()) {
            let file = std::fs::File::options()
                .create(true)
                .append(true)
                .open(std::path::Path::new(path).with_extension(format!("{key}.lock")))?;
            match file.try_lock() {
                Ok(()) => Some(file),
                Err(std::fs::TryLockError::WouldBlock) => return Ok(()),
                Err(e) => return Err(e.into()),
            }
        } else {
            None
        };
        if !credentials.configured(provider) {
            self.presence = None;
            if provider != Provider::Starlisten {
                db.execute("UPDATE scrobble_delivery SET state='retry',last_error='authentication required'
                            WHERE provider=?1 AND state='pending'
                            AND EXISTS (SELECT 1 FROM mobile_receipt m WHERE m.history_id=scrobble_delivery.history_id)=?2", params![key, self.mobile])?;
            }
            return Ok(());
        }
        let now = now_secs();
        let auth = credentials.fingerprint(provider);
        if db
            .prepare_cached(
                "SELECT 1 FROM scrobble_pause WHERE provider=?1
            AND (invalid_auth=?2 OR retry_at>?3 OR server_until>?3)",
            )?
            .exists(params![key, auth, now])?
        {
            return Ok(());
        }
        let playing = active.filter(|a| {
            enabled
                && a.state == PlayState::Playing
                && a.item.artist.as_ref().is_some_and(|s| !s.trim().is_empty())
                && a.item.title.as_ref().is_some_and(|s| !s.trim().is_empty())
        });
        let presence = if provider == Provider::Starlisten {
            self.presence_update(playing.as_deref(), &credentials.starlisten, &auth)
        } else {
            playing
                .filter(|a| !a.now_playing.enabled(provider))
                .map(|a| {
                    a.now_playing.set(provider, true);
                    Job::Playing(Box::new(a.item.clone()), a.duration_ms)
                })
        };
        let (ids, job) = if let Some(job) = presence {
            (vec![], job)
        } else if !enabled {
            return Ok(());
        } else if provider == Provider::Starlisten {
            let Some(batch) = credentials.starlisten.pending(db, now, self.mobile)? else {
                return Ok(());
            };
            (
                batch.ids.clone(),
                Job::Starlisten(wire::Request::Batch(batch)),
            )
        } else {
            let batch = store.pending(provider, self.mobile)?;
            if batch.is_empty() {
                return Ok(());
            }
            (batch.iter().map(|s| s.id).collect(), Job::Legacy(batch))
        };
        let (tx, rx) = crossbeam_channel::bounded(1);
        thread::Builder::new()
            .name(format!("scrobble-{key}"))
            .spawn(move || {
                let _ = tx.send(send(provider, &credentials, job));
            })?;
        self.pending = Some((
            Attempt {
                provider,
                auth,
                ids,
            },
            rx,
            lease,
        ));
        Ok(())
    }

    pub(super) fn relinquish(&mut self, store: &Store) -> Result<()> {
        self.presence = None;
        self.reconnect = None;
        self.poll(&store.conn)
    }
}

#[cfg(test)]
mod tests;
