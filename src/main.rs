//! staramp — a Winamp-feel terminal music player for local libraries.

mod activity;
mod audio;
mod config;
mod cue;
mod discord;
mod embed;
mod fx;
mod ipc;
mod journey;
mod library;
mod media;
mod mirror;
// MPRIS is D-Bus, which exists on Linux and nowhere else this runs. The stub
// has the same shape, so nothing downstream needs to know which one it got.
#[cfg(target_os = "linux")]
mod mpris;
#[cfg(not(target_os = "linux"))]
#[path = "mpris_stub.rs"]
mod mpris;
mod paths;
mod playlist;
mod query;
mod remote;
mod session;
mod sonic;
mod theme;
mod ui;
mod util;
mod vfs;
mod view;
mod vis;

use std::io::{self, IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::time::Instant;

use anyhow::{Context, Result};
use clap::{Parser, Subcommand};

use audio::decode::{self, Backend};
use audio::engine::Playback;
use audio::output::RateMode;
use audio::wav::WavWriter;

#[derive(Parser)]
#[command(name = "staramp", version, about, long_about = None)]
struct Cli {
    /// Log at debug level.
    #[arg(short, long, global = true)]
    verbose: bool,

    #[cfg(feature = "terminal-graphics")]
    #[arg(long, hide = true)]
    graphical_relay: Option<String>,
    #[cfg(feature = "terminal-graphics")]
    #[arg(long, hide = true)]
    attach_only: bool,
    #[cfg(feature = "terminal-graphics")]
    #[arg(long, hide = true)]
    graphical_server: Option<String>,
    #[cfg(feature = "terminal-graphics")]
    #[arg(long, hide = true)]
    directory: Option<PathBuf>,
    /// Run the player on an SSH host and play sound locally.
    #[arg(long, global = true)]
    ssh: Option<String>,
    #[arg(long, global = true)]
    ssh_config: Option<PathBuf>,
    #[arg(long, global = true, default_value = "staramp")]
    remote_executable: String,
    #[arg(long, global = true, default_value = "player")]
    session: String,
    #[arg(long, global = true)]
    attach: bool,
    /// Use terminal cells instead of the preferred graphical presentation.
    #[arg(long, global = true)]
    cells: bool,
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Subcommand)]
enum ThemeCmd {
    /// List available themes.
    List,
    /// Show a theme's resolved colours.
    Show { id: String },
    /// Import a base16 scheme (the format Stylix uses) as a theme.
    ImportBase16 {
        scheme: PathBuf,
        /// Theme id. Defaults to the scheme filename.
        #[arg(long)]
        id: Option<String>,
        #[arg(long, default_value = "dark")]
        variant: String,
        #[arg(long)]
        dry_run: bool,
    },
    /// Import a classic Winamp .wsz skin as a theme.
    Import {
        skin: PathBuf,
        /// Theme name. Defaults to the skin's filename.
        #[arg(long)]
        name: Option<String>,
        /// Print the generated theme instead of writing it.
        #[arg(long)]
        dry_run: bool,
    },
}

#[derive(Subcommand)]
enum ArtCmd {
    /// Forget every remembered "this album has no cover", so they are looked
    /// up again. For after fixing a batch of tags, or after the archive has
    /// had a bad day; a miss otherwise stands for a week.
    Retry,
}

#[derive(Subcommand)]
enum ScrobbleCmd {
    /// Authenticate a provider and store its credentials locally.
    Auth { provider: activity::Provider },
    /// Check a saved connection without enabling submissions or updating credentials.
    #[command(subcommand)]
    Test(ScrobbleTest),
    /// Show configured providers and queued submissions.
    Status,
    /// Show local listening history and provider delivery state as JSON.
    Snapshot,
    /// Remove a provider's saved credentials and disable it.
    Logout { provider: activity::Provider },
}

#[derive(Subcommand)]
enum ScrobbleTest {
    /// Verify write access for the saved str/LISTEN account and device.
    Starlisten,
}

#[derive(Subcommand)]
enum Command {
    /// Serve the indexed library over HTTPS without starting a player.
    #[command(visible_alias = "headless")]
    Serve(media::Options),
    /// Manage local media device invitations and grants.
    #[command(subcommand)]
    Devices(media::devices::Command),
    /// Open a local native rack window without a terminal presenter.
    #[cfg(feature = "native-window")]
    Native {
        target: Option<PathBuf>,
        /// Register as the STAR/WM right or left panel on Wayland.
        #[arg(long)]
        dock: bool,
        /// Disable presentation-time interpolation.
        #[arg(long)]
        reduced_motion: bool,
    },
    #[cfg(feature = "terminal-graphics")]
    #[command(hide = true)]
    RenderRack { output: PathBuf },
    /// Run the native Classic Rack inside Kitty. F9 switches presentation.
    #[cfg(feature = "terminal-graphics")]
    Graphical { target: Option<PathBuf> },
    /// Run a standalone player using the versioned JSON-lines embed protocol.
    #[command(hide = true)]
    Embed {
        #[arg(long)]
        stdio: bool,
        /// Render AMP transport controls for externally managed playback.
        #[arg(long)]
        transport: bool,
    },
    /// Decode a file to WAV. Diagnostic: proves sample accuracy without
    /// involving any audio hardware.
    Decode {
        input: PathBuf,
        /// Output path. Defaults to the input's stem with a .wav extension.
        #[arg(short, long)]
        output: Option<PathBuf>,
        /// Skip to this many seconds before decoding.
        #[arg(long)]
        start: Option<f64>,
        /// Decode at most this many seconds.
        #[arg(long)]
        duration: Option<f64>,
    },
    /// Report what staramp sees in a file: codec, rate, depth, channels, length.
    Probe { input: PathBuf },
    /// Parse every CUE sheet under a directory and classify the results.
    CueReport {
        /// Library root. Defaults to the configured library path.
        root: PathBuf,
        /// List every sheet that is not indexable, with the reason.
        #[arg(long)]
        verbose_list: bool,
    },
    /// Index a library directory.
    Scan {
        /// Library root. Defaults to `library_root` from the config, which is
        /// where the player itself gets it.
        root: Option<PathBuf>,
        /// Re-read tags for every file, ignoring change detection.
        #[arg(long)]
        force: bool,
    },
    /// Review, audition, import or quarantine albums from a staging directory.
    Import {
        /// Open a standalone desktop review window without a terminal.
        #[cfg(feature = "native-window")]
        #[arg(long, conflicts_with_all = ["graphical", "cells", "ssh"])]
        native: bool,
        /// Choose an inbox in STAR/FOLD, even with a configured staging root.
        #[arg(long, conflicts_with = "staging")]
        pick: bool,
        /// Inbox root. Defaults to `[imports] staging_root`, then STAR/FOLD.
        staging: Option<PathBuf>,
        /// Rejected albums are moved here. Defaults to `[imports] quarantine_root`.
        #[arg(long)]
        quarantine: Option<PathBuf>,
        /// Open the import reviewer in the native Classic graphical rack.
        #[arg(long)]
        graphical: bool,
    },
    /// Search the index.
    Search {
        query: String,
        #[arg(long, default_value_t = 25)]
        limit: usize,
    },
    /// Show index statistics.
    Stats,
    /// Print a shuffled order. Diagnostic for shuffle freshness.
    #[command(hide = true)]
    ShuffleProbe {
        #[arg(default_value_t = 12)]
        count: usize,
    },
    /// Control a running instance over its socket.
    #[command(name = "ctl")]
    Ctl {
        /// e.g. `next`, `toggle`, `status`, `seek 30`, `volume 0.5`
        request: Vec<String>,
    },
    /// Theme management.
    Theme {
        #[command(subcommand)]
        cmd: ThemeCmd,
    },
    /// Album art maintenance.
    Art {
        #[command(subcommand)]
        cmd: ArtCmd,
    },
    /// Configure and inspect listening-history scrobbling.
    Scrobble {
        #[command(subcommand)]
        cmd: ScrobbleCmd,
    },
    /// Run a smart-playlist query against the index.
    Query {
        /// e.g. `genre ~ "power metal" and year >= 2015 sort added desc limit 20`
        expr: Vec<String>,
        /// Only report how many tracks match.
        #[arg(long)]
        count: bool,
        /// Show the generated SQL.
        #[arg(long)]
        explain: bool,
    },
    /// Analyze local audio for Gravity Queue journeys.
    Analyze {
        /// Report sonic-index coverage without decoding audio.
        #[arg(long)]
        status: bool,
        /// Analyze every pending track instead of a small foreground batch.
        #[arg(long)]
        all: bool,
        /// Maximum tracks for a foreground batch.
        #[arg(long, default_value_t = 25)]
        limit: usize,
    },
    /// Open the player UI on a playlist, directory, or the whole library.
    Ui {
        target: Option<PathBuf>,
        /// Override terminal graphics detection (auto, kitty, blocks, or off).
        #[arg(long)]
        graphics: Option<String>,
    },
    /// Play a library that lives on another machine, over SSH.
    ///
    /// Nothing is installed or left running there: one ssh connection is
    /// opened and the files are read through it. The far machine needs
    /// staramp installed and scanned, and `ssh <host>` must already work
    /// without a prompt.
    Remote {
        /// An ssh destination -- a host, a user@host, or an alias from
        /// ~/.ssh/config. Defaults to `[remote] host` in the config.
        host: Option<String>,
        /// The library root as the far machine sees it. Defaults to
        /// `[remote] root`, and then to the far machine's own config.
        #[arg(long)]
        root: Option<String>,
        /// Fetch the index again even if it looks current.
        #[arg(long)]
        refresh: bool,
    },
    /// Check playlists against the index: what resolves and what does not.
    Playlists {
        /// Directory of .m3u/.m3u8 files.
        dir: PathBuf,
        /// Show every unresolved entry.
        #[arg(long)]
        show_missing: bool,
        /// Verify each playlist rewrites byte-for-byte.
        #[arg(long)]
        check_roundtrip: bool,
    },
    /// Play a file through the default output device.
    Play {
        input: PathBuf,
        /// Start this many seconds in.
        #[arg(long)]
        start: Option<f64>,
    },
}

