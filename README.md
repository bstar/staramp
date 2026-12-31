# STAR/AMP

[![ci](https://github.com/bstar/staramp/actions/workflows/ci.yml/badge.svg?branch=main)](https://github.com/bstar/staramp/actions/workflows/ci.yml)
[![nix](https://github.com/bstar/staramp/actions/workflows/nix.yml/badge.svg?branch=main)](https://github.com/bstar/staramp/actions/workflows/nix.yml)
[![license](https://img.shields.io/badge/license-MIT-blue.svg)](LICENSE)

A terminal player for a more civilized age.

No subscription. No radio stations. No account required. Winamp inspired. It plays
the files on your disk, and it plays _all_ of them.

<a href="docs/screenshot.gif"><img src="docs/screenshot.gif" width="450" alt="STAR/AMP in graphical mode with the Kanagawa theme, playing Van Halen's Jump with the analyzer moving, a custom parametric EQ, the 1984 album art and a Van Halen playlist"></a>

## Get it

On Arch Linux and Omarchy, add the signed [star] package repository once, and
STAR/AMP then updates with `pacman -Syu` and `omarchy update`. Its
[setup page](https://github.com/bstar/star-packages) has the steps. After that:

```sh
sudo pacman -S staramp
```

Linux releases also come as an AppImage and through Nix. Apple Silicon macOS
builds are on the [releases page](https://github.com/bstar/staramp/releases/latest).

```sh
nix run github:bstar/staramp        # Nix, on Linux or Apple Silicon macOS
```

[Installing](docs/installing.md) covers every route, including building from
source on Linux and macOS.

### Omarchy bar widget

The optional STAR/AMP widget adds a now-playing popup with playback controls
to the Omarchy bar. It needs STAR/AMP installed, as above, and installs nothing
itself.

```sh
omarchy plugin add https://github.com/bstar/staramp.git --enable   # install
omarchy plugin update bstar.staramp                                # update
omarchy plugin remove bstar.staramp                                # remove
```

Removing the widget leaves STAR/AMP, its library and its settings untouched.
[The widget guide](docs/omarchy.md) explains what it shows and how it copes
with a player of a different version.

## Play something

```sh
staramp scan ~/Music     # index it, once
staramp                  # play
```

`scan` remembers the directory, so you pass it once. On a fresh interactive
launch, `staramp` can ask for the music folder and scan it for you. Without a
terminal it prints the scan command and exits cleanly. To try a single folder
or a playlist with no index at all:

```sh
staramp ui "/path/to/an/album"
staramp ui some-playlist.m3u
```

Inside the player, `?` or F1 opens the searchable command guide, `space` plays and pauses, `alt+p` opens the
playlist, `i` the album window, `l` the library browser, and `q` quits. The
mouse works everywhere the keyboard does.
The transport has one Play/Pause button: it shows Pause during playback and
Play when paused or stopped, in both graphical and terminal presentations.

## Native Classic rack (experimental)

Run `staramp` for the native Rust Classic rack when supported by the terminal;
it falls back to cells otherwise. `staramp --cells` explicitly selects cells.
`staramp graphical` remains available as an alias. Interactive import review
also prefers graphics. Press **F2** in the local player to open a separate
review window. Native Staramp opens STAR/FOLD directly and runs review
without a terminal. Terminal players use xdg-terminal-exec or Kitty. Choose
the staging folder in STAR/FOLD. Escape cancels. The desktop action **Import albums with STAR/FOLD**
and `staramp import --pick` open the same picker.

`staramp import ~/Downloads/ALBUMS` skips the picker. Interactive
`staramp import` uses the configured staging root if present, otherwise
opens STAR/FOLD. One reviewer at a time can use the staging index alongside
ordinary players. Auditions have their own queue and leave playback controls,
listening history and the saved player session alone.
F9 switches graphical/cell presentation without replacing the player session.
All sixteen themes are available with Alt+T. Selecting `system` follows the
desktop palette while the player runs, checking once per second. Missing or
incomplete palettes retain the last working colors. Named themes stay fixed.
Panel corners are configurable;
transport buttons stay square. See [graphical mode](docs/graphical/README.md)
for configuration, EQ imports, SSH behavior, and verification limits.

Standard builds include both CPU and GPU rendering. Graphical frontends prefer
the GPU and fall back to CPU if setup or rendering fails, including when
`STAR_GRAPHICS_RENDERER=gpu` is inherited from the shell. A small GPU/CPU badge
in the lower right shows the active renderer. `STAR_GRAPHICS_RENDERER=cpu`
explicitly disables acceleration. For a smaller CPU-only build,
use `--no-default-features --features terminal-graphics`. Local Nix builds can
provide GPU loader libraries to `scripts/run-local.sh` with
`nix build .#graphics-runtime --out-link target/graphics-runtime`.

## What it does

- **Plays everything.** FLAC, MP3, Vorbis, AAC and ALAC natively; Monkey's
  Audio, WavPack, Musepack, DSD, Opus and WMA through libavcodec linked in
  process. Bit-perfect at the file's own sample rate.
- **Understands rips.** CUE sheets are first-class tracks. Albums play gapless,
  and crossfade is a keypress away.
- **Scales.** A SQLite index that handles a terabyte-sized library: 34,000
  files scan in under eight minutes cold and about a second after that.
- **Looks the part.** Docked Winamp-style panels, sixteen themes, classic
  `.wsz` skin import, a seven-mode visualizer, and album art drawn as real
  pixels where the terminal can.
- **Remembers what you listened to.** Permanent local listening history, with
  optional Last.fm and ListenBrainz scrobbling and Discord presence.
- **Shapes the sound.** A parametric equalizer that imports and exports
  Equalizer APO profiles. ReplayGain from tags.
- **Finds music.** A smart-playlist query language, library timelines, and an
  experimental Gravity Queue that builds a journey out from any track.
- **Reaches other machines.** Plays a library over a single SSH connection
  with nothing installed on the far side, and reviews a staging inbox before
  new music joins the permanent library.
- **Shares one session.** Every open terminal is the same player. MPRIS and a
  control socket for keybinds and status bars.

Linux on x86_64 and aarch64, and macOS on Apple Silicon.

## Read more

The [documentation](docs/README.md) has a page for each of those. The ones most
people want first:

- [Keys and mouse](docs/keys-and-mouse.md)
- [Configuration](docs/configuration.md)
- [Album art](docs/album-art.md)
- [Listening history, scrobbling and Discord](docs/listening.md)
- [A library on another machine](docs/remote.md)
- [Manage Media Server in Settings or serve the library headlessly over HTTPS](docs/media-api.md)
- [Embedding the player](docs/embed.md)
- [If something is wrong](docs/troubleshooting.md)

[CONTRIBUTING.md](CONTRIBUTING.md) is for building and changing it,
[CHANGELOG.md](CHANGELOG.md) for what each release holds, and
[SECURITY.md](SECURITY.md) for reporting a vulnerability.

## Credits

staramp links [FFmpeg](https://ffmpeg.org) for the formats symphonia does not
decode; it is linked dynamically, and the AppImage carries Debian's
build beside the binary. See [NOTICE](NOTICE). The visualizer, the text
effects and the equalizer are staramp's own. Colour schemes come from
Catppuccin, Dracula, Nord, Rosé Pine, Tokyo Night and others, each MIT.

Not affiliated with, or endorsed by, Winamp or its rights holders. It is a
tribute to a program a lot of us grew up with.

## License

MIT. See [LICENSE](LICENSE).
