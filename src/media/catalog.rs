//! Publish one complete index generation at a time. Only explicitly selected
//! display fields and opaque IDs cross the wire.
use std::collections::HashMap;
use std::io::{Cursor, Read};
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

use anyhow::{ensure, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use starcore::image::{ImageFormat, ImageReader, Limits};

use crate::library::{browse::Model, cover, db::Db, infer};
use crate::vfs::Vfs;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Queue {
    pub revision: u64,
    pub queue: Vec<String>,
}

pub struct Host {
    index: PathBuf,
    root: Arc<PathBuf>,
    catalog: Arc<Catalog>,
    pub queues: HashMap<String, Queue>,
}

impl Host {
    pub fn open(index: PathBuf, root: PathBuf) -> Result<Self> {
        let root = Arc::new(root.canonicalize()?);
        let db = Db::open_index_only(&index)?;
        let tx = db.conn.unchecked_transaction()?;
        let (generation, scanning) = state(&db)?;
        ensure!(!scanning, "scan incomplete, finish or repeat the scan");
        let catalog = Arc::new(Catalog::load(&db, &root, generation)?);
        tx.commit()?;
        Ok(Self {
            index,
            root,
            catalog,
            queues: HashMap::new(),
        })
    }

    pub fn snapshot(&mut self) -> Result<Arc<Catalog>> {
        let db = Db::open_index_only(&self.index)?;
        let tx = db.conn.unchecked_transaction()?;
        let (generation, scanning) = state(&db)?;
        if !scanning && generation != self.catalog.generation {
            let next = Catalog::load(&db, &self.root, generation)?;
            for queue in self.queues.values_mut() {
                let old_len = queue.queue.len();
                queue.queue.retain(|id| next.tracks.contains_key(id));
                if old_len != queue.queue.len() {
                    queue.revision += 1;
                }
            }
            self.catalog = Arc::new(next);
        }
        tx.commit()?;
        Ok(self.catalog.clone())
    }
}

fn state(db: &Db) -> Result<(i64, bool)> {
    Ok(db.conn.query_row(
        "SELECT generation, phase FROM scan_state WHERE id=1",
        [],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?)
}

#[derive(Default)]
pub struct Catalog {
    pub generation: i64,
    pub artists: HashMap<String, Artist>,
    pub albums: HashMap<String, Album>,
    pub tracks: HashMap<String, Track>,
    pub artist_order: Vec<String>,
    pub album_order: Vec<String>,
    pub track_order: Vec<String>,
}

#[derive(Serialize)]
pub struct Artist {
    id: String,
    name: String,
    #[serde(skip)]
    pub album_ids: Vec<String>,
}

pub struct Source {
    pub root: Arc<PathBuf>,
    pub rel: String,
    pub size: i64,
    pub modified: i64,
    pub span: Option<crate::library::browse::Span>,
}

pub struct Album {
    id: String,
    title: String,
    artist: String,
    pub track_ids: Vec<String>,
    root: Arc<PathBuf>,
    cover: Option<String>,
    audio: String,
    has_art: OnceLock<bool>,
}

#[derive(Serialize)]
pub struct Track {
    id: String,
    title: String,
    artist: String,
    album_id: String,
    duration_ms: Option<i64>,
    #[serde(skip)]
    pub search: String,
    #[serde(skip)]
    pub source: Source,
}

fn id(kind: &str, fields: &[&str]) -> String {
    let mut hash = blake3::Hasher::new();
    for field in fields {
        hash.update(&(field.len() as u64).to_le_bytes())
            .update(field.as_bytes());
    }
    format!("{kind}_{}", &hash.finalize().to_hex()[..32])
}

fn label(value: &str, inferred: bool, fallback: &str) -> String {
    let value = value.trim();
    if inferred
        || value.is_empty()
        || value.contains(['/', '\\'])
        || value.contains(char::is_control)
        || url::Url::parse(value).is_ok()
    {
        fallback.to_owned()
    } else {
        value.chars().take(512).collect()
    }
}

impl Catalog {
    fn load(db: &Db, root: &Arc<PathBuf>, generation: i64) -> Result<Self> {
        let model = Model::load_for_media(db, generation)?;
        // The player rounds duration to seconds. Keep exact milliseconds
        // and the backing file's identity, including for virtual CUE tracks.
        let mut stmt = db.conn.prepare(
            "SELECT t.uri,t.duration_ms,t.artist,f.rel_path,f.size,f.mtime_ns
             FROM track t JOIN file f ON f.id=t.file_id WHERE t.hidden=0",
        )?;
        let mut files = stmt
            .query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    (
                        r.get::<_, Option<i64>>(1)?,
                        r.get::<_, Option<String>>(2)?,
                        r.get::<_, String>(3)?,
                        r.get::<_, i64>(4)?,
                        r.get::<_, i64>(5)?,
                    ),
                ))
            })?
            .collect::<rusqlite::Result<HashMap<_, _>>>()?;
        let mut out = Self {
            generation,
            ..Self::default()
        };
        for artist in &model.artists {
            let artist_id = id("r", &[&artist.sort]);
            let name = label(&artist.name, artist.from.is_guess(), "Unknown artist");
            let mut album_ids = Vec::new();
            for ai in artist.albums.clone() {
                let album = &model.albums[ai as usize];
                let first = &model.tracks[album.tracks.start as usize];
                let dir = if album.key.title().is_empty() {
                    &first.dir
                } else {
                    infer::album_dir(&first.dir)
                };
                let album_id = id("a", &[&artist_id, &album.title, dir]);
                let title = label(&album.title, album.from.is_guess(), "Unknown album");
                let mut track_ids = Vec::new();
                let mut audio = String::new();
                for ti in album.tracks.clone() {
                    let track = &model.tracks[ti as usize];
                    let uri = track.uri().to_string();
                    let (duration_ms, tagged_artist, file, size, modified) = files
                        .remove(&uri)
                        .ok_or_else(|| anyhow::anyhow!("missing backing file in index"))?;
                    let track_id = id(
                        "t",
                        &[
                            &uri,
                            &file,
                            &size.to_string(),
                            &modified.to_string(),
                            &track.span.start_frame.to_string(),
                            &track.span.end_frame.unwrap_or(-1).to_string(),
                        ],
                    );
                    let track_title = label(track.title(), false, "Untitled");
                    let performer = track
                        .item
                        .artist
                        .as_deref()
                        .filter(|s| Some(*s) == tagged_artist.as_deref());
                    let performer = label(performer.unwrap_or_default(), false, &name);
                    let search =
                        format!("{name}\n{title}\n{performer}\n{track_title}").to_lowercase();
                    let row = Track {
                        id: track_id.clone(),
                        title: track_title,
                        artist: performer,
                        album_id: album_id.clone(),
                        duration_ms: duration_ms.filter(|n| *n > 0),
                        search,
                        source: Source {
                            root: root.clone(),
                            rel: file.clone(),
                            size,
                            modified,
                            span: track.item.uri.is_cue().then_some(track.span),
                        },
                    };
                    if track_ids.is_empty() {
                        audio = file;
                    }
                    track_ids.push(track_id.clone());
                    out.track_order.push(track_id.clone());
                    out.tracks.insert(track_id, row);
                }
                let mut images = db.images_in_dir(album.dir_id)?;
                if !audio.contains('/') {
                    images.retain(|image| {
                        Path::new(image).file_stem() == Path::new(&audio).file_stem()
                    });
                }
                images.sort();
                let row = Album {
                    id: album_id.clone(),
                    title,
                    artist: name.clone(),
                    track_ids,
                    audio,
                    cover: cover::best(&images).cloned(),
                    root: root.clone(),
                    has_art: OnceLock::new(),
                };
                album_ids.push(album_id.clone());
                out.album_order.push(album_id.clone());
                ensure!(
                    out.albums.insert(album_id, row).is_none(),
                    "ambiguous album identity"
                );
            }
            let row = Artist {
                id: artist_id.clone(),
                name,
                album_ids,
            };
            out.artist_order.push(artist_id.clone());
            out.artists.insert(artist_id, row);
        }
        // Public ordering must not depend on a hidden filename or inferred tag.
        out.artist_order
            .sort_by_cached_key(|id| (out.artists[id].name.to_lowercase(), id.clone()));
        out.album_order
            .sort_by_cached_key(|id| (out.albums[id].title.to_lowercase(), id.clone()));
        out.track_order
            .sort_by_cached_key(|id| (out.tracks[id].title.to_lowercase(), id.clone()));
        Ok(out)
    }
}

