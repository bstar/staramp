use std::convert::Infallible;
use std::sync::{Arc, Mutex};

use http_body_util::{BodyExt, Full, Limited};
use hyper::body::{Bytes, Incoming};
use hyper::header::{AUTHORIZATION, CACHE_CONTROL, CONTENT_TYPE};
use hyper::{Method, Request, Response, StatusCode};
use serde_json::{json, Value};

use super::catalog::{Host, Queue};

type Reply = Response<Full<Bytes>>;
type Failure = (u16, &'static str);
const INVALID: Failure = (400, "bad_request");
const UNAUTHORIZED: Failure = (401, "unauthorized");
const UNAVAILABLE: Failure = (503, "unavailable");
const MISSING: Failure = (404, "not_found");
const PAGE: Failure = (400, "bad_page");

fn response(status: u16, mime: &'static str, data: Vec<u8>) -> Reply {
    Response::builder()
        .status(StatusCode::from_u16(status).unwrap())
        .header(CONTENT_TYPE, mime)
        .header(CACHE_CONTROL, "private, no-store")
        .header("X-Content-Type-Options", "nosniff")
        .body(Full::new(Bytes::from(data)))
        .unwrap()
}

fn json_response(status: u16, body: Value) -> Reply {
    response(status, "application/json", body.to_string().into_bytes())
}

pub(super) async fn handle(
    request: Request<Incoming>,
    auth: blake3::Hash,
    host: Arc<Mutex<Host>>,
    permit: Arc<tokio::sync::OwnedSemaphorePermit>,
) -> Result<Reply, Infallible> {
    let result = dispatch(request, auth, host, permit).await;
    Ok(result
        .unwrap_or_else(|(status, code)| json_response(status, json!({"error":{"code":code}}))))
}

async fn dispatch(
    request: Request<Incoming>,
    auth: blake3::Hash,
    host: Arc<Mutex<Host>>,
    permit: Arc<tokio::sync::OwnedSemaphorePermit>,
) -> Result<Reply, Failure> {
    let (parts, body) = request.into_parts();
    let mut credentials = parts.headers.get_all(AUTHORIZATION).iter();
    let supplied = credentials
        .next()
        .and_then(|h| h.as_bytes().strip_prefix(b"Bearer "))
        .ok_or(UNAUTHORIZED)?;
    if credentials.next().is_some() || blake3::hash(supplied) != auth {
        return Err(UNAUTHORIZED);
    }
    let path = parts.uri.path();
    let replacement = match parts.method {
        Method::GET => None,
        Method::PUT if path == "/v1/queue" => {
            let mime = parts
                .headers
                .get(CONTENT_TYPE)
                .and_then(|v| v.to_str().ok())
                .and_then(|s| s.split(';').next())
                .unwrap_or_default()
                .trim();
            if !mime.eq_ignore_ascii_case("application/json") {
                return Err((415, "expected_json"));
            }
            let bytes = Limited::new(body, 16 * 1024)
                .collect()
                .await
                .map_err(|_| (413, "too_large"))?
                .to_bytes();
            Some(serde_json::from_slice::<Queue>(&bytes).map_err(|_| INVALID)?)
        }
        _ => return Err(MISSING),
    };
    // SQLite and removable media can block. Keep admission bounded even if
    // the client disconnects while the worker is reading.
    tokio::task::spawn_blocking(move || {
        let _permit = permit;
        let path = parts.uri.path();
        let query = parts.uri.query().unwrap_or_default();
        let paged = matches!(path, "/v1/artists" | "/v1/albums" | "/v1/search");
        if !paged && !query.is_empty() {
            return Err(INVALID);
        }
        let mut host = host.lock().map_err(|_| UNAVAILABLE)?;
        let catalog = host.snapshot().map_err(|_| UNAVAILABLE)?;
        if path == "/v1/queue" {
            if let Some(queue) = replacement {
                if queue.revision != host.queue.revision {
                    return Err((409, "stale_revision"));
                }
                if queue
                    .queue
                    .iter()
                    .any(|id| !catalog.tracks.contains_key(id))
                {
                    return Err(MISSING);
                }
                host.queue = Queue {
                    revision: queue.revision + 1,
                    ..queue
                };
            }
            return Ok(json_response(200, json!(host.queue)));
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
