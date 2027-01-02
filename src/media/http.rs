mod stream;

use std::convert::Infallible;
use std::sync::{Arc, Mutex};

use http_body_util::{BodyExt, Either, Full, Limited};
use hyper::body::{Bytes, Incoming};
use hyper::header::{AUTHORIZATION, CACHE_CONTROL, CONTENT_TYPE};
use hyper::{Method, Request, Response, StatusCode};
use serde_json::{json, Value};

use super::catalog::Host;
use super::devices::{Grant, Registry};
use super::session;
use super::Connection;
use crate::audio::desktop;

pub(super) struct Access {
    registry: Mutex<Registry>,
    legacy: Option<blake3::Hash>,
    instance: String,
}

impl Access {
    pub fn new(registry: Registry, legacy: Option<blake3::Hash>) -> Self {
        Self {
            registry: Mutex::new(registry),
            legacy,
            instance: uuid::Uuid::new_v4().to_string(),
        }
    }

    fn authorize(
        &self,
        digest: blake3::Hash,
        path: &str,
        method: &Method,
    ) -> Result<AccessTo, Failure> {
        // The optional original credential never participates in device pairing
        // or session control, and has its own queue.
        if self.legacy == Some(digest) {
            return match path {
                "/v1/queue" => Ok(AccessTo::Queue("legacy".into())),
                "/v1/devices" | "/v1/listens" => Err(FORBIDDEN),
                _ if path.starts_with("/v1/sessions/") || path.starts_with("/v1/streams/") => {
                    Err(FORBIDDEN)
                }
                _ => Ok(AccessTo::Library),
            };
        }
        let registry = self.registry.lock().map_err(|_| UNAVAILABLE)?;
        let caller = registry
            .authenticate(&digest)
            .map_err(|_| UNAVAILABLE)?
            .ok_or(UNAUTHORIZED)?;
        let can_play = caller.allows(Grant::Playback);
        let remote = caller.allows(Grant::RemoteControl);
        if path == "/v1/devices" && method == Method::GET {
            let mut items = vec![caller.listing(&self.instance)];
            if remote {
                items.extend(
                    registry
                        .list()
                        .map_err(|_| UNAVAILABLE)?
                        .iter()
                        .filter(|d| d.id != caller.id && d.allows(Grant::Playback))
                        .map(|d| d.listing(&self.instance)),
                );
            }
            drop(registry);
            let mut result =
                json!({"device_id":caller.id, "permissions":caller.permissions, "items":items});
            if remote {
                if let Ok(Ok(player)) = crate::ipc::desktop_session(desktop::Request::Observe) {
                    result["desktop"] = json!({
                        "id":player.device_id, "name":"star/AMP Desktop",
                        "session_id":format!("d_{}_{}", self.instance, player.device_id)
                    });
                }
            }
            return Ok(AccessTo::Devices(result));
        }
        if path == "/v1/listens" && method == Method::POST {
            return can_play
                .then_some(AccessTo::Listen(caller.id))
                .ok_or(FORBIDDEN);
        }
        if path == "/v1/queue" {
            return can_play
                .then_some(AccessTo::Queue(caller.id))
                .ok_or(FORBIDDEN);
        }
        if path.starts_with("/v1/streams/") && method == Method::GET {
            return can_play.then_some(AccessTo::Stream).ok_or(FORBIDDEN);
        }
        if let Some(target) = path.strip_prefix("/v1/sessions/") {
            let session = match *method {
                Method::GET => target,
                Method::POST => target
                    .strip_suffix("/control")
                    .or_else(|| target.strip_suffix("/handoff"))
                    .ok_or(MISSING)?,
                _ => return Err(MISSING),
            };
            if session.is_empty() || session.contains('/') {
                return Err(MISSING);
            }
            let handoff = path.ends_with("/handoff");
            if handoff
                && (!can_play
                    || !remote
                    || !caller.allows(Grant::Library)
                    || !session.starts_with("d_"))
            {
                return Err(FORBIDDEN);
            }
            if let Some(target) = session.strip_prefix("d_") {
                if !remote {
                    return Err(FORBIDDEN);
                }
                let (instance, owner) = target.split_once('_').ok_or(MISSING)?;
                if instance != self.instance || uuid::Uuid::parse_str(owner).is_err() {
                    return Err(MISSING);
                }
                return Ok(AccessTo::Desktop {
                    handoff: handoff.then_some(caller.id),
                    owner: owner.to_owned(),
                    id: session.to_owned(),
                });
            }
            let owner = if caller.session(&self.instance).as_deref() == Some(session) {
                caller.id
            } else {
                if !remote {
                    return Err(FORBIDDEN);
                }
                registry
                    .list()
                    .map_err(|_| UNAVAILABLE)?
                    .into_iter()
                    .find(|device| device.session(&self.instance).as_deref() == Some(session))
                    .ok_or(MISSING)?
                    .id
            };
            return Ok(AccessTo::Session {
                owner,
                id: session.to_owned(),
            });
        }
        caller
            .allows(Grant::Library)
            .then_some(AccessTo::Library)
            .ok_or(FORBIDDEN)
    }
}