fn main() -> Result<()> {
    // The Nix build uses Nix's libasound, which must load a plugin built
    // against the same libraries. Do this before any audio or worker threads.
    #[cfg(target_os = "linux")]
    if std::env::var_os("ALSA_PLUGIN_DIR").is_none() {
        if let Some(dir) = option_env!("STARAMP_ALSA_PLUGIN_DIR") {
            if !dir.is_empty() {
                std::env::set_var("ALSA_PLUGIN_DIR", dir);
            }
        }
    }

    let mut cli = Cli::parse();
    if let Some(Command::Devices(command)) = cli.command {
        anyhow::ensure!(cli.ssh.is_none(), "manage devices on the media host");
        return media::devices::manage(command);
    }
    if let Some(Command::Serve(options)) = cli.command {
        anyhow::ensure!(cli.ssh.is_none(), "serve uses the local index only");
        return media::serve(options);
    }
    #[cfg(feature = "native-window")]
    let desktop_import = matches!(cli.command, Some(Command::Import { native: true, .. }));
    #[cfg(not(feature = "native-window"))]
    let desktop_import = false;
    if let Some(Command::Import { staging, pick, .. }) = &mut cli.command {
        if staging.is_none()
            && (desktop_import || (io::stdin().is_terminal() && io::stdout().is_terminal()))
        {
            let initial = config::Config::load()?.imports.staging_root;
            if *pick || initial.is_none() {
                let Some(path) = pick_import_directory(initial.as_deref())? else {
                    return Ok(());
                };
                *staging = Some(path);
            }
        } else if *pick {
            anyhow::bail!("STAR/FOLD import selection requires an interactive terminal");
        }
    }

    #[cfg(feature = "terminal-graphics")]
    if let Some(name) = &cli.graphical_relay {
        return graphical_relay(name, cli.directory.as_deref(), cli.attach_only);
    }
    // The embedded player has no configuration, history, session, log, or
    // control socket to initialise. Keep it before all startup writes.
    if let Some(Command::Embed { stdio, transport }) = &cli.command {
        anyhow::ensure!(*stdio, "embed requires --stdio");
        return if *transport {
            embed::run_transport_stdio()
        } else {
            embed::run_stdio()
        };
    }

    #[cfg(feature = "terminal-graphics")]
    if cli.graphical_server.is_none() && !desktop_import {
        if let Some(Command::Import {
            staging,
            quarantine,
            graphical,
            ..
        }) = &cli.command
        {
            let local_interactive = io::stdin().is_terminal()
                && io::stdout().is_terminal()
                && cli.ssh.is_none()
                && std::env::var_os("SSH_CONNECTION").is_none();
            if *graphical || (!cli.cells && local_interactive) {
                return launch_graphical_import(&cli, staging.clone(), quarantine.clone());
            }
        }
        let graphical = matches!(cli.command, Some(Command::Graphical { .. }));
        let player_launch = matches!(
            cli.command,
            None | Some(Command::Ui { .. }) | Some(Command::Graphical { .. })
        );
        if player_launch
            && (cli.ssh.is_some()
                || graphical
                || std::env::var_os("SSH_CONNECTION").is_some()
                || (io::stdin().is_terminal() && io::stdout().is_terminal()))
        {
            let target = match &cli.command {
                Some(Command::Ui { target, .. }) | Some(Command::Graphical { target }) => {
                    target.clone()
                }
                _ => None,
            };
            return launch_session(&cli, target, cli.cells);
        }
    }
    #[cfg(not(feature = "terminal-graphics"))]
    anyhow::ensure!(
        cli.ssh.is_none(),
        "SSH playback requires a build with terminal-graphics enabled"
    );
    // Before anything creates a file under them. What staramp keeps is the
    // shape of a music collection and a record of what was listened to, which
    // is nobody else's business on a shared machine.
    paths::init_private_dirs();

    // Move an older XDG-style install into the single base directory. No-op
    // once done, and it never overwrites anything already there.
    for moved in paths::migrate_legacy() {
        eprintln!("moved {moved}");
    }

    // A commented config to read and edit, written once. Best effort: a
    // read-only home should not stop the music.
    if let Ok(true) = config::Config::write_template() {
        if let Ok(p) = paths::config_file() {
            eprintln!("wrote {p}", p = p.display());
        }
    }

    let _guard = starcore::logging::init(&paths::PATHS, cli.verbose)?;

    #[cfg(feature = "terminal-graphics")]
    if let Some(name) = cli.graphical_server {
        if let Some(Command::Import {
            staging,
            quarantine,
            ..
        }) = cli.command
        {
            return cmd_import_mode(staging, quarantine, Presenter::Session(&name));
        }
        return cmd_tui_mode(cli.directory, Some("off".into()), Presenter::Session(&name));
    }
    match cli.command {
        #[cfg(feature = "terminal-graphics")]
        Some(Command::RenderRack { output }) => ui::app::App::render_rack_references(&output),
        #[cfg(feature = "native-window")]
        Some(Command::Native {
            target,
            dock,
            reduced_motion,
        }) => {
            anyhow::ensure!(
                cli.ssh.is_none() && !cli.cells,
                "native windows are local only"
            );
            // Initialize WAL before the decoder and history worker race to open
            // the same new activity database on first launch.
            activity::ensure_store()?;
            cmd_tui_mode(
                target,
                None,
                Presenter::Window {
                    reduced_motion,
                    dock,
                },
            )
        }
        #[cfg(feature = "terminal-graphics")]
        Some(Command::Graphical { .. }) => unreachable!("handled before startup"),
        Some(Command::Embed { .. } | Command::Serve(_) | Command::Devices(_)) => {
            unreachable!("handled before startup")
        }
        Some(Command::Decode {
            input,
            output,
            start,
            duration,
        }) => cmd_decode(input, output, start, duration),
        Some(Command::Probe { input }) => cmd_probe(input),
        Some(Command::Play { input, start }) => cmd_play(input, start),
        Some(Command::CueReport { root, verbose_list }) => cmd_cue_report(root, verbose_list),
        Some(Command::Scan { root, force }) => cmd_scan(root, force),
        Some(Command::Import {
            staging,
            quarantine,
            graphical,
            ..
        }) => {
            anyhow::ensure!(
                !graphical,
                "graphical imports require a build with terminal-graphics enabled"
            );
            #[cfg(feature = "native-window")]
            if desktop_import {
                return cmd_import_mode(
                    staging,
                    quarantine,
                    Presenter::Window {
                        reduced_motion: false,
                        dock: false,
                    },
                );
            }
            cmd_import_mode(staging, quarantine, Presenter::Cells)
        }
        Some(Command::Search { query, limit }) => cmd_search(query, limit),
        Some(Command::Stats) => cmd_stats(),
        Some(Command::ShuffleProbe { count }) => cmd_shuffle_probe(count),
        Some(Command::Ctl { request }) => {
            if request.is_empty() {
                anyhow::bail!("nothing to send — try `staramp ctl status`");
            }
            // The reply carries track titles and paths out of the queue.
            println!("{}", util::printable(&ipc::send(&request.join(" "))?));
            Ok(())
        }
        Some(Command::Theme { cmd }) => cmd_theme(cmd),
        Some(Command::Art { cmd }) => cmd_art(cmd),
        Some(Command::Scrobble { cmd }) => match cmd {
            ScrobbleCmd::Auth { provider } => activity::auth(provider),
            ScrobbleCmd::Test(ScrobbleTest::Starlisten) => {
                activity::starlisten::test_saved()?;
                println!("str/LISTEN write access verified");
                Ok(())
            }
            ScrobbleCmd::Status => activity::print_status(),
            ScrobbleCmd::Snapshot => activity::print_snapshot(),
            ScrobbleCmd::Logout { provider } => activity::logout(provider),
        },
        Some(Command::Query {
            expr,
            count,
            explain,
        }) => cmd_query(expr.join(" "), count, explain),
        Some(Command::Analyze { status, all, limit }) => cmd_analyze(status, all, limit),
        Some(Command::Ui { target, graphics }) => cmd_tui(target, graphics),
        Some(Command::Remote {
            host,
            root,
            refresh,
        }) => cmd_remote(host, root, refresh),
        Some(Command::Playlists {
            dir,
            show_missing,
            check_roundtrip,
        }) => cmd_playlists(dir, show_missing, check_roundtrip),
        None => cmd_tui(None, None),
    }
}

fn cmd_probe(input: PathBuf) -> Result<()> {
    let uri = playlist::uri::TrackUri::parse(&input.to_string_lossy());
    // The CLI names a file directly, so the URI is already absolute.
    let opened = audio::source::open(&vfs::Vfs::local_files(), None, &uri)?;
    let backend = decode::backend_for_path(&opened.backing_path);
    let spec = opened.decoder.spec();
    let frames = opened.decoder.total_frames();

    println!("path        {}", input.display());
    if let Some(vt) = &opened.virtual_track {
        println!(
            "cue track   ordinal {} (TRACK {:02})",
            vt.ordinal, vt.number
        );
        if let Some(t) = &vt.title {
            println!("title       {}", util::printable(t));
        }
        println!("backing     {}", opened.backing_path.display());
        println!(
            "window      frame {} .. {}",
            vt.start_frame,
            match vt.end_frame {
                Some(e) => e.to_string(),
                None => "EOF".into(),
            }
        );
    }
    println!(
        "backend     {}",
        match backend {
            Backend::Symphonia => "symphonia",
            Backend::Libav => "libav",
        }
    );
    println!("codec       {}", opened.decoder.codec());
    match opened.decoder.bitrate_kbps() {
        Some(b) => println!("bitrate     {b} kbps (average)"),
        None => println!("bitrate     (unknown)"),
    }
    println!("sample rate {} Hz", spec.sample_rate);
    println!("channels    {}", spec.channels);
    match spec.bit_depth {
        Some(b) => println!("bit depth   {b}"),
        None => println!("bit depth   (not reported)"),
    }
    match frames {
        Some(f) => {
            let secs = f as f64 / spec.sample_rate as f64;
            println!("frames      {f}");
            println!(
                "duration    {:02}:{:05.2}",
                (secs / 60.0).floor() as u64,
                secs % 60.0
            );
        }
        None => println!("duration    (not reported)"),
    }
    Ok(())
}

fn cmd_decode(
    input: PathBuf,
    output: Option<PathBuf>,
    start: Option<f64>,
    duration: Option<f64>,
) -> Result<()> {
    let output = output.unwrap_or_else(|| input.with_extension("wav"));

    let mut dec = decode::open_path(&input)?;
    let spec = dec.spec();
    let ch = spec.channels as usize;

    if let Some(s) = start {
        let frame = (s * spec.sample_rate as f64) as u64;
        let landed = dec.seek(frame)?;
        tracing::info!("seek to {frame} landed at {landed}");
    }

    let limit_frames = duration.map(|d| (d * spec.sample_rate as f64) as u64);

    let mut wav = WavWriter::create(&output, spec.sample_rate, spec.channels)?;
    // 8192 frames is a decode-side working size, unrelated to the audio ring.
    let mut buf = vec![0f64; 8192 * ch];

    let began = Instant::now();
    let mut written: u64 = 0;
    loop {
        if let Some(limit) = limit_frames {
            if written >= limit {
                break;
            }
        }
        let frames = dec.read(&mut buf).context("decoding")?;
        if frames == 0 {
            break;
        }
        let mut frames = frames as u64;
        if let Some(limit) = limit_frames {
            frames = frames.min(limit - written);
        }
        wav.write(&buf[..frames as usize * ch])?;
        written += frames;
    }
    wav.finish()?;

    let secs = written as f64 / spec.sample_rate as f64;
    let elapsed = began.elapsed().as_secs_f64();
    println!(
        "{} -> {}  ({} frames, {:.2}s audio, {:.2}s wall, {:.0}x realtime)",
        input.display(),
        output.display(),
        written,
        secs,
        elapsed,
        if elapsed > 0.0 { secs / elapsed } else { 0.0 },
    );
    Ok(())
}

fn cmd_play(input: PathBuf, start: Option<f64>) -> Result<()> {
    let fixed_rate = config::Config::load()
        .unwrap_or_default()
        .output
        .fixed_rate();
    let playback = Playback::start_at(&input, start.unwrap_or(0.0), fixed_rate)?;

    let spec = playback.spec;
    let src = playback.src_spec;
    println!("{}", input.display());
    println!(
        "  {} Hz · {} ch · {} · device \"{}\"",
        src.sample_rate,
        src.channels,
        match src.bit_depth {
            Some(b) => format!("{b}-bit"),
            None => "float".into(),
        },
        playback.device_name(),
    );
    // Both halves of the shape, because either can cost bit-perfect playback
    // and saying "bit-perfect" while the channels were remixed is exactly the
    // lie this indicator exists not to tell.
    let mut refused = Vec::new();
    if let RateMode::Resampled { from, .. } = playback.rate_mode() {
        refused.push(format!("{from} Hz"));
    }
    if let Some(from) = playback.remixed_from() {
        refused.push(format!("{from}-channel output"));
    }
    if refused.is_empty() {
        println!(
            "  output {} Hz · {} ch · bit-perfect (device took the file's own shape)",
            playback.output_rate(),
            spec.channels,
        );
    } else {
        println!(
            "  output {} Hz · {} ch · NOT bit-perfect (device refused {}, converting)",
            playback.output_rate(),
            spec.channels,
            refused.join(" and "),
        );
    }

    let total = playback
        .total_frames
        .map(|f| f as f64 / spec.sample_rate as f64);

    // Ctrl-C should stop the device, not leave it running behind a dead process.
    install_sigint();

    while !playback.finished() {
        if INTERRUPTED.load(std::sync::atomic::Ordering::Relaxed) {
            println!();
            break;
        }
        let pos = playback.position_secs();
        match total {
            Some(t) => print!(
                "\r  {:02}:{:05.2} / {:02}:{:05.2}   underruns {}   ",
                (pos / 60.0) as u64,
                pos % 60.0,
                (t / 60.0) as u64,
                t % 60.0,
                playback.underruns()
            ),
            None => print!(
                "\r  {:02}:{:05.2}   underruns {}   ",
                (pos / 60.0) as u64,
                pos % 60.0,
                playback.underruns()
            ),
        }
        use std::io::Write;
        let _ = std::io::stdout().flush();
        std::thread::sleep(std::time::Duration::from_millis(100));
    }

    let underruns = playback.underruns();
    println!();
    if underruns > 0 {
        println!("  {underruns} underrun(s) — the decode thread could not keep up");
    } else {
        println!("  clean: no underruns");
    }
    playback.stop()
}

