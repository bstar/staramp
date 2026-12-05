//! Cloud music: where STAR/AMP plays from when it is not the local collection.
//!
//! The local collection is STAR/AMP's own: files, the index, the decoder, the
//! EQ. A cloud source is someone else's catalog played by someone else's
//! player, and this is the seam between them. The window keeps its shape --
//! the player panel, the album panel and the status bar stay where they are --
//! and what fills them changes:
//!
//! - the **player** shows the cloud player's track, clock, volume and modes,
//!   and its transport drives that player;
//! - the **album** panel shows the catalog's artwork and release;
//! - the **playlist** slot becomes the source's browser: search, charts,
//!   recommendations, the listener's library.
//!
//! Apple Music is the source that exists. Its streams are FairPlay-protected
//! and only Apple's player may decode them, so STAR/TUNES drives Music.app on
//! a Mac and never touches the stream. There are two routes, and the choice is
//! the listener's ([`startunes::Route`]):
//!
//! - **native**: Music.app plays to the Mac's own output or DAC, at up to
//!   24-bit/192 kHz Hi-Res Lossless. The highest quality there is, and the
//!   default.
//! - **airplay**: Music.app sends ALAC 16/44.1 to a STAR/TUNES receiver on
//!   this machine, which [`live`] plays through STAR/AMP's own player -- EQ,
//!   visualizer and SSH audio included.
//!
//! Which source is showing is presentation, the same as a panel being open:
//! switching away from Apple Music pauses it rather than forgetting it, and
//! switching back finds the browser where it was left.

use std::sync::Arc;

use crossbeam_channel::{Receiver, TryRecvError};
use startunes::{Route, Tunes};

use crate::library::art::Album;
use crate::library::db::AlbumDetail;

/// Where the music comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Source {
    #[default]
    Local,
    AppleMusic,
    Spotify,
}

impl Source {
    pub const ALL: [Source; 3] = [Source::Local, Source::AppleMusic, Source::Spotify];

    /// As written in `[ui] source`.
    pub fn name(self) -> &'static str {
        match self {
            Source::Local => "local",
            Source::AppleMusic => "apple-music",
            Source::Spotify => "spotify",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Source::Local => "LOCAL",
            Source::AppleMusic => "APPLE MUSIC",
            Source::Spotify => "SPOTIFY",
        }
    }

    /// Unknown names are the local collection: a config written by a newer
    /// version must not start this one somewhere it cannot play.
    pub fn parse(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "apple-music" | "apple_music" | "applemusic" | "apple" => Source::AppleMusic,
            "spotify" => Source::Spotify,
            _ => Source::Local,
        }
    }

    /// Whether it is set up on this machine, so it can be offered. The local
    /// collection always is. Apple Music is once STAR/TUNES knows a Mac or
    /// holds MusicKit credentials (`startunes setup`). Spotify has nothing
    /// behind it yet, so it never is.
    pub fn configured(self) -> bool {
        match self {
            Source::Local => true,
            Source::AppleMusic => apple_music_configured(),
            Source::Spotify => false,
        }
    }
}

/// Whether STAR/TUNES has been set up: a Mac to drive, or MusicKit
/// credentials. Neither file existing is the usual case and means no.
fn apple_music_configured() -> bool {
    let host = startunes::Config::load().is_ok_and(|c| !c.engine.host.trim().is_empty());
    let creds = startunes::Credentials::load()
        .is_ok_and(|c| c.has_developer_key() || !c.music_user_token.is_empty());
    host || creds
}

/// Artwork decoded off the frame thread: the `now` key, the image pointer
/// it came from, and the picture.
type Decoded = (String, usize, Option<Arc<starcore::image::RgbaImage>>);

/// Longest edge kept when a cover is decoded: as the local art worker keeps.
const THUMB_MAX: u32 = 512;

/// The cloud side of the window.
#[derive(Default)]
pub struct Cloud {
    pub source: Source,
    /// The sources set up on this machine, in [`Source::ALL`] order: what the
    /// switch shows and `M` cycles through. Worked out once, at start.
    offered: Vec<Source>,
    /// Created the first time Apple Music is shown, and kept: its SSH helper
    /// and the browser's place survive a trip back to the local collection.
    tunes: Option<Tunes>,
    /// When the stream was last (re)started, so a failing Mac is retried
    /// every few seconds rather than every frame.
    pub live_tried: Option<std::time::Instant>,
    /// When the player was last told to play the stream again.
    pub live_kick: Option<std::time::Instant>,
    /// Artwork for what Music.app is playing, decoded for the album panel.
    art: Option<Arc<Album>>,
    /// The `now` key and image pointer [`Self::art`] was decoded from.
    art_for: Option<(String, usize)>,
    art_rx: Option<Receiver<Decoded>>,
    /// The local queue, put aside while the AirPlay route plays through the
    /// local player.
    pub live: Option<live::Parked>,
}

