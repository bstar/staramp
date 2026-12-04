# Working notes

Context that is not derivable from the code or the history, kept here rather
than in any one machine's notes because this is developed on both Linux and
macOS, with more than one assistant, and the repository is the only thing all
of them see.

This file is the only assistant-facing notes file in the repository. Do not
add a tool-specific notes file or directory beside it; every assistant reads
`AGENTS.md`.

## Commits

Commit each change on `main` once it builds and its tests pass, and push it.
One commit is one logical change: a feature, a fix, a refactor, a docs update,
a dependency bump. Work that spans several of these is several commits, staged
by path and made as each part is done, not at the end of a session. Do not leave
tested work uncommitted or unpushed between sessions, and never make empty or
filler commits. Work that does not build or pass its tests stays uncommitted.

## One branch, one history

Everything lives on `main`, which builds on `x86_64-linux`, `aarch64-linux`
and `aarch64-darwin`. The SSH remote-library feature, the macOS port, the
darwin output fixes, Gravity Queue, staging imports and the rest were
developed on feature branches and folded in for the 0.1.0 release on
2026-09-11, when the history was flattened to a single commit. The
pre-flatten commits exist only on local `backup/*` branches on the machine
that did it; nothing on GitHub refers to them. Start new work from `main`.

## STAR/CORE