static INTERRUPTED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Minimal SIGINT hook: the handler only stores a flag, which is the one thing
/// that is safe to do from a signal handler. Teardown happens in normal control
/// flow, so the device is actually released.
fn install_sigint() {
    extern "C" fn on_signal(_: i32) {
        INTERRUPTED.store(true, std::sync::atomic::Ordering::Relaxed);
    }
    // SAFETY: the handler is async-signal-safe -- it only sets an atomic flag.
    unsafe {
        libc_signal(2 /* SIGINT */, on_signal as *const () as usize);
    }
}

extern "C" {
    #[link_name = "signal"]
    fn libc_signal(sig: i32, handler: usize) -> usize;
}

fn cmd_cue_report(root: PathBuf, verbose_list: bool) -> Result<()> {
    use cue::resolve::{Disposition, MatchKind};
    use std::sync::Mutex;

    let began = Instant::now();

    // Collect sheets first so the parse itself can be parallel.
    let mut sheets = Vec::new();
    for entry in ignore::WalkBuilder::new(&root)
        .hidden(false)
        .git_ignore(false)
        .build()
        .flatten()
    {
        let path = entry.path();
        if path
            .extension()
            .and_then(|e| e.to_str())
            .map(|e| e.eq_ignore_ascii_case("cue"))
            .unwrap_or(false)
        {
            sheets.push(path.to_path_buf());
        }
    }
    let found = sheets.len();

    #[derive(Default)]
    struct Tally {
        index: usize,
        skip_per_track: usize,
        skip_archival: usize,
        orphaned: usize,
        unreadable: usize,
        multi_file: usize,
        non_utf8: usize,
        tracks: usize,
        with_warnings: usize,
        exact: usize,
        case_insensitive: usize,
        normalised: usize,
        ext_swapped: usize,
        problems: Vec<String>,
        encodings: std::collections::BTreeMap<String, usize>,
    }

    let tally = Mutex::new(Tally::default());

    use rayon::prelude::*;
    sheets.par_iter().for_each(|path| {
        let sheet = match cue::parser::parse_file(path) {
            Ok(s) => s,
            Err(e) => {
                let mut t = tally.lock().unwrap();
                t.unreadable += 1;
                t.problems
                    .push(format!("UNREADABLE  {}  ({e})", path.display()));
                return;
            }
        };
        let res = cue::resolve::resolve(&sheet, path);

        let mut t = tally.lock().unwrap();
        *t.encodings.entry(sheet.encoding.clone()).or_insert(0) += 1;
        if !sheet.encoding.starts_with("UTF-8") {
            t.non_utf8 += 1;
        }
        if sheet.is_multi_file() {
            t.multi_file += 1;
        }
        if !sheet.warnings.is_empty() {
            t.with_warnings += 1;
        }
        for f in res.files.iter().flatten() {
            match f.how {
                MatchKind::Exact => t.exact += 1,
                MatchKind::CaseInsensitive => t.case_insensitive += 1,
                MatchKind::UnicodeNormalised => t.normalised += 1,
                MatchKind::ExtensionSwapped => t.ext_swapped += 1,
            }
        }
        match res.disposition {
            Disposition::Index => {
                t.index += 1;
                t.tracks += sheet.track_count();
            }
            Disposition::SkipPerTrackCue => {
                t.skip_per_track += 1;
                t.problems.push(format!("PER-TRACK   {}", path.display()));
            }
            Disposition::SkipArchival => {
                t.skip_archival += 1;
                t.problems.push(format!("ARCHIVAL    {}", path.display()));
            }
            Disposition::Orphaned => {
                t.orphaned += 1;
                t.problems.push(format!("ORPHANED    {}", path.display()));
            }
        }
    });

    let t = tally.into_inner().unwrap();
    let elapsed = began.elapsed();

    println!("cue sheets found      {found}");
    println!();
    println!("  indexable           {}", t.index);
    println!("  skipped: per-track  {}", t.skip_per_track);
    println!("  skipped: archival   {}", t.skip_archival);
    println!("  orphaned            {}", t.orphaned);
    println!("  unreadable          {}", t.unreadable);
    println!();
    println!("  virtual tracks      {}", t.tracks);
    println!("  multi-FILE sheets   {}", t.multi_file);
    println!("  non-UTF-8 sheets    {}", t.non_utf8);
    println!("  sheets w/ warnings  {}", t.with_warnings);
    println!();
    println!("FILE resolution:");
    println!("  exact               {}", t.exact);
    println!("  case-insensitive    {}", t.case_insensitive);
    println!("  unicode-normalised  {}", t.normalised);
    println!("  extension-swapped   {}", t.ext_swapped);
    println!();
    println!("encodings:");
    for (enc, n) in &t.encodings {
        println!("  {enc:<18}  {n}");
    }
    println!();
    println!("parsed in {:.2}s", elapsed.as_secs_f64());

    if verbose_list && !t.problems.is_empty() {
        println!();
        let mut problems = t.problems;
        problems.sort();
        for p in problems {
            println!("{p}");
        }
    }
    Ok(())
}

/// Open a library on another machine and play it.
///
/// Two things cross the link and they are treated completely differently. The
/// index is copied once, because it is small and because every browse and
/// search afterwards then costs nothing. The audio is never copied: it is read
/// as it plays, so starting a track does not mean waiting for a file.
fn cmd_remote(host: Option<String>, root: Option<String>, refresh: bool) -> Result<()> {
    let cfg = config::Config::load()?;
    let host = host
        .or_else(|| cfg.remote.host.clone())
        .context("no host given -- pass one, or set [remote] host in the config")?;
    // `~` is expanded on the far machine, by it, because there is no shell
    // here and no way for this one to know what it means there.
    let root = root
        .or_else(|| cfg.remote.root.clone())
        .unwrap_or_else(|| "~/Music".to_string());

    eprintln!("connecting to {host}...");
    let lib = remote::Library::connect(&host, &root, cfg.remote.readahead_mb)?;
    eprintln!("connected to {}:{}", lib.host(), lib.root());

    if refresh {
        // Drop the stamp rather than the database: if the fetch then fails,
        // what is in hand is still a working index.
        if let Ok(local) = remote::index::local_copy(lib.host()) {
            let mut stamp = local.into_os_string();
            stamp.push(".stamp");
            let _ = std::fs::remove_file(PathBuf::from(stamp));
        }
    }
    let index = remote::index::sync(&lib)?;

    let vfs = std::sync::Arc::new(vfs::Vfs::Remote(std::sync::Arc::new(lib)));
    let (_root, items) = build_queue(&cfg, None, &index)?;
    if items.is_empty() {
        anyhow::bail!("{host} has an index but no playable tracks in it");
    }

    let graphics = ui::graphics::probe_if_tty(ui::graphics::Mode::parse(&cfg.ui.graphics));
    let buttons = ui::graphics::Buttons::parse(&cfg.ui.buttons);
    ui::graphics::log_capabilities(&graphics, buttons);
    let mut app = ui::app::App::on(vfs, items, &cfg)?;
    app.set_graphics(graphics);
    app.set_buttons_mode(buttons);
    app.run()
}

fn index_path() -> Result<PathBuf> {
    paths::index_file()
}

fn cmd_scan(root: Option<PathBuf>, force: bool) -> Result<()> {
    // Running the player takes no arguments, so neither should rescanning what
    // it plays. An explicit root still wins, for scanning one corner of a
    // library or a second one somewhere else.
    let cfg = crate::config::Config::load()?;
    let (root, remember) = match root {
        // Told where to look, and nothing has said before: remember it, or the
        // player still has no library after a scan that plainly worked. The
        // error this replaces recommended exactly this sequence and then left
        // the listener no better off.
        Some(r) => {
            let remember = cfg.library_root.is_none();
            (r, remember)
        }
        None => (cfg.require_library_root()?, false),
    };
    let path = index_path()?;
    let mut db = library::db::Db::open(&path)?;
    println!("index  {}", path.display());
    println!("root   {}", root.display());
    println!("scanning…");

    let stats = library::scan::scan(&mut db, &root, &library::scan::ScanOptions { force })?;

    if remember {
        let path = crate::paths::config_file()?;
        let _ = crate::config::Config::write_template();
        match crate::config::edit::set(
            &path,
            crate::config::edit::ROOT,
            "library_root",
            &crate::config::edit::Value::Str(root.display().to_string()),
        ) {
            Ok(()) => println!("remembered  library_root in {}", path.display()),
            Err(e) => eprintln!("could not remember library_root: {e}"),
        }
    }

    println!();
    println!("  files seen        {}", stats.files_seen);
    println!("    audio           {}", stats.audio_files);
    println!("    cue             {}", stats.cue_files);
    println!("    images          {}", stats.image_files);
    println!("  unchanged         {}", stats.unchanged);
    println!("  tags read         {}", stats.tagged);
    println!("  tag failures      {}", stats.tag_errors);
    println!();
    println!("  tracks written    {}", stats.tracks_inserted);
    println!("  cue virtual       {}", stats.cue_tracks);
    println!("  backing hidden    {}", stats.hidden_backing);
    println!("  removed (gone)    {}", stats.removed);
    println!();
    println!("  total in index    {}", db.track_count()?);
    println!("  scanned in        {:.1}s", stats.elapsed_secs);
    Ok(())
}

fn pick_import_directory(initial: Option<&Path>) -> Result<Option<PathBuf>> {
    let temp = tempfile::tempdir()?;
    let output = temp.path().join("selection");
    // Playtronics can put the Starport wrapper ahead of the user's native picker.
    let executable = std::env::var_os("HOME")
        .map(PathBuf::from)
        .map(|home| home.join(".local/bin/starfold"))
        .filter(|path| path.is_file())
        .unwrap_or_else(|| "starfold".into());
    let status = std::process::Command::new(executable)
        .args(initial.filter(|dir| dir.is_dir()))
        .env("PT_PICKER_OUTPUT", &output)
        .env("PT_PICK_DIRECTORY", "1")
        .env_remove("PT_SAVE_NAME")
        .env_remove("PT_PICK_MULTIPLE")
        .status()
        .context(
            "cannot start starfold — install STAR/FOLD or pass a directory to staramp import",
        )?;
    anyhow::ensure!(status.success(), "STAR/FOLD exited with {status}");
    read_import_selection(&output)
}

fn read_import_selection(output: &Path) -> Result<Option<PathBuf>> {
    let text = match std::fs::read_to_string(output) {
        Ok(text) => text,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.into()),
    };
    let path = PathBuf::from(text.strip_suffix('\n').unwrap_or(&text));
    anyhow::ensure!(
        text.lines().count() == 1 && path.is_absolute() && path.is_dir(),
        "expected one existing directory from STAR/FOLD"
    );
    Ok(Some(path))
}