impl Cloud {
    pub fn new(source: Source) -> Self {
        Self::offering(
            source,
            Source::ALL.into_iter().filter(|s| s.configured()).collect(),
        )
    }

    /// Start on `source` if it is among `offered`, else the local collection.
    pub fn offering(source: Source, mut offered: Vec<Source>) -> Self {
        if !offered.contains(&Source::Local) {
            offered.insert(0, Source::Local);
        }
        Self {
            source: if offered.contains(&source) {
                source
            } else {
                Source::Local
            },
            offered,
            ..Self::default()
        }
    }

    /// The sources the switch shows. Empty when the local collection is the
    /// only one: a switch with one position is not a switch.
    pub fn switchable(&self) -> &[Source] {
        if self.offered.len() > 1 {
            &self.offered
        } else {
            &[]
        }
    }

    /// Whether `source` is set up here and can be switched to.
    pub fn offers(&self, source: Source) -> bool {
        source == Source::Local || self.offered.contains(&source)
    }

    /// The source `M` moves to: the next one offered, in turn.
    pub fn next(&self) -> Source {
        let i = self
            .offered
            .iter()
            .position(|s| *s == self.source)
            .unwrap_or(0);
        self.offered
            .get((i + 1) % self.offered.len().max(1))
            .copied()
            .unwrap_or(Source::Local)
    }

    /// Whether a cloud source is filling the window.
    pub fn active(&self) -> bool {
        self.source == Source::AppleMusic
    }

    /// Whether what is heard is Apple Music: its source is shown, or the
    /// Mac's stream is playing here behind the local collection. What is
    /// playing -- title, cover, album, quality -- is then Music.app's.
    pub fn heard(&self) -> bool {
        self.active() || self.live.is_some()
    }

    /// Apple Music, started on first use.
    pub fn tunes(&mut self) -> &mut Tunes {
        self.tunes.get_or_insert_with(|| {
            let cfg = startunes::Config::load().unwrap_or_else(|e| {
                tracing::warn!("startunes config: {e:#}; using defaults");
                startunes::Config::default()
            });
            let creds = startunes::Credentials::load().unwrap_or_default();
            Tunes::new(cfg, &creds)
        })
    }

    /// Apple Music, if it has been started.
    pub fn started(&self) -> Option<&Tunes> {
        self.tunes.as_ref()
    }

    pub fn started_mut(&mut self) -> Option<&mut Tunes> {
        self.tunes.as_mut()
    }

    /// Apply what the background threads have reported. Once a frame.
    pub fn poll(&mut self) {
        let Some(t) = self.tunes.as_mut() else { return };
        t.poll();
        self.follow_art();
    }

    /// Decode new artwork off the frame thread when it arrives.
    fn follow_art(&mut self) {
        if let Some(rx) = &self.art_rx {
            match rx.try_recv() {
                Ok((key, ptr, image)) => {
                    self.art_rx = None;
                    if self
                        .art_for
                        .as_ref()
                        .is_some_and(|f| f.0 == key && f.1 == ptr)
                    {
                        if let Some(a) = self.art.as_mut() {
                            Arc::make_mut(a).image = image;
                        }
                    }
                }
                Err(TryRecvError::Empty) => {}
                Err(TryRecvError::Disconnected) => self.art_rx = None,
            }
        }
        let Some(t) = self.tunes.as_ref() else { return };
        let key = t.now.key.clone();
        let image = t.now_image().cloned();
        let ptr = image.as_ref().map_or(0, |i| Arc::as_ptr(i) as usize);
        let item_known = t.now_item().is_some();
        let want = (key.clone(), ptr);
        // The detail can arrive before the picture and is worth showing at
        // once, so it is rebuilt whenever the match changes too.
        let fresh = self.art_for.as_ref() != Some(&want)
            || self
                .art
                .as_ref()
                .is_some_and(|a| a.detail.is_none() && item_known);
        if !fresh {
            return;
        }
        let keep = self
            .art
            .as_ref()
            .filter(|_| self.art_for.as_ref().is_some_and(|f| f == &want))
            .and_then(|a| a.image.clone());
        self.art = album_for(t).map(|mut a| {
            a.image = keep;
            Arc::new(a)
        });
        self.art_for = Some(want);
        if let Some(bytes) = image.filter(|_| self.art.as_ref().is_some_and(|a| a.image.is_none()))
        {
            let (tx, rx) = crossbeam_channel::bounded(1);
            self.art_rx = Some(rx);
            std::thread::spawn(move || {
                let decoded = starcore::image::load_from_memory(&bytes)
                    .map(|i| Arc::new(i.thumbnail(THUMB_MAX, THUMB_MAX).to_rgba8()))
                    .map_err(|e| tracing::warn!("apple music artwork: {e}"))
                    .ok();
                let _ = tx.send((key, ptr, decoded));
            });
        }
    }

