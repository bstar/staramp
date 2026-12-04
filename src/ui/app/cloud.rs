//! The window when a cloud source fills it: Apple Music through STAR/TUNES.
//!
//! [`crate::cloud`] owns the source and the Music.app connection; this is the
//! part that has to reach into the App -- focus, the queue, the transport,
//! the status bar -- so it lives beside the rest of the App's methods.
//!
//! The rule throughout: the player panel and the transport keys drive
//! whichever player is showing, and nothing here touches the local queue
//! except the AirPlay route, which parks it and gives it back.
use super::*;

use crate::cloud::{live, Source};
use crate::playlist::queue::RepeatMode;
use startunes::engine::{Repeat, Request};
use startunes::tunes::Tab;
use startunes::Route;

/// The player panel's view of Music.app.
#[derive(Debug, Clone, Copy)]
pub(super) struct Shown {
    pub state: PlayState,
    pub position: f64,
    pub duration: f64,
    pub repeat: RepeatMode,
    pub volume: f32,
}

fn repeat_mode(r: Repeat) -> RepeatMode {
    match r {
        Repeat::Off => RepeatMode::Off,
        Repeat::All => RepeatMode::All,
        Repeat::One => RepeatMode::One,
    }
}

fn play_state(state: &str) -> PlayState {
    match state {
        "playing" | "fast forwarding" | "rewinding" => PlayState::Playing,
        "paused" => PlayState::Paused,
        _ => PlayState::Stopped,
    }
}

/// The status bar's source chip.
fn source_chip(source: Source) -> String {
    format!(" {} ", source.label())
}

/// The status bar's route chip. Says where the sound goes and what that costs,
/// because that is the choice the chip makes.
fn route_chip(route: Route) -> &'static str {
    match route {
        Route::Native => " Mac \u{2192} here \u{b7} connecting ",
        Route::Airplay => " AirPlay \u{2192} here \u{b7} 16/44.1 ",
        Route::Stream => " Mac \u{2192} here \u{b7} lossless ",
    }
}

impl App {
    /// What the player panel shows while Apple Music fills the window.
    pub(super) fn cloud_shown(&self) -> Option<Shown> {
        if !self.cloud.heard() {
            return None;
        }
        let Some(t) = self.cloud.started() else {
            return Some(Shown {
                state: PlayState::Stopped,
                position: 0.0,
                duration: 0.0,
                repeat: RepeatMode::Off,
                volume: self.player.volume(),
            });
        };
        let s = &t.status;
        Some(Shown {
            state: if s.running {
                play_state(&s.state)
            } else {
                PlayState::Stopped
            },
            position: t.position(),
            duration: s.track.as_ref().map_or(0.0, |tr| tr.duration),
            repeat: repeat_mode(s.repeat),
            // On the AirPlay route the volume that matters is this player's:
            // Music.app's own sits at the sender, and a second control for
            // the same sound would only fight it.
            volume: if self.cloud.live.is_some() {
                self.player.volume()
            } else {
                f32::from(s.volume) / 100.0
            },
        })
    }

    pub(super) fn cloud_drives_transport(&self) -> bool {
        self.cloud.active()
    }

    pub(super) fn cloud_drives_volume(&self) -> bool {
        self.cloud.active() && self.cloud.live.is_none()
    }

    /// Shuffle and repeat as the status bar shows them.
    pub(super) fn modes(&self) -> (bool, RepeatMode) {
        if self.cloud.active() {
            return self.cloud.started().map_or((false, RepeatMode::Off), |t| {
                (t.status.shuffle, repeat_mode(t.status.repeat))
            });
        }
        let q = self.player.queue.lock().unwrap();
        (q.shuffled(), q.repeat())
    }

    pub(super) fn cloud_seek_to(&mut self, seconds: f64) {
        self.cloud.tunes().control(Request::Seek {
            seconds: seconds.max(0.0),
        });
    }

    pub(super) fn cloud_seek_by(&mut self, delta: f64) {
        self.cloud.tunes().seek_by(delta);
    }

    pub(super) fn cloud_set_volume(&mut self, v: f32) {
        let percent = (v.clamp(0.0, 1.0) * 100.0).round() as u8;
        self.cloud.tunes().control(Request::Volume { percent });
        self.note(format!("Music.app volume {percent}%"));
    }