fn cmd_import_mode(
    staging: Option<PathBuf>,
    quarantine: Option<PathBuf>,
    presenter: Presenter<'_>,
) -> Result<()> {
    let cfg = config::Config::load()?;
    let library = cfg.require_library_root()?;
    let staging = staging.or(cfg.imports.staging_root.clone()).context(
        "no staging root configured — pass it to `staramp import` or set [imports] staging_root",
    )?;
    let quarantine = quarantine
        .or(cfg.imports.quarantine_root.clone())
        .unwrap_or_else(|| default_import_quarantine(&staging));

    // Only reviewers share imports.sqlite and move staging folders.
    let lease = std::fs::File::options()
        .create(true)
        .append(true)
        .open(paths::import_index_file()?.with_extension("lock"))?;
    lease
        .try_lock()
        .context("another STAR/AMP import review is active")?;

    eprintln!("scanning staging library at {}…", staging.display());
    let mut albums = library::import::discover(&staging, &library)?;
    anyhow::ensure!(
        !albums.is_empty(),
        "no albums found in {}",
        staging.display()
    );
    let items = albums
        .iter_mut()
        .flat_map(|album| {
            let date = album.date_seconds;
            let year = date.map(epoch_year).map(i64::from);
            album.tracks.iter_mut().map(move |track| {
                track.timeline_date = date;
                track.timeline_year = year;
                track.clone()
            })
        })
        .collect();

    let graphics = ui::graphics::probe_if_tty(ui::graphics::Mode::parse(
        if !matches!(presenter, Presenter::Cells) {
            "off"
        } else {
            &cfg.ui.graphics
        },
    ));
    let buttons = ui::graphics::Buttons::parse(&cfg.ui.buttons);
    let mut app = ui::app::App::new_import(staging.clone(), items, &cfg)?;
    app.set_graphics(graphics);
    app.set_buttons_mode(buttons);
    app.set_import_mode(staging, library, quarantine, albums);
    presenter.run(&mut app)
}

fn default_import_quarantine(staging: &Path) -> PathBuf {
    let name = staging
        .file_name()
        .filter(|name| !name.is_empty())
        .map(|name| format!("{}-rejected", name.to_string_lossy()))
        .unwrap_or_else(|| "staramp-rejected".into());
    staging
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .join(name)
}

#[allow(dead_code)]
fn cmd_import_repl(staging: Option<PathBuf>, quarantine: Option<PathBuf>) -> Result<()> {
    use std::io::Write;

    let cfg = config::Config::load()?;
    let library = cfg.require_library_root()?;
    let staging = staging.or(cfg.imports.staging_root.clone()).context(
        "no staging root configured — pass it to `staramp import` or set [imports] staging_root",
    )?;
    let quarantine = quarantine.or(cfg.imports.quarantine_root.clone()).context(
        "no quarantine root configured — pass --quarantine or set [imports] quarantine_root",
    )?;
    let mut filter = String::new();

    loop {
        println!("scanning staging library…");
        let albums = library::import::discover(&staging, &library)?;
        let shown: Vec<usize> = albums
            .iter()
            .enumerate()
            .filter(|(_, album)| {
                filter.is_empty()
                    || format!(
                        "{} {} {}",
                        album.artist,
                        album.title,
                        album.source_rel.display()
                    )
                    .to_lowercase()
                    .contains(&filter.to_lowercase())
            })
            .map(|(index, _)| index)
            .collect();
        println!();
        println!(
            "IMPORT · {} albums · oldest first{}",
            shown.len(),
            if filter.is_empty() {
                String::new()
            } else {
                format!(" · /{filter}")
            }
        );
        for (row, &index) in shown.iter().enumerate() {
            let album = &albums[index];
            let date = album
                .date_seconds
                .map(epoch_year)
                .map(|year| year.to_string())
                .unwrap_or_else(|| "????".into());
            let conflict = if album.existing.is_empty() {
                ""
            } else {
                "  [EXISTS]"
            };
            println!(
                "{:>4}. {date} · {} — {} · {} tracks{conflict}",
                row + 1,
                album.artist,
                album.title,
                album.tracks.len()
            );
        }
        println!();
        println!("p N audition · i N import · r N reject · / words filter · q quit");
        print!("> ");
        std::io::stdout().flush()?;
        let mut line = String::new();
        if std::io::stdin().read_line(&mut line)? == 0 {
            return Ok(());
        }
        let line = line.trim();
        if line.eq_ignore_ascii_case("q") {
            return Ok(());
        }
        if let Some(words) = line.strip_prefix('/') {
            filter = words.trim().to_string();
            continue;
        }
        let mut words = line.split_whitespace();
        let Some(command) = words.next() else {
            continue;
        };
        let Some(row) = words.next().and_then(|word| word.parse::<usize>().ok()) else {
            eprintln!("choose an album number");
            continue;
        };
        let Some(&index) = row.checked_sub(1).and_then(|row| shown.get(row)) else {
            eprintln!("album number is outside the displayed list");
            continue;
        };
        let album = &albums[index];
        match command.to_ascii_lowercase().as_str() {
            "p" => audition_import_album(&staging, album, &cfg)?,
            "r" => {
                if !confirm(&format!(
                    "move {} — {} to quarantine",
                    album.artist, album.title
                ))? {
                    continue;
                }
                let moved = library::import::reject(&staging, &library, &quarantine, album)?;
                println!("quarantined at {}", moved.display());
            }
            "i" => {
                let artist_dir = choose_import_artist(album, &library)?;
                let conflict = if album.existing.is_empty()
                    && !artist_dir
                        .join(album.source_rel.file_name().unwrap_or_default())
                        .exists()
                {
                    library::import::Conflict::Beside
                } else {
                    println!("An apparent version of this album already exists:");
                    for path in &album.existing {
                        println!("  {}", path.display());
                    }
                    println!(
                        "b import beside it · x replace it (old copy is quarantined) · c cancel"
                    );
                    print!("> ");
                    std::io::stdout().flush()?;
                    let mut answer = String::new();
                    std::io::stdin().read_line(&mut answer)?;
                    match answer.trim().to_ascii_lowercase().as_str() {
                        "b" => library::import::Conflict::Beside,
                        "x" => library::import::Conflict::Replace,
                        _ => continue,
                    }
                };
                if !confirm(&format!(
                    "import {} — {} into {}",
                    album.artist,
                    album.title,
                    artist_dir.display()
                ))? {
                    continue;
                }
                println!("copying and verifying…");
                let done = library::import::import(
                    &staging,
                    &library,
                    &quarantine,
                    album,
                    &artist_dir,
                    conflict,
                )?;
                println!(
                    "imported {} tracks at {}",
                    done.tracks,
                    done.destination.display()
                );
            }
            _ => eprintln!("unknown command {command:?}"),
        }
    }
}

fn choose_import_artist(album: &library::import::Album, root: &Path) -> Result<PathBuf> {
    use std::io::Write;
    if album.artist_candidates.is_empty() {
        let safe = album.artist.replace(['/', '\\'], "_");
        return Ok(root.join(safe));
    }
    println!("Artist directory candidates:");
    for (index, path) in album.artist_candidates.iter().enumerate() {
        println!("  {}. {}", index + 1, path.display());
    }
    println!(
        "  n. create {}/{}",
        root.display(),
        album.artist.replace(['/', '\\'], "_")
    );
    print!("> ");
    std::io::stdout().flush()?;
    let mut answer = String::new();
    std::io::stdin().read_line(&mut answer)?;
    if answer.trim().eq_ignore_ascii_case("n") {
        return Ok(root.join(album.artist.replace(['/', '\\'], "_")));
    }
    let chosen = answer
        .trim()
        .parse::<usize>()
        .ok()
        .and_then(|n| n.checked_sub(1))
        .and_then(|n| album.artist_candidates.get(n))
        .cloned();
    chosen.context("no artist directory selected")
}

fn audition_import_album(
    staging: &Path,
    album: &library::import::Album,
    cfg: &config::Config,
) -> Result<()> {
    let graphics = ui::graphics::probe_if_tty(ui::graphics::Mode::parse(&cfg.ui.graphics));
    let buttons = ui::graphics::Buttons::parse(&cfg.ui.buttons);
    let mut app = ui::app::App::new_import(staging.to_path_buf(), album.tracks.clone(), cfg)?;
    app.set_graphics(graphics);
    app.set_buttons_mode(buttons);
    app.set_source_playlist(None);
    app.run()
}

fn confirm(question: &str) -> Result<bool> {
    use std::io::Write;
    print!("{question}? [y/N] ");
    std::io::stdout().flush()?;
    let mut answer = String::new();
    std::io::stdin().read_line(&mut answer)?;
    Ok(matches!(
        answer.trim().to_ascii_lowercase().as_str(),
        "y" | "yes"
    ))
}

fn epoch_year(seconds: i64) -> i32 {
    let days = seconds.max(0) / 86_400;
    let z = days + 719_468;
    let era = z / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let mut year = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let month = (5 * doy + 2) / 153 + 3;
    year += i64::from(month > 12);
    year as i32
}

fn cmd_search(query: String, limit: usize) -> Result<()> {
    let db = library::db::Db::open_readonly(&index_path()?)?;
    let mut stmt = db.conn.prepare(
        "SELECT t.artist, t.album, t.title, t.duration_ms, t.codec, t.uri
         FROM track_fts f
         JOIN track t ON t.id = f.rowid
         WHERE track_fts MATCH ?1 AND t.hidden = 0
         ORDER BY rank
         LIMIT ?2",
    )?;
    let rows = stmt.query_map(rusqlite::params![query, limit as i64], |r| {
        Ok((
            r.get::<_, Option<String>>(0)?,
            r.get::<_, Option<String>>(1)?,
            r.get::<_, Option<String>>(2)?,
            r.get::<_, Option<i64>>(3)?,
            r.get::<_, String>(4)?,
            r.get::<_, String>(5)?,
        ))
    })?;

    let mut n = 0;
    for row in rows.flatten() {
        let (artist, album, title, dur, codec, _uri) = row;
        let d = dur.unwrap_or(0) / 1000;
        println!(
            "{:<28} {:<34} {:<38} {:>3}:{:02}  {}",
            truncate(artist.as_deref().unwrap_or("-"), 28),
            truncate(album.as_deref().unwrap_or("-"), 34),
            truncate(title.as_deref().unwrap_or("-"), 38),
            d / 60,
            d % 60,
            codec,
        );
        n += 1;
    }
    if n == 0 {
        println!("no matches");
    }
    Ok(())
}

/// Shorten for a column, and strip anything that would drive the terminal.
///
/// Both at once on purpose: every caller is printing text out of a tag or a
/// playlist, and forgetting the second half is exactly the mistake this exists
/// to prevent. See [`util::printable`]. The shortening itself is
/// `starcore::text::truncate`, which measures the display width rather than
/// the character count -- a CJK title counted by character alone claims half
/// the columns it actually draws.
fn truncate(s: &str, n: usize) -> String {
    starcore::text::truncate(&util::printable(s), n)
}

fn cmd_stats() -> Result<()> {
    let db = library::db::Db::open_readonly(&index_path()?)?;
    let q = |sql: &str| -> Result<i64> { Ok(db.conn.query_row(sql, [], |r| r.get(0))?) };
    println!("tracks            {}", q("SELECT COUNT(*) FROM track")?);
    println!(
        "  visible         {}",
        q("SELECT COUNT(*) FROM track WHERE hidden = 0")?
    );
    println!(
        "  cue virtual     {}",
        q("SELECT COUNT(*) FROM track WHERE cue_file_id IS NOT NULL")?
    );
    println!(
        "  hidden backing  {}",
        q("SELECT COUNT(*) FROM track WHERE hidden = 1")?
    );
    println!("albums            {}", q("SELECT COUNT(*) FROM album")?);
    println!("files             {}", q("SELECT COUNT(*) FROM file")?);
    println!(
        "with replaygain   {}",
        q("SELECT COUNT(*) FROM track WHERE rg_source = 1")?
    );
    println!();
    println!("by codec:");
    let mut stmt = db.conn.prepare(
        "SELECT codec, COUNT(*) FROM track WHERE hidden = 0
         GROUP BY codec ORDER BY COUNT(*) DESC LIMIT 15",
    )?;
    for row in stmt
        .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))?
        .flatten()
    {
        println!("  {:<8} {}", row.0, row.1);
    }
    Ok(())
}