    /// The album panel's contents.
    pub fn album(&self) -> Option<Arc<Album>> {
        self.art.clone()
    }

    /// What the player panel's title line says.
    pub fn title(&self) -> String {
        match self.tunes.as_ref() {
            None => "Apple Music".into(),
            Some(t) if !t.status.running && t.status_at.is_none() => {
                "connecting to Music.app\u{2026}".into()
            }
            Some(t) if !t.status.running => {
                "Music.app is not running \u{b7} space starts it".into()
            }
            Some(t) => match &t.status.track {
                Some(tr) => {
                    let mut line = if tr.artist.is_empty() {
                        tr.name.clone()
                    } else {
                        format!("{} \u{2014} {}", tr.artist, tr.name)
                    };
                    if !tr.album.is_empty() {
                        line.push_str(&format!(" ({})", tr.album));
                    }
                    if tr.loved {
                        line.push_str(" \u{2665}");
                    }
                    line
                }
                None => "nothing playing in Music.app".into(),
            },
        }
    }

    /// The player panel's technical line: what the stream is, where it goes,
    /// and whether anything on the way costs quality.
    pub fn tech(&self, live_tech: &str) -> String {
        let Some(t) = self.tunes.as_ref() else {
            return "APPLE MUSIC".into();
        };
        let mut parts = vec!["APPLE MUSIC".to_string()];
        let quality = t.now_quality();
        match quality {
            // What Apple offers for the song, not what is arriving: that is
            // the route's verdict further along.
            Some("HI-RES") => parts.push("HI-RES LOSSLESS AVAILABLE".into()),
            Some("LOSSLESS") => parts.push("LOSSLESS AVAILABLE".into()),
            Some(q) => parts.push(q.into()),
            None => {}
        }
        if let Some(tr) = t.status.track.as_ref() {
            // What the file in Music.app actually is: "AAC audio file" at
            // 256 kbps is lossy whatever the catalog says it could be.
            let codec = tr
                .kind
                .trim_end_matches(" audio file")
                .trim_end_matches(" audio")
                .to_uppercase();
            // Music.app describes every Apple Music track as "Apple Music
            // AAC audio file, 256 kbps" whatever it streams, so that says
            // nothing; a file in the library does.
            let subscription = codec.starts_with("APPLE MUSIC");
            if !codec.is_empty() && !subscription {
                parts.push(if tr.bit_rate > 0 {
                    format!("{codec} {} kbps", tr.bit_rate)
                } else {
                    codec
                });
            }
            if tr.sample_rate > 0 {
                parts.push(startunes::engine::khz(tr.sample_rate));
            }
        }
        match t.route() {
            Route::Airplay | Route::Stream => {
                parts.push("Mac \u{2192} STAR/AMP".into());
                if let Some(c) = live::content() {
                    parts.push(c.label());
                }
                if !live_tech.is_empty() {
                    parts.push(live_tech.to_string());
                }
            }
            Route::Native => match &t.output {
                Some(o) => {
                    parts.push(format!("Mac \u{2192} {}", o.describe()));
                    if !o.lossless() {
                        parts.push(format!("{} is lossy", o.transport_label()));
                    } else if let Some(tr) = t.status.track.as_ref() {
                        if tr.sample_rate > o.sample_rate && o.sample_rate > 0 {
                            parts.push(format!(
                                "output below the track's {}",
                                startunes::engine::khz(tr.sample_rate)
                            ));
                        }
                    }
                }
                None => parts.push("Mac".into()),
            },
        }
        parts.join(" \u{b7} ")
    }