Everything that is not about playing music lives in a separate crate,
[starcore](https://github.com/bstar/starcore), checked out beside this one: the
theme engine and the sixteen theme files, the directory rule, file logging,
terminal graphics and the picture cache, the panel frame and the settings
list, the key table and the help overlay, atomic and mode-0600 file writes,
marquee and truncation, the HTTP agent defaults, and the layout engine and
text field written there for STAR/CORD. It also re-exports `ratatui`,
`crossterm`, `ratatui_image` and `image`, which is why none of those are
dependencies here any more and why every import spells them
`starcore::ratatui::` and so on. There is one copy of each in the build, and a
widget written in one repository fits a signature declared in the other.

CORE is becoming a public framework with AMP, FOLD, CORD and WIRE as reference
consumers. Read all four before changing shared signatures. AMP's cell layout
uses `starcore::panes`; automatic viewport hiding never changes panel preferences,
services or playback. Shared focus skips hidden cell panes and restores the last
requested pane when space returns. Native rack presentation clears cell geometry
before handling its own surface layout and input.

Releases pin a CORE git tag; development main may pin an immutable candidate
revision. Local changes remain invisible until the pin moves. To try one
before publishing it:

```toml
# .cargo/config.toml -- untracked, and in .gitignore
[patch."https://github.com/bstar/starcore"]
starcore = { path = "../starcore" }
```

Delete it once the published revision exists and this repository has moved to
it. Moving to a new CORE pin is its own commit, "Take starcore 0.Y", carrying nothing but the
`Cargo.toml` bump and the `Cargo.lock` change, so that what came with the new
version is one diff to read rather than a line buried in a feature.

`Graphics::probe` must run **before** `term::init` enables raw mode: it writes
capability queries to the terminal and reads the replies off stdin, and after
raw mode it reads the user's keystrokes instead. starcore debug-asserts the
ordering across the crate boundary; a release build degrades to
`Graphics::disabled()` rather than corrupting the session.

## Two-machine SSH testing

After publishing player or shared CORE changes, update and build the Linux music
server as well as the Mac frontend. This is part of the requested testing workflow;
the user does not need to run remote builds manually. Use:

```sh
python3 scripts/build-ssh-host.py bstar@192.168.86.57 \
  --repo /home/bstar/projects/star/staramp
```

If direct authentication is unavailable, pass `--control-path` for a currently
live authenticated SSH master; discover the current socket rather than saving
its temporary path. The script requires a clean remote `main`, fetches through
GitHub, verifies its revision matches local HEAD, builds through Nix with the
published lockfile, cleans compiler intermediates while retaining the binary,
and restarts the host player. Preserve any remote edits before updating; do not
reset them. Restarting the host player after a successful build is explicitly
authorized as part of this process. The helper saves a recovery snapshot, replaces the old
playback owner and graphical servers, and verifies the new executable is running.
Also verify the Mac frontend process uses the current executable after every
rebuild. A host restart and SSH reattachment leave the old Mac process running;
that old process cannot negotiate newly added cache or audio capabilities. On
macOS, compare the executable inode from `lsof -p PID -a -d txt -Fni` with
`stat -f %i target/release/staramp`; the displayed path alone is insufficient.
The remote build script fails its final check if a stale local player remains.
Restart that frontend and verify the inode before reporting testing is ready.
The Mac frontend must reattach after the host session restarts. Use `--no-restart`
only when a build without interruption is specifically requested.

## Building on Linux

Use the Nix flake for all builds and checks. Do not assume `cargo` or the
system audio dependencies are available in the ambient shell.

```sh
nix develop -c cargo build --release
```

Standard builds include CORE's optional GPU renderer. Terminal frontends prefer
hardware and recover through CPU on initialization/frame errors, including
with `STAR_GRAPHICS_RENDERER=gpu`; explicit `cpu` skips GPU setup. The frontend's
small GPU/CPU badge reports actual frame rendering. CPU-only builds use
`--no-default-features --features terminal-graphics`. The local launcher retains
ALSA plugins and adds `target/graphics-runtime/lib` when present; build that link
with `nix build .#graphics-runtime --out-link target/graphics-runtime`.
Graphical launches initialize file logging before the early frontend dispatch,
so backend selection/fallback and connection errors reach `cache/staramp.log`.
Interactive launches (including local import review) prefer graphics, with
capability-based cell fallback and an explicit `--cells` override. Stock
crossterm does not parse OSC 72: use the ordinary CORE preference entry point,
which leaves extension negotiation disabled. Its `t=q` reply previously quit
AMP after its first Kitty frame. The PTY responder models that reply; real
private Kitty import startup must remain open until an explicit quit.

Run other Cargo commands through the flake in the same way, for example
`nix develop -c cargo test --all`.

Crossterm 0.29.0 is patched to upstream revision `d4e9929` in the root
`Cargo.toml`: its released mouse parser underflows on zero coordinates. Keep
the registry patch so CORE and Ratatui share one copy. Remove it when a compatible
crates.io release contains the fix. `scripts/test-graphical-mouse.py` exercises
zero-coordinate reports and the main close X through an isolated real frontend
PTY; it must not use the user's configuration or playback session.

## Listening history is user data

`activity.sqlite` is deliberately separate from `index.sqlite`. The index is
rebuildable and a remote index is replaced when it is downloaded; plays,
skips, and queued scrobbles must survive both. Library connections attach the
activity database so smart-playlist fields can join `activity.track_stat`.

Only the window that owns playback records activity. Mirroring windows send
transport and scrobble-setting changes to the owner over IPC; otherwise every
open TUI would record and submit the same listen. Local history is always on.
Last.fm and ListenBrainz are optional, independent providers, and credentials
belong in the mode-0600 `credentials.toml`, never in the ordinary config.

Panel visibility is presentation, never service state. Closing the history
panel must not stop a provider enabled under `[scrobble]`, and closing the EQ
panel must not bypass an EQ enabled under `[eq]`. `ui.show_scrobbler` and
`ui.show_equalizer` only remember whether those panels are drawn. The former
name is retained for config and shared-view compatibility; the user-facing
module is named Activity. Internal `history` identifiers remain compatible.

Discord Rich Presence follows the same boundary. `[discord] enabled` is an
opt-in service setting, unrelated to Activity panel visibility, and only the
window that owns playback may publish it. It uses the local Discord desktop
IPC socket under the application name `STAR/AMP`; it has no bot token and
must clear the activity on stop, disable, and shutdown.
Keep the RPC socket open for the lifetime of the activity: Legcord/arRPC clears
the activity as soon as the socket closes. Send the application name in every
payload rather than relying on Legcord's asynchronous application lookup.
Discord cannot consume a local cover file; album artwork must be a public HTTPS
URL, resolved from MusicBrainz/Cover Art Archive independently of every
scrobbling provider. Discord presence must never require Last.fm credentials.

## Gravity Queue data boundaries

Gravity Queue reshapes only the unplayed suffix of the current queue. It must
not change membership, disturb the played prefix, split consecutive tracks
from the same CUE image, or silently replan while music is playing. Replanning
is an explicit user action. The resulting order is an ordinary queue edit and
can be saved as an ordinary playlist.

`sonic_feature` belongs in `index.sqlite`: analysis is derived, versioned by
both analyzer and model, invalidated by file identity, and safe to rebuild.
Explicit more-like/less-like signals belong in `activity.sqlite` alongside
listening history because they are user data and must survive rescans. Remote
libraries are analyzed on the machine that owns their index; do not pull whole
remote audio files merely to populate a local cache.

Do not add model weights based only on the license of their inference code.
The checkpoint itself must have documented commercial redistribution rights.
Until one does, keep the transparent spectral fallback and its distinct model
version so licensed embeddings can replace those rows later.

## Album artwork and catalog links

Clicking album artwork opens the full original externally; cycling belongs to
the visible previous/next controls, the wheel, and Album-focused keys. Embedded
and remote originals are materialized lazily in the rebuildable art cache.
`[art] viewer` is an argv list and must never be passed through a shell.

Music catalog links are explicit user actions. Prefer an exact Metal Archives
URL exposed by a MusicBrainz relationship, then a Metal Archives search for a
locally tagged metal genre; use exact MusicBrainz identifiers or MusicBrainz
search for everything else. Do not scrape Metal Archives or make catalog
access depend on scrobbling credentials.

## Library timeline semantics

The library-timeline creator always works from the canonical full-library
model, not the active playlist or its filter. Its default direction is oldest
album first. Filesystem chronology means creation time when the platform
provides it and modification time otherwise; first-indexed chronology is the
track's durable `added_at` value. Use the median track date for an album so one
replaced file does not move the whole record. Timeline dates are contextual
queue metadata and must not overwrite tagged release years. Within every
album, retain canonical disc, track, CUE, and natural filename ordering.

## Staging imports are filesystem transactions

`imports.sqlite` is a rebuildable index rooted at `[imports] staging_root`; it
must never be confused with the permanent index. An import preserves the
physical album folder and files it beneath the unmodified album-artist name.
Never rewrite tags to obtain a preferred directory layout. Copy into a hidden
temporary sibling, verify every file, atomically install it, and confirm a
permanent-library scan indexed it before removing the staging source.

Staging, library, and quarantine roots must be disjoint canonical paths.
Rejects and replaced permanent versions go to quarantine, and recursive
operations must not follow symlinks out of their configured root. A failed
copy or scan leaves the source intact and must not leave a partial album at the
final destination.

## Building on macOS

Both routes are verified on `aarch64-darwin`, against Homebrew's ffmpeg 8.1.2
and nixpkgs' 9.0.1.

```sh
brew install ffmpeg pkg-config
export LIBCLANG_PATH="$(dirname "$(xcrun --find clang)")/../lib"
cargo build --release
```

`LIBCLANG_PATH` is asked of `xcrun`, not `xcode-select -p`. Where full Xcode is
selected -- the CI runners, and any machine with Xcode installed --
`$(xcode-select -p)/usr/lib` holds no libclang at all; it lives under
`Toolchains/XcodeDefault`.

```sh
nix develop -c cargo build --release
```

`x86_64-darwin` is deliberately absent: nixpkgs 26.11 dropped it, and naming it
fails evaluation rather than merely failing to build. An Intel Mac needs the
plain `cargo` route.

## CI does not run on branch pushes

`ci.yml` triggers on `push` to `main` and on `pull_request` only, so a branch
push matches neither. Before the history was flattened this is how three
darwin defects reached a branch that already contained the `macos-14` job
meant to catch them: a `cfg(target_os = "linux")` function called from an
ungated test, a `sun_path` limit measured against Linux's 108 bytes where
darwin's is 104, and a `LIBCLANG_PATH` that resolves to a directory containing
no libclang. All three are fixed on `main`, and every push to `main` and every
tag now runs the job.

**This is deliberate and is not to be changed yet.** Widening the trigger to
branches waits until the macOS build has stabilised *and reached parity with
Linux*. Parity is the gate, not "it compiles". Until then the local loop is
the check before a push to `main`:

```sh
cargo fmt --check
cargo clippy --all-targets -- -D warnings -A dead_code
cargo test --all
```

Those are the steps the `test` and `macos-14` jobs run.

## Not yet verified

2026-09-23: `embed --stdio` is an independent player that reads standalone
configuration without modifying it. Its optional STAR/FOLD-specific embed
profile under `config_dir/embed/` is the sole settings-write exception, and
only explicit embedded player-style changes save that profile. It dispatches
before normal startup writes, does not construct the
full UI App or join its IPC/MPRIS/history services, and sends bounded styled
cells from the main player renderer. Linux silent-WAV protocol and STAR/FOLD
PTY checks passed at compact/full sizes, including control and child cleanup;
audible listening, physical mounted-media playback, and macOS embedding are
not yet verified. See `docs/embed.md` for the versioned process contract.

- **Remote cue tracks.** The decode thread takes its index through
  `vfs.index_path()` rather than always opening the local one. Reasoned from
  the code -- `ui/app.rs` was already fixed the same way and this call site was
  missed -- but never exercised. Needs a live SSH host serving a cue album.
- **The transport buttons on a Mac terminal.** They are pictures drawn with
  the same `ratatui-image` path the cover art uses, so wherever the cover
  shows as a picture the buttons should too -- iTerm2, Ghostty, WezTerm,
  kitty -- and Terminal.app gets the ASCII text. Exercised in kitty on Linux
  only. Sixel terminals transmit the whole image every frame rather than
  once, so five buttons may cost there.

## Where macOS is not yet at parity

- No MPRIS equivalent. It is compiled out, not stubbed at runtime. macOS Now
  Playing is reachable (`MPNowPlayingInfoCenter`, and `objc2` is already in the
  graph via cpal) but wants an `NSApplication` run loop on the main thread,
  which the TUI owns.

## Release targets

Release Linux through Nix and AppImage, and macOS through the native Apple
Silicon archive (Nix remains available there too). Do not restore Debian, Arch
or standalone Linux tarball build jobs. `scripts/build-dist.sh` accepts only
`nix`, `appimage` and `macos`; branch release dispatches build artifacts without
publishing, while version tags create a draft release.

## Native graphical embed experiment

`experiment/native-embed` owns the Rust native player in `src/embed/native.rs`.
It consumes the player's render state and returns bounded STAR/CORE primitives
and hit regions through negotiated `native_surface_v1`. Keep transport, seeking,
volume and visualizer layout here; FOLD is only an embedding host. The ordinary
cell embed protocol remains the compatibility path. No browser renderer.

Nix Linux builds need dynamic ALSA plugins as well as `alsa-lib`: the host may
select PipeWire or PulseAudio in its ALSA configuration. The package wraps its
binary with a joined plugin directory; the dev shell exports that directory.
For a local executable outside the dev shell, build `.#alsa-plugins` with
`--out-link target/alsa-plugins` and launch `scripts/run-local.sh`. Keep this
runtime setup in AMP, including for embedding hosts. The silent-WAV protocol
probe must advance its native clock; a static 0:00 frame proves no playback.

## Embedded SSH audio output

Standalone `--ssh` and terminal bridge sessions use negotiated `audio_pcm_v2`.
Both terminal and Classic presentations share one playback owner; a mirror
forwards its audio-route lease and bounded PCM polling over IPC. Disconnect
pauses that owner. Generation-scoped progress and final-drain acknowledgements
keep the clock from running ahead of local playback. Older frontends pause with
an update notice. Conversion is explicit in Player settings and the output
footer; no local-device failure may move sound to the server.
Decoder/DSP/rings are float64, while blocks retain source I32/F32/F64 format
when transparent and carry float64 plus processing provenance otherwise.
DSD-decoded PCM retains its rate; native DSD/DoP is outside this path.
See `docs/ssh-audio.md` and `scripts/test-ssh-pcm.py` for development and checks.

`audio::relay` is the optional `audio_relay_v1` output for embedded playback.
Its virtual output uses a bounded PCM queue and the player clock, without a host
sound device. Embedded JSONL credits prevent a stalled frontend from blocking
the embed request loop. Re-routing preserves queue/position/pause; seeking and
reattaching invalidate queued output with fresh epochs. The ordinary device
output is the default and does not capture or relay samples.

## Active Classic skin work

The skin implementation is on `main`, with generic foundation work in
STAR/CORE.
The full recovered seven-step plan is in `docs/graphical/README.md` under
"Recovered skin implementation plan". On 2026-10-09 the user explicitly selected
**01 — Classic stacked rack · parametric EQ** and required precise bitmap artwork
with fluid layout. `treatments/winamp-01.svg` and `winamp-01.png` are the selected
assets; their hashes are frozen in `treatments/selected-design.json`. This selects
the design, not acceptance of the current implementation. Use original 1x/2x
assets, fixed corners and tiled edges; do not stretch an assembled interface.
Keep reference and production captures separately labeled. The flat FOLD-style
proof is an alternative experiment. The full production rack now uses the original
artwork, bitmap fixed labels, reference palette, and 1x/2x density assets. This is
implementation progress, not user acceptance. Keep `skin-progress.md` current with
actual verification. The isolated example is not the production UI.

## Shared media controls

CORE owns render-only transport buttons, volume hit geometry and movie track
pickers. The legacy `embed --stdio --transport` entry point delegates to CORE;
keep its JSON framing compatible. AMP retains music artwork, queue/scrobble
state and playback ownership. Fixed native rack/skin text opts into physical
pixel sizes so terminal zoom cannot inflate labels inside bitmap controls.
Graphics explicitly enables CORE media; do not rely on terminal-graphics to
pull codecs or devices into every consumer.

## CORE 0.13 candidate compatibility

Development main pins an immutable CORE 0.13 candidate revision with a git-sourced
lockfile, so ordinary builds need no sibling checkout. This is an unreleased
testing candidate; use immutable version tags when making a framework release.
Keep dependency updates in their own commit, with the manifest and lock together.

`scripts/check-core.sh` checks every target and feature against the sibling CORE
checkout in a disposable tracked copy. `STAR_CORE_CHECKOUT` selects another
candidate. No candidate path or path-patched lock is committed. Live canvases
and embedded input are opt-in; ordinary application keys, media, SSH and
presentation retain their current contracts.

The current pin aligns the shared engines and public UI candidate. It does not
complete this application's migration to `ui::application::Host`; retain that
migration and its behavioral/visual acceptance as separate work.

## Cloud sources (Apple Music)

`src/cloud.rs` is the seam; `src/ui/app/cloud.rs` is its App side. Which
source is showing (`[ui] source`) is presentation, like a panel: switching
pauses the player being left, never stops or forgets it. Only the AirPlay
route (`O`) touches the local queue: it parks it in `Cloud::live` and plays
the single `startunes:airplay` item, and `leave_live` puts it back. That item
is not listening history or presence; `tick_player` skips it.

STAR/TUNES is pinned by git tag, as CORE is; take a new tag to pick up
its changes.