fn cmd_playlists(dir: PathBuf, show_missing: bool, check_roundtrip: bool) -> Result<()> {
    use playlist::m3u;
    use std::collections::HashSet;

    let db = library::db::Db::open_readonly(&index_path()?)?;
    let known: HashSet<String> = {
        let mut stmt = db.conn.prepare("SELECT uri FROM track")?;
        let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
        rows.flatten().collect()
    };
    println!("index holds {} track URIs", known.len());
    println!();

    let files = m3u::list_dir(&dir)?;
    let mut total = 0usize;
    let mut resolved = 0usize;
    let mut cue_total = 0usize;
    let mut cue_resolved = 0usize;
    let mut missing: Vec<String> = Vec::new();
    let mut roundtrip_failures = 0usize;

    println!(
        "{:<28} {:>7} {:>8} {:>7} {:>8}",
        "PLAYLIST", "ENTRIES", "RESOLVED", "CUE", "CUE OK"
    );

    for path in &files {
        let pl = m3u::read_file(path)?;
        let mut n = 0;
        let mut ok = 0;
        let mut cn = 0;
        let mut cok = 0;

        for item in &pl.items {
            n += 1;
            let uri = item.uri.to_string();
            let is_cue = item.uri.is_cue();
            if is_cue {
                cn += 1;
            }
            if known.contains(&uri) {
                ok += 1;
                if is_cue {
                    cok += 1;
                }
            } else {
                // Both halves are somebody else's text: the name is a
                // filename and the URI is a line out of an .m3u.
                missing.push(format!(
                    "{}: {}",
                    util::printable(&pl.name),
                    util::printable(&uri)
                ));
            }
        }

        if check_roundtrip {
            let original = std::fs::read(path)?;
            let (text, _) = cue::parser::decode_bytes(&original);
            let rewritten = m3u::write_string(&pl, m3u::WriteStyle::Preserve);
            // Compare against the decoded text: a legacy-encoded playlist cannot
            // round-trip byte-for-byte through a UTF-8 string, and re-encoding it
            // would be a change we did not ask for.
            if rewritten.trim_end() != text.trim_end() {
                roundtrip_failures += 1;
                println!("  !! round-trip differs: {}", pl.name);
            }
        }

        total += n;
        resolved += ok;
        cue_total += cn;
        cue_resolved += cok;

        let pct = ok
            .checked_mul(100)
            .and_then(|v| v.checked_div(n))
            .unwrap_or(100);
        println!(
            "{:<28} {:>7} {:>7}{} {:>7} {:>8}",
            truncate(&pl.name, 28),
            n,
            ok,
            if pct == 100 { " " } else { "*" },
            cn,
            cok
        );
    }

    println!();
    println!("playlists            {}", files.len());
    println!(
        "entries              {total}  resolved {resolved} ({:.1}%)",
        if total > 0 {
            resolved as f64 * 100.0 / total as f64
        } else {
            0.0
        }
    );
    println!(
        "cue virtual tracks   {cue_total}  resolved {cue_resolved} ({:.1}%)",
        if cue_total > 0 {
            cue_resolved as f64 * 100.0 / cue_total as f64
        } else {
            0.0
        }
    );
    println!("unresolved           {}", total - resolved);
    if check_roundtrip {
        println!("round-trip failures  {roundtrip_failures}");
    }

    if show_missing {
        println!();
        missing.sort();
        for m in missing.iter().take(200) {
            println!("  {m}");
        }
        if missing.len() > 200 {
            println!("  … and {} more", missing.len() - 200);
        }
    }
    Ok(())
}

/// Build a queue from a playlist file, a directory, or the index.
fn build_queue(
    cfg: &config::Config,
    target: Option<&Path>,
    index: &Path,
) -> Result<(PathBuf, Vec<playlist::queue::QueueItem>)> {
    use playlist::queue::QueueItem;
    use playlist::uri::TrackUri;

    let root = cfg
        .library_root
        .clone()
        .or_else(|| target.and_then(|t| t.is_dir().then(|| t.to_path_buf())))
        .unwrap_or_else(|| PathBuf::from("/"));

    // A playlist file: take it verbatim, unresolved entries included. Any
    // other file is a one-track queue, which is what file managers need when
    // they hand the UI an album track directly.
    if let Some(t) = target {
        if t.is_file() {
            let is_playlist = matches!(
                t.extension()
                    .and_then(|x| x.to_str())
                    .map(|x| x.to_ascii_lowercase())
                    .as_deref(),
                Some("m3u" | "m3u8")
            );
            if !is_playlist {
                let parent = t.parent().unwrap_or_else(|| Path::new("/"));
                let name = t.file_name().ok_or_else(|| {
                    anyhow::anyhow!("audio path has no file name: {}", t.display())
                })?;
                let root = parent.to_path_buf();
                let mut items = vec![QueueItem::new(TrackUri::File {
                    rel_path: name.to_string_lossy().into_owned(),
                })];
                enrich_local_queue(&mut items, &root, cfg.library_root.as_deref(), index);
                return Ok((root, items));
            }
            let pl = playlist::m3u::read_file(t)?;
            let mut items: Vec<QueueItem> = pl
                .items
                .into_iter()
                .map(|i| {
                    let mut q = QueueItem::new(i.uri);
                    q.title = i.ext_title;
                    q.duration_secs = i.ext_duration_secs;
                    q
                })
                .collect();
            // Bare MPD playlists carry no metadata at all, so without this the
            // list is a wall of file paths. Anything still unknown afterwards
            // is genuinely not in the library, and is marked unplayable rather
            // than silently dropped.
            enrich_from_index(&mut items);
            return Ok((root, items));
        }
        if t.is_dir() {
            let mut items = Vec::new();
            for e in ignore::WalkBuilder::new(t).hidden(false).build().flatten() {
                let p = e.path();
                if !p.is_file() {
                    continue;
                }
                if matches!(
                    p.extension()
                        .and_then(|x| x.to_str())
                        .map(|x| x.to_ascii_lowercase())
                        .as_deref(),
                    Some(
                        "flac"
                            | "mp3"
                            | "ogg"
                            | "m4a"
                            | "ape"
                            | "wv"
                            | "mpc"
                            | "dsf"
                            | "aif"
                            | "aiff"
                            | "wav"
                            | "opus"
                    )
                ) {
                    // Relative to the directory that was opened, so the
                    // queue holds library URIs like every other queue does
                    // rather than absolute paths with a root of `/`. It also
                    // reads better: one album's worth of file names instead
                    // of the same long prefix on every row.
                    let rel = p.strip_prefix(t).unwrap_or(p);
                    items.push(QueueItem::new(TrackUri::File {
                        rel_path: rel.to_string_lossy().into_owned(),
                    }));
                }
            }
            items.sort_by_key(|a| a.uri.to_string());
            enrich_local_queue(&mut items, t, cfg.library_root.as_deref(), index);
            return Ok((t.to_path_buf(), items));
        }
    }

    // Otherwise: everything the index knows.
    let items = library_queue(index)?;
    Ok((root, items))
}

/// A folder opened directly is playable without a scan. Prefer indexed tags
/// for files in that library, otherwise read the files' own metadata. Keep
/// root-relative URIs unchanged for decoding and file actions.
fn enrich_local_queue(
    items: &mut [playlist::queue::QueueItem],
    root: &Path,
    library_root: Option<&Path>,
    index: &Path,
) {
    let db = index
        .exists()
        .then(|| library::db::Db::open_readonly(index).ok())
        .flatten();
    let mut query = db.as_ref().and_then(|db| {
        db.conn
            .prepare(&format!("{META_SELECT} WHERE t.uri = ?1"))
            .ok()
    });
    let root = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
    let library_root = library_root.map(|p| p.canonicalize().unwrap_or_else(|_| p.to_path_buf()));
    for item in items {
        let playlist::uri::TrackUri::File { rel_path } = &item.uri else {
            continue;
        };
        let path = root.join(rel_path);
        let indexed = library_root
            .as_ref()
            .and_then(|root| path.strip_prefix(root).ok())
            .and_then(|rel| {
                query
                    .as_mut()?
                    .query_row([rel.to_string_lossy().as_ref()], read_meta)
                    .ok()
            });
        if let Some((_, meta)) = indexed {
            meta.fill(item);
        } else if let Ok(tags) = library::tags::read(&path) {
            TrackMeta {
                title: tags.title,
                artist: tags.artist,
                album_artist: tags.album_artist,
                album: tags.album,
                year: tags.year.map(i64::from),
                disc_no: tags.disc_no,
                track_no: tags.track_no,
                duration_ms: tags.duration_ms.and_then(|ms| i64::try_from(ms).ok()),
                rg: audio::dsp::gain::ReplayGain {
                    track_gain_db: tags.rg_track_gain,
                    track_peak: tags.rg_track_peak,
                    album_gain_db: tags.rg_album_gain,
                    album_peak: tags.rg_album_peak,
                },
            }
            .fill(item);
        }
        let (artist, title) = library::tags::from_filename(&path);
        if item.artist.is_none() {
            item.artist = artist;
        }
        if item.title.is_none() {
            item.title = title;
        }
    }
}

/// The whole library, in album order: what the player opens on when nothing
/// else was asked for, and what `L` in the playlist gets back to.
///
/// The whole library, not a slice of it: a cap of five thousand quietly
/// dropped the records past Q on a large collection, and nothing said so.
///
/// Rips of one record stay together: the folder sorts before the disc and
/// track, or seven copies of an album interleave track by track. The folder
/// is the URI up to its last slash -- `rtrim` with the URI's own non-slash
/// characters as the set strips the file name and stops at the slash, which
/// is SQLite's way of spelling `dirname`. Tracks without a number come after
/// the numbered ones, by name.
///
/// One song, one row: a per-track cue sheet indexes each song twice, as the
/// file and as the sheet's track over that same file, and the queue showed
/// both -- every song of such an album twice over, one green. The browser's
/// rule picks one of each pair; see `browse::CANONICAL`.
pub fn library_queue(index: &Path) -> Result<Vec<playlist::queue::QueueItem>> {
    use playlist::queue::QueueItem;
    use playlist::uri::TrackUri;

    let db = library::db::Db::open_readonly(index)?;
    let mut stmt = db.conn.prepare(&format!(
        "{META_SELECT}
         WHERE {canonical}
         ORDER BY t.album_artist, t.album,
                  rtrim(t.uri, replace(t.uri, '/', '')),
                  t.disc_no, t.track_no IS NULL, t.track_no, t.uri",
        canonical = library::browse::CANONICAL,
    ))?;
    let rows = stmt.query_map([], read_meta)?;
    Ok(rows
        .flatten()
        .map(|(uri, meta)| {
            let mut q = QueueItem::new(TrackUri::parse(&uri));
            meta.fill(&mut q);
            q
        })
        .collect())
}

/// What the index knows about a track, beyond its URI.
///
/// A struct rather than a tuple because there are eight of them and they are
/// mostly `Option<String>`: a tuple of that shape lets two fields swap places
/// silently, and the compiler would have nothing to say about it.
#[derive(Debug, Default, Clone)]
struct TrackMeta {
    artist: Option<String>,
    album_artist: Option<String>,
    title: Option<String>,
    album: Option<String>,
    year: Option<i64>,
    disc_no: Option<u32>,
    track_no: Option<u32>,
    duration_ms: Option<i64>,
    rg: crate::audio::dsp::gain::ReplayGain,
}

/// The columns [`read_meta`] expects, in the order it expects them, and the
/// join that makes one of them answerable.
///
/// A cue virtual track carries no year of its own -- not one of the 10,840 in
/// the reference library does -- so it is taken from the audio file underneath
/// it, which is the same file and the same record. `album_for_uri` in
/// `library::db` does the same thing for the same reason. For an ordinary
/// track the join finds the row itself and the coalesce changes nothing.
///
/// Callers append their own `WHERE` and `ORDER BY`, qualified with `t.`.
/// Shared, so the two queries that build a queue cannot drift apart.
const META_SELECT: &str = "SELECT t.uri, t.artist, t.album_artist, t.title, t.album,
                                  COALESCE(t.year, b.year), t.disc_no, t.track_no, t.duration_ms,
                                  COALESCE(t.rg_track_gain, b.rg_track_gain),
                                  COALESCE(t.rg_track_peak, b.rg_track_peak),
                                  COALESCE(t.rg_album_gain, b.rg_album_gain),
                                  COALESCE(t.rg_album_peak, b.rg_album_peak)
                             FROM track t
                             LEFT JOIN track b
                                    ON b.file_id = t.file_id AND b.cue_ordinal IS NULL";