    /// Whether Apple Music is heard through this player.
    pub fn here(&self) -> bool {
        matches!(self.route(), Route::Airplay | Route::Stream)
    }

    /// Where the route is going, for the status bar.
    pub fn route(&self) -> Route {
        self.tunes.as_ref().map_or(Route::Native, Tunes::route)
    }
}

/// The album panel's view of the playing track.
fn album_for(t: &Tunes) -> Option<Album> {
    let track = t.status.track.as_ref()?;
    let item = t.now_item();
    let year = item
        .and_then(|i| i.year.get(..4))
        .and_then(|y| y.parse::<i64>().ok());
    let codec = item
        .and_then(|i| i.quality())
        .map(|q| match q {
            "HI-RES" => "Hi-Res Lossless",
            "LOSSLESS" => "Lossless",
            "ATMOS" => "Dolby Atmos",
            other => other,
        })
        .map(str::to_string);
    let detail = item.map(|i| AlbumDetail {
        album: Some(if track.album.is_empty() {
            i.album.clone()
        } else {
            track.album.clone()
        }),
        artist: Some(if track.artist.is_empty() {
            i.artist.clone()
        } else {
            track.artist.clone()
        }),
        year,
        original_year: year,
        codec,
        genre: None,
        mb_release_id: None,
        mb_artist_id: None,
        track_count: i.track_count as usize,
        total_ms: 0,
        dir_id: 0,
        file_rel: String::new(),
        track_title: Some(track.name.clone()),
        track_artist: Some(track.artist.clone()),
    });
    Some(Album {
        uri: t.now.key.clone(),
        detail,
        art: None,
        desktop_art_url: None,
        image: None,
        source: item
            .is_some()
            .then_some(crate::library::art::Source::AppleMusic),
        choice: 0,
        choices: 0,
        labels: Vec::new(),
        offers: Vec::new(),
    })
}

/// A short name for a lossy transport, for the warning.
trait TransportLabel {
    fn transport_label(&self) -> &'static str;
}

impl TransportLabel for startunes::engine::OutputDevice {
    fn transport_label(&self) -> &'static str {
        match self.transport.as_str() {
            "bluetooth" => "Bluetooth",
            "airplay" => "AirPlay",
            _ => "the output",
        }
    }
}