    /// Space, stop, next and previous while Apple Music is the source.
    pub(super) fn cloud_transport(&mut self, action: &crate::ui::keymap::Action) {
        use crate::ui::keymap::Action;
        let req = match action {
            Action::Stop => Request::Stop,
            Action::Next => Request::Next,
            Action::Prev => Request::Previous,
            _ => Request::PlayPause,
        };
        self.cloud.tunes().control(req);
    }

    pub(super) fn cloud_play_pause(&mut self) {
        self.cloud.tunes().control(Request::PlayPause);
    }

    /// Show what is playing in the browser: its album, or its artist.
    pub(super) fn cloud_open_now(&mut self, artist: bool) {
        self.cloud.tunes().open_now(artist);
        self.panels.playlist = true;
        self.panels.focus = Focus::Playlist;
    }

    /// Once a frame.
    pub(super) fn cloud_tick(&mut self) {
        if self.cloud.active() && self.cloud.started().is_none() {
            // Started here rather than at launch, so a window that opens in
            // Apple Music connects at once and one that never shows it never
            // dials the Mac. The browser is the way in, so it opens with it.
            self.cloud.tunes();
            self.panels.playlist = true;
            self.panels.focus = Focus::Playlist;
        }
        if live::take_lost() {
            // The capture ended, and with it the Mac's output went back to
            // its speakers: stop Music.app before it is heard there.
            tracing::warn!("Mac stream lost; pausing Music.app");
            self.cloud.tunes().control(Request::Pause);
        }
        // Apple Music only ever plays here. Whenever it is the source and
        // the stream is not up -- first connection, a dropped capture, a
        // failed start -- bring it up, retrying every few seconds.
        if self.cloud.active()
            && !self.is_mirror()
            && !(self.cloud.live.is_some() && live::running())
            && self
                .cloud
                .live_tried
                .is_none_or(|t| t.elapsed() >= std::time::Duration::from_secs(5))
        {
            self.cloud.live_tried = Some(std::time::Instant::now());
            let restart = self.cloud.live.is_some();
            self.enter_live();
            if restart && live::running() {
                self.player.send(Command::PlayIndex(0));
            }
        }
        // While the stream is up, this player always plays it: pause and
        // play act on Music.app, not here. A restored session that parks
        // it paused, or a stop, would leave the Mac's sound unread.
        if self.cloud.live.is_some()
            && live::running()
            && self.player.state.state() != PlayState::Playing
            && self
                .cloud
                .live_kick
                .is_none_or(|t| t.elapsed() >= std::time::Duration::from_secs(1))
        {
            self.cloud.live_kick = Some(std::time::Instant::now());
            tracing::info!("stream player not playing; playing it");
            self.player.send(Command::PlayIndex(0));
        }
        if self.cloud.live.is_some() && live::take_restart() {
            // The Mac changed rate for a new track: open the stream again
            // at the new one.
            self.player.send(Command::PlayIndex(0));
        }
        if self.cloud.active() || self.cloud.live.is_some() {
            self.cloud.poll();
        }
    }