fn read_meta(r: &rusqlite::Row) -> rusqlite::Result<(String, TrackMeta)> {
    // Small counts stored as signed integers. Anything that does not fit is
    // not a disc number, so it is dropped rather than wrapped.
    let count = |v: Option<i64>| v.and_then(|v| u32::try_from(v).ok());
    Ok((
        r.get(0)?,
        TrackMeta {
            artist: r.get(1)?,
            album_artist: r.get(2)?,
            title: r.get(3)?,
            album: r.get(4)?,
            year: r.get(5)?,
            disc_no: count(r.get(6)?),
            track_no: count(r.get(7)?),
            duration_ms: r.get(8)?,
            // Through the same backing-file join the year uses: a cue virtual
            // track carries no tags of its own, so its gain is the file's.
            rg: crate::audio::dsp::gain::ReplayGain {
                track_gain_db: r.get::<_, Option<f64>>(9)?.map(|v| v as f32),
                track_peak: r.get::<_, Option<f64>>(10)?.map(|v| v as f32),
                album_gain_db: r.get::<_, Option<f64>>(11)?.map(|v| v as f32),
                album_peak: r.get::<_, Option<f64>>(12)?.map(|v| v as f32),
            },
        },
    ))
}

impl TrackMeta {
    /// Fill in whatever the item is not already carrying.
    ///
    /// The playlist's own `#EXTINF` wins where it has an answer: it is what the
    /// person curating the file wrote down.
    fn fill(&self, item: &mut playlist::queue::QueueItem) {
        // Not fill-if-absent like the rest: a playlist cannot carry ReplayGain,
        // so the index is the only source and always the better answer.
        item.rg = self.rg;
        if item.title.is_none() {
            item.title = self.title.clone();
        }
        if item.artist.is_none() {
            item.artist = self.artist.clone();
        }
        if item.album.is_none() {
            item.album = self.album.clone();
        }
        if item.album_artist.is_none() {
            item.album_artist = self.album_artist.clone();
        }
        if item.year.is_none() {
            item.year = self.year;
        }
        if item.disc_no.is_none() {
            item.disc_no = self.disc_no;
        }
        if item.track_no.is_none() {
            item.track_no = self.track_no;
        }
        if item.duration_secs.is_none() {
            item.duration_secs = self.duration_ms.map(|d| d / 1000);
        }
    }
}

/// Fill in what the index knows, and flag what it has never heard of.
fn enrich_from_index(items: &mut [playlist::queue::QueueItem]) {
    use std::collections::HashMap;

    // Whatever the index can or cannot say, a line that is not a library path
    // is not playable. Every early return below leaves the rest of the list
    // alone, so this has to come first rather than at the end.
    for item in items.iter_mut() {
        if !item.uri.is_library_relative() {
            item.unplayable = true;
        }
    }

    let Ok(path) = index_path() else { return };
    let Ok(db) = library::db::Db::open_readonly(&path) else {
        return;
    };
    let Ok(mut stmt) = db.conn.prepare(META_SELECT) else {
        return;
    };
    let Ok(rows) = stmt.query_map([], read_meta) else {
        return;
    };

    let meta: HashMap<String, TrackMeta> = rows.flatten().collect();

    for item in items {
        match meta.get(&item.uri.to_string()) {
            Some(m) => m.fill(item),
            None => item.unplayable = true,
        }
    }
}

/// Enumerate the configured playlist directory, counting what resolves.
///
/// Cheap enough to do at startup: one pass over the index URIs, then a read of
/// each playlist file.
pub fn scan_playlist_dir(dir: &Path) -> Vec<ui::panels::picker::PlaylistEntry> {
    use std::collections::HashSet;

    let known: HashSet<String> = index_path()
        .ok()
        .and_then(|p| library::db::Db::open_readonly(&p).ok())
        .and_then(|db| {
            let mut stmt = db.conn.prepare("SELECT uri FROM track").ok()?;
            let rows = stmt.query_map([], |r| r.get::<_, String>(0)).ok()?;
            Some(rows.flatten().collect())
        })
        .unwrap_or_default();

    let mut out = Vec::new();
    for path in playlist::m3u::list_dir(dir).unwrap_or_default() {
        let Ok(pl) = playlist::m3u::read_file(&path) else {
            continue;
        };
        // An empty playlist file is not worth offering.
        if pl.items.is_empty() {
            continue;
        }
        let missing = if known.is_empty() {
            0
        } else {
            pl.items
                .iter()
                .filter(|i| !known.contains(&i.uri.to_string()))
                .count()
        };
        out.push(ui::panels::picker::PlaylistEntry {
            name: pl.name.clone(),
            path,
            tracks: pl.items.len(),
            missing,
        });
    }
    out.sort_by_key(|e| e.name.to_lowercase());
    out
}

/// Load one playlist file into queue items, enriched from the index.
pub fn load_playlist(path: &Path) -> Result<Vec<playlist::queue::QueueItem>> {
    use playlist::queue::QueueItem;
    let pl = playlist::m3u::read_file(path)?;
    let mut items: Vec<QueueItem> = pl
        .items
        .into_iter()
        .map(|i| {
            let mut q = QueueItem::new(i.uri);
            q.title = i.ext_title;
            q.duration_secs = i.ext_duration_secs;
            q
        })
        .collect();
    enrich_from_index(&mut items);
    Ok(items)
}

fn cmd_art(cmd: ArtCmd) -> Result<()> {
    match cmd {
        ArtCmd::Retry => {
            let n = library::remote::forget_all(&paths::cache_dir()?)?;
            match n {
                0 => println!("nothing was being remembered as coverless"),
                1 => println!("1 album will be looked up again"),
                n => println!("{n} albums will be looked up again"),
            }
            Ok(())
        }
    }
}

fn cmd_tui(target: Option<PathBuf>, graphics_override: Option<String>) -> Result<()> {
    cmd_tui_mode(target, graphics_override, Presenter::Cells)
}

#[derive(Clone, Copy)]
enum Presenter<'a> {
    Cells,
    Session(&'a str),
    #[cfg(feature = "native-window")]
    Window {
        reduced_motion: bool,
        dock: bool,
    },
}
impl Presenter<'_> {
    fn run(self, app: &mut ui::app::App) -> Result<()> {
        match self {
            Self::Cells => app.run(),
            #[cfg(feature = "terminal-graphics")]
            Self::Session(name) => app.run_graphical(name),
            #[cfg(not(feature = "terminal-graphics"))]
            Self::Session(_) => unreachable!(),
            #[cfg(feature = "native-window")]
            Self::Window {
                reduced_motion,
                dock,
            } => app.run_window(reduced_motion, dock),
        }
    }
}

fn cmd_tui_mode(
    target: Option<PathBuf>,
    graphics_override: Option<String>,
    presenter: Presenter<'_>,
) -> Result<()> {
    let mut cfg = config::Config::load().unwrap_or_default();

    // Before anything touches the terminal. Detecting a graphics protocol
    // means writing a query and reading the answer off stdin, and once the app
    // has the keyboard that answer arrives as keystrokes.
    let graphics_mode = graphics_override.as_deref().unwrap_or(&cfg.ui.graphics);
    let graphics = if matches!(presenter, Presenter::Cells) {
        ui::graphics::probe_if_tty(ui::graphics::Mode::parse(graphics_mode))
    } else {
        ui::graphics::Graphics::disabled()
    };
    let buttons = ui::graphics::Buttons::parse(&cfg.ui.buttons);
    ui::graphics::log_capabilities(&graphics, buttons);

    // Another instance already owns the audio device. Rather than fighting it
    // for the sound card, mirror it: render its state and forward every key.
    //
    // Two questions, in order: is somebody already leading, and if not, can we
    // take the lead ourselves? Asking the second is what closes the gap
    // between them -- two windows opened together can both find no leader, and
    // exactly one can then win the lease. The loser asks again, by which time
    // the winner is listening.
    let joined = mirror::Mirror::connect().or_else(|| {
        if ipc::socket_path().is_ok_and(|p| ipc::claim_session(&p)) {
            None
        } else {
            mirror::Mirror::connect()
        }
    });
    if let Some(m) = joined {
        let player_root = cfg
            .library_root
            .clone()
            .unwrap_or_else(|| PathBuf::from("/"));
        let mut app = ui::app::App::mirroring(player_root, &cfg)?;
        let _media = media::desktop::watch();
        app.set_graphics(graphics);
        app.set_buttons_mode(buttons);
        app.set_mirror(m);
        // A playlist was named and something is already playing. Neither
        // guess: the argument used to be dropped in silence here, and
        // demanding a flag would mean knowing there was a session to join
        // before typing the command that finds out.
        if let Some(t) = target.as_ref().filter(|t| t.is_file()) {
            app.ask_about(t.clone());
        }
        return presenter.run(&mut app);
    }

    // A fresh install has no index to open read-only. Ask for the library
    // before starting the player, and leave a non-interactive launch with
    // actionable instructions instead of a SQLite error.
    let index = index_path()?;
    let first_run = matches!(presenter, Presenter::Cells) && target.is_none() && !index.exists();
    if first_run {
        if !first_run_setup(&cfg)? {
            return Ok(());
        }
        cfg = config::Config::load()?;
    }

    audio::relay::set_compatibility(cfg.output.ssh_audio_compatibility);

    // With no argument, open on the configured playlist directory. A curated
    // playlist is a far better starting point than thirty thousand tracks in
    // album order, and it is what the playlists exist for.
    let playlists = match (&target, cfg.resolved_playlist_dir()) {
        (None, Some(dir)) => scan_playlist_dir(&dir),
        _ => Vec::new(),
    };

    let (root, items) =
        if !matches!(presenter, Presenter::Cells) && target.is_none() && !index.exists() {
            // The graphical player can open its Library and Playlist controls
            // before the first scan. Do not hide errors from an existing index.
            (
                cfg.library_root
                    .clone()
                    .unwrap_or_else(|| PathBuf::from("/")),
                Vec::new(),
            )
        } else {
            build_queue(&cfg, target.as_deref(), &index)?
        };
    if items.is_empty() && playlists.is_empty() && matches!(presenter, Presenter::Cells) {
        if first_run {
            println!(
                "No playable tracks found. Try `staramp scan <music-directory>` or open a folder with `staramp ui <folder>`."
            );
            return Ok(());
        }
        anyhow::bail!(
            "nothing to play — run `staramp scan <dir>` first, or pass a playlist or directory"
        );
    }

    let mut app = ui::app::App::new(root, items, &cfg)?;
    let _media = media::desktop::watch();
    app.set_graphics(graphics);
    app.set_buttons_mode(buttons);
    app.set_playlists(playlists);
    if let Some(t) = target.as_ref().filter(|t| t.is_file()) {
        app.set_source_playlist(Some(t.clone()));
    }
    // Only offer a resume when nothing specific was asked for -- naming a
    // playlist on the command line is a clear instruction to play that.
    if target.is_none() {
        if let Some(s) = session::Session::load() {
            app.offer_resume(s);
        }
    }
    presenter.run(&mut app)
}

#[cfg(feature = "terminal-graphics")]
fn launch_session(cli: &Cli, target: Option<PathBuf>, cells: bool) -> Result<()> {
    launch_session_with(cli, target, cells, &cli.session, cli.attach)
}

#[cfg(feature = "terminal-graphics")]
fn launch_session_with(
    cli: &Cli,
    target: Option<PathBuf>,
    cells: bool,
    name: &str,
    attach_only: bool,
) -> Result<()> {
    // Graphical launches dispatch before main's ordinary logging setup. Keep
    // renderer/connection failures in the log even when a terminal closes.
    let _frontend_log = if tracing::dispatcher::has_been_set() {
        None
    } else {
        paths::init_private_dirs();
        Some(starcore::logging::init(&paths::PATHS, cli.verbose)?)
    };
    use starcore::terminal_graphics::{
        client::{self, Launch},
        terminal_bridge,
    };
    if cli.ssh.is_none() {
        if let Some(terminal) = terminal_bridge::probe()? {
            let socket = ensure_graphical(name, target.as_deref(), attach_only)?;
            return terminal.relay_with_presentation(&socket, None, Some(cells));
        }
        // An SSH shell without a bridge attaches like a local terminal: it
        // mirrors the running player session, or starts one, and the audio
        // plays on this machine. starcore keeps audio off an unbridged remote
        // frontend, so every attached window controls the same playback.
    }
    paths::init_private_dirs();
    let result = client::run_with_preference(
        Launch {
            executable: if cli.ssh.is_some() {
                cli.remote_executable.clone()
            } else {
                std::env::current_exe()?.to_string_lossy().into_owned()
            },
            host: cli.ssh.clone(),
            ssh_config: cli.ssh_config.clone(),
            session: name.into(),
            directory: target.map(|p| p.to_string_lossy().into_owned()),
            attach_only,
            play: None,
        },
        |_| None,
        || None,
        client::PresentationOptions::default(),
        client::PresentationPreference {
            cells,
            path: paths::config_dir()?.join("presentation"),
        },
    );
    if let Err(error) = &result {
        tracing::error!(%error, "Graphical frontend failed");
    }
    result
}