/// The stream route as a live source in STAR/AMP's own player.
///
/// The Mac's capture (Music.app → BlackHole → `startunes capture` over SSH)
/// is process-wide because the decoder is opened on the player's worker
/// thread from nothing but a URI. While it runs, the queue holds one item,
/// [`URI`], and the local queue it replaced is [`Parked`] until the route
/// goes back to the Mac or the window leaves Apple Music.
///
/// A decoder's format is fixed when it opens, so when the Mac switches rate
/// for a new track the decoder ends and asks (through [`take_restart`]) to
/// be opened again at the new one: no resampling anywhere.
pub mod live {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};

    use anyhow::{anyhow, Result};
    use startunes::capture::{Block, Format, Receiver};

    use crate::audio::decode::{Decoder, StreamSpec};
    use crate::playlist::queue::QueueItem;

    /// The queue entry that plays the stream.
    pub const URI: &str = "startunes:stream";

    struct Running {
        rx: Receiver,
        /// The format of the blocks at the head of the queue: what the
        /// next decoder opens at.
        format: Mutex<Option<Format>>,
    }

    impl Running {
        /// The receiver's next block. When the capture has ended, the
        /// receiver is let go and [`take_lost`] says so once: the Mac has
        /// given its speakers back, so Music.app must be paused.
        fn next_block(self: &Arc<Self>, timeout: Duration) -> Result<Option<Block>> {
            let r = self.rx.next_block(timeout);
            if r.is_err() {
                let mut slot = RECEIVER.lock().unwrap_or_else(|p| p.into_inner());
                if slot.as_ref().is_some_and(|s| Arc::ptr_eq(s, self)) {
                    slot.take();
                    LOST.store(true, Ordering::SeqCst);
                }
            }
            r
        }
    }

    /// True once after the Mac's capture ended on its own.
    pub fn take_lost() -> bool {
        LOST.swap(false, Ordering::SeqCst)
    }

    static RECEIVER: Mutex<Option<Arc<Running>>> = Mutex::new(None);
    static RESTART: AtomicBool = AtomicBool::new(false);
    /// Set when the Mac's capture ended under a playing stream.
    static LOST: AtomicBool = AtomicBool::new(false);
    static CONTENT: Mutex<Option<Content>> = Mutex::new(None);

    /// What the samples themselves show. Lossless audio at unity gain lands
    /// exactly on 16- or 24-bit values; decoded AAC, or anything scaled on
    /// the way (volume, EQ, Sound Check, resampling), does not.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum Content {
        Exact(u32),
        NotExact,
    }

    impl Content {
        pub fn label(self) -> String {
            match self {
                Content::Exact(bits) => format!("verified lossless {bits}-bit"),
                Content::NotExact => "NOT LOSSLESS (lossy or altered on the Mac)".into(),
            }
        }
    }

    /// The last verdict on the stream's samples.
    pub fn content() -> Option<Content> {
        *CONTENT.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// Counts over a window of samples.
    #[derive(Default)]
    struct Census {
        frames: usize,
        nonzero: usize,
        on16: usize,
        on24: usize,
    }

    impl Census {
        fn add(&mut self, s: &[f32], channels: usize, rate: u32) {
            for &x in s {
                if x != 0.0 {
                    self.nonzero += 1;
                    let v = f64::from(x);
                    if (v * 32768.0).fract() == 0.0 {
                        self.on16 += 1;
                    }
                    if (v * 8_388_608.0).fract() == 0.0 {
                        self.on24 += 1;
                    }
                }
            }
            self.frames += s.len() / channels.max(1);
            // Judge every five seconds of sound.
            if self.frames >= rate as usize * 5 {
                if self.nonzero >= 10_000 {
                    let verdict = if self.on16 == self.nonzero {
                        Content::Exact(16)
                    } else if self.on24 == self.nonzero {
                        Content::Exact(24)
                    } else {
                        Content::NotExact
                    };
                    let mut slot = CONTENT.lock().unwrap_or_else(|p| p.into_inner());
                    if *slot != Some(verdict) {
                        tracing::info!(
                            target: "staramp::cloud",
                            "stream content: {} ({} of {} samples on 16-bit values, {} on 24-bit)",
                            verdict.label(),
                            self.on16,
                            self.nonzero,
                            self.on24
                        );
                    }
                    *slot = Some(verdict);
                }
                *self = Census::default();
            }
        }
    }

    /// The local queue as it was before the live item replaced it.
    pub struct Parked {
        pub items: Vec<QueueItem>,
        pub index: Option<usize>,
        pub was_playing: bool,
    }

    /// Start the capture on the Mac.
    pub fn start(cfg: &startunes::config::EngineConfig) -> Result<()> {
        let mut slot = RECEIVER.lock().unwrap_or_else(|p| p.into_inner());
        if slot.is_none() {
            if cfg.host.is_empty() {
                return Err(anyhow!("the stream route needs [engine] host, the Mac"));
            }
            let rx = Receiver::start(&cfg.host, &cfg.executable, cfg.ssh_config.as_deref())?;
            *slot = Some(Arc::new(Running {
                rx,
                format: Mutex::new(None),
            }));
        }
        Ok(())
    }

    /// Stop it. A decoder still holding it lets it go at its next read.
    pub fn stop() {
        RECEIVER.lock().unwrap_or_else(|p| p.into_inner()).take();
        LOST.store(false, Ordering::SeqCst);
        RESTART.store(false, Ordering::SeqCst);
        *CONTENT.lock().unwrap_or_else(|p| p.into_inner()) = None;
    }

    pub fn running() -> bool {
        RECEIVER.lock().unwrap_or_else(|p| p.into_inner()).is_some()
    }

    /// What the stream carries, once the Mac has said.
    pub fn format() -> Option<Format> {
        let r = RECEIVER.lock().unwrap_or_else(|p| p.into_inner()).clone()?;
        let f = *r.format.lock().unwrap();
        f
    }

    /// True once after a decoder ended at a format change: play the live
    /// item again.
    pub fn take_restart() -> bool {
        RESTART.swap(false, Ordering::SeqCst)
    }

    pub fn is_live(rel_path: &str) -> bool {
        rel_path == URI || rel_path == "startunes:airplay"
    }

    /// The single queue entry that plays the route.
    pub fn item() -> QueueItem {
        let mut item = QueueItem::new(crate::playlist::uri::TrackUri::File {
            rel_path: URI.into(),
        });
        item.title = Some("Music.app stream".into());
        item.artist = Some("Apple Music".into());
        item
    }

    /// Sound held before playing starts, and kept against network jitter.
    const PREFILL: Duration = Duration::from_millis(300);
    /// More than this queued means this machine's clock runs slower than
    /// the Mac's (or playback stalled): skip back to [`PREFILL`].
    const BACKLOG: Duration = Duration::from_millis(1500);
    /// Wait this long for a block before playing silence instead.
    const WAIT: Duration = Duration::from_millis(200);

    /// The decoder for [`URI`].
    pub fn decoder() -> Result<Box<dyn Decoder>> {
        let run = RECEIVER
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
            .ok_or_else(|| anyhow!("the Apple Music stream is not running"))?;
        RESTART.store(false, Ordering::SeqCst);
        let mut live = Live {
            run,
            spec: Format {
                rate: 0,
                channels: 2,
            },
            pending: Vec::new(),
            at: 0,
            pos: 0,
            ended: false,
            block_frames: 512,
            census: Census::default(),
        };
        live.open()?;
        Ok(Box::new(live))
    }

    struct Live {
        run: Arc<Running>,
        spec: Format,
        pending: Vec<f32>,
        at: usize,
        pos: u64,
        /// The format changed: this decoder is done.
        ended: bool,
        /// Frames per block as the Mac sends them, for sizing the queue.
        block_frames: usize,
        census: Census,
    }

    impl Live {
        /// Find the format and the live edge: everything already queued at
        /// the current format is skipped but the last [`PREFILL`] of it.
        fn open(&mut self) -> Result<()> {
            let deadline = Instant::now() + Duration::from_secs(20);
            let mut format = *self.run.format.lock().unwrap();
            let mut held: std::collections::VecDeque<Vec<f32>> = Default::default();
            loop {
                let left = deadline.saturating_duration_since(Instant::now());
                if left.is_zero() {
                    return Err(anyhow!("the Mac's stream sent nothing for 20 s"));
                }
                match self.run.next_block(left.min(Duration::from_millis(50)))? {
                    Some(Block::Format(f)) => {
                        *self.run.format.lock().unwrap() = Some(f);
                        format = Some(f);
                        held.clear();
                    }
                    Some(Block::Pcm(p)) => {
                        if format.is_some() {
                            held.push_back(p);
                        }
                    }
                    Some(Block::Ended(why)) => return Err(anyhow!(why)),
                    None => {}
                }
                let Some(f) = format else { continue };
                let ch = usize::from(f.channels);
                let want = f.rate as usize * PREFILL.as_millis() as usize / 1000;
                let mut have: usize = held.iter().map(|b| b.len() / ch).sum();
                while have > want {
                    let first = held.front().map_or(0, |b| b.len() / ch);
                    if have - first < want {
                        break;
                    }
                    have -= first;
                    held.pop_front();
                }
                if have >= want && self.run.rx.queued() == 0 {
                    if let Some(b) = held.front() {
                        self.block_frames = (b.len() / ch).max(1);
                    }
                    self.spec = f;
                    self.pending = held.into_iter().flatten().collect();
                    self.at = 0;
                    tracing::info!(target: "staramp::cloud", "stream opens at {} Hz, {} ch", f.rate, f.channels);
                    return Ok(());
                }
            }
        }
    }

    impl Decoder for Live {
        fn spec(&self) -> StreamSpec {
            StreamSpec {
                sample_format: starcore::pcm::SampleFormat::F32,
                channel_mask: 0,
                sample_rate: self.spec.rate,
                channels: self.spec.channels,
                bit_depth: Some(24),
            }
        }

        fn read(&mut self, out: &mut [f64]) -> Result<usize> {
            if self.ended {
                return Ok(0);
            }
            let ch = usize::from(self.spec.channels);
            // Clock drift, slowly: drop the excess back to the prefill.
            let backlog = self.spec.rate as usize * BACKLOG.as_millis() as usize / 1000;
            if self.run.rx.queued() * self.block_frames > backlog {
                let keep = self.spec.rate as usize * PREFILL.as_millis() as usize
                    / 1000
                    / self.block_frames;
                let mut skipped = 0;
                while self.run.rx.queued() > keep {
                    match self.run.next_block(Duration::ZERO)? {
                        Some(Block::Pcm(_)) => skipped += 1,
                        Some(Block::Format(f)) => {
                            *self.run.format.lock().unwrap() = Some(f);
                            if f != self.spec {
                                self.ended = true;
                                RESTART.store(true, Ordering::SeqCst);
                                return Ok(0);
                            }
                        }
                        Some(Block::Ended(why)) => return Err(anyhow!(why)),
                        None => break,
                    }
                }
                tracing::warn!(target: "staramp::cloud", "stream: {skipped} blocks skipped to catch up");
            }
            let want = out.len() / ch * ch;
            let mut written = 0;
            while written < want {
                if self.at < self.pending.len() {
                    let n = (self.pending.len() - self.at).min(want - written);
                    for (o, s) in out[written..written + n]
                        .iter_mut()
                        .zip(&self.pending[self.at..self.at + n])
                    {
                        *o = f64::from(*s);
                    }
                    self.at += n;
                    written += n;
                    continue;
                }
                let wait = if written == 0 { WAIT } else { Duration::ZERO };
                match self.run.next_block(wait)? {
                    Some(Block::Pcm(p)) => {
                        self.census.add(&p, ch, self.spec.rate);
                        self.pending = p;
                        self.at = 0;
                    }
                    Some(Block::Format(f)) => {
                        *self.run.format.lock().unwrap() = Some(f);
                        if f != self.spec {
                            tracing::info!(target: "staramp::cloud", "stream: {} Hz -> {} Hz, reopening", self.spec.rate, f.rate);
                            self.ended = true;
                            RESTART.store(true, Ordering::SeqCst);
                            break;
                        }
                    }
                    Some(Block::Ended(why)) => return Err(anyhow!(why)),
                    None if written == 0 => {
                        // As much silence as the wait lasted, so the clock and
                        // the visualizer keep time while nothing arrives.
                        let quiet = (self.spec.rate as usize * WAIT.as_millis() as usize / 1000
                            * ch)
                            .min(want);
                        out[..quiet].fill(0.0);
                        written = quiet;
                        break;
                    }
                    None => break,
                }
            }
            let frames = written / ch;
            self.pos += frames as u64;
            Ok(frames)
        }

        /// A live stream has no other place to be.
        fn seek(&mut self, _frame: u64) -> Result<u64> {
            Ok(self.pos)
        }

        fn position(&self) -> u64 {
            self.pos
        }

        fn total_frames(&self) -> Option<u64> {
            None
        }

        fn codec(&self) -> &str {
            "pcm"
        }

        fn bitrate_kbps(&self) -> Option<u32> {
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sources_round_trip_and_unknown_ones_are_local() {
        for s in Source::ALL {
            assert_eq!(Source::parse(s.name()), s);
        }
        assert_eq!(
            Source::parse("Apple Music".replace(' ', "-").as_str()),
            Source::AppleMusic
        );
        assert_eq!(Source::parse("tidal"), Source::Local);
    }

    #[test]
    fn cycling_visits_only_what_is_offered() {
        let both = || vec![Source::Local, Source::AppleMusic];
        let mut c = Cloud::offering(Source::Local, both());
        assert_eq!(c.next(), Source::AppleMusic);
        c.source = Source::AppleMusic;
        assert_eq!(c.next(), Source::Local);
        assert_eq!(Cloud::offering(Source::Local, vec![]).next(), Source::Local);
    }

    #[test]
    fn a_source_not_offered_starts_local() {
        assert_eq!(
            Cloud::offering(Source::Spotify, vec![]).source,
            Source::Local
        );
        assert_eq!(
            Cloud::offering(Source::AppleMusic, vec![]).source,
            Source::Local
        );
        assert!(Cloud::offering(Source::AppleMusic, vec![Source::AppleMusic]).active());
    }

    #[test]
    fn the_switch_hides_when_local_is_all_there_is() {
        assert!(Cloud::offering(Source::Local, vec![])
            .switchable()
            .is_empty());
        let c = Cloud::offering(Source::Local, vec![Source::AppleMusic]);
        assert_eq!(c.switchable(), [Source::Local, Source::AppleMusic]);
        assert!(!c.offers(Source::Spotify));
    }
}
