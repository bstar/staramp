//! star/LISTEN v1. Only explicit wire fields may leave the activity store.
use super::{valid_id, Credentials};
use crate::activity::delivery::{Failure, Outcome, Reply};
use anyhow::Result;
use rusqlite::{params, Connection};
use serde::{Deserialize, Serialize};
use std::sync::LazyLock;

const MAX_BYTES: usize = 1024 * 1024;

// Keep in sync with the v1 private-tags contract (including AC/DC as a
// legitimate artist). Don't alter the snapshot or log the offending tag.
static PRIVATE: LazyLock<regex::Regex> = LazyLock::new(|| {
    regex::Regex::new(
        r"(?ix)
        \x00 | \\ | :// | \b(?:file|data|mailto|magnet|smb|ssh|rtsp):\S | \bwww\.
        | (?:^|[\s=(:]) (?: [a-z]: | ~ | \.{1,2} )? / \S
        | [^\s/]+ / [^\s/]+ / [^\s/]* \p{L}
        | \.(?:aac|aiff?|alac|flac|m4a|mp3|ogg|opus|wav|wma)\b
        | \b(?:authorization|cookie|(?:access[_-]?|refresh[_-]?|auth[_-]?)?token|
               api[_-]?key|password|passwd|secret|client[_-]?secret|session[_-]?key)
               \s*[:=]
        | \bbearer\s+\S | \bbasic\s+[a-z0-9+/]+[0-9+/=]
        | \b[^\s:@/]+:[^\s@/]+@[^\s/]+
    ",
    )
    .expect("valid private tag pattern")
});

pub(super) fn public_tag(tag: &str, token: &str) -> bool {
    !PRIVATE.is_match(tag) && (token.is_empty() || !tag.contains(token))
}

#[derive(Serialize)]
struct Listen {
    event_id: String,
    device_id: String,
    started_at: String,
    artist: String,
    title: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    album: Option<String>,
    duration_ms: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    recording_mbid: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    release_mbid: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    artist_mbids: Vec<String>,
    source: String,
}

impl Listen {
    fn valid(&self, token: &str) -> bool {
        self.source == "staramp"
            && self.duration_ms > 30000
            && valid_id(&self.event_id)
            && !self.started_at.starts_with("0000")
            && [&self.artist, &self.title]
                .iter()
                .all(|s| !s.trim().is_empty())
            && [&self.artist, &self.title]
                .into_iter()
                .chain(&self.album)
                .all(|s| public_tag(s, token))
            && self
                .recording_mbid
                .iter()
                .chain(&self.release_mbid)
                .chain(&self.artist_mbids)
                .all(|id| valid_id(id))
    }
}

pub(in crate::activity) struct Batch {
    pub ids: Vec<i64>,
    event_ids: Vec<String>,
    body: Vec<u8>,
}

impl Credentials {
    pub(in crate::activity) fn pending(
        &self,
        db: &Connection,
        now: i64,
        mobile: bool,
    ) -> Result<Option<Batch>> {
        let mut stmt = db.prepare_cached(
            "SELECT e.history_id,e.event_id,e.device_id,
                    strftime('%Y-%m-%dT%H:%M:%SZ',e.started_at,'unixepoch'),
                    e.artist,e.title,e.album,e.duration_ms,e.recording_mbid,e.release_mbid,
                    e.artist_mbid,e.source,d.state
             FROM scrobble_delivery d JOIN starlisten_event e USING(history_id)
             WHERE d.provider='starlisten' AND d.state IN ('queued','single')
               AND d.next_retry_at<=?1 AND e.server=?2 AND e.owner_id=?3 AND e.device_id=?4
               AND EXISTS (SELECT 1 FROM mobile_receipt WHERE history_id=e.history_id)=?5
             ORDER BY e.started_at,e.history_id LIMIT 50",
        )?;
        let mut rows = stmt.query(params![
            now,
            self.server,
            self.owner_id,
            self.device_id,
            mobile
        ])?;
        let mut batch = Batch {
            ids: Vec::new(),
            event_ids: Vec::new(),
            body: br#"{"listens":["#.to_vec(),
        };
        let mut rejected = Vec::new();
        while let Some(row) = rows.next()? {
            let id = row.get(0)?;
            let single = row.get_ref(12)?.as_str()? == "single";
            if single && !batch.ids.is_empty() {
                break;
            }
            let decode = || -> rusqlite::Result<Listen> {
                Ok(Listen {
                    event_id: row.get(1)?,
                    device_id: row.get(2)?,
                    started_at: row.get(3)?,
                    artist: row.get(4)?,
                    title: row.get(5)?,
                    album: row.get(6)?,
                    duration_ms: row.get(7)?,
                    recording_mbid: row.get(8)?,
                    release_mbid: row.get(9)?,
                    artist_mbids: row.get::<_, Option<String>>(10)?.into_iter().collect(),
                    source: row.get(11)?,
                })
            };
            let Some(item) = decode().ok().filter(|item| item.valid(&self.token)) else {
                rejected.push(id);
                continue;
            };
            let bytes = serde_json::to_vec(&item)?;
            if batch.body.len() + bytes.len() + usize::from(!batch.ids.is_empty()) + 2 > MAX_BYTES {
                if !batch.ids.is_empty() {
                    break;
                }
                rejected.push(id);
                continue;
            }
            if !batch.ids.is_empty() {
                batch.body.push(b',');
            }
            batch.body.extend(bytes);
            batch.ids.push(id);
            batch.event_ids.push(item.event_id);
            if single {
                break;
            }
        }
        drop(rows);
        for id in rejected {
            db.execute(
                "UPDATE scrobble_delivery SET state='rejected',last_error='invalid local snapshot'
                        WHERE provider='starlisten' AND history_id=?1 AND state!='sent'",
                [id],
            )?;
        }
        batch.body.extend(b"]}");
        Ok((!batch.ids.is_empty()).then_some(batch))
    }

    pub(in crate::activity) fn send(&self, agent: &ureq::Agent, request: Request) -> Reply {
        let (path, body, ids) = match request {
            Request::Batch(batch) => ("listens", batch.body, Some(batch.event_ids)),
            Request::Presence(body) => ("now-playing", body, None),
        };
        let response = agent
            .post(format!("{}/v1/{path}", self.server))
            .header("Authorization", format!("Bearer {}", self.token))
            .header("Content-Type", "application/json")
            .send(body.as_slice())
            .map_err(|_| Failure::Temporary(None))?;
        Failure::check(&response)?;
        if response.status().as_u16() != 200 {
            return Err(Failure::Temporary(None));
        }
        let mut body = response.into_body();
        let reply = body.with_config().limit(64 * 1024);
        let Some(ids) = ids else {
            #[derive(Deserialize)]
            struct Applied {
                applied: bool,
            }
            return match reply.read_json::<Applied>() {
                Ok(result) if result.applied => Ok(vec![]),
                Ok(_) => Err(Failure::Rejected),
                Err(_) => Err(Failure::Temporary(None)),
            };
        };
        #[derive(Deserialize)]
        struct Receipts {
            results: Vec<Receipt>,
        }
        #[derive(Deserialize)]
        struct Receipt {
            event_id: serde_json::Value,
            status: String,
        }

        let invalid = Failure::Temporary(None);
        let receipts = reply.read_json::<Receipts>().map_err(|_| invalid)?.results;
        if receipts.len() != ids.len() {
            return Err(invalid);
        }
        receipts
            .into_iter()
            .zip(ids)
            .map(|(r, id)| {
                // v1 preserves positions even when an invalid item's UUID
                // could not be decoded. Never infer a success by position.
                if r.event_id.is_null() && r.status == "invalid" {
                    return Ok(Outcome::Rejected("invalid listen"));
                }
                if r.event_id.as_str() != Some(id.as_str()) {
                    return Err(invalid);
                }
                match r.status.as_str() {
                    "accepted" | "duplicate" => Ok(Outcome::Sent),
                    "invalid" => Ok(Outcome::Rejected("invalid listen")),
                    "conflict" => Ok(Outcome::Rejected("event ID conflict")),
                    _ => Err(invalid),
                }
            })
            .collect()
    }
}

pub(in crate::activity) enum Request {
    Batch(Batch),
    Presence(Vec<u8>),
}

impl Credentials {
    pub(in crate::activity) fn start(
        &self,
        session: uuid::Uuid,
        artist: &str,
        title: &str,
    ) -> Option<Request> {
        if !public_tag(artist, &self.token) || !public_tag(title, &self.token) {
            return None;
        }
        let bytes = serde_json::to_vec(&serde_json::json!({
            "action":"start","session_id":session.to_string(),"artist":artist,"title":title
        }))
        .ok()?;
        (bytes.len() <= 16 * 1024).then_some(Request::Presence(bytes))
    }
}

pub(in crate::activity) fn update(action: &str, session: uuid::Uuid) -> Request {
    Request::Presence(
        serde_json::json!({"action":action,"session_id":session.to_string()})
            .to_string()
            .into_bytes(),
    )
}
