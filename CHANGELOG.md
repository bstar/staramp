# Changelog

The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project uses [semantic versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

### Changed

- The graphical window keeps a little padding between its panels and the
  window's edges.
- The GPU/CPU renderer badge sits at the end of the footer instead of over
  the last status toggle.

### Fixed

- Opening STAR/AMP while it is already open in another window, locally or
  over SSH, opens a mirror of the running player instead of failing. Every
  window shows and controls the same playback, which stays on the machine
  running the player. A mirror closes with its window.
- A mirror opened over SSH no longer takes the host's audio into its own
  window, or pauses the player when it closes.
- An SSH shell without the STAR/CORE Kitty bridge can open STAR/AMP. It
  attaches to the player on the host rather than refusing for want of a local
  audio bridge.
- The visualizer no longer stops when the pointer leaves the Kitty window.

## [0.2.0] - 2026-12-04

### Added

- Apple Music, through [STAR/TUNES](https://github.com/bstar/startunes). `M`
  switches the window between the local collection and Apple Music: the
  playlist becomes a catalog and library browser (search, For You, charts,
  artists, albums) and the transport drives Music.app on a Mac over SSH, at up
  to 24/192 Hi-Res Lossless. `O` routes it through this player over AirPlay,
  for the EQ and visualizer. Switching source pauses the player being left;
  it never stops or forgets it.

### Changed

- STAR/CORE 0.25.4.
- The README shows the graphical player and points Arch and Omarchy users at
  the [star] repository and the widget.

### Security

- STAR/TUNES 0.1.1 signs the Apple Music developer token with p256 0.14 on
  crypto-bigint 0.7.11, for RUSTSEC-2026-0387. pin-project-lite 0.2.17 was
  yanked and is now 0.2.19.

## [0.1.2] - 2026-11-24

### Framework

- KIT owns generic media controls; the legacy render-only protocol delegates to it.
- Native artwork and its compact chassis fallback use physical text sizing to avoid label inflation at terminal font zoom; short displays reserve space between the clock and status label.

- Shared KIT cell-pane allocation, responsive hiding and focus restoration without changing playback or panel preferences.

### Fixed

- Graphical startup no longer interprets Kitty's OSC 72 capability reply as
  keystrokes, which could quit the player immediately after its first frame.
  Frontend backend selection and startup errors are now recorded in the log.

- Interactive player and local import launches prefer graphics, with automatic
  cell fallback on unsupported terminals and `--cells` for an explicit choice.

- Standard graphical builds include the optional GPU renderer, so a shell with
  `STAR_GRAPHICS_RENDERER=gpu` can start the player and import reviewer.
  Frontends prefer GPU, recover through CPU on errors, and display the active
  GPU/CPU renderer in a small corner indicator. Nix/local launchers provide GPU loader libraries
  alongside the existing audio plugin environment.

- Update Rustls, certificate verification/roots and Tokio to patched releases
  required by the dependency advisory gate.

- Legacy SSH embedding replaces the source speaker mask when converting mono to stereo. Contradictory layouts now return an error before FFmpeg plane allocation, preventing a stuck loading state after a player-thread panic.

- **Importing an album from the staging inbox failed on its first step**, and
  left an empty artist folder in the library. The security hardening made the
  copy refuse a destination that already exists, which is right for every
  directory inside an album and wrong for the one above it, created a moment
  earlier on purpose. No test copied a whole directory, which is how it got
  through. A failed import now also takes back an artist folder it created.

### Added

- **An Arch package with every release.** `staramp-<version>-1-x86_64.pkg.tar.zst`
  installs with `pacman -U`, and the release also carries the `PKGBUILD` and
  source tarball it was built from. CI builds it in a clean Arch container,
  installs it in a fresh one, decodes a test file and removes it again.
- **The Omarchy widget explains a missing player.** When `staramp` isn't on
  `PATH` the popup says so and links to the install guide; when it isn't
  running it says that instead. The widget never installs anything.
- **The widget and player check a protocol number, not the release version.**
  `ctl status` and `scrobble snapshot` now include `"protocol": 1`. The plugin
  updates by git and the player by its package manager, so either can arrive
  first; a mismatch tells you which one to update. `omarchy plugin remove` is
  now documented.

- Standalone SSH audio in terminal and Classic presentations with `--ssh`.
  Playback stays on the server and bounded PCM streams to the local device;
  disconnect pauses the shared player, and reattaching preserves its session.
  Source precision, rate and speaker layout are preserved by default, with
  explicit compatibility conversion for devices that require it.

- **`L` puts the whole library back in the playlist.** After a playlist, a
  timeline or an artist list, the only way back to everything was to quit and
  start again. `L` rebuilds the library queue from the index, in the same
  album order the player opens on, and puts it into the session, so a window
  following the session gets it too.
- **A paused track's file is read into the page cache**, so resuming does not
  wait for an external drive to spin back up. Pausing stops the output; it
  does not stop the disk parking itself, and the output buffer holds well
  under a second, so the decode thread reaches a sleeping platter almost
  immediately on resume. The read happens at the pause, while the drive is
  still awake from having been read seconds ago, and nothing is held by
  staramp: the kernel keeps the pages and can drop them under memory
  pressure, where the worst case is the delay that happened before.
  `[disk] warm_on_pause` turns it off, which is worth doing on an SSD, and
  `warm_max_mb` caps it at 512 MiB so a hi-res album image is covered but a
  track nobody resumes is not a long burst of I/O.

### Changed

- Decoder, DSP and playback buffers use float64. Transparent SSH blocks retain
  their original integer/float representation; processed audio carries float64
  samples, with TPDF dither when quantizing to integer device output.

- **The shared foundation now lives in its own crate, STAR/KIT**, and STAR/AMP
  depends on a tag of it rather than carrying it. The theme engine, the
  directory rule, file logging, terminal graphics, the panel chrome, the key
  table and help overlay, the atomic and mode-0600 file writes, marquee and
  truncation, and the HTTP defaults all moved across; what is left here is the
  music player. None of it is visible from the outside: the sixteen built-in
  themes resolve to the same colours role by role, pinned by a golden test at
  both ends, and the help overlay is drawn character for character as it was.
  The reason for the move is STAR/CORD, a terminal Discord client built on the
  same foundation -- two applications sharing one copy rather than two copies
  drifting apart. STAR/KIT also re-exports ratatui, crossterm, ratatui-image
  and image, so there is exactly one copy of each in the build and a widget
  written in one repository fits a signature declared in the other.

## [0.1.1] - 2026-09-12

### Fixed

- A colour in a theme file or in a downloaded skin's `PLEDIT.TXT` could crash
  the player. The length check counted bytes and the slices indexed them, so
  six bytes of multi-byte characters looked like `#RRGGBB` and then split a
  character in half. Found by the new property tests on their first run.
- The next-track button drew at half its width, with the lit pause icon left
  over from an earlier frame showing in the half it did not cover. A picture
  is transmitted as pixels and placed over a number of cells, and the cache
  kept only the first of those two facts, so a button spanning four cells
  could be served a picture built to cover two.
- A read-ahead test counted the reads the server had got round to serving
  rather than the reads the client issued. The two differ by whatever is in
  flight, which made it fail at random.

### Security

A review of everything staramp parses, launches and downloads, written up in
[docs/security-review.md](docs/security-review.md). What changed:

- **The control socket asks who connected.** On Linux it is bound in the
  abstract namespace, which has no permission bits, so any local user could
  connect, drive playback and read the queue with its file paths. The peer's
  uid is now checked. On macOS the socket and its directory are private, and
  staramp's own directories are 0700 rather than whatever the umask gave --
  the index lists every path in the library and the activity database is a
  complete listening history.
- **An Equalizer APO preset cannot reach the output device with an absurd
  gain.** `Preamp: 400 dB` was a legal line that compiled to a
  hundred-billion-fold multiplier. Gains, widths and frequencies are bounded,
  coefficients are checked to be finite, and a soft limiter runs where the
  signal could have been pushed past full scale -- never on a transparent
  chain at unity, so bit-perfect playback is unchanged.
- **`Include` stays beside its preset**, is measured before it is read, and
  parses each file once. A skin archive's entries are size-bounded, and every
  image is decoded with explicit dimension limits.
- **A library URI cannot leave the library.** A playlist line or an index row
  naming `/etc/shadow` or `../../..` is refused where the bytes would be read,
  rather than opened. Such a line is still preserved on save.
- **A downloaded index is treated as untrusted:** opened with SQLite's
  defensive settings, its schema version checked, and its download bounded by
  the size the far end advertised.
- **Catalog links are checked properly.** The Metal Archives host test ended
  the authority at the first `/`, so a URL from a MusicBrainz relationship
  could send a click somewhere else entirely.
- **The command line no longer prints unfiltered tag text**, `staramp query`
  no longer panics on a non-ASCII error, and the query parser has a depth
  limit. Integer overflow panics in release rather than wrapping.
- **The build is pinned.** The AppImage runtime came from a rolling tag with
  no checksum, and it is the first code that runs when an AppImage is opened.
  Every CI action is pinned to a commit.
- **Fifteen property tests** generate malformed input for the cue, playlist,
  ID3, skin, preset, query, config and SFTP parsers.

## [0.1.0] - 2026-09-11

First release.

### Playback

- Playback of FLAC, MP3, Vorbis, AAC and ALAC through symphonia, and of
  Monkey's Audio, WavPack, Musepack, DSD, Opus and WMA through libavcodec
  linked in-process. Bit-perfect output at the file's own sample rate, on ALSA
  on Linux and CoreAudio on macOS.
- Where the device cannot follow the file (a fixed-rate device, or a device
  with more channels than the file) the conversion happens on the way into the
  output ring and the player reports it, so nothing plays at the wrong speed
  and mono is copied across the device's channels at unity gain.
  `[output] mode = "fixed"` pins one rate.
- CUE sheets as first-class virtual tracks, including MPD's
  `Album/rip.cue/track0007` URI form, played as one linear read of one file.
  Cue tracks are opened from the index rather than by re-reading their sheet.
- Gapless album playback: while album sorting is active, the next track of the
  same release is opened and decoded ahead, and joins the output ring without
  reopening the device.
- Crossfade between tracks, five seconds, toggled with `F` or from the footer
  and saved as `[playlist] crossfade`.
- ReplayGain from tags, applied at track boundaries. Off by default.
- A parametric equalizer: an ordered, per-channel filter chain with exact
  value editing, bypass, duplicate and reorder controls, and a drawn response
  curve. Imports and exports EQ-focused Equalizer APO profiles (`Preamp`,
  standard filters, IIR, GraphicEQ, Channel and Include), keeps managed
  profiles under `equalizers/`, recompiles against the real device rate, and
  processes in f64.

### Library

- A SQLite library index with resumable scans, change detection and a file
  watcher that survives the disk being unplugged.
- A library browser, playlist filtering with `/`, and bulk playlist editing by
  tagging rows.
- A smart-playlist query language with a SQL compiler, including listening
  history fields and, where a track has been analyzed, sonic fields such as
  `energy`, `tempo`, `brightness`, `dynamics` and `distortion`.
- Album art from tags, the folder, `Covers/`, and optionally the Cover Art
  Archive; a chooser over every candidate; a click on the cover opens the
  original in the desktop viewer; album and artist names link to MusicBrainz
  or Metal Archives entries.
- Remote libraries over SSH. `staramp remote <host>` plays a library that
  lives on another machine. Nothing is installed or left running there: one
  supervised `ssh` connection is opened and the files are read through its
  `sftp` subsystem, using the user's own `~/.ssh/config`, keys and agent. The
  index is copied once and queried locally; the audio is streamed on demand
  behind a read-ahead window, and both decode backends stream so WavPack, APE,
  Musepack and DSD are not second-class.
- Staging imports. `staramp import` reviews an inbox of albums in the ordinary
  player, and imports or quarantines whole albums. An import preserves the
  album folder, copies through a verified temporary directory, installs
  atomically, and removes the staging copy only after the permanent index has
  seen the album. Tags are never rewritten.
- Library timelines: a playlist of the whole library in filesystem, first
  indexed, or tagged-year order, with every album intact.

### Listening

- Permanent local listening history, in its own `activity.sqlite`, separate
  from the rebuildable index, so plays, skips and queued scrobbles survive a
  rescan or a replaced remote index. Only the window that owns playback records
  a listen.
- Optional, independent Last.fm and ListenBrainz scrobbling with now-playing
  and durable retries. Credentials live in a mode-0600 `credentials.toml`.
- Optional Discord Rich Presence through the local desktop client's IPC
  socket. No bot, no token, artwork resolved through MusicBrainz and the Cover
  Art Archive, never dependent on Last.fm.
- Gravity Queue (experimental): journeys drawn from the whole indexed library
  and seeded from a track, shaped by a local, deterministic spectral analysis
  that `staramp analyze` fills. Reshapes only the unplayed part of the queue,
  and only when asked.

### Interface

- A docked Winamp-style TUI: player, album, equalizer, activity and playlist
  panels, each with its own keyboard once focused; sixteen built-in themes,
  Winamp `.wsz` skin import, Stylix and COSMIC system theme following, and
  full mouse support.
- Transport buttons rasterised at the terminal's cell size over the kitty,
  sixel or iTerm2 graphics protocol, with an ASCII fallback and a toggle.
- A seven-mode audio visualizer of staramp's own, with audio-reactive text
  effects that can be switched off.
- One session across several terminals, with any window able to take it over,
  and a resume offer on the next start.
- MPRIS on Linux, a control socket, and `staramp ctl`.

### Platforms and packaging

- Linux on x86_64 and aarch64, and macOS on Apple Silicon. On macOS output
  goes through CoreAudio, MPRIS is compiled out, and the multi-window leader
  election uses a `flock` rather than an abstract socket.
- A Nix flake with a home-manager module, a `.deb` per Debian generation, a
  PKGBUILD, an AppImage carrying its own ffmpeg, and a portable tarball built
  against glibc 2.31.

[Unreleased]: https://github.com/bstar/staramp/compare/v0.2.0...HEAD
[0.2.0]: https://github.com/bstar/staramp/compare/v0.1.2...v0.2.0
[0.1.2]: https://github.com/bstar/staramp/compare/v0.1.1...v0.1.2
[0.1.1]: https://github.com/bstar/staramp/releases/tag/v0.1.1
[0.1.0]: https://github.com/bstar/staramp/releases/tag/v0.1.0