    /// Keys for the Apple Music panels. True when used.
    pub(super) fn cloud_key(&mut self, k: KeyEvent) -> bool {
        if !self.cloud.active()
            || k.kind == KeyEventKind::Release
            || self.overlay_open()
            || self.over.library.is_some()
            || self.over.files.is_some()
        {
            return false;
        }
        let focus = self.panels.focus;
        let t = self.cloud.tunes();
        if startunes::panels::capturing_text(t) {
            // A search being typed takes every key, `q` and `M` included.
            startunes::panels::hosted_key(t, k);
            return true;
        }
        let plain = !k
            .modifiers
            .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT);
        match focus {
            Focus::Playlist => startunes::panels::hosted_key(t, k),
            Focus::Player if plain => match k.code {
                KeyCode::Char('L') => {
                    let on = !t.status.track.as_ref().is_some_and(|x| x.loved);
                    if let Some(track) = t.status.track.as_mut() {
                        track.loved = on;
                    }
                    t.control(Request::Love { on });
                    true
                }
                KeyCode::Enter => {
                    t.control(Request::PlayPause);
                    true
                }
                _ => false,
            },
            Focus::Album if plain => match k.code {
                KeyCode::Enter | KeyCode::Char('o') => {
                    self.cloud_open_now(false);
                    true
                }
                KeyCode::Char('a') => {
                    self.cloud_open_now(true);
                    true
                }
                _ => false,
            },
            _ => false,
        }
    }

    /// The host's actions, as they mean in Apple Music. True when used; false
    /// leaves the action to the ordinary handler, which is cloud-aware where
    /// it needs to be (seeking, volume, play/pause).
    pub(super) fn cloud_action(&mut self, action: Action) -> bool {
        use Action::*;
        if !self.cloud.active() {
            return false;
        }
        let focus = self.panels.focus;
        match action {
            Stop => self.cloud.tunes().control(Request::Stop),
            Next => self.cloud.tunes().control(Request::Next),
            Prev => self.cloud.tunes().control(Request::Previous),
            ToggleShuffle | ShuffleNow => self.cloud.tunes().toggle_shuffle(),
            CycleRepeat => self.cloud.tunes().cycle_repeat(),
            OpenLibrary | LibrarySearch | FilterQueue | OpenFilter => {
                self.panels.playlist = true;
                self.panels.focus = Focus::Playlist;
                let t = self.cloud.tunes();
                if t.tab != Tab::Search {
                    t.set_tab(Tab::Search);
                }
                t.search.editing = true;
                t.search.cursor = t.search.text.chars().count();
            }
            LoadLibrary | LibraryAdd | LibraryAddAlbum | SavePlaylist | TagRow | ClearTags
            | CopyTagged | PasteTagged | MoveTagged | RemoveTagged | MoveAlbumUp
            | MoveAlbumDown | OpenPlaylistPicker | ChooseCover | RetryCover | PrevCover
            | NextCover => {
                self.note("that is for the local collection \u{2014} M to switch to it".into())
            }
            OpenCover => self.cloud_open_now(false),
            CursorUp | CursorDown | CursorUpBig | CursorDownBig | PageUp | PageDown | Home
            | End
                if focus == Focus::Playlist =>
            {
                let page = self.cloud.tunes().hits.list.height.max(1) as isize;
                let level = self.cloud.tunes().level_mut();
                match action {
                    CursorUp => level.step(-1),
                    CursorDown => level.step(1),
                    CursorUpBig => level.step(-10),
                    CursorDownBig => level.step(10),
                    PageUp => level.step(-page),
                    PageDown => level.step(page),
                    Home => level.home(),
                    _ => level.end(),
                }
            }
            Activate => match focus {
                Focus::Playlist => self.cloud.tunes().open(),
                Focus::Album => self.cloud_open_now(false),
                Focus::Player => self.cloud_play_pause(),
                _ => return false,
            },
            _ => return false,
        }
        true
    }

    /// Mouse events over the Apple Music panels. True when used.
    pub(super) fn cloud_mouse(&mut self, m: MouseEvent, r: &Regions) -> bool {
        let (x, y) = (m.column, m.row);
        if let Some(rect) = r.playlist.filter(|rect| hit(*rect, x, y)) {
            if matches!(m.kind, MouseEventKind::Down(_)) {
                self.panels.focus = Focus::Playlist;
            }
            let _ = rect;
            startunes::panels::mouse(self.cloud.tunes(), startunes::panels::Panel::Browse, m);
            return true;
        }
        if let Some(rect) = r.album.filter(|rect| hit(*rect, x, y)) {
            if m.kind != MouseEventKind::Down(MouseButton::Left) {
                return false;
            }
            // The header's close and settings are the host's.
            if header::hit(rect, header::PLAIN, x, y).is_some() {
                return false;
            }
            self.panels.focus = Focus::Album;
            let album = self.cloud.album();
            let (fallback_album, fallback_artist) = self.cloud_album_lines();
            let (fallback_album, fallback_artist) = (
                Some(fallback_album.as_str()),
                Some(fallback_artist.as_str()),
            );
            let on = |kind| {
                album::catalog_rect(
                    rect,
                    self.show_cover(),
                    self.cell_aspect(),
                    album.as_deref(),
                    fallback_album,
                    fallback_artist,
                    kind,
                )
                .is_some_and(|r| hit(r, x, y))
            };
            let artist = on(album::Kind::Artist);
            let title = on(album::Kind::Title);
            let art = album::geometry(rect, self.show_cover(), self.cell_aspect())
                .is_some_and(|g| hit(g.art, x, y));
            if artist {
                self.cloud_open_now(true);
            } else if title || art {
                self.cloud_open_now(false);
            }
            return true;
        }
        false
    }

    pub(super) fn draw_cloud_album(
        &mut self,
        area: Rect,
        buf: &mut starcore::ratatui::buffer::Buffer,
    ) {
        let album = self.cloud.album();
        let (fallback_album, fallback_artist) = self.cloud_album_lines();
        let show_cover = self.show_cover();
        let cell_aspect = self.cell_aspect();
        let retry = self.retry_look();
        let protocol = match (&album, album::geometry(area, show_cover, cell_aspect)) {
            (Some(a), Some(g)) => a.image.as_ref().and_then(|img| {
                let id = crate::ui::graphics::ImageId::of_arc(img);
                self.graphics.protocol(id, img, g.art)
            }),
            _ => None,
        };
        album::AlbumView {
            theme: &self.look.theme,
            album: album.as_deref(),
            protocol,
            show_cover,
            cell_aspect,
            retry,
            fallback_album: Some(&fallback_album),
            fallback_artist: Some(&fallback_artist),
            focused: self.panels.focus == Focus::Album,
        }
        .render(area, buf);
    }

    /// The album panel's words before the catalog has matched the track,
    /// or when nothing is playing: Music.app's own tags, else what is
    /// happening -- never the local panel's "looking…", which would be a
    /// promise of a scan that is not coming.
    pub(super) fn cloud_album_lines(&self) -> (String, String) {
        match self.cloud.started().and_then(|t| t.status.track.as_ref()) {
            Some(tr) => (
                if tr.album.is_empty() {
                    tr.name.clone()
                } else {
                    tr.album.clone()
                },
                tr.artist.clone(),
            ),
            None => ("Apple Music".into(), self.cloud.title()),
        }
    }

    pub(super) fn draw_cloud_browse(
        &mut self,
        area: Rect,
        buf: &mut starcore::ratatui::buffer::Buffer,
    ) {
        let focused = self.panels.focus == Focus::Playlist;
        startunes::panels::BrowseView {
            theme: &self.look.theme,
            tunes: self.cloud.tunes(),
            focused,
        }
        .render(area, buf);
    }

    /// Where the status bar's source and route chips sit. The renderer and
    /// the click handler both ask here, so a click lands on what is drawn.
    pub(super) fn cloud_chips(&self, area: Rect) -> (Rect, Rect) {
        let x = area.x + 9;
        let end = area.x + area.width;
        let source = source_chip(self.cloud.source);
        let sw = (UnicodeWidthStr::width(source.as_str()) as u16).min(end.saturating_sub(x));
        let rx = x + sw + 1;
        let route = route_chip(self.cloud.route());
        let rw = (UnicodeWidthStr::width(route) as u16).min(end.saturating_sub(rx));
        (
            Rect::new(x, area.y, sw, 1),
            Rect::new(rx.min(end), area.y, rw, 1),
        )
    }

    pub(super) fn draw_cloud_chips(
        &self,
        area: Rect,
        buf: &mut starcore::ratatui::buffer::Buffer,
        indicators: u16,
    ) {
        let theme = &self.look.theme;
        let bg = rgb(theme.status_bg);
        let chip = Style::default().fg(bg).bg(rgb(theme.accent));
        let plain = Style::default().fg(rgb(theme.status_fg)).bg(bg);
        let limit = area.x + area.width.saturating_sub(indicators + 3);
        let (s, r) = self.cloud_chips(area);
        let clip = |rect: Rect| rect.width.min(limit.saturating_sub(rect.x)) as usize;
        buf.set_stringn(s.x, s.y, source_chip(self.cloud.source), clip(s), chip);
        buf.set_stringn(
            r.x,
            r.y,
            route_chip(self.cloud.route()),
            clip(r),
            plain.reversed(),
        );
        // Then the news: what the last action did, or failed to -- Apple
        // Music's or this window's, whichever is newer.
        let after = r.x + r.width + 1;
        let tunes = self
            .cloud
            .started()
            .and_then(|t| t.notice.as_ref())
            .map(|n| (n.text.as_str(), n.at));
        let host = self.status.as_ref().map(|(text, at)| (text.as_str(), *at));
        let news = match (tunes, host) {
            (Some(a), Some(b)) => Some(if a.1 >= b.1 { a } else { b }),
            (a, b) => a.or(b),
        };
        if let Some((text, _)) = news.filter(|(_, at)| at.elapsed() < Duration::from_secs(6)) {
            buf.set_stringn(
                after,
                area.y,
                text,
                usize::from(limit.saturating_sub(after)),
                plain,
            );
        }
    }

    /// `M`: the local collection, Apple Music, ... in turn.
    ///
    /// Only one of the two players makes sound at a time: the one being
    /// left is paused, not stopped, so coming back finds it where it was.
    pub(super) fn next_source(&mut self) {
        self.set_source(self.cloud.source.next());
    }

    /// Show `to`: the player header's switch, and `M`.
    pub(super) fn set_source(&mut self, to: Source) {
        let from = self.cloud.source;
        if from == to {
            return;
        }
        if !to.available() {
            return self.note(format!(
                "{} is not available yet",
                to.label().to_lowercase()
            ));
        }
        if from == Source::AppleMusic {
            self.leave_live(false);
            if let Some(t) = self.cloud.started_mut() {
                if t.status.playing() {
                    t.control(Request::Pause);
                }
            }
        }
        if to == Source::AppleMusic
            && !self.is_mirror()
            && self.player.state.state() == PlayState::Playing
        {
            self.pause();
        }
        self.cloud.source = to;
        if to == Source::AppleMusic {
            self.cloud.tunes();
            self.panels.playlist = true;
            self.panels.focus = Focus::Playlist;
        }
        self.note(format!("source: {}", to.label().to_lowercase()));
    }

    /// `O`: bring the Mac's stream back here if it dropped. Apple Music
    /// only plays through this player; the Mac's own output is not offered.
    pub(crate) fn cloud_route(&mut self) {
        if !self.cloud.active() {
            return self.note("the route is Apple Music's \u{2014} M to switch to it".into());
        }
        if self.cloud.live.is_some() && live::running() {
            return self.note("Apple Music already plays here".into());
        }
        let restart = self.cloud.live.is_some();
        self.enter_live();
        if restart && live::running() {
            self.player.send(Command::PlayIndex(0));
        }
    }

    /// Play the Mac's stream through this player, the local queue set
    /// aside until the route changes back.
    fn enter_live(&mut self) {
        if self.is_mirror() {
            return self.note(
                "the stream plays through the player that owns playback \u{2014} switch it there"
                    .into(),
            );
        }
        let cfg = self.cloud.tunes().cfg.engine.clone();
        if let Err(e) = live::start(&cfg) {
            return self.note(format!("Mac stream: {e:#}"));
        }
        if self.cloud.live.is_none() {
            let (items, index) = {
                let q = self.player.queue.lock().unwrap();
                (q.tracks().to_vec(), q.current_index())
            };
            let was_playing = self.player.state.state() == PlayState::Playing;
            self.cloud.live = Some(live::Parked {
                items,
                index,
                was_playing,
            });
            self.player.send(Command::ReplaceQueueAndPlay {
                tracks: vec![live::item()],
                index: 0,
            });
        }
        self.cloud.tunes().set_route(Route::Stream);
    }

    /// Give the local queue back. `resume` plays it again if it was playing.
    fn leave_live(&mut self, resume: bool) {
        let Some(parked) = self.cloud.live.take() else {
            return;
        };
        self.player.send(Command::Stop);
        live::stop();
        self.player.set_queue_tracks(parked.items);
        if resume && parked.was_playing {
            if let Some(i) = parked.index {
                self.player.send(Command::PlayIndex(i));
            }
        }
    }

    /// On the way out: the receiver goes with this process, so Music.app is
    /// sent back to the Mac rather than left playing into nothing.
    pub(super) fn cloud_shutdown(&mut self) {
        if self.cloud.live.is_some() {
            // Paused, and waited for, before the capture stops: stopping it
            // gives the Mac's speakers back, and Music.app must not be
            // playing when it does.
            if let Some(t) = self.cloud.started_mut() {
                t.pause_now();
            }
            self.leave_live(false);
            if let Some(t) = self.cloud.started_mut() {
                t.set_route(Route::Native);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn music_app_states() {
        assert_eq!(play_state("playing"), PlayState::Playing);
        assert_eq!(play_state("fast forwarding"), PlayState::Playing);
        assert_eq!(play_state("paused"), PlayState::Paused);
        assert_eq!(play_state("stopped"), PlayState::Stopped);
        assert_eq!(play_state(""), PlayState::Stopped);
    }

    #[test]
    fn repeat_maps_one_to_one() {
        assert_eq!(repeat_mode(Repeat::Off), RepeatMode::Off);
        assert_eq!(repeat_mode(Repeat::All), RepeatMode::All);
        assert_eq!(repeat_mode(Repeat::One), RepeatMode::One);
    }

    #[test]
    fn chips_say_what_they_choose() {
        assert_eq!(source_chip(Source::AppleMusic), " APPLE MUSIC ");
        assert!(route_chip(Route::Native).contains("connecting"));
        assert!(route_chip(Route::Airplay).contains("16/44.1"));
        assert!(route_chip(Route::Stream).contains("lossless"));
    }
}