#[cfg(feature = "terminal-graphics")]
fn launch_graphical_import(
    cli: &Cli,
    staging: Option<PathBuf>,
    quarantine: Option<PathBuf>,
) -> Result<()> {
    anyhow::ensure!(
        cli.ssh.is_none() && std::env::var_os("SSH_CONNECTION").is_none(),
        "graphical import reviews local albums; launch it on the machine holding the staging directory"
    );
    anyhow::ensure!(
        io::stdin().is_terminal() && io::stdout().is_terminal(),
        "an interactive terminal is required for graphical import review"
    );
    paths::init_private_dirs();
    let cfg = config::Config::load()?;
    let staging = staging.or(cfg.imports.staging_root.clone()).context(
        "no staging root configured — pass it to `staramp import` or set [imports] staging_root",
    )?;
    let quarantine = quarantine
        .or(cfg.imports.quarantine_root.clone())
        .unwrap_or_else(|| default_import_quarantine(&staging));
    let name = format!("imports-{}", std::process::id());
    let socket = starcore::terminal_graphics::session::socket_path(
        &paths::runtime_dir()?.join("graphical"),
        &name,
    )?;
    anyhow::ensure!(
        std::os::unix::net::UnixStream::connect(&socket).is_err(),
        "an import review session is already running — close it before opening another"
    );
    let logs = tempfile::tempdir()?;
    let log = logs.path().join("import-session.log");
    starcore::fs::write_private(&log, b"")?;
    let mut child = std::process::Command::new(std::env::current_exe()?)
        .args(["--graphical-server", &name, "import"])
        .arg(staging)
        .arg("--quarantine")
        .arg(quarantine)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::fs::OpenOptions::new().append(true).open(&log)?)
        .spawn()?;
    let started = Instant::now();
    loop {
        if std::os::unix::net::UnixStream::connect(&socket).is_ok() {
            break;
        }
        if let Some(status) = child.try_wait()? {
            let detail = std::fs::read_to_string(&log).unwrap_or_default();
            anyhow::bail!("Import review exited ({status}): {}", detail.trim());
        }
        if started.elapsed() >= std::time::Duration::from_secs(60) {
            let _ = child.kill();
            let _ = child.wait();
            anyhow::bail!("Import review did not become ready; see {}", log.display());
        }
        std::thread::sleep(std::time::Duration::from_millis(25));
    }
    let result = launch_session_with(cli, None, cli.cells, &name, true);
    if result.is_err() {
        let _ = child.kill();
        let _ = child.wait();
    }
    result
}

#[cfg(feature = "terminal-graphics")]
fn ensure_graphical(name: &str, target: Option<&Path>, attach_only: bool) -> Result<PathBuf> {
    use starcore::terminal_graphics::session;
    let root = paths::runtime_dir()?.join("graphical");
    let mut socket = session::socket_path(&root, name)?;
    let mut name = std::borrow::Cow::Borrowed(name);
    if std::os::unix::net::UnixStream::connect(&socket).is_ok() {
        // The session serves one window. Another window gets a session of its
        // own, whose player finds the running one and mirrors it, the way
        // several ncmpcpp clients share one mpd.
        if attach_only || !session::has_window(&root, &name) {
            return Ok(socket);
        }
        sweep_window_sessions(&root, &name);
        name = format!("{name}-{}", std::process::id()).into();
        socket = session::socket_path(&root, &name)?;
    }
    anyhow::ensure!(!attach_only, "No running player session named {name}");
    let mut child = std::process::Command::new(std::env::current_exe()?);
    child.args(["--graphical-server", &name]);
    if let Some(target) = target {
        child.arg("--directory").arg(target);
    }
    let mut child = child
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()?;
    for _ in 0..200 {
        if std::os::unix::net::UnixStream::connect(&socket).is_ok() {
            return Ok(socket);
        }
        if let Some(status) = child.try_wait()? {
            anyhow::bail!("Player session exited: {status}");
        }
        std::thread::sleep(std::time::Duration::from_millis(25));
    }
    let _ = child.kill();
    let _ = child.wait();
    anyhow::bail!("Player session did not become ready")
}
/// Remove the sockets of per-window sessions whose server is gone. A server
/// killed with its terminal leaves them behind, each under a new name.
#[cfg(feature = "terminal-graphics")]
fn sweep_window_sessions(root: &Path, name: &str) {
    let Ok(entries) = std::fs::read_dir(root) else {
        return;
    };
    let prefix = format!("{name}-");
    for entry in entries.flatten() {
        let path = entry.path();
        let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
            continue;
        };
        let window = stem
            .strip_prefix(&prefix)
            .is_some_and(|pid| !pid.is_empty() && pid.bytes().all(|b| b.is_ascii_digit()));
        if window
            && path.extension().is_some_and(|e| e == "sock")
            && std::os::unix::net::UnixStream::connect(&path).is_err()
        {
            let _ = std::fs::remove_file(path.with_extension("window"));
            let _ = std::fs::remove_file(&path);
        }
    }
}

#[cfg(feature = "terminal-graphics")]
fn graphical_relay(name: &str, target: Option<&Path>, attach_only: bool) -> Result<()> {
    starcore::terminal_graphics::session::relay(&ensure_graphical(name, target, attach_only)?)
}

fn first_run_setup(cfg: &config::Config) -> Result<bool> {
    eprintln!("Welcome to STAR/AMP. Choose a music folder to build your library index.");
    if !io::stdin().is_terminal() {
        eprintln!("Run `staramp scan <music-directory>`, then launch `staramp` again.");
        return Ok(false);
    }

    loop {
        match &cfg.library_root {
            Some(root) => eprint!("Music folder [{}] (q to quit): ", root.display()),
            None => eprint!("Music folder (q to quit): "),
        }
        io::stderr().flush()?;
        let mut answer = String::new();
        if io::stdin().read_line(&mut answer)? == 0 || answer.trim() == "q" {
            eprintln!("Run `staramp scan <music-directory>` when you're ready.");
            return Ok(false);
        }
        let typed = answer.trim().trim_matches(['\'', '"']);
        let root = if typed.is_empty() {
            match &cfg.library_root {
                Some(root) => root.clone(),
                None => {
                    eprintln!("Enter a folder, or q to quit.");
                    continue;
                }
            }
        } else if let Some(rest) = typed.strip_prefix("~/") {
            PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(rest)
        } else {
            PathBuf::from(typed)
        };
        if !root.is_dir()
            || std::fs::read_dir(&root).is_ok_and(|mut entries| entries.next().is_none())
        {
            eprintln!(
                "{} is not a populated directory. Choose another folder.",
                root.display()
            );
            continue;
        }
        cmd_scan(Some(root), false)?;
        return Ok(true);
    }
}

fn cmd_query(expr: String, count_only: bool, explain: bool) -> Result<()> {
    let parsed = match query::parser::parse(&expr) {
        Ok(q) => q,
        Err(e) => {
            // Point at the problem rather than just naming it.
            eprintln!("  {expr}");
            let (s, en) = e.span;
            let pad = expr[..s.min(expr.len())].chars().count();
            let width = expr[s.min(expr.len())..en.min(expr.len())]
                .chars()
                .count()
                .max(1);
            eprintln!("  {}{}", " ".repeat(pad), "^".repeat(width));
            eprintln!("  {e}");
            std::process::exit(1);
        }
    };

    let now = library::db::now_secs();
    let compiled = query::compile::compile(&parsed, now, count_only);

    if explain {
        println!("parsed   {parsed}");
        println!("sql      {}", compiled.sql);
        println!("params   {:?}", compiled.params);
        println!();
    }

    let db = library::db::Db::open_readonly(&index_path()?)?;
    let params: Vec<Box<dyn rusqlite::ToSql>> = compiled
        .params
        .iter()
        .map(|p| -> Box<dyn rusqlite::ToSql> {
            match p {
                query::compile::Param::Int(i) => Box::new(*i),
                query::compile::Param::Real(r) => Box::new(*r),
                query::compile::Param::Text(t) => Box::new(t.clone()),
            }
        })
        .collect();
    let refs: Vec<&dyn rusqlite::ToSql> = params.iter().map(|b| b.as_ref()).collect();

    if count_only {
        let n: i64 = db
            .conn
            .query_row(&compiled.sql, refs.as_slice(), |r| r.get(0))?;
        println!("{n}");
        return Ok(());
    }

    let mut stmt = db.conn.prepare(&compiled.sql)?;
    let ids: Vec<i64> = stmt
        .query_map(refs.as_slice(), |r| r.get::<_, i64>(0))?
        .flatten()
        .collect();

    if ids.is_empty() {
        println!("no matches");
        return Ok(());
    }

    let mut detail = db.conn.prepare(
        "SELECT artist, album, title, year, codec, duration_ms FROM track WHERE id = ?1",
    )?;
    for id in &ids {
        if let Ok((artist, album, title, year, codec, dur)) = detail.query_row([id], |r| {
            Ok((
                r.get::<_, Option<String>>(0)?,
                r.get::<_, Option<String>>(1)?,
                r.get::<_, Option<String>>(2)?,
                r.get::<_, Option<i64>>(3)?,
                r.get::<_, String>(4)?,
                r.get::<_, Option<i64>>(5)?,
            ))
        }) {
            let d = dur.unwrap_or(0) / 1000;
            println!(
                "{:<26} {:<30} {:<34} {:>4}  {:>3}:{:02}  {}",
                truncate(artist.as_deref().unwrap_or("-"), 26),
                truncate(album.as_deref().unwrap_or("-"), 30),
                truncate(title.as_deref().unwrap_or("-"), 34),
                year.map(|y| y.to_string()).unwrap_or_else(|| "-".into()),
                d / 60,
                d % 60,
                codec
            );
        }
    }
    println!();
    println!("{} tracks", ids.len());
    Ok(())
}

fn cmd_analyze(status: bool, all: bool, limit: usize) -> Result<()> {
    let config = config::Config::load()?;
    let root = config.require_library_root()?;
    let mut db = library::db::Db::open(&index_path()?)?;
    sonic::run(&root, &mut db, status, all, limit)
}

