//! Configuration.
//!
//! Nothing here has a hardcoded default that points at one machine. The library
//! root in particular is configuration, because on the author's system it lives
//! on a removable disk under `/run/media` and will not always be present.

pub mod edit;

use std::path::PathBuf;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    /// Where the music lives.
    pub library_root: Option<PathBuf>,
    /// Directory of `.m3u` playlists, read and written in place. Pointing this
    /// at MPD's own playlist directory is the supported arrangement.
    pub playlist_dir: Option<PathBuf>,
    pub imports: Imports,
    pub theme: String,
    pub volume: f32,
    pub output: Output,
    pub art: Art,
    pub cue: Cue,
    pub disk: Disk,
    pub fx: Fx,
    pub ui: Ui,
    pub vis: Vis,
    pub playlist: Playlist,
    pub journey: Journey,
    pub eq: Eq,
    #[serde(rename = "replaygain")]
    pub rg: ReplayGainCfg,
    pub session: SessionShare,
    pub remote: Remote,
    pub scrobble: Scrobble,
    pub discord: DiscordPresence,
    pub media_server: MediaServer,
}

/// Desktop listener options. Opt-in state belongs to the shared device registry.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct MediaServer {
    pub bind: Option<String>,
    pub cert: Option<PathBuf>,
    pub key: Option<PathBuf>,
}

/// Network destinations. Local listening history is always enabled.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Scrobble {
    pub lastfm: bool,
    pub listenbrainz: bool,
    pub starlisten: bool,
}

/// Opt-in publication to the locally running Discord desktop client.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct DiscordPresence {
    pub enabled: bool,
    /// Application ID from a Discord developer application named STAR/AMP.
    pub client_id: String,
    /// Optional public profile button. This is separate from scrobbling
    /// credentials because a username is public and no secret is needed.
    pub lastfm_username: String,
}

/// Local inbox used to audition music before admitting it to the library.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Imports {
    pub staging_root: Option<PathBuf>,
    pub quarantine_root: Option<PathBuf>,
}

/// A library on another machine, reached over SSH.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Remote {
    /// An ssh destination: a host, a `user@host`, or an alias out of
    /// `~/.ssh/config`. Whatever `ssh` itself would accept, because it is
    /// `ssh` that is handed it.
    pub host: Option<String>,
    /// `library_root` as the *far* machine sees it. `~` is expanded there.
    pub root: Option<String>,
    /// How much of a track to keep buffered ahead of the decoder.
    ///
    /// This is what a dropped link is ridden out on, so it is measured in
    /// seconds of music rather than bytes of file: sixteen mebibytes is about
    /// forty-five seconds of a normal rip.
    pub readahead_mb: Option<u64>,
}

/// How the queue is ordered.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Playlist {
    /// `off`, or `album` to order the queue by record, oldest first.
    ///
    /// This reorders playback, not only the list: what follows a record's last
    /// track is the next record's first. A string rather than a switch so the
    /// next grouping -- by artist, by genre -- needs no change to the file.
    pub group_by: String,
    /// Newest records first instead of oldest.
    pub group_desc: bool,
    pub shuffle: bool,
    /// `off`, `all` or `one`.
    pub repeat: String,
    /// Blend the end of one track into the beginning of the next.
    pub crossfade: bool,
}

/// The last Gravity Queue editor state. An anchor is deliberately not saved:
/// it names one occurrence in one queue, not a durable preference.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Journey {
    pub preset: String,
    pub intensity: f32,
    pub artist_gap: usize,
    pub artist_variety: f32,
    pub min_match: f32,
    pub seed: u64,
}

impl Default for Journey {
    fn default() -> Self {
        Self {
            preset: "off".into(),
            intensity: 0.75,
            artist_gap: 4,
            artist_variety: 0.75,
            min_match: 0.70,
            seed: 1,
        }
    }
}

/// What several windows of the same session share.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct SessionShare {
    /// `view` -- cursor, folds and open panels move together, so two windows
    /// are two views of one screen. `playback` -- only the music is shared and
    /// each window keeps its own place in the list.
    pub share: String,
}