impl Album {
    pub fn summary(&self) -> Value {
        let art = self.has_art.get_or_init(|| self.picture().is_some());
        json!({"id":self.id, "title":self.title, "artist":self.artist,
            "artwork_id":art.then(|| format!("art_{}",self.id))})
    }

    fn confined(&self, rel: &str) -> Option<PathBuf> {
        if !crate::playlist::uri::is_library_relative(rel) {
            return None;
        }
        let path = self.root.join(rel).canonicalize().ok()?;
        (path.starts_with(self.root.as_path()) && path.is_file()).then_some(path)
    }

    fn picture(&self) -> Option<Vec<u8>> {
        const MAX: usize = 16 * 1024 * 1024;
        let sidecar = self.cover.as_deref().and_then(|rel| {
            let file = std::fs::File::open(self.confined(rel)?).ok()?;
            let mut bytes = Vec::new();
            file.take(MAX as u64 + 1).read_to_end(&mut bytes).ok()?;
            Some(bytes)
        });
        let bytes = sidecar.or_else(|| {
            let path = self.confined(&self.audio)?;
            let rel = path.strip_prefix(self.root.as_path()).ok()?.to_str()?;
            cover::embedded(&Vfs::local(self.root.as_path()), rel)
        })?;
        (bytes.len() <= MAX && starcore::image::guess_format(&bytes).is_ok()).then_some(bytes)
    }

    pub fn artwork(&self) -> Option<Vec<u8>> {
        // Never send arbitrary files, EXIF locations or other image metadata.
        let mut reader = ImageReader::new(Cursor::new(self.picture()?))
            .with_guessed_format()
            .ok()?;
        let mut limits = Limits::default();
        limits.max_image_width = Some(8192);
        limits.max_image_height = Some(8192);
        limits.max_alloc = Some(96 * 1024 * 1024);
        reader.limits(limits);
        let image = reader.decode().ok()?.thumbnail(1024, 1024);
        let mut png = Cursor::new(Vec::new());
        image.write_to(&mut png, ImageFormat::Png).ok()?;
        Some(png.into_inner())
    }
}
