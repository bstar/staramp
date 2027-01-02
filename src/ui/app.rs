//! The application: state, event loop, and layout.
//!
//! Layout is Winamp's docked windows — main player, equalizer, playlist —
//! stacked, each independently show/hideable, each with its own border. That
//! structure is the point: it is what makes the thing read as Winamp rather
//! than as one more bordered box full of sections.

mod activity_play;
mod eq_profiles;
#[cfg(feature = "terminal-graphics")]
mod graphical;
mod help;
mod media_server;
#[cfg(feature = "terminal-graphics")]
mod ssh_audio;

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::Result;
use starcore::chrome::rgb;
use starcore::chrome::scrollbar::Scrollbars;
use starcore::crossterm::event::{
    self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent,
    MouseEventKind,
};
use starcore::mouse::{hit, ClickTracker};
use starcore::ratatui::layout::Rect;
use starcore::ratatui::style::{Color, Style};
use starcore::ratatui::widgets::Widget;
use unicode_width::UnicodeWidthStr;

use crate::audio::dsp::eq;
use crate::audio::player::{Command, PlayState, Player};
use crate::config::edit::Value;
use crate::fx::reactive::{reactive_dt, OnsetDetector};
use crate::fx::{EffectKind, TextEffect};
use crate::mirror::Mirror;
use crate::playlist::queue::QueueItem;
use crate::session::{self, Session};
use crate::theme::builtin;
use crate::theme::Theme;
use crate::ui::graphics::GraphicsExt as _;
use crate::ui::keymap::{self, Action};
use crate::ui::panels::album;
use crate::ui::panels::chooser::{self, ChooserView};
use crate::ui::panels::picker::{self, PickerView, PlaylistEntry};
use crate::ui::panels::playlist::{self, PlaylistView};
use crate::ui::panels::resume::ResumeView;
use crate::ui::panels::settings::{self, SettingsView};
use crate::ui::panels::Bar;
use crate::ui::panels::{equalizer, equalizer::EqView, header, player, player::PlayerView};
use crate::ui::term;
use crate::vis::meter::Meters;
use crate::vis::mode::VisMode;
use crate::vis::spectrum::{Motion, Spectrum};

/// Animation cadence. The reference's separation of animation from analysis is
/// worth keeping: the FFT does not need to run at frame rate.
const FRAME: Duration = Duration::from_millis(33);
const THEME_SELECTION_FOR: Duration = Duration::from_secs(3);

/// Below this the docked layout has nowhere to go.
const MIN_WIDTH: u16 = 40;
const MIN_HEIGHT: u16 = 8;

/// Padding per side, never so much that the layout is squeezed out.
fn clamp_padding(requested: u16, available: u16, minimum: u16) -> u16 {
    requested.min(available.saturating_sub(minimum) / 2)
}
/// Seconds for the seek bar's highlight to cross it once.
const SEEK_SHEEN_PERIOD: f32 = 3.5;

const MARQUEE_STEP: Duration = Duration::from_millis(200);

/// Keep the cursor on a row this window can draw. Filters and folds are local
/// presentation, so this automatic move must not be sent as a new shared
/// cursor choice on the next frame.
fn keep_cursor_visible_locally(
    rows: &playlist::Rows,
    items: &[QueueItem],
    cursor: &mut usize,
    last_view: &mut crate::view::View,
) {
    let Some(next) = rows.nearest_shown(*cursor) else {
        return;
    };
    if next != *cursor {
        if let Some(item) = items.get(next) {
            *cursor = next;
            last_view.cursor = item.uri.to_string();
        }
    }
}

/// Where the docked windows sit.
///
/// Computed once and used by both the renderer and the mouse handler, so a
/// click and the thing it appears to be over are always the same rect.
struct Regions {
    /// The padded area everything is drawn inside.
    area: Rect,
    player: Rect,
    album: Option<Rect>,
    equalizer: Option<Rect>,
    history: Option<Rect>,
    playlist: Option<Rect>,
    status: Rect,
    panes: starcore::panes::Layout<Focus>,
}

/// The cell presentation keeps panel intent separate from viewport hiding.
fn cell_panes(
    area: Rect,
    album: bool,
    equalizer: bool,
    history: bool,
    playlist: bool,
) -> starcore::panes::Layout<Focus> {
    use starcore::panes::{Node, Overflow, Size, Visibility};
    let optional = |id, rows, open, priority| {
        Node::pane(id)
            .height(Size::fixed(rows))
            .priority(priority)
            .overflow(Overflow::Hide)
            .visibility(if open {
                Visibility::Expanded
            } else {
                Visibility::Hidden
            })
    };
    Node::column(vec![
        Node::pane(Focus::Player)
            .height(Size::bounded(
                MIN_HEIGHT - 1,
                crate::ui::panels::player::PANEL_ROWS,
                crate::ui::panels::player::PANEL_ROWS,
            ))
            .priority(100),
        optional(
            Focus::Album,
            crate::ui::panels::album::PANEL_ROWS,
            album,
            10,
        ),
        optional(
            Focus::Equalizer,
            crate::ui::panels::equalizer::PANEL_ROWS,
            equalizer,
            20,
        ),
        optional(
            Focus::History,
            crate::ui::panels::history::PANEL_ROWS,
            history,
            30,
        ),
        Node::pane(Focus::Playlist)
            .height(Size::fill(4))
            .overflow(Overflow::Hide)
            .visibility(if playlist {
                Visibility::Expanded
            } else {
                Visibility::Hidden
            }),
    ])
    .layout(area)
    .expect("unique, bounded player pane IDs")
}

/// The cover chooser's state while it is open.
///
/// The rows are built once when it opens rather than every frame: they come
/// from the worker's published album, which can change underneath, and a list
/// that reorders itself while somebody is arrowing down it is a trap.
struct Chooser {
    /// The track it was opened for. Closing on a track change would be rude;
    /// choosing for the wrong album would be worse.
    uri: String,
    rows: Vec<chooser::Row>,
    /// How many leading rows are images already on disk. The rest are
    /// releases, indexed from this.
    local: usize,
    cursor: usize,
    scroll: usize,
}

/// What a settings row does when it is chosen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Setting {
    Panel(Focus),
    Graphics,
    FetchArt,
    ChooseCover,
    RetryCover,
    OpenCover,
    OpenArtistCatalog,
    OpenAlbumCatalog,
    Shuffle,
    Repeat,
    Visualizer,
    Crossfade,
    AudioCompatibility,
    Animations,
    LoadPlaylist,
    ReloadLibrary,
    EqEnabled,
    EqPreset,
    EqSaveProfile,
    EqReset,
    EqImport,
    EqExport,
    EqNewProfile,
    EqDuplicateProfile,
    EqRenameProfile,
    EqDeleteProfile,
    EqStageEnabled,
    EqType,
    EqChannels,
    EqFrequency,
    EqGain,
    EqWidth,
    EqAdd,
    EqDuplicate,
    EqMoveUp,
    EqMoveDown,
    EqRemove,
    GroupOrder,
    GroupDirection,
    ClearAlbumOrder,
    JourneyPreset,
    JourneyIntensity,
    JourneyArtistGap,
    JourneyArtistVariety,
    JourneyMinMatch,
    JourneySeed,
    JourneyApply,
    JourneyWhy,
    JoinSession,
    ReplaceQueue,
    AddAppend,
    AddReplace,
    AddCancel,
    SavePlaylist,
    SaveOverwrite,
    SaveAsNew,
    SaveCancel,
    Scrobble(crate::activity::Provider),
    RetryScrobbles,
    AuthLastfm,
    AuthListenbrainz,
    AuthStarlisten,
    TestStarlisten,
    DiscordPresence,
    Media(media_server::Command),
}

/// Which list the one overlay is showing.
///
/// A panel can offer more than one, so this rather than `panel` alone decides
/// whether a click on `settings` switches lists or closes the box, and which
/// rows a refresh rebuilds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Overlay {
    Panels,
    Settings,
    Media,
    Filter,
    Gravity,
    /// A window opened on a playlist while a session was already running,
    /// asking what to do about it.
    Joining,
    /// What `space` in the browser should do with what it has picked.
    Adding,
    /// Where an edited playlist should be written.
    Saving,
}

impl Overlay {
    fn heading(self) -> &'static str {
        match self {
            Overlay::Settings => "SETTINGS",
            Overlay::Media => "MEDIA SERVER",
            Overlay::Panels => "PANELS",
            Overlay::Filter => "SORTING",
            Overlay::Gravity => "GRAVITY",
            Overlay::Joining => "ALREADY PLAYING",
            Overlay::Adding => "ADD",
            Overlay::Saving => "SAVE",
        }
    }
}

/// A panel's settings while they are open.
///
/// The rows are rebuilt after every change rather than patched, so what is on
/// screen is always what the setting actually is -- including when changing one
/// thing changes another's wording.
struct SettingsState {
    panel: Focus,
    kind: Overlay,
    title: String,
    rows: Vec<settings::Row>,
    items: Vec<Setting>,
    cursor: usize,
    scroll: usize,
}

enum PlaylistAddStep {
    Menu,
    /// A listen from the Activity panel: `source.uri` names it and
    /// `view_index` is its row in the activity list.
    Activity,
    ImportAlbum,
    ImportArtist(Vec<PathBuf>),
    ImportArtistName {
        candidates: Vec<PathBuf>,
        value: starcore::input::TextInput,
    },
    ImportConflict(PathBuf),
    ImportReject,
    ConfirmAlbums(AlbumBatch),
    TimelineSource,
    TimelineYear {
        source: crate::library::timeline::DateSource,
        years: Vec<i32>,
    },
    Destinations(Vec<crate::playlist::add::Destination>),
    Matches(crate::playlist::add::Destination),
    Confirm {
        destination: crate::playlist::add::Destination,
        matched: crate::playlist::add::TrackMatch,
    },
}

/// The track captured by a right click and the modal reached from it.
struct PlaylistAddState {
    source: QueueItem,
    /// Position in the visible queue when the menu was opened. This identifies
    /// the exact occurrence when the same track appears more than once.
    view_index: usize,
    step: PlaylistAddStep,
    cursor: usize,
    scroll: usize,
}

#[derive(serde::Serialize, serde::Deserialize)]
struct ImportPanels {
    equalizer: bool,
    album: bool,
    activity: bool,
    playlist: bool,
}

impl ImportPanels {
    fn path() -> anyhow::Result<PathBuf> {
        Ok(crate::paths::config_dir()?.join("import-panels.toml"))
    }

    fn load() -> Self {
        Self::path()
            .ok()
            .and_then(|path| std::fs::read_to_string(path).ok())
            .and_then(|data| toml::from_str(&data).ok())
            .unwrap_or(Self {
                equalizer: false,
                album: false,
                activity: false,
                playlist: true,
            })
    }

    fn save(&self) -> anyhow::Result<()> {
        starcore::fs::write_private(&Self::path()?, toml::to_string(self)?.as_bytes())?;
        Ok(())
    }
}

struct AlbumBatch {
    reject: bool,
    // Snapshot the confirmed folders. A rescan may reorder the inbox.
    folders: std::collections::VecDeque<PathBuf>,
}

struct ImportMode {
    checked: std::collections::HashSet<PathBuf>,
    batch: Option<AlbumBatch>,
    staging: PathBuf,
    library: PathBuf,
    quarantine: PathBuf,
    albums: Vec<crate::library::import::Album>,
    pending: Option<PendingImport>,
    running: Option<ImportJob>,
    outcome: Option<(String, Instant)>,
    operation: Option<String>,
    active_uris: Vec<String>,
}

struct ImportJob {
    progress: Arc<std::sync::Mutex<crate::library::import::Progress>>,
    result: std::sync::mpsc::Receiver<ImportResult>,
    thread: std::thread::JoinHandle<()>,
}

struct ImportResult {
    finished: FinishedImport,
    refreshed: Option<Result<Vec<crate::library::import::Album>, String>>,
}

enum FinishedImport {
    Imported(Result<crate::library::import::Imported, String>),
    Rejected(Result<PathBuf, String>),
}

enum PendingImport {
    Import {
        album: crate::library::import::Album,
        artist_dir: PathBuf,
        conflict: crate::library::import::Conflict,
    },
    Reject(crate::library::import::Album),
}

/// Every setting that outlives the session, as `config.toml` last had it.
///
/// One place that knows what persists, diffed on the save timer rather than a
/// `remember` call beside every mutation. The panels alone are opened and
/// closed from four places each -- a key, the header's `close`, a settings
/// row, and the album panel opening itself to show a cover -- and a rule that
/// has to be remembered at each of them is a rule that will be forgotten at
/// one of them.
///
/// Seeded from the file at startup, so a setting that was never touched is
/// never written and a hand-edited config keeps its shape.
#[derive(Debug, Clone, PartialEq)]
struct Remembered {
    theme: String,
    volume: f32,
    seek_style: String,
    graphics: String,
    buttons: String,
    show_album: bool,
    show_equalizer: bool,
    show_playlist: bool,
    show_scrobbler: bool,
    scrobble: crate::config::Scrobble,
    discord_presence: bool,
    vis_mode: String,
    bar_width: u16,
    bar_gap: u16,
    animations: bool,
    fetch_art: bool,
    group_by: String,
    group_desc: bool,
    shuffle: bool,
    repeat: String,
    crossfade: bool,
    journey_preset: String,
    journey_intensity: f32,
    journey_artist_gap: usize,
    journey_artist_variety: f32,
    journey_min_match: f32,
    journey_seed: u64,
    eq_enabled: bool,
    eq_preset: String,
    eq_preamp: f32,
    eq_gains: [f32; 10],
}

impl Remembered {
    fn from_config(cfg: &crate::config::Config) -> Self {
        Self {
            theme: cfg.theme.clone(),
            volume: cfg.volume,
            seek_style: cfg.ui.seek_style.clone(),
            graphics: cfg.ui.graphics.clone(),
            buttons: cfg.ui.buttons.clone(),
            show_album: cfg.ui.show_album,
            show_equalizer: cfg.ui.show_equalizer,
            show_playlist: cfg.ui.show_playlist,
            show_scrobbler: cfg.ui.show_scrobbler,
            scrobble: cfg.scrobble,
            discord_presence: cfg.discord.enabled,
            vis_mode: cfg.vis.mode.clone(),
            bar_width: cfg.vis.bar_width,
            bar_gap: cfg.vis.bar_gap,
            animations: cfg.fx.active(),
            fetch_art: cfg.art.fetch,
            group_by: cfg.playlist.group_by.clone(),
            group_desc: cfg.playlist.group_desc,
            shuffle: cfg.playlist.shuffle,
            repeat: cfg.playlist.repeat.clone(),
            crossfade: cfg.playlist.crossfade,
            journey_preset: cfg.journey.preset.clone(),
            journey_intensity: cfg.journey.intensity,
            journey_artist_gap: cfg.journey.artist_gap,
            journey_artist_variety: cfg.journey.artist_variety,
            journey_min_match: cfg.journey.min_match,
            journey_seed: cfg.journey.seed,
            eq_enabled: cfg.eq.enabled,
            eq_preset: cfg.eq.preset.clone(),
            eq_preamp: cfg.eq.preamp,
            eq_gains: cfg.eq.band_gains(),
        }
    }
}

/// What a held left button is adjusting.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Drag {
    Seek,
    Volume,
}

/// Where along a bar a click at `x` falls, 0 to 1.
///
/// The left edge is the start of the track, so this reads the cell's leading
/// edge -- seeking to a click should land where the pointer is, not half a cell
/// past it.
fn bar_fraction(bar: Rect, x: u16) -> f64 {
    if bar.width == 0 {
        return 0.0;
    }
    (x.saturating_sub(bar.x) as f64 / bar.width as f64).clamp(0.0, 1.0)
}

/// The level a click at `x` sets on a slider.
///
/// Unlike a seek bar this reads the cell's *trailing* edge, because a slider
/// cell is either lit or not: clicking the last cell has to mean full, and
/// clicking the first has to mean one step rather than zero.
/// What the mouse moves the volume by.
///
/// One cell of the ten-cell slider. The pointer and the bar step together, so
/// every position the mouse can ask for is one the bar can draw and every
/// drag position draws something new.
const VOLUME_STEP: f32 = 0.10;

/// What the keyboard moves it by.
///
/// A tenth of the mouse's step, for the levels between the ones the bar can
/// draw. Those move the readout and not the rectangles, which is the right
/// way round: the number is exact and the bar is a gauge.
const KEY_VOLUME_STEP: f32 = 0.01;

/// How much one press moves an equalizer band, in dB.
///
/// One, with shift for ten, the same fine/coarse pair the rest of the
/// keyboard uses. The range is +/-12 dB, so ten is "most of the way" and one
/// is the smallest step the readout can show.
const EQ_STEP_DB: f32 = 1.0;

/// What a focused panel is called, for the status line.
fn focus_name(f: Focus) -> &'static str {
    match f {
        Focus::Player => "player",
        Focus::Album => "album",
        Focus::Equalizer => "equalizer",
        Focus::History => "activity",
        Focus::Playlist => "playlist",
    }
}

/// Round `v` to the nearest multiple of `step`.
///
/// For the pointer, which names an absolute position: the nearest level it
/// could have meant.
fn snap(v: f32, step: f32) -> f32 {
    if step <= 0.0 {
        return v.clamp(0.0, 1.0);
    }
    ((v / step).round() * step).clamp(0.0, 1.0)
}

/// Move `v` to the next multiple of `delta` in that direction.
///
/// For a key or a wheel, which name a direction rather than a place. Not
/// `snap(v + delta)`: from 37% that would round 32% down to 30%, a seven
/// point drop for one press. Stepping to the next position on the grid gives
/// 35%, and from a value already on the grid it moves a whole step rather
/// than standing still.
fn step_toward(v: f32, delta: f32) -> f32 {
    let step = delta.abs();
    if step <= 0.0 {
        return v.clamp(0.0, 1.0);
    }
    // The nudge keeps a value already on the grid from rounding to itself.
    let n = v / step;
    let next = if delta > 0.0 {
        (n + 1e-4).floor() + 1.0
    } else {
        (n - 1e-4).ceil() - 1.0
    };
    (next * step).clamp(0.0, 1.0)
}

fn slider_fraction(v: Rect, x: u16) -> f32 {
    if v.width == 0 {
        return 0.0;
    }
    ((x.saturating_sub(v.x) + 1) as f32 / v.width as f32).clamp(0.0, 1.0)
}

/// How a switch reads in a settings list.
fn on_off(v: bool) -> &'static str {
    if v {
        "on"
    } else {
        "off"
    }
}

fn shifted_history_offset(at: usize, delta: i32, len: usize) -> usize {
    let last = len.saturating_sub(crate::ui::panels::history::VISIBLE_ROWS) as i64;
    (at as i64 + delta as i64).clamp(0, last) as usize
}

/// What the queue is called before any playlist is loaded into it.
const DEFAULT_QUEUE_NAME: &str = "queue";

/// Which playlist file a session should be resumed from.
///
/// The stored path wins. Falling back to the name matters for sessions written
/// before the picker recorded a path, and for a playlist directory that has
/// moved: without it, resuming drops you into whatever the queue happened to
/// be built from, which is the entire library.
fn resume_playlist_path(session: &Session, known: &[PlaylistEntry]) -> Option<PathBuf> {
    if let Some(p) = session.playlist.as_ref().filter(|p| p.is_file()) {
        return Some(p.clone());
    }
    if session.playlist_name.is_empty() {
        return None;
    }
    known
        .iter()
        .find(|e| e.name == session.playlist_name)
        .map(|e| e.path.clone())
}

/// Stable fingerprint of the queue a compact journey permutation describes.
fn journey_source_hash(items: &[QueueItem]) -> u64 {
    let mut hash = 0xcbf29ce484222325u64;
    for item in items {
        for byte in item.uri.to_string().bytes().chain(std::iter::once(0)) {
            hash ^= u64::from(byte);
            hash = hash.wrapping_mul(0x100000001b3);
        }
    }
    hash
}

/// Find a queue item in the canonical library pool, retaining an exact active
/// URI when the browser deliberately hides that alternate representation.
fn include_gravity_track(items: &mut Vec<QueueItem>, source: &QueueItem) -> usize {
    if let Some(index) = items.iter().position(|item| item.uri == source.uri) {
        index
    } else {
        items.push(source.clone());
        items.len() - 1
    }
}

fn restored_journey_order(
    items: &[QueueItem],
    saved: &[usize],
    source_hash: u64,
) -> Option<Vec<usize>> {
    if saved.is_empty()
        || journey_source_hash(items) != source_hash
        || !crate::playlist::group::is_permutation(saved, items.len())
    {
        return None;
    }
    Some(saved.to_vec())
}

/// What separates the status bar's state indicators.
const SEPARATOR: &str = "  \u{b7}  ";

/// The always-on state indicators, in the order they are drawn.
///
/// Each carries the key that changes it, so the bar doubles as a reminder, and
/// a flag saying whether it is lit -- which is per-segment because "shuffle is
/// on" and "repeat is on" are different facts.
fn status_indicators(
    vis: VisMode,
    shuffled: bool,
    repeat: crate::playlist::queue::RepeatMode,
    crossfade: bool,
) -> Vec<(String, bool)> {
    use crate::playlist::queue::RepeatMode;
    vec![
        (
            format!("w {}", vis.name().to_uppercase()),
            vis != VisMode::Off,
        ),
        (
            format!("s SHUF{}", if shuffled { " ON" } else { "" }),
            shuffled,
        ),
        (
            format!(
                "r {}",
                match repeat {
                    RepeatMode::Off => "REP",
                    RepeatMode::All => "REP ALL",
                    RepeatMode::One => "REP ONE",
                }
            ),
            repeat != RepeatMode::Off,
        ),
        ("x FADE".into(), crossfade),
    ]
}

/// Total width of the indicators, separators included.
fn indicator_width(segments: &[(String, bool)]) -> u16 {
    let labels: usize = segments.iter().map(|(l, _)| l.chars().count()).sum();
    let gaps = segments.len().saturating_sub(1) * SEPARATOR.chars().count();
    (labels + gaps) as u16
}

fn draw_status_bar(
    area: Rect,
    buf: &mut starcore::ratatui::buffer::Buffer,
    theme: &Theme,
    segments: &[(String, bool)],
    selecting_theme: bool,
) {
    use unicode_width::UnicodeWidthStr;

    if area.width == 0 || area.height == 0 {
        return;
    }
    let bg = rgb(theme.status_bg);
    for x in 0..area.width {
        buf[(area.x + x, area.y)]
            .set_char(' ')
            .set_style(Style::default().bg(bg));
    }

    if area.width < 1 + "? help".len() as u16 + 3 {
        return;
    }

    let help = "? help";
    buf.set_string(
        area.x + 1,
        area.y,
        help,
        Style::default().fg(rgb(theme.accent)).bg(bg),
    );

    let mut left_end = area.x + 1 + help.len() as u16;
    if selecting_theme {
        let theme_x = left_end + 3;
        let available = area.right().saturating_sub(theme_x + 1) as usize;
        let theme_label = player::truncate(&format!("theme: {}", theme.name), available);
        left_end = theme_x + UnicodeWidthStr::width(theme_label.as_str()) as u16;
        buf.set_string(
            theme_x,
            area.y,
            &theme_label,
            Style::default().fg(rgb(theme.status_fg)).bg(bg),
        );
    }

    let ind_w = indicator_width(segments);
    if left_end + 2 + ind_w < area.right() {
        let on = rgb(theme.transport_toggle_on_fg);
        let off = rgb(theme.transport_toggle_off_fg);
        let dim = rgb(theme.dim);

        // Drawn segment by segment so each one is lit by its own state.
        let mut x = area.right() - ind_w - 1;
        for (i, (label, lit)) in segments.iter().enumerate() {
            if i > 0 {
                buf.set_string(x, area.y, SEPARATOR, Style::default().fg(dim).bg(bg));
                x += SEPARATOR.chars().count() as u16;
            }
            buf.set_string(
                x,
                area.y,
                label,
                Style::default().fg(if *lit { on } else { off }).bg(bg),
            );
            x += label.chars().count() as u16;
        }
    }
}

/// The marquee line: `Artist — Title (Album)`.
///
/// `None` when there is no title to build around, so the caller can fall back
/// to the URI. The album is parenthesised and dropped entirely when unknown,
/// rather than leaving empty brackets on files with no album tag.
fn track_line(artist: Option<&str>, title: Option<&str>, album: Option<&str>) -> Option<String> {
    let title = title.map(str::trim).filter(|t| !t.is_empty())?;
    let mut line = match artist.map(str::trim).filter(|a| !a.is_empty()) {
        Some(a) => format!("{a} — {title}"),
        None => title.to_string(),
    };
    if let Some(al) = album.map(str::trim).filter(|a| !a.is_empty()) {
        line.push_str(&format!(" ({al})"));
    }
    Some(line)
}

/// Runtime switches whose similarly named panels are only views of them.
///
/// Keeping these reads here makes the independence executable: neither may
/// ever be derived from `ui.show_*`, which says only how the window is laid
/// out.
fn network_scrobblers(cfg: &crate::config::Config) -> crate::config::Scrobble {
    cfg.scrobble
}

fn equalizer_enabled(cfg: &crate::config::Config) -> bool {
    cfg.eq.enabled
}

/// A codec name fit to show a person.
///
/// The decoders report the registry's own short name -- symphonia's
/// `pcm_s16le`, libav's `wmav2` and `dsd_lsbf_planar` -- which is precise but
/// not what anyone calls the format. Anything unrecognised is passed through
/// uppercased rather than hidden, so a format we have not listed still shows.
fn codec_label(codec: &str) -> String {
    let c = codec.to_ascii_lowercase();
    let named = match c.as_str() {
        "mp3" | "mp2" | "mp1" => "MP3",
        "flac" => "FLAC",
        "vorbis" => "Vorbis",
        "opus" => "Opus",
        "aac" | "aac_latm" => "AAC",
        "alac" => "ALAC",
        "ape" | "monkeys_audio" => "APE",
        "wavpack" => "WavPack",
        "musepack" | "musepack7" | "musepack8" | "mpc7" | "mpc8" => "Musepack",
        "tta" => "TTA",
        "tak" => "TAK",
        "shorten" => "Shorten",
        "ac3" | "eac3" => "AC-3",
        "dts" => "DTS",
        _ => {
            if c.starts_with("pcm_") {
                "PCM"
            } else if c.starts_with("dsd") {
                "DSD"
            } else if c.starts_with("wmav") || c == "wmalossless" || c == "wmapro" {
                "WMA"
            } else {
                return codec.to_ascii_uppercase();
            }
        }
    };
    named.to_string()
}

/// Shared CORE command guide; AMP supplies its shortcut and feature catalogue.
fn draw_help_overlay(
    t: &Theme,
    guide: &starcore::help::Guide,
    area: Rect,
    buf: &mut starcore::ratatui::buffer::Buffer,
) {
    guide.render_cell(area, buf, t);
}

#[cfg(test)]
mod connection_tests;

#[cfg(test)]
mod tests {
    use super::{
        bar_fraction, clamp_padding, codec_label, draw_status_bar, equalizer_enabled, g_prefix,
        hit, indicator_width, network_scrobblers, shifted_history_offset, slider_fraction, snap,
        status_indicators, step_toward, track_line, PrefixKey, KEY_VOLUME_STEP, MIN_HEIGHT,
        MIN_WIDTH, VOLUME_STEP,
    };
    use super::{
        journey_source_hash, restored_journey_order, resume_playlist_path, App, PlaylistAddState,
        PlaylistAddStep, PlaylistEntry,
    };
    use crate::playlist::queue::RepeatMode;
    use crate::vis::mode::VisMode;
    use starcore::ratatui::layout::Rect;
    use std::path::PathBuf;

    #[test]
    fn responsive_cell_panes_restore_user_choices_and_never_focus_hidden_content() {
        use super::{cell_panes, Focus};
        use starcore::panes::{Focus as PaneFocus, Reason};
        for mask in 0..16 {
            let open = |bit| mask & (1 << bit) != 0;
            for height in MIN_HEIGHT..80 {
                let area = Rect::new(2, 3, 80, height - 1);
                let layout = cell_panes(area, open(0), open(1), open(2), open(3));
                assert!(layout.fits);
                assert!(layout.rect_of(Focus::Player).unwrap().height >= MIN_HEIGHT - 1);
                for (i, pane) in layout.panes.iter().enumerate() {
                    if let Some(rect) = pane.area {
                        assert!(rect.bottom() <= area.bottom());
                        assert_eq!(layout.hit(rect.x, rect.y), Some(pane.id));
                        assert!(layout.panes[i + 1..]
                            .iter()
                            .all(|p| !p.area.is_some_and(|r| r.intersects(rect))));
                    }
                }
            }
        }
        let small = cell_panes(Rect::new(0, 0, 80, MIN_HEIGHT - 1), true, true, true, true);
        let wide = cell_panes(Rect::new(0, 0, 80, 100), true, true, true, true);
        assert_eq!(
            small.pane(Focus::Equalizer).unwrap().state.reason,
            Reason::InsufficientSpace
        );
        let mut focus = PaneFocus::new(Some(Focus::Equalizer));
        assert_eq!(focus.reconcile(&small), Some(Focus::Player));
        assert_eq!(focus.reconcile(&wide), Some(Focus::Equalizer));
        assert!(wide.panes.iter().all(|p| p.area.is_some()));
        let hidden = cell_panes(Rect::new(0, 0, 80, 100), false, true, true, true);
        assert_eq!(
            hidden.pane(Focus::Album).unwrap().state.reason,
            Reason::User
        );
    }

    /// Pin the shared guide's cell fallback at wide, compact and scrolled sizes.
    /// Regenerate after intentional layout or catalogue changes with
    /// STARAMP_UPDATE_GOLDEN=1. Disposable checks may set
    /// STARAMP_HELP_GOLDEN_OUTPUT to the source checkout's snapshot path.
    #[test]
    fn the_help_overlay_is_drawn_as_recorded() {
        use starcore::ratatui::buffer::Buffer;

        let theme = crate::theme::builtin::load("cosmic").unwrap();
        let mut out = String::new();
        for (w, h, scroll) in [
            (100u16, 44u16, 0u16),
            (100, 44, 7),
            (70, 20, 0),
            (100, 44, 999),
        ] {
            let area = Rect::new(0, 0, w, h);
            let mut buf = Buffer::empty(area);
            let mut guide = super::help::guide();
            guide.navigate(isize::try_from(scroll).unwrap_or(0));
            super::draw_help_overlay(&theme, &guide, area, &mut buf);
            out.push_str(&format!("== {w}x{h} scroll {scroll}\n"));
            out.push_str(&dump(&buf));
        }

        let path =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("testdata/help-overlay.txt");
        if std::env::var_os("STARAMP_UPDATE_GOLDEN").is_some_and(|v| !v.is_empty()) {
            let output = std::env::var_os("STARAMP_HELP_GOLDEN_OUTPUT")
                .map(std::path::PathBuf::from)
                .unwrap_or(path);
            std::fs::write(&output, &out).expect("writing the recorded overlay");
            return;
        }
        let want = std::fs::read_to_string(&path).unwrap_or_else(|e| {
            panic!(
                "{}: {e} -- regenerate with STARAMP_UPDATE_GOLDEN=1",
                path.display()
            )
        });
        if out != want {
            match out
                .lines()
                .zip(want.lines())
                .enumerate()
                .find(|(_, (g, w))| g != w)
            {
                Some((n, (g, w))) => panic!("line {n} of the overlay reads\n{g}\nrecorded as\n{w}"),
                None => panic!(
                    "the overlay is {} lines, {} were recorded",
                    out.lines().count(),
                    want.lines().count()
                ),
            }
        }
    }

    /// A buffer as text, then the same grid as style letters with a legend.
    ///
    /// Two grids rather than one cell per line: eighty by forty-four is three
    /// thousand cells, and a diff nobody can read is a test nobody trusts.
    fn dump(buf: &starcore::ratatui::buffer::Buffer) -> String {
        let area = *buf.area();
        let mut styles: Vec<starcore::ratatui::style::Style> = Vec::new();
        let mut out = String::new();
        let mut letters = String::new();
        for y in area.y..area.y + area.height {
            for x in area.x..area.x + area.width {
                let cell = &buf[(x, y)];
                out.push_str(cell.symbol());
                let style = cell.style();
                let i = match styles.iter().position(|s| *s == style) {
                    Some(i) => i,
                    None => {
                        styles.push(style);
                        styles.len() - 1
                    }
                };
                letters.push(char::from(b'a' + (i % 26) as u8));
            }
            out.push('\n');
            letters.push('\n');
        }
        out.push_str(&letters);
        for (i, style) in styles.iter().enumerate() {
            out.push_str(&format!(
                "{} fg {:?} bg {:?} mods {:?}\n",
                char::from(b'a' + (i % 26) as u8),
                style.fg,
                style.bg,
                style.add_modifier
            ));
        }
        out
    }

    fn a_session(playlist: Option<&str>, name: &str) -> crate::session::Session {
        crate::session::Session {
            playlist: playlist.map(PathBuf::from),
            playlist_name: name.into(),
            index: 0,
            total: 1,
            position: 10.0,
            duration: 100.0,
            artist: String::new(),
            title: String::new(),
            uri: String::new(),
            shuffle: false,
            repeat: "Off".into(),
            volume: 1.0,
            cursor: 0,
            filter: String::new(),
            view_only: false,
            folded: Vec::new(),
            album_order: Vec::new(),
            journey_order: Vec::new(),
            journey_source_hash: 0,
            journey_preset: String::new(),
            journey_tracks: Vec::new(),
            saved_at: 0,
        }
    }

    #[test]
    fn a_local_filter_cannot_publish_a_cursor_jump_over_a_cue_track() {
        use super::keep_cursor_visible_locally;
        use crate::playlist::queue::QueueItem;
        use crate::playlist::uri::TrackUri;
        use crate::ui::panels::playlist::Rows;

        let cue = QueueItem::new(TrackUri::parse("Artist/Album/rip.cue/track0010"));
        let plain = QueueItem::new(TrackUri::parse("Artist/Other/01.flac"));
        let items = [cue, plain];
        let rows = Rows::flat(items.len()).matching(&[false, true]);
        let mut cursor = 0;
        let mut last_view = crate::view::View {
            cursor: items[0].uri.to_string(),
            ..Default::default()
        };
        let shared = crate::view::shared();
        crate::view::publish(&shared, &last_view);

        keep_cursor_visible_locally(&rows, &items, &mut cursor, &mut last_view);

        assert_eq!(cursor, 1);
        assert_eq!(last_view.cursor, items[1].uri.to_string());
        let local_view = crate::view::View {
            cursor: items[cursor].uri.to_string(),
            ..Default::default()
        };
        assert!(!local_view.differs(&last_view));
        assert_eq!(shared.lock().unwrap().cursor, items[0].uri.to_string());
    }

    #[test]
    fn only_two_plain_g_keys_go_to_the_first_visible_track() {
        use starcore::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

        let mut pending = false;
        let g = KeyEvent::new(KeyCode::Char('g'), KeyModifiers::NONE);
        assert_eq!(g_prefix(&mut pending, g), PrefixKey::Waiting);
        assert!(pending);
        assert_eq!(
            g_prefix(&mut pending, g),
            PrefixKey::Action(crate::ui::keymap::Action::Home)
        );
        assert!(!pending);

        assert_eq!(g_prefix(&mut pending, g), PrefixKey::Waiting);
        let j = KeyEvent::new(KeyCode::Char('j'), KeyModifiers::NONE);
        assert_eq!(g_prefix(&mut pending, j), PrefixKey::None);
        assert!(!pending, "another command must cancel a lone prefix");
    }

    fn an_entry(name: &str, path: &str) -> PlaylistEntry {
        PlaylistEntry {
            name: name.into(),
            path: PathBuf::from(path),
            tracks: 1,
            missing: 0,
        }
    }

    #[test]
    fn hidden_panels_do_not_disable_audio_services() {
        let mut cfg = crate::config::Config::default();
        cfg.ui.show_scrobbler = false;
        cfg.scrobble.lastfm = true;
        cfg.scrobble.listenbrainz = true;
        cfg.scrobble.starlisten = true;
        cfg.ui.show_equalizer = false;
        cfg.eq.enabled = true;

        assert!(crate::activity::Provider::ALL
            .into_iter()
            .all(|p| network_scrobblers(&cfg).enabled(p)));
        assert!(equalizer_enabled(&cfg));

        // Showing either panel changes presentation only.
        cfg.ui.show_scrobbler = true;
        cfg.ui.show_equalizer = true;
        assert!(crate::activity::Provider::ALL
            .into_iter()
            .all(|p| network_scrobblers(&cfg).enabled(p)));
        assert!(equalizer_enabled(&cfg));
    }

    #[test]
    fn history_scrolling_stops_at_both_ends() {
        assert_eq!(shifted_history_offset(0, -1, 20), 0);
        assert_eq!(shifted_history_offset(0, 1, 20), 1);
        assert_eq!(shifted_history_offset(1, 10, 20), 11);
        assert_eq!(shifted_history_offset(14, 10, 20), 15);
        assert_eq!(shifted_history_offset(3, 1, 5), 0);
    }

    #[test]
    fn a_session_without_a_path_is_recovered_by_name() {
        // What the picker used to write: a name and no path. Resuming that
        // dropped the user into the whole library instead of their playlist.
        let known = vec![
            an_entry("Angra", "/pl/angra.m3u"),
            an_entry("At Vance", "/pl/at-vance.m3u"),
        ];
        assert_eq!(
            resume_playlist_path(&a_session(None, "At Vance"), &known),
            Some(PathBuf::from("/pl/at-vance.m3u"))
        );
    }

    #[test]
    fn an_unknown_playlist_resolves_to_nothing_rather_than_a_guess() {
        let known = vec![an_entry("Angra", "/pl/angra.m3u")];
        assert_eq!(resume_playlist_path(&a_session(None, "Gone"), &known), None);
        assert_eq!(resume_playlist_path(&a_session(None, ""), &known), None);
        assert_eq!(resume_playlist_path(&a_session(None, "Angra"), &[]), None);
    }

    #[test]
    fn a_missing_stored_path_still_falls_back_to_the_name() {
        // The playlist directory moved: the recorded path no longer exists,
        // but the name still identifies it.
        let known = vec![an_entry("At Vance", "/pl/at-vance.m3u")];
        let s = a_session(Some("/old/place/at-vance.m3u"), "At Vance");
        assert_eq!(
            resume_playlist_path(&s, &known),
            Some(PathBuf::from("/pl/at-vance.m3u"))
        );
    }

    #[test]
    fn a_saved_journey_restores_its_exact_permutation() {
        use crate::playlist::queue::QueueItem;
        use crate::playlist::uri::TrackUri;

        let item = |uri: &str| QueueItem::new(TrackUri::parse(uri));
        let items = vec![item("a.flac"), item("same.flac"), item("same.flac")];
        let hash = journey_source_hash(&items);
        assert_eq!(
            restored_journey_order(&items, &[1, 0, 2], hash),
            Some(vec![1, 0, 2])
        );
    }

    #[test]
    fn an_edited_playlist_rejects_a_stale_journey_order() {
        use crate::playlist::queue::QueueItem;
        use crate::playlist::uri::TrackUri;

        let items = vec![QueueItem::new(TrackUri::parse("a.flac"))];
        assert_eq!(restored_journey_order(&items, &[0], 123), None);
    }

    #[test]
    fn the_status_bar_always_names_the_visualizer() {
        // The reason this exists: the mode used to be visible only in a note
        // that expired after three seconds.
        for m in VisMode::all() {
            let segs = status_indicators(*m, false, RepeatMode::Off, false);
            let vis = &segs[0].0;
            assert!(
                vis.to_lowercase().contains(m.name()),
                "{} is not named in {vis:?}",
                m.name()
            );
            assert!(vis.starts_with("w "), "the key that cycles it is missing");
        }
    }

    #[test]
    fn footer_names_the_theme_only_while_selecting_it() {
        use starcore::ratatui::buffer::Buffer;

        let segments = status_indicators(VisMode::Dots, false, RepeatMode::Off, false);
        for id in ["kanagawa", "cosmic"] {
            let theme = crate::theme::builtin::load(id).unwrap();
            for width in [40, 100] {
                let area = Rect::new(0, 0, width, 1);
                let mut buf = Buffer::empty(area);
                draw_status_bar(area, &mut buf, &theme, &segments, false);
                let row: String = (0..width).map(|x| buf[(x, 0)].symbol()).collect();
                assert!(!row.contains("theme:"), "{row}");

                draw_status_bar(area, &mut buf, &theme, &segments, true);
                let row: String = (0..width).map(|x| buf[(x, 0)].symbol()).collect();
                assert!(row.contains(&format!("theme: {}", theme.name)), "{row}");
                if width == 100 {
                    assert!(row.contains("w DOTS"), "{row}");
                }
            }
        }
    }

    #[test]
    fn an_indicator_is_lit_by_its_own_state_only() {
        // Shuffle used to light up whenever repeat was on, which said
        // something untrue about shuffle.
        let segs = status_indicators(VisMode::Leds, false, RepeatMode::All, false);
        assert!(!segs[1].1, "shuffle is lit while off");
        assert!(segs[2].1, "repeat is not lit while on");

        let segs = status_indicators(VisMode::Off, true, RepeatMode::Off, false);
        assert!(!segs[0].1, "the visualizer is lit while off");
        assert!(segs[1].1, "shuffle is not lit while on");
        assert!(!segs[2].1, "repeat is lit while off");
    }

    #[test]
    fn the_reported_width_matches_what_is_drawn() {
        // The left-hand text is truncated to whatever this leaves, so an
        // undercount would let the two overlap.
        let segs = status_indicators(VisMode::Dots, true, RepeatMode::One, false);
        let drawn: usize = segs.iter().map(|(l, _)| l.chars().count()).sum::<usize>()
            + (segs.len() - 1) * super::SEPARATOR.chars().count();
        assert_eq!(indicator_width(&segs) as usize, drawn);
    }

    #[test]
    fn hit_testing_excludes_the_far_edges() {
        let r = Rect::new(10, 5, 4, 2);
        assert!(hit(r, 10, 5));
        assert!(hit(r, 13, 6));
        assert!(!hit(r, 14, 5), "one past the right edge is outside");
        assert!(!hit(r, 10, 7), "one past the bottom is outside");
        assert!(!hit(r, 9, 5));
        assert!(!hit(r, 10, 4));
        assert!(
            !hit(Rect::new(10, 5, 0, 1), 10, 5),
            "an empty rect hits nothing"
        );
    }

    #[test]
    fn a_click_on_the_seek_bar_lands_where_the_pointer_is() {
        let bar = Rect::new(8, 4, 20, 1);
        assert_eq!(bar_fraction(bar, 8), 0.0, "the left edge is the start");
        assert_eq!(bar_fraction(bar, 18), 0.5);
        assert!(bar_fraction(bar, 27) < 1.0, "the last cell is not the end");
        // Out of range in either direction is clamped rather than wrapping.
        assert_eq!(bar_fraction(bar, 0), 0.0);
        assert_eq!(bar_fraction(bar, 500), 1.0);
    }

    #[test]
    fn the_mouse_moves_the_volume_in_tenths() {
        // One cell a step, so a drag across the ten-cell slider offers
        // exactly the eleven levels it can draw and no others.
        for step in 0..=10 {
            let want = step as f32 * VOLUME_STEP;
            assert!(
                (snap(want, VOLUME_STEP) - want).abs() < 1e-6,
                "{want} is not on the grid it came from"
            );
        }
        // Anything between two steps goes to the nearer one.
        assert!((snap(0.34, VOLUME_STEP) - 0.30).abs() < 1e-6);
        assert!((snap(0.36, VOLUME_STEP) - 0.40).abs() < 1e-6);
    }

    /// The pointer and the bar step together, by construction.
    #[test]
    fn a_mouse_step_is_exactly_one_cell() {
        use crate::ui::panels::player::VOLUME_SLIDER;
        assert!(
            (VOLUME_STEP * VOLUME_SLIDER as f32 - 1.0).abs() < 1e-6,
            "the pointer and the slider disagree about how many steps there are"
        );
    }

    #[test]
    fn the_keyboard_is_ten_times_finer_than_the_mouse() {
        // The point of having two: a key reaches the levels between the ones
        // the bar can draw, and the readout shows them.
        const { assert!(KEY_VOLUME_STEP < VOLUME_STEP) };
        assert!((VOLUME_STEP / KEY_VOLUME_STEP - 10.0).abs() < 1e-6);
        assert!((snap(0.37, KEY_VOLUME_STEP) - 0.37).abs() < 1e-6);
    }

    #[test]
    fn a_coarse_step_lands_on_its_own_grid() {
        // A volume left at 37% by the keyboard and then nudged by the wheel
        // goes to the next multiple of ten, either way. `snap(v + delta)`
        // would send it up to 50% instead, skipping a whole cell, because
        // 47% rounds up.
        assert!((step_toward(0.37, VOLUME_STEP) - 0.40).abs() < 1e-6);
        assert!((step_toward(0.37, -VOLUME_STEP) - 0.30).abs() < 1e-6);
    }

    #[test]
    fn a_step_from_the_grid_moves_a_whole_step() {
        // The failure mode of rounding toward the nearest: at 40% exactly, a
        // press would round back to 40% and the control would appear stuck.
        assert!((step_toward(0.40, VOLUME_STEP) - 0.50).abs() < 1e-6);
        assert!((step_toward(0.40, -VOLUME_STEP) - 0.30).abs() < 1e-6);
        assert!((step_toward(0.37, KEY_VOLUME_STEP) - 0.38).abs() < 1e-6);
    }

    #[test]
    fn stepping_stops_at_the_ends() {
        assert_eq!(step_toward(1.0, VOLUME_STEP), 1.0);
        assert_eq!(step_toward(0.0, -VOLUME_STEP), 0.0);
        assert_eq!(step_toward(0.42, 0.0), 0.42);
    }

    #[test]
    fn snapping_never_leaves_the_range() {
        assert_eq!(snap(1.04, VOLUME_STEP), 1.0);
        assert_eq!(snap(-0.2, VOLUME_STEP), 0.0);
        // A zero step is a caller's mistake, not a divide by zero.
        assert_eq!(snap(0.42, 0.0), 0.42);
    }

    #[test]
    fn a_click_on_the_last_volume_cell_means_full() {
        let v = Rect::new(60, 7, 8, 1);
        assert_eq!(slider_fraction(v, 67), 1.0);
        assert_eq!(slider_fraction(v, 63), 0.5);
        assert!(
            slider_fraction(v, 60) > 0.0,
            "the first cell is one step, not silence"
        );
        assert_eq!(slider_fraction(v, 200), 1.0);
    }

    #[test]
    fn the_track_line_puts_the_album_in_parentheses() {
        assert_eq!(
            track_line(Some("Angra"), Some("Nova Era"), Some("Rebirth")),
            Some("Angra — Nova Era (Rebirth)".into())
        );
    }

    #[test]
    fn a_missing_album_leaves_no_empty_brackets() {
        assert_eq!(
            track_line(Some("Angra"), Some("Nova Era"), None),
            Some("Angra — Nova Era".into())
        );
        assert_eq!(
            track_line(Some("Angra"), Some("Nova Era"), Some("   ")),
            Some("Angra — Nova Era".into())
        );
    }

    #[test]
    fn an_untagged_track_falls_back_rather_than_showing_a_stub() {
        assert_eq!(track_line(None, None, Some("Rebirth")), None);
        assert_eq!(track_line(Some("Angra"), None, None), None);
        assert_eq!(
            track_line(None, Some("Nova Era"), Some("Rebirth")),
            Some("Nova Era (Rebirth)".into())
        );
    }

    #[test]
    fn codec_names_are_shown_the_way_people_write_them() {
        assert_eq!(codec_label("flac"), "FLAC");
        assert_eq!(codec_label("mp3"), "MP3");
        assert_eq!(codec_label("vorbis"), "Vorbis");
        assert_eq!(codec_label("alac"), "ALAC");
        assert_eq!(codec_label("monkeys_audio"), "APE");
        assert_eq!(codec_label("wavpack"), "WavPack");
        assert_eq!(codec_label("musepack8"), "Musepack");
    }

    #[test]
    fn registry_names_collapse_to_the_family() {
        // The exact PCM layout and DSD packing are not what a listener wants
        // on the status line.
        assert_eq!(codec_label("pcm_s16le"), "PCM");
        assert_eq!(codec_label("pcm_f32be"), "PCM");
        assert_eq!(codec_label("dsd_lsbf_planar"), "DSD");
        assert_eq!(codec_label("wmav2"), "WMA");
    }

    #[test]
    fn an_unlisted_codec_is_shown_rather_than_dropped() {
        assert_eq!(codec_label("someformat"), "SOMEFORMAT");
        assert_eq!(codec_label(""), "");
    }

    #[test]
    fn padding_is_applied_when_there_is_room() {
        assert_eq!(clamp_padding(1, 100, MIN_WIDTH), 1);
        assert_eq!(clamp_padding(4, 100, MIN_WIDTH), 4);
        assert_eq!(clamp_padding(0, 100, MIN_WIDTH), 0);
    }

    #[test]
    fn padding_gives_way_rather_than_squeezing_the_layout_out() {
        // At exactly the minimum width there is no room to spare.
        assert_eq!(clamp_padding(4, MIN_WIDTH, MIN_WIDTH), 0);
        // Four spare columns is two per side.
        assert_eq!(clamp_padding(4, MIN_WIDTH + 4, MIN_WIDTH), 2);
    }

    #[test]
    fn padding_never_underflows_on_a_tiny_terminal() {
        assert_eq!(clamp_padding(8, 10, MIN_WIDTH), 0);
        assert_eq!(clamp_padding(8, 0, MIN_HEIGHT), 0);
    }

    #[test]
    fn matching_destinations_are_starred_and_name_the_format() {
        let source = crate::playlist::queue::QueueItem::new(crate::playlist::uri::TrackUri::parse(
            "new.flac",
        ));
        let state = PlaylistAddState {
            source,
            view_index: 0,
            step: PlaylistAddStep::Destinations(vec![crate::playlist::add::Destination {
                name: "epic".into(),
                path: PathBuf::from("epic.m3u"),
                tracks: 10,
                matches: vec![crate::playlist::add::TrackMatch {
                    index: 4,
                    kind: crate::playlist::add::MatchKind::Similar,
                    uri: "old.mp3".into(),
                    title: "Song".into(),
                    artist: "Artist".into(),
                    codec: "mp3".into(),
                }],
            }]),
            cursor: 0,
            scroll: 0,
        };
        let (_, _, rows) = App::playlist_add_rows(&state);
        assert_eq!(rows[0].label, "★ epic");
        assert_eq!(rows[0].value, "similar · MP3");
    }

    #[test]
    fn track_menu_offers_playlist_and_journey_actions() {
        let state = PlaylistAddState {
            source: crate::playlist::queue::QueueItem::new(crate::playlist::uri::TrackUri::parse(
                "song.flac",
            )),
            view_index: 7,
            step: PlaylistAddStep::Menu,
            cursor: 0,
            scroll: 0,
        };
        let (_, _, rows) = App::playlist_add_rows(&state);
        assert_eq!(App::playlist_add_len(&state), 6);
        assert_eq!(rows[0].label, "add to playlist…");
        assert_eq!(rows[1].label, "remove from current playlist");
        assert_eq!(rows[2].label, "create Gravity list from this");
        assert_eq!(rows[3].label, "create playlist for this artist");
        assert_eq!(rows[4].label, "create library timeline…");
        assert_eq!(rows[5].label, "why is this track here?");
    }

    #[test]
    fn import_artist_choices_lead_with_the_useful_directory_name() {
        let mut source = crate::playlist::queue::QueueItem::new(
            crate::playlist::uri::TrackUri::parse("song.flac"),
        );
        source.artist = Some("Dünedain".into());
        let state = PlaylistAddState {
            source,
            view_index: 0,
            step: PlaylistAddStep::ImportArtist(vec![PathBuf::from(
                "/a/very/long/library/path/Terra Atlantica - Oceans",
            )]),
            cursor: 0,
            scroll: 0,
        };
        let (_, _, rows) = App::playlist_add_rows(&state);
        assert_eq!(rows[0].label, "use Terra Atlantica - Oceans");
        assert_eq!(rows[1].label, "create Dünedain");
    }

    #[test]
    fn import_artist_does_not_offer_a_duplicate_normalized_directory() {
        let mut source = crate::playlist::queue::QueueItem::new(
            crate::playlist::uri::TrackUri::parse("song.flac"),
        );
        source.artist = Some("Düne Dain".into());
        let state = PlaylistAddState {
            source,
            view_index: 0,
            step: PlaylistAddStep::ImportArtist(vec![PathBuf::from("/music/DÜNE-DAIN")]),
            cursor: 0,
            scroll: 0,
        };
        let (_, _, rows) = App::playlist_add_rows(&state);
        assert_eq!(App::playlist_add_len(&state), 2);
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].label, "use DÜNE-DAIN");
        assert_eq!(rows[1].label, "type artist directory…");
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Focus {
    Player,
    Album,
    Equalizer,
    History,
    Playlist,
}

impl From<Focus> for keymap::Module {
    fn from(f: Focus) -> Self {
        match f {
            Focus::Player => keymap::Module::Player,
            Focus::Album => keymap::Module::Album,
            Focus::Equalizer => keymap::Module::Equalizer,
            Focus::History => keymap::Module::History,
            Focus::Playlist => keymap::Module::Playlist,
        }
    }
}

/// The equalizer's own state.
///
/// Its own struct because it is self-contained: five values that only the
/// equalizer panel and the gain publisher ever read, and nothing else in the
/// app needs to know they exist.
struct EqState {
    enabled: bool,
    profiles: Vec<crate::audio::dsp::apo::Profile>,
    profile: usize,
    saved_profiles: std::collections::BTreeMap<String, crate::audio::dsp::apo::Profile>,
    managed_names: std::collections::BTreeSet<String>,
    /// Which ordered processing stage the keyboard is on.
    stage: usize,
    scroll: usize,
    /// The chain as the audio path compiles it, for the response curve.
    ///
    /// Cached rather than built while drawing: compiling a profile allocates,
    /// and a `GraphicEQ` stage runs an FFT to make its impulse -- which at
    /// sixty frames a second would be a real cost for a picture that only
    /// changes when the profile does. Rebuilt in `apply_eq`, which is the one
    /// place a profile ever changes.
    compiled: crate::audio::dsp::eq::EqSettings,
    /// The rate `compiled` was built for, so a track that changes it is
    /// noticed rather than leaving the curve describing the old one.
    compiled_rate: u32,
}

impl EqState {
    fn from_config(cfg: &crate::config::Config) -> Self {
        let mut profiles = eq::PRESETS
            .iter()
            .map(|p| crate::audio::dsp::apo::Profile::legacy(p.name, 0.0, &p.gains))
            .collect::<Vec<_>>();
        let managed = crate::audio::dsp::apo::managed_profiles();
        let managed_names: std::collections::BTreeSet<_> =
            managed.iter().map(|p| p.name.to_lowercase()).collect();
        for profile in managed {
            if let Some(at) = profiles
                .iter()
                .position(|p| p.name.eq_ignore_ascii_case(&profile.name))
            {
                profiles[at] = profile;
            } else {
                profiles.push(profile);
            }
        }
        let mut profile = profiles
            .iter()
            .position(|p| p.name.eq_ignore_ascii_case(&cfg.eq.preset))
            .unwrap_or(0);
        // Old hand-adjusted ten-band settings are a real profile, even when
        // they happened to start from a named built-in preset.
        if profile < eq::PRESETS.len()
            && !managed_names.contains(&profiles[profile].name.to_lowercase())
            && (cfg.eq.preamp != 0.0 || cfg.eq.band_gains() != eq::PRESETS[profile].gains)
        {
            profiles.push(crate::audio::dsp::apo::Profile::legacy(
                "Legacy custom",
                cfg.eq.preamp,
                &cfg.eq.band_gains(),
            ));
            profile = profiles.len() - 1;
        }
        let enabled = equalizer_enabled(cfg);
        // A first rate to compile against. Corrected on the first frame that
        // knows the real one, which is what `compiled_rate` is for.
        let rate = 44_100;
        let compiled =
            crate::audio::dsp::eq::EqSettings::from_profile(enabled, &profiles[profile], rate);
        let saved_profiles = profiles
            .iter()
            .map(|p| (p.name.to_lowercase(), p.clone()))
            .collect();
        let mut state = Self {
            enabled,
            profiles,
            profile,
            saved_profiles,
            managed_names,
            stage: 0,
            scroll: 0,
            compiled,
            compiled_rate: rate,
        };
        state.restore_drafts();
        state.select_first_band();
        state.recompile(rate);
        state
    }

    /// Rebuild the cached chain the curve is drawn from.
    fn recompile(&mut self, rate: u32) {
        self.compiled = crate::audio::dsp::eq::EqSettings::from_profile(
            self.enabled,
            &self.profiles[self.profile],
            rate,
        );
        self.compiled_rate = rate;
    }

    fn active(&self) -> &crate::audio::dsp::apo::Profile {
        &self.profiles[self.profile]
    }
    fn active_mut(&mut self) -> &mut crate::audio::dsp::apo::Profile {
        &mut self.profiles[self.profile]
    }

    fn legacy_values(&self) -> (f32, [f32; 10]) {
        use crate::audio::dsp::apo::Filter;
        let mut preamp = 0.0;
        let mut gains = [0.0; 10];
        for stage in &self.active().stages {
            match &stage.filter {
                Filter::Preamp { gain_db } => preamp += *gain_db as f32,
                Filter::Biquad {
                    frequency, gain_db, ..
                } => {
                    if let Some(at) = eq::BANDS.iter().position(|f| f == frequency) {
                        gains[at] = *gain_db as f32;
                    }
                }
                _ => return (0.0, [0.0; 10]),
            }
        }
        (preamp, gains)
    }
}

/// The title animation, and what governs it.
///
/// Grouped because the whole feature is optional: with `active` false none of
/// the rest is read, and keeping them together says so.
struct Effects {
    /// The animation in flight, if there is one.
    running: Option<TextEffect>,
    /// The animating title, computed in the loop so drawing stays `&self`.
    title: String,
    kind: EffectKind,
    duration: f32,
    active: bool,
    reactive: bool,
}

impl Effects {
    fn from_config(cfg: &crate::config::Config) -> Self {
        Self {
            running: None,
            title: String::new(),
            kind: EffectKind::parse(&cfg.fx.track_change).unwrap_or(EffectKind::Decrypt),
            duration: cfg.fx.duration_ms as f32 / 1000.0,
            active: cfg.fx.active(),
            reactive: cfg.fx.reactive,
        }
    }
}

/// How the player is drawn: the palette, the characters, and the two small
/// animations that belong to the chrome rather than to the music.
struct Look {
    theme: Theme,
    system_theme_watch: crate::theme::system_watch::SystemThemeWatch,
    /// Every theme that can be cycled to, and where in that list we are.
    ids: Vec<String>,
    index: usize,
    /// The footer names the theme only briefly while it is being chosen.
    theme_selection_until: Option<Instant>,
    /// Which transport button faces to draw.
    glyphs: crate::ui::panels::player::Glyphs,
    /// Which characters the seek bar is drawn from.
    seek_style: crate::ui::panels::player::SeekStyle,
    /// How far the seek bar's highlight has travelled, 0 to 1.
    ///
    /// Held at zero unless something is actually playing: a highlight
    /// sweeping a paused bar says the track is moving when it is not.
    seek_phase: f32,
    /// How far a title too long for its line has scrolled.
    marquee: usize,
    last_marquee: Instant,
}

/// Which panels are open, where the keyboard is, and the geometry the last
/// frame was drawn into.
struct Panels {
    eq: bool,
    album: bool,
    playlist: bool,
    history: bool,
    /// Where the Activity list is scrolled to, and which listen is selected.
    listens: activity_play::Listens,
    help: bool,
    picker: bool,
    focus: Focus,
    responsive_focus: starcore::panes::Focus<Focus>,
    cell_geometry: Option<starcore::panes::Layout<Focus>>,
    help_guide: starcore::help::Guide,
    /// The area the last frame was drawn into, so a page key can move by a
    /// screenful rather than by a hardcoded ten.
    last_area: Rect,
    padding_x: u16,
    padding_y: u16,
}

/// Everything the visualizer needs: the two analysers, the audio they read,
/// and how the result is drawn.
struct Visuals {
    playback_clock: crate::audio::tap::PlaybackClock,
    analyzer: Spectrum,
    /// Newest audio, read from the player's tap once a frame.
    tap_buf: Vec<f32>,
    /// The same analysis with slower time constants, for the fluid mode.
    /// Kept alongside the shared one rather than replacing it: only one of
    /// them runs per frame, and each keeps its own envelope state.
    fluid: Spectrum,
    /// Bars the fluid mode should produce, set from the panel width as it is
    /// drawn -- it puts one bar in every column.
    fluid_bars: usize,
    /// Newest samples, for the trace modes that draw the waveform itself.
    wave: Vec<f32>,
    /// How wide the visualizer's bars are, and the gap between them.
    bars: crate::ui::panels::visualizer::BarLayout,
    mode: VisMode,
    meters: Meters,
    onset: OnsetDetector,
}

impl Visuals {
    fn from_config(cfg: &crate::config::Config) -> Self {
        Self {
            analyzer: {
                let mut a = Spectrum::new(2048, 20, 44_100.0);
                a.set_gain_db(cfg.vis.gain_db);
                a
            },
            playback_clock: Default::default(),
            tap_buf: vec![0.0; 4096],
            fluid: {
                let mut a = Spectrum::with_motion(2048, 64, 44_100.0, Motion::Fluid);
                a.set_gain_db(cfg.vis.gain_db);
                a.set_smoothing(cfg.vis.smoothing as f32);
                a
            },
            fluid_bars: 64,
            wave: vec![0.0; 1024],
            bars: crate::ui::panels::visualizer::BarLayout::sanitised(
                cfg.vis.bar_width,
                cfg.vis.bar_gap,
            ),
            mode: VisMode::parse(&cfg.vis.mode).unwrap_or_default(),
            meters: Meters::new(),
            onset: OnsetDetector::new(),
        }
    }
}

/// What has changed since `config.toml` was last written, and when that was.
///
/// Settings are diffed and written on a timer rather than on every keystroke,
/// so all three of these are read together or not at all.
struct Saving {
    /// Settings changed but not yet written. Keyed on section and name, so a
    /// slider dragged across the panel writes one line, once.
    pending: std::collections::BTreeMap<(String, String), Value>,
    /// The settings as the file last had them, to diff against.
    saved: Remembered,
    last_written: Instant,
    filter_dirty: bool,
}

enum StarlistenCheck {
    Connect(crate::activity::starlisten::Credentials),
    Verified,
}

enum AuthInput {
    LastfmKey(String),
    LastfmSecret {
        api_key: String,
        value: String,
    },
    LastfmApproval {
        pending: crate::activity::LastfmPending,
        last_try: Instant,
    },
    Listenbrainz(String),
    StarlistenServer(String),
    StarlistenToken {
        server: String,
        value: String,
    },
    CheckingStarlisten(std::sync::mpsc::Receiver<Result<StarlistenCheck>>),
    StarlistenResult {
        title: &'static str,
        message: String,
    },
}

impl AuthInput {
    fn field(&mut self) -> Option<&mut String> {
        match self {
            Self::LastfmKey(value)
            | Self::Listenbrainz(value)
            | Self::StarlistenServer(value)
            | Self::StarlistenToken { value, .. }
            | Self::LastfmSecret { value, .. } => Some(value),
            Self::LastfmApproval { .. }
            | Self::CheckingStarlisten(_)
            | Self::StarlistenResult { .. } => None,
        }
    }

    fn checking(check: impl FnOnce() -> Result<StarlistenCheck> + Send + 'static) -> Self {
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send(check());
        });
        Self::CheckingStarlisten(rx)
    }
}

#[derive(Clone, Copy)]
enum EqField {
    Frequency,
    Gain,
    Width,
    GraphicPoints,
    IirCoefficients,
    RenameProfile,
    SaveAsProfile,
    NewProfile,
}

struct EqInput {
    target: usize,
    field: EqField,
    value: String,
    error: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PrefixKey {
    None,
    Waiting,
    Action(Action),
}

/// Resolve Vim's two-key `gg` motion without swallowing the key after a lone
/// prefix. Any different key cancels the pending `g` and continues through the
/// ordinary keymap.
fn g_prefix(pending: &mut bool, key: KeyEvent) -> PrefixKey {
    let plain_g = key.code == KeyCode::Char('g') && key.modifiers == KeyModifiers::NONE;
    if !plain_g {
        *pending = false;
        return PrefixKey::None;
    }
    if *pending {
        *pending = false;
        PrefixKey::Action(Action::Home)
    } else {
        *pending = true;
        PrefixKey::Waiting
    }
}

/// What the user is part-way through typing, holding or dragging.
///
/// All of it is transient: every field is empty when nothing is being edited,
/// which is why the whole struct has a `Default` and none of it comes from
/// the config.
#[derive(Default)]
struct Editing {
    /// The first half of Vim's `gg` motion.
    g_prefix: bool,
    /// Provider credentials being pasted without leaving the TUI.
    auth: Option<AuthInput>,
    /// Exact numeric entry for the selected parametric stage.
    eq_value: Option<EqInput>,
    eq_profiles: Option<eq_profiles::Library>,
    /// What `space` does, once it has been asked.
    ///
    /// Remembered per loaded playlist for as long as the browser stays open, so
    /// filling one up is `space` `space` `space` rather than a modal each time.
    /// Cleared on the way back to the player, and cleared if the playlist
    /// underneath changes -- an answer about `kaledon` says nothing about the
    /// next thing loaded.
    add_mode: Option<(String, Setting)>,
    /// What `space` is holding while the modal asks about it.
    adding: Option<(String, Vec<QueueItem>)>,
    /// A new playlist's name, while it is being typed.
    naming: Option<String>,
    /// The words the playlist is narrowed to. Empty is everything.
    words: String,
    /// The filter box, while it is open: what has been typed so far, seeded
    /// with the filter in force so `/` again shows what is being matched.
    typing: Option<starcore::input::TextInput>,
    /// Bumped when the filter changes, so the rows rebuild.
    gen: u64,
    /// What a held left button is currently adjusting.
    drag: Option<Drag>,
    /// Where and when the last left click landed, for double-click detection.
    last_click: ClickTracker,
}

/// One session spread across several windows, and this window's place in it.
///
/// Two halves of the same subject. `link`, and the `uri`/`revision`/`group`/
/// `bands` that come with it, are what a *follower* receives from whichever
/// instance owns the audio. `shared`, `seen` and `last` are the view every
/// window reconciles against, whether it leads or follows.
struct Sharing {
    /// Set when this instance is mirroring another rather than owning audio.
    link: Option<Mirror>,
    /// The leader's current track URI. A mirror's own queue items carry no
    /// path -- the leader sends tags, not URIs -- so this is the only way the
    /// album panel can look anything up while mirroring.
    uri: String,
    revision: u64,
    /// Whether the owner is showing album order. The received queue is
    /// already ordered; a mirror must not sort or shuffle it again.
    group: bool,
    arranged: bool,
    /// Analyzer output received from the instance being mirrored.
    bands: Vec<f32>,
    /// The owner's view revision, from its status line, so a follower knows
    /// when it is worth asking for the view itself.
    their_view: u64,
    /// The view every window of this session agrees about.
    ///
    /// Authoritative, and owned by whichever instance holds the socket. A
    /// window reconciles against it every frame: publishing what it changed,
    /// adopting what another window changed.
    shared: crate::view::Shared,
    /// How much of the view is shared, from `[session] share`.
    share: crate::view::Share,
    /// The revision this window has already taken account of.
    seen: u64,
    /// The view as of the last reconciliation, to notice our own changes
    /// against. Comparing with the shared copy instead would make another
    /// window's change look like ours and start an argument.
    last: crate::view::View,
    /// A playlist named on the command line while a session was already
    /// running, until the question about it is answered.
    joining: Option<std::path::PathBuf>,
}

/// The playlist as this window is looking at it.
///
/// Distinct from the queue the *player* owns: that is the order tracks play
/// in, and this is a view over it -- what is folded, what is selected, where
/// the cursor is, and the rows last drawn. A follower has all of this without
/// owning any audio.
struct QueueView {
    /// The queue in play order, cloned when it changes rather than every frame.
    items: Vec<QueueItem>,
    /// Matching members, including tracks hidden inside folded albums.
    matched_count: usize,
    /// The lines the playlist draws, built during the frame and kept because a
    /// click arrives between frames and has to map to the same rows the last
    /// frame drew.
    rows: playlist::Rows,
    /// The queue revision, grouping and fold state `rows` was built from.
    rows_from: (u64, bool, u64, Option<usize>, u64),
    /// Records folded shut, by album title. Kept by album rather than by
    /// position so a fold survives the order being reversed, the queue being
    /// reloaded, or the session being resumed tomorrow.
    folded: std::collections::HashSet<String>,
    /// Bumped whenever `folded` changes, so the rows are rebuilt for it.
    fold_gen: u64,
    /// A position in the queue's view -- a track, not a row. Dividers are not
    /// something you can select, so the cursor never lands on one.
    cursor: usize,
    /// A *row*, which is not the same thing once dividers take space.
    scroll: usize,
    /// Which way round album order runs. Held here as well as in the queue so
    /// it survives the mode being switched off and on again.
    group_desc: bool,
    /// Rows marked for a bulk operation, by index into the queue's `tracks`.
    ///
    /// Track indices rather than URIs because a playlist may hold the same URI
    /// more than once -- the reference library's own playlists have 793
    /// repeated lines -- so a URI names no particular row. `tracks` only ever
    /// moves under the three editing operations, which remap this in the same
    /// breath, so an index survives shuffle, grouping and folds.
    ///
    /// Per window: `view.rs` shares "what is being looked at", and a half-made
    /// selection is intent about what you are *about to do*, like focus.
    tagged: std::collections::HashSet<usize>,
    /// Copied rows, held as items so they survive loading another playlist.
    clipboard: Vec<QueueItem>,
    /// The queue has been changed and not written anywhere.
    ///
    /// Adding never touches a file. The playlist on disk changes only when it
    /// is saved, and that asks first.
    dirty: bool,
    /// Which playlist is loaded, for the playlist pane's title.
    name: String,
    /// Where the current queue came from, so the session can name it.
    source: Option<PathBuf>,
}

#[derive(Default)]
struct JourneyUi {
    settings: crate::journey::Settings,
    /// Why a storage row occupies its current journey position.
    reasons: std::collections::HashMap<usize, String>,
    analyzed: usize,
    /// Set by the action and consumed only after one frame has rendered, so
    /// shaping a large queue never looks like an ignored key press.
    processing: bool,
}

/// What is open on top of the player.
///
/// At most one of these is showing at a time and every one of them starts
/// closed, which is why the whole struct derives `Default`. `browse` is the
/// exception that earns its place here: it is not itself an overlay but the
/// model the library browser is built from, kept so reopening is instant.
#[derive(Default)]
struct Overlays {
    /// Playlists from the configured directory, and the picker over them.
    playlist_dir: Option<PathBuf>,
    playlists: Vec<PlaylistEntry>,
    picker_cursor: usize,
    picker_scroll: usize,
    /// The cover chooser, open over the current album.
    chooser: Option<Chooser>,
    /// A panel's settings, open over everything.
    settings: Option<SettingsState>,
    /// Context menu and destination flow for one right-clicked track.
    playlist_add: Option<PlaylistAddState>,
    /// A previous session offered but not yet accepted or declined.
    resume: Option<Session>,
    /// Startup fact; drawing either presentation must not stat a playlist.
    resume_playlist_available: bool,
    /// The library browser, when it is open. Per window, not shared.
    library: Option<crate::ui::panels::library::Library>,
    /// Filesystem view used for APO import and export.
    files: Option<crate::ui::panels::files::Browser>,
    /// Held across opens: building it costs ~290 ms. `browse_model` compares
    /// its generation with the index before reusing it, so an external scan is
    /// visible on the next open without requiring an application restart.
    browse: Option<Arc<crate::library::browse::Model>>,
}

pub struct App {
    media: Option<media_server::Panel>,
    player: Arc<Player>,
    activity: crate::activity::Handle,
    discord: crate::discord::Handle,
    mpris: Option<crate::mpris::MprisHandle>,
    ipc_stop: Arc<std::sync::atomic::AtomicBool>,
    ipc_path: Option<PathBuf>,
    import_release_tx: crossbeam_channel::Sender<crossbeam_channel::Sender<bool>>,
    import_release_rx: crossbeam_channel::Receiver<crossbeam_channel::Sender<bool>>,
    frontend_attached: bool,
    native_window: bool,
    import_window: Option<std::process::Child>,
    last_track_revision: u64,
    last_state: PlayState,
    look: Look,
    panels: Panels,

    /// Dropouts counted the last time one happened, and when that was.
    ///
    /// The device's counter only ever climbs, so showing it directly meant one
    /// stutter during a cold read left `xrun 1` on screen for the rest of the
    /// session -- a warning about something that had stopped happening. What
    /// is worth seeing is that it is happening *now*.
    dropouts_at: Option<(u64, std::time::Instant)>,
    /// The count at the start of the quiet stretch, so a burst is counted from
    /// where it began rather than from the beginning of the session.
    dropout_base: u64,

    /// Album details and cover art, resolved on their own thread.
    ///
    /// `None` when there is no index yet, which is simply a panel that says so.
    art: Option<crate::library::art::Watcher>,
    /// The URI the worker was last asked about, so it is asked once per track.
    art_uri: Option<String>,
    last_mpris_art_serial: u64,
    /// Set while a lookup asked for by hand is in flight, holding the worker's
    /// publication count from the moment it was asked. When that count moves,
    /// the answer -- found or not -- has arrived.
    retrying: Option<u64>,
    /// How far the highlight has travelled across the retry word.
    retry_phase: f32,
    /// Whether covers are drawn as real pixels, and the encoded ones if so.
    graphics: crate::ui::graphics::Graphics,
    /// Whether the transport buttons may be pictures.
    ///
    /// Here rather than in `graphics` because it is this player's setting
    /// rather than the terminal's capability: `[ui] graphics = off` turns
    /// covers off and says nothing about buttons.
    buttons: crate::ui::graphics::Buttons,
    /// Whether the art worker may ask the archive. Shared with the worker so
    /// the setting can be changed while the player is running.
    art_fetch: Arc<std::sync::atomic::AtomicBool>,
    /// Empty means the platform default. Otherwise the image path is appended
    /// to this argv without involving a shell.
    art_viewer: Vec<String>,

    eq: EqState,
    vis: Visuals,
    saving: Saving,
    edit: Editing,
    session: Sharing,
    queue: QueueView,
    journey: JourneyUi,
    import: Option<ImportMode>,
    /// Local, rebuildable feature analysis. Remote libraries are analyzed on
    /// the machine that owns their index, never by pulling whole files here.
    sonic: Option<crate::sonic::Worker>,
    last_sonic_request: Instant,
    over: Overlays,
    /// Every scrollbar drawn this frame, and whichever one the mouse is
    /// holding. One map for the whole application, so a press or drag
    /// anywhere is answered from a single place regardless of which panel's
    /// `render` happened to draw the bar under the pointer.
    bars: Scrollbars<Bar>,

    fx: Effects,

    last_frame: Instant,
    quit: bool,
    status: Option<(String, Instant)>,
    audio_output: Option<String>,
}

fn open_import_window(native: bool) -> Result<std::process::Child> {
    let binary = std::env::current_exe()?;
    if native {
        return Ok(std::process::Command::new(binary)
            .args(["import", "--native", "--pick"])
            .spawn()?);
    }
    for terminal in ["xdg-terminal-exec", "kitty"] {
        let mut command = std::process::Command::new(terminal);
        if terminal == "kitty" {
            command.arg("-e");
        }
        match command.arg(&binary).args(["import", "--pick"]).spawn() {
            Ok(child) => return Ok(child),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => return Err(e.into()),
        }
    }
    anyhow::bail!("run staramp import --pick in another terminal")
}

impl App {
    fn audio_request(&self, request: &str) -> String {
        if let Some(mirror) = &self.session.link {
            mirror
                .ask(request)
                .unwrap_or_else(|| "error: playback owner unavailable".into())
        } else {
            crate::ipc::handle(&self.player, &self.session.shared, request)
        }
    }

    /// An instance that mirrors another rather than owning audio.
    ///
    /// Built on a detached player, so every panel reads the same structures and
    /// none of the rendering path needs to know which mode it is in.
    /// A window joining a session another instance already owns.
    ///
    /// It gets a real player even though it will not be playing anything: the
    /// worker thread costs nothing while idle and opens no audio device until
    /// it is asked to, and having one means this window can pick the session up
    /// if the instance that owns it goes away. A detached player cannot -- its
    /// command receiver is dropped, so it could never be handed anything.
    ///
    /// Nothing sends it a transport command in the meantime, and that is not a
    /// convention to remember: every mutation goes through `owns`, which sends
    /// rather than applies while this window is following.
    pub fn mirroring(library_root: PathBuf, cfg: &crate::config::Config) -> Result<Self> {
        Self::mirroring_on(Arc::new(crate::vfs::Vfs::local(library_root)), cfg)
    }

    /// As `mirroring`, over a library that may not be on this machine.
    pub fn mirroring_on(vfs: Arc<crate::vfs::Vfs>, cfg: &crate::config::Config) -> Result<Self> {
        let player = Arc::new(Player::new(
            Arc::clone(&vfs),
            cfg.output.fixed_rate(),
            cfg.disk.warm_on_pause.then(|| cfg.disk.warm_max_bytes()),
        )?);
        let mut app = Self::with_player(player, Vec::new(), cfg)?;
        app.queue.source = None;
        app.spawn_art(vfs);
        Ok(app)
    }

    pub fn new(
        library_root: PathBuf,
        items: Vec<QueueItem>,
        cfg: &crate::config::Config,
    ) -> Result<Self> {
        Self::on(Arc::new(crate::vfs::Vfs::local(library_root)), items, cfg)
    }

    pub fn new_import(
        root: PathBuf,
        items: Vec<QueueItem>,
        cfg: &crate::config::Config,
    ) -> Result<Self> {
        let player = Arc::new(Player::new(
            Arc::new(crate::vfs::Vfs::local(root)),
            cfg.output.fixed_rate(),
            cfg.disk.warm_on_pause.then(|| cfg.disk.warm_max_bytes()),
        )?);
        Self::build_player(player, items, cfg, true)
    }

    /// As `new`, over a library that may not be on this machine.
    pub fn on(
        vfs: Arc<crate::vfs::Vfs>,
        items: Vec<QueueItem>,
        cfg: &crate::config::Config,
    ) -> Result<Self> {
        let player = Arc::new(Player::new(
            Arc::clone(&vfs),
            cfg.output.fixed_rate(),
            cfg.disk.warm_on_pause.then(|| cfg.disk.warm_max_bytes()),
        )?);
        let mut app = Self::with_player(player, items, cfg)?;
        app.spawn_art(vfs);
        Ok(app)
    }

    /// Open the browser, building the model if this is the first time.
    ///
    /// Built on demand rather than at startup: it costs ~290 ms against a
    /// 32,000-track index and most sessions never open it. Held afterwards, so
    /// the second `l` is instant.
    fn open_library(&mut self) {
        if self.over.library.is_some() {
            self.over.library = None;
            return;
        }
        match self.browse_model() {
            Ok(model) => {
                self.over.library = Some(crate::ui::panels::library::Library::new(model));
            }
            Err(e) => self.note(format!("cannot read the index: {e}")),
        }
    }

    fn browse_model(&mut self) -> Result<Arc<crate::library::browse::Model>> {
        let index = self.player.vfs().index_path()?;
        let db = crate::library::db::Db::open_readonly(&index)?;
        let generation = db.generation()?;
        if let Some(model) = self
            .over
            .browse
            .clone()
            .filter(|m| m.generation == generation)
        {
            return Ok(model);
        }
        let model = Arc::new(crate::library::browse::Model::load(&db)?);
        self.over.browse = Some(Arc::clone(&model));
        Ok(model)
    }

    fn playlist_directory(&self) -> Option<PathBuf> {
        self.queue
            .source
            .as_ref()
            .and_then(|p| p.parent())
            .map(PathBuf::from)
            .or_else(|| crate::paths::playlist_dir().ok())
    }

    fn open_track_menu(&mut self, source: QueueItem, view_index: usize) {
        self.over.settings = None;
        self.over.playlist_add = Some(PlaylistAddState {
            source,
            view_index,
            step: PlaylistAddStep::Menu,
            cursor: 0,
            scroll: 0,
        });
    }

    /// Import mode acts on physical albums, never individual queue rows.
    fn toggle_import_check(&mut self, index: usize) {
        let Some(mode) = &mut self.import else { return };
        if mode.running.is_some() || mode.pending.is_some() {
            return self.note("Finish the current album operation first".into());
        }
        let Some(folder) = self
            .queue
            .items
            .get(index)
            .and_then(|item| Self::import_album(mode, item))
            .map(|album| album.source_rel.clone())
        else {
            return;
        };
        if !mode.checked.remove(&folder) {
            mode.checked.insert(folder);
        }
        self.panels.focus = Focus::Playlist;
        self.set_cursor(index);
    }

    fn confirm_checked_albums(&mut self, reject: bool) {
        let Some(mode) = &self.import else { return };
        if mode.running.is_some() || mode.pending.is_some() {
            return self.note("Finish the current album operation first".into());
        }
        let mut albums = mode
            .albums
            .iter()
            .filter(|a| mode.checked.contains(&a.source_rel))
            .peekable();
        let Some(source) = albums.peek().and_then(|a| a.tracks.first()).cloned() else {
            return self.note("Check an album first with Space or the checkbox".into());
        };
        let folders = albums.map(|a| a.source_rel.clone()).collect();
        self.over.playlist_add = Some(PlaylistAddState {
            source,
            view_index: self.queue.cursor,
            step: PlaylistAddStep::ConfirmAlbums(AlbumBatch { reject, folders }),
            cursor: 0,
            scroll: 0,
        });
    }

    fn next_checked_album(&mut self, mut batch: AlbumBatch) {
        let Some(folder) = batch.folders.pop_front() else {
            return;
        };
        let Some(mode) = &mut self.import else { return };
        let Some(album) = mode.albums.iter().find(|album| album.source_rel == folder) else {
            return self.note(format!("Stopped: {} is no longer staged", folder.display()));
        };
        let Some(mut source) = album.tracks.first().cloned() else {
            return;
        };
        source.title = Some(format!("{} — {}", album.artist, album.title));
        let reject = batch.reject;
        mode.batch = Some(batch);
        if reject {
            self.apply_reject_album(source);
        } else {
            self.choose_import_artist(PlaylistAddState {
                source,
                view_index: self.queue.cursor,
                step: PlaylistAddStep::ImportAlbum,
                cursor: 0,
                scroll: 0,
            });
        }
    }

    fn open_import_album_menu(&mut self, mut source: QueueItem, view_index: usize) {
        let Some(mode) = &mut self.import else { return };
        if mode.pending.is_some() || mode.running.is_some() {
            return self.note("finish the current album operation first".into());
        }
        let Some(album) = Self::import_album(mode, &source) else {
            return self.note("that staging album is no longer present".into());
        };
        source.title = Some(format!("{} — {}", album.artist, album.title));
        // A context action is always independent of any cancelled batch.
        mode.batch = None;
        self.panels.focus = Focus::Playlist;
        self.set_cursor(view_index);
        self.over.settings = None;
        self.over.playlist_add = Some(PlaylistAddState {
            source,
            view_index,
            step: PlaylistAddStep::ImportAlbum,
            cursor: 0,
            scroll: 0,
        });
    }

    fn open_playlist_destinations(&mut self) {
        let source = match &self.over.playlist_add {
            Some(state) => state.source.clone(),
            None => return,
        };
        let Some(dir) = self.playlist_directory() else {
            self.over.playlist_add = None;
            return self.note("no playlist directory configured".into());
        };
        let model = match self.browse_model() {
            Ok(model) => model,
            Err(error) => {
                self.over.playlist_add = None;
                return self.note(format!("cannot read the library index: {error}"));
            }
        };
        match crate::playlist::add::scan(&dir, &model, &source) {
            Ok(destinations) if destinations.is_empty() => {
                self.over.playlist_add = None;
                self.note("no playlists found".into());
            }
            Ok(destinations) => {
                if let Some(state) = &mut self.over.playlist_add {
                    state.step = PlaylistAddStep::Destinations(destinations);
                    state.cursor = 0;
                    state.scroll = 0;
                }
            }
            Err(error) => {
                self.over.playlist_add = None;
                self.note(format!("cannot list playlists: {error}"));
            }
        }
    }

    fn open_eq_files(&mut self, purpose: crate::ui::panels::files::Purpose) {
        let directory =
            crate::paths::equalizer_dir().unwrap_or_else(|_| std::path::PathBuf::from("/"));
        let _ = std::fs::create_dir_all(&directory);
        self.over.files = Some(crate::ui::panels::files::Browser::new(purpose, directory));
    }

    /// Raw filesystem-browser keys. Like the music library, this view owns
    /// navigation while it is open and leaves global playback keys alone only
    /// after it closes.
    fn file_browser_key(&mut self, key: starcore::crossterm::event::KeyEvent) -> bool {
        use crate::ui::panels::files::Purpose;
        use starcore::crossterm::event::KeyCode;
        let Some(browser) = &mut self.over.files else {
            return false;
        };
        match key.code {
            KeyCode::Esc => {
                self.over.files = None;
            }
            KeyCode::Char('j') | KeyCode::Down => browser.move_by(1),
            KeyCode::Char('k') | KeyCode::Up => browser.move_by(-1),
            KeyCode::PageDown => browser.move_by(10),
            KeyCode::PageUp => browser.move_by(-10),
            KeyCode::Char('h') | KeyCode::Left | KeyCode::Backspace => browser.parent(),
            KeyCode::Char('l') | KeyCode::Right | KeyCode::Enter => {
                if browser.enter_directory() {
                    return true;
                }
                if browser.purpose == Purpose::ImportEq {
                    let selected = browser.selected_file().map(std::path::Path::to_path_buf);
                    let Some(path) = selected else { return true };
                    match crate::audio::dsp::profiles::load(&path) {
                        Ok(import) => {
                            if !import.excluded.is_empty()
                                && browser.confirm.as_ref() != Some(&path)
                            {
                                browser.confirm = Some(path);
                                self.note(format!(
                                    "EQ only; excluded {} — Enter again to import",
                                    import.excluded.join(", ")
                                ));
                                return true;
                            }
                            let mut profile = import.profile;
                            profile.name = self.eq.unique_name(&profile.name);
                            if let Err(error) = profile.save_new_managed() {
                                self.note(format!("could not import EQ: {error}"));
                                return true;
                            }
                            if let Some(at) = self
                                .eq
                                .profiles
                                .iter()
                                .position(|p| p.name.eq_ignore_ascii_case(&profile.name))
                            {
                                self.eq.profiles[at] = profile;
                                self.eq.profile = at;
                            } else {
                                self.eq.profiles.push(profile);
                                self.eq.profile = self.eq.profiles.len() - 1;
                            }
                            self.eq.remember_saved(self.eq.profile);
                            self.eq.select_first_band();
                            self.eq.enabled = true;
                            self.over.files = None;
                            let _ = self.eq.persist_drafts();
                            self.apply_eq();
                            self.note(format!("imported EQ profile {}", self.eq.active().name));
                        }
                        Err(error) => self.note(format!("could not import EQ: {error:#}")),
                    }
                }
            }
            KeyCode::Char('s') if browser.purpose == Purpose::ExportEq => {
                let filename = format!("{}.txt", self.eq.active().name.replace(['/', '\\'], "_"));
                let path = browser.directory.join(filename);
                if path.exists() && browser.confirm.as_ref() != Some(&path) {
                    browser.confirm = Some(path);
                    self.note("file exists — press s again to overwrite".into());
                    return true;
                }
                match std::fs::write(&path, self.eq.active().to_apo()) {
                    Ok(()) => {
                        self.over.files = None;
                        self.note(format!("exported EQ to {}", path.display()));
                    }
                    Err(error) => self.note(format!("could not export EQ: {error}")),
                }
            }
            _ => return false,
        }
        true
    }

    /// Keys typed into the new-playlist name box.
    ///
    /// Raw keys, like the search line and the resume prompt, because while a
    /// name is being typed every letter is a letter.
    fn name_type(&mut self, k: starcore::crossterm::event::KeyEvent) -> bool {
        use starcore::crossterm::event::{KeyCode, KeyModifiers};
        let Some(name) = &mut self.edit.naming else {
            return false;
        };
        let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
        match k.code {
            KeyCode::Char('u') if ctrl => name.clear(),
            // Anything that cannot be a file name is simply not accepted --
            // better than writing a path separator into what was meant to be a
            // name, or silently rewriting what somebody typed.
            KeyCode::Char(c) if !ctrl && c != '/' && c != '\\' => name.push(c),
            KeyCode::Backspace => {
                name.pop();
            }
            KeyCode::Esc => self.edit.naming = None,
            KeyCode::Enter => {
                let name = name.trim().to_string();
                self.edit.naming = None;
                if name.is_empty() {
                    return true;
                }
                let dir = self
                    .queue
                    .source
                    .as_ref()
                    .and_then(|p| p.parent())
                    .map(|p| p.to_path_buf())
                    .or_else(|| crate::paths::playlist_dir().ok());
                let Some(dir) = dir else {
                    self.note("nowhere to save playlists".into());
                    return true;
                };
                let path = dir.join(format!("{name}.m3u"));
                if path.exists() {
                    // Saving as new must never quietly become an overwrite.
                    self.note(format!("{name} already exists -- pick another name"));
                    self.edit.naming = Some(name);
                    return true;
                }
                self.write_playlist(path);
            }
            _ => return false,
        }
        true
    }

    /// Keys typed into the filter box.
    ///
    /// Enter takes what was typed as the filter -- nothing at all clears it
    /// -- and Esc leaves the filter as it was. Raw keys, like the name box:
    /// while words are being typed every letter is a letter.
    fn import_artist_type(&mut self, key: starcore::crossterm::event::KeyEvent) -> bool {
        let is_typing =
            self.over.playlist_add.as_ref().is_some_and(|state| {
                matches!(state.step, PlaylistAddStep::ImportArtistName { .. })
            });
        if !is_typing {
            return false;
        }
        let Some(mut state) = self.over.playlist_add.take() else {
            return false;
        };
        let PlaylistAddStep::ImportArtistName {
            candidates,
            mut value,
        } = state.step
        else {
            self.over.playlist_add = Some(state);
            return false;
        };
        use starcore::input::Edit;
        match value.handle(key) {
            Edit::Cancel => {
                state.step = PlaylistAddStep::ImportArtist(candidates);
                state.cursor = Self::playlist_add_len(&state).saturating_sub(1);
                self.over.playlist_add = Some(state);
                return true;
            }
            Edit::Submit => {
                let Some(mode) = &self.import else {
                    return true;
                };
                match crate::library::import::artist_destination(&mode.library, value.text()) {
                    Ok(path) => {
                        state.step = PlaylistAddStep::ImportArtist(candidates);
                        self.continue_import_to_artist(state, path);
                        return true;
                    }
                    Err(error) => self.note(format!("invalid artist directory: {error}")),
                }
            }
            Edit::Consumed | Edit::Ignored => {}
        }
        state.step = PlaylistAddStep::ImportArtistName { candidates, value };
        self.over.playlist_add = Some(state);
        true
    }

    fn import_artist_paste(&mut self, pasted: &str) -> bool {
        let Some(state) = &mut self.over.playlist_add else {
            return false;
        };
        let PlaylistAddStep::ImportArtistName { value, .. } = &mut state.step else {
            return false;
        };
        value.paste(pasted.trim_end_matches(['\r', '\n']));
        true
    }

    fn filter_type(&mut self, key: KeyEvent) -> bool {
        use starcore::input::Edit;
        let Some(input) = &mut self.edit.typing else {
            return false;
        };
        let before = input.text().to_owned();
        match input.handle(key) {
            Edit::Cancel => {
                self.edit.typing = None;
                self.edit.gen = self.edit.gen.wrapping_add(1);
            }
            Edit::Submit => {
                self.saving.filter_dirty |= self.edit.words != input.text().trim();
                self.edit.words = input.text().trim().to_owned();
                self.edit.typing = None;
                self.edit.gen = self.edit.gen.wrapping_add(1);
                // Publish before a panel can close between input and the next tick.
                if self.is_mirror() && self.session.seen != 0 {
                    self.sync_view();
                }
                self.note(if self.edit.words.is_empty() {
                    "filter cleared".into()
                } else {
                    format!("filter: {}", self.edit.words)
                });
            }
            Edit::Consumed if input.text() != before => self.filter_changed(),
            // A modal field consumes keys before playback and navigation.
            Edit::Consumed | Edit::Ignored => {}
        }
        true
    }

    fn filter_changed(&mut self) {
        self.edit.gen = self.edit.gen.wrapping_add(1);
        self.queue.cursor = 0;
        self.queue.scroll = 0;
    }

    fn filter_query(&self) -> &str {
        self.edit
            .typing
            .as_ref()
            .map_or(&self.edit.words, |input| input.text())
    }

    fn filter_paste(&mut self, pasted: &str) -> bool {
        let Some(input) = &mut self.edit.typing else {
            return false;
        };
        input.paste(pasted);
        self.filter_changed();
        true
    }

    fn auth_type(&mut self, k: starcore::crossterm::event::KeyEvent) -> bool {
        use starcore::crossterm::event::{KeyCode, KeyModifiers};
        if self.edit.auth.is_none() {
            return false;
        }
        let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
        if k.code == KeyCode::Esc {
            if !matches!(
                self.edit.auth.take(),
                Some(AuthInput::StarlistenResult { .. })
            ) {
                self.note("authentication cancelled".into());
            }
            return true;
        }
        if k.code == KeyCode::Enter {
            let Some(stage) = self.edit.auth.take() else {
                return true;
            };
            match stage {
                AuthInput::LastfmKey(api_key) => {
                    if api_key.trim().is_empty() {
                        self.edit.auth = Some(AuthInput::LastfmKey(api_key));
                        self.note("paste the Last.fm API key first".into());
                    } else {
                        self.edit.auth = Some(AuthInput::LastfmSecret {
                            api_key: api_key.trim().into(),
                            value: String::new(),
                        });
                    }
                }
                AuthInput::LastfmSecret { api_key, value } => {
                    match crate::activity::begin_lastfm(api_key.clone(), value.clone()) {
                        Ok(pending) => {
                            self.edit.auth = Some(AuthInput::LastfmApproval {
                                pending,
                                last_try: Instant::now(),
                            });
                        }
                        Err(e) => {
                            self.edit.auth = Some(AuthInput::LastfmSecret { api_key, value });
                            self.note(format!("Last.fm: {e}"));
                        }
                    }
                }
                AuthInput::LastfmApproval { pending, .. } => {
                    match crate::activity::complete_lastfm(&pending) {
                        Ok(username) => {
                            self.enable_scrobbler(crate::activity::Provider::Lastfm);
                            self.note(if username.is_empty() {
                                "Last.fm authenticated".into()
                            } else {
                                format!("Last.fm authenticated as {username}")
                            });
                        }
                        Err(e) => {
                            self.edit.auth = Some(AuthInput::LastfmApproval {
                                pending,
                                last_try: Instant::now(),
                            });
                            self.note(format!("Last.fm: {e}"));
                        }
                    }
                }
                AuthInput::StarlistenServer(server) => {
                    match crate::activity::starlisten::origin(&server) {
                        Ok(server) => {
                            self.edit.auth = Some(AuthInput::StarlistenToken {
                                server,
                                value: String::new(),
                            })
                        }
                        Err(e) => {
                            self.edit.auth = Some(AuthInput::StarlistenServer(server));
                            self.note(e.to_string());
                        }
                    }
                }
                AuthInput::StarlistenToken { server, value } => {
                    self.edit.auth = Some(AuthInput::checking(move || {
                        crate::activity::starlisten::Credentials::check(&server, &value)
                            .map(StarlistenCheck::Connect)
                    }));
                }
                AuthInput::StarlistenResult { .. } => self.open_settings(Focus::History),
                checking @ AuthInput::CheckingStarlisten(_) => self.edit.auth = Some(checking),
                AuthInput::Listenbrainz(token) => {
                    match crate::activity::authenticate_listenbrainz(token.clone()) {
                        Ok(username) => {
                            self.enable_scrobbler(crate::activity::Provider::Listenbrainz);
                            self.note(if username.is_empty() {
                                "ListenBrainz authenticated".into()
                            } else {
                                format!("ListenBrainz authenticated as {username}")
                            });
                        }
                        Err(e) => {
                            self.edit.auth = Some(AuthInput::Listenbrainz(token));
                            self.note(format!("ListenBrainz: {e}"));
                        }
                    }
                }
            }
            return true;
        }
        let Some(text) = self.edit.auth.as_mut().and_then(AuthInput::field) else {
            return true;
        };
        match k.code {
            KeyCode::Char('u') if ctrl => text.clear(),
            KeyCode::Char(c) if !ctrl => text.push(c),
            KeyCode::Backspace => {
                text.pop();
            }
            _ => {}
        }
        true
    }

    fn auth_paste(&mut self, pasted: &str) -> bool {
        let Some(auth) = self.edit.auth.as_mut() else {
            return false;
        };
        if let Some(text) = auth.field() {
            text.push_str(pasted.trim());
        }
        true
    }

    fn poll_auth(&mut self) {
        if let Some(AuthInput::CheckingStarlisten(rx)) = &self.edit.auth {
            let checked = match rx.try_recv() {
                Ok(result) => result,
                Err(std::sync::mpsc::TryRecvError::Empty) => return,
                Err(_) => Err(anyhow::anyhow!("connection check interrupted")),
            };
            // Cancelling the overlay drops the receiver before any local write.
            let result = checked.and_then(|check| match check {
                StarlistenCheck::Connect(credentials) => {
                    credentials.save()?;
                    Ok("Connected · submission settings unchanged")
                }
                StarlistenCheck::Verified => Ok("Write access verified"),
            });
            let (title, message) = match result {
                Ok(message) => ("connection test", message.into()),
                Err(e) => ("connection failed", e.to_string()),
            };
            self.edit.auth = Some(AuthInput::StarlistenResult { title, message });
            return;
        }
        let pending = match self.edit.auth.as_mut() {
            Some(AuthInput::LastfmApproval { pending, last_try })
                if last_try.elapsed() >= Duration::from_secs(5) =>
            {
                *last_try = Instant::now();
                Some(pending.clone())
            }
            _ => None,
        };
        let Some(pending) = pending else { return };
        if let Ok(username) = crate::activity::complete_lastfm(&pending) {
            self.edit.auth = None;
            self.enable_scrobbler(crate::activity::Provider::Lastfm);
            self.note(if username.is_empty() {
                "Last.fm authenticated".into()
            } else {
                format!("Last.fm authenticated as {username}")
            });
        }
    }

    /// Open the filter box over the playlist, from wherever the focus is.
    ///
    /// Seeded with the filter in force, so pressing `/` again shows what the
    /// list is being narrowed by and lets it be edited rather than retyped.
    fn open_filter_box(&mut self) {
        self.panels.playlist = true;
        self.panels.focus = Focus::Playlist;
        self.over.settings = None;
        self.edit.typing = Some(starcore::input::TextInput::single().with_text(&self.edit.words));
    }

    /// Keys typed into the search line, before any table sees them.
    ///
    /// The same shape as the resume prompt's raw-key answer, and for the same
    /// reason: while a box is being typed into, `j` has to be a letter rather
    /// than a cursor move, and that cannot be expressed in a table keyed only
    /// on the key event.
    fn library_type(&mut self, k: starcore::crossterm::event::KeyEvent) -> bool {
        use starcore::crossterm::event::{KeyCode, KeyModifiers};
        let Some(lib) = &mut self.over.library else {
            return false;
        };
        if !lib.typing {
            return false;
        }
        let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
        match k.code {
            KeyCode::Char('u') if ctrl => lib.search.clear(),
            KeyCode::Char('w') if ctrl => {
                while lib.search.pop().is_some_and(|c| !c.is_whitespace()) {}
            }
            KeyCode::Char(c) if !ctrl => lib.search.push(c),
            KeyCode::Backspace => {
                lib.search.pop();
            }
            // Committed: the filter stays, the keys go back to the columns.
            KeyCode::Enter => {
                lib.typing = false;
                return true;
            }
            // Cancelled: the text and the filter both go.
            KeyCode::Esc => {
                lib.typing = false;
                lib.search.clear();
                lib.refilter();
                return true;
            }
            // Arrows still move the list, so you can filter, step to the one
            // you meant and carry on typing.
            _ => return false,
        }
        lib.refilter();
        true
    }

    /// Dropouts worth mentioning: the ones in the burst still going on.
    ///
    /// Clears itself once the audio has been clean for a while, so the warning
    /// is about the present rather than about something that happened once
    /// during a cold read at startup.
    fn dropouts_now(&mut self) -> u64 {
        // Long enough to cover a stutter that comes in bursts, short enough
        // that a settled player stops apologising for itself.
        const FORGET: Duration = Duration::from_secs(20);

        let total = self
            .player
            .state
            .underruns
            .load(std::sync::atomic::Ordering::Relaxed);
        match self.dropouts_at {
            Some((last, at)) => {
                if total > last {
                    self.dropouts_at = Some((total, Instant::now()));
                } else if at.elapsed() >= FORGET {
                    // Gone quiet. The next burst counts from here.
                    self.dropouts_at = None;
                    self.dropout_base = total;
                    return 0;
                }
                total - self.dropout_base
            }
            None if total > self.dropout_base => {
                self.dropouts_at = Some((total, Instant::now()));
                total - self.dropout_base
            }
            None => 0,
        }
    }

    /// What the playlist's header row says right now.
    fn playlist_header(&self) -> Vec<crate::ui::panels::header::Item> {
        if self.import.is_some() {
            // This is an inbox, not an editable playlist. Its ordering and
            // membership describe staging albums and are deliberately fixed.
            return vec![crate::ui::panels::header::Item::Close];
        }
        crate::ui::panels::header::playlist_words(
            self.queue.tagged.len(),
            self.queue.clipboard.len(),
        )
    }

    /// The rows a bulk action applies to, by index into `tracks`.
    ///
    /// The tags when there are any, otherwise the row under the cursor -- so
    /// `del` and `y` are useful without tagging anything first.
    fn acting_on(&self) -> Vec<usize> {
        if !self.queue.tagged.is_empty() {
            let mut v: Vec<usize> = self.queue.tagged.iter().copied().collect();
            v.sort_unstable();
            return v;
        }
        self.cursor_track().into_iter().collect()
    }

    /// Mark the row under the cursor, and step down.
    ///
    /// Stepping means tagging a run is `t t t` rather than `t j t j t`, which
    /// is the whole point of tagging rather than acting a row at a time.
    fn tag_row(&mut self) {
        let Some(track) = self.cursor_track() else {
            return;
        };
        if !self.queue.tagged.remove(&track) {
            self.queue.tagged.insert(track);
        }
        self.move_cursor(1);
    }

    fn clear_tags(&mut self) {
        let n = self.queue.tagged.len();
        self.queue.tagged.clear();
        if n > 0 {
            self.note(format!("{n} untagged"));
        }
    }

    fn copy_tagged(&mut self) {
        let want: std::collections::HashSet<usize> = self.acting_on().into_iter().collect();
        let q = self.player.queue.lock().unwrap();
        // In the order they were shown in, not storage order: copying a
        // scattered handful out of a grouped list and pasting it back in a
        // different order is not what anybody meant.
        self.queue.clipboard = q
            .view()
            .iter()
            .filter(|i| want.contains(i))
            .filter_map(|&i| q.tracks().get(i).cloned())
            .collect();
        drop(q);
        let n = self.queue.clipboard.len();
        self.note(match n {
            0 => "nothing to copy".into(),
            1 => "copied 1 track".into(),
            n => format!("copied {n} tracks"),
        });
    }

    fn paste_tagged(&mut self) {
        if self.queue.clipboard.is_empty() {
            return self.note("nothing copied".into());
        }
        let items = self.queue.clipboard.clone();
        let at = self.queue.cursor + 1;
        let uris: Vec<String> = items.iter().map(|t| t.uri.to_string()).collect();
        let done = match self.ask_session("paste-at", serde_json::json!({"at": at, "uris": uris})) {
            Some(Ok(n)) => n,
            Some(Err(e)) => return self.note(format!("the session would not take them: {e}")),
            None => self.player.queue.lock().unwrap().insert_at(at, items),
        };
        self.after_edit();
        self.note(format!("put {done} here"));
    }

    fn move_tagged(&mut self) {
        // Not `acting_on`: with nothing tagged that moves the cursor row to
        // where it already is -- a no-op that would still dirty the playlist
        // and put a `*` in the title nobody asked for.
        if self.queue.tagged.is_empty() {
            return self.note("nothing tagged \u{2014} t marks a row".into());
        }
        let want = self.acting_on();
        let at = self.queue.cursor;
        let rows: Vec<usize> = {
            let q = self.player.queue.lock().unwrap();
            want.iter().filter_map(|&t| q.view_position(t)).collect()
        };
        let n = match self.ask_session("move-to", serde_json::json!({"at": at, "rows": rows})) {
            Some(Ok(n)) => n,
            Some(Err(e)) => return self.note(format!("the session would not move them: {e}")),
            None => self.player.queue.lock().unwrap().move_to(&rows, at),
        };
        self.queue.tagged.clear();
        self.after_edit();
        self.note(format!("moved {n}"));
    }

    fn remove_tagged(&mut self) {
        let want = self.acting_on();
        if want.is_empty() {
            return;
        }
        // Protected only while something is actually playing -- the same test,
        // and the same reason, as the pin in `toggle_shuffle`. With no decoder
        // open there is no track to contradict, and refusing to delete row one
        // of a stopped queue is a rule nobody can see.
        let protect = self.player.state.state() != PlayState::Stopped;
        let (rows, asked, kept) = {
            let q = self.player.queue.lock().unwrap();
            let rows: Vec<usize> = want.iter().filter_map(|&t| q.view_position(t)).collect();
            let kept = protect && rows.contains(&q.view_cursor());
            (rows.clone(), rows.len(), kept)
        };
        let n = match self.ask_session("remove-at", serde_json::json!({"rows": rows})) {
            Some(Ok(n)) => n,
            Some(Err(e)) => return self.note(format!("the session would not remove them: {e}")),
            None => self.player.queue.lock().unwrap().remove(&rows, protect),
        };
        self.queue.tagged.clear();
        self.after_edit();
        self.note(match (n, kept) {
            (_, true) if n + 1 == asked && n == 0 => {
                "only the playing track was tagged, and it stays".into()
            }
            (n, true) => format!("removed {n} \u{b7} the playing track stays"),
            (n, _) => format!("removed {n}"),
        });
    }

    /// Remove the exact queue occurrence whose context menu was opened.
    ///
    /// The URI check matters for a follower: its owner can change the queue
    /// while the modal is open, and a stale row number must not remove a new
    /// track that happened to move into that position.
    fn remove_context_track(&mut self, source: QueueItem, view_index: usize) {
        let protect = self.player.state.state() != PlayState::Stopped;
        let (still_there, kept) = {
            let q = self.player.queue.lock().unwrap();
            let still_there = q
                .view()
                .get(view_index)
                .and_then(|&storage| q.tracks().get(storage))
                .is_some_and(|track| track.uri == source.uri);
            let kept = protect && q.view_cursor() == view_index;
            (still_there, kept)
        };
        if !still_there {
            return self.note("the queue changed; open the track menu again".into());
        }

        let rows = [view_index];
        let n = match self.ask_session("remove-at", serde_json::json!({"rows": rows})) {
            Some(Ok(n)) => n,
            Some(Err(e)) => return self.note(format!("the session would not remove it: {e}")),
            None => self.player.queue.lock().unwrap().remove(&rows, protect),
        };
        if n == 0 {
            return self.note(if kept {
                "the playing track stays".into()
            } else {
                "the track was not removed".into()
            });
        }

        let title = source
            .title
            .unwrap_or_else(|| source.uri.backing_path().to_owned());
        self.after_edit();
        self.note(format!("removed {title}"));
    }

    /// After anything that moved rows about.
    ///
    /// The tags go, rather than being filtered for range. Every edit rebuilds
    /// `tracks`, so a surviving index is a name for a different song -- keeping
    /// the in-range ones looks tidy and points them at the wrong rows.
    fn after_edit(&mut self) {
        self.queue.dirty = true;
        let len = self.player.queue.lock().unwrap().len();
        self.queue.cursor = self.queue.cursor.min(len.saturating_sub(1));
        self.queue.tagged.clear();
    }

    /// Ask the session to edit its rows, and say what it actually did.
    ///
    /// `None` when this window owns the queue and should edit it directly.
    /// Otherwise the answer comes from the session rather than from hope --
    /// the lesson of `enqueue`, where a window counted the tracks it had sent
    /// and reported them added while an older leader was refusing the verb.
    ///
    /// The revision goes with the request because a position is only
    /// meaningful at one, and a delete aimed at a list that has moved cannot
    /// be taken back.
    fn ask_session(&self, verb: &str, body: serde_json::Value) -> Option<Result<usize, String>> {
        let m = self.session.link.as_ref()?;
        let mut body = body;
        let revision = self.player.queue.lock().unwrap().revision();
        body["revision"] = revision.into();
        let reply = m.ask(&format!("{verb} {body}"));
        Some(match reply.as_deref().map(str::trim) {
            Some(r) => match r.parse::<usize>() {
                Ok(n) => Ok(n),
                Err(_) => Err(r.trim_start_matches("error: ").to_string()),
            },
            None => Err("the session did not answer".into()),
        })
    }

    /// Click to select, double click to play, wheel to scroll.
    ///
    /// No click-outside dismissal, unlike every overlay next door: the browser
    /// is a view rather than a modal, and there is no outside to click. `esc`
    /// closes it.
    fn library_mouse(&mut self, m: MouseEvent, area: Rect) {
        use crate::ui::panels::library::{hit, layout, Hit};
        let Some(lib) = &mut self.over.library else {
            return;
        };
        let l = layout(area, lib.focus);
        let (x, y) = (m.column, m.row);
        match m.kind {
            MouseEventKind::ScrollUp | MouseEventKind::ScrollDown => {
                let delta = if matches!(m.kind, MouseEventKind::ScrollUp) {
                    -3
                } else {
                    3
                };
                if let Hit::Row { column, .. } = hit(&l, x, y) {
                    lib.focus = column;
                }
                lib.step(delta);
            }
            MouseEventKind::Down(MouseButton::Left) => match hit(&l, x, y) {
                Hit::Row { column, row } => {
                    let row = lib.scroll(column) + row as usize;
                    let again = self.register_click(x, y);
                    if let Some(lib) = &mut self.over.library {
                        lib.select(column, row);
                    }
                    if again {
                        self.library_play();
                    }
                }
                Hit::Head(column) => lib.focus = column,
                Hit::Search => lib.typing = true,
                _ => {}
            },
            _ => {}
        }
    }

    /// Play what is selected. Filled in with the rest of stage 4.
    fn library_play(&mut self) {}

    /// Start the album worker, if there is an index for it to read.
    ///
    /// Best-effort throughout: without an index the panel simply says the
    /// track is not in the library, which is the truth.
    fn spawn_art(&mut self, vfs: Arc<crate::vfs::Vfs>) {
        // A remote library is browsed through a copy of its index, so that is
        // the one the art worker must read too -- the local one describes a
        // different library entirely.
        let index = match vfs.as_ref() {
            crate::vfs::Vfs::Remote(l) => crate::remote::index::local_copy(l.host()),
            crate::vfs::Vfs::Local { .. } => crate::paths::index_file(),
        };
        let Ok(index) = index else {
            return;
        };
        self.art = crate::library::art::Watcher::spawn(index, vfs, Arc::clone(&self.art_fetch));
    }

    fn with_player(
        player: Arc<Player>,
        items: Vec<QueueItem>,
        cfg: &crate::config::Config,
    ) -> Result<Self> {
        Self::build_player(player, items, cfg, false)
    }

    fn build_player(
        player: Arc<Player>,
        items: Vec<QueueItem>,
        cfg: &crate::config::Config,
        reviewing: bool,
    ) -> Result<Self> {
        player.set_queue_tracks(items);
        // Before anything asks the queue where it is. A resume looks its track
        // up by URI and jumps to it, and it has to jump into the order the
        // listener will actually see.
        {
            let mut q = player.queue.lock().unwrap();
            if cfg.playlist.group_by.eq_ignore_ascii_case("album") {
                q.set_grouping(Some(cfg.playlist.group_desc));
            }
            // Shuffle after the grouping: it overrides one rather than
            // replacing it, so the albums are there to come back to.
            q.set_shuffle(cfg.playlist.shuffle);
            q.set_repeat(match cfg.playlist.repeat.to_ascii_lowercase().as_str() {
                "all" => crate::playlist::queue::RepeatMode::All,
                "one" => crate::playlist::queue::RepeatMode::One,
                _ => crate::playlist::queue::RepeatMode::Off,
            });
        }
        player.set_crossfade(cfg.playlist.crossfade);
        player.set_volume(cfg.volume);
        // Handed over once: the decode thread reads it at each track boundary,
        // which is the only moment it can change without a step in the level.
        player.set_replaygain(cfg.rg.mode(), cfg.rg.preamp, cfg.rg.prevent_clipping);

        // Provider switches control submission; the history panel is merely a
        // view and may stay closed for the whole session.
        let activity = if reviewing {
            crate::activity::Handle::inactive()
        } else {
            crate::activity::Handle::spawn(network_scrobblers(cfg), player.vfs().index_path().ok())?
        };

        // Desktop integration is best-effort: no session bus means no MPRIS,
        // not a player that refuses to start.
        let mpris = if !reviewing && crate::mpris::session_bus_available() {
            crate::mpris::spawn(Arc::clone(&player), activity.control())
        } else {
            None
        };

        let theme_ids = builtin::selectable();
        let theme_index = theme_ids
            .iter()
            .position(|id| id.eq_ignore_ascii_case(&cfg.theme))
            .unwrap_or(0);
        let (theme, _) = builtin::resolve_named(&theme_ids[theme_index]);

        // Remote control is best-effort too.
        let ipc_stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let (import_release_tx, import_release_rx) = crossbeam_channel::bounded(1);
        let view = crate::view::shared();
        let ipc_path = if reviewing {
            None
        } else {
            crate::ipc::spawn_controlled(
                Arc::clone(&player),
                Arc::clone(&view),
                Arc::clone(&ipc_stop),
                activity.control(),
                import_release_tx.clone(),
            )
        };
        if let Some(p) = &ipc_path {
            tracing::info!("ipc listening on {}", p.display());
        }

        let sonic = if reviewing || player.vfs().is_remote() {
            None
        } else {
            player
                .vfs()
                .local_path("")
                .zip(player.vfs().index_path().ok())
                .map(|(root, index)| crate::sonic::Worker::spawn(root, index))
        };
        let discord = crate::discord::Handle::spawn(&cfg.discord, player.vfs().index_path().ok());

        let app = Self {
            media: None,
            player,
            activity,
            discord,
            mpris,
            ipc_stop,
            ipc_path,
            import_release_tx,
            import_release_rx,
            frontend_attached: true,
            native_window: false,
            import_window: None,
            last_track_revision: 0,
            last_state: PlayState::Stopped,
            panels: Panels {
                eq: cfg.ui.show_equalizer,
                album: cfg.ui.show_album,
                playlist: cfg.ui.show_playlist,
                history: cfg.ui.show_scrobbler,
                listens: Default::default(),
                help: false,
                picker: false,
                focus: if cfg.ui.show_playlist {
                    Focus::Playlist
                } else {
                    Focus::Player
                },
                responsive_focus: starcore::panes::Focus::new(Some(if cfg.ui.show_playlist {
                    Focus::Playlist
                } else {
                    Focus::Player
                })),
                cell_geometry: None,
                help_guide: help::guide(),
                last_area: Rect::default(),
                padding_x: cfg.ui.padding_x,
                padding_y: cfg.ui.padding_y,
            },
            look: Look {
                theme,
                system_theme_watch: Default::default(),
                ids: theme_ids,
                index: theme_index,
                theme_selection_until: None,
                glyphs: crate::ui::panels::player::Glyphs::default(),
                seek_style: crate::ui::panels::player::SeekStyle::parse(&cfg.ui.seek_style)
                    .unwrap_or_default(),
                seek_phase: 0.0,
                marquee: 0,
                last_marquee: Instant::now(),
            },
            art: None,
            art_uri: None,
            last_mpris_art_serial: 0,
            retrying: None,
            retry_phase: 0.0,
            graphics: crate::ui::graphics::Graphics::disabled(),
            buttons: crate::ui::graphics::Buttons::Auto,
            art_fetch: Arc::new(std::sync::atomic::AtomicBool::new(cfg.art.fetch)),
            art_viewer: cfg.art.viewer.clone(),
            // Whichever panel is open to be focused. A cursor in a panel that
            // is not on screen has nothing to move.
            dropouts_at: None,
            dropout_base: 0,
            // Built on the first frame: the queue's revision has already moved
            // past the zero this starts from.
            eq: EqState::from_config(cfg),
            vis: Visuals::from_config(cfg),
            edit: Editing::default(),
            over: Overlays {
                playlist_dir: cfg.playlist_dir.clone(),
                ..Overlays::default()
            },
            queue: QueueView {
                // Built on the first frame: the queue's revision has already
                // moved past the zero this starts from.
                items: Vec::new(),
                matched_count: 0,
                rows: playlist::Rows::default(),
                rows_from: (0, false, 0, None, 0),
                folded: std::collections::HashSet::new(),
                fold_gen: 0,
                cursor: 0,
                scroll: 0,
                group_desc: cfg.playlist.group_desc,
                tagged: Default::default(),
                clipboard: Vec::new(),
                dirty: false,
                name: DEFAULT_QUEUE_NAME.into(),
                source: None,
            },
            journey: JourneyUi {
                settings: crate::journey::Settings {
                    preset: crate::journey::Preset::parse(&cfg.journey.preset),
                    intensity: cfg.journey.intensity.clamp(0.0, 1.0),
                    artist_gap: cfg.journey.artist_gap,
                    artist_variety: cfg.journey.artist_variety.clamp(0.0, 1.0),
                    min_match: cfg.journey.min_match.clamp(0.0, 1.0),
                    seed: cfg.journey.seed.max(1),
                    ..crate::journey::Settings::default()
                },
                ..JourneyUi::default()
            },
            import: None,
            sonic,
            last_sonic_request: Instant::now(),
            bars: Scrollbars::new(),
            session: Sharing {
                link: None,
                uri: String::new(),
                revision: u64::MAX,
                group: false,
                arranged: false,
                bands: Vec::new(),
                their_view: 0,
                shared: view,
                share: crate::view::Share::parse(&cfg.session.share),
                seen: 0,
                last: crate::view::View::default(),
                joining: None,
            },
            saving: Saving {
                pending: std::collections::BTreeMap::new(),
                saved: Remembered::from_config(cfg),
                last_written: Instant::now(),
                filter_dirty: false,
            },
            fx: Effects::from_config(cfg),

            last_frame: Instant::now(),
            quit: false,
            status: None,
            audio_output: None,
        };
        // The curve is only a setting until it reaches the audio thread.
        let mut app = app;
        app.apply_eq();
        Ok(app)
    }

    /// Supply the playlists the picker offers. Opening straight onto the picker
    /// when nothing else was asked for is the point of the whole feature.
    /// Follow another running instance instead of owning the audio device.
    pub fn set_mirror(&mut self, m: Mirror) {
        self.session.link = Some(m);
        self.session.revision = u64::MAX;
        // A mirror has nothing of its own to resume or choose.
        self.over.resume = None;
        self.panels.picker = false;
    }

    pub fn is_mirror(&self) -> bool {
        self.session.link.is_some()
    }

    /// Route a command to whichever side actually owns playback.
    fn command(&self, c: &Command, remote: &str) {
        match &self.session.link {
            Some(m) => m.send(remote),
            None => self.player.send(match c {
                Command::PlayIndex(i) => Command::PlayIndex(*i),
                Command::ReplaceQueueAndPlay { tracks, index } => Command::ReplaceQueueAndPlay {
                    tracks: tracks.clone(),
                    index: *index,
                },
                Command::Pause => Command::Pause,
                Command::Resume => Command::Resume,
                Command::TogglePause => Command::TogglePause,
                Command::Stop => Command::Stop,
                Command::Next => Command::Next,
                Command::Prev => Command::Prev,
                Command::SeekTo(v) => Command::SeekTo(*v),
                Command::SeekBy(v) => Command::SeekBy(*v),
                Command::AudioRelay(v) => Command::AudioRelay(*v),
                Command::AudioFinished(epoch) => Command::AudioFinished(*epoch),
                Command::Quit => Command::Quit,
            }),
        }
    }

    /// Button intent is explicit: a second Play press cannot queue a Pause
    /// while the first request is still waiting on storage or the audio worker.
    fn play(&mut self) {
        if self.player.state.is_loading() {
            return;
        }
        match self.player.state.state() {
            PlayState::Stopped => self.play_track_at_cursor(),
            PlayState::Paused => self.command(&Command::Resume, "play"),
            PlayState::Playing => {}
        }
    }

    fn pause(&self) {
        self.command(&Command::Pause, "pause");
    }

    fn play_pause(&mut self) {
        if self.player.state.is_loading() {
            return;
        }
        if self.player.state.state() == PlayState::Playing {
            self.pause();
        } else {
            self.play();
        }
    }

    /// The instance that owned the session has gone. Try to become it.
    ///
    /// Every surviving window notices at the same moment and races to bind the
    /// socket. Exactly one can, so that is the whole election -- no protocol,
    /// no negotiation. The losers find the winner and follow it instead.
    ///
    /// The winner already holds a full copy of the queue and the view, so
    /// there is nothing to reload: it seeds itself from what it was already
    /// showing, which is milliseconds old rather than the five seconds the
    /// session file would be.
    fn take_over(&mut self) {
        let path = crate::ipc::spawn_controlled(
            Arc::clone(&self.player),
            Arc::clone(&self.session.shared),
            Arc::clone(&self.ipc_stop),
            self.activity.control(),
            self.import_release_tx.clone(),
        );
        let Some(path) = path else {
            // Somebody else got there first. Follow them.
            self.session.link = crate::mirror::Mirror::connect();
            if self.session.link.is_none() {
                self.note("the session has gone".into());
            }
            return;
        };

        // Where the music had got to, as of the last frame.
        let uri = self.session.uri.clone();
        let at = self.player.state.position_secs();
        let was_playing = self.player.state.state() == PlayState::Playing;

        self.ipc_path = Some(path);
        self.session.link = None;
        // The view was the other instance's copy; from here it is ours.
        self.session.seen = 0;

        let track = {
            let q = self.player.queue.lock().unwrap();
            let wanted = crate::playlist::uri::TrackUri::parse(&uri);
            q.tracks().iter().position(|t| t.uri == wanted)
        };
        match track {
            Some(i) if !uri.is_empty() => {
                self.player.send(Command::PlayIndex(i));
                self.player
                    .send(Command::SeekTo(crate::session::resume_position(at)));
                if !was_playing {
                    self.player.send(Command::Pause);
                }
                self.note("picked up the session where it was left".into());
            }
            _ => self.note("picked up the session".into()),
        }
    }

    /// Put a playlist into the session, whoever owns it.
    fn load_playlist_into_session(&mut self, path: &std::path::Path) {
        let name = path
            .file_stem()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "playlist".into());
        match crate::load_playlist(path) {
            Ok(items) if !items.is_empty() => {
                let n = items.len();
                if self.owns(&format!("load-playlist {}", path.display())) {
                    self.player.set_queue_tracks(items);
                }
                self.queue.name = name.clone();
                self.queue.source = Some(path.to_path_buf());
                self.panels.playlist = true;
                self.reset_playlist_filter();
                self.note(format!("{name} \u{2014} {n} tracks"));
            }
            Ok(_) => self.note(format!("{name} is empty")),
            Err(e) => self.note(format!("{name}: {e}")),
        }
    }

    /// A playlist named on the command line, waiting on the question above.
    pub fn ask_about(&mut self, path: std::path::PathBuf) {
        self.session.joining = Some(path);
        self.open_overlay(Focus::Playlist, Overlay::Joining);
    }

    /// The view as this window currently has it.
    fn view_now(&self) -> crate::view::View {
        let mut folded: Vec<String> = self.queue.folded.iter().cloned().collect();
        folded.sort();
        crate::view::View {
            filter: Some(self.edit.words.clone()),
            playlist_name: self.queue.name.clone(),
            playlist_path: self
                .queue
                .source
                .as_ref()
                .map(|p| p.display().to_string())
                .unwrap_or_default(),
            // By URI: two windows agree on the track, not on where it sits.
            cursor: self
                .cursor_track()
                .and_then(|t| {
                    self.player
                        .queue
                        .lock()
                        .unwrap()
                        .tracks()
                        .get(t)
                        .map(|i| i.uri.to_string())
                })
                .unwrap_or_default(),
            folded,
            show_album: self.panels.album,
            show_equalizer: self.panels.eq,
            show_playlist: self.panels.playlist,
            show_scrobbler: self.panels.history,
            revision: 0,
        }
    }

    /// Take on a view another window published.
    fn adopt_view(&mut self, v: &crate::view::View) {
        if !v.playlist_name.is_empty() {
            self.queue.name = v.playlist_name.clone();
        }
        self.queue.source =
            (!v.playlist_path.is_empty()).then(|| std::path::PathBuf::from(&v.playlist_path));
        if let Some(filter) = v.filter.as_ref().filter(|f| **f != self.edit.words) {
            self.edit.words.clone_from(filter);
            self.saving.filter_dirty = true;
            self.filter_changed();
        }
        self.queue.folded = v.folded.iter().cloned().collect();
        self.queue.fold_gen = self.queue.fold_gen.wrapping_add(1);
        // Panel *intent*. Whether a panel actually appears is still decided by
        // this terminal's own size in `regions`, so a window too small for the
        // playlist does not close it everywhere.
        self.panels.album = v.show_album;
        self.panels.eq = v.show_equalizer;
        self.panels.playlist = v.show_playlist;
        self.panels.history = v.show_scrobbler;
        if !v.cursor.is_empty() {
            let wanted = crate::playlist::uri::TrackUri::parse(&v.cursor);
            let q = self.player.queue.lock().unwrap();
            let at = q
                .tracks()
                .iter()
                .position(|t| t.uri == wanted)
                .and_then(|t| q.view_position(t));
            drop(q);
            if let Some(at) = at {
                self.queue.cursor = at;
            }
        }
    }

    /// Keep this window and the others showing the same thing.
    ///
    /// Two questions in order. Has *this* window changed anything since the
    /// last time we looked? Then it is the authority and publishes. Otherwise,
    /// has anyone else? Then it follows.
    ///
    /// Asking in that order is what stops two windows fighting: a window only
    /// ever publishes a change it actually made, so a stale copy cannot argue
    /// its way back over a newer one.
    fn sync_view(&mut self) {
        if self.session.share == crate::view::Share::Playback {
            return;
        }
        let mine = self.view_now();

        // A window that has just opened has nothing to say yet. It arrives
        // with its cursor at the top and every panel as its config left them,
        // and without this it would publish all of that over whatever the
        // other windows were looking at -- opening a second window would yank
        // the first one back to the first track.
        if self.session.seen == 0 {
            let theirs = match &self.session.link {
                None => Some(self.session.shared.lock().unwrap().clone()),
                Some(m) => m.view(),
            };
            match theirs {
                Some(theirs) if theirs.revision > 0 => {
                    self.session.seen = theirs.revision;
                    self.adopt_view(&theirs);
                    self.session.last = self.view_now();
                    return;
                }
                // Nothing to join: this window is the first, and what it has
                // is the session's view from now on.
                _ => {}
            }
        }

        // Something changed here.
        if mine.differs(&self.session.last) {
            self.session.seen = match &self.session.link {
                None => crate::view::publish(&self.session.shared, &mine),
                Some(m) => {
                    if let Ok(body) = serde_json::to_string(&mine) {
                        m.send(&format!("set-view {body}"));
                    }
                    // The owner decides the revision; this is what we expect it
                    // to become, and a mismatch simply means another window got
                    // in first and we adopt on the next frame.
                    self.session.seen + 1
                }
            };
            self.session.last = mine;
            return;
        }

        // Nothing changed here. Has it elsewhere?
        let elsewhere = match &self.session.link {
            None => {
                // One guard, taken once. Locking again inside the `then` is a
                // deadlock: the guard from the condition is a temporary that
                // lives to the end of the statement, and this mutex is not
                // reentrant. It wedged the whole instance -- the socket thread
                // blocked on the same lock, so it stopped answering too.
                let held = self.session.shared.lock().unwrap();
                (held.revision != self.session.seen).then(|| held.clone())
            }
            Some(m) => (self.session.their_view != self.session.seen)
                .then(|| m.view())
                .flatten(),
        };
        if let Some(theirs) = elsewhere {
            self.session.seen = theirs.revision;
            self.adopt_view(&theirs);
            self.session.last = self.view_now();
        }
    }

    /// Is the session's list actually in album order?
    ///
    /// Asked of whichever instance owns it. A window that is following another
    /// renders the order it was handed rather than sorting again -- it does not
    /// know about a hand-made arrangement, so its own sort could disagree with
    /// the list it is showing.
    fn session_grouped(&self) -> bool {
        match &self.session.link {
            Some(_) => self.session.group,
            None => self.player.queue.lock().unwrap().grouped_now(),
        }
    }

    /// Does this instance own the session, and if not, ask the one that does.
    ///
    /// Returns true when the change should be made here. The single place that
    /// decides, so a mutation cannot be written to happen locally *and* be
    /// sent -- which is the shape the old `command` had, and how a volume
    /// change came to resume a paused player.
    #[must_use]
    fn owns(&self, remote: &str) -> bool {
        match &self.session.link {
            Some(m) => {
                m.send(remote);
                false
            }
            None => true,
        }
    }

    /// Tell the instance being mirrored, and nobody else.
    ///
    /// For the settings that never went through the command channel in the
    /// first place -- volume is a mutex the decode thread reads per buffer --
    /// so there is no local command to pair with the remote one.
    fn remote(&self, req: &str) {
        if let Some(m) = &self.session.link {
            m.send(req);
        }
    }

    /// Pull the leader's state into the local structures the UI already reads.
    ///
    /// Writing into the same PlayerState and Queue means every panel works
    /// unchanged; nothing in the rendering path knows whether it is looking at
    /// local playback or somebody else's.
    fn poll_mirror(&mut self) {
        let Some(m) = &self.session.link else { return };
        let Some(st) = m.poll() else {
            if !m.alive() {
                self.take_over();
            }
            return;
        };

        // Do not acknowledge a revision until its queue arrived. A failed
        // fetch must retry, and local sort settings must never reorder it.
        let changed = st.revision != self.session.revision;
        if changed {
            let Some(items) = m.queue() else { return };
            self.player.queue.lock().unwrap().follow_snapshot(
                items,
                &st,
                st.group_desc.unwrap_or(self.queue.group_desc),
            );
            self.session.revision = st.revision;
            self.queue.fold_gen = self.queue.fold_gen.wrapping_add(1);
            self.queue.tagged.clear();
        }

        use std::sync::atomic::Ordering::Relaxed;
        let s = &self.player.state;
        s.playing.store(st.state != "stopped", Relaxed);
        s.paused.store(st.state == "paused", Relaxed);
        s.loading.store(st.loading, Relaxed);
        // Store the real rate, zero included: the technical line hides itself
        // when nothing is playing, and clamping to 1 made it read "0.0 kHz".
        s.sample_rate.store(st.rate, Relaxed);
        s.bit_depth.store(st.depth, Relaxed);
        s.channels.store(st.channels.max(1), Relaxed);
        s.bitrate_kbps.store(st.bitrate_kbps, Relaxed);
        s.codec.store(std::sync::Arc::new(st.codec.clone()));
        s.bit_perfect.store(st.bit_perfect, Relaxed);
        // Positions are held in frames, so a rate is still needed for the
        // conversion even before the leader reports one.
        let rate = if st.rate > 0 { st.rate } else { 44_100 };
        s.position_frames
            .store((st.position * rate as f64) as u64, Relaxed);
        s.buffered_frames
            .store((st.buffered * rate as f64) as u64, Relaxed);
        s.duration_frames
            .store((st.duration * rate as f64) as u64, Relaxed);
        self.player.set_volume(st.volume);
        self.player.set_crossfade(st.crossfade);

        self.session.uri = st.uri.clone();
        self.session.group = st.group;
        self.session.arranged = st.arranged;
        if let Some(desc) = st.group_desc {
            self.queue.group_desc = desc;
        }
        self.session.their_view = st.view_revision;

        if !st.bands.is_empty() {
            self.session.bands = st.bands.clone();
        }

        if st.index >= 0 {
            self.player
                .queue
                .lock()
                .unwrap()
                .set_view_cursor(st.index as usize);
        }
        if changed {
            self.refresh_settings();
        }
    }

    pub fn set_playlists(&mut self, playlists: Vec<PlaylistEntry>) {
        self.panels.picker = !playlists.is_empty();
        self.over.playlists = playlists;
    }

    /// Offer a previous session. Takes precedence over the playlist picker,
    /// since resuming answers the same question the picker asks.
    pub fn offer_resume(&mut self, s: Session) {
        if !s.worth_resuming() {
            return;
        }
        self.panels.picker = false;
        self.over.resume_playlist_available = s.playlist_available();
        self.over.resume = Some(s);
    }

    /// Remember which file the queue came from, and what it is called.
    ///
    /// Both, because a playlist named on the command line used to leave the
    /// panel titled `queue` -- the name is only set on the paths that go
    /// through the picker or a resume. Anything keyed on the name, saving
    /// included, would then be talking about the wrong thing.
    pub fn set_source_playlist(&mut self, p: Option<PathBuf>) {
        if let Some(name) = p.as_ref().and_then(|p| p.file_stem()) {
            self.queue.name = name.to_string_lossy().into_owned();
        }
        self.queue.source = p;
    }

    pub fn set_import_mode(
        &mut self,
        staging: PathBuf,
        library: PathBuf,
        quarantine: PathBuf,
        albums: Vec<crate::library::import::Album>,
    ) {
        // App::new normally assumes that its local root belongs to the main
        // index. In import mode the root is the staging directory instead:
        // point cover lookup at its private index and never let background
        // sonic analysis pair staged paths with rows in the permanent DB.
        self.sonic = None;
        if let Ok(index) = crate::paths::import_index_file() {
            self.art = crate::library::art::Watcher::spawn(
                index,
                Arc::clone(self.player.vfs()),
                Arc::clone(&self.art_fetch),
            );
        }
        self.import = Some(ImportMode {
            checked: Default::default(),
            batch: None,
            staging,
            library,
            quarantine,
            albums,
            pending: None,
            running: None,
            outcome: None,
            operation: None,
            active_uris: Vec::new(),
        });
        let mut queue = self.player.queue.lock().unwrap();
        queue.set_shuffle(false);
        queue.set_grouping(Some(false));
        drop(queue);
        let layout = ImportPanels::load();
        self.panels.eq = layout.equalizer;
        self.panels.album = layout.album;
        self.panels.history = layout.activity;
        self.panels.playlist = layout.playlist;
        self.panels.focus = if layout.playlist {
            Focus::Playlist
        } else {
            Focus::Player
        };
        self.queue.name = "IMPORT · oldest first".into();
        self.queue.source = None;
        self.queue.cursor = 0;
        self.queue.scroll = 0;
    }

    /// Handle a key while the resume prompt is up.
    ///
    /// Returns true when the key was consumed. Anything unrecognised declines
    /// and falls through, so a press of `space` starts playing rather than
    /// being swallowed by a prompt the user has already answered by acting.
    fn answer_resume(&mut self, k: starcore::crossterm::event::KeyEvent) -> bool {
        use starcore::crossterm::event::KeyCode;
        match k.code {
            KeyCode::Enter | KeyCode::Char('y') | KeyCode::Char('Y') => {
                self.accept_resume();
                true
            }
            KeyCode::Char('n') | KeyCode::Char('N') | KeyCode::Esc => {
                self.decline_resume();
                true
            }
            KeyCode::Char('q') => {
                self.quit = true;
                true
            }
            _ => {
                self.decline_resume();
                false
            }
        }
    }

    /// Load the offered session and pick up where it stopped.
    fn accept_resume(&mut self) {
        let Some(s) = self.over.resume.take() else {
            return;
        };

        // A filtered Gravity list is its own queue, not a view permutation of
        // the source. Rebuild it from its compact URI sequence before looking
        // for the playing track.
        let mut restored = None;
        if !s.journey_tracks.is_empty() {
            let mut items: Vec<QueueItem> = s
                .journey_tracks
                .iter()
                .map(|uri| QueueItem::new(crate::playlist::uri::TrackUri::parse(uri)))
                .collect();
            crate::enrich_from_index(&mut items);
            self.player.set_queue_tracks(items);
            self.queue.name = s.playlist_name.clone();
            self.queue.source = None;
            restored = Some(true);
        } else if let Some(path) = resume_playlist_path(&s, &self.over.playlists) {
            match crate::load_playlist(&path) {
                Ok(items) if !items.is_empty() => {
                    self.player.set_queue_tracks(items);
                    self.queue.name = s.playlist_name.clone();
                    self.queue.source = Some(path);
                    restored = Some(true);
                }
                _ => restored = Some(false),
            }
        } else if !s.playlist_name.is_empty() && s.playlist_name != DEFAULT_QUEUE_NAME {
            restored = Some(false);
        }

        let mut journey_restored = None;
        {
            let mut q = self.player.queue.lock().unwrap();
            // Match on the URI rather than the stored index: the playlist may
            // have been edited since, and resuming into the wrong track is
            // worse than resuming to the top.
            let found = q
                .tracks()
                .iter()
                .position(|t| t.uri.to_string() == s.uri)
                .or(Some(s.index).filter(|i| *i < q.len()));
            if let Some(i) = found {
                q.jump_to(i);
            }
            if q.shuffled() != s.shuffle {
                q.set_shuffle(s.shuffle);
            }
            if let Some(order) =
                restored_journey_order(q.tracks(), &s.journey_order, s.journey_source_hash)
            {
                if q.set_journey_order(order.clone()) {
                    journey_restored = Some(order);
                }
            }
        }

        // The view comes back with the music. Folding is remembered by album
        // title, so it lands on the same records even if the playlist has been
        // edited since -- which is the whole reason it is not stored by row.
        self.edit.typing = None;
        self.edit.words.clone_from(&s.filter);
        self.edit.gen = self.edit.gen.wrapping_add(1);
        self.queue.folded = s.folded.iter().map(|t| t.to_lowercase()).collect();
        self.queue.fold_gen = self.queue.fold_gen.wrapping_add(1);
        if !s.album_order.is_empty() {
            let order: Vec<String> = s.album_order.iter().map(|t| t.to_lowercase()).collect();
            self.player.queue.lock().unwrap().set_manual_order(order);
        }
        if let Some(order) = journey_restored {
            self.journey.settings.preset = crate::journey::Preset::parse(&s.journey_preset);
            self.journey.reasons = order
                .into_iter()
                .map(|track| (track, format!("restored {} journey", s.journey_preset)))
                .collect();
        }

        self.player.set_volume(s.volume);
        if !s.view_only {
            if let Some(i) = self.player.queue.lock().unwrap().current_index() {
                self.player.send(Command::PlayIndex(i));
            }
            // Seek once the track is open. The command bus is ordered, so this
            // lands after the track change rather than racing it.
            self.player
                .send(Command::SeekTo(session::resume_position(s.position)));
            self.player.send(Command::Pause);
        }
        // A filtered view can select a different song from the one playing.
        // Restore its cursor and let the row model resolve hidden tracks.
        let playing = self.player.queue.lock().unwrap().view_cursor();
        let len = self.player.queue.lock().unwrap().len();
        let target = if s.filter.is_empty() {
            playing
        } else {
            s.cursor
        };
        self.queue.cursor = target.min(len.saturating_sub(1));
        self.queue.scroll = usize::MAX;
        // Say when the playlist could not be brought back. Resuming the track
        // into whatever queue happened to be built is defensible, but doing it
        // silently leaves the user looking at the whole library wondering what
        // happened to their playlist.
        self.note(match restored {
            Some(false) => format!(
                "resumed the track, but \"{}\" is gone — showing the library",
                s.playlist_name
            ),
            _ => format!("resumed — {}", s.describe()),
        });
    }

    fn decline_resume(&mut self) {
        self.over.resume = None;
        session::Session::clear();
        // Fall through to the ordinary starting point.
        self.panels.picker = !self.over.playlists.is_empty();
    }

    /// Capture the current state, if there is anything worth capturing.
    fn snapshot(&self) -> Option<Session> {
        let view_only = self.player.state.state() == PlayState::Stopped;
        if view_only && self.edit.words.is_empty() {
            return None;
        }
        let q = self.player.queue.lock().unwrap();
        let item = q.current()?.clone();
        let index = q.current_index()?;
        let (shuffle, repeat, total) = (q.shuffled(), q.repeat(), q.len());
        let q_manual = q.manual_order().to_vec();
        let q_journey = if self.journey.reasons.is_empty() {
            Vec::new()
        } else {
            q.view().to_vec()
        };
        let q_journey_source_hash = if q_journey.is_empty() {
            0
        } else {
            journey_source_hash(q.tracks())
        };
        let q_journey_tracks = if self.journey.reasons.is_empty() || self.queue.source.is_some() {
            Vec::new()
        } else {
            q.view()
                .iter()
                .filter_map(|&track| q.tracks().get(track))
                .map(|item| item.uri.to_string())
                .collect()
        };
        drop(q);

        Some(Session {
            playlist: self.queue.source.clone(),
            playlist_name: self.queue.name.clone(),
            index,
            total,
            position: self.player.state.position_secs(),
            duration: self.player.state.duration_secs(),
            artist: item.artist.clone().unwrap_or_default(),
            title: item.title.clone().unwrap_or_default(),
            uri: item.uri.to_string(),
            shuffle,
            repeat: repeat.to_string(),
            volume: self.player.volume(),
            cursor: self.queue.cursor,
            filter: self.edit.words.clone(),
            view_only,
            album_order: q_manual,
            journey_order: q_journey,
            journey_source_hash: q_journey_source_hash,
            journey_preset: self.journey.settings.preset.label().to_string(),
            journey_tracks: q_journey_tracks,
            folded: {
                // Sorted, so a session file does not churn between saves for
                // no reason anyone can see.
                let mut v: Vec<String> = self.queue.folded.iter().cloned().collect();
                v.sort();
                v
            },
            saved_at: crate::library::db::now_secs(),
        })
    }

    /// Save periodically, so a crash or a closed terminal loses little.
    fn save_session(&mut self, force: bool) {
        // The import inbox is a disposable view over a staging directory. It
        // must never replace the listener's resumable library/playlist state.
        if self.import.is_some() {
            return;
        }
        if self.over.resume.is_some() {
            return;
        }
        if !force
            && !self.saving.filter_dirty
            && self.saving.last_written.elapsed() < Duration::from_secs(5)
        {
            return;
        }
        self.saving.last_written = Instant::now();
        self.flush_settings();
        let filter_changed = std::mem::take(&mut self.saving.filter_dirty);
        if let Some(s) = self.snapshot() {
            let _ = s.save();
        } else if filter_changed && self.edit.words.is_empty() {
            // Clearing a stopped filter must not bring it back on next launch.
            if let Some(mut saved) = Session::load().filter(|s| {
                !s.filter.is_empty()
                    && s.playlist == self.queue.source
                    && s.playlist_name == self.queue.name
            }) {
                if saved.view_only {
                    Session::clear();
                } else {
                    saved.filter.clear();
                    let _ = saved.save();
                }
            }
        }
    }

    // A search belongs to the previous queue. Only reset it after a
    // successful load, so cancelling the picker preserves the current view.
    fn reset_playlist_filter(&mut self) {
        self.saving.filter_dirty |= !self.edit.words.is_empty();
        self.edit.words.clear();
        self.edit.typing = None;
        self.filter_changed();
    }

    fn load_selected_playlist(&mut self) {
        let Some(entry) = self.over.playlists.get(self.over.picker_cursor) else {
            return;
        };
        let (path, name) = (entry.path.clone(), entry.name.clone());
        match crate::load_playlist(&path) {
            Ok(items) if !items.is_empty() => {
                let n = items.len();
                // The queue belongs to whichever instance owns the session; the
                // name and the path travel with the view either way.
                if self.owns(&format!("load-playlist {}", path.display())) {
                    self.player.set_queue_tracks(items);
                }
                self.queue.name = name.clone();
                // Loading a playlist you cannot see is not loading it.
                self.panels.playlist = true;
                // Remember where it came from, or the session saved from here
                // has no playlist to resume into and falls back to the whole
                // library. The picker is how a playlist is normally chosen, so
                // this was every session started the ordinary way.
                self.queue.source = Some(path);
                self.reset_playlist_filter();
                self.panels.picker = false;
                self.note(format!("{name} — {n} tracks"));
            }
            Ok(_) => self.note(format!("{name} is empty")),
            Err(e) => self.note(format!("{name}: {e}")),
        }
    }

    /// Back to the whole library, in the order the player opened on.
    ///
    /// The way out of a playlist, a timeline or an artist list without
    /// quitting. Rebuilt from the index rather than remembered from startup,
    /// so a rescan since then is reflected, and put into the session the same
    /// way a picked playlist is, so every window follows.
    fn load_library(&mut self) {
        let items = self
            .player
            .vfs()
            .index_path()
            .and_then(|index| crate::library_queue(&index));
        match items {
            Ok(items) if !items.is_empty() => {
                let n = items.len();
                if self.owns("load-library") {
                    self.player.set_queue_tracks(items);
                }
                self.journey.reasons.clear();
                self.queue.name = DEFAULT_QUEUE_NAME.into();
                self.queue.source = None;
                self.queue.dirty = false;
                self.panels.playlist = true;
                self.panels.picker = false;
                self.queue.cursor = 0;
                self.queue.scroll = 0;
                self.note(format!("the whole library \u{2014} {n} tracks"));
            }
            Ok(_) => self.note("the library index is empty \u{2014} run `staramp scan`".into()),
            Err(e) => self.note(format!("cannot read the library index: {e}")),
        }
    }

    fn move_picker(&mut self, delta: i32) {
        if self.over.playlists.is_empty() {
            return;
        }
        let n = self.over.playlists.len() as i64;
        self.over.picker_cursor =
            ((self.over.picker_cursor as i64 + delta as i64).clamp(0, n - 1)) as usize;
    }

    pub fn run(&mut self) -> Result<()> {
        let mut term = term::init()?;
        let result = self.event_loop(&mut term);
        term::restore()?;
        self.shutdown();
        result
    }

    /// Release the socket here rather than leaving it to the IPC thread, which
    /// otherwise races process exit and loses. A leftover socket is recovered
    /// from on the next start, but leaving one behind is still untidy.
    fn shutdown(&mut self) {
        self.discord.shutdown();
        if let Some(job) = self.import.as_mut().and_then(|mode| mode.running.take()) {
            // Do not terminate a filesystem transaction between installation,
            // indexing and removal of its staging source on graceful exit.
            let _ = job.thread.join();
        }
        if !self.is_mirror() {
            self.save_session(true);
        }
        // Even a mirror has settings of its own -- its theme, its panels --
        // and they are not the leader's to hold.
        self.flush_settings();
        self.ipc_stop
            .store(true, std::sync::atomic::Ordering::Relaxed);
        if let Some(p) = self.ipc_path.take() {
            let _ = std::fs::remove_file(p);
        }
    }

    fn tick_player(&mut self) {
        self.poll_server();
        if let Some(child) = &mut self.import_window {
            match child.try_wait() {
                Ok(None) => {}
                result => {
                    self.import_window = None;
                    if !matches!(result, Ok(Some(status)) if status.success()) {
                        self.note(
                            "Import review failed. Check the library and inbox folders.".into(),
                        );
                    }
                }
            }
        }
        if let Some(theme) = self
            .look
            .system_theme_watch
            .poll(&self.look.ids[self.look.index], Instant::now())
        {
            self.look.theme = theme;
        }
        while let Ok(reply) = self.import_release_rx.try_recv() {
            let idle = !self.frontend_attached
                && !self.is_mirror()
                && self.player.state.state() != PlayState::Playing
                && !self.player.state.is_loading()
                && !self
                    .import
                    .as_ref()
                    .is_some_and(|mode| mode.running.is_some() || mode.pending.is_some());
            // A timed-out launcher must not shut down the player later.
            if idle && reply.try_send(true).is_ok() {
                self.quit = true;
            } else {
                let _ = reply.try_send(false);
            }
        }
        let now = Instant::now();
        let dt = now.duration_since(self.last_frame).as_secs_f32().min(0.25);
        self.last_frame = now;

        if self.vis.mode != VisMode::Off {
            let cached = crate::audio::relay::cache_mode();
            let (epoch, position) = if cached {
                (
                    crate::audio::relay::current_epoch(),
                    crate::audio::relay::played(),
                )
            } else {
                (
                    self.player
                        .state
                        .track_revision
                        .load(std::sync::atomic::Ordering::Relaxed),
                    (self.player.state.position_secs() * 1_000_000.0) as u64,
                )
            };
            let active = self.vis.playback_clock.active(
                epoch,
                position,
                self.player.state.state() == PlayState::Playing,
                // Relay starvation describes the download, not the local DAC.
                // In cache mode its reported played-frame clock is authoritative.
                !cached && self.session.link.is_none() && self.player.state.is_loading(),
                now,
            );
            let has_samples = if crate::audio::relay::cache_mode() {
                self.player.tap.read_cached(
                    crate::audio::relay::current_epoch(),
                    crate::audio::relay::played(),
                    &mut self.vis.tap_buf,
                )
            } else {
                self.player.tap.read(&mut self.vis.tap_buf)
            };
            if !active {
                self.vis.tap_buf.fill(0.0);
                self.vis.wave.fill(0.0);
                let silence = vec![0.0; self.vis.meters.bars().len()];
                self.vis.meters.clear();
                self.player.publish_bands(&silence);
            } else if has_samples {
                if self.vis.mode.uses_fluid() {
                    self.feed_fluid(dt);
                    self.vis.meters.update(self.vis.fluid.bands(), dt);
                    self.player.publish_bands(self.vis.fluid.bands());
                } else {
                    self.vis.analyzer.analyze(&self.vis.tap_buf, dt);
                    self.vis.meters.update(self.vis.analyzer.bands(), dt);
                    // Publish for any instance mirroring this one.
                    self.player.publish_bands(self.vis.analyzer.bands());
                }
                if self.vis.mode.needs_waveform() {
                    // The trace modes want the newest samples, not a
                    // spectrum.
                    let n = self.vis.wave.len().min(self.vis.tap_buf.len());
                    self.vis.wave[..n]
                        .copy_from_slice(&self.vis.tap_buf[self.vis.tap_buf.len() - n..]);
                }
            } else if !self.session.bands.is_empty() {
                // A window following another has no audio of its own --
                // its player is detached and its tap never fills -- so the
                // spectrum arrives over the socket instead. The leader has
                // been sending it all along; this is where it is used.
                //
                // The count is the leader's, taken from the leader's width.
                // `Meters::update` resizes when it changes and the panel
                // resamples to its own bar count, so two windows of
                // different widths both draw a full spectrum.
                self.vis.meters.update(&self.session.bands.clone(), dt);
            }
        }
        self.advance_seek_phase(dt);
        self.advance_retry_phase(dt);
        self.vis.onset.feed(self.vis.analyzer.bands(), dt);
        self.advance_effects(dt);

        if now.duration_since(self.look.last_marquee) >= MARQUEE_STEP {
            self.look.marquee = self.look.marquee.wrapping_add(1);
            self.look.last_marquee = now;
        }

        self.poll_mirror();
        // The audio worker recompiles on device-rate changes. Keep the graph
        // at that same rate without requiring the user to reload the profile.
        let rate = self.eq_sample_rate();
        if rate != self.eq.compiled_rate {
            self.eq.recompile(rate);
        }
        self.poll_import();
        self.sync_view();
        self.check_track_change();
        let activity_state = self.player.state.state();
        if activity_state == PlayState::Stopped
            && now.duration_since(self.last_sonic_request) >= Duration::from_secs(10)
        {
            if let Some(worker) = &self.sonic {
                worker.request_idle(1);
            }
            self.last_sonic_request = now;
        }
        let activity_revision = self
            .player
            .state
            .track_revision
            .load(std::sync::atomic::Ordering::Relaxed);
        let activity_item = self.player.current_item();
        let activity_position = self.player.state.position_secs();
        let activity_duration = self.player.state.duration_secs();
        self.activity.observe(
            !self.is_mirror() && self.import.is_none(),
            activity_revision,
            activity_state,
            activity_item.clone(),
            activity_position,
            activity_duration,
        );
        self.discord.observe(
            !self.is_mirror() && self.import.is_none(),
            activity_revision,
            activity_state,
            activity_item,
            activity_position,
            activity_duration,
        );
        if self.over.resume.is_none() && !self.is_mirror() && self.import.is_none() {
            self.save_session(false);
        }
        self.poll_auth();
        // Switches and queue counts are published asynchronously by the worker.
        if self
            .over
            .settings
            .as_ref()
            .is_some_and(|s| s.panel == Focus::History && s.kind == Overlay::Settings)
        {
            self.refresh_settings();
        }
        self.poll_art_outcome();
        self.publish_mpris();
    }

    fn dispatch_key(&mut self, k: KeyEvent) {
        if self.panels.help {
            if self.panels.help_guide.handle(k) == starcore::help::Outcome::Close {
                self.panels.help = false;
            }
            return;
        }
        if k.code == KeyCode::F(1) {
            self.panels.help = true;
            self.panels.help_guide = help::guide();
            self.edit.g_prefix = false;
            self.edit.drag = None;
            self.bars.release();
            return;
        }
        if let Some(e) = self.fx.running.as_mut() {
            e.finish();
        }
        // The resume prompt answers raw keys rather than
        // actions: `n` should decline without becoming a
        // global binding that shadows something else.
        if self.over.resume.is_some() && self.answer_resume(k) {
            return;
        }
        if self.media_key(k) || self.import_artist_type(k) {
            return;
        }
        if self.edit.auth.is_some() && self.auth_type(k) {
            return;
        }
        if self.eq_library_key(k) {
            return;
        }
        if self.eq_value_type(k) {
            return;
        }
        if self.file_browser_key(k) {
            return;
        }
        // Naming a playlist eats keys ahead of everything, so
        // `l` in a playlist name does not open the browser.
        if self.edit.naming.is_some() && self.name_type(k) {
            return;
        }
        // So does the filter box, for the same reason.
        if self.edit.typing.is_some() && self.filter_type(k) {
            return;
        }
        // The search line is the only other thing that eats raw
        // keys, and for the same reason as the resume prompt.
        if self.library_type(k) {
            return;
        }
        // Three layers, narrowest first. The library is an
        // overlay and takes precedence over the panel behind
        // it; the focused panel gets first refusal after
        // that; and the global table has whatever neither
        // wanted, which is what keeps every existing binding
        // working from everywhere.
        let action = match g_prefix(&mut self.edit.g_prefix, k) {
            PrefixKey::Waiting => return,
            PrefixKey::Action(action) => Some(action),
            PrefixKey::None if self.over.settings.is_some() => keymap::resolve(k),
            PrefixKey::None if self.over.library.is_some() => {
                keymap::library(k).or_else(|| keymap::resolve(k))
            }
            PrefixKey::None => {
                keymap::module(self.panels.focus.into(), k).or_else(|| keymap::resolve(k))
            }
        };
        if let Some(action) = action {
            self.handle(action);
        }
    }

    fn event_loop(&mut self, term: &mut term::Tui) -> Result<()> {
        while !self.quit {
            self.tick_player();
            term.draw(|f| self.draw(f.area(), f.buffer_mut()))?;

            if self
                .import
                .as_ref()
                .is_some_and(|mode| mode.pending.is_some())
            {
                self.run_pending_import();
                continue;
            }

            // Render the busy state before doing synchronous database and
            // planning work. The terminal then holds an honest progress
            // indicator instead of appearing frozen on the old screen.
            if self.journey.processing {
                self.journey.processing = false;
                self.shape_upcoming_tracks();
                self.refresh_settings();
                continue;
            }

            if event::poll(FRAME)? {
                match event::read()? {
                    Event::Key(k) if k.kind == KeyEventKind::Press => {
                        self.dispatch_key(k);
                    }
                    Event::Mouse(m) => {
                        self.edit.g_prefix = false;
                        if let Some(e) = self.fx.running.as_mut() {
                            e.finish();
                        }
                        if self.edit.auth.is_some() {
                            continue;
                        }
                        let size = term.size()?;
                        self.handle_mouse(m, Rect::new(0, 0, size.width, size.height));
                    }
                    // A font zoom arrives as a resize, and it changes the
                    // cell size the button images were built for.
                    Event::Resize(..) => self.graphics.remeasure(),
                    Event::Paste(text) if self.panels.help => {
                        self.panels.help_guide.paste(&text);
                    }
                    Event::Paste(text) if self.filter_paste(&text) => {}
                    Event::Paste(text) if self.import_artist_paste(&text) => {}
                    Event::Paste(text) if self.auth_paste(&text) => {}
                    Event::Paste(text) if self.eq_value_paste(&text) => {}
                    _ => {}
                }
            }
        }
        Ok(())
    }

    /// Write a setting back to `config.toml`, so a change made from the UI is
    /// still there next time.
    ///
    /// Best effort by design: a read-only config, or one somewhere staramp
    /// cannot write, should not stop the setting taking effect for this
    /// session. The failure is reported rather than swallowed, because a
    /// change that silently will not persist is worse than one that says so.
    /// Hold a setting to be written to `config.toml`.
    ///
    /// Every persistent setting as it stands now.
    fn settings_now(&self) -> Remembered {
        let q = self.player.queue.lock().unwrap();
        let (shuffle, repeat) = (q.shuffled(), q.repeat().to_string().to_lowercase());
        drop(q);
        let (eq_preamp, eq_gains) = self.eq.legacy_values();
        let mut scrobble = self.saving.saved.scrobble;
        for status in self.activity.snapshot().providers {
            scrobble.set(status.provider, status.enabled);
        }
        Remembered {
            theme: self.look.ids[self.look.index].clone(),
            volume: self.player.volume(),
            seek_style: self.look.seek_style.name().to_string(),
            graphics: self.graphics.mode().name().to_string(),
            buttons: self.buttons.name().to_string(),
            show_album: self.panels.album,
            show_equalizer: self.panels.eq,
            show_playlist: self.panels.playlist,
            show_scrobbler: self.panels.history,
            scrobble,
            discord_presence: self.discord.snapshot().enabled,
            vis_mode: self.vis.mode.name().to_string(),
            bar_width: self.vis.bars.width,
            bar_gap: self.vis.bars.gap,
            animations: self.fx.active,
            fetch_art: self.art_fetch(),
            group_by: self.group_by_name(),
            group_desc: self.queue.group_desc,
            shuffle,
            repeat,
            crossfade: self.player.crossfade(),
            journey_preset: self.journey.settings.preset.label().to_string(),
            journey_intensity: self.journey.settings.intensity,
            journey_artist_gap: self.journey.settings.artist_gap,
            journey_artist_variety: self.journey.settings.artist_variety,
            journey_min_match: self.journey.settings.min_match,
            journey_seed: self.journey.settings.seed,
            eq_enabled: self.eq.enabled,
            eq_preset: self.eq.active().name.clone(),
            eq_preamp,
            eq_gains,
        }
    }

    fn group_by_name(&self) -> String {
        match self.player.queue.lock().unwrap().grouping() {
            Some(_) => "album".into(),
            None => "off".into(),
        }
    }

    /// Queue up whatever has changed since the file was last written.
    ///
    /// A diff rather than a write per keystroke, so an untouched setting never
    /// appears in the file and a hand-written one keeps its comment.
    /// Queue up whatever *this window* has changed since it last wrote.
    ///
    /// Deliberately diffed against what this window last saved rather than
    /// against the file. Re-reading the file first looks like the fix for two
    /// windows disagreeing and is the opposite: a setting another window
    /// changed would then read as a difference here, and this one would write
    /// its own older value straight back over it. Diffing against what we
    /// wrote means a window only ever writes what it actually changed, and
    /// leaves every other key alone.
    fn collect_settings(&mut self) {
        let now = self.settings_now();
        let was = self.saving.saved.clone();
        if now == was {
            return;
        }
        let mut set = |section: &str, key: &str, v: Value| {
            self.saving
                .pending
                .insert((section.to_string(), key.to_string()), v);
        };
        use crate::config::edit::ROOT;
        if now.theme != was.theme {
            set(ROOT, "theme", Value::Str(now.theme.clone()));
        }
        if now.volume != was.volume {
            set(ROOT, "volume", Value::Float(now.volume as f64));
        }
        if now.seek_style != was.seek_style {
            set("ui", "seek_style", Value::Str(now.seek_style.clone()));
        }
        if now.graphics != was.graphics {
            set("ui", "graphics", Value::Str(now.graphics.clone()));
        }
        if now.buttons != was.buttons {
            set("ui", "buttons", Value::Str(now.buttons.clone()));
        }
        if now.show_album != was.show_album {
            set("ui", "show_album", Value::Bool(now.show_album));
        }
        if now.show_equalizer != was.show_equalizer {
            set("ui", "show_equalizer", Value::Bool(now.show_equalizer));
        }
        if now.show_playlist != was.show_playlist {
            set("ui", "show_playlist", Value::Bool(now.show_playlist));
        }
        if now.show_scrobbler != was.show_scrobbler {
            set("ui", "show_scrobbler", Value::Bool(now.show_scrobbler));
        }
        for provider in crate::activity::Provider::ALL {
            let enabled = now.scrobble.enabled(provider);
            if enabled != was.scrobble.enabled(provider) {
                set("scrobble", provider.key(), Value::Bool(enabled));
            }
        }
        if now.discord_presence != was.discord_presence {
            set("discord", "enabled", Value::Bool(now.discord_presence));
        }
        if now.vis_mode != was.vis_mode {
            set("vis", "mode", Value::Str(now.vis_mode.clone()));
        }
        if now.bar_width != was.bar_width {
            set("vis", "bar_width", Value::Int(now.bar_width as i64));
        }
        if now.bar_gap != was.bar_gap {
            set("vis", "bar_gap", Value::Int(now.bar_gap as i64));
        }
        if now.animations != was.animations {
            set("fx", "enabled", Value::Bool(now.animations));
        }
        if now.fetch_art != was.fetch_art {
            set("art", "fetch", Value::Bool(now.fetch_art));
        }
        if now.group_by != was.group_by {
            set("playlist", "group_by", Value::Str(now.group_by.clone()));
        }
        if now.group_desc != was.group_desc {
            set("playlist", "group_desc", Value::Bool(now.group_desc));
        }
        if now.shuffle != was.shuffle {
            set("playlist", "shuffle", Value::Bool(now.shuffle));
        }
        if now.repeat != was.repeat {
            set("playlist", "repeat", Value::Str(now.repeat.clone()));
        }
        if now.crossfade != was.crossfade {
            set("playlist", "crossfade", Value::Bool(now.crossfade));
        }
        if now.journey_preset != was.journey_preset {
            set("journey", "preset", Value::Str(now.journey_preset.clone()));
        }
        if now.journey_intensity != was.journey_intensity {
            set(
                "journey",
                "intensity",
                Value::Float(now.journey_intensity as f64),
            );
        }
        if now.journey_artist_gap != was.journey_artist_gap {
            set(
                "journey",
                "artist_gap",
                Value::Int(now.journey_artist_gap as i64),
            );
        }
        if now.journey_artist_variety != was.journey_artist_variety {
            set(
                "journey",
                "artist_variety",
                Value::Float(now.journey_artist_variety as f64),
            );
        }
        if now.journey_min_match != was.journey_min_match {
            set(
                "journey",
                "min_match",
                Value::Float(now.journey_min_match as f64),
            );
        }
        if now.journey_seed != was.journey_seed {
            set(
                "journey",
                "seed",
                Value::Int(now.journey_seed.min(i64::MAX as u64) as i64),
            );
        }
        if now.eq_enabled != was.eq_enabled {
            set("eq", "enabled", Value::Bool(now.eq_enabled));
        }
        if now.eq_preset != was.eq_preset {
            set("eq", "preset", Value::Str(now.eq_preset.clone()));
        }
        if now.eq_preamp != was.eq_preamp {
            set("eq", "preamp", Value::Float(now.eq_preamp as f64));
        }
        if now.eq_gains != was.eq_gains {
            let g = now.eq_gains.iter().map(|v| *v as f64).collect();
            set("eq", "gains", Value::Floats(g));
        }
        self.saving.saved = now;
    }

    /// Write everything held, oldest key first.
    ///
    /// Best effort: a config that cannot be written is a setting that lasts
    /// the session, not a player that stops.
    fn flush_settings(&mut self) {
        if self.import.is_some() {
            return;
        }
        self.collect_settings();
        if self.saving.pending.is_empty() {
            return;
        }
        let pending = std::mem::take(&mut self.saving.pending);
        let path = match crate::paths::config_file() {
            Ok(p) => p,
            Err(e) => return self.note(format!("cannot find config.toml: {e}")),
        };
        for ((section, key), value) in pending {
            if let Err(e) = crate::config::edit::set(&path, &section, &key, &value) {
                self.note(format!("saved for this session only: {e}"));
                return;
            }
        }
    }

    /// Move the seek bar's highlight along.
    ///
    /// Only while playing, and never when the user has asked for no motion.
    /// The music drives its pace when the reactive setting is on, the same as
    /// the title transition, so the bar breathes with the track rather than
    /// sweeping to its own clock.
    fn advance_seek_phase(&mut self, dt: f32) {
        if self.player.state.is_loading() {
            self.look.seek_phase = (self.look.seek_phase + dt / SEEK_SHEEN_PERIOD).fract();
            return;
        }
        if !self.fx.active || self.player.state.state() != PlayState::Playing {
            self.look.seek_phase = 0.0;
            return;
        }
        let step = if self.fx.reactive {
            reactive_dt(dt, self.vis.onset.energy())
        } else {
            dt
        };
        self.look.seek_phase = (self.look.seek_phase + step / SEEK_SHEEN_PERIOD).fract();
    }

    /// Step the retry highlight, and notice when the lookup has come back.
    fn advance_retry_phase(&mut self, dt: f32) {
        // The worker republishes the same URI, so the only way to know the
        // answer is a new one is that it has published again.
        if let (Some(at), Some(w)) = (self.retrying, self.art.as_ref()) {
            if w.serial() != at {
                self.retrying = None;
            }
        }
        if self.retrying.is_none() {
            self.retry_phase = 0.0;
            return;
        }
        if !self.fx.active {
            return;
        }
        self.retry_phase = (self.retry_phase + dt / album::SWEEP_PERIOD).fract();
    }

    /// How the retry word should be drawn this frame.
    fn retry_look(&self) -> album::Retry {
        match (self.retrying.is_some(), self.fx.active) {
            (false, _) => album::Retry::Idle,
            (true, false) => album::Retry::Waiting,
            (true, true) => album::Retry::Working(self.retry_phase),
        }
    }

    /// Advance the fluid analysis by one frame.
    ///
    /// One bar per column, so the band count follows the panel width and is
    /// re-planned whenever it changes. The whole tap window is transformed
    /// every frame: the smoothing lives in the envelope followers, which are
    /// defined against elapsed time, so overlapping windows cost nothing and
    /// a short frame simply moves the bars less far.
    fn feed_fluid(&mut self, dt: f32) {
        use std::sync::atomic::Ordering::Relaxed;
        let rate = self.player.state.sample_rate.load(Relaxed).max(8_000) as f32;
        self.vis.fluid.set_bands(self.vis.fluid_bars.max(1), rate);
        self.vis.fluid.set_rate(rate);
        self.vis.fluid.analyze(&self.vis.tap_buf, dt);
    }

    /// Notice a track change and kick off the title transition.
    fn check_track_change(&mut self) {
        use std::sync::atomic::Ordering::Relaxed;
        let rev = self.player.state.track_revision.load(Relaxed);
        if rev == self.last_track_revision {
            return;
        }
        self.last_track_revision = rev;
        let title = self
            .player
            .current_item()
            .map(|i| match (&i.artist, &i.title) {
                (Some(a), Some(t)) => format!("{a} — {t}"),
                (None, Some(t)) => t.clone(),
                _ => i.uri.to_string(),
            })
            .unwrap_or_default();
        self.begin_title_effect(&title);
        self.pump_album();
        if let Some(m) = &self.mpris {
            // A cover may already have been published by the art worker before
            // this track revision arrived. Clearing MPRIS must also make the
            // next frame publish that same result again.
            self.last_mpris_art_serial = 0;
            m.set_artwork(None, None);
        }
    }

    /// Step the title transition, letting the music set its pace.
    fn advance_effects(&mut self, dt: f32) {
        let Some(e) = self.fx.running.as_mut() else {
            return;
        };
        let step = if self.fx.reactive {
            reactive_dt(dt, self.vis.onset.energy())
        } else {
            dt
        };
        e.advance(step);
        self.fx.title = e.render();
        if e.finished() {
            self.fx.running = None;
        }
    }

    /// Start a title transition for a newly playing track.
    fn begin_title_effect(&mut self, title: &str) {
        if !self.fx.active || self.fx.kind == EffectKind::None {
            self.fx.running = None;
            return;
        }
        let mut e = TextEffect::new(
            self.fx.kind,
            title,
            self.fx.duration,
            self.last_track_revision.wrapping_mul(2654435761),
        );
        self.fx.title = e.render();
        self.fx.running = Some(e);
    }

    fn playlist_add_len(state: &PlaylistAddState) -> usize {
        match &state.step {
            PlaylistAddStep::Menu => 6,
            PlaylistAddStep::Activity => activity_play::MENU.len(),
            PlaylistAddStep::ConfirmAlbums(_) => 2,
            PlaylistAddStep::ImportAlbum => 2,
            PlaylistAddStep::ImportArtist(candidates) => {
                let artist = state
                    .source
                    .album_artist
                    .as_deref()
                    .or(state.source.artist.as_deref())
                    .unwrap_or_default();
                candidates.len()
                    + usize::from(
                        !candidates
                            .iter()
                            .any(|path| crate::library::import::artist_dir_is_exact(artist, path)),
                    )
                    + 1 // manually typed directory
            }
            PlaylistAddStep::ImportArtistName { .. } => 3,
            PlaylistAddStep::ImportConflict(_) => 3,
            PlaylistAddStep::ImportReject => 2,
            PlaylistAddStep::TimelineSource => crate::library::timeline::DateSource::ALL.len(),
            PlaylistAddStep::TimelineYear { years, .. } => years.len() + 1,
            PlaylistAddStep::Destinations(entries) => entries.len(),
            PlaylistAddStep::Matches(destination) => destination.matches.len(),
            PlaylistAddStep::Confirm { matched, .. } => {
                if matched.kind == crate::playlist::add::MatchKind::Similar {
                    3
                } else {
                    2
                }
            }
        }
    }

    fn move_playlist_add(&mut self, delta: i32) {
        let Some(state) = &mut self.over.playlist_add else {
            return;
        };
        let last = Self::playlist_add_len(state).saturating_sub(1) as i32;
        state.cursor = (state.cursor as i32 + delta).clamp(0, last) as usize;
    }

    fn handle_playlist_add(&mut self, action: Action) -> bool {
        use Action::*;
        if self.over.playlist_add.is_none() {
            return false;
        }
        let last = self
            .over
            .playlist_add
            .as_ref()
            .map(Self::playlist_add_len)
            .unwrap_or(1)
            .saturating_sub(1) as i32;
        match action {
            CursorUp => self.move_playlist_add(-1),
            CursorDown => self.move_playlist_add(1),
            PageUp | Home => self.move_playlist_add(-last - 1),
            PageDown | End => self.move_playlist_add(last + 1),
            Activate => self.take_playlist_add(),
            CloseOverlay => self.over.playlist_add = None,
            Quit => self.quit = true,
            _ => {}
        }
        true
    }

    fn take_playlist_add(&mut self) {
        let Some(mut state) = self.over.playlist_add.take() else {
            return;
        };
        match state.step {
            PlaylistAddStep::ConfirmAlbums(batch) => {
                if state.cursor == 1 {
                    self.next_checked_album(batch);
                }
            }
            PlaylistAddStep::ImportAlbum => match state.cursor {
                0 => self.choose_import_artist(state),
                1 => {
                    state.step = PlaylistAddStep::ImportReject;
                    state.cursor = 0;
                    self.over.playlist_add = Some(state);
                }
                _ => {}
            },
            PlaylistAddStep::ImportArtist(ref candidates) => {
                let Some(mode) = &self.import else { return };
                let Some(album) = Self::import_album(mode, &state.source) else {
                    return;
                };
                let exact_exists = candidates
                    .iter()
                    .any(|path| crate::library::import::artist_dir_is_exact(&album.artist, path));
                let create_at = candidates.len();
                let type_at = create_at + usize::from(!exact_exists);
                if state.cursor == type_at {
                    state.step = PlaylistAddStep::ImportArtistName {
                        candidates: candidates.clone(),
                        value: starcore::input::TextInput::single().with_text(&album.artist),
                    };
                    state.cursor = 0;
                    state.scroll = 0;
                    self.over.playlist_add = Some(state);
                    return;
                }
                let artist_dir = match candidates.get(state.cursor).cloned() {
                    Some(path) => path,
                    None if !exact_exists && state.cursor == create_at => {
                        mode.library.join(album.artist.replace(['/', '\\'], "_"))
                    }
                    None => return,
                };
                self.continue_import_to_artist(state, artist_dir);
            }
            PlaylistAddStep::ImportArtistName { .. } => {
                let cursor = state.cursor;
                self.over.playlist_add = Some(state);
                if cursor == 1 || cursor == 2 {
                    self.import_artist_type(KeyEvent::new(
                        if cursor == 1 {
                            KeyCode::Enter
                        } else {
                            KeyCode::Esc
                        },
                        starcore::crossterm::event::KeyModifiers::NONE,
                    ));
                }
            }
            PlaylistAddStep::ImportConflict(ref artist_dir) => match state.cursor {
                0 => {}
                1 => self.apply_import_album(
                    state.source,
                    artist_dir.clone(),
                    crate::library::import::Conflict::Beside,
                ),
                2 => self.apply_import_album(
                    state.source,
                    artist_dir.clone(),
                    crate::library::import::Conflict::Replace,
                ),
                _ => {}
            },
            PlaylistAddStep::ImportReject => {
                if state.cursor == 1 {
                    self.apply_reject_album(state.source);
                }
            }
            PlaylistAddStep::Activity => {
                let uri = state.source.uri.to_string();
                self.take_activity_menu(state.cursor, state.view_index, &uri);
            }
            PlaylistAddStep::Menu => match state.cursor {
                0 => {
                    self.over.playlist_add = Some(state);
                    self.open_playlist_destinations();
                }
                1 => self.remove_context_track(state.source, state.view_index),
                2 => self.create_gravity_from(state.source, state.view_index),
                3 => self.create_artist_playlist(state.source, state.view_index),
                4 => {
                    state.step = PlaylistAddStep::TimelineSource;
                    state.cursor = 0;
                    state.scroll = 0;
                    self.over.playlist_add = Some(state);
                }
                5 => self.explain_context_track(state.source, state.view_index),
                _ => {}
            },
            PlaylistAddStep::TimelineSource => {
                let Some(source) = crate::library::timeline::DateSource::ALL
                    .get(state.cursor)
                    .copied()
                else {
                    self.over.playlist_add = Some(state);
                    return;
                };
                let model = match self.browse_model() {
                    Ok(model) => model,
                    Err(error) => {
                        return self.note(format!("cannot read the library index: {error}"));
                    }
                };
                let path = match self.player.vfs().index_path() {
                    Ok(path) => path,
                    Err(error) => {
                        return self.note(format!("cannot locate the library index: {error}"));
                    }
                };
                let db = match crate::library::db::Db::open_readonly(&path) {
                    Ok(db) => db,
                    Err(error) => {
                        return self.note(format!("cannot read the library index: {error}"));
                    }
                };
                let years = match crate::library::timeline::years(&db, &model, source) {
                    Ok(years) => years,
                    Err(error) => {
                        return self.note(format!("cannot build the library timeline: {error}"));
                    }
                };
                state.step = PlaylistAddStep::TimelineYear { source, years };
                state.cursor = 0;
                state.scroll = 0;
                self.over.playlist_add = Some(state);
            }
            PlaylistAddStep::TimelineYear { source, ref years } => {
                let year = state
                    .cursor
                    .checked_sub(1)
                    .and_then(|index| years.get(index).copied());
                self.create_timeline_playlist(source, year);
            }
            PlaylistAddStep::Destinations(ref entries) => {
                let Some(destination) = entries.get(state.cursor).cloned() else {
                    self.over.playlist_add = Some(state);
                    return;
                };
                match destination.matches.len() {
                    0 => self.apply_playlist_destination(
                        destination,
                        None,
                        false,
                        state.source,
                        state.view_index,
                    ),
                    1 => {
                        let matched = destination.matches[0].clone();
                        state.step = PlaylistAddStep::Confirm {
                            destination,
                            matched: matched.clone(),
                        };
                        state.cursor = if matched.kind == crate::playlist::add::MatchKind::Similar {
                            2
                        } else {
                            1
                        };
                        state.scroll = 0;
                        self.over.playlist_add = Some(state);
                    }
                    _ => {
                        state.step = PlaylistAddStep::Matches(destination);
                        state.cursor = 0;
                        state.scroll = 0;
                        self.over.playlist_add = Some(state);
                    }
                }
            }
            PlaylistAddStep::Matches(ref destination) => {
                let Some(matched) = destination.matches.get(state.cursor).cloned() else {
                    self.over.playlist_add = Some(state);
                    return;
                };
                state.step = PlaylistAddStep::Confirm {
                    destination: destination.clone(),
                    matched: matched.clone(),
                };
                state.cursor = if matched.kind == crate::playlist::add::MatchKind::Similar {
                    2
                } else {
                    1
                };
                state.scroll = 0;
                self.over.playlist_add = Some(state);
            }
            PlaylistAddStep::Confirm {
                ref destination,
                ref matched,
            } => {
                let similar = matched.kind == crate::playlist::add::MatchKind::Similar;
                let action = state.cursor;
                if (similar && action == 2) || (!similar && action == 1) {
                    return;
                }
                let destination = destination.clone();
                let matched = matched.clone();
                if similar && action == 0 {
                    self.apply_playlist_destination(
                        destination,
                        Some(matched),
                        false,
                        state.source,
                        state.view_index,
                    );
                } else {
                    self.apply_playlist_destination(
                        destination,
                        None,
                        true,
                        state.source,
                        state.view_index,
                    );
                }
            }
        }
    }

    /// Make the chosen row the base of a new full-library Gravity list using
    /// the criteria already selected in the Gravity panel.
    fn create_gravity_from(&mut self, source: QueueItem, view_index: usize) {
        let still_there = {
            let queue = self.player.queue.lock().unwrap();
            queue
                .view()
                .get(view_index)
                .and_then(|&storage| queue.tracks().get(storage))
                .is_some_and(|track| track.uri == source.uri)
        };
        if !still_there {
            return self.note("the queue changed; open the track menu again".into());
        }
        self.set_cursor(view_index);
        let Some(anchor) = self.cursor_track() else {
            return self.note("that track is no longer in the queue".into());
        };
        self.journey.settings.anchor = Some(anchor);
        self.journey.settings.anchor_pull = 1.0;
        if self.journey.settings.preset == crate::journey::Preset::Off
            || self.journey.settings.preset == crate::journey::Preset::Bridge
        {
            self.journey.settings.preset = crate::journey::Preset::Wander;
        }
        self.apply_journey();
    }

    fn import_album<'a>(
        mode: &'a ImportMode,
        source: &QueueItem,
    ) -> Option<&'a crate::library::import::Album> {
        mode.albums
            .iter()
            .find(|album| album.tracks.iter().any(|track| track.uri == source.uri))
    }

    fn choose_import_artist(&mut self, mut state: PlaylistAddState) {
        let Some(mode) = &self.import else { return };
        let Some(album) = Self::import_album(mode, &state.source) else {
            return self.note("that staging album is no longer present".into());
        };
        state.step = PlaylistAddStep::ImportArtist(album.artist_candidates.clone());
        state.cursor = 0;
        state.scroll = 0;
        self.over.playlist_add = Some(state);
    }

    fn continue_import_to_artist(&mut self, mut state: PlaylistAddState, artist_dir: PathBuf) {
        let conflict = self
            .import
            .as_ref()
            .and_then(|mode| Self::import_album(mode, &state.source))
            .is_some_and(|album| {
                !album.existing.is_empty()
                    || artist_dir
                        .join(album.source_rel.file_name().unwrap_or_default())
                        .exists()
            });
        if conflict {
            state.step = PlaylistAddStep::ImportConflict(artist_dir);
            state.cursor = 0;
            state.scroll = 0;
            self.over.playlist_add = Some(state);
        } else {
            self.apply_import_album(
                state.source,
                artist_dir,
                crate::library::import::Conflict::Beside,
            );
        }
    }

    fn import_banner(&self) -> Option<(String, Option<f64>)> {
        let mode = self.import.as_ref()?;
        if let Some(operation) = &mode.operation {
            let progress = mode
                .running
                .as_ref()
                .and_then(|job| job.progress.lock().ok().map(|p| *p));
            let label = progress.map_or_else(|| "Waiting to start…".into(), |p| p.label());
            let spinner = ["|", "/", "-", "\\"][self.look.marquee % 4];
            Some((
                format!("{spinner} {label} · {operation}"),
                progress.and_then(|p| p.fraction()),
            ))
        } else {
            mode.outcome
                .as_ref()
                .filter(|(_, when)| when.elapsed() < Duration::from_secs(15))
                .map(|(text, _)| (text.clone(), None))
        }
    }

    fn apply_import_album(
        &mut self,
        source: QueueItem,
        artist_dir: PathBuf,
        conflict: crate::library::import::Conflict,
    ) {
        let Some(mode) = &self.import else { return };
        if mode.pending.is_some() || mode.running.is_some() {
            return self.note("finish the current album operation first".into());
        }
        let Some(album) = Self::import_album(mode, &source).cloned() else {
            return self.note("that staging album is no longer present".into());
        };
        if self
            .player
            .current_item()
            .is_some_and(|current| album.tracks.iter().any(|track| track.uri == current.uri))
        {
            self.activity.manual_end();
            self.command(&Command::Stop, "stop");
        }
        if let Some(mode) = &mut self.import {
            mode.outcome = None;
            mode.operation = Some(format!("IMPORTING · {} — {}", album.artist, album.title));
            mode.active_uris = album
                .tracks
                .iter()
                .map(|track| track.uri.to_string())
                .collect();
            mode.pending = Some(PendingImport::Import {
                album,
                artist_dir,
                conflict,
            });
        }
        self.note("IMPORTING · copying and verifying album…".into());
    }

    fn run_pending_import(&mut self) {
        let Some(mode) = &mut self.import else { return };
        if mode.running.is_some() {
            return;
        }
        // Stop is handled by the decoder thread. Leave the operation pending
        // until it has acknowledged the command, so the source folder is
        // never moved out from under a track that is still playing.
        let removing_current = mode.pending.as_ref().is_some_and(|pending| {
            let album = match pending {
                PendingImport::Import { album, .. } | PendingImport::Reject(album) => album,
            };
            self.player
                .current_item()
                .is_some_and(|current| album.tracks.iter().any(|track| track.uri == current.uri))
        });
        if removing_current && self.player.state.state() != PlayState::Stopped {
            return;
        }
        let Some(pending) = mode.pending.take() else {
            return;
        };
        let staging = mode.staging.clone();
        let library = mode.library.clone();
        let quarantine = mode.quarantine.clone();
        let (tx, result) = std::sync::mpsc::channel();
        let progress = Arc::new(std::sync::Mutex::new(
            crate::library::import::Progress::default(),
        ));
        let report = Arc::clone(&progress);
        let thread = std::thread::Builder::new()
            .name("album-import".into())
            .spawn(move || {
                let finished = match pending {
                    PendingImport::Import {
                        album,
                        artist_dir,
                        conflict,
                    } => FinishedImport::Imported(
                        crate::library::import::import_with_progress(
                            &staging,
                            &library,
                            &quarantine,
                            &album,
                            &artist_dir,
                            conflict,
                            |update| {
                                if let Ok(mut current) = report.lock() {
                                    *current = update;
                                }
                            },
                        )
                        .map_err(|error| format!("{error:#}")),
                    ),
                    PendingImport::Reject(album) => {
                        if let Ok(mut p) = report.lock() {
                            p.phase = crate::library::import::Phase::Quarantining;
                        }
                        FinishedImport::Rejected(
                            crate::library::import::reject(&staging, &library, &quarantine, &album)
                                .map_err(|error| format!("{error:#}")),
                        )
                    }
                };
                // The staging scan can take seconds on a large inbox. Keep
                // it on this worker, never inside the render/input loop.
                let refreshed = matches!(
                    finished,
                    FinishedImport::Imported(Ok(_)) | FinishedImport::Rejected(Ok(_))
                )
                .then(|| {
                    if let Ok(mut p) = report.lock() {
                        p.phase = crate::library::import::Phase::Refreshing;
                    }
                    crate::library::import::discover(&staging, &library)
                        .map_err(|error| format!("{error:#}"))
                });
                let _ = tx.send(ImportResult {
                    finished,
                    refreshed,
                });
            });
        match thread {
            Ok(thread) => {
                mode.running = Some(ImportJob {
                    result,
                    thread,
                    progress,
                })
            }
            Err(error) => {
                mode.operation = None;
                mode.active_uris.clear();
                self.note(format!("could not start album import: {error}"));
            }
        }
    }

    fn poll_import(&mut self) {
        let finished = self
            .import
            .as_mut()
            .and_then(|mode| mode.running.as_mut())
            .and_then(|job| match job.result.try_recv() {
                Ok(result)=>Some(result),
                Err(std::sync::mpsc::TryRecvError::Empty)=>None,
                Err(std::sync::mpsc::TryRecvError::Disconnected)=>Some(ImportResult{finished:FinishedImport::Imported(Err("album worker stopped before reporting a result; check the staging and library folders before retrying".into())),refreshed:None}),
            });
        let Some(ImportResult {
            finished,
            refreshed,
        }) = finished
        else {
            return;
        };
        if let Some(job) = self.import.as_mut().and_then(|mode| mode.running.take()) {
            let _ = job.thread.join();
        }
        let mut refresh_error = None;
        let continue_batch = matches!(refreshed, Some(Ok(_)));
        if let Some(refreshed) = refreshed {
            let albums = match refreshed {
                Ok(albums) => albums,
                Err(error) => {
                    refresh_error = Some(error);
                    // A successful move stays successful if the subsequent
                    // index refresh fails. Remove its rows from this review.
                    let mode = self.import.as_ref().unwrap();
                    mode.albums
                        .iter()
                        .filter(|album| {
                            !album
                                .tracks
                                .iter()
                                .any(|t| mode.active_uris.contains(&t.uri.to_string()))
                        })
                        .cloned()
                        .collect()
                }
            };
            self.refresh_import_mode(albums);
        }
        if let Some(mode) = &mut self.import {
            mode.operation = None;
            mode.active_uris.clear();
        }
        match finished {
            FinishedImport::Imported(Ok(done)) => {
                self.note(format!(
                    "imported {} tracks to {}",
                    done.tracks,
                    done.destination.display()
                ));
            }
            FinishedImport::Imported(Err(error)) => {
                self.note(format!("album import failed: {error}"));
            }
            FinishedImport::Rejected(Ok(path)) => {
                self.note(format!("moved album to {}", path.display()));
            }
            FinishedImport::Rejected(Err(error)) => {
                self.note(format!("could not quarantine album: {error}"));
            }
        }
        if let Some(error) = refresh_error {
            self.note(format!(
                "album moved; staging index refresh failed: {error}"
            ));
        }
        if let Some(mode) = &mut self.import {
            mode.outcome = self
                .status
                .as_ref()
                .map(|(text, _)| (text.clone(), Instant::now()));
        }
        let batch = self.import.as_mut().and_then(|mode| mode.batch.take());
        if let Some(batch) = batch.filter(|_| continue_batch) {
            self.next_checked_album(batch);
        }
    }

    fn apply_reject_album(&mut self, source: QueueItem) {
        let Some(mode) = &self.import else { return };
        if mode.pending.is_some() || mode.running.is_some() {
            return self.note("finish the current album operation first".into());
        }
        let Some(album) = Self::import_album(mode, &source).cloned() else {
            return self.note("that staging album is no longer present".into());
        };
        if self
            .player
            .current_item()
            .is_some_and(|current| album.tracks.iter().any(|track| track.uri == current.uri))
        {
            self.activity.manual_end();
            self.command(&Command::Stop, "stop");
        }
        if let Some(mode) = &mut self.import {
            mode.outcome = None;
            mode.operation = Some(format!("REJECTING · {} — {}", album.artist, album.title));
            mode.active_uris = album
                .tracks
                .iter()
                .map(|track| track.uri.to_string())
                .collect();
            mode.pending = Some(PendingImport::Reject(album));
        }
        self.note("REJECTING · moving album to quarantine…".into());
    }

    fn refresh_import_mode(&mut self, albums: Vec<crate::library::import::Album>) {
        if self.import.is_none() {
            return;
        }
        self.prepare_playlist_rows();
        let previous_cursor = self.queue.cursor;
        let anchor_was_section = matches!(
            self.queue.rows.rows().get(self.queue.scroll),
            Some(playlist::Row::Section { .. })
        );
        let tagged: std::collections::HashSet<_> = {
            let q = self.player.queue.lock().unwrap();
            self.queue
                .tagged
                .iter()
                .filter_map(|&i| q.tracks().get(i))
                .map(|t| t.uri.clone())
                .collect()
        };
        let selected = self
            .queue
            .items
            .get(self.queue.cursor)
            .map(|t| t.uri.clone());
        let anchor_track = self
            .queue
            .rows
            .track_for_section(self.queue.scroll)
            .or_else(|| self.queue.rows.track_at_or_after(self.queue.scroll));
        let anchor = anchor_track
            .and_then(|i| self.queue.items.get(i))
            .map(|t| t.uri.clone());
        let tracks: Vec<_> = albums
            .iter()
            .flat_map(|album| {
                album.tracks.iter().cloned().map(|mut track| {
                    track.timeline_date = album.date_seconds;
                    track.timeline_year = album
                        .date_seconds
                        .map(crate::library::timeline::year_for_timestamp);
                    track
                })
            })
            .collect();
        let retained: std::collections::HashSet<_> = tracks.iter().map(|t| t.uri.clone()).collect();
        let mut queue = self.player.queue.lock().unwrap();
        let removed: Vec<_> = queue
            .view()
            .iter()
            .enumerate()
            .filter(|(_, i)| !retained.contains(&queue.tracks()[**i].uri))
            .map(|(row, _)| row)
            .collect();
        let removed_before = removed.iter().filter(|&&i| i < self.queue.cursor).count();
        // Incremental edits preserve the playback cursor and queued-next tracks.
        queue.remove(&removed, false);
        let present: std::collections::HashSet<_> =
            queue.tracks().iter().map(|t| t.uri.clone()).collect();
        for (at, track) in tracks.into_iter().enumerate() {
            if !present.contains(&track.uri) {
                queue.insert_at(at, vec![track]);
            }
        }
        self.queue.tagged = queue
            .tracks()
            .iter()
            .enumerate()
            .filter(|(_, t)| tagged.contains(&t.uri))
            .map(|(i, _)| i)
            .collect();
        drop(queue);
        let mode = self.import.as_mut().unwrap();
        mode.checked
            .retain(|folder| albums.iter().any(|a| &a.source_rel == folder));
        mode.albums = albums;
        self.prepare_playlist_rows();
        self.queue.cursor = selected
            .and_then(|uri| self.queue.items.iter().position(|t| t.uri == uri))
            .unwrap_or_else(|| {
                previous_cursor
                    .saturating_sub(removed_before)
                    .min(self.queue.items.len().saturating_sub(1))
            });
        if let Some(track) =
            anchor.and_then(|uri| self.queue.items.iter().position(|t| t.uri == uri))
        {
            self.queue.scroll = if anchor_was_section {
                self.queue.rows.anchor_row(track)
            } else {
                self.queue
                    .rows
                    .row_of_track(track)
                    .unwrap_or_else(|| self.queue.rows.anchor_row(track))
            };
        }
    }

    /// Create an unsaved, clicked-track-first list from every canonical track
    /// in the library credited to the same track or album artist.
    fn create_artist_playlist(&mut self, source: QueueItem, view_index: usize) {
        let active = {
            let queue = self.player.queue.lock().unwrap();
            let still_there = queue
                .view()
                .get(view_index)
                .and_then(|&storage| queue.tracks().get(storage))
                .is_some_and(|track| track.uri == source.uri);
            still_there.then(|| {
                (
                    queue.revision(),
                    queue.current().is_some_and(|track| track.uri == source.uri),
                )
            })
        };
        let Some((revision, source_was_playing)) = active else {
            return self.note("the queue changed; open the track menu again".into());
        };
        let Some(artist) = source
            .artist
            .as_deref()
            .or(source.album_artist.as_deref())
            .map(str::trim)
            .filter(|artist| !artist.is_empty())
            .map(str::to_string)
        else {
            return self.note("this track has no artist metadata".into());
        };
        let model = match self.browse_model() {
            Ok(model) => model,
            Err(error) => return self.note(format!("cannot read the library index: {error}")),
        };
        let mut tracks = vec![source.clone()];
        tracks.extend(
            model
                .tracks
                .iter()
                .map(|track| &track.item)
                .filter(|item| item.uri != source.uri)
                .filter(|item| {
                    [item.artist.as_deref(), item.album_artist.as_deref()]
                        .into_iter()
                        .flatten()
                        .any(|candidate| candidate.trim().eq_ignore_ascii_case(&artist))
                })
                .cloned(),
        );

        if let Some(link) = &self.session.link {
            let request = serde_json::json!({"revision": revision, "tracks": tracks});
            match link
                .ask(&format!("set-derived-list {request}"))
                .as_deref()
                .map(str::trim)
            {
                Some("ok") => {}
                Some(error) => {
                    return self.note(format!(
                        "the session would not create the artist playlist: {}",
                        error.trim_start_matches("error: ")
                    ));
                }
                None => return self.note("the session did not answer".into()),
            }
        }
        let count = tracks.len();
        let installed = {
            let mut queue = self.player.queue.lock().unwrap();
            queue.revision() == revision && queue.set_journey_tracks(tracks)
        };
        if !installed {
            return self.note("the queue changed while the artist playlist was built".into());
        }
        if !source_was_playing {
            self.activity.manual_end();
            self.command(&Command::PlayIndex(0), &format!("play-uri {}", source.uri));
        }
        self.journey.reasons.clear();
        self.queue.name = format!("{artist} — all tracks");
        self.queue.source = None;
        self.queue.cursor = 0;
        self.queue.scroll = 0;
        self.queue.dirty = true;
        self.note(format!(
            "artist playlist created · {count} tracks by {artist}"
        ));
    }

    /// Create an unsaved, album-grouped chronology from the canonical library.
    fn create_timeline_playlist(
        &mut self,
        source: crate::library::timeline::DateSource,
        year: Option<i32>,
    ) {
        let revision = self.player.queue.lock().unwrap().revision();
        let model = match self.browse_model() {
            Ok(model) => model,
            Err(error) => return self.note(format!("cannot read the library index: {error}")),
        };
        let path = match self.player.vfs().index_path() {
            Ok(path) => path,
            Err(error) => return self.note(format!("cannot locate the library index: {error}")),
        };
        let db = match crate::library::db::Db::open_readonly(&path) {
            Ok(db) => db,
            Err(error) => return self.note(format!("cannot read the library index: {error}")),
        };
        let tracks = match crate::library::timeline::build(&db, &model, source, year) {
            Ok(tracks) if !tracks.is_empty() => tracks,
            Ok(_) => return self.note("no albums have that date".into()),
            Err(error) => return self.note(format!("cannot build the library timeline: {error}")),
        };
        if let Some(link) = &self.session.link {
            let request = serde_json::json!({
                "revision": revision,
                "tracks": tracks,
                "album_grouped": true,
            });
            match link
                .ask(&format!("set-derived-list {request}"))
                .as_deref()
                .map(str::trim)
            {
                Some("ok") => {}
                Some(error) => {
                    return self.note(format!(
                        "the session would not create the timeline: {}",
                        error.trim_start_matches("error: ")
                    ));
                }
                None => return self.note("the session did not answer".into()),
            }
        }
        let count = tracks.len();
        let installed = {
            let mut queue = self.player.queue.lock().unwrap();
            if queue.revision() != revision || !queue.set_journey_tracks(tracks) {
                false
            } else {
                queue.set_grouping(Some(false));
                true
            }
        };
        if !installed {
            return self.note("the queue changed while the timeline was built".into());
        }
        self.journey.reasons.clear();
        self.queue.name = match year {
            Some(year) => format!("Timeline · {year}"),
            None => "Library timeline".into(),
        };
        self.queue.source = None;
        self.queue.cursor = 0;
        self.queue.scroll = 0;
        self.queue.dirty = true;
        self.note(format!(
            "timeline created · {count} tracks · oldest albums first"
        ));
    }

    fn explain_context_track(&mut self, source: QueueItem, view_index: usize) {
        let track = {
            let queue = self.player.queue.lock().unwrap();
            queue.view().get(view_index).copied().filter(|&storage| {
                queue
                    .tracks()
                    .get(storage)
                    .is_some_and(|track| track.uri == source.uri)
            })
        };
        let Some(track) = track else {
            return self.note("the queue changed; open the track menu again".into());
        };
        self.set_cursor(view_index);
        let explanation = self
            .journey
            .reasons
            .get(&track)
            .cloned()
            .unwrap_or_else(|| "this row was not placed by the active journey".into());
        self.note(explanation);
    }

    fn apply_playlist_destination(
        &mut self,
        mut destination: crate::playlist::add::Destination,
        replacement: Option<crate::playlist::add::TrackMatch>,
        allow_duplicate: bool,
        source: QueueItem,
        view_index: usize,
    ) {
        let active = self.queue.source.as_ref() == Some(&destination.path);
        if active && self.queue.dirty {
            return self.note("save the current playlist before editing it on disk".into());
        }

        let model = match self.browse_model() {
            Ok(model) => model,
            Err(error) => return self.note(format!("cannot read the library index: {error}")),
        };
        let current = match crate::playlist::m3u::read_file(&destination.path) {
            Ok(playlist) => playlist,
            Err(error) => return self.note(format!("cannot read {}: {error}", destination.name)),
        };
        destination.tracks = current.items.len();
        destination.matches = crate::playlist::add::matches(&model, &source, &current);

        if replacement.is_none() && !allow_duplicate && !destination.matches.is_empty() {
            let matched = destination.matches[0].clone();
            let multiple = destination.matches.len() > 1;
            self.over.playlist_add = Some(PlaylistAddState {
                source,
                view_index,
                step: if multiple {
                    PlaylistAddStep::Matches(destination)
                } else {
                    PlaylistAddStep::Confirm {
                        destination,
                        matched: matched.clone(),
                    }
                },
                cursor: if multiple {
                    0
                } else if matched.kind == crate::playlist::add::MatchKind::Similar {
                    2
                } else {
                    1
                },
                scroll: 0,
            });
            return self.note("that playlist changed; review the match".into());
        }

        let result = match &replacement {
            Some(matched) => crate::playlist::add::replace(&destination.path, matched, &source),
            None => crate::playlist::add::append(&destination.path, &source),
        };
        let changed = match result {
            Ok(changed) => changed,
            Err(error) => {
                return self.note(format!("could not update {}: {error}", destination.name))
            }
        };

        if active {
            if self.session.link.is_none() {
                let mut queue = self.player.queue.lock().unwrap();
                match replacement {
                    Some(_) => {
                        queue.replace_at(changed, source.clone());
                    }
                    None => queue.push(source.clone()),
                }
                self.queue.dirty = false;
            } else {
                let reply = self.session.link.as_ref().and_then(|link| {
                    link.ask(&format!("refresh-playlist {}", destination.path.display()))
                });
                if !matches!(reply.as_deref().map(str::trim), Some("ok")) {
                    return self.note(
                        "playlist saved, but the playing session could not refresh it".into(),
                    );
                }
            }
        }
        self.rescan_playlists();
        let verb = if replacement.is_some() {
            "replaced"
        } else {
            "added"
        };
        let track = source
            .title
            .as_deref()
            .unwrap_or_else(|| source.uri.backing_path());
        self.note(format!("{verb} {track} in {}", destination.name));
    }

    /// Tell the desktop about anything that changed since the last frame.
    fn publish_mpris(&mut self) {
        let Some(m) = &self.mpris else { return };

        if let Some(w) = &self.art {
            let serial = w.serial();
            if serial != self.last_mpris_art_serial {
                self.last_mpris_art_serial = serial;
                let uri = self.current_uri();
                let url = uri
                    .as_deref()
                    .and_then(|u| w.album_for(u))
                    .and_then(|a| a.desktop_art_url.clone());
                m.set_artwork(uri, url);
            }
        }

        let state = self.player.state.state();
        if state != self.last_state {
            self.last_state = state;
            m.notify(crate::mpris::MprisEvent::StateChanged);
        }
    }

    fn handle(&mut self, action: Action) {
        use Action::*;

        if action != NextTheme {
            self.look.theme_selection_until = None;
        }

        if self.handle_playlist_add(action) {
            return;
        }

        if action == Quit
            && self
                .import
                .as_ref()
                .is_some_and(|mode| mode.pending.is_some() || mode.running.is_some())
        {
            return self.note("finish the current album operation before quitting".into());
        }

        if self.import.is_some()
            && (matches!(
                action,
                OpenFilter
                    | OpenLibrary
                    | LoadLibrary
                    | OpenImport
                    | OpenPlaylistPicker
                    | SavePlaylist
                    | TagRow
                    | ClearTags
                    | CopyTagged
                    | PasteTagged
                    | MoveTagged
                    | RemoveTagged
                    | MoveAlbumUp
                    | MoveAlbumDown
                    | ToggleShuffle
                    | ShuffleNow
                    | CycleRepeat
            ) || (action == OpenPanelSettings && self.panels.focus == Focus::Playlist))
        {
            return self.note(
                "import mode is fixed — right-click an album or track to import or reject it"
                    .into(),
            );
        }

        // The picker is modal: it owns navigation while open, so `enter` loads
        // a playlist rather than playing whatever the queue cursor was on.
        // Settings are modal while open: the arrows move the list rather than
        // the playlist behind it.
        if let Some(st) = &self.over.settings {
            let last = st.rows.len().saturating_sub(1) as i32;
            match action {
                CursorUp => return self.move_settings(-1),
                CursorDown => return self.move_settings(1),
                PageUp | Home => return self.move_settings(-last - 1),
                PageDown | End => return self.move_settings(last + 1),
                Activate => return self.take_setting(),
                CloseOverlay => {
                    self.over.settings = None;
                    return;
                }
                // Asking for the list that is already up closes it, the way
                // every other overlay here behaves. Asking for the other one
                // switches, which `open_filter` sorts out.
                OpenFilter => return self.open_filter(),
                FilterQueue => {
                    self.over.library = None;
                    return self.open_filter_box();
                }
                Quit => {
                    self.quit = true;
                    return;
                }
                _ => {}
            }
        }
        if let Some(c) = &self.over.chooser {
            let last = c.rows.len().saturating_sub(1);
            match action {
                CursorUp => return self.move_chooser(-1),
                CursorDown => return self.move_chooser(1),
                PageUp => return self.move_chooser(-10),
                PageDown => return self.move_chooser(10),
                Home => return self.move_chooser(-(last as i32) - 1),
                End => return self.move_chooser(last as i32 + 1),
                Activate => return self.take_chosen_cover(),
                CloseOverlay | ChooseCover | ToggleAlbumPanel => {
                    self.over.chooser = None;
                    return;
                }
                Quit => {
                    self.quit = true;
                    return;
                }
                _ => {}
            }
        }
        if self.panels.picker {
            match action {
                CursorUp => return self.move_picker(-1),
                CursorDown => return self.move_picker(1),
                PageUp => return self.move_picker(-10),
                PageDown => return self.move_picker(10),
                Home => {
                    self.over.picker_cursor = 0;
                    return;
                }
                End => {
                    self.over.picker_cursor = self.over.playlists.len().saturating_sub(1);
                    return;
                }
                Activate => return self.load_selected_playlist(),
                CloseOverlay | TogglePlaylistPanel | OpenPlaylistPicker => {
                    // Refusing to close an empty picker would trap the user with
                    // nothing to pick and no way out.
                    self.panels.picker = false;
                    return;
                }
                Quit => {
                    self.quit = true;
                    return;
                }
                _ => {}
            }
        }

        if self.panels.help {
            if matches!(action, Help | CloseOverlay) {
                self.panels.help = false;
            }
            return;
        }

        // After the overlays, because the target picker and the confirmations
        // open on top of the browser and must keep the keys while they are up.
        // Before the main match, or the playlist behind it would take the
        // cursor keys.
        if let Some(lib) = &mut self.over.library {
            let page = self.panels.last_area.height.saturating_sub(6).max(1) as i32;
            match action {
                CursorUp => return lib.step(-1),
                CursorDown => return lib.step(1),
                PageUp => return lib.step(-page),
                PageDown => return lib.step(page),
                Home => return lib.jump(false),
                End => return lib.jump(true),
                LibraryLeft => return lib.shift(-1),
                LibraryRight | FocusNext => return lib.shift(1),
                LibrarySearch => {
                    lib.typing = true;
                    return;
                }
                LibraryAdd => return self.library_add(false),
                SavePlaylist => return self.save_playlist(),
                LibraryAddAlbum => return self.library_add(true),
                OpenLibrary | CloseOverlay => {
                    self.over.library = None;
                    // Leaving for the player forgets what `space` meant, so
                    // coming back asks again rather than acting on an answer
                    // given about a different sitting.
                    self.edit.add_mode = None;
                    self.edit.adding = None;
                    return;
                }
                Quit => {
                    self.quit = true;
                    return;
                }
                // The rows these act on are behind the browser. Falling
                // through would tag, move and -- worst -- delete a list that is
                // not on screen, unlike `z` and `b` below, which act on music
                // you can still hear.
                TagRow | ClearTags | CopyTagged | PasteTagged | MoveTagged | RemoveTagged => {
                    return self.note("no rows to tag here \u{2014} esc goes back".into())
                }
                // Everything else falls through on purpose: the music is still
                // playing behind this, and skipping a track should not mean
                // leaving the browser.
                _ => {}
            }
        }

        match action {
            Quit => self.quit = true,
            OpenLibrary => self.open_library(),
            LibraryLeft | LibraryRight | LibrarySearch | LibraryAdd | LibraryAddAlbum => {}
            TagRow => self.tag_row(),
            ClearTags => self.clear_tags(),
            CopyTagged => self.copy_tagged(),
            PasteTagged => self.paste_tagged(),
            MoveTagged => self.move_tagged(),
            RemoveTagged => self.remove_tagged(),
            SavePlaylist => self.save_playlist(),

            CloseOverlay => self.panels.help = false,
            Help => {
                self.panels.help = true;
                self.panels.help_guide = help::guide();
                self.edit.g_prefix = false;
                self.edit.drag = None;
                self.bars.release();
            }
            PlayPause => {
                if self.player.state.is_loading() {
                    return;
                }
                if self.player.state.state() == PlayState::Stopped {
                    self.play_track_at_cursor();
                } else {
                    self.command(&Command::TogglePause, "toggle");
                }
            }
            Stop => {
                if !self.is_mirror() {
                    self.activity.manual_end();
                }
                self.command(&Command::Stop, "stop")
            }
            Next => {
                if !self.is_mirror() {
                    self.activity.manual_end();
                }
                self.command(&Command::Next, "next")
            }
            Prev => {
                if !self.is_mirror() {
                    self.activity.manual_end();
                }
                self.command(&Command::Prev, "prev")
            }
            SeekForward => self.seek_by(5.0),
            SeekBack => self.seek_by(-5.0),
            SeekForwardBig => self.seek_by(30.0),
            SeekBackBig => self.seek_by(-30.0),
            VolumeUp => self.nudge_volume(KEY_VOLUME_STEP),
            VolumeDown => self.nudge_volume(-KEY_VOLUME_STEP),
            ToggleShuffle => {
                // Asked for as a value, not as a flip: two windows toggling at
                // once race each other into disagreeing.
                let on = !self.player.queue.lock().unwrap().shuffled();
                if self.owns(&format!("set-shuffle {on}")) {
                    self.player.queue.lock().unwrap().set_shuffle(on);
                }
                self.follow_order();
                self.note(if on { "shuffle on" } else { "shuffle off" }.into());
            }
            ShuffleNow => {
                if self.owns("shuffle-now") && self.player.shuffle_now().is_none() {
                    return self.note("nothing to shuffle".into());
                }
                // The list has been reordered; follow it rather than leaving
                // the cursor on an unrelated row.
                self.follow_order();
                self.note("shuffled".into());
            }
            CycleRepeat => {
                let next = self.player.queue.lock().unwrap().repeat().cycle();
                if self.owns(&format!("set-repeat {next}")) {
                    self.player.queue.lock().unwrap().set_repeat(next);
                }
                self.note(format!("repeat {next}"));
            }
            ToggleCrossfade => {
                let on = !self.player.crossfade();
                if self.owns(&format!("set-crossfade {on}")) {
                    self.player.set_crossfade(on);
                }
                self.note(if on {
                    "crossfade on".into()
                } else {
                    "crossfade off".into()
                });
            }
            OpenFilter => self.open_filter(),
            FilterQueue => self.open_filter_box(),
            LoadLibrary => self.load_library(),
            MoveAlbumUp => self.move_album(-1),
            MoveAlbumDown => self.move_album(1),
            ToggleEqPanel => self.panels.eq = !self.panels.eq,
            ChooseCover => self.open_chooser(),
            RetryCover => self.retry_cover(),
            OpenCover => self.open_cover(),
            PrevCover => self.cycle_cover(-1),
            NextCover => self.cycle_cover(1),
            ToggleAlbumPanel => {
                self.panels.album = !self.panels.album;
                if self.panels.album {
                    // Ask straight away rather than waiting for the next track:
                    // opening the panel onto an empty frame looks broken.
                    self.art_uri = None;
                    // Says why a cover is blocky, which is otherwise a mystery.
                    self.note(format!("album \u{2014} {}", self.graphics.name()))
                } else {
                    // Kitty holds uploaded images in the terminal's own
                    // memory; letting the protocol go is what releases one.
                    self.graphics.forget_all();
                    if self.panels.focus == Focus::Album {
                        self.panels.focus = Focus::Player;
                    }
                    self.note("album closed \u{2014} i to bring it back".into())
                }
            }
            // Just the panel. This used to open the picker whenever there was
            // one to open, which left no way to bring a closed panel back and
            // made the key useless for the thing it is named after.
            TogglePlaylistPanel => {
                self.panels.playlist = !self.panels.playlist;
                if self.panels.playlist {
                    self.panels.focus = Focus::Playlist;
                } else if self.panels.focus == Focus::Playlist {
                    self.panels.focus = Focus::Player;
                }
            }
            ToggleHistoryPanel => {
                self.panels.history = !self.panels.history;
                if self.panels.history {
                    self.panels.focus = Focus::History;
                } else if self.panels.focus == Focus::History {
                    self.panels.focus = Focus::Player;
                }
            }
            OpenImport => {
                if self.import_window.is_some() {
                    self.note("Import review is already open".into());
                } else {
                    match open_import_window(self.native_window) {
                        Ok(child) => self.import_window = Some(child),
                        Err(error) => self.note(format!("cannot open import review: {error}")),
                    }
                }
            }
            OpenPlaylistPicker => {
                // Mirrors skip startup discovery. Refresh on explicit open so
                // restored playlists also appear in already running sessions.
                let dir = self
                    .over
                    .playlist_dir
                    .clone()
                    .or_else(|| crate::paths::playlist_dir().ok().filter(|p| p.is_dir()))
                    .or_else(|| self.playlist_directory());
                if let Some(dir) = dir {
                    self.over.playlists = crate::scan_playlist_dir(&dir);
                }
                self.over.picker_cursor = 0;
                self.over.picker_scroll = 0;
                if self.over.playlists.is_empty() {
                    self.note("no playlists — set playlist_dir in config.toml".into());
                } else {
                    self.panels.picker = true;
                }
            }
            ToggleVisualizer => {
                self.vis.mode = self.vis.mode.next();
                self.note(format!("visualizer: {}", self.vis.mode.name()));
            }
            PrevVisualizer => {
                self.vis.mode = self.vis.mode.prev();
                self.note(format!("visualizer: {}", self.vis.mode.name()));
            }
            ToggleEqEnabled => {
                self.eq.enabled = !self.eq.enabled;
                self.apply_eq();
                self.note(if self.eq.enabled { "eq on" } else { "eq off" }.into());
            }
            NextEqPreset => self.step_preset(1),
            PrevEqPreset => self.step_preset(-1),
            ToggleAnimations => {
                self.fx.active = !self.fx.active;
                if !self.fx.active {
                    // Drop what is mid-flight rather than leaving a half-drawn
                    // title on screen until the next track.
                    self.fx.running = None;
                    self.look.seek_phase = 0.0;
                }
                let on = self.fx.active;
                self.note(
                    if on {
                        "animations on"
                    } else {
                        "animations off"
                    }
                    .into(),
                );
            }
            NextSeekStyle => {
                self.look.seek_style = self.look.seek_style.next();
                let name = self.look.seek_style.name();
                self.note(format!("seek bar: {name}"));
            }
            NextButtons => {
                let next = self.buttons.next();
                self.set_buttons_mode(next);
                // Say what was actually got, not what was asked for: on a
                // terminal with no protocol `auto` and `text` look the same,
                // and a toggle that reports a change nobody can see is worse
                // than one that explains itself.
                let note = match (next, self.graphics.pictures_available()) {
                    (crate::ui::graphics::Buttons::Auto, true) => {
                        "transport buttons: pictures".to_string()
                    }
                    (crate::ui::graphics::Buttons::Auto, false) => {
                        "transport buttons: pictures, but this terminal has no \
                         protocol for them -- still text"
                            .to_string()
                    }
                    (crate::ui::graphics::Buttons::Text, _) => {
                        "transport buttons: text".to_string()
                    }
                };
                self.note(note);
            }
            WidenBars | NarrowBars => {
                let by = if action == WidenBars { 1 } else { -1 };
                let next = self.vis.bars.resized(by);
                if next == self.vis.bars {
                    self.note("visualizer bars are as wide as they go".into());
                } else {
                    self.vis.bars = next;
                    self.note(format!("bar width {}", next.width));
                }
            }
            NextTheme => {
                self.look.index = (self.look.index + 1) % self.look.ids.len();
                let id = self.look.ids[self.look.index].clone();
                let (t, why) = builtin::resolve_named(&id);
                self.note(format!("{} — {why}", t.name));
                self.look.theme = t;
                self.look.theme_selection_until = Some(Instant::now() + THEME_SELECTION_FOR);
            }
            FocusNext => self.move_focus(1),
            CursorUp if self.panels.focus == Focus::History => self.move_history_selection(-1),
            CursorUp => self.move_cursor(-1),
            CursorDown if self.panels.focus == Focus::History => self.move_history_selection(1),
            CursorDown => self.move_cursor(1),
            // The shifted arrows, which the playlist module claims. Ten rows
            // rather than a screenful: `PageUp` is still there for that, and
            // the point of the pair is a predictable multiple of the bare key.
            CursorUpBig if self.panels.focus == Focus::History => self.move_history(-10),
            CursorUpBig => self.move_cursor(-10),
            CursorDownBig if self.panels.focus == Focus::History => self.move_history(10),
            CursorDownBig => self.move_cursor(10),

            EqBandPrev => self.move_eq_band(-1),
            EqBandNext => self.move_eq_band(1),
            EqGainUp => self.nudge_eq_stage(EQ_STEP_DB as f64),
            EqGainDown => self.nudge_eq_stage(-EQ_STEP_DB as f64),
            EqGainUpBig => self.nudge_eq_stage((EQ_STEP_DB * 10.0) as f64),
            EqGainDownBig => self.nudge_eq_stage(-(EQ_STEP_DB * 10.0) as f64),
            EqToggleStage => {
                let at = self.eq.stage;
                if let Some(stage) = self.eq.active_mut().stages.get_mut(at) {
                    stage.enabled = !stage.enabled;
                    self.finish_eq_edit();
                }
            }
            EqAddStage => {
                use crate::audio::dsp::apo::{BiquadKind, ChannelMask, Filter, Stage, Width};
                self.eq.active_mut().stages.push(Stage {
                    enabled: true,
                    channels: ChannelMask::ALL,
                    filter: Filter::Biquad {
                        kind: BiquadKind::Peaking,
                        frequency: 1000.0,
                        gain_db: 0.0,
                        width: Width::Q(1.0),
                        corner_frequency: false,
                    },
                });
                self.eq.stage = self.eq.active().stages.len() - 1;
                self.finish_eq_edit();
            }
            EqRemoveStage => {
                let at = self.eq.stage;
                if at < self.eq.active().stages.len() {
                    self.eq.active_mut().stages.remove(at);
                    self.eq.stage = self
                        .eq
                        .stage
                        .min(self.eq.active().stages.len().saturating_sub(1));
                    self.finish_eq_edit();
                }
            }

            FocusPrev => self.move_focus(-1),
            FocusPlayer => self.focus_module(Focus::Player),
            FocusPlaylist => self.focus_module(Focus::Playlist),
            FocusEqualizer => self.focus_module(Focus::Equalizer),
            FocusAlbum => self.focus_module(Focus::Album),
            FocusHistory => self.focus_module(Focus::History),
            PlayerSettings => self.open_settings(Focus::Player),
            OpenPanelSettings if self.panels.focus == Focus::History => self.activity_enter(),
            OpenPanelSettings => self.open_settings(self.panels.focus),
            PageUp if self.panels.focus == Focus::History => self.move_history(-10),
            PageUp => self.move_cursor(-10),
            PageDown if self.panels.focus == Focus::History => self.move_history(10),
            PageDown => self.move_cursor(10),
            Home if self.panels.focus == Focus::History => self.history_to_end(false),
            Home => self.cursor_to_end(false),
            End if self.panels.focus == Focus::History => self.history_to_end(true),
            End => self.cursor_to_end(true),
            Activate => self.play_track_at_cursor(),
        }
        if matches!(
            action,
            ToggleEqPanel | ToggleAlbumPanel | ToggleHistoryPanel | TogglePlaylistPanel
        ) {
            if !self.panel_open(self.panels.focus) {
                self.panels.focus = Focus::Player;
            }
            if self.import.is_some() {
                let layout = ImportPanels {
                    equalizer: self.panels.eq,
                    album: self.panels.album,
                    activity: self.panels.history,
                    playlist: self.panels.playlist,
                };
                if let Err(error) = layout.save() {
                    self.note(format!("cannot save import panels: {error}"));
                }
            } else {
                self.flush_settings();
            }
        }
    }

    fn seek_by(&mut self, delta: f64) {
        if !self.is_mirror() {
            self.activity.seek_end();
        }
        self.command(&Command::SeekBy(delta), &format!("seek {delta}"));
        if let Some(m) = &self.mpris {
            let pos = (self.player.state.position_secs() + delta).max(0.0);
            m.notify(crate::mpris::MprisEvent::Seeked(pos));
        }
    }

    fn step_preset(&mut self, delta: i32) {
        let n = self.eq.profiles.len() as i32;
        let index = (((self.eq.profile as i32 + delta) % n + n) % n) as usize;
        self.select_eq_profile(index);
    }

    fn eq_sample_rate(&self) -> u32 {
        if self.is_mirror() {
            // Mirrors expose the source rate. Keep the last known
            // rate while stopped, rather than compiling at an artificial 8 kHz.
            let rate = self
                .player
                .state
                .sample_rate
                .load(std::sync::atomic::Ordering::Relaxed) as u32;
            if rate == 0 {
                self.eq.compiled_rate
            } else {
                rate
            }
        } else {
            // Source metadata can differ from the device rate after resampling.
            self.player.eq.load().sample_rate
        }
    }

    fn apply_eq(&mut self) {
        let rate = self.eq_sample_rate();
        self.eq.recompile(rate);
        self.send_eq();
    }

    fn send_eq(&self) {
        if let Some(mirror) = &self.session.link {
            #[derive(serde::Serialize)]
            struct Request<'a> {
                enabled: bool,
                profile: &'a crate::audio::dsp::apo::Profile,
            }
            if let Ok(request) = serde_json::to_string(&Request {
                enabled: self.eq.enabled,
                profile: self.eq.active(),
            }) {
                mirror.send(&format!("set-eq {request}"));
            }
            return;
        }
        let rate = self.eq_sample_rate();
        self.player
            .set_eq_profile(self.eq.enabled, self.eq.active().clone(), rate);
    }

    /// Play whatever the cursor is on.
    ///
    /// By name rather than by position. This used to go straight to the local
    /// player, which is why it did nothing at all in a second window: that
    /// window's player is detached and its command receiver dropped, so the
    /// keypress vanished without a word. A position is no use over the wire
    /// either -- the two instances agree on the track, not on where it sits --
    /// so the URI is what gets sent.
    fn play_track_at_cursor(&mut self) {
        let Some(track) = self.cursor_track() else {
            return;
        };
        let uri = self
            .player
            .queue
            .lock()
            .unwrap()
            .tracks()
            .get(track)
            .map(|t| t.uri.to_string());
        if uri.as_ref().is_some_and(|uri| {
            self.import
                .as_ref()
                .is_some_and(|mode| mode.active_uris.contains(uri))
        }) {
            return self.note("that album is being removed from staging".into());
        }
        if self.player.state.state() != PlayState::Stopped && !self.is_mirror() {
            self.activity.manual_end();
        }
        match uri {
            Some(uri) => self.command(&Command::PlayIndex(track), &format!("play-uri {uri}")),
            None => self.player.send(Command::PlayIndex(track)),
        }
        // Starting playback preserves the viewport. Explicit reveal actions
        // own scrolling to a track; playback must not send a browsed list to
        // the end while its manual-scroll lock is active.
    }

    /// The track the cursor is on, translating from shown position to storage
    /// index. They differ whenever shuffle is on.
    fn cursor_track(&self) -> Option<usize> {
        self.player
            .queue
            .lock()
            .unwrap()
            .view()
            .get(self.queue.cursor)
            .copied()
    }

    /// Move the cursor by `delta` *visible* tracks.
    ///
    /// Through the rows rather than through the queue, so a folded record is
    /// stepped over instead of into. Ungrouped, every track is visible and
    /// this is the same clamp it always was.
    fn move_cursor(&mut self, delta: i32) {
        let n = self.player.queue.lock().unwrap().len();
        if n == 0 {
            return;
        }
        let next = if self.queue.rows.is_empty() {
            (self.queue.cursor as i64 + delta as i64).clamp(0, n as i64 - 1) as usize
        } else {
            self.queue.rows.step(self.queue.cursor, delta)
        };
        self.set_cursor(next);
    }

    /// Move the five-row Activity viewport through the retained recent log.
    fn move_history(&mut self, delta: i32) {
        let len = self.activity.snapshot().recent.len();
        self.panels.listens.scroll = shifted_history_offset(self.panels.listens.scroll, delta, len);
    }

    fn history_to_end(&mut self, oldest: bool) {
        self.panels.listens.scroll = if oldest {
            self.activity
                .snapshot()
                .recent
                .len()
                .saturating_sub(crate::ui::panels::history::VISIBLE_ROWS)
        } else {
            0
        };
    }

    /// The first or last track on show, for `home` and `end`.
    fn cursor_to_end(&mut self, last: bool) {
        let n = self.player.queue.lock().unwrap().len();
        if n == 0 {
            return;
        }
        let i = match self.queue.rows.ends() {
            Some((first, end)) => {
                if last {
                    end
                } else {
                    first
                }
            }
            None => {
                if last {
                    n - 1
                } else {
                    0
                }
            }
        };
        self.set_cursor(i);
    }

    /// Put the cursor back on whatever is playing, after the order moved.
    fn follow_order(&mut self) {
        self.queue.cursor = self.player.queue.lock().unwrap().view_cursor();
        self.queue.scroll = 0;
    }

    /// Move the record the cursor is in, one place up or down the list.
    ///
    /// The first move writes the order down as it currently stands and then
    /// edits that; every move after edits the same list. Arranging by hand has
    /// to start from something, and the something people expect is what they
    /// are already looking at.
    fn move_album(&mut self, delta: i32) {
        let q = self.player.queue.lock().unwrap();
        if !q.grouped_now() {
            drop(q);
            return self.note("records can only be arranged in album order".into());
        }
        let items: Vec<crate::playlist::queue::QueueItem> = q
            .view()
            .iter()
            .filter_map(|&i| q.tracks().get(i).cloned())
            .collect();
        let Some(track) = q.view().get(self.queue.cursor).copied() else {
            drop(q);
            return;
        };
        // Which record the cursor is in, named the way the order names it.
        let Some(here) = crate::playlist::group::keys(&items)
            .get(self.queue.cursor)
            .map(|k| {
                k.as_ref()
                    .map(|k| k.title().to_string())
                    .unwrap_or_default()
            })
        else {
            drop(q);
            return;
        };

        let mut order = q.manual_order().to_vec();
        if order.is_empty() {
            order = crate::playlist::group::titles_in_order(&items);
        }
        let Some(at) = order.iter().position(|t| *t == here) else {
            drop(q);
            return;
        };
        let to = at as i32 + delta;
        if to < 0 || to as usize >= order.len() {
            drop(q);
            return self.note(
                if delta < 0 {
                    "that record is already first"
                } else {
                    "that record is already last"
                }
                .into(),
            );
        }
        order.swap(at, to as usize);
        drop(q);
        if self.owns(&format!("set-album-order {}", order.join("\u{1f}"))) {
            self.player.queue.lock().unwrap().set_manual_order(order);
        }
        // Follow the record: the cursor was on a track, and the track moved.
        let cursor = self
            .player
            .queue
            .lock()
            .unwrap()
            .view_position(track)
            .unwrap_or(self.queue.cursor);
        self.queue.cursor = cursor;
        self.note(format!(
            "moved {} {}",
            if here.is_empty() {
                "the untagged tracks"
            } else {
                &here
            },
            if delta < 0 { "up" } else { "down" }
        ))
    }

    /// Fold a record away, or open it again.
    fn toggle_fold(&mut self, title: &str) {
        if !self.queue.folded.remove(title) {
            self.queue.folded.insert(title.to_string());
        }
        self.queue.fold_gen = self.queue.fold_gen.wrapping_add(1);
    }

    fn set_cursor(&mut self, i: usize) {
        self.queue.cursor = i;
    }

    fn note(&mut self, msg: String) {
        self.status = Some((msg, Instant::now()));
    }

    /// A scrollbar was just pressed or dragged to `above`: apply it to
    /// whatever that bar scrolls, and move that list's cursor into the view
    /// it now shows -- or the next frame's own clamp would pull `above` right
    /// back to wherever the cursor still is, and the thumb would snap back
    /// under the pointer. See `starcore::chrome::scrollbar::Scrollbars` for the
    /// contract this keeps: `above` here is exactly what the matching
    /// `record`/`draw` must be called with next frame.
    fn scroll_bar_to(&mut self, bar: Bar, above: u32) {
        let above = above as usize;
        let height = self
            .bars
            .track_of(bar)
            .map(|t| t.height as usize)
            .unwrap_or(0);
        match bar {
            Bar::Playlist => {
                self.queue.scroll = above;
                self.queue.cursor =
                    self.queue
                        .rows
                        .cursor_after_scroll(self.queue.cursor, above, height);
            }
            Bar::Library(c) => {
                let Some(lib) = &mut self.over.library else {
                    return;
                };
                let cursor =
                    starcore::list::cursor_into_view(lib.cursor(c), above, height, lib.len(c));
                lib.set_scroll(c, above);
                // `select` is what a click already does: it also focuses the
                // column and cascades the columns to its right, which is
                // right here too -- a drag that moves the cursor is choosing
                // a different artist or record, not merely scrolling past it.
                lib.select(c, cursor);
            }
            Bar::History => {
                // A free offset, not tied to a cursor: nothing else to move.
                self.panels.listens.scroll = above;
            }
            Bar::Files => {
                let Some(files) = &mut self.over.files else {
                    return;
                };
                files.cursor = starcore::list::cursor_into_view(
                    files.cursor,
                    above,
                    height,
                    files.entries.len(),
                );
                files.scroll = above;
            }
            Bar::Chooser => {
                let Some(c) = &mut self.over.chooser else {
                    return;
                };
                c.cursor = starcore::list::cursor_into_view(c.cursor, above, height, c.rows.len());
                c.scroll = above;
            }
            Bar::Picker => {
                self.over.picker_cursor = starcore::list::cursor_into_view(
                    self.over.picker_cursor,
                    above,
                    height,
                    self.over.playlists.len(),
                );
                self.over.picker_scroll = above;
            }
        }
    }

    /// Route a mouse event to whatever is under the pointer.
    ///
    /// Every hit test goes through `regions` and the panels' own geometry
    /// functions, so a click lands on the thing the user can see rather than on
    /// a rect reconstructed by eye.
    fn handle_mouse(&mut self, m: MouseEvent, full: Rect) {
        if self.panels.help {
            let area = self.regions(full).map_or(full, |r| r.area);
            let outcome = self.panels.help_guide.pointer_cell(
                area,
                m.column,
                m.row,
                matches!(m.kind, MouseEventKind::Down(MouseButton::Left)),
                match m.kind {
                    MouseEventKind::ScrollUp => Some(false),
                    MouseEventKind::ScrollDown => Some(true),
                    _ => None,
                },
            );
            if outcome == starcore::help::Outcome::Close {
                self.panels.help = false;
            }
            return;
        }
        if matches!(m.kind, MouseEventKind::Down(_))
            && !self.overlay_open()
            && self.over.files.is_none()
            && self.over.library.is_none()
        {
            if let Some(r) = self.regions(full) {
                let pane = [
                    (Some(r.player), Focus::Player),
                    (r.equalizer, Focus::Equalizer),
                    (r.album, Focus::Album),
                    (r.history, Focus::History),
                    (r.playlist, Focus::Playlist),
                ]
                .into_iter()
                .find(|(rect, _)| rect.is_some_and(|rect| hit(rect, m.column, m.row)))
                .map(|(_, focus)| focus);
                if let Some(focus) = pane.filter(|focus| *focus != self.panels.focus) {
                    self.panels.focus = focus;
                    self.edit.drag = None;
                    self.edit.last_click = ClickTracker::default();
                    self.bars.release();
                    return;
                }
            }
        }
        // A scrollbar answers for its own press, drag and release before
        // anything else gets a look at the event -- including the overlay
        // checks just below, so a modal's own bar (chooser, picker) is the
        // only one still live while it is up, per `draw_overlays`.
        match m.kind {
            MouseEventKind::Down(MouseButton::Left) => {
                if let Some((bar, above)) = self.bars.press(m.column, m.row) {
                    self.scroll_bar_to(bar, above);
                    return;
                }
            }
            MouseEventKind::Drag(MouseButton::Left) => {
                if let Some((bar, above)) = self.bars.drag(m.row) {
                    self.scroll_bar_to(bar, above);
                    return;
                }
            }
            MouseEventKind::Up(MouseButton::Left) => {
                self.bars.release();
                // The overlay early-returns just below would otherwise
                // swallow this before the seek/volume drag arm further down
                // ever saw it, leaving a held drag stuck past the release
                // that ended it.
                self.edit.drag = None;
            }
            _ => {}
        }

        // Overlays are modal: while one is up nothing behind it can be clicked.
        if self.over.resume.is_some()
            || self.panels.help
            || self.edit.eq_value.is_some()
            || self.edit.eq_profiles.is_some()
        {
            return;
        }
        let Some(r) = self.regions(full) else { return };
        let (x, y) = (m.column, m.row);

        // Every state `draw` returns early for needs a branch here, or the
        // panels underneath -- drawn, but stale -- take the click. The cover
        // chooser had no branch at all, which is why clicking under it could
        // start a different track.
        if self.over.settings.is_some() {
            return self.settings_mouse(m, r.area);
        }
        if self.over.playlist_add.is_some() {
            return self.playlist_add_mouse(m, r.area);
        }
        if self.over.chooser.is_some() {
            return self.chooser_mouse(m, r.area);
        }
        if self.over.files.is_some() {
            let browse = Rect {
                height: r.area.height.saturating_sub(r.status.height),
                ..r.area
            };
            return self.files_mouse(m, browse);
        }
        if self.panels.picker {
            return self.picker_mouse(m, r.area);
        }
        if self.over.library.is_some() {
            return self.library_mouse(m, r.area);
        }

        match m.kind {
            MouseEventKind::Drag(MouseButton::Left) => match self.edit.drag {
                Some(Drag::Seek) => self.seek_to_x(&r, x),
                Some(Drag::Volume) => self.volume_at_x(&r, x),
                None => {}
            },
            MouseEventKind::Up(MouseButton::Left) => self.edit.drag = None,

            MouseEventKind::ScrollUp | MouseEventKind::ScrollDown => {
                let up = m.kind == MouseEventKind::ScrollUp;
                let g = self.player_geometry(&r);
                if let Some(g) = &g {
                    // Over a control, the wheel adjusts that control.
                    if g.controls.volume.is_some_and(|v| hit(v, x, y)) {
                        return self.nudge_volume(if up { VOLUME_STEP } else { -VOLUME_STEP });
                    }
                    if hit(g.seek_row, x, y) {
                        return self.seek_by(if up { 5.0 } else { -5.0 });
                    }
                    if hit(g.visualizer, x, y) {
                        return self.handle(if up {
                            Action::ToggleVisualizer
                        } else {
                            Action::PrevVisualizer
                        });
                    }
                }
                if let Some(rect) = r.album {
                    if hit(rect, x, y) {
                        let g = crate::ui::panels::album::geometry(
                            rect,
                            self.show_cover(),
                            self.cell_aspect(),
                        );
                        if g.is_some_and(|g| hit(g.art, x, y)) {
                            return self.cycle_cover(if up { -1 } else { 1 });
                        }
                        return;
                    }
                }
                if let Some(rect) = r.equalizer {
                    if hit(rect, x, y) {
                        self.panels.focus = Focus::Equalizer;
                        self.move_eq_band(if up { -1 } else { 1 });
                        return;
                    }
                }
                if let Some(rect) = r.history {
                    if hit(rect, x, y) {
                        self.panels.focus = Focus::History;
                        return self.move_history(if up { -3 } else { 3 });
                    }
                }
                // Otherwise it scrolls the list, which is what a wheel is for.
                self.move_cursor(if up { -3 } else { 3 });
            }

            MouseEventKind::Down(MouseButton::Left) => {
                let double = self.register_click(x, y);

                // The close mark first: it sits on the panel's own border, so
                // the panel would otherwise swallow the click.
                if let Some(rect) = r.playlist {
                    // The same list the renderer drew, or the hit boxes land
                    // beside the words rather than on them.
                    let words = self.playlist_header();
                    match header::hit(rect, &words, x, y) {
                        Some(header::Item::Close) => {
                            self.panels.playlist = false;
                            self.panels.focus = Focus::Player;
                            return self.note("playlist closed — p to bring it back".into());
                        }
                        Some(header::Item::Settings) => return self.open_settings(Focus::Playlist),
                        Some(header::Item::Filter) => return self.open_filter(),
                        Some(header::Item::Gravity) => return self.open_gravity(),
                        Some(header::Item::Copy) => return self.copy_tagged(),
                        Some(header::Item::Put(_)) => return self.paste_tagged(),
                        Some(header::Item::Move) => return self.move_tagged(),
                        Some(header::Item::Remove) => return self.remove_tagged(),
                        Some(header::Item::Untag) => return self.clear_tags(),
                        // The count names the mode; it is not a button.
                        Some(header::Item::Tagged(_)) => return,
                        None => {}
                    }
                    if hit(rect, x, y) {
                        return self.playlist_click(rect, x, y, double);
                    }
                }
                if let Some(rect) = r.album {
                    match header::hit(rect, header::PLAIN, x, y) {
                        Some(header::Item::Close) => {
                            self.panels.album = false;
                            self.graphics.forget_all();
                            if self.panels.focus == Focus::Album {
                                self.panels.focus = Focus::Player;
                            }
                            return self.note("album closed \u{2014} i to bring it back".into());
                        }
                        Some(header::Item::Settings) => return self.open_settings(Focus::Album),
                        // Not offered by this panel, so never reported for it.
                        // Spelled out rather than matched with `_`, so the
                        // next word added here has to be thought about.
                        Some(header::Item::Filter | header::Item::Gravity) => {}
                        // Only the playlist has rows to tag.
                        Some(
                            header::Item::Tagged(_)
                            | header::Item::Copy
                            | header::Item::Put(_)
                            | header::Item::Move
                            | header::Item::Remove
                            | header::Item::Untag,
                        ) => {}
                        None => {}
                    }
                    if hit(rect, x, y) {
                        self.panels.focus = Focus::Album;
                        let item = self.player.current_item();
                        let album = self
                            .current_uri()
                            .zip(self.art.as_ref())
                            .and_then(|(uri, w)| w.album_for(&uri));
                        let fallback_album = item.as_ref().and_then(|i| i.album.as_deref());
                        let fallback_artist = item.as_ref().and_then(|i| i.artist.as_deref());
                        // The retry word first: it sits on the detail lines,
                        // which would otherwise swallow the click.
                        if self.album_retry_rect(rect).is_some_and(|r| hit(r, x, y)) {
                            return self.retry_cover();
                        }
                        if let Some((previous, next)) = album::cover_controls(
                            rect,
                            self.show_cover(),
                            self.cell_aspect(),
                            album.as_deref(),
                            fallback_album,
                            fallback_artist,
                        ) {
                            if hit(previous, x, y) {
                                return self.cycle_cover(-1);
                            }
                            if hit(next, x, y) {
                                return self.cycle_cover(1);
                            }
                        }
                        let g = crate::ui::panels::album::geometry(
                            rect,
                            self.show_cover(),
                            self.cell_aspect(),
                        );
                        if g.is_some_and(|g| hit(g.art, x, y)) {
                            return self.open_cover();
                        }
                        if album::catalog_rect(
                            rect,
                            self.show_cover(),
                            self.cell_aspect(),
                            album.as_deref(),
                            fallback_album,
                            fallback_artist,
                            album::Kind::Title,
                        )
                        .is_some_and(|r| hit(r, x, y))
                        {
                            return self.open_catalog(crate::library::art::CatalogTarget::Album);
                        }
                        if album::catalog_rect(
                            rect,
                            self.show_cover(),
                            self.cell_aspect(),
                            album.as_deref(),
                            fallback_album,
                            fallback_artist,
                            album::Kind::Artist,
                        )
                        .is_some_and(|r| hit(r, x, y))
                        {
                            return self.open_catalog(crate::library::art::CatalogTarget::Artist);
                        }
                        return;
                    }
                }
                if let Some(rect) = r.equalizer {
                    match header::hit(rect, header::PLAIN, x, y) {
                        Some(header::Item::Close) => {
                            self.panels.eq = false;
                            self.panels.focus = Focus::Player;
                            return self.note("equalizer closed — alt+g to bring it back".into());
                        }
                        Some(header::Item::Settings) => {
                            return self.open_settings(Focus::Equalizer)
                        }
                        Some(header::Item::Filter | header::Item::Gravity) => {}
                        // Only the playlist has rows to tag.
                        Some(
                            header::Item::Tagged(_)
                            | header::Item::Copy
                            | header::Item::Put(_)
                            | header::Item::Move
                            | header::Item::Remove
                            | header::Item::Untag,
                        ) => {}
                        None => {}
                    }
                    if hit(rect, x, y) {
                        return self.equalizer_click(rect, x, y);
                    }
                }
                if let Some(rect) = r.history {
                    match header::hit(rect, header::PLAIN, x, y) {
                        Some(header::Item::Close) => {
                            self.panels.history = false;
                            self.panels.focus = Focus::Player;
                            return self.note("activity closed — alt+s to bring it back".into());
                        }
                        Some(header::Item::Settings) => return self.open_settings(Focus::History),
                        _ => {}
                    }
                    if hit(rect, x, y) {
                        self.panels.focus = Focus::History;
                        // Click selects a listen; a second click plays it.
                        if let Some(index) = self.history_row_at(rect, x, y) {
                            // Keyed on the row, not the cell: a double click
                            // that drifts sideways is still the same listen.
                            let again = self.register_click(rect.x, y);
                            self.select_history(index);
                            if again {
                                self.play_activity(index);
                            }
                        }
                        return;
                    }
                }
                if hit(r.status, x, y) {
                    return self.status_click(r.status, x);
                }
                if hit(r.player, x, y) {
                    self.player_click(&r, x, y);
                }
            }

            MouseEventKind::Down(MouseButton::Right) => {
                if let Some(index) = r.history.and_then(|rect| self.history_row_at(rect, x, y)) {
                    return self.open_activity_menu(index);
                }
                if let Some(rect) = r.playlist {
                    if self.import.is_some() {
                        let index = self
                            .playlist_album_at(rect, x, y)
                            .or_else(|| self.playlist_track_at(rect, x, y));
                        if let Some(index) = index {
                            if let Some(source) = self.queue.items.get(index).cloned() {
                                self.open_import_album_menu(source, index);
                            }
                        }
                        // Never fall through to the ordinary per-track menu in
                        // the staging inbox, even if a stale row could not be
                        // resolved after a refresh.
                        return;
                    }
                    if let Some(index) = self.playlist_track_at(rect, x, y) {
                        let source = self.queue.items.get(index).cloned();
                        if let Some(source) = source {
                            self.panels.focus = Focus::Playlist;
                            self.set_cursor(index);
                            return self.open_track_menu(source, index);
                        }
                    }
                }
                // The player keeps its easy play/pause gesture.
                if hit(r.player, x, y) {
                    self.handle(Action::PlayPause);
                }
            }
            _ => {}
        }
    }

    fn equalizer_click(&mut self, rect: Rect, x: u16, y: u16) {
        self.panels.focus = Focus::Equalizer;
        let Some(g) = equalizer::geometry(rect, &self.eq.active().name) else {
            return;
        };
        if hit(g.toggle, x, y) {
            return self.handle(Action::ToggleEqEnabled);
        }
        if hit(g.preset_prev, x, y) {
            return self.handle(Action::PrevEqPreset);
        }
        if hit(g.preset_next, x, y) {
            return self.handle(Action::NextEqPreset);
        }
        if hit(g.rows, x, y) {
            let scroll =
                equalizer::clamp_scroll(self.eq.stage, self.eq.scroll, g.rows.height as usize);
            let row = scroll + y.saturating_sub(g.rows.y) as usize;
            if row < self.eq.active().stages.len() {
                self.eq.stage = row;
            }
        }
    }

    /// The docked panels, in the order focus walks them.
    ///
    /// Screen order, top to bottom, so `Tab` moves down the window and
    /// `shift+Tab` back up it rather than following the order the variants
    /// happen to be declared in.
    const FOCUS_ORDER: [Focus; 5] = [
        Focus::Player,
        Focus::Album,
        Focus::Equalizer,
        Focus::History,
        Focus::Playlist,
    ];

    /// Is this panel open, and therefore worth focusing?
    ///
    /// The player is always open -- it is the window.
    fn panel_open(&self, f: Focus) -> bool {
        match f {
            Focus::Player => true,
            Focus::Album => self.panels.album,
            Focus::Equalizer => self.panels.eq,
            Focus::History => self.panels.history,
            Focus::Playlist => self.panels.playlist,
        }
    }

    /// Walk focus `step` places through the open panels.
    ///
    /// Skips what is closed rather than landing on a panel nobody can see,
    /// and gives up after a full lap so a window with everything but the
    /// player closed does not spin.
    fn move_focus(&mut self, step: i32) {
        let mut focus = starcore::panes::Focus::new(Some(self.panels.focus));
        let next = if let Some(geometry) = &self.panels.cell_geometry {
            focus.step(geometry, step > 0)
        } else {
            let order: Vec<_> = Self::FOCUS_ORDER
                .into_iter()
                .filter(|&id| self.panel_open(id))
                .collect();
            focus.step_in(&order, step > 0)
        };
        if let Some(next) = next {
            self.panels.focus = next;
            self.panels.responsive_focus.request(next);
            self.note(format!("focus: {}", focus_name(next)));
        }
    }

    /// Focus one panel by name, opening it if it is closed.
    ///
    /// Opening rather than refusing: the key names a destination, and a jump
    /// that silently does nothing because the panel is shut is a key that
    /// looks broken.
    fn focus_module(&mut self, f: Focus) {
        match f {
            Focus::Player => {}
            Focus::Album => self.panels.album = true,
            Focus::Equalizer => self.panels.eq = true,
            Focus::History => self.panels.history = true,
            Focus::Playlist => self.panels.playlist = true,
        }
        self.panels.focus = f;
        self.note(format!("focus: {}", focus_name(f)));
    }

    /// Move the equalizer's selected band, without wrapping.
    ///
    /// Stopping at the ends rather than wrapping: the bands are a frequency
    /// axis, and running off 16 kHz back to 60 Hz is a jump across the whole
    /// spectrum for one keypress.
    fn move_eq_band(&mut self, step: i32) {
        let last = self.eq.active().stages.len().saturating_sub(1) as i32;
        self.eq.stage = (self.eq.stage as i32 + step).clamp(0, last) as usize;
        // The docked panel has four filter rows at its normal height. Keep the
        // stored viewport in sync so drawing and mouse hit-testing share the
        // same coordinate system.
        self.eq.scroll = equalizer::clamp_scroll(self.eq.stage, self.eq.scroll, 4);
        self.note(format!("eq stage {}", self.eq.stage + 1));
    }

    fn nudge_eq_stage(&mut self, delta: f64) {
        use crate::audio::dsp::apo::Filter;
        let stage = self.eq.stage;
        let mut changed = false;
        if let Some(row) = self.eq.active_mut().stages.get_mut(stage) {
            match &mut row.filter {
                Filter::Preamp { gain_db } | Filter::Biquad { gain_db, .. } => {
                    *gain_db = (*gain_db + delta).clamp(-24.0, 24.0);
                    changed = true;
                }
                Filter::GraphicEq { points } => {
                    for (_, gain) in points {
                        *gain = (*gain + delta).clamp(-24.0, 24.0);
                    }
                    changed = true;
                }
                Filter::Iir { .. } => {}
            }
        }
        if !changed {
            return self.note("open settings to edit this stage's exact values".into());
        }
        self.eq.enabled = true;
        let _ = self.eq.persist_drafts();
        self.apply_eq();
        self.note(format!("eq stage {} gain {delta:+.0} dB", stage + 1));
    }

    fn begin_eq_value(&mut self, field: EqField) {
        use crate::audio::dsp::apo::{Filter, Width};
        if matches!(
            field,
            EqField::RenameProfile | EqField::SaveAsProfile | EqField::NewProfile
        ) {
            self.begin_eq_name(field);
            return;
        }
        let Some(stage) = self.eq.active().stages.get(self.eq.stage) else {
            return;
        };
        let value = match (&stage.filter, field) {
            (Filter::Preamp { gain_db }, EqField::Gain) => gain_db.to_string(),
            (Filter::Biquad { frequency, .. }, EqField::Frequency) => frequency.to_string(),
            (Filter::Biquad { gain_db, .. }, EqField::Gain) => gain_db.to_string(),
            (Filter::Biquad { width, .. }, EqField::Width) => match width {
                Width::Q(v) | Width::Bandwidth(v) | Width::Slope(v) => v.to_string(),
            },
            (Filter::GraphicEq { points }, EqField::GraphicPoints) => points
                .iter()
                .map(|(f, g)| format!("{f} {g}"))
                .collect::<Vec<_>>()
                .join("; "),
            (
                Filter::Iir {
                    numerator,
                    denominator,
                },
                EqField::IirCoefficients,
            ) => numerator
                .iter()
                .chain(denominator)
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join(" "),
            _ => return,
        };
        self.over.settings = None;
        self.edit.eq_value = Some(EqInput {
            field,
            value,
            target: self.eq.profile,
            error: String::new(),
        });
    }

    fn eq_value_type(&mut self, key: starcore::crossterm::event::KeyEvent) -> bool {
        use starcore::crossterm::event::{KeyCode, KeyModifiers};
        let Some(input) = &mut self.edit.eq_value else {
            return false;
        };
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        match key.code {
            KeyCode::Esc => self.edit.eq_value = None,
            KeyCode::Char('u') if ctrl => input.value.clear(),
            KeyCode::Char(c)
                if !ctrl
                    && matches!(
                        input.field,
                        EqField::RenameProfile | EqField::SaveAsProfile | EqField::NewProfile
                    ) =>
            {
                input.value.push(c)
            }
            KeyCode::Char(c) if !ctrl && (c.is_ascii_digit() || ".+-eE; ".contains(c)) => {
                input.value.push(c)
            }
            KeyCode::Backspace => {
                input.value.pop();
            }
            KeyCode::Enter => {
                let field = input.field;
                let target = input.target;
                let text = input.value.trim().to_string();
                self.edit.eq_value = None;
                if matches!(
                    field,
                    EqField::RenameProfile | EqField::SaveAsProfile | EqField::NewProfile
                ) {
                    if let Err(error) = self.commit_eq_name(field, &text, target) {
                        self.edit.eq_value = Some(EqInput {
                            field,
                            target,
                            value: text,
                            error: error.to_string(),
                        });
                    }
                    return true;
                }
                let value = text.parse::<f64>().unwrap_or(f64::NAN);
                if matches!(field, EqField::Frequency | EqField::Gain | EqField::Width)
                    && !value.is_finite()
                {
                    self.edit.eq_value = Some(EqInput {
                        field,
                        target,
                        value: text,
                        error: "Enter a finite number.".into(),
                    });
                    return true;
                }
                if matches!(field, EqField::Frequency | EqField::Width) && value <= 0.0 {
                    self.edit.eq_value = Some(EqInput {
                        field,
                        target,
                        value: text,
                        error: "Frequency and Q/bandwidth must be positive.".into(),
                    });
                    return true;
                }
                use crate::audio::dsp::apo::{Filter, Width};
                let before = self.eq.active().clone();
                let at = self.eq.stage;
                if let Some(stage) = self.eq.active_mut().stages.get_mut(at) {
                    match (&mut stage.filter, field) {
                        (Filter::Preamp { gain_db }, EqField::Gain) => *gain_db = value,
                        (Filter::Biquad { frequency, .. }, EqField::Frequency) => {
                            *frequency = value
                        }
                        (Filter::Biquad { gain_db, .. }, EqField::Gain) => *gain_db = value,
                        (Filter::Biquad { width, .. }, EqField::Width) => match width {
                            Width::Q(v) | Width::Bandwidth(v) | Width::Slope(v) => *v = value,
                        },
                        (Filter::GraphicEq { points }, EqField::GraphicPoints) => {
                            let parsed = text
                                .split(';')
                                .filter(|s| !s.trim().is_empty())
                                .map(|pair| {
                                    pair.split_whitespace()
                                        .map(str::parse::<f64>)
                                        .collect::<Result<Vec<_>, _>>()
                                })
                                .collect::<Result<Vec<_>, _>>();
                            let Ok(values) = parsed else {
                                self.note("GraphicEQ needs `frequency gain; ...` pairs".into());
                                return true;
                            };
                            if values.len() < 2
                                || values.iter().any(|p| {
                                    p.len() != 2
                                        || p[0] <= 0.0
                                        || !p[0].is_finite()
                                        || !p[1].is_finite()
                                })
                            {
                                self.note("GraphicEQ needs at least two valid points".into());
                                return true;
                            }
                            let mut edited =
                                values.into_iter().map(|p| (p[0], p[1])).collect::<Vec<_>>();
                            edited.sort_by(|a, b| a.0.total_cmp(&b.0));
                            if edited.windows(2).any(|pair| pair[0].0 == pair[1].0) {
                                self.note("GraphicEQ frequencies must be unique".into());
                                return true;
                            }
                            *points = edited;
                        }
                        (
                            Filter::Iir {
                                numerator,
                                denominator,
                            },
                            EqField::IirCoefficients,
                        ) => {
                            let parsed = text
                                .split_whitespace()
                                .map(str::parse::<f64>)
                                .collect::<Result<Vec<_>, _>>();
                            let Ok(values) = parsed else {
                                self.note("IIR coefficients must all be numbers".into());
                                return true;
                            };
                            if values.len() < 4
                                || values.len() % 2 != 0
                                || values[values.len() / 2] == 0.0
                                || values.iter().any(|v| !v.is_finite())
                            {
                                self.note(
                                    "IIR needs equal b/a coefficient lists and nonzero a0".into(),
                                );
                                return true;
                            }
                            let half = values.len() / 2;
                            *numerator = values[..half].to_vec();
                            *denominator = values[half..].to_vec();
                        }
                        _ => {}
                    }
                }
                if let Err(error) = self.eq.active().validate() {
                    self.eq.profiles[self.eq.profile] = before;
                    self.edit.eq_value = Some(EqInput {
                        field,
                        target,
                        value: text,
                        error: error.to_string(),
                    });
                    return true;
                }
                self.finish_eq_edit();
            }
            _ => {}
        }
        true
    }

    fn eq_value_paste(&mut self, pasted: &str) -> bool {
        let Some(input) = &mut self.edit.eq_value else {
            return false;
        };
        input.value.push_str(pasted.trim());
        true
    }

    fn finish_eq_edit(&mut self) {
        match self.eq.persist_drafts() {
            Ok(()) => {
                self.note("EQ adjusted · unsaved edits · Save or Save As to keep a profile".into())
            }
            Err(error) => self.note(format!("EQ changed; draft recovery failed: {error}")),
        }
        self.eq.enabled = true;
        self.apply_eq();
        self.refresh_settings();
    }

    fn player_geometry(&self, r: &Regions) -> Option<player::Geometry> {
        let repeat = self.player.queue.lock().unwrap().repeat();
        player::geometry(
            r.player,
            self.player.state.position_secs(),
            self.player.state.duration_secs(),
            repeat,
            self.look.glyphs,
        )
    }

    /// Open the playlist on the track the transport is describing.
    ///
    /// A filter or folded record must not make this look like it failed: the
    /// point of clicking the title is to reveal the track, not merely to open
    /// a panel in which it may still be absent.
    fn focus_playing_track(&mut self) {
        let current = {
            let q = self.player.queue.lock().unwrap();
            q.current_index().map(|_| {
                let items = q
                    .view()
                    .iter()
                    .filter_map(|&i| q.tracks().get(i).cloned())
                    .collect::<Vec<_>>();
                (q.view_cursor(), items)
            })
        };
        let Some((cursor, items)) = current else {
            return self.note("nothing is playing".into());
        };

        self.reveal_playlist_track(cursor, &items);
        self.note("playing track selected in playlist".into());
    }

    fn focus_selected_track(&mut self) {
        let items = {
            let q = self.player.queue.lock().unwrap();
            q.view()
                .iter()
                .filter_map(|&i| q.tracks().get(i).cloned())
                .collect::<Vec<_>>()
        };
        if self.queue.cursor >= items.len() {
            return self.note("no track selected".into());
        }
        self.reveal_playlist_track(self.queue.cursor, &items);
        self.note("selected track revealed in playlist".into());
    }

    fn reveal_playlist_track(&mut self, cursor: usize, items: &[QueueItem]) {
        if self.session_grouped() {
            if let Some(fold) = playlist::fold_for_track(items, cursor) {
                if self.queue.folded.remove(&fold) {
                    self.queue.fold_gen = self.queue.fold_gen.wrapping_add(1);
                }
            }
        }
        if !self.edit.words.is_empty() {
            self.saving.filter_dirty = true;
            self.edit.words.clear();
            self.edit.typing = None;
            self.edit.gen = self.edit.gen.wrapping_add(1);
        }
        self.queue.cursor = cursor;
        self.queue.scroll = usize::MAX;
        self.panels.playlist = true;
        self.panels.focus = Focus::Playlist;
    }

    fn player_click(&mut self, r: &Regions, x: u16, y: u16) {
        self.panels.focus = Focus::Player;
        let Some(g) = self.player_geometry(r) else {
            return;
        };
        let title = Rect {
            x: g.title.x.saturating_add(1),
            width: g.title.width.saturating_sub(2),
            ..g.title
        };
        if hit(title, x, y) {
            return self.focus_playing_track();
        }
        let c = &g.controls;

        if hit(c.prev, x, y) {
            return self.handle(Action::Prev);
        }
        if hit(c.play, x, y) {
            return self.play_pause();
        }
        if hit(c.stop, x, y) {
            return self.handle(Action::Stop);
        }
        if hit(c.next, x, y) {
            return self.handle(Action::Next);
        }
        if c.volume.is_some_and(|v| hit(v, x, y)) {
            self.edit.drag = Some(Drag::Volume);
            return self.volume_at_x(r, x);
        }
        if g.seek.is_some_and(|s| hit(s, x, y)) {
            self.edit.drag = Some(Drag::Seek);
            return self.seek_to_x(r, x);
        }
        if hit(g.visualizer, x, y) {
            self.handle(Action::ToggleVisualizer)
        }
    }

    fn playlist_click(&mut self, rect: Rect, x: u16, y: u16, double: bool) {
        self.panels.focus = Focus::Playlist;
        // The same rect the rows were drawn into, so a click lands on the
        // track it is pointing at rather than the one above it.
        let inner = playlist::list_rect(rect);
        if !hit(inner, x, y) {
            return;
        }
        // The same rows the last frame drew, so a divider does not shift a
        // click onto its neighbour.
        let row = self.queue.scroll + (y - inner.y) as usize;
        let i = match self.queue.rows.rows().get(row) {
            // A heading folds its record away and opens it again. Selecting
            // the first track under it was the other candidate, and it is what
            // clicking that track already does.
            Some(playlist::Row::Section { fold, .. }) => {
                let fold = fold.clone();
                return self.toggle_fold(&fold);
            }
            Some(&playlist::Row::Track(i)) => i,
            None => return,
        };
        if i >= self.player.queue.lock().unwrap().len() {
            return;
        }
        self.set_cursor(i);
        // One click selects, two plays -- the file-manager convention, and it
        // keeps a stray click from interrupting what is already playing.
        if double {
            self.handle(Action::Activate);
        }
    }

    fn playlist_track_at(&self, rect: Rect, x: u16, y: u16) -> Option<usize> {
        let inner = playlist::list_rect(rect);
        if !hit(inner, x, y) {
            return None;
        }
        let row = self.queue.scroll + (y - inner.y) as usize;
        match self.queue.rows.rows().get(row) {
            Some(&playlist::Row::Track(index)) if index < self.queue.items.len() => Some(index),
            _ => None,
        }
    }

    fn playlist_album_at(&self, rect: Rect, x: u16, y: u16) -> Option<usize> {
        let inner = playlist::list_rect(rect);
        if !hit(inner, x, y) {
            return None;
        }
        let row = self.queue.scroll + (y - inner.y) as usize;
        match self.queue.rows.rows().get(row) {
            Some(playlist::Row::Section { .. }) => self.queue.rows.track_for_section(row),
            _ => None,
        }
    }

    fn chooser_mouse(&mut self, m: MouseEvent, area: Rect) {
        let Some(state) = &self.over.chooser else {
            return;
        };
        let (rows, scroll) = (state.rows.len(), state.scroll);
        match m.kind {
            MouseEventKind::ScrollUp => self.move_chooser(-3),
            MouseEventKind::ScrollDown => self.move_chooser(3),
            MouseEventKind::Down(MouseButton::Left) => {
                if let Some(index) = chooser::hit(area, rows, scroll, m.column, m.row) {
                    self.over.chooser.as_mut().unwrap().cursor = index;
                    self.take_chosen_cover();
                } else if !hit(chooser::rect(area, rows), m.column, m.row) {
                    self.over.chooser = None;
                }
            }
            _ => {}
        }
    }

    fn files_mouse(&mut self, m: MouseEvent, area: Rect) {
        use crate::ui::panels::files;
        let Some(browser) = &mut self.over.files else {
            return;
        };
        if !hit(area, m.column, m.row) {
            return;
        }
        let code = match m.kind {
            MouseEventKind::ScrollUp => {
                browser.move_by(-3);
                return;
            }
            MouseEventKind::ScrollDown => {
                browser.move_by(3);
                return;
            }
            MouseEventKind::Down(MouseButton::Left) => {
                if let Some((_, action)) = files::controls(area, browser.purpose)
                    .into_iter()
                    .find(|(r, _)| hit(*r, m.column, m.row))
                {
                    match action {
                        "parent" => KeyCode::Left,
                        "save" => KeyCode::Char('s'),
                        "close" => KeyCode::Esc,
                        _ => KeyCode::Enter,
                    }
                } else {
                    let list = files::list_rect(area, browser.purpose);
                    if !hit(list, m.column, m.row) {
                        return;
                    }
                    let scroll = starcore::list::clamp_scroll(
                        browser.cursor,
                        browser.scroll,
                        usize::from(list.height),
                    );
                    let index = scroll + usize::from(m.row - list.y);
                    if index >= browser.entries.len() {
                        return;
                    }
                    if browser.cursor != index {
                        browser.confirm = None;
                    }
                    browser.cursor = index;
                    if !self.register_click(m.column, m.row) {
                        return;
                    }
                    KeyCode::Enter
                }
            }
            _ => return,
        };
        self.file_browser_key(KeyEvent::new(code, KeyModifiers::NONE));
    }

    fn playlist_add_mouse(&mut self, m: MouseEvent, area: Rect) {
        let Some(state) = &self.over.playlist_add else {
            return;
        };
        let rows = Self::playlist_add_len(state);
        let scroll = state.scroll;
        match m.kind {
            MouseEventKind::ScrollUp => self.move_playlist_add(-3),
            MouseEventKind::ScrollDown => self.move_playlist_add(3),
            MouseEventKind::Down(MouseButton::Left) => {
                let Some(index) = settings::hit(area, rows, scroll, m.column, m.row) else {
                    // Clicking outside a modal dismisses it.
                    self.over.playlist_add = None;
                    return;
                };
                if let Some(state) = &mut self.over.playlist_add {
                    state.cursor = index;
                }
                self.take_playlist_add();
            }
            _ => {}
        }
    }

    /// The settings list under the pointer.
    ///
    /// A single click acts, unlike the playlist picker where one selects and
    /// two load. These rows are switches: selecting one without flipping it
    /// would be a step that achieves nothing.
    fn settings_mouse(&mut self, m: MouseEvent, area: Rect) {
        let (x, y) = (m.column, m.row);
        let Some(st) = &self.over.settings else {
            return;
        };
        let rows = st.rows.len();
        let scroll = st.scroll;
        match m.kind {
            MouseEventKind::ScrollUp => self.move_settings(-1),
            MouseEventKind::ScrollDown => self.move_settings(1),
            MouseEventKind::Down(MouseButton::Left) => {
                let Some(i) = settings::hit(area, rows, scroll, x, y) else {
                    // Clicking outside a modal dismisses it.
                    self.over.settings = None;
                    return;
                };
                if let Some(st) = &mut self.over.settings {
                    st.cursor = i;
                }
                self.take_setting();
            }
            _ => {}
        }
    }

    fn picker_mouse(&mut self, m: MouseEvent, area: Rect) {
        let (x, y) = (m.column, m.row);
        match m.kind {
            MouseEventKind::ScrollUp => self.move_picker(-3),
            MouseEventKind::ScrollDown => self.move_picker(3),
            MouseEventKind::Down(MouseButton::Left) => {
                let entries = self.over.playlists.len();
                let Some(i) = picker::hit(area, entries, self.over.picker_scroll, x, y) else {
                    // Clicking outside a modal dismisses it.
                    self.panels.picker = false;
                    return;
                };
                let double = self.register_click(x, y);
                self.over.picker_cursor = i;
                if double {
                    self.load_selected_playlist();
                }
            }
            _ => {}
        }
    }

    /// Record a click and say whether it completes a double click.
    fn register_click(&mut self, x: u16, y: u16) -> bool {
        self.edit.last_click.click(x, y)
    }

    /// Seek to wherever along the bar the pointer is.
    fn seek_to_x(&mut self, r: &Regions, x: u16) {
        let Some(g) = self.player_geometry(r) else {
            return;
        };
        let Some(bar) = g.seek else { return };
        let dur = self.player.state.duration_secs();
        if dur <= 0.0 || bar.width == 0 {
            return;
        }
        let pos = bar_fraction(bar, x) * dur;
        if !self.is_mirror() {
            self.activity.seek_end();
        }
        self.command(&Command::SeekTo(pos), &format!("position {pos}"));
        if let Some(mp) = &self.mpris {
            mp.notify(crate::mpris::MprisEvent::Seeked(pos));
        }
    }

    fn volume_at_x(&mut self, r: &Regions, x: u16) {
        let Some(g) = self.player_geometry(r) else {
            return;
        };
        let Some(v) = g.controls.volume else { return };
        if v.width == 0 {
            return;
        }
        // Snapped, so a drag steps rather than sliding: a bar drawn in half
        // cells cannot show more than twenty positions, and a pointer that
        // reports levels between them makes the fill stutter as it moves.
        self.set_volume(snap(slider_fraction(v, x), VOLUME_STEP));
    }

    fn nudge_volume(&mut self, delta: f32) {
        // To the next position on the step's own grid, so a volume left at
        // 37% by the keyboard is moved to 40% or 35% by the wheel rather than
        // to 42% -- the coarser control should not inherit the finer one's
        // offset and stay off-grid for ever.
        let v = step_toward(self.player.volume(), delta);
        self.set_volume(v);
    }

    fn set_volume(&mut self, v: f32) {
        // Not `command`: volume has no command of its own, and the `Resume`
        // that stood in for one meant every nudge of the volume started a
        // paused player again.
        self.remote(&format!("volume {v}"));
        self.player.set_volume(v);
        self.note(format!("volume {}%", (v * 100.0).round()));
    }

    /// Handle the persistent controls in the footer. The hit boxes mirror the
    /// renderer below so a click always acts on the label under the pointer.
    fn status_click(&mut self, area: Rect, x: u16) {
        let (shuffled, repeat) = {
            let q = self.player.queue.lock().unwrap();
            (q.shuffled(), q.repeat())
        };
        let segments = status_indicators(self.vis.mode, shuffled, repeat, self.player.crossfade());
        let ind_w = indicator_width(&segments);
        let help = Rect::new(area.x + 1, area.y, 6.min(area.width.saturating_sub(1)), 1);
        if hit(help, x, area.y) {
            return self.handle(Action::Help);
        }
        let theme_end = if area.width > ind_w + 4 {
            area.width - ind_w - 2
        } else {
            area.width.saturating_sub(1)
        };
        let theme = Rect::new(
            area.x + 9,
            area.y,
            (format!("Theme: {}", self.look.theme.name).width() as u16)
                .min(theme_end.saturating_sub(9)),
            1,
        );
        if hit(theme, x, area.y) {
            return self.handle(Action::NextTheme);
        }
        if area.width <= ind_w + 4 {
            return;
        }

        let mut next_x = area.x + area.width - ind_w - 1;
        for (i, (label, _)) in segments.iter().enumerate() {
            if i > 0 {
                next_x += SEPARATOR.chars().count() as u16;
            }
            let rect = Rect::new(next_x, area.y, label.chars().count() as u16, 1);
            if hit(rect, x, area.y) {
                return self.handle(match i {
                    0 => Action::ToggleVisualizer,
                    1 => Action::ToggleShuffle,
                    2 => Action::CycleRepeat,
                    3 => Action::ToggleCrossfade,
                    _ => return,
                });
            }
            next_x += rect.width;
        }
    }

    /// The docked layout, as a pure function of the terminal size and which
    /// panels are showing. `None` when the terminal is too small to draw at all.
    fn regions(&self, full: Rect) -> Option<Regions> {
        if full.height < MIN_HEIGHT || full.width < MIN_WIDTH {
            return None;
        }
        // Never let padding eat so much that the layout stops working.
        let pad_x = clamp_padding(self.panels.padding_x, full.width, MIN_WIDTH);
        let pad_y = clamp_padding(self.panels.padding_y, full.height, MIN_HEIGHT);
        let area = Rect {
            x: full.x + pad_x,
            y: full.y + pad_y,
            width: full.width - pad_x * 2,
            height: full.height - pad_y * 2,
        };

        let body = Rect::new(area.x, area.y, area.width, area.height - 1);
        let panes = cell_panes(
            body,
            self.panels.album,
            self.panels.eq,
            self.panels.history,
            self.panels.playlist,
        );
        Some(Regions {
            area,
            player: panes.rect_of(Focus::Player).unwrap_or_default(),
            album: panes.rect_of(Focus::Album),
            equalizer: panes.rect_of(Focus::Equalizer),
            history: panes.rect_of(Focus::History),
            playlist: panes.rect_of(Focus::Playlist),
            status: Rect::new(area.x, area.bottom() - 1, area.width, 1),
            panes,
        })
    }

    fn draw(&mut self, full: Rect, buf: &mut starcore::ratatui::buffer::Buffer) {
        // Forget last frame's bars; a held drag survives this by design. Read
        // again, narrower, before `draw_overlays` when a modal is up -- see
        // there for why.
        self.bars.begin_frame();
        // Cheap when nothing has changed, and it covers both a new track and
        // the panel simply being opened.
        self.pump_album();
        if full.height < MIN_HEIGHT || full.width < MIN_WIDTH {
            let msg = "terminal too small — 40x8 minimum";
            buf.set_string(0, 0, msg, Style::default().fg(rgb(self.look.theme.error)));
            return;
        }

        // Paint the whole terminal in the theme background first, then draw
        // inside the padding. Without this the padded columns show whatever the
        // terminal background is, which fights the theme.
        let bg = Style::default().bg(Color::Rgb(
            self.look.theme.bg.r,
            self.look.theme.bg.g,
            self.look.theme.bg.b,
        ));
        for y in full.top()..full.bottom() {
            for x in full.left()..full.right() {
                buf[(x, y)].set_char(' ').set_style(bg);
            }
        }

        let Some(r) = self.regions(full) else {
            self.panels.cell_geometry = None;
            return;
        };
        if self.panels.responsive_focus.active() != Some(self.panels.focus) {
            self.panels.responsive_focus.request(self.panels.focus);
        }
        if let Some(focus) = self.panels.responsive_focus.reconcile(&r.panes) {
            self.panels.focus = focus;
        }
        self.panels.cell_geometry = Some(r.panes.clone());
        let area = r.area;
        self.panels.last_area = area;

        // The browser is the window while it is open, but the status bar stays:
        // it is where a note about what was just added appears.
        if self.over.library.is_some() {
            let browse = Rect {
                height: area.height.saturating_sub(r.status.height),
                ..area
            };
            self.draw_library(browse, buf);
            self.draw_status(r.status, buf);
            self.draw_overlays(area, buf);
            return;
        }
        if let Some(files) = &mut self.over.files {
            let browse = Rect {
                height: area.height.saturating_sub(r.status.height),
                ..area
            };
            files.scroll = starcore::list::clamp_scroll(
                files.cursor,
                files.scroll,
                usize::from(crate::ui::panels::files::list_rect(browse, files.purpose).height),
            );
            crate::ui::panels::files::FileView {
                theme: &self.look.theme,
                browser: files,
                save_name: &self.eq.active().name,
                bars: &mut self.bars,
            }
            .render(browse, buf);
            self.draw_status(r.status, buf);
            return;
        }

        // The fluid mode draws one bar per column, so the analysis has to
        // know how wide the panel is. Taking it here means a resize costs one
        // frame of a stale count rather than a second layout pass.
        if self.vis.mode.uses_fluid() {
            let repeat = self.player.queue.lock().unwrap().repeat();
            if let Some(g) = player::geometry(
                r.player,
                self.player.state.position_secs(),
                self.player.state.duration_secs(),
                repeat,
                self.look.glyphs,
            ) {
                self.vis.fluid_bars =
                    crate::ui::panels::visualizer::fluid_bar_count(g.visualizer.width);
            }
        }

        self.draw_player(r.player, buf);

        if let Some(rect) = r.album {
            self.draw_album(rect, buf);
        }

        if let Some(rect) = r.equalizer {
            EqView {
                theme: &self.look.theme,
                profile: self.eq.active(),
                enabled: self.eq.enabled,
                selected: self.eq.stage,
                scroll: self.eq.scroll,
                focused: self.panels.focus == Focus::Equalizer,
                compiled: &self.eq.compiled,
                sample_rate: self.eq.compiled_rate,
            }
            .render(rect, buf);
        }

        if let Some(rect) = r.history {
            self.follow_history();
            let snapshot = self.activity.snapshot();
            crate::ui::panels::history::HistoryView {
                theme: &self.look.theme,
                selected: self.history_selected_index(&snapshot.recent),
                snapshot: &snapshot,
                focused: self.panels.focus == Focus::History,
                scroll: self.panels.listens.scroll,
                bars: &mut self.bars,
            }
            .render(rect, buf);
        }

        if let Some(rect) = r.playlist {
            self.draw_playlist(rect, buf);
        }

        self.draw_status(r.status, buf);

        self.draw_overlays(area, buf);
    }

    fn draw_library(&mut self, area: Rect, buf: &mut starcore::ratatui::buffer::Buffer) {
        use crate::ui::panels::library::{self as lib, Column, LibraryView};
        let Some(l) = &self.over.library else { return };

        // Scroll is derived at draw time from the cursor and this window's own
        // height, the way every other list here does it -- so two windows of
        // different heights scroll independently off one shared selection.
        let geom = lib::layout(area, l.focus);
        let rows: Vec<Vec<lib::Entry>> = (0..3).map(|c| l.rows(c)).collect();
        let scrolls: Vec<usize> = (0..3)
            .map(|c| lib::clamp_scroll(l.cursor(c), l.scroll(c), geom.bodies[c].height as usize))
            .collect();
        let summary = l.summary();
        let heads = ["ARTISTS", "ALBUMS", "TRACKS"];
        let empties = ["nothing matches", "no records here", "no tracks here"];
        let columns = [0, 1, 2].map(|c| Column {
            head: heads[c],
            rows: &rows[c],
            cursor: l.cursor(c),
            scroll: scrolls[c],
            empty: empties[c],
        });
        LibraryView {
            theme: &self.look.theme,
            search: &l.search,
            typing: l.typing,
            columns,
            focus: l.focus,
            summary: &summary,
            keys: "space add \u{b7} enter play \u{b7} / find \u{b7} esc back",
            bars: &mut self.bars,
        }
        .render(area, buf);

        if let Some(l) = &mut self.over.library {
            for (c, s) in scrolls.into_iter().enumerate() {
                l.set_scroll(c, s);
            }
        }
    }

    fn playlist_add_rows(state: &PlaylistAddState) -> (&'static str, String, Vec<settings::Row>) {
        use crate::playlist::add::MatchKind;
        let track = state
            .source
            .title
            .clone()
            .unwrap_or_else(|| state.source.uri.to_string());
        match &state.step {
            PlaylistAddStep::ConfirmAlbums(batch) => {
                let count = batch.folders.len();
                let noun = if count == 1 { "album" } else { "albums" };
                let (heading, title, confirm) = if batch.reject {
                    (
                        "CONFIRM REJECT",
                        format!("Move {count} checked {noun} to quarantine?"),
                        "Reject",
                    )
                } else {
                    (
                        "CONFIRM IMPORT",
                        format!("Import {count} checked {noun}? Choose each artist folder next."),
                        "Import",
                    )
                };
                (
                    heading,
                    title,
                    vec![
                        settings::Row::action("Cancel"),
                        settings::Row::action(confirm),
                    ],
                )
            }
            PlaylistAddStep::ImportAlbum => (
                "IMPORT ALBUM",
                track,
                vec![
                    settings::Row::action("import whole album…"),
                    settings::Row::action("reject whole album…"),
                ],
            ),
            PlaylistAddStep::ImportArtist(candidates) => {
                let mut rows: Vec<settings::Row> = candidates
                    .iter()
                    .map(|path| {
                        let directory = path
                            .file_name()
                            .map(|name| name.to_string_lossy())
                            .unwrap_or_else(|| path.as_os_str().to_string_lossy());
                        // Absolute library paths all share a long prefix and
                        // hide the only part the listener needs to choose.
                        settings::Row::action(format!("use {directory}"))
                    })
                    .collect();
                let artist = state
                    .source
                    .album_artist
                    .as_deref()
                    .or(state.source.artist.as_deref())
                    .unwrap_or("album artist");
                if !candidates
                    .iter()
                    .any(|path| crate::library::import::artist_dir_is_exact(artist, path))
                {
                    rows.push(settings::Row::action(format!("create {artist}")));
                }
                rows.push(settings::Row::action("type artist directory…"));
                ("IMPORT TO ARTIST", track, rows)
            }
            PlaylistAddStep::ImportArtistName { value, .. } => (
                "TYPE ARTIST",
                track,
                vec![
                    settings::Row::setting("directory", {
                        let text = value.text();
                        let at = value.cursor();
                        format!("{}▏{}", &text[..at], &text[at..])
                    }),
                    settings::Row::action("use this directory"),
                    settings::Row::action("back to artist choices"),
                ],
            ),
            PlaylistAddStep::ImportConflict(_) => (
                "ALBUM EXISTS",
                track,
                vec![
                    settings::Row::action("cancel — keep existing"),
                    settings::Row::action("import beside existing"),
                    settings::Row::action("replace existing (quarantine old)"),
                ],
            ),
            PlaylistAddStep::ImportReject => (
                "REJECT ALBUM",
                track,
                vec![
                    settings::Row::action("cancel"),
                    settings::Row::action("move whole album to quarantine"),
                ],
            ),
            PlaylistAddStep::Activity => (
                "LISTEN",
                track,
                activity_play::MENU
                    .iter()
                    .map(|label| settings::Row::action(*label))
                    .collect(),
            ),
            PlaylistAddStep::Menu => (
                "TRACK",
                track,
                vec![
                    settings::Row::action("add to playlist…"),
                    settings::Row::action("remove from current playlist"),
                    settings::Row::action("create Gravity list from this"),
                    settings::Row::action("create playlist for this artist"),
                    settings::Row::action("create library timeline…"),
                    settings::Row::action("why is this track here?"),
                ],
            ),
            PlaylistAddStep::TimelineSource => (
                "LIBRARY TIMELINE",
                "choose the date assigned to each album".into(),
                crate::library::timeline::DateSource::ALL
                    .into_iter()
                    .map(|source| settings::Row::action(source.label()))
                    .collect(),
            ),
            PlaylistAddStep::TimelineYear { source, years } => {
                let mut rows = vec![settings::Row::action("all years")];
                rows.extend(
                    years
                        .iter()
                        .map(|year| settings::Row::action(year.to_string())),
                );
                ("LIBRARY TIMELINE", source.label().into(), rows)
            }
            PlaylistAddStep::Destinations(destinations) => (
                "ADD TO PLAYLIST",
                track,
                destinations
                    .iter()
                    .map(|destination| {
                        let exact = destination
                            .matches
                            .iter()
                            .any(|m| m.kind == MatchKind::Exact);
                        let codecs: Vec<String> = destination
                            .matches
                            .iter()
                            .filter(|m| !m.codec.is_empty())
                            .map(|m| codec_label(&m.codec))
                            .collect();
                        let value = if destination.matches.is_empty() {
                            format!("{} tracks", destination.tracks)
                        } else {
                            let kind = if exact { "exact" } else { "similar" };
                            let codec = if codecs.is_empty() {
                                String::new()
                            } else {
                                format!(" · {}", codecs.join("/"))
                            };
                            format!("{kind}{codec}")
                        };
                        settings::Row::setting(
                            &format!(
                                "{}{}",
                                if destination.matches.is_empty() {
                                    ""
                                } else {
                                    "★ "
                                },
                                destination.name
                            ),
                            value,
                        )
                    })
                    .collect(),
            ),
            PlaylistAddStep::Matches(destination) => (
                "CHOOSE VERSION",
                format!(
                    "{} has {} matches",
                    destination.name,
                    destination.matches.len()
                ),
                destination
                    .matches
                    .iter()
                    .map(|matched| {
                        let label = if matched.artist.is_empty() {
                            format!("#{} {}", matched.index + 1, matched.title)
                        } else {
                            format!(
                                "#{} {} — {}",
                                matched.index + 1,
                                matched.artist,
                                matched.title
                            )
                        };
                        let kind = if matched.kind == MatchKind::Exact {
                            "exact"
                        } else {
                            "similar"
                        };
                        let value = if matched.codec.is_empty() {
                            kind.into()
                        } else {
                            format!("{kind} · {}", codec_label(&matched.codec))
                        };
                        settings::Row::setting(&label, value)
                    })
                    .collect(),
            ),
            PlaylistAddStep::Confirm {
                destination,
                matched,
            } => {
                let similar = matched.kind == MatchKind::Similar;
                let mut rows = Vec::new();
                if similar {
                    rows.push(settings::Row::action(format!(
                        "replace #{} in place",
                        matched.index + 1
                    )));
                }
                rows.push(settings::Row::action("add anyway"));
                rows.push(settings::Row::action("cancel"));
                (
                    "ALREADY THERE",
                    format!(
                        "{}: {} {}",
                        destination.name,
                        if similar { "similar" } else { "exact" },
                        matched.title
                    ),
                    rows,
                )
            }
        }
    }

    /// Whether this frame is about to draw one of the modals below over
    /// whatever is underneath -- the same list `handle_mouse`'s own early
    /// returns answer for, kept in one place so `draw_overlays` can ask it
    /// too rather than repeating it.
    fn overlay_open(&self) -> bool {
        self.edit.eq_profiles.is_some()
            || self.edit.eq_value.is_some()
            || self.edit.auth.is_some()
            || self.edit.typing.is_some()
            || self.edit.naming.is_some()
            || self.over.playlist_add.is_some()
            || self.over.settings.is_some()
            || self.over.chooser.is_some()
            || self.panels.picker
            || self.over.resume.is_some()
            || self.panels.help
    }

    /// Everything that draws over the top, whichever view is underneath.
    fn draw_overlays(&mut self, area: Rect, buf: &mut starcore::ratatui::buffer::Buffer) {
        if self.panels.help {
            self.bars.begin_frame();
            self.draw_help(area, buf);
            return;
        }
        // Overlays are modal: while one is up, the bars of whatever is
        // underneath -- the playlist, a library column -- must not still
        // answer a press or drag. Read again here, narrower, so only the
        // bar the modal itself draws (a chooser or picker has one; the rest
        // below have none) can be found for the rest of this frame. A no-op
        // when nothing is about to be drawn, so the panels behind keep their
        // own bars the rest of the time.
        if self.overlay_open() {
            self.bars.begin_frame();
        }
        if let Some(library) = &self.edit.eq_profiles {
            let indices = library.matches(&self.eq);
            let rows: Vec<_> = indices
                .iter()
                .map(|&index| {
                    settings::Row::setting(
                        &self.eq.profiles[index].name,
                        self.eq.profile_status(index),
                    )
                })
                .collect();
            let deleting = library.confirmation.map(|confirm| {
                format!(
                    "{} {}? Enter confirm · Esc cancel",
                    if confirm.reverting() {
                        "Revert"
                    } else {
                        "Delete"
                    },
                    self.eq.profiles[confirm.index()].name
                )
            });
            SettingsView { theme: &self.look.theme, heading: "EQ PROFILES",
                title: deleting.as_deref().unwrap_or(&library.query), rows: &rows,
                cursor: library.cursor, scroll: library.scroll,
                footer: "type search · Enter load · Ctrl+S save · Ctrl+N new · Ctrl+R rename · Del delete · Esc close",
            }.render(area, buf);
            return;
        }
        if let Some(input) = &self.edit.eq_value {
            let label = match input.field {
                EqField::Frequency => "frequency (Hz)",
                EqField::Gain => "gain (dB)",
                EqField::Width => "Q / bandwidth / slope",
                EqField::GraphicPoints => "frequency gain; ...",
                EqField::IirCoefficients => "b0..bn a0..an",
                EqField::RenameProfile | EqField::SaveAsProfile | EqField::NewProfile => {
                    "profile name"
                }
            };
            let rows = [settings::Row::setting(label, format!("{}▂", input.value))];
            settings::SettingsView {
                theme: &self.look.theme,
                heading: match input.field {
                    EqField::SaveAsProfile => "SAVE EQ PROFILE AS",
                    EqField::NewProfile => "NEW EQ PROFILE",
                    EqField::RenameProfile => "RENAME EQ PROFILE",
                    _ => "EXACT VALUE",
                },
                title: if input.error.is_empty() {
                    "type a value · Ctrl+U clear · enter apply · esc cancel"
                } else {
                    &input.error
                },
                rows: &rows,
                cursor: 0,
                scroll: 0,
                footer: "enter apply \u{b7} esc cancel",
            }
            .render(area, buf);
            return;
        }
        if let Some(auth) = &self.edit.auth {
            let (heading, title, footer, rows) = match auth {
                AuthInput::LastfmKey(value) => (
                    "LAST.FM",
                    "paste your application API key · enter next · esc cancel",
                    "enter next \u{b7} esc cancel",
                    vec![settings::Row::setting(
                        "API key",
                        format!("{value}\u{2582}"),
                    )],
                ),
                AuthInput::LastfmSecret { value, .. } => (
                    "LAST.FM",
                    "paste the shared secret · enter opens authorization",
                    "enter opens authorization \u{b7} esc cancel",
                    vec![settings::Row::setting(
                        "shared secret",
                        format!("{}\u{2582}", "•".repeat(value.chars().count())),
                    )],
                ),
                AuthInput::LastfmApproval { pending, .. } => (
                    "LAST.FM",
                    "approve in the browser · waiting automatically · enter retry",
                    "enter retry \u{b7} esc cancel",
                    vec![settings::Row::setting("authorization", &pending.url)],
                ),
                AuthInput::StarlistenServer(value) => (
                    "str/LISTEN",
                    "enter HTTPS server address",
                    "enter next · esc cancel",
                    vec![settings::Row::action(format!("{value}▂"))],
                ),
                AuthInput::StarlistenToken { server, value } => (
                    "str/LISTEN",
                    "paste device token to check write access",
                    "enter test and save · esc cancel",
                    vec![
                        settings::Row::setting(
                            "token",
                            format!("{}▂", "•".repeat(value.chars().count())),
                        ),
                        settings::Row::action(server),
                    ],
                ),
                AuthInput::StarlistenResult { title, message } => (
                    "str/LISTEN",
                    *title,
                    "enter Activity settings · esc close",
                    vec![settings::Row::action(message)],
                ),
                AuthInput::CheckingStarlisten(_) => (
                    "str/LISTEN",
                    "checking write access…",
                    "esc cancel",
                    vec![settings::Row::action("checking HTTPS connection…")],
                ),
                AuthInput::Listenbrainz(value) => (
                    "LISTENBRAINZ",
                    "paste your user token · enter authenticate · esc cancel",
                    "enter authenticate \u{b7} esc cancel",
                    vec![settings::Row::setting(
                        "token",
                        format!("{}\u{2582}", "•".repeat(value.chars().count())),
                    )],
                ),
            };
            SettingsView {
                theme: &self.look.theme,
                heading,
                title,
                rows: &rows,
                cursor: 0,
                scroll: 0,
                footer,
            }
            .render(area, buf);
            return;
        }
        if let Some(input) = &mut self.edit.typing {
            let rows = [settings::Row::action("matching")];
            SettingsView {
                theme: &self.look.theme,
                heading: "FILTER",
                title: "words found in the artist, title, album, year or path",
                rows: &rows,
                cursor: 0,
                scroll: 0,
                footer: "enter apply \u{b7} esc cancel",
            }
            .render(area, buf);
            let row = settings::list_rect(area, rows.len());
            let field = Rect::new(row.x + 10, row.y, row.width.saturating_sub(11), 1);
            let t = &self.look.theme;
            let style = Style::default()
                .fg(rgb(t.row_cursor_fg))
                .bg(rgb(t.row_cursor_bg));
            if let Some((x, y)) = input.render(field, buf, style) {
                buf[(x, y)]
                    .set_style(style.add_modifier(starcore::ratatui::style::Modifier::REVERSED));
            }
            return;
        }
        if let Some(name) = &self.edit.naming {
            let rows = [settings::Row::setting("name", format!("{name}\u{2582}"))];
            SettingsView {
                theme: &self.look.theme,
                heading: "SAVE AS",
                title: "a new playlist, beside the others",
                rows: &rows,
                cursor: 0,
                scroll: 0,
                footer: "enter save \u{b7} esc cancel",
            }
            .render(area, buf);
            return;
        }
        if let Some(state) = &mut self.over.playlist_add {
            let (heading, title, rows) = Self::playlist_add_rows(state);
            let height = settings::list_rect(area, rows.len()).height as usize;
            state.scroll = settings::clamp_scroll(state.cursor, state.scroll, height);
            SettingsView {
                theme: &self.look.theme,
                heading,
                title: &title,
                rows: &rows,
                cursor: state.cursor,
                scroll: state.scroll,
                footer: "enter choose \u{b7} esc close",
            }
            .render(area, buf);
            return;
        }
        if let Some(st) = &mut self.over.settings {
            let h = settings::list_rect(area, st.rows.len()).height as usize;
            st.scroll = settings::clamp_scroll(st.cursor, st.scroll, h);
            SettingsView {
                theme: &self.look.theme,
                heading: st.kind.heading(),
                title: &st.title,
                rows: &st.rows,
                cursor: st.cursor,
                scroll: st.scroll,
                footer: "enter change \u{b7} esc close",
            }
            .render(area, buf);
            return;
        }

        if let Some(c) = &mut self.over.chooser {
            let h = crate::ui::panels::chooser::list_rect(area, c.rows.len()).height as usize;
            c.scroll = crate::ui::panels::chooser::clamp_scroll(c.cursor, c.scroll, h);
            let album = self
                .player
                .current_item()
                .and_then(|i| i.album.clone())
                .unwrap_or_else(|| "this album".into());
            ChooserView {
                theme: &self.look.theme,
                album: &album,
                rows: &c.rows,
                cursor: c.cursor,
                scroll: c.scroll,
                bars: &mut self.bars,
            }
            .render(area, buf);
            return;
        }

        if self.panels.picker {
            let inner_h = picker::list_rect(area, self.over.playlists.len()).height as usize;
            self.over.picker_scroll =
                picker::clamp_scroll(self.over.picker_cursor, self.over.picker_scroll, inner_h);
            PickerView {
                theme: &self.look.theme,
                entries: &self.over.playlists,
                cursor: self.over.picker_cursor,
                scroll: self.over.picker_scroll,
                empty_hint: "no playlists — set playlist_dir in config.toml",
                bars: &mut self.bars,
            }
            .render(area, buf);
        }

        if let Some(s) = &self.over.resume {
            ResumeView {
                theme: &self.look.theme,
                session: s,
                playlist_available: self.over.resume_playlist_available,
                now: crate::library::db::now_secs(),
            }
            .render(area, buf);
        }

        if self.panels.help {
            self.draw_help(area, buf);
        }
    }

    fn playback_tech(&self) -> String {
        let st = &self.player.state;
        use std::sync::atomic::Ordering::Relaxed;
        let rate = st.sample_rate.load(Relaxed);
        let depth = st.bit_depth.load(Relaxed);
        let ch = st.channels.load(Relaxed);
        if rate > 0 {
            let mut parts: Vec<String> = Vec::with_capacity(5);
            let codec = st.codec.load_full();
            if !codec.is_empty() {
                parts.push(codec_label(&codec).to_string());
            }
            let bitrate = st.bitrate_kbps.load(Relaxed);
            if bitrate > 0 {
                parts.push(format!("{bitrate} kbps"));
            }
            parts.push(format!("{:.1} kHz", rate as f64 / 1000.0));
            parts.push(if depth > 0 {
                format!("{depth}-bit")
            } else {
                "float".into()
            });
            parts.push(if ch == 1 { "mono" } else { "stereo" }.into());
            parts.join(" · ")
        } else {
            String::new()
        }
    }

    fn draw_player(&mut self, area: Rect, buf: &mut starcore::ratatui::buffer::Buffer) {
        use std::sync::atomic::Ordering::Relaxed;
        // Taken first: it needs `&mut self`, and everything below borrows the
        // player immutably for the rest of the function.
        let dropouts = self.dropouts_now();
        let st = &self.player.state;
        let item = self.player.current_item();
        let (title, subtitle) = match &item {
            Some(i) => (
                track_line(i.artist.as_deref(), i.title.as_deref(), i.album.as_deref())
                    .unwrap_or_else(|| i.uri.to_string()),
                String::new(),
            ),
            None => ("nothing playing".into(), String::new()),
        };

        let tech = self.playback_tech();

        let repeat = {
            let q = self.player.queue.lock().unwrap();
            q.repeat()
        };

        let title = match self.fx.running.as_ref() {
            Some(_) => self.fx.title.clone(),
            None => title,
        };

        let empty: [f32; 0] = [];
        let showing = self.vis.mode != VisMode::Off;
        PlayerView {
            theme: &self.look.theme,
            title,
            subtitle,
            tech,
            state: st.state(),
            loading: st.is_loading(),
            position: st.position_secs(),
            buffered: st.buffered_secs(),
            duration: st.duration_secs(),
            volume: self.player.volume(),
            repeat,
            bit_perfect: st.bit_perfect.load(Relaxed),
            focused: self.panels.focus == Focus::Player,
            mirroring: self.session.link.is_some(),
            marquee_offset: self.look.marquee,
            vis_mode: self.vis.mode,
            bars: self.vis.bars,
            glyphs: self.look.glyphs,
            seek_phase: self.look.seek_phase,
            seek_style: self.look.seek_style,
            // Ballistic positions rather than the raw analyzer output: the caps
            // and the bar bodies have their own physics.
            bands: if showing {
                self.vis.meters.bars()
            } else {
                &empty
            },
            peaks: if showing {
                self.vis.meters.peaks()
            } else {
                &empty
            },
            wave: if showing && self.vis.mode.needs_waveform() {
                &self.vis.wave
            } else {
                &empty
            },
            underruns: dropouts,
        }
        .render(area, buf);

        // The buttons go on last, as pictures over the plates the panel drew
        // as text. Where the protocol has nothing to say -- no picker, no cell
        // size -- those text plates are what stays, which is the fallback by
        // construction rather than by a second code path.
        let state = st.state();
        let (position, duration) = (st.position_secs(), st.duration_secs());
        let t = &self.look.theme;
        let (bg, plate, plate_lit, ink, ink_lit) = (
            t.bg,
            t.transport_button_bg,
            t.transport_button_active_bg,
            t.transport_button_fg,
            t.transport_button_active_fg,
        );
        if let Some(g) = player::geometry(area, position, duration, repeat, self.look.glyphs) {
            use crate::ui::panels::faces::Button;
            // Read before the protocol borrows `self.graphics` mutably.
            let pictures = self.pictures();
            let c = &g.controls;
            let buttons = [
                (Button::Prev, c.prev, false),
                (
                    if state == PlayState::Playing {
                        Button::Pause
                    } else {
                        Button::Play
                    },
                    c.play,
                    state == PlayState::Playing,
                ),
                (Button::Stop, c.stop, state == PlayState::Stopped),
                (Button::Next, c.next, false),
            ];
            for (which, rect, lit) in buttons {
                let (fg, on) = if lit {
                    (ink_lit, plate_lit)
                } else {
                    (ink, plate)
                };
                let which = crate::ui::graphics::Picture::Button(which);
                if let Some(p) = pictures
                    .then(|| self.graphics.picture(which, rect, fg, on, bg))
                    .flatten()
                {
                    // The placeholder row is written from the first cell and
                    // carries that cell's style, so the text plate's colours
                    // would show wherever the picture did not reach. Panel
                    // colour under every cell first, and nothing else can.
                    let panel = Style::default().bg(Color::Rgb(bg.r, bg.g, bg.b));
                    for y in rect.y..rect.y + rect.height {
                        for x in rect.x..rect.x + rect.width {
                            buf[(x, y)].set_symbol(" ").set_style(panel);
                        }
                    }
                    starcore::ratatui_image::Image::new(p).render(rect, buf);
                }
            }
        }
    }

    fn prepare_playlist_rows(&mut self) -> Option<usize> {
        let q = self.player.queue.lock().unwrap();
        // Shown in play order, not storage order. With shuffle on those differ,
        // Nothing is highlighted until a track is actually loaded.
        let playing = q.current_index().map(|_| q.view_cursor());
        drop(q);
        let grouped = self.session_grouped();
        let q = self.player.queue.lock().unwrap();
        let from = (
            q.revision(),
            grouped,
            self.queue.fold_gen,
            playing,
            self.edit.gen,
        );
        drop(q);

        // Rebuilt only when the queue, the grouping or a fold actually moved:
        // the click handler reads it between frames and must see what was
        // drawn. `playing` is in there because a folded record says whether it
        // holds the track that is playing.
        if self.queue.rows_from != from {
            let filter_changed = self.queue.rows_from.4 != from.4;
            // Shown in play order, not storage order. With shuffle on those
            // differ, and rendering storage order made shuffle look like it did
            // nothing.
            //
            // Cloned under the same key as the rows rather than every frame:
            // a library queue holds five thousand of these, and copying all of
            // them thirty times a second to draw fifteen was most of what the
            // panel cost.
            let q = self.player.queue.lock().unwrap();
            self.queue.items = q
                .view()
                .iter()
                .filter_map(|&i| q.tracks().get(i).cloned())
                .collect();
            drop(q);
            self.queue.rows = match grouped {
                true => playlist::Rows::grouped(&self.queue.items, &self.queue.folded, playing),
                false => playlist::Rows::flat(self.queue.items.len()),
            };
            self.queue.matched_count = self.queue.items.len();
            if !self.filter_query().trim().is_empty() {
                let mask = crate::playlist::filter::mask(&self.queue.items, self.filter_query());
                self.queue.matched_count = mask.iter().filter(|matched| **matched).count();
                self.queue.rows = std::mem::take(&mut self.queue.rows).matching(&mask);
            }
            if filter_changed {
                tracing::debug!(
                    matches = self.queue.matched_count,
                    total = self.queue.items.len(),
                    "Playlist filter updated"
                );
            }
            if self.import.is_some() {
                self.queue.rows.review_albums(&self.queue.items);
            }
            self.queue.rows_from = from;
            // A cursor hidden by this window's filter or fold needs a visible
            // local row. This is a redraw adjustment, not a user selection:
            // sending it back through the shared view would pull another
            // window off a track that remains visible there.
            keep_cursor_visible_locally(
                &self.queue.rows,
                &self.queue.items,
                &mut self.queue.cursor,
                &mut self.session.last,
            );
        }

        playing
    }

    fn draw_playlist(&mut self, area: Rect, buf: &mut starcore::ratatui::buffer::Buffer) {
        let playing = self.prepare_playlist_rows();
        let visible = playlist::list_rect(area).height as usize;
        let row = self.queue.rows.row_of_track(self.queue.cursor).unwrap_or(0);
        self.queue.scroll = PlaylistView::clamp_scroll(row, self.queue.scroll, visible);
        // Pull a record's heading into view along with its first track -- but
        // never at the cost of pushing the cursor off the bottom, which is
        // what the `min` refuses to do.
        //
        // Skipped while the scrollbar is held: a drag already set `scroll` to
        // exactly what it recorded, and pulling a heading in on top of that
        // -- which this only ever does by decreasing `scroll` -- would move
        // the thumb the frame after the drag put it somewhere else, snapping
        // it back up by a row rather than leaving it where the pointer left
        // it. Once the button comes up there is no more contract to keep,
        // and the pull resumes on the very next frame.
        if visible > 1 && self.bars.held() != Some(Bar::Playlist) {
            let anchor = self.queue.rows.anchor_row(self.queue.cursor);
            self.queue.scroll = PlaylistView::clamp_scroll(anchor, self.queue.scroll, visible)
                .min(self.queue.scroll);
        }

        // An asterisk, because adding never writes to disk and a playlist that
        // has been changed and not saved must say so -- otherwise the only way
        // to find out is to look for the tracks tomorrow and not find them.
        let mut name = if self.queue.dirty {
            format!("{} *", self.queue.name)
        } else {
            self.queue.name.clone()
        };
        if let Some((progress, _)) = self.import_banner() {
            name = progress;
        }
        // The filter in force is part of what the panel is showing, so it
        // goes in the title beside the name rather than only in a note that
        // scrolls away.
        if !self.edit.words.trim().is_empty() {
            name = format!("{name} \u{b7} /{}", self.edit.words.trim());
        }
        // The tag set names tracks; the panel draws view positions. Translated
        // here rather than stored twice, so a reorder cannot leave the two
        // disagreeing about which row is marked.
        let marked: std::collections::HashSet<usize> = {
            let q = self.player.queue.lock().unwrap();
            q.view()
                .iter()
                .enumerate()
                .filter(|(_, t)| self.queue.tagged.contains(t))
                .map(|(slot, _)| slot)
                .collect()
        };
        let words = self.playlist_header();
        PlaylistView {
            theme: &self.look.theme,
            name: &name,
            tagged: &marked,
            items: &self.queue.items,
            rows: &self.queue.rows,
            cursor: self.queue.cursor,
            playing,
            scroll: self.queue.scroll,
            focused: self.panels.focus == Focus::Playlist,
            glyphs: self.look.glyphs,
            header_items: &words,
            bars: &mut self.bars,
        }
        .render(area, buf);

        // The playing row's marker as a picture: the play triangle the
        // transport shows, one cell tall, over the chevron the panel drew --
        // which stays where there is no protocol. Its colours are read back
        // from the cell, so a cursor bar over the playing row carries through.
        let solid = |c: Color| match c {
            Color::Rgb(r, g, b) => Some(crate::theme::color::Rgb { r, g, b }),
            _ => None,
        };
        let pictures = self.pictures();
        for (x, y) in playlist::marker_cells(area, &self.queue.rows, self.queue.scroll, playing) {
            let cell = &buf[(x, y)];
            let fg = solid(cell.fg).unwrap_or(self.look.theme.row_playing_fg);
            let bg = solid(cell.bg).unwrap_or(self.look.theme.panel_bg);
            let rect = Rect::new(x, y, 1, 1);
            let mark = crate::ui::graphics::Picture::PlayMark;
            if let Some(p) = pictures
                .then(|| self.graphics.picture(mark, rect, fg, bg, bg))
                .flatten()
            {
                starcore::ratatui_image::Image::new(p).render(rect, buf);
                crate::ui::graphics::mend_unit_placeholder(buf, x, y);
            }
        }
    }

    /// Adopt a probe made before the alternate screen was entered.
    pub fn set_graphics(&mut self, g: crate::ui::graphics::Graphics) {
        self.graphics = g;
    }

    /// Choose whether the transport buttons are pictures.
    ///
    /// Nothing built is dropped. A picture is held against which one it is and
    /// the colours and size it was drawn at, none of which this changes, and
    /// while the setting is `text` none of them is asked for -- so turning the
    /// pictures back on shows the ones already uploaded rather than paying for
    /// them again.
    pub fn set_buttons_mode(&mut self, buttons: crate::ui::graphics::Buttons) {
        self.buttons = buttons;
    }

    /// Whether a rasterised picture would be drawn if one were asked for.
    fn pictures(&self) -> bool {
        self.buttons != crate::ui::graphics::Buttons::Text && self.graphics.pictures_available()
    }

    fn draw_album(&mut self, area: Rect, buf: &mut starcore::ratatui::buffer::Buffer) {
        let item = self.player.current_item();
        let album = self
            .current_uri()
            .zip(self.art.as_ref())
            .and_then(|(uri, w)| w.album_for(&uri));

        // Encoded once per cover and per size, not per frame.
        let show_cover = self.show_cover();
        // Read before the protocol borrows `self.graphics` mutably.
        let cell_aspect = self.cell_aspect();
        let retry = self.retry_look();
        let protocol = match (
            &album,
            crate::ui::panels::album::geometry(area, show_cover, self.cell_aspect()),
        ) {
            (Some(a), Some(g)) => a.image.as_ref().and_then(|img| {
                let id = crate::ui::graphics::ImageId::of_arc(img);
                self.graphics.protocol(id, img, g.art)
            }),
            _ => None,
        };

        crate::ui::panels::album::AlbumView {
            theme: &self.look.theme,
            album: album.as_deref(),
            protocol,
            show_cover,
            cell_aspect,
            retry,
            // The queue's own tags, so the panel says something for a track
            // the scan has never seen.
            fallback_album: item.as_ref().and_then(|i| i.album.as_deref()),
            fallback_artist: item.as_ref().and_then(|i| i.artist.as_deref()),
            focused: self.panels.focus == Focus::Album,
        }
        .render(area, buf);
    }

    /// What is playing, addressed the way the index addresses it.
    ///
    /// `None` when nothing is playing, or when mirroring a leader too old to
    /// send its URI.
    fn current_uri(&self) -> Option<String> {
        if self.session.link.is_some() {
            return Some(self.session.uri.clone()).filter(|u| !u.is_empty());
        }
        self.player
            .current_item()
            .map(|i| i.uri.to_string())
            .filter(|u| !u.is_empty())
    }

    /// How tall a terminal cell is relative to its width, as measured if the
    /// terminal would say and assumed otherwise.
    fn cell_aspect(&self) -> f32 {
        self.graphics
            .cell_aspect()
            .unwrap_or(crate::ui::panels::album::CELL_ASPECT)
    }

    /// Whether the album panel is drawing a picture at all.
    fn show_cover(&self) -> bool {
        self.graphics.mode() != crate::ui::graphics::Mode::Off
    }

    /// Where the album panel's clickable retry sits, if it is offering one.
    ///
    /// Built from the same state the panel draws from, so the word and its hit
    /// box are always the same thing.
    fn album_retry_rect(&self, rect: Rect) -> Option<Rect> {
        let item = self.player.current_item();
        let album = self
            .current_uri()
            .zip(self.art.as_ref())
            .and_then(|(uri, w)| w.album_for(&uri));
        crate::ui::panels::album::retry_rect(
            rect,
            self.show_cover(),
            self.cell_aspect(),
            album.as_deref(),
            item.as_ref().and_then(|i| i.album.as_deref()),
            item.as_ref().and_then(|i| i.artist.as_deref()),
        )
    }

    /// Look the current album's cover up again from scratch.
    ///
    /// A recorded miss stands for a week, which is right for a coverless
    /// album and wrong the moment somebody fixes a tag or the archive comes
    /// back up. This is how to say "try now".
    fn retry_cover(&mut self) {
        let Some(uri) = self.current_uri() else {
            return self.note("nothing playing to look up".into());
        };
        let Some(w) = &self.art else {
            return self.note("no library index to look anything up in".into());
        };
        self.panels.album = true;
        self.graphics.forget_all();
        // Taken before asking, so an answer that arrives immediately -- a
        // cached cover, say -- still counts as having arrived.
        self.retrying = Some(w.serial());
        self.retry_phase = 0.0;
        w.retry(&uri);
        self.note("looking this album up again\u{2026}".into())
    }

    /// What a panel offers to change, and what each row does.
    ///
    /// Rows and actions are built together so a row can never trigger the one
    /// beside it. Every entry either already had a key of its own or is a
    /// setting that had no way to change it at all.
    fn settings_for(&self, panel: Focus, kind: Overlay) -> (String, Vec<(settings::Row, Setting)>) {
        use settings::Row;
        if kind == Overlay::Media {
            return self.media_rows();
        }
        if kind == Overlay::Panels {
            let import = self.import.is_some();
            let rows = [
                (Focus::Equalizer, "Equalizer"),
                (Focus::Album, "Album"),
                (Focus::History, "Activity"),
                (
                    Focus::Playlist,
                    if import { "Import review" } else { "Playlist" },
                ),
            ]
            .into_iter()
            .map(|(focus, label)| {
                (
                    Row::setting(label, on_off(self.panel_open(focus))),
                    Setting::Panel(focus),
                )
            })
            .collect();
            return ((if import { "Import" } else { "Player" }).into(), rows);
        }
        if kind == Overlay::Filter {
            return self.sorting_for();
        }
        if kind == Overlay::Gravity {
            return self.gravity_for();
        }
        if kind == Overlay::Joining {
            return self.joining_for();
        }
        if kind == Overlay::Adding {
            return self.adding_for();
        }
        if kind == Overlay::Saving {
            return self.saving_for();
        }
        let (title, mut rows) = match panel {
            Focus::Album => (
                "album".into(),
                vec![
                    (
                        Row::setting("cover graphics", self.graphics.mode().name()),
                        Setting::Graphics,
                    ),
                    (
                        Row::setting("fetch cover art", on_off(self.art_fetch())),
                        Setting::FetchArt,
                    ),
                    (Row::action("choose cover\u{2026}"), Setting::ChooseCover),
                    (Row::action("open full image"), Setting::OpenCover),
                    (
                        Row::action("open artist database"),
                        Setting::OpenArtistCatalog,
                    ),
                    (
                        Row::action("open album database"),
                        Setting::OpenAlbumCatalog,
                    ),
                    (Row::action("look up again"), Setting::RetryCover),
                ],
            ),
            Focus::Playlist if self.import.is_some() => ("Import".into(), Vec::new()),
            Focus::Playlist => {
                let q = self.player.queue.lock().unwrap();
                let (shuffle, repeat) = (q.shuffled(), q.repeat().to_string());
                drop(q);
                (
                    self.queue.name.clone(),
                    vec![
                        (Row::setting("shuffle", on_off(shuffle)), Setting::Shuffle),
                        (
                            Row::setting("repeat", repeat.to_lowercase()),
                            Setting::Repeat,
                        ),
                        (
                            Row::action("load a playlist\u{2026}"),
                            Setting::LoadPlaylist,
                        ),
                        (
                            Row::action("save the playlist\u{2026}"),
                            Setting::SavePlaylist,
                        ),
                        (Row::action("reload library"), Setting::ReloadLibrary),
                    ],
                )
            }
            Focus::Equalizer => {
                use crate::audio::dsp::apo::{Filter, Width};
                let mut rows = vec![
                    (
                        Row::setting("enabled", on_off(self.eq.enabled)),
                        Setting::EqEnabled,
                    ),
                    (
                        Row::setting("profile", &self.eq.active().name),
                        Setting::EqPreset,
                    ),
                    (Row::action("save profile"), Setting::EqSaveProfile),
                    (Row::action("new profile…"), Setting::EqNewProfile),
                    (Row::action("save profile as…"), Setting::EqDuplicateProfile),
                    (Row::action("rename profile…"), Setting::EqRenameProfile),
                    (
                        Row::action("delete managed profile"),
                        Setting::EqDeleteProfile,
                    ),
                ];
                if let Some(stage) = self.eq.active().stages.get(self.eq.stage) {
                    let kind = match &stage.filter {
                        Filter::Preamp { .. } => "preamp",
                        Filter::Biquad { kind, .. } => match kind {
                            crate::audio::dsp::apo::BiquadKind::Peaking => "peaking",
                            crate::audio::dsp::apo::BiquadKind::LowPass => "low pass",
                            crate::audio::dsp::apo::BiquadKind::HighPass => "high pass",
                            crate::audio::dsp::apo::BiquadKind::BandPass => "band pass",
                            crate::audio::dsp::apo::BiquadKind::LowShelf => "low shelf",
                            crate::audio::dsp::apo::BiquadKind::HighShelf => "high shelf",
                            crate::audio::dsp::apo::BiquadKind::Notch => "notch",
                            crate::audio::dsp::apo::BiquadKind::AllPass => "all pass",
                        },
                        Filter::GraphicEq { .. } => "GraphicEQ",
                        Filter::Iir { .. } => "custom IIR",
                    };
                    let channels = match stage.channels.0 {
                        u64::MAX => "all".into(),
                        1 => "left".into(),
                        2 => "right".into(),
                        mask => format!("mask {mask:#x}"),
                    };
                    rows.push((
                        Row::setting("stage", on_off(stage.enabled)),
                        Setting::EqStageEnabled,
                    ));
                    rows.push((Row::setting("type", kind), Setting::EqType));
                    rows.push((Row::setting("channels", channels), Setting::EqChannels));
                    match &stage.filter {
                        Filter::Preamp { gain_db } => rows.push((
                            Row::action(format!("gain {gain_db:+} dB…")),
                            Setting::EqGain,
                        )),
                        Filter::Biquad {
                            frequency,
                            gain_db,
                            width,
                            ..
                        } => {
                            rows.push((
                                Row::action(format!("frequency {frequency} Hz…")),
                                Setting::EqFrequency,
                            ));
                            rows.push((
                                Row::action(format!("gain {gain_db:+} dB…")),
                                Setting::EqGain,
                            ));
                            let value = match width {
                                Width::Q(v) | Width::Bandwidth(v) | Width::Slope(v) => *v,
                            };
                            rows.push((
                                Row::action(format!("Q / bandwidth / slope {value}…")),
                                Setting::EqWidth,
                            ));
                        }
                        Filter::GraphicEq { points } => rows.push((
                            Row::action(format!("edit {} GraphicEQ points…", points.len())),
                            Setting::EqWidth,
                        )),
                        Filter::Iir { numerator, .. } => rows.push((
                            Row::action(format!(
                                "edit order {} coefficients…",
                                numerator.len() - 1
                            )),
                            Setting::EqWidth,
                        )),
                    }
                    rows.push((
                        Row::action("duplicate selected stage"),
                        Setting::EqDuplicate,
                    ));
                    rows.push((Row::action("move selected stage up"), Setting::EqMoveUp));
                    rows.push((Row::action("move selected stage down"), Setting::EqMoveDown));
                    rows.push((Row::action("remove selected stage"), Setting::EqRemove));
                }
                rows.extend([
                    (Row::action("add peaking filter"), Setting::EqAdd),
                    (Row::action("reset profile"), Setting::EqReset),
                    (Row::action("import EQ profile…"), Setting::EqImport),
                    (Row::action("export APO profile…"), Setting::EqExport),
                ]);
                ("equalizer".into(), rows)
            }
            Focus::History => {
                let snap = self.activity.snapshot();
                let discord = self.discord.snapshot();
                let mut rows = Vec::new();
                for status in &snap.providers {
                    let label = status.provider.label();
                    let auth = if status.configured { "" } else { " · sign in" };
                    let value = format!(
                        "{} · {} pending{auth}",
                        on_off(status.enabled),
                        status.pending
                    );
                    rows.push((
                        Row::setting(label, value),
                        Setting::Scrobble(status.provider),
                    ));
                }
                let discord_state = if !discord.configured {
                    "needs app id"
                } else if discord.enabled && discord.connected {
                    "on · connected"
                } else if discord.enabled && discord.error.is_some() {
                    "on · unavailable"
                } else if discord.enabled {
                    "on · waiting for Discord"
                } else {
                    "off"
                };
                rows.push((
                    Row::setting("Discord presence", discord_state),
                    Setting::DiscordPresence,
                ));
                rows.extend([
                    (
                        Row::action(format!("retry {} pending", snap.pending)),
                        Setting::RetryScrobbles,
                    ),
                    (Row::action("authenticate Last.fm…"), Setting::AuthLastfm),
                    (
                        Row::action("authenticate ListenBrainz…"),
                        Setting::AuthListenbrainz,
                    ),
                    (Row::action("connect str/LISTEN…"), Setting::AuthStarlisten),
                    (
                        Row::setting(
                            "test str/LISTEN",
                            snap.providers
                                .iter()
                                .find(|p| p.provider == crate::activity::Provider::Starlisten)
                                .and_then(|p| p.server.as_deref())
                                .and_then(|server| server.strip_prefix("https://"))
                                .unwrap_or("connect first"),
                        ),
                        Setting::TestStarlisten,
                    ),
                ]);
                ("listening activity and scrobbling".into(), rows)
            }
            Focus::Player => {
                let q = self.player.queue.lock().unwrap();
                (
                    "player".into(),
                    vec![
                        (
                            Row::setting("visualizer", self.vis.mode.name()),
                            Setting::Visualizer,
                        ),
                        (
                            Row::setting("shuffle", on_off(q.shuffled())),
                            Setting::Shuffle,
                        ),
                        (
                            Row::setting("repeat", q.repeat().to_string().to_lowercase()),
                            Setting::Repeat,
                        ),
                        (
                            Row::setting("crossfade", on_off(self.player.crossfade())),
                            Setting::Crossfade,
                        ),
                        (
                            Row::setting(
                                "SSH audio compatibility",
                                on_off(self.audio_request("audio-compatibility") == "true"),
                            ),
                            Setting::AudioCompatibility,
                        ),
                        (
                            Row::setting("equalizer", on_off(self.eq.enabled)),
                            Setting::EqEnabled,
                        ),
                        (
                            Row::setting("animations", on_off(self.fx.active)),
                            Setting::Animations,
                        ),
                    ],
                )
            }
        };
        if matches!(panel, Focus::Player | Focus::Playlist)
            && self.import.is_none()
            && !self.player.vfs().is_remote()
        {
            rows.push((
                Row::action("Media Server…"),
                Setting::Media(media_server::Command::Open),
            ));
        }
        (title, rows)
    }

    /// What to do about a playlist named on the command line when a session
    /// was already running.
    ///
    /// Asked rather than guessed, and asked here rather than through a flag on
    /// the command that has already been typed: by the time anyone knows there
    /// was a session to join, the moment to have said so has passed.
    fn joining_for(&self) -> (String, Vec<(settings::Row, Setting)>) {
        use settings::Row;
        let name = self
            .session
            .joining
            .as_ref()
            .and_then(|p| p.file_stem())
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "that playlist".into());
        (
            format!("{name} was asked for, and a session is already playing"),
            vec![
                (
                    Row::action("join the session, leave it playing"),
                    Setting::JoinSession,
                ),
                (
                    Row::action(format!("load {name} into the session")),
                    Setting::ReplaceQueue,
                ),
            ],
        )
    }

    /// Where to write the playlist that has been edited.
    ///
    /// Overwriting is never assumed. The queue may have been built from a file
    /// curated for years, and turning an afternoon's browsing into a silent
    /// overwrite of it is not a trade anyone offered.
    fn saving_for(&self) -> (String, Vec<(settings::Row, Setting)>) {
        use settings::Row;
        let n = self.player.queue.lock().unwrap().tracks().len();
        let mut rows = vec![];
        if let Some(p) = &self.queue.source {
            let was = crate::playlist::m3u::read_file(p).map(|pl| pl.len()).ok();
            rows.push((
                Row::action(match was {
                    Some(was) => format!("overwrite {} ({was} \u{2192} {n})", self.queue.name),
                    None => format!("overwrite {}", self.queue.name),
                }),
                Setting::SaveOverwrite,
            ));
        }
        rows.push((
            Row::action("save as a new playlist\u{2026}"),
            Setting::SaveAsNew,
        ));
        rows.push((Row::action("cancel"), Setting::SaveCancel));
        (format!("{n} tracks, unsaved"), rows)
    }

    /// Open the save box, if there is anything to save.
    fn save_playlist(&mut self) {
        if self.player.queue.lock().unwrap().tracks().is_empty() {
            return self.note("nothing to save".into());
        }
        self.open_overlay(Focus::Playlist, Overlay::Saving);
    }

    /// Write the queue out as a playlist.
    fn write_playlist(&mut self, path: PathBuf) {
        let uris = {
            let q = self.player.queue.lock().unwrap();
            // The order on screen, not the storage order. They are different
            // the moment anything is grouped, shuffled, or arranged by hand --
            // and saving a list that does not match the one being looked at is
            // the arrangement being silently thrown away.
            q.view()
                .iter()
                .filter_map(|&i| q.tracks().get(i))
                .map(|t| t.uri.clone())
                .collect::<Vec<_>>()
        };
        let name = path
            .file_stem()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| self.queue.name.clone());
        let pl = crate::playlist::m3u::from_uris(&name, uris.into_iter());
        let n = pl.len();
        match crate::playlist::m3u::write_file(
            &pl,
            &path,
            crate::playlist::m3u::WriteStyle::MpdCompatible,
        ) {
            Ok(()) => {
                self.queue.dirty = false;
                self.queue.name = name.clone();
                self.queue.source = Some(path);
                self.rescan_playlists();
                self.note(format!("saved {n} tracks to {name}"));
            }
            Err(e) => self.note(format!("could not save: {e}")),
        }
    }

    /// Re-read the playlist directory, without opening the picker.
    ///
    /// `set_playlists` shows the picker as well, which is right at startup and
    /// wrong after a save -- it would throw an overlay over whatever the user
    /// was doing.
    fn rescan_playlists(&mut self) {
        // Beside the playlist that is loaded, or the configured directory.
        let dir = self
            .queue
            .source
            .as_ref()
            .and_then(|p| p.parent())
            .map(|p| p.to_path_buf())
            .or_else(|| crate::paths::playlist_dir().ok());
        if let Some(dir) = dir {
            self.over.playlists = crate::scan_playlist_dir(&dir);
        }
    }

    /// What `space` should do with what it just picked.
    ///
    /// Asked once per playlist rather than once per press: the answer is about
    /// the queue, not about this record, and being asked again for every album
    /// would make filling a playlist unbearable.
    fn adding_for(&self) -> (String, Vec<(settings::Row, Setting)>) {
        use settings::Row;
        let (what, items) = match &self.edit.adding {
            Some((w, i)) => (w.as_str(), i.len()),
            None => ("", 0),
        };
        let here = self.player.queue.lock().unwrap().tracks().len();
        (
            format!("{what} \u{2192} {}, which has {here}", self.queue.name),
            vec![
                (
                    Row::action(format!("add {items} to the end")),
                    Setting::AddAppend,
                ),
                (Row::action("replace what is loaded"), Setting::AddReplace),
                (Row::action("cancel"), Setting::AddCancel),
            ],
        )
    }

    /// `space`: put what is selected into the loaded playlist.
    fn library_add(&mut self, whole_album: bool) {
        let Some(lib) = &self.over.library else {
            return;
        };
        let (what, items) = lib.selection(whole_album);
        if items.is_empty() {
            return self.note("nothing selected".into());
        }
        // The remembered answer is about *this* playlist. If a different one
        // has been loaded since, ask again.
        let remembered = self
            .edit
            .add_mode
            .as_ref()
            .filter(|(name, _)| name == &self.queue.name)
            .map(|(_, m)| *m);
        match remembered {
            Some(mode) => self.apply_add(mode, items, &what),
            None => {
                self.edit.adding = Some((what, items));
                self.open_overlay(Focus::Playlist, Overlay::Adding);
            }
        }
    }

    /// Append or replace, skipping what is already there.
    ///
    /// Nothing is written to disk. The queue changes and is marked unsaved;
    /// the playlist file is untouched until it is saved on purpose.
    fn apply_add(&mut self, mode: Setting, items: Vec<QueueItem>, what: &str) {
        let replace = mode == Setting::AddReplace;
        let mut added = 0usize;
        let mut already = 0usize;

        // Not `owns`, which forwards a request as a side effect -- there is a
        // real one to send below, and it needs its answer.
        if self.session.link.is_none() {
            let mut q = self.player.queue.lock().unwrap();
            if replace {
                added = items.len();
                q.set_tracks(items);
            } else {
                // Already here is already here, whichever spelling it uses.
                let have: std::collections::HashSet<String> =
                    q.tracks().iter().map(|t| t.uri.to_string()).collect();
                for item in items {
                    if have.contains(&item.uri.to_string()) {
                        already += 1;
                        continue;
                    }
                    q.push(item);
                    added += 1;
                }
            }
        } else {
            // A window following the session sends the URIs rather than
            // touching a queue it does not own.
            let uris: Vec<String> = items.iter().map(|t| t.uri.to_string()).collect();
            let verb = if replace { "set-queue" } else { "enqueue" };
            let Ok(json) = serde_json::to_string(&uris) else {
                return self.note("could not send that".into());
            };
            // The count comes from the session rather than from hope. An
            // instance older than this one does not know the verb, and saying
            // "added 20" when nothing was added is the worst of both.
            let reply = self
                .session
                .link
                .as_ref()
                .and_then(|m| m.ask(&format!("{verb} {json}")));
            match reply.as_deref().map(str::trim) {
                Some(r) => match r.parse::<usize>() {
                    Ok(n) => added = n,
                    Err(_) => {
                        return self.note(format!(
                            "the session would not take them: {}",
                            r.trim_start_matches("error: ")
                        ))
                    }
                },
                None => return self.note("the session did not answer".into()),
            }
        }

        self.queue.dirty = true;
        let name = self.queue.name.clone();
        self.note(match (replace, already) {
            (true, _) => format!("{what} \u{2192} {name}, replacing what was there"),
            (false, 0) => format!("added {added} to {name}"),
            (false, n) => format!("added {added} to {name} \u{b7} {n} already there"),
        });
    }

    /// How the playlist is ordered, and which way round.
    ///
    /// One switch, not two: the dividers are a consequence of the album order
    /// rather than a setting of their own, because breaking a list that is not
    /// sorted by album puts a heading every second row.
    fn sorting_for(&self) -> (String, Vec<(settings::Row, Setting)>) {
        use settings::Row;
        let q = self.player.queue.lock().unwrap();
        let group = q.grouping();
        let shuffled = q.shuffled();
        let arranged = if self.session.link.is_some() {
            self.session.arranged
        } else {
            !q.manual_order().is_empty()
        };
        // A genuinely untagged queue cannot supply album boundaries.
        let tagged = q.tracks().iter().any(|t| t.album.is_some());
        drop(q);

        let order = if !tagged {
            "no album data".to_string()
        } else if shuffled {
            match group {
                Some(_) => "album by year (shuffled)".into(),
                None => "shuffled".into(),
            }
        } else {
            match group {
                Some(_) => "album by year".into(),
                None => "playlist order".into(),
            }
        };
        let mut rows = vec![
            (Row::setting("order", order), Setting::GroupOrder),
            (
                Row::setting(
                    "direction",
                    match (group, arranged) {
                        // A hand-made arrangement is not going in any
                        // direction, so saying "oldest first" under it would
                        // be a lie about what the list is doing.
                        (Some(_), true) => "by hand",
                        (Some(true), false) => "newest first",
                        (Some(false), false) => "oldest first",
                        (None, _) => "\u{2014}",
                    },
                ),
                Setting::GroupDirection,
            ),
        ];
        if arranged {
            rows.push((
                Row::action("forget my arrangement"),
                Setting::ClearAlbumOrder,
            ));
        }
        (self.queue.name.clone(), rows)
    }

    /// Shape the future queue from listening and sonic relationships.
    ///
    /// Gravity is deliberately separate from sorting: sorting applies an
    /// ordinary, predictable order, while Gravity plans a path through it.
    fn gravity_for(&self) -> (String, Vec<(settings::Row, Setting)>) {
        use settings::Row;
        let rows = vec![
            (
                Row::setting(
                    "journey",
                    format!(
                        "{}{}",
                        self.journey.settings.preset.label(),
                        match self.journey.settings.anchor_pull {
                            pull if pull > 0.0 => " · toward selected",
                            pull if pull < 0.0 => " · away from selected",
                            _ => "",
                        }
                    ),
                ),
                Setting::JourneyPreset,
            ),
            (
                Row::setting(
                    "journey pull",
                    format!("{}%", (self.journey.settings.intensity * 100.0).round()),
                ),
                Setting::JourneyIntensity,
            ),
            (
                Row::setting(
                    "artist gap",
                    format!("{} tracks", self.journey.settings.artist_gap),
                ),
                Setting::JourneyArtistGap,
            ),
            (
                Row::setting(
                    "artist variety",
                    format!(
                        "{}%",
                        (self.journey.settings.artist_variety * 100.0).round()
                    ),
                ),
                Setting::JourneyArtistVariety,
            ),
            (
                Row::setting(
                    "minimum match",
                    format!("{}%", (self.journey.settings.min_match * 100.0).round()),
                ),
                Setting::JourneyMinMatch,
            ),
            (
                Row::setting("journey seed", self.journey.settings.seed.to_string()),
                Setting::JourneySeed,
            ),
            (
                Row::action(if self.journey.processing {
                    "⠋ building related list…"
                } else {
                    "create related list"
                }),
                Setting::JourneyApply,
            ),
            (
                Row::action(format!(
                    "why this track?{}",
                    if self.journey.reasons.is_empty() {
                        " — no active journey"
                    } else {
                        ""
                    }
                )),
                Setting::JourneyWhy,
            ),
        ];
        (self.queue.name.clone(), rows)
    }

    /// Apply the complete year-order request to the playback owner. Do not
    /// report success when another instance rejects or fails to answer it.
    fn change_album_order(&mut self, on: bool, descending: bool) -> bool {
        if let Some(mirror) = &self.session.link {
            let group = match (on, descending) {
                (false, _) => "set-group off",
                (true, false) => "set-group album",
                (true, true) => "set-group album desc",
            };
            let requests = if on {
                vec!["set-shuffle off", "set-album-order", group]
            } else {
                vec![group]
            };
            for request in requests {
                match mirror.ask(request).as_deref() {
                    Some("ok") => {}
                    reply => {
                        let error = reply.unwrap_or("the playback owner did not answer");
                        self.note(format!(
                            "cannot change album order: {}",
                            error.trim_start_matches("error: ")
                        ));
                        return false;
                    }
                }
            }
            // Older owners do not publish direction; retain the requested one.
            self.queue.group_desc = descending;
            self.poll_mirror();
            if self.session_grouped() != on {
                self.note(
                    "album order has not updated — retry or restart the playback owner".into(),
                );
                return false;
            }
        } else {
            let mut queue = self.player.queue.lock().unwrap();
            if on {
                queue.set_shuffle(false);
                queue.set_manual_order(Vec::new());
            }
            queue.set_grouping(on.then_some(descending));
            self.queue.group_desc = descending;
        }
        self.follow_order();
        true
    }

    /// Turn album order on, or back off again, preserving the playing track.
    fn cycle_grouping(&mut self) {
        self.poll_mirror();
        let tagged = self
            .player
            .queue
            .lock()
            .unwrap()
            .tracks()
            .iter()
            .any(|t| t.album.as_ref().is_some_and(|a| !a.trim().is_empty()));
        if !tagged {
            return self
                .note("no album tags in this queue — tag the files or scan the library".into());
        }
        let on = !self.session_grouped();
        let descending = self.queue.group_desc;
        if !self.change_album_order(on, descending) {
            return;
        }
        self.note(match (on, descending) {
            (true, true) => "album order, newest first — shuffle off".into(),
            (true, false) => "album order, oldest first — shuffle off".into(),
            (false, _) => "back to the playlist's own order".into(),
        });
    }

    fn flip_grouping(&mut self) {
        self.poll_mirror();
        if !self.session_grouped() {
            return self.note("nothing to reverse until the albums are in order".into());
        }
        let descending = !self.queue.group_desc;
        if !self.change_album_order(true, descending) {
            return;
        }
        self.note(if descending {
            "newest records first".into()
        } else {
            "oldest records first".into()
        });
    }

    fn art_fetch(&self) -> bool {
        self.art_fetch.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Open a panel's settings, or close them if they are already open.
    fn open_settings(&mut self, panel: Focus) {
        self.open_overlay(panel, Overlay::Settings)
    }

    /// Open the playlist's ordering, or close it if it is already open.
    fn open_filter(&mut self) {
        self.panels.playlist = true;
        self.panels.focus = Focus::Playlist;
        self.open_overlay(Focus::Playlist, Overlay::Filter)
    }

    /// Open the playlist's Gravity Queue controls, or close them if they are
    /// already open.
    fn open_gravity(&mut self) {
        self.panels.playlist = true;
        self.panels.focus = Focus::Playlist;
        self.open_overlay(Focus::Playlist, Overlay::Gravity)
    }

    /// Build a new, seed-first list from related tracks in the current queue.
    /// The source playlist remains untouched until the listener explicitly
    /// saves the derived list somewhere.
    fn apply_journey(&mut self) {
        if self.journey.processing {
            return;
        }
        if self.journey.settings.preset == crate::journey::Preset::Off {
            self.journey.reasons.clear();
            return self.note("choose a journey in gravity first".into());
        }

        if self.journey.settings.preset == crate::journey::Preset::Bridge {
            let Some(anchor) = self.cursor_track() else {
                return self.note("select the track the bridge should land on".into());
            };
            let playing = self.player.queue.lock().unwrap().current_index();
            if Some(anchor) == playing {
                return self.note("select a different destination for the bridge".into());
            }
            self.journey.settings.anchor = Some(anchor);
        }

        self.journey.processing = true;
        self.refresh_settings();
        self.note("⠋ building related list…".into());
    }

    fn shape_upcoming_tracks(&mut self) {
        let index = match self.player.vfs().index_path() {
            Ok(path) => path,
            Err(error) => return self.note(format!("cannot find the library index: {error}")),
        };
        let db = match crate::library::db::Db::open_readonly(&index) {
            Ok(db) => db,
            Err(error) => return self.note(format!("cannot read the library index: {error}")),
        };
        let active = {
            let q = self.player.queue.lock().unwrap();
            q.current().cloned().map(|playing| {
                let anchor = self
                    .journey
                    .settings
                    .anchor
                    .and_then(|track| q.tracks().get(track))
                    .cloned();
                (playing, anchor, q.revision())
            })
        };
        let Some((playing_item, anchor_item, revision)) = active else {
            return self.note("play a track to use as the Gravity base".into());
        };

        // Gravity always derives from the full canonical library, regardless
        // of which playlist happens to be open. An active alternate encoding
        // that the canonical browser model hides is appended explicitly so it
        // can remain the exact first/playing track.
        let model = match self.browse_model() {
            Ok(model) => model,
            Err(error) => return self.note(format!("cannot read the library index: {error}")),
        };
        let mut items: Vec<QueueItem> = model
            .tracks
            .iter()
            .map(|track| track.item.clone())
            .collect();
        let current = include_gravity_track(&mut items, &playing_item);
        let mut settings = self.journey.settings.clone();
        settings.anchor = anchor_item
            .as_ref()
            .map(|anchor| include_gravity_track(&mut items, anchor));
        let order: Vec<usize> = (0..items.len()).collect();

        // A bounded priority pass analyzes up to 25 missing members before
        // idle library work, making a later application richer without
        // blocking the UI on analysis.
        if let Some(worker) = &self.sonic {
            worker.request_tracks(items.iter().map(|item| item.uri.to_string()).collect());
        }
        let features = crate::journey::load_features(&db.conn, &items);
        let plan = crate::journey::plan(
            &items,
            &order,
            current,
            &features,
            &settings,
            crate::library::db::now_secs(),
        );

        let seed = plan.order.first().copied().unwrap_or(current);
        let seed_item = items[seed].clone();
        let selected = plan.order.len();
        let removed = items.len().saturating_sub(selected);
        let matched = plan.match_quality.len();
        let average_quality = (matched > 0)
            .then(|| plan.match_quality.values().copied().sum::<f32>() / matched as f32);
        let lowest_quality = plan.match_quality.values().copied().reduce(f32::min);
        let selected_items: Vec<QueueItem> = plan
            .order
            .iter()
            .map(|&track| items[track].clone())
            .collect();
        let remapped_reasons = plan
            .order
            .iter()
            .enumerate()
            .filter_map(|(new, old)| plan.reasons.get(old).cloned().map(|reason| (new, reason)))
            .collect();

        if let Some(link) = &self.session.link {
            let request = serde_json::json!({"revision": revision, "tracks": selected_items});
            match link
                .ask(&format!("set-derived-list {request}"))
                .as_deref()
                .map(str::trim)
            {
                Some("ok") => {}
                Some(error) => {
                    return self.note(format!(
                        "the session would not shape the journey: {}",
                        error.trim_start_matches("error: ")
                    ))
                }
                None => return self.note("the session did not answer".into()),
            }
        }

        let installed = {
            let mut queue = self.player.queue.lock().unwrap();
            if queue.revision() != revision {
                false
            } else {
                queue.set_journey_tracks(selected_items)
            }
        };
        if !installed {
            return self.note("the queue changed while the journey was being planned".into());
        }
        if seed_item.uri != playing_item.uri {
            self.activity.manual_end();
            let uri = seed_item.uri.to_string();
            self.command(&Command::PlayIndex(0), &format!("play-uri {uri}"));
        }
        self.journey.reasons = remapped_reasons;
        self.journey.analyzed = plan.analyzed;
        self.journey.settings.anchor = None;
        self.journey.settings.anchor_pull = 0.0;
        let seed_name = seed_item
            .title
            .as_deref()
            .unwrap_or_else(|| seed_item.uri.backing_path());
        self.queue.name = format!("{} from {seed_name}", self.journey.settings.preset.label());
        self.queue.source = None;
        self.queue.cursor = 0;
        self.queue.scroll = 0;
        self.queue.dirty = true;
        let quality = match (average_quality, lowest_quality) {
            (Some(average), Some(lowest)) => format!(
                "{matched} good matches · quality avg {:.0}% / low {:.0}%",
                average * 100.0,
                lowest * 100.0
            ),
            _ => format!(
                "no matches met the {:.0}% minimum",
                self.journey.settings.min_match * 100.0
            ),
        };
        self.note(format!(
            "{} list created · {selected} tracks · {quality} · {removed} filtered out · {}/{} analyzed",
            self.journey.settings.preset.label(),
            self.journey.analyzed,
            items.len()
        ));
    }

    fn explain_journey_track(&mut self) {
        let Some(track) = self.cursor_track() else {
            return;
        };
        let explanation = self
            .journey
            .reasons
            .get(&track)
            .cloned()
            .unwrap_or_else(|| "this row was not placed by the active journey".into());
        self.note(explanation);
    }

    /// The one overlay, showing whichever list was asked for.
    ///
    /// Keyed on the pair: asking for the list that is already up closes it,
    /// and asking for the other one switches to it rather than closing.
    fn open_overlay(&mut self, panel: Focus, kind: Overlay) {
        if self
            .over
            .settings
            .as_ref()
            .is_some_and(|s| s.panel == panel && s.kind == kind)
        {
            self.over.settings = None;
            return;
        }
        let (title, built) = self.settings_for(panel, kind);
        if built.is_empty() {
            return self.note("nothing to change here".into());
        }
        let (rows, items) = built.into_iter().unzip();
        self.over.settings = Some(SettingsState {
            panel,
            kind,
            title,
            rows,
            items,
            cursor: 0,
            scroll: 0,
        });
    }

    fn move_settings(&mut self, delta: i32) {
        let Some(s) = &mut self.over.settings else {
            return;
        };
        let last = s.rows.len().saturating_sub(1) as i32;
        s.cursor = (s.cursor as i32 + delta).clamp(0, last) as usize;
    }

    /// Rebuild the rows in place, so the values shown are the values that are.
    fn refresh_settings(&mut self) {
        let Some(s) = &self.over.settings else { return };
        let (title, built) = self.settings_for(s.panel, s.kind);
        let (rows, items) = built.into_iter().unzip();
        if let Some(s) = &mut self.over.settings {
            s.title = title;
            s.rows = rows;
            s.items = items;
            s.cursor = s.cursor.min(s.rows.len().saturating_sub(1));
            s.scroll = s.scroll.min(s.cursor);
        }
    }

    /// Act on the row the cursor is over.
    fn take_setting(&mut self) {
        let Some(s) = &self.over.settings else { return };
        let Some(item) = s.items.get(s.cursor).copied() else {
            return;
        };
        self.apply_setting(item);
    }

    fn apply_setting(&mut self, item: Setting) {
        match item {
            Setting::Panel(panel) => {
                self.over.settings = None;
                self.handle(match panel {
                    Focus::Equalizer => Action::ToggleEqPanel,
                    Focus::Album => Action::ToggleAlbumPanel,
                    Focus::History => Action::ToggleHistoryPanel,
                    Focus::Playlist => Action::TogglePlaylistPanel,
                    Focus::Player => return,
                });
                if self.panel_open(panel) {
                    self.panels.focus = panel;
                }
            }
            Setting::Graphics => self.cycle_graphics(),
            Setting::FetchArt => self.toggle_art_fetch(),
            // The answer is kept for this playlist, so the next `space` goes
            // straight in. Cancelling remembers nothing.
            Setting::AddAppend | Setting::AddReplace => {
                self.over.settings = None;
                let Some((what, items)) = self.edit.adding.take() else {
                    return;
                };
                self.edit.add_mode = Some((self.queue.name.clone(), item));
                return self.apply_add(item, items, &what);
            }
            Setting::AddCancel => {
                self.edit.adding = None;
                self.over.settings = None;
                return;
            }
            Setting::SavePlaylist => {
                self.over.settings = None;
                return self.save_playlist();
            }
            Setting::SaveOverwrite => {
                self.over.settings = None;
                let Some(p) = self.queue.source.clone() else {
                    return;
                };
                return self.write_playlist(p);
            }
            Setting::SaveAsNew => {
                self.over.settings = None;
                self.edit.naming = Some(String::new());
                return;
            }
            Setting::SaveCancel => {
                self.over.settings = None;
                return;
            }
            // The rows that lead somewhere close the settings behind them,
            // rather than stacking one overlay on another.
            Setting::ChooseCover => {
                self.over.settings = None;
                return self.open_chooser();
            }
            Setting::RetryCover => {
                self.over.settings = None;
                return self.retry_cover();
            }
            Setting::OpenCover => {
                self.over.settings = None;
                return self.open_cover();
            }
            Setting::OpenArtistCatalog => {
                self.over.settings = None;
                return self.open_catalog(crate::library::art::CatalogTarget::Artist);
            }
            Setting::OpenAlbumCatalog => {
                self.over.settings = None;
                return self.open_catalog(crate::library::art::CatalogTarget::Album);
            }
            Setting::ReloadLibrary => {
                self.over.settings = None;
                return self.handle(Action::LoadLibrary);
            }
            Setting::LoadPlaylist => {
                self.over.settings = None;
                return self.handle(Action::OpenPlaylistPicker);
            }
            Setting::Shuffle => self.handle(Action::ToggleShuffle),
            Setting::Repeat => self.handle(Action::CycleRepeat),
            Setting::Visualizer => self.handle(Action::ToggleVisualizer),
            Setting::Crossfade => self.handle(Action::ToggleCrossfade),
            Setting::AudioCompatibility => {
                let on = self.audio_request("audio-compatibility") == "true";
                let reply = self.audio_request(if on {
                    "audio-compatibility off"
                } else {
                    "audio-compatibility on"
                });
                if reply != "ok" {
                    self.note(reply);
                }
            }
            Setting::Animations => self.handle(Action::ToggleAnimations),
            Setting::JoinSession => {
                let name = self.queue.name.clone();
                self.session.joining = None;
                self.over.settings = None;
                return self.note(format!("joined \u{2014} {name} is still playing"));
            }
            Setting::ReplaceQueue => {
                let Some(path) = self.session.joining.take() else {
                    self.over.settings = None;
                    return;
                };
                self.over.settings = None;
                return self.load_playlist_into_session(&path);
            }
            Setting::GroupOrder => self.cycle_grouping(),
            Setting::GroupDirection => self.flip_grouping(),
            Setting::ClearAlbumOrder => {
                if self.owns("set-album-order") {
                    self.player
                        .queue
                        .lock()
                        .unwrap()
                        .set_manual_order(Vec::new());
                }
                self.follow_order();
                self.note("back to year order".into());
            }
            Setting::JourneyPreset => {
                self.journey.settings.preset = self.journey.settings.preset.next();
                self.journey.settings.anchor = None;
                self.journey.settings.anchor_pull = 0.0;
                if self.journey.settings.preset == crate::journey::Preset::Off {
                    self.journey.reasons.clear();
                }
                self.refresh_settings();
                self.note(format!("journey: {}", self.journey.settings.preset.label()));
            }
            Setting::JourneyIntensity => {
                self.journey.settings.intensity = match self.journey.settings.intensity {
                    v if v < 0.38 => 0.5,
                    v if v < 0.63 => 0.75,
                    v if v < 0.88 => 1.0,
                    _ => 0.25,
                };
                self.refresh_settings();
            }
            Setting::JourneyArtistGap => {
                self.journey.settings.artist_gap = match self.journey.settings.artist_gap {
                    0 => 2,
                    1..=3 => 4,
                    4..=7 => 8,
                    _ => 0,
                };
                self.refresh_settings();
            }
            Setting::JourneyArtistVariety => {
                self.journey.settings.artist_variety = match self.journey.settings.artist_variety {
                    v if v < 0.13 => 0.25,
                    v if v < 0.38 => 0.5,
                    v if v < 0.63 => 0.75,
                    v if v < 0.88 => 1.0,
                    _ => 0.0,
                };
                self.refresh_settings();
            }
            Setting::JourneyMinMatch => {
                self.journey.settings.min_match = match self.journey.settings.min_match {
                    v if v < 0.68 => 0.70,
                    v if v < 0.73 => 0.75,
                    v if v < 0.78 => 0.80,
                    v if v < 0.83 => 0.85,
                    v if v < 0.88 => 0.90,
                    _ => 0.65,
                };
                self.refresh_settings();
            }
            Setting::JourneySeed => {
                self.journey.settings.seed = self.journey.settings.seed.wrapping_add(1).max(1);
                self.refresh_settings();
            }
            Setting::JourneyApply => {
                return self.apply_journey();
            }
            Setting::JourneyWhy => return self.explain_journey_track(),
            Setting::EqEnabled => self.handle(Action::ToggleEqEnabled),
            Setting::EqPreset => {
                self.open_eq_profiles();
                return;
            }
            Setting::EqSaveProfile => {
                self.save_eq_profile();
                return;
            }
            Setting::EqNewProfile => {
                self.begin_eq_name(EqField::NewProfile);
                return;
            }
            Setting::EqDuplicateProfile => {
                self.begin_eq_name(EqField::SaveAsProfile);
                return;
            }
            Setting::EqRenameProfile => {
                self.begin_eq_name(EqField::RenameProfile);
                return;
            }
            Setting::EqDeleteProfile => {
                self.open_eq_profiles();
                self.eq_library_action("delete");
                return;
            }
            Setting::EqReset => {
                self.select_eq_profile(0);
            }
            Setting::EqImport => {
                self.over.settings = None;
                self.open_eq_files(crate::ui::panels::files::Purpose::ImportEq);
                return;
            }
            Setting::EqExport => {
                self.over.settings = None;
                self.open_eq_files(crate::ui::panels::files::Purpose::ExportEq);
                return;
            }
            Setting::EqStageEnabled => {
                let at = self.eq.stage;
                if let Some(stage) = self.eq.active_mut().stages.get_mut(at) {
                    stage.enabled = !stage.enabled;
                }
                self.finish_eq_edit();
            }
            Setting::EqType => {
                use crate::audio::dsp::apo::{BiquadKind as K, Filter, Width};
                let at = self.eq.stage;
                if let Some(stage) = self.eq.active_mut().stages.get_mut(at) {
                    stage.filter = match &stage.filter {
                        Filter::Preamp { .. } => Filter::Biquad {
                            kind: K::Peaking,
                            frequency: 1000.0,
                            gain_db: 0.0,
                            width: Width::Q(1.0),
                            corner_frequency: false,
                        },
                        Filter::Biquad { kind, .. } => {
                            let next = match kind {
                                K::Peaking => Some(K::LowPass),
                                K::LowPass => Some(K::HighPass),
                                K::HighPass => Some(K::BandPass),
                                K::BandPass => Some(K::LowShelf),
                                K::LowShelf => Some(K::HighShelf),
                                K::HighShelf => Some(K::Notch),
                                K::Notch => Some(K::AllPass),
                                K::AllPass => None,
                            };
                            match next {
                                Some(kind) => Filter::Biquad {
                                    kind,
                                    frequency: 1000.0,
                                    gain_db: 0.0,
                                    width: Width::Q(1.0),
                                    corner_frequency: false,
                                },
                                None => Filter::GraphicEq {
                                    points: vec![(20.0, 0.0), (20_000.0, 0.0)],
                                },
                            }
                        }
                        Filter::GraphicEq { .. } => Filter::Iir {
                            numerator: vec![1.0, 0.0],
                            denominator: vec![1.0, 0.0],
                        },
                        Filter::Iir { .. } => Filter::Preamp { gain_db: 0.0 },
                    };
                }
                self.finish_eq_edit();
            }
            Setting::EqChannels => {
                use crate::audio::dsp::apo::ChannelMask;
                let at = self.eq.stage;
                if let Some(stage) = self.eq.active_mut().stages.get_mut(at) {
                    stage.channels = match stage.channels.0 {
                        u64::MAX => ChannelMask(1),
                        1 => ChannelMask(2),
                        _ => ChannelMask::ALL,
                    };
                }
                self.finish_eq_edit();
            }
            Setting::EqFrequency => {
                self.begin_eq_value(EqField::Frequency);
                return;
            }
            Setting::EqGain => {
                self.begin_eq_value(EqField::Gain);
                return;
            }
            Setting::EqWidth => {
                use crate::audio::dsp::apo::Filter;
                let field = match self
                    .eq
                    .active()
                    .stages
                    .get(self.eq.stage)
                    .map(|s| &s.filter)
                {
                    Some(Filter::GraphicEq { .. }) => EqField::GraphicPoints,
                    Some(Filter::Iir { .. }) => EqField::IirCoefficients,
                    _ => EqField::Width,
                };
                self.begin_eq_value(field);
                return;
            }
            Setting::EqAdd => {
                use crate::audio::dsp::apo::{BiquadKind, ChannelMask, Filter, Stage, Width};
                self.eq.active_mut().stages.push(Stage {
                    enabled: true,
                    channels: ChannelMask::ALL,
                    filter: Filter::Biquad {
                        kind: BiquadKind::Peaking,
                        frequency: 1000.0,
                        gain_db: 0.0,
                        width: Width::Q(1.0),
                        corner_frequency: false,
                    },
                });
                self.eq.stage = self.eq.active().stages.len() - 1;
                self.finish_eq_edit();
            }
            Setting::EqDuplicate => {
                let at = self.eq.stage;
                if let Some(stage) = self.eq.active().stages.get(at).cloned() {
                    self.eq.active_mut().stages.insert(at + 1, stage);
                    self.eq.stage = at + 1;
                    self.finish_eq_edit();
                }
            }
            Setting::EqMoveUp => {
                let at = self.eq.stage;
                if at > 0 {
                    self.eq.active_mut().stages.swap(at, at - 1);
                    self.eq.stage -= 1;
                    self.finish_eq_edit();
                }
            }
            Setting::EqMoveDown => {
                let at = self.eq.stage;
                if at + 1 < self.eq.active().stages.len() {
                    self.eq.active_mut().stages.swap(at, at + 1);
                    self.eq.stage += 1;
                    self.finish_eq_edit();
                }
            }
            Setting::EqRemove => {
                let at = self.eq.stage;
                if at < self.eq.active().stages.len() {
                    self.eq.active_mut().stages.remove(at);
                }
                self.eq.stage = self
                    .eq
                    .stage
                    .min(self.eq.active().stages.len().saturating_sub(1));
                self.finish_eq_edit();
            }
            Setting::Scrobble(provider) => self.toggle_scrobbler(provider),
            Setting::Media(command) => return self.media_action(command),
            Setting::DiscordPresence => {
                let status = self.discord.snapshot();
                if !status.configured {
                    return self.note(
                        "create a Discord application named STAR/AMP, then set discord.client_id in config.toml"
                            .into(),
                    );
                }
                let on = !status.enabled;
                self.discord.set_enabled(on);
                self.note(format!(
                    "Discord presence {}",
                    if on { "on" } else { "off" }
                ));
            }
            Setting::RetryScrobbles => {
                self.activity.retry();
                self.note("retrying queued scrobbles".into());
            }
            Setting::AuthLastfm => {
                self.over.settings = None;
                self.edit.auth = Some(AuthInput::LastfmKey(String::new()));
            }
            Setting::AuthStarlisten => {
                self.over.settings = None;
                self.edit.auth = Some(AuthInput::StarlistenServer(String::new()));
            }
            Setting::TestStarlisten => {
                self.over.settings = None;
                self.edit.auth = Some(AuthInput::checking(|| {
                    crate::activity::starlisten::test_saved()?;
                    Ok(StarlistenCheck::Verified)
                }));
            }
            Setting::AuthListenbrainz => {
                self.over.settings = None;
                self.edit.auth = Some(AuthInput::Listenbrainz(String::new()));
            }
        }
        self.refresh_settings();
    }

    fn toggle_scrobbler(&mut self, provider: crate::activity::Provider) {
        let current = self
            .activity
            .snapshot()
            .providers
            .iter()
            .find(|p| p.provider == provider)
            .map(|p| p.enabled)
            .unwrap_or(false);
        let on = !current;
        self.set_scrobbler(provider, on);
        self.note(format!(
            "{} {}",
            provider.label(),
            if on { "on" } else { "off" }
        ));
    }

    fn enable_scrobbler(&mut self, provider: crate::activity::Provider) {
        self.set_scrobbler(provider, true);
    }

    fn set_scrobbler(&mut self, provider: crate::activity::Provider, on: bool) {
        self.activity.set_enabled(provider, on);
        if self.is_mirror() {
            self.remote(&format!("set-scrobble {} {on}", provider.key()));
        }
    }

    /// Step through how covers are drawn, and remember the choice.
    fn cycle_graphics(&mut self) {
        use crate::ui::graphics::Mode;
        let next = match self.graphics.mode() {
            Mode::Auto => Mode::Kitty,
            Mode::Kitty => Mode::Blocks,
            Mode::Blocks => Mode::Off,
            Mode::Off => Mode::Auto,
        };
        let took = self.graphics.set_mode(next);
        if took {
            self.note(format!("covers: {}", self.graphics.name()));
        } else {
            // Detection can only happen before the alternate screen, so `auto`
            // cannot go and look now. Saying so beats appearing to do nothing.
            self.note("covers: auto \u{2014} detected on the next start".into());
        }
    }

    fn toggle_art_fetch(&mut self) {
        let on = !self.art_fetch();
        self.art_fetch
            .store(on, std::sync::atomic::Ordering::Relaxed);
        self.note(if on {
            "cover art archive: on \u{2014} artist and album names are sent to musicbrainz".into()
        } else {
            "cover art archive: off".to_string()
        });
    }

    /// Open the cover chooser for what is playing.
    fn open_chooser(&mut self) {
        if self.over.chooser.is_some() {
            self.over.chooser = None;
            return;
        }
        let Some(uri) = self.current_uri() else {
            return self.note("nothing playing to choose a cover for".into());
        };
        let Some(album) = self.art.as_ref().and_then(|w| w.album_for(&uri)) else {
            return self.note("still looking this album up".into());
        };

        // Images already here first, then releases the archive offered. One
        // list, because from the user's side it is one question.
        let mut rows: Vec<chooser::Row> = album
            .labels
            .iter()
            .map(|label| chooser::Row {
                label: label.clone(),
                note: "on disk".into(),
                remote: false,
            })
            .collect();
        let local = rows.len();
        rows.extend(album.offers.iter().map(|r| chooser::Row {
            label: r.describe(),
            // The similarity, because it is the reason this was not taken
            // automatically and the user is being asked to overrule it.
            note: format!("{}%", (r.similarity * 100.0).round() as u32),
            remote: true,
        }));

        if rows.is_empty() {
            return self.note("no covers and no releases to choose from".into());
        }
        self.panels.album = true;
        self.over.chooser = Some(Chooser {
            cursor: album.choice.min(rows.len() - 1),
            uri,
            rows,
            local,
            scroll: 0,
        });
    }

    fn move_chooser(&mut self, delta: i32) {
        let Some(c) = &mut self.over.chooser else {
            return;
        };
        let last = c.rows.len().saturating_sub(1) as i32;
        c.cursor = (c.cursor as i32 + delta).clamp(0, last) as usize;
    }

    /// Use whatever the cursor is on.
    fn take_chosen_cover(&mut self) {
        let Some(c) = self.over.chooser.take() else {
            return;
        };
        let Some(w) = &self.art else { return };
        self.graphics.forget_all();

        if c.cursor < c.local {
            // An image already here: step the album's own choice to it.
            let Some(current) = w.album_for(&c.uri).map(|a| a.choice) else {
                return;
            };
            w.cycle(&c.uri, c.cursor as i32 - current as i32);
            self.note(format!("cover: {}", c.rows[c.cursor].label))
        } else {
            w.choose_release(&c.uri, c.cursor - c.local);
            self.note(format!("fetching {}", c.rows[c.cursor].label))
        }
    }

    /// Show a different one of this album's covers.
    fn cycle_cover(&mut self, delta: i32) {
        let Some(uri) = self.current_uri() else {
            return;
        };
        let Some(w) = &self.art else { return };
        match w.album_for(&uri).map(|a| a.choices) {
            Some(n) if n > 1 => {
                w.cycle(&uri, delta);
                // Not what makes the new one appear -- a different picture is
                // a different entry -- but what gives the terminal back the
                // memory the old one is still sitting in.
                self.graphics.forget_all();
            }
            _ => self.note("no other cover for this album".into()),
        }
    }

    fn open_cover(&mut self) {
        let Some(uri) = self.current_uri() else {
            return self.note("nothing playing to open artwork for".into());
        };
        let Some(w) = &self.art else {
            return self.note("no library artwork is available".into());
        };
        if w.album_for(&uri).and_then(|a| a.image.clone()).is_none() {
            return self.note("this album has no image to open".into());
        }
        if w.open_image(&uri, &self.art_viewer) {
            self.note("opening full-resolution artwork\u{2026}".into());
        } else {
            self.note("artwork worker is busy — try again".into());
        }
    }

    fn open_catalog(&mut self, target: crate::library::art::CatalogTarget) {
        let Some(uri) = self.current_uri() else {
            return self.note("nothing playing to look up".into());
        };
        let Some(w) = &self.art else {
            return self.note("no library metadata is available".into());
        };
        if w.open_catalog(&uri, target) {
            self.note(match target {
                crate::library::art::CatalogTarget::Artist => {
                    "looking up the artist\u{2026}".into()
                }
                crate::library::art::CatalogTarget::Album => "looking up the album\u{2026}".into(),
            });
        } else {
            self.note("album lookup worker is busy — try again".into());
        }
    }

    fn poll_art_outcome(&mut self) {
        let message = self.art.as_ref().and_then(|w| w.outcome());
        if let Some(message) = message {
            self.note(message);
        }
    }

    /// Ask the art worker about the current track, once per track.
    ///
    /// Resolve for either the album panel or the desktop's MPRIS artwork.
    fn pump_album(&mut self) {
        if !self.panels.album && self.mpris.is_none() {
            return;
        }
        let Some(w) = &self.art else { return };
        let uri = self.current_uri();
        if uri == self.art_uri {
            return;
        }
        if let Some(u) = &uri {
            w.look_up(u);
        }
        self.art_uri = uri;
    }

    fn draw_status(&self, area: Rect, buf: &mut starcore::ratatui::buffer::Buffer) {
        // The right-hand indicators are always shown, lit or dim. A transient
        // message must not be the only way to learn what mode you are in --
        // that is state, not news, and the visualizer had exactly that problem:
        // its name flashed for three seconds after `w` and then vanished.
        let (shuffled, repeat) = {
            let q = self.player.queue.lock().unwrap();
            (q.shuffled(), q.repeat())
        };
        let segments = status_indicators(self.vis.mode, shuffled, repeat, self.player.crossfade());
        let selecting_theme = self
            .look
            .theme_selection_until
            .is_some_and(|until| Instant::now() < until);
        draw_status_bar(area, buf, &self.look.theme, &segments, selecting_theme);
        if !selecting_theme {
            let progress = self.import_banner().map(|(text, _)| text);
            if let Some(output) = progress.as_ref().or(self.audio_output.as_ref()) {
                let width = area.width.saturating_sub(indicator_width(&segments) + 12);
                buf.set_stringn(
                    area.x + 9,
                    area.y,
                    output,
                    usize::from(width),
                    Style::default()
                        .fg(rgb(self.look.theme.status_fg))
                        .bg(rgb(self.look.theme.status_bg)),
                );
            }
        }
    }

    fn draw_help(&self, area: Rect, buf: &mut starcore::ratatui::buffer::Buffer) {
        draw_help_overlay(&self.look.theme, &self.panels.help_guide, area, buf)
    }
}