fn cmd_theme(cmd: ThemeCmd) -> Result<()> {
    match cmd {
        ThemeCmd::List => {
            let (detected, source) = theme::system::detect();
            match detected {
                Some(s) => println!(
                    "system:  {} — from {source}",
                    s.name.as_deref().unwrap_or("base16 scheme")
                ),
                None => println!("system:  not detected"),
            }
            println!();
            println!("built in:");
            for id in theme::builtin::ids() {
                let t = theme::builtin::load(id).expect("builtin must load");
                println!("  {:<18} {}", id, t.name);
            }
            let dir = paths::config_dir()?.join("themes");
            if dir.is_dir() {
                println!();
                println!("user ({}):", dir.display());
                for e in std::fs::read_dir(&dir)?.flatten() {
                    let p = e.path();
                    if p.extension().and_then(|x| x.to_str()) == Some("toml") {
                        println!(
                            "  {}",
                            p.file_stem().and_then(|s| s.to_str()).unwrap_or("?")
                        );
                    }
                }
            }
            Ok(())
        }
        ThemeCmd::Show { id } => {
            let t = load_theme(&id)?;
            println!("{} ({})", t.name, t.id);
            println!();
            let sw = |label: &str, c: theme::color::Rgb| {
                // A visible swatch beats a hex code you have to imagine.
                println!(
                    "  \x1b[48;2;{};{};{}m      \x1b[0m  {:<22} {}",
                    c.r, c.g, c.b, label, c
                );
            };
            sw("background", t.bg);
            sw("border", t.border);
            sw("border (focused)", t.border_focused);
            sw("foreground", t.fg);
            sw("dim", t.dim);
            sw("accent", t.accent);
            sw("selected row bg", t.row_selected_bg);
            sw("playing row", t.row_playing_fg);
            sw("cue virtual track", t.row_virtual_fg);
            sw("seek bar", t.seek_filled_fg);
            println!();
            print!("  analyzer ramp   ");
            for c in &t.vis_ramp {
                print!("\x1b[48;2;{};{};{}m  \x1b[0m", c.r, c.g, c.b);
            }
            println!();
            if let Some(colors) = t.led_ramp {
                print!("  LED ramp        ");
                for c in colors {
                    print!("\x1b[48;2;{};{};{}m  \x1b[0m", c.r, c.g, c.b);
                }
                println!();
            }
            print!("  peak / grid     ");
            for c in [t.vis_peak_fg, t.vis_grid_fg] {
                print!("\x1b[48;2;{};{};{}m  \x1b[0m", c.r, c.g, c.b);
            }
            println!();
            println!();
            println!(
                "  body text contrast   {:.2}:1 {}",
                t.bg.contrast(t.fg),
                if t.bg.contrast(t.fg) >= 4.5 {
                    "(AA)"
                } else {
                    "(below AA)"
                }
            );
            println!("  dim text contrast    {:.2}:1", t.bg.contrast(t.dim));
            // Chrome should be quiet; these are the numbers to check when a
            // border looks like it is competing with the content.
            println!(
                "  border               {:.2}:1 idle, {:.2}:1 focused, {:.2}:1 apart",
                t.bg.contrast(t.border),
                t.bg.contrast(t.border_focused),
                t.border.contrast(t.border_focused),
            );
            Ok(())
        }
        ThemeCmd::ImportBase16 {
            scheme,
            id,
            variant,
            dry_run,
        } => {
            let parsed = theme::base16::parse_file(&scheme)?;
            let id = id.unwrap_or_else(|| {
                scheme
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .unwrap_or("base16")
                    .to_string()
            });
            let toml = theme::base16::to_theme_toml(&parsed, &id, &variant);
            if dry_run {
                println!("{toml}");
                return Ok(());
            }
            let dir = paths::themes_dir()?;
            std::fs::create_dir_all(&dir)?;
            let out = dir.join(format!("{id}.toml"));
            std::fs::write(&out, &toml)?;
            println!("wrote {}", out.display());
            println!("use it with:  staramp theme show {id}");
            Ok(())
        }
        ThemeCmd::Import {
            skin,
            name,
            dry_run,
        } => {
            let skin_colors = theme::wsz::read(&skin)?;
            let name = name.unwrap_or_else(|| {
                skin.file_stem()
                    .and_then(|s| s.to_str())
                    .unwrap_or("Imported")
                    .to_string()
            });
            let source = skin
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("skin.wsz");
            let toml = theme::wsz::to_theme_toml(&skin_colors, &name, source);

            for w in &skin_colors.warnings {
                eprintln!("  note: {}", util::printable(w));
            }

            if dry_run {
                println!("{toml}");
                return Ok(());
            }

            let dir = paths::config_dir()?.join("themes");
            std::fs::create_dir_all(&dir)?;
            // `--name ../../../../tmp/x` would otherwise write there. Self
            // inflicted, but the APO importer already refuses the same shape
            // and two spellings of one rule is how one of them goes wrong.
            let id = theme::safe_id(&name)?;
            let out = dir.join(format!("{id}.toml"));
            std::fs::write(&out, &toml)?;
            println!("wrote {}", out.display());
            println!("use it with:  staramp theme show {id}");
            Ok(())
        }
    }
}

/// Load a theme by id: user themes override built-ins of the same name.
fn load_theme(id: &str) -> Result<theme::Theme> {
    let (t, why) = theme::builtin::resolve_named(id);
    if why.starts_with("no theme") {
        anyhow::bail!("{why} — try `staramp theme list`");
    }
    eprintln!("  ({})", util::printable(&why));
    Ok(t)
}

/// Print the first few tracks of a shuffled queue. Diagnostic: a player that
/// shuffles the same way every launch is not shuffling.
fn cmd_shuffle_probe(n: usize) -> Result<()> {
    use playlist::queue::{Queue, QueueItem};
    use playlist::uri::TrackUri;

    let mut q = Queue::new();
    q.set_tracks(
        (0..50)
            .map(|i| {
                QueueItem::new(TrackUri::File {
                    rel_path: format!("t{i:02}.flac"),
                })
            })
            .collect(),
    );
    match std::env::var("STARAMP_PROBE_MODE").as_deref() {
        // What `s` does: toggle shuffle on.
        Ok("toggle") => {
            q.set_shuffle(true);
        }
        // What loading a playlist while shuffle is already on does.
        Ok("set_tracks") => {
            q.set_shuffle(true);
            q.set_tracks(
                (0..50)
                    .map(|i| {
                        QueueItem::new(TrackUri::File {
                            rel_path: format!("t{i:02}.flac"),
                        })
                    })
                    .collect(),
            );
        }
        // What `S` does.
        _ => {
            q.shuffle_now();
        }
    }
    let mut out = Vec::new();
    if let Some(i) = q.current_index() {
        out.push(i);
    }
    while out.len() < n {
        match q.next() {
            Some(i) => out.push(i),
            None => break,
        }
    }
    println!(
        "{}",
        out.iter()
            .map(|i| format!("{i:02}"))
            .collect::<Vec<_>>()
            .join(" ")
    );
    Ok(())
}

#[cfg(test)]
mod launch_tests {
    use super::*;

    #[cfg(feature = "terminal-graphics")]
    #[test]
    fn sweep_removes_only_dead_window_sessions() {
        let root = tempfile::tempdir().unwrap();
        let file = |name: &str| {
            let path = root.path().join(name);
            std::fs::write(&path, b"").unwrap();
            path
        };
        let dead = [file("player-123.sock"), file("player-123.window")];
        let kept = [
            file("player.sock"),
            file("player.window"),
            file("player-imports.sock"),
            file("other-123.sock"),
        ];
        let live = root.path().join("player-456.sock");
        let _listener = std::os::unix::net::UnixListener::bind(&live).unwrap();
        sweep_window_sessions(root.path(), "player");
        assert!(dead.iter().all(|p| !p.exists()));
        assert!(kept.iter().all(|p| p.exists()));
        assert!(live.exists());
    }

    #[test]
    fn import_picker_requires_exactly_one_directory_or_cancel() {
        let dir = tempfile::tempdir().unwrap();
        let output = dir.path().join("selection");
        assert_eq!(read_import_selection(&output).unwrap(), None);
        let folder = dir.path().join("album folder ");
        std::fs::create_dir(&folder).unwrap();
        let line = format!("{}\n", folder.display());
        std::fs::write(&output, &line).unwrap();
        assert_eq!(read_import_selection(&output).unwrap(), Some(folder));
        for invalid in [
            line.repeat(2),
            format!("{}\n", output.display()),
            ".".into(),
        ] {
            std::fs::write(&output, invalid).unwrap();
            assert!(read_import_selection(&output).is_err());
        }
        assert!(Cli::try_parse_from(["staramp", "import", "--pick"]).is_ok());
        assert!(Cli::try_parse_from(["staramp", "import", "--pick", "dir"]).is_err());
    }

    #[test]
    fn graphical_import_keeps_its_staging_and_quarantine_arguments() {
        let cli = Cli::try_parse_from([
            "staramp",
            "import",
            "--graphical",
            "inbox with spaces",
            "--quarantine",
            "rejected albums",
        ])
        .unwrap();
        match cli.command {
            Some(Command::Import {
                staging,
                quarantine,
                graphical,
                ..
            }) => {
                assert!(graphical);
                assert_eq!(staging, Some(PathBuf::from("inbox with spaces")));
                assert_eq!(quarantine, Some(PathBuf::from("rejected albums")));
            }
            _ => panic!("expected import review"),
        }
    }

    #[test]
    fn import_without_graphical_preserves_terminal_review() {
        let cli = Cli::try_parse_from(["staramp", "import", "inbox"]).unwrap();
        assert!(matches!(
            cli.command,
            Some(Command::Import {
                graphical: false,
                ..
            })
        ));
    }

    #[cfg(feature = "terminal-graphics")]
    #[test]
    fn graphical_backend_accepts_import_mode_instead_of_a_library_directory() {
        let cli = Cli::try_parse_from([
            "staramp",
            "--graphical-server",
            "player-imports",
            "import",
            "staging",
            "--quarantine",
            "rejected",
        ])
        .unwrap();
        assert_eq!(cli.graphical_server.as_deref(), Some("player-imports"));
        assert!(matches!(
            cli.command,
            Some(Command::Import {
                graphical: false,
                ..
            })
        ));
    }

    #[test]
    fn ui_accepts_a_graphics_override_before_a_file() {
        let cli = Cli::try_parse_from(["staramp", "ui", "song.flac", "--graphics", "blocks"])
            .expect("the embedded launch form should parse");
        match cli.command {
            Some(Command::Ui { target, graphics }) => {
                assert_eq!(target, Some(PathBuf::from("song.flac")));
                assert_eq!(graphics.as_deref(), Some("blocks"));
            }
            _ => panic!("parsed the wrong command"),
        }
    }

    #[test]
    fn an_audio_file_builds_a_one_track_queue_rooted_beside_it() {
        let dir = tempfile::tempdir().unwrap();
        let track = dir.path().join("one.flac");
        std::fs::write(&track, []).unwrap();
        let (root, items) = build_queue(
            &config::Config::default(),
            Some(&track),
            &dir.path().join("unused.db"),
        )
        .unwrap();
        assert_eq!(root, dir.path());
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].uri.to_string(), "one.flac");
        assert!(!items[0].unplayable);
    }

    #[test]
    fn a_folder_queue_reads_album_tags_without_a_scan() {
        use lofty::config::WriteOptions;
        use lofty::prelude::*;
        use lofty::tag::{Tag, TagType};
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("01 - filename.wav");
        let mut wav = Vec::new();
        wav.extend_from_slice(b"RIFF");
        wav.extend_from_slice(&52u32.to_le_bytes());
        wav.extend_from_slice(b"WAVEfmt ");
        wav.extend_from_slice(&16u32.to_le_bytes());
        wav.extend_from_slice(&1u16.to_le_bytes());
        wav.extend_from_slice(&1u16.to_le_bytes());
        wav.extend_from_slice(&44100u32.to_le_bytes());
        wav.extend_from_slice(&88200u32.to_le_bytes());
        wav.extend_from_slice(&2u16.to_le_bytes());
        wav.extend_from_slice(&16u16.to_le_bytes());
        wav.extend_from_slice(b"data");
        wav.extend_from_slice(&16u32.to_le_bytes());
        wav.extend_from_slice(&[0; 16]);
        std::fs::write(&path, wav).unwrap();
        let mut tag = Tag::new(TagType::Id3v2);
        tag.set_title("Tagged title".into());
        tag.set_artist("Artist".into());
        tag.set_album("Album".into());
        tag.set_year(1996);
        tag.set_track(3);
        tag.save_to_path(&path, WriteOptions::default()).unwrap();
        for target in [dir.path(), path.as_path()] {
            let (_, items) = build_queue(
                &config::Config::default(),
                Some(target),
                &dir.path().join("missing.db"),
            )
            .unwrap();
            assert_eq!(items.len(), 1);
            let track = &items[0];
            assert_eq!(track.title.as_deref(), Some("Tagged title"));
            assert_eq!(track.artist.as_deref(), Some("Artist"));
            assert_eq!(track.album.as_deref(), Some("Album"));
            assert_eq!(track.year, Some(1996));
            assert_eq!(track.track_no, Some(3));
            assert_eq!(track.uri.to_string(), "01 - filename.wav");
            assert!(!track.unplayable);
        }
    }
}