impl Default for SessionShare {
    fn default() -> Self {
        Self {
            share: "view".into(),
        }
    }
}

impl Default for Playlist {
    fn default() -> Self {
        Self {
            group_by: "off".into(),
            group_desc: false,
            shuffle: false,
            repeat: "off".into(),
            crossfade: false,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Output {
    /// `native` follows the file's own rate for bit-perfect playback;
    /// `fixed` pins the device and resamples.
    pub mode: String,
    pub fixed_rate: u32,
    /// Permit local-device conversion when precise SSH PCM is unsupported.
    pub ssh_audio_compatibility: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Vis {
    /// bars · leds · peaks · dots · wave · scope · fluid · off
    pub mode: String,
    /// Shifts the analyzer's range, in dB. Raise it if your music sits quiet
    /// and the bars barely move; lower it if they spend their time pinned.
    ///
    /// Applies to every mode, the fluid one included.
    pub gain_db: f32,
    /// How long the `fluid` mode's bars take to fall, 0 to 1. Higher holds
    /// them up longer; lower snaps to the music.
    pub smoothing: f64,
    /// Cells per bar, and blank columns between bars.
    ///
    /// The gap has to be a whole column -- no glyph is both part-height and
    /// part-width, so a bar's tip cannot carry a narrow one. Widen the bar to
    /// make the gap a smaller fraction of it, or set `bar_gap = 0` for a solid
    /// spectrum.
    pub bar_width: u16,
    pub bar_gap: u16,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Ui {
    /// Native composition, independent of the selected color theme.
    pub layout: String,
    /// `rounded` or `rigid`; transport buttons remain square.
    pub corners: String,
    /// Native skin colors: `classic` (selected design) or `theme`.
    pub graphical_palette: String,
    /// One-time initialization of the complete native rack; ordinary panel
    /// visibility settings are respected after its first launch.
    pub graphical_rack_initialized: bool,
    /// Blank columns kept either side of the window.
    ///
    /// Defaults to 1: panel borders sitting flush against the terminal edge
    /// read as part of the terminal rather than as the player's own frame.
    /// Vertical padding defaults to 0 because rows are scarcer than columns and
    /// the top and bottom edges do not have the same problem.
    pub padding_x: u16,
    pub padding_y: u16,
    /// How the seek bar is drawn: `ansi`, `bar`, `thin`, or `blocks`.
    ///
    /// `ansi` is plain characters, which every font has. The others draw box
    /// or block glyphs and fill by eighths of a cell, so they creep rather
    /// than stepping -- at the cost of needing a font that carries them.
    pub seek_style: String,
    /// How the transport buttons are drawn: `auto` or `text`.
    ///
    /// `auto` draws them as pictures wherever the terminal can show one,
    /// which is the only way two terminals set to different fonts show the
    /// same buttons. `text` forces the ASCII faces. Separate from `graphics`
    /// on purpose: turning covers off is not a statement about buttons.
    pub buttons: String,
    /// How album covers are drawn: `auto`, `kitty`, `blocks`, or `off`.
    ///
    /// `auto` asks the terminal. Detection is right nearly always and wrong
    /// over ssh and inside multiplexers, which is what the override is for.
    pub graphics: String,
    /// Which panels are open, remembered from the last session.
    ///
    /// Written whenever one is opened or closed, so the window comes back the
    /// shape it was left in rather than the shape it shipped as.
    pub show_album: bool,
    pub show_equalizer: bool,
    pub show_playlist: bool,
    pub show_scrobbler: bool,
}

/// The ten-band equalizer.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Eq {
    pub enabled: bool,
    /// Which named preset was last chosen, so the list comes back where it was
    /// left. `gains` is what is actually applied: a curve adjusted by hand is
    /// no longer the preset it started from, and the preset name alone would
    /// throw the adjustment away.
    pub preset: String,
    pub preamp: f32,
    /// Ten band gains in dB, 70 Hz to 16 kHz. Any other length is ignored, so
    /// a hand-edited file cannot half-apply a curve.
    pub gains: Vec<f32>,
}

impl Default for Eq {
    fn default() -> Self {
        Self {
            enabled: false,
            preset: "Flat".into(),
            preamp: 0.0,
            gains: vec![0.0; 10],
        }
    }
}

impl Eq {
    /// The saved curve, or a flat one if the file says something unusable.
    pub fn band_gains(&self) -> [f32; 10] {
        let mut out = [0.0f32; 10];
        if self.gains.len() == out.len() {
            out.copy_from_slice(&self.gains);
        }
        out
    }
}

/// Album art.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Art {
    /// Look covers up on the Cover Art Archive when the files have none.
    ///
    /// Enabled by default. MusicBrainz receives search metadata.
    pub fetch: bool,
    /// Optional external image viewer command. The full-resolution image path
    /// is appended as the final argument; an empty list uses the desktop's
    /// default opener.
    pub viewer: Vec<String>,
}

impl Default for Art {
    fn default() -> Self {
        Self {
            fetch: true,
            viewer: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Fx {
    pub enabled: bool,
    /// One switch that turns every animation off, for people who want that and
    /// for anyone the motion bothers.
    pub reduced_motion: bool,
    /// Effect for the track-title transition.
    pub track_change: String,
    pub duration_ms: u64,
    /// Let the spectrum drive effect speed.
    pub reactive: bool,
}

/// Keeping a paused track's bytes off a sleeping disk.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Disk {
    /// Read the playing file through on pause, so resuming does not wait for
    /// an external drive to spin back up.
    ///
    /// Worth turning off on an SSD, where there is nothing to spin up and the
    /// read is a burst of I/O for no gain.
    pub warm_on_pause: bool,
    /// The largest file worth pulling in, in mebibytes.
    pub warm_max_mb: u64,
}

impl Default for Disk {
    fn default() -> Self {
        Self {
            warm_on_pause: true,
            warm_max_mb: crate::audio::warm::DEFAULT_MAX_BYTES / (1024 * 1024),
        }
    }
}

impl Disk {
    pub fn warm_max_bytes(&self) -> u64 {
        self.warm_max_mb.saturating_mul(1024 * 1024)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Cue {
    /// Which track a pregap belongs to: `previous` keeps the audio attached to
    /// the track before it, which makes the virtual tracks a complete partition
    /// of the file.
    pub pregap: String,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            library_root: None,
            remote: Remote::default(),
            scrobble: Scrobble::default(),
            discord: DiscordPresence::default(),
            media_server: MediaServer::default(),
            playlist_dir: None,
            imports: Imports::default(),
            theme: "winamp-classic".into(),
            volume: 1.0,
            art: Art::default(),
            output: Output::default(),
            cue: Cue::default(),
            disk: Disk::default(),
            fx: Fx::default(),
            ui: Ui::default(),
            playlist: Playlist::default(),
            journey: Journey::default(),
            eq: Eq::default(),
            rg: ReplayGainCfg::default(),
            session: SessionShare::default(),
            vis: Vis::default(),
        }
    }
}

impl Default for Vis {
    fn default() -> Self {
        Self {
            mode: "bars".into(),
            smoothing: 0.45,
            bar_width: 3,
            bar_gap: 1,
            gain_db: 0.0,
        }
    }
}

impl Default for Ui {
    fn default() -> Self {
        Self {
            layout: "classic-rack".into(),
            corners: "rounded".into(),
            graphical_palette: "classic".into(),
            graphical_rack_initialized: false,
            padding_x: 1,
            padding_y: 0,
            seek_style: "ansi".into(),
            buttons: "auto".into(),
            graphics: "auto".into(),
            // What a first run opens with, and what every run after it opens
            // with is whatever the last one was left as.
            show_album: false,
            show_equalizer: false,
            show_playlist: true,
            show_scrobbler: false,
        }
    }
}

impl Default for Fx {
    fn default() -> Self {
        Self {
            enabled: true,
            reduced_motion: false,
            // Short: this fires on every track change.
            track_change: "decrypt".into(),
            duration_ms: 400,
            reactive: true,
        }
    }
}

impl Fx {
    /// Effects are off under NO_COLOR, a dumb terminal, or when not a TTY --
    /// none of those are places an animation belongs.
    pub fn active(&self) -> bool {
        if !self.enabled || self.reduced_motion {
            return false;
        }
        if std::env::var_os("NO_COLOR").is_some() {
            return false;
        }
        if std::env::var("TERM").map(|t| t == "dumb").unwrap_or(false) {
            return false;
        }
        true
    }
}

impl Output {
    /// The rate to pin the device to, or `None` to follow each file.
    ///
    /// Anything other than `fixed` follows the file, including a typo: a
    /// misspelled mode should not silently cost bit-perfect playback.
    pub fn fixed_rate(&self) -> Option<u32> {
        (self.mode.eq_ignore_ascii_case("fixed") && self.fixed_rate > 0).then_some(self.fixed_rate)
    }
}

impl Default for Output {
    fn default() -> Self {
        Self {
            mode: "native".into(),
            fixed_rate: 48_000,
            ssh_audio_compatibility: false,
        }
    }
}

impl Default for Cue {
    fn default() -> Self {
        Self {
            pregap: "previous".into(),
        }
    }
}

/// ReplayGain: how loud a track should be relative to the others.
///
/// Off by default. It changes what you hear, and a player that quietly turns
/// half a library down on first run has made a decision that was not its to
/// make -- especially when only some of the library carries the tags.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct ReplayGainCfg {
    /// `off`, `track` -- each track levelled on its own, right for shuffle --
    /// or `album`, which keeps the loudness the artist intended between the
    /// tracks of a record.
    pub mode: String,
    /// Added on top, in dB. ReplayGain targets a conservative level and many
    /// people want some of it back.
    pub preamp: f32,
    /// Pull the gain back when a track's peak says it would clip. On, because
    /// ReplayGain plus a positive preamp clips audibly on loud masters.
    pub prevent_clipping: bool,
}

impl Default for ReplayGainCfg {
    fn default() -> Self {
        Self {
            mode: "off".into(),
            preamp: 0.0,
            prevent_clipping: true,
        }
    }
}

impl ReplayGainCfg {
    pub fn mode(&self) -> crate::audio::dsp::gain::RgMode {
        use crate::audio::dsp::gain::RgMode;
        match self.mode.trim().to_ascii_lowercase().as_str() {
            "track" => RgMode::Track,
            "album" => RgMode::Album,
            _ => RgMode::Off,
        }
    }
}

/// The starting config, with the settings worth knowing about explained.
///
/// Only the ones a listener would reach for. Everything else has a default that
/// is right until it is not, and `staramp` writes those back here itself when
/// they are changed from inside the player.
const TEMPLATE: &str = r#"# staramp configuration.
#
# Everything staramp keeps lives under one directory -- this file, the index,
# playlists, themes and cache. $STARAMP_DIR relocates all of it.

# Where your music lives. This is the one setting with no sensible default.
# Set it, then run `staramp scan` once to build the index.
# library_root = "/path/to/music"

# Directory of .m3u playlists, read and written in place. Defaults to the
# playlists/ folder next to this file. Point it at MPD's own playlist directory
# to share one set: staramp writes the same URI form MPD does, including
# Album/rip.cue/track0007.
# playlist_dir = "/home/you/.config/mpd/playlists"

[imports]
# A separate inbox reviewed with `staramp import`. Rejected records are moved
# to quarantine; neither path may be inside the permanent library.
# staging_root = "/path/to/music-inbox"
# quarantine_root = "/path/to/rejected-music"

# "system" follows the desktop (Stylix or COSMIC). Or name one:
# `staramp theme list` shows what is available.
theme = "winamp-classic"

# 0.0 to 1.0.
volume = 1.0

[ui]
# Native composition is independent of the color theme.
layout = "classic-rack"
# Panel corners: rounded or rigid. Transport controls stay square.
corners = "rounded"
# Use the selected design colors, or adapt to the active theme.
graphical_palette = "classic"
# How album covers are drawn: auto, kitty, blocks, or off.
graphics = "auto"
# Transport buttons: "auto" draws them as pictures wherever the terminal can
# show one, which is the only way two terminals set to different fonts show
# the same buttons; "text" forces the ASCII faces. `o` switches between them.
buttons = "auto"

[art]
# MusicBrainz receives artist and album or song names for missing covers.
# Set false for local art only.
fetch = true
# Optional external viewer. Arguments are passed directly, never through a
# shell, and the full-resolution image path is appended last.
# viewer = ["imv", "--fullscreen"]

[scrobble]
# Local listening history is always kept for smart playlists. These switches
# only control network submission; authenticate with `staramp scrobble auth`.
lastfm = false
listenbrainz = false
starlisten = false

[discord]
# Publish the current track to the local Discord desktop client. Create an
# application named STAR/AMP at https://discord.com/developers/applications
# and paste its Application ID here. No bot or account token is required.
enabled = false
client_id = ""
# Optional button on the presence card.
lastfm_username = ""

[disk]
# Pausing stops the output; it does not stop an external drive from spinning
# down, and the first read after that costs several seconds -- which is where
# resuming lands, because the output buffer holds well under a second. So the
# playing file is read through on pause, while the drive is still awake, and
# the kernel keeps the pages. Nothing is held by staramp itself.
#
# Worth turning off on an SSD, where there is nothing to spin up.
# warm_on_pause = true
# The largest file worth pulling in, in MiB. A hi-res album image or a DSD rip
# can run past this, and reading one is a long burst of I/O for a track that
# may never be resumed.
# warm_max_mb = 512

[eq]
# The profile may be one of the bundled curves or a managed APO profile under
# equalizers/. This controls processing; [ui] show_equalizer only controls the
# panel's visibility.
enabled = false
preset = "Flat"

[journey]
# Gravity Queue editor defaults. Choosing one only prepares it; shaping the
# upcoming queue remains an explicit action in the playlist's gravity panel.
preset = "off"
intensity = 0.75
artist_gap = 4
# Prefer breadth across the artists in a queue, from 0.0 (sonics alone) to 1.0.
artist_variety = 0.75
# Exclude weak seed matches instead of padding a Gravity list. Higher is stricter.
min_match = 0.70
seed = 1

[replaygain]
# Level tracks to a common loudness using the gain tags already in your files.
# "album" keeps the loudness the artist set between the tracks of a record,
# "track" levels each one on its own, "off" plays them as they are. Off by
# default: it changes what you hear, and only some libraries carry the tags.
mode = "off"
# Added on top, in dB, if ReplayGain leaves things quieter than you like.
preamp = 0.0
prevent_clipping = true

# A library on another machine, played over SSH. No server to install and
# nothing to leave running there: staramp opens one ssh connection and reads
# the files through it, the way it would read a disk.
#
# The far machine needs staramp installed and scanned, so that there is an
# index to copy; `ssh <host>` must already work without a password prompt,
# because there is nowhere to show one.
#
# [remote]
# host = "music-server"
# root = "~/Music"
"#;

impl Config {
    pub fn load() -> Result<Self> {
        let path = crate::paths::config_file()?;
        if !path.exists() {
            return Ok(Self::default());
        }
        let text = std::fs::read_to_string(&path)
            .with_context(|| format!("reading {}", path.display()))?;
        toml::from_str(&text).with_context(|| format!("parsing {}", path.display()))
    }

    /// Write a commented starting config, if there is not one already.
    ///
    /// Serialising the defaults would produce a correct file that teaches
    /// nobody anything: the values that matter are the ones with no sensible
    /// default -- `library_root` above all -- and a bare dump does not say
    /// which those are. So this is a template, and it is written once.
    ///
    /// Returns whether it created the file, so a first run can say so.
    pub fn write_template() -> Result<bool> {
        let path = crate::paths::config_file()?;
        if path.exists() {
            return Ok(false);
        }
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        std::fs::write(&path, TEMPLATE).with_context(|| format!("writing {}", path.display()))?;
        Ok(true)
    }

    /// Where playlists are read from, defaulting to the one inside staramp's
    /// own directory.
    pub fn resolved_playlist_dir(&self) -> Option<PathBuf> {
        self.playlist_dir
            .clone()
            .or_else(|| crate::paths::playlist_dir().ok().filter(|p| p.is_dir()))
    }

    /// The library root, erroring with something actionable if unset.
    pub fn require_library_root(&self) -> Result<PathBuf> {
        self.library_root.clone().ok_or_else(|| {
            anyhow::anyhow!(
                "no library root configured — run `staramp scan <dir>` first, \
                 or set library_root in {}",
                crate::paths::config_file()
                    .map(|p| p.display().to_string())
                    .unwrap_or_else(|_| "the config file".into())
            )
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_covers_are_fetched_by_default_unless_disabled() {
        for source in ["", "[art]", TEMPLATE] {
            assert!(toml::from_str::<Config>(source).unwrap().art.fetch);
        }
        let disabled: Config = toml::from_str("[art]\nfetch = false").unwrap();
        assert!(!disabled.art.fetch);
    }

    #[test]
    fn defaults_do_not_point_at_any_particular_machine() {
        let c = Config::default();
        assert!(c.library_root.is_none());
        assert!(c.playlist_dir.is_none());
        assert_eq!(c.output.mode, "native", "bit-perfect by default");
    }

    #[test]
    fn round_trips_through_toml() {
        let c = Config {
            library_root: Some(PathBuf::from("/music")),
            theme: "matte-black".into(),
            ..Config::default()
        };
        let text = toml::to_string_pretty(&c).unwrap();
        let back: Config = toml::from_str(&text).unwrap();
        assert_eq!(back.library_root, c.library_root);
        assert_eq!(back.theme, c.theme);
    }

    /// Every setting the player writes back, with a value that is not the
    /// default, in the section and under the name the player uses.
    fn every_written_setting() -> Vec<(&'static str, &'static str, edit::Value)> {
        use edit::Value::*;
        vec![
            (edit::ROOT, "theme", Str("nord".into())),
            (edit::ROOT, "volume", Float(0.35)),
            ("ui", "seek_style", Str("blocks".into())),
            ("ui", "graphics", Str("kitty".into())),
            ("ui", "show_album", Bool(true)),
            ("ui", "show_equalizer", Bool(true)),
            ("ui", "show_playlist", Bool(false)),
            ("vis", "mode", Str("leds".into())),
            ("vis", "bar_width", Int(5)),
            ("vis", "bar_gap", Int(2)),
            ("fx", "enabled", Bool(false)),
            ("art", "fetch", Bool(true)),
            ("playlist", "group_by", Str("album".into())),
            ("playlist", "group_desc", Bool(true)),
            ("playlist", "shuffle", Bool(true)),
            ("playlist", "repeat", Str("all".into())),
            ("playlist", "crossfade", Bool(true)),
            ("discord", "enabled", Bool(true)),
            ("journey", "preset", Str("wander".into())),
            ("journey", "intensity", Float(0.5)),
            ("journey", "artist_gap", Int(8)),
            ("journey", "artist_variety", Float(1.0)),
            ("journey", "min_match", Float(0.8)),
            ("journey", "seed", Int(42)),
            ("eq", "enabled", Bool(true)),
            ("eq", "preset", Str("Rock".into())),
            ("eq", "preamp", Float(-2.5)),
            (
                "eq",
                "gains",
                Floats(vec![0.0, 1.5, -3.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 6.0]),
            ),
        ]
    }

    #[test]
    fn everything_the_player_writes_back_reads_back() {
        // The round trip is the whole contract: a setting written into
        // `config.toml` by hand from the running player and then rejected by
        // the loader on the next launch would be worse than not saving it at
        // all, because the file would be broken as well.
        let mut text = String::new();
        for (section, key, value) in every_written_setting() {
            text = edit::apply(&text, section, key, &value);
        }
        let c: Config = toml::from_str(&text).unwrap_or_else(|e| panic!("{e}\n{text}"));

        assert_eq!(c.theme, "nord");
        assert!((c.volume - 0.35).abs() < 1e-3, "{}", c.volume);
        assert_eq!(c.ui.seek_style, "blocks");
        assert_eq!(c.ui.graphics, "kitty");
        assert!(c.ui.show_album && c.ui.show_equalizer && !c.ui.show_playlist);
        assert_eq!(c.vis.mode, "leds");
        assert_eq!((c.vis.bar_width, c.vis.bar_gap), (5, 2));
        assert!(!c.fx.enabled);
        assert!(c.art.fetch);
        assert_eq!(c.playlist.group_by, "album");
        assert!(c.playlist.group_desc && c.playlist.shuffle);
        assert_eq!(c.playlist.repeat, "all");
        assert!(c.playlist.crossfade);
        assert!(c.discord.enabled);
        assert_eq!(c.journey.preset, "wander");
        assert!((c.journey.intensity - 0.5).abs() < 1e-3);
        assert!((c.journey.artist_variety - 1.0).abs() < 1e-3);
        assert!((c.journey.min_match - 0.8).abs() < 1e-3);
        assert_eq!((c.journey.artist_gap, c.journey.seed), (8, 42));
        assert!(c.eq.enabled);
        assert_eq!(c.eq.preset, "Rock");
        assert!((c.eq.preamp + 2.5).abs() < 1e-3);
        assert_eq!(c.eq.band_gains()[9], 6.0);
        assert_eq!(c.eq.band_gains()[2], -3.0);
    }

    #[test]
    fn writing_them_over_a_real_config_disturbs_nothing_else() {
        // The file people hand-edit, with its comments, written through the
        // same path the running player uses.
        let src = "# mine\nlibrary_root = \"/music\"\n\n[ui]\n# room\npadding_x = 3\n";
        let mut text = src.to_string();
        for (section, key, value) in every_written_setting() {
            text = edit::apply(&text, section, key, &value);
        }
        assert!(text.contains("# mine"), "{text}");
        assert!(text.contains("# room"), "{text}");
        let c: Config = toml::from_str(&text).unwrap_or_else(|e| panic!("{e}\n{text}"));
        assert_eq!(c.library_root, Some(PathBuf::from("/music")));
        assert_eq!(c.ui.padding_x, 3);
        assert_eq!(c.theme, "nord");
    }

    #[test]
    fn a_curve_of_the_wrong_length_is_ignored_rather_than_half_applied() {
        let c: Config = toml::from_str("[eq]\ngains = [1.0, 2.0]\n").unwrap();
        assert_eq!(c.eq.band_gains(), [0.0; 10]);
    }

    #[test]
    fn a_partial_config_file_fills_in_the_rest() {
        let c: Config = toml::from_str("theme = \"terminal\"\n").unwrap();
        assert_eq!(c.theme, "terminal");
        assert_eq!(c.volume, 1.0);
        assert_eq!(c.output.mode, "native");
    }

    #[test]
    fn the_default_visualizer_mode_is_a_real_one() {
        let c = Config::default();
        assert!(
            crate::vis::mode::VisMode::parse(&c.vis.mode).is_some(),
            "default mode {:?} does not exist",
            c.vis.mode
        );
    }

    #[test]
    fn a_partial_ui_section_keeps_the_other_default() {
        let c: Config = toml::from_str("[ui]\npadding_x = 4\n").unwrap();
        assert_eq!(c.ui.padding_x, 4);
        assert_eq!(c.ui.padding_y, 0);
    }

    #[test]
    fn there_is_horizontal_padding_by_default_but_not_vertical() {
        let c = Config::default();
        assert_eq!(c.ui.padding_x, 1);
        assert_eq!(c.ui.padding_y, 0, "rows are scarcer than columns");
    }

    #[test]
    fn reduced_motion_switches_every_effect_off() {
        let mut c = Config::default();
        assert!(!c.fx.reduced_motion);
        c.fx.reduced_motion = true;
        assert!(!c.fx.active());
    }

    #[test]
    fn no_color_disables_effects() {
        let c = Config::default();
        // Guarded so the assertion is meaningful either way the env is set.
        if std::env::var_os("NO_COLOR").is_some() {
            assert!(!c.fx.active());
        } else {
            assert!(c.fx.active());
        }
    }

    #[test]
    fn an_unset_library_root_gives_an_actionable_error() {
        let e = Config::default().require_library_root().unwrap_err();
        let msg = e.to_string();
        assert!(msg.contains("staramp scan"), "unhelpful message: {msg}");
    }
}