enum AccessTo {
    Library,
    Devices(Value),
    Queue(String),
    Listen(String),
    Stream,
    Desktop {
        owner: String,
        id: String,
        handoff: Option<String>,
    },
    Session {
        owner: String,
        id: String,
    },
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Pair {
    code: String,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Transfer {
    operation: String,
    revision: u64,
    action: Direction,
}
#[derive(serde::Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
enum Direction {
    Preview,
    Take,
    Give {
        queue: Vec<String>,
        index: usize,
        position_ms: u64,
        playing: bool,
        clock: crate::activity::ListenClock,
    },
}

fn resolve_transfer(
    device: String,
    owner: String,
    data: &[u8],
    catalog: &super::catalog::Catalog,
) -> Result<desktop::Request, Failure> {
    let transfer: Transfer = serde_json::from_slice(data).map_err(|_| INVALID)?;
    let valid =
        |id: &str| uuid::Uuid::parse_str(id).is_ok_and(|v| !v.is_nil() && v.to_string() == id);
    if !valid(&transfer.operation) || transfer.revision == 0 {
        return Err(INVALID);
    }
    let action = match transfer.action {
        Direction::Preview => desktop::Move::Preview,
        Direction::Take => desktop::Move::Take,
        Direction::Give {
            queue,
            index,
            position_ms,
            playing,
            clock,
        } => {
            let duration = queue
                .get(index)
                .and_then(|id| catalog.tracks.get(id))
                .and_then(|t| t.duration_ms)
                .ok_or(INVALID)?;
            let now = crate::library::db::now_secs();
            if queue.len() > 256
                || duration <= 0
                || position_ms >= duration as u64
                || !valid(&clock.occurrence_id)
                || !(1..=now).contains(&clock.started_at)
                || !(0..=duration).contains(&clock.listened_ms)
                || clock.listened_ms > (now - clock.started_at + 1) * 1000
            {
                return Err(INVALID);
            }
            let tracks = queue
                .iter()
                .map(|id| {
                    catalog
                        .tracks
                        .get(id)
                        .map(|t| t.item.clone())
                        .ok_or(MISSING)
                })
                .collect::<Result<Vec<_>, _>>()?;
            desktop::Move::Give {
                tracks,
                index,
                position_ms,
                playing,
                clock,
            }
        }
    };
    Ok(desktop::Request::Handoff(Box::new(desktop::Transfer {
        owner,
        device,
        operation: transfer.operation,
        revision: transfer.revision,
        action,
    })))
}

type Reply = Response<Either<Full<Bytes>, stream::Body>>;
type Failure = (u16, &'static str);
const FORBIDDEN: Failure = (403, "forbidden");
const INVALID: Failure = (400, "bad_request");
const UNAUTHORIZED: Failure = (401, "unauthorized");
const UNAVAILABLE: Failure = (503, "unavailable");
const MISSING: Failure = (404, "not_found");
const PAGE: Failure = (400, "bad_page");
const BAD_CONTROL: Failure = (400, "bad_control");

fn session_error(error: session::Error) -> Failure {
    match error {
        session::Error::Stale => (409, "stale_revision"),
        session::Error::BadControl => BAD_CONTROL,
        session::Error::MissingTrack => MISSING,
    }
}

fn response(status: u16, mime: &'static str, data: Vec<u8>) -> Reply {
    Response::builder()
        .status(StatusCode::from_u16(status).unwrap())
        .header(CONTENT_TYPE, mime)
        .header(CACHE_CONTROL, "private, no-store")
        .header("X-Content-Type-Options", "nosniff")
        .body(Either::Left(Full::new(Bytes::from(data))))
        .unwrap()
}

fn json_response(status: u16, body: Value) -> Reply {
    response(status, "application/json", body.to_string().into_bytes())
}

pub(super) async fn handle(
    request: Request<Incoming>,
    auth: Arc<Access>,
    host: Arc<Mutex<Host>>,
    permit: Arc<Connection>,
) -> Result<Reply, Infallible> {
    let result = dispatch(request, auth, host, permit).await;
    Ok(result
        .unwrap_or_else(|(status, code)| json_response(status, json!({"error":{"code":code}}))))
}

async fn dispatch(
    request: Request<Incoming>,
    auth: Arc<Access>,
    host: Arc<Mutex<Host>>,
    permit: Arc<Connection>,
) -> Result<Reply, Failure> {
    let (parts, body) = request.into_parts();
    let path = parts.uri.path();
    let pairing = parts.method == Method::POST && path == "/v1/pair";
    let mut credentials = parts.headers.get_all(AUTHORIZATION).iter();
    let supplied = credentials.next();
    let digest = if pairing {
        if supplied.is_some() || parts.uri.query().is_some() {
            return Err(INVALID);
        }
        None
    } else {
        let token = supplied
            .and_then(|h| h.as_bytes().strip_prefix(b"Bearer "))
            .filter(|_| credentials.next().is_none())
            .ok_or(UNAUTHORIZED)?;
        Some(blake3::hash(token))
    };
    let control = parts.method == Method::POST
        && path.starts_with("/v1/sessions/")
        && (path.ends_with("/control") || path.ends_with("/handoff"));
    let payload = if pairing
        || control
        || (parts.method == Method::POST && path == "/v1/listens")
        || (parts.method == Method::PUT && path == "/v1/queue")
    {
        let mime = parts
            .headers
            .get(CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .and_then(|s| s.split(';').next())
            .unwrap_or_default()
            .trim();
        if !mime.eq_ignore_ascii_case("application/json") {
            Err((415, "expected_json"))
        } else {
            Limited::new(body, 16 * 1024)
                .collect()
                .await
                .map(|body| body.to_bytes())
                .map_err(|_| (413, "too_large"))
        }
    } else {
        Ok(Bytes::new())
    };
    // SQLite and removable media can block. Keep admission bounded even if
    // the client disconnects while the worker is reading.
    // Dropping this future also cancels conversion before headers are ready.
    let request_lifetime = Arc::new(());
    let pending = Arc::downgrade(&request_lifetime);
    tokio::task::spawn_blocking(move || {
        let path = parts.uri.path();
        let Some(digest) = digest else {
            let pair: Pair = serde_json::from_slice(&payload?).map_err(|_| INVALID)?;
            let result = auth
                .registry
                .lock()
                .map_err(|_| UNAVAILABLE)?
                .redeem(&pair.code)
                .map_err(|_| UNAVAILABLE)?
                .ok_or(UNAUTHORIZED)?;
            return Ok(json_response(200, result));
        };
        // Resolve permissions after collecting the body, including for clients
        // that started an upload before the owner revoked their credential.
        let access = auth.authorize(digest, path, &parts.method)?;
        let query = parts.uri.query().unwrap_or_default();
        let paged = matches!(path, "/v1/artists" | "/v1/albums" | "/v1/search");
        if !paged && !query.is_empty() {
            return Err(INVALID);
        }
        if let AccessTo::Devices(result) = access {
            return Ok(json_response(200, result));
        }
        if let AccessTo::Desktop { owner, id, handoff } = access {
            let mut catalog = None;
            let request = if let Some(device) = handoff {
                let current = host
                    .lock()
                    .map_err(|_| UNAVAILABLE)?
                    .snapshot()
                    .map_err(|_| UNAVAILABLE)?;
                let task = resolve_transfer(device, owner.clone(), &payload?, &current)?;
                catalog = Some(current);
                task
            } else if parts.method == Method::POST {
                desktop::Request::Apply {
                    owner: owner.clone(),
                    control: serde_json::from_slice(&payload?).map_err(|_| BAD_CONTROL)?,
                }
            } else {
                desktop::Request::Observe
            };
            let mut snapshot = crate::ipc::desktop_session(request)
                .map_err(|_| UNAVAILABLE)?
                .map_err(|error| match error {
                    desktop::Error::Missing => MISSING,
                    desktop::Error::Stale => (409, "stale_revision"),
                    desktop::Error::Invalid => BAD_CONTROL,
                    desktop::Error::Unavailable => UNAVAILABLE,
                })?;
            if snapshot.device_id != owner {
                return Err(MISSING);
            }
            if let Some(data) = &mut snapshot.handoff {
                let catalog = catalog.ok_or(UNAVAILABLE)?;
                if !data.queue.is_empty() {
                    let ids: std::collections::HashMap<_, _> = catalog
                        .tracks
                        .iter()
                        .map(|(id, t)| (t.item.uri.to_string(), id))
                        .collect();
                    for uri in &mut data.queue {
                        *uri = (*ids.get(uri).ok_or(MISSING)?).clone();
                    }
                }
            }
            let mut result = json!(snapshot);
            result["id"] = json!(id);
            return Ok(json_response(200, result));
        }
        if let AccessTo::Listen(owner) = access {
            use crate::activity::mobile::{Listen, Receipt};
            let listen: Listen = serde_json::from_slice(&payload?).map_err(|_| INVALID)?;
            if listen.device_id != owner {
                return Err(FORBIDDEN);
            }
            if !listen.valid() {
                return Err(INVALID);
            }
            let receipt = listen
                .accept(|| {
                    let catalog = host
                        .lock()
                        .map_err(|_| anyhow::anyhow!("catalog unavailable"))?
                        .snapshot()?;
                    Ok(catalog
                        .tracks
                        .get(&listen.track_id)
                        .map(|t| (t.item.clone(), t.duration_ms)))
                })
                .map_err(|_| UNAVAILABLE)?;
            return match receipt {
                Receipt::Accepted(event_id) => Ok(json_response(
                    200,
                    json!({
                        "device_id":owner, "occurrence_id":listen.occurrence_id, "event_id":event_id
                    }),
                )),
                Receipt::Conflict => Err((409, "occurrence_conflict")),
                Receipt::Missing => Err(MISSING),
                Receipt::Ineligible => Err((422, "ineligible")),
            };
        }
        let mut host = host.lock().map_err(|_| UNAVAILABLE)?;
        let catalog = host.snapshot().map_err(|_| UNAVAILABLE)?;
        match access {
            AccessTo::Stream => {
                drop(host);
                let id = path.strip_prefix("/v1/streams/").ok_or(MISSING)?;
                let source = &catalog.tracks.get(id).ok_or(MISSING)?.source;
                return stream::serve(source, id, &parts.headers, permit, pending);
            }
            AccessTo::Session { owner, id } => {
                let current = host.session(&owner);
                if parts.method == Method::POST {
                    let command = serde_json::from_slice(&payload?).map_err(|e| {
                        if e.is_data() {
                            BAD_CONTROL
                        } else {
                            INVALID
                        }
                    })?;
                    current.control(command, &catalog).map_err(session_error)?;
                }
                return Ok(json_response(200, current.snapshot(&id, &owner)));
            }
            AccessTo::Queue(owner) if matches!(parts.method, Method::GET | Method::PUT) => {
                let current = host.session(&owner);
                if parts.method == Method::PUT {
                    let queue = serde_json::from_slice(&payload?).map_err(|_| INVALID)?;
                    current.replace(queue, &catalog).map_err(session_error)?;
                }
                return Ok(json_response(200, current.queue()));
            }
            AccessTo::Library if parts.method == Method::GET => {}
            _ => return Err(MISSING),
        }
        drop(host);
        let result = if paged {
            let page = Page::parse(path, query, catalog.generation)?;
            match path {
                "/v1/artists" => {
                    page.render(catalog.artist_order.iter(), |id| json!(catalog.artists[id]))
                }
                "/v1/albums" => page.render(catalog.album_order.iter(), |id| {
                    catalog.albums[id].summary()
                }),
                _ => page.render(
                    catalog
                        .track_order
                        .iter()
                        .map(|id| &catalog.tracks[id])
                        .filter(|track| track.search.contains(&page.query)),
                    |track| json!(track),
                ),
            }?
        } else if let Some(id) = path.strip_prefix("/v1/artists/") {
            let artist = catalog.artists.get(id).ok_or(MISSING)?;
            let mut value = json!(artist);
            value["album_ids"] = json!(artist.album_ids);
            value
        } else if let Some(id) = path.strip_prefix("/v1/albums/") {
            let album = catalog.albums.get(id).ok_or(MISSING)?;
            let mut value = album.summary();
            value["track_ids"] = json!(album.track_ids);
            value
        } else if let Some(id) = path.strip_prefix("/v1/tracks/") {
            json!(catalog.tracks.get(id).ok_or(MISSING)?)
        } else if let Some(id) = path.strip_prefix("/v1/artwork/") {
            let album = catalog
                .albums
                .get(id.strip_prefix("art_").ok_or(MISSING)?)
                .ok_or(MISSING)?;
            return Ok(response(200, "image/png", album.artwork().ok_or(MISSING)?));
        } else {
            return Err(MISSING);
        };
        Ok(json_response(200, result))
    })
    .await
    .map_err(|_| UNAVAILABLE)?
}

struct Page {
    limit: usize,
    offset: usize,
    query: String,
    scope: blake3::Hasher,
}

impl Page {
    fn parse(path: &str, raw: &str, generation: i64) -> Result<Self, Failure> {
        let mut limit = None;
        let mut cursor = None;
        let mut query = None;
        for (key, value) in url::form_urlencoded::parse(raw.as_bytes()) {
            match key.as_ref() {
                "limit" if limit.is_none() && value.bytes().all(|b| b.is_ascii_digit()) => {
                    limit = Some(
                        value
                            .parse()
                            .ok()
                            .filter(|n| (1..=100).contains(n))
                            .ok_or(PAGE)?,
                    );
                }
                "cursor" if cursor.is_none() => cursor = Some(value),
                "q" if path == "/v1/search" && query.is_none() && value.len() <= 256 => {
                    query = Some(value.trim().to_lowercase());
                }
                _ => return Err(PAGE),
            }
        }
        let query = query.unwrap_or_default();
        if path == "/v1/search" && query.is_empty() {
            return Err(INVALID);
        }
        let mut scope = blake3::Hasher::new();
        scope
            .update(&generation.to_le_bytes())
            .update(path.as_bytes())
            .update(&[0])
            .update(query.as_bytes());
        let mut page = Page {
            limit: limit.unwrap_or(25),
            offset: 0,
            scope,
            query,
        };
        if let Some(cursor) = cursor {
            let offset = cursor
                .strip_prefix("c_")
                .and_then(|c| c.split_once('_'))
                .and_then(|(n, _)| n.parse::<usize>().ok())
                .ok_or(PAGE)?;
            if offset == 0 || cursor != page.cursor(offset) {
                return Err(PAGE);
            }
            page.offset = offset;
        }
        Ok(page)
    }

    fn cursor(&self, offset: usize) -> String {
        let hash = self
            .scope
            .clone()
            .update(&(offset as u64).to_le_bytes())
            .finalize();
        format!("c_{offset}_{}", &hash.to_hex()[..32])
    }

    fn render<T>(
        &self,
        rows: impl Iterator<Item = T>,
        project: impl Fn(T) -> Value,
    ) -> Result<Value, Failure> {
        let mut items: Vec<_> = rows.skip(self.offset).take(self.limit + 1).collect();
        if self.offset > 0 && items.is_empty() {
            return Err(PAGE);
        }
        let more = items.len() > self.limit;
        items.truncate(self.limit);
        let items: Vec<_> = items.into_iter().map(project).collect();
        Ok(
            json!({"items":items, "next_cursor":more.then(|| self.cursor(self.offset + self.limit))}),
        )
    }
}
