//! Playing a song from the Activity panel.
//!
//! A listen is history, not a queue row: playing one means finding the track
//! in the library and deciding where in the queue it goes. The rule is the one
//! a listener expects from "play this now" -- it goes straight after what is
//! playing and starts, and the rest of the playlist carries on after it. A
//! song already in the queue is played where it is rather than added twice.
//!
//! The selection is held by the listen's id rather than its row, because the
//! list grows from the top: every new listen pushes the rest down by one, and
//! a selection held by position would slide onto a different song.
use super::*;

use crate::activity::Recent;

/// What the Activity menu offers, in row order.
pub(super) const MENU: [&str; 4] = [
    "play now",
    "play album from here",
    "play next",
    "add to end of playlist",
];

/// A listen resolved against the library.
struct Found {
    item: QueueItem,
    /// Its whole album, in album order, and where the listen sits in it.
    /// `None` when the library index cannot be read.
    album: Option<(Vec<QueueItem>, usize)>,
}

/// Where the Activity list is scrolled to and which listen is selected.
#[derive(Debug, Default, Clone)]
pub(super) struct Listens {
    /// First listen shown; zero is the newest.
    pub scroll: usize,
    /// The selected listen's id.
    pub selected: Option<i64>,
    /// The row the selected listen was on last frame.
    pub selected_at: usize,
    /// The listen at the top of a scrolled viewport and its row last frame,
    /// so listens arriving above do not move what is on show.
    pub top: Option<(i64, usize)>,
}

impl Listens {
    /// Keep the viewport on the same listens as new ones arrive.
    ///
    /// `ids` is the list newest first. A selected row, or a viewport scrolled
    /// away from the newest, is anchored by listen id: the scroll moves down
    /// by however many rows arrived above it, so nothing on show jumps. At
    /// the top with nothing selected the newest listen simply appears, which
    /// is what the top of a log is for.
    pub fn follow(&mut self, ids: &[i64], rows: usize) {
        let selected = self.selected.map(|id| (id, self.selected_at));
        let top = self.top.filter(|_| self.scroll > 0);
        if let Some((id, then)) = selected.or(top) {
            if let Some(now) = ids.iter().position(|&i| i == id) {
                if now > then {
                    self.scroll += now - then;
                }
            }
        }
        if let Some((id, _)) = selected {
            match ids.iter().position(|&i| i == id) {
                Some(now) => self.selected_at = now,
                // Aged out of the retained log.
                None => self.selected = None,
            }
        }
        self.scroll = self.scroll.min(ids.len().saturating_sub(rows));
        self.top = ids.get(self.scroll).map(|&id| (id, self.scroll));
    }
}

impl App {
    /// Called before each frame: see [`Listens::follow`].
    pub(super) fn follow_history(&mut self) {
        let ids: Vec<i64> = self
            .activity
            .snapshot()
            .recent
            .iter()
            .map(|r| r.id)
            .collect();
        self.panels
            .listens
            .follow(&ids, crate::ui::panels::history::VISIBLE_ROWS);
    }

    /// Where the selection is in the list this frame, if it is still there.
    pub(super) fn history_selected_index(&self, recent: &[Recent]) -> Option<usize> {
        let id = self.panels.listens.selected?;
        recent.iter().position(|r| r.id == id)
    }

    /// The listen under a terminal cell of the Activity panel.
    pub(super) fn history_row_at(&self, rect: Rect, x: u16, y: u16) -> Option<usize> {
        let body = crate::ui::panels::header::body(rect);
        let rows = (body.height as usize).min(crate::ui::panels::history::VISIBLE_ROWS);
        if !hit(body, x, y) || (y - body.y) as usize >= rows {
            return None;
        }
        let index = self.panels.listens.scroll + (y - body.y) as usize;
        (index < self.activity.snapshot().recent.len()).then_some(index)
    }

    /// Select one listen, by its position in the list.
    pub(super) fn select_history(&mut self, index: usize) {
        let recent = self.activity.snapshot().recent;
        let Some(row) = recent.get(index) else {
            return;
        };
        self.panels.focus = Focus::History;
        self.panels.listens.selected = Some(row.id);
        self.panels.listens.selected_at = index;
    }

    /// The arrow keys: move the selection, and the viewport with it.
    pub(super) fn move_history_selection(&mut self, delta: i32) {
        let recent = self.activity.snapshot().recent;
        if recent.is_empty() {
            return;
        }
        let rows = crate::ui::panels::history::VISIBLE_ROWS;
        let at = match self.history_selected_index(&recent) {
            Some(i) => (i as i64 + delta as i64).clamp(0, recent.len() as i64 - 1) as usize,
            // The first press picks a row on screen rather than moving one.
            None if delta < 0 => (self.panels.listens.scroll + rows - 1).min(recent.len() - 1),
            None => self.panels.listens.scroll.min(recent.len() - 1),
        };
        self.panels.listens.selected = Some(recent[at].id);
        self.panels.listens.selected_at = at;
        let scroll = &mut self.panels.listens.scroll;
        if at < *scroll {
            *scroll = at;
        } else if at >= *scroll + rows {
            *scroll = at + 1 - rows;
        }
    }

    /// `enter` in Activity: play the selected listen, or open the panel's
    /// settings when nothing is selected, as it always did.
    pub(super) fn activity_enter(&mut self) {
        let recent = self.activity.snapshot().recent;
        match self.history_selected_index(&recent) {
            Some(i) => self.play_activity(i),
            None => self.open_settings(Focus::History),
        }
    }

    /// The listen at a position, with a note when there is none.
    fn activity_row(&mut self, index: usize) -> Option<Recent> {
        let row = self.activity.snapshot().recent.get(index).cloned();
        if row.is_none() {
            self.note("that listen has left the activity list".into());
        }
        row
    }

    /// Find a listen's track in the library.
    ///
    /// Without a readable index the listen's own record is all there is, and
    /// that is still enough to play the file. With one, a URI the index does
    /// not know is a file that has gone, and saying so beats a queue row that
    /// cannot play.
    fn find_listen(&mut self, row: &Recent) -> Result<Found, String> {
        let model = match self.browse_model() {
            Ok(model) => model,
            Err(_) => {
                let mut item = QueueItem::new(crate::playlist::uri::TrackUri::parse(&row.uri));
                item.artist = row.artist.clone();
                item.title = row.title.clone();
                item.album = row.album.clone();
                return Ok(Found { item, album: None });
            }
        };
        let index = model
            .by_uri
            .get(&row.uri)
            .and_then(|span| model.by_span.get(span))
            .map(|&i| i as usize)
            .filter(|&i| i < model.tracks.len())
            .ok_or_else(|| format!("{} is not in the library", row.name()))?;
        let item = model.tracks[index].item.clone();
        let album = model
            .albums
            .iter()
            .find(|a| (a.tracks.start as usize..a.tracks.end as usize).contains(&index))
            .map(|a| {
                let range = a.tracks.start as usize..a.tracks.end as usize;
                let at = index - range.start;
                (
                    model.tracks[range].iter().map(|t| t.item.clone()).collect(),
                    at,
                )
            });
        Ok(Found { item, album })
    }

    /// The listen's track, ready for the queue, or a note saying why not.
    fn activity_track(&mut self, index: usize) -> Option<Found> {
        if self.import.is_some() {
            self.note("the playlist is the import inbox — finish importing first".into());
            return None;
        }
        let row = self.activity_row(index)?;
        match self.find_listen(&row) {
            Ok(found) => Some(found),
            Err(why) => {
                self.note(why);
                None
            }
        }
    }

    /// The view row holding a track, if the queue has it.
    fn queued_row(&self, uri: &crate::playlist::uri::TrackUri) -> Option<usize> {
        let q = self.player.queue.lock().unwrap();
        let track = q.tracks().iter().position(|t| &t.uri == uri)?;
        q.view_position(track)
    }

    /// The view row just after what is playing: where "next" goes.
    fn after_current(&self) -> usize {
        let q = self.player.queue.lock().unwrap();
        if q.is_empty() {
            0
        } else {
            q.view_cursor() + 1
        }
    }

    /// Put one track at a view row, in whichever window owns the queue.
    fn put_at(&mut self, at: usize, item: QueueItem) -> bool {
        let uri = item.uri.to_string();
        let done = match self.ask_session("paste-at", serde_json::json!({"at": at, "uris": [uri]}))
        {
            Some(Ok(n)) => n,
            Some(Err(e)) => {
                self.note(format!("the session would not take it: {e}"));
                return false;
            }
            None => self.player.queue.lock().unwrap().insert_at(at, vec![item]),
        };
        self.after_edit();
        done > 0
    }

    /// Move a queued row to a view row.
    fn move_row(&mut self, row: usize, at: usize) -> bool {
        let done = match self.ask_session("move-to", serde_json::json!({"at": at, "rows": [row]})) {
            Some(Ok(n)) => n,
            Some(Err(e)) => {
                self.note(format!("the session would not move it: {e}"));
                return false;
            }
            None => self.player.queue.lock().unwrap().move_to(&[row], at),
        };
        self.after_edit();
        done > 0
    }

    /// Start a queued track by URI.
    fn start(&mut self, uri: &crate::playlist::uri::TrackUri) {
        let index = {
            let q = self.player.queue.lock().unwrap();
            q.tracks().iter().position(|t| &t.uri == uri)
        };
        if index.is_none() && !self.is_mirror() {
            return self.note("that track did not reach the queue".into());
        }
        if self.player.state.state() != PlayState::Stopped && !self.is_mirror() {
            self.activity.manual_end();
        }
        // A following window names the track and the session finds it, so
        // the index is only used here, where it is certain.
        self.command(
            &Command::PlayIndex(index.unwrap_or(0)),
            &format!("play-uri {uri}"),
        );
    }

    /// Double click or `enter`: play the listen now, without losing the
    /// playlist. Already queued, it plays where it is; otherwise it goes in
    /// straight after what is playing, and the playlist resumes after it.
    pub(super) fn play_activity(&mut self, index: usize) {
        let Some(found) = self.activity_track(index) else {
            return;
        };
        let uri = found.item.uri.clone();
        let name = found.item.title.clone().unwrap_or_else(|| uri.to_string());
        if self.queued_row(&uri).is_none() {
            let at = self.after_current();
            if !self.put_at(at, found.item) {
                return;
            }
        }
        self.start(&uri);
        self.note(format!("playing {name}"));
    }

    /// Queue the listen to play after the current song, without stopping it.
    fn play_activity_next(&mut self, index: usize) {
        let Some(found) = self.activity_track(index) else {
            return;
        };
        let uri = found.item.uri.clone();
        let name = found.item.title.clone().unwrap_or_else(|| uri.to_string());
        let current = self
            .player
            .queue
            .lock()
            .unwrap()
            .current()
            .map(|t| t.uri.clone());
        if current.as_ref() == Some(&uri) && self.player.state.state() != PlayState::Stopped {
            return self.note(format!("{name} is already playing"));
        }
        let at = self.after_current();
        let done = match self.queued_row(&uri) {
            Some(row) if row == at => true,
            Some(row) => self.move_row(row, at),
            None => self.put_at(at, found.item),
        };
        if done {
            self.note(format!("{name} plays next"));
        }
    }

    /// Append the listen to the playlist.
    fn add_activity(&mut self, index: usize) {
        let Some(found) = self.activity_track(index) else {
            return;
        };
        let name = found
            .item
            .title
            .clone()
            .unwrap_or_else(|| found.item.uri.to_string());
        self.apply_add(Setting::AddAppend, vec![found.item], &name);
    }

    /// Replace the playlist with the listen's album and play from the listen.
    ///
    /// Built the way the artist playlist is: an unsaved list with no file
    /// behind it, so the playlist that was loaded is untouched on disk.
    fn play_activity_album(&mut self, index: usize) {
        let Some(found) = self.activity_track(index) else {
            return;
        };
        let Some((tracks, at)) = found.album else {
            return self.note("cannot read the library index for the album".into());
        };
        let album = found
            .item
            .album
            .clone()
            .filter(|a| !a.trim().is_empty())
            .unwrap_or_else(|| "album".into());
        let revision = self.player.queue.lock().unwrap().revision();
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
                        "the session would not load the album: {}",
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
            return self.note("the queue changed while the album was loaded".into());
        }
        self.journey.reasons.clear();
        self.queue.name = album.clone();
        self.queue.source = None;
        self.queue.cursor = at;
        self.queue.scroll = 0;
        self.queue.dirty = true;
        self.queue.tagged.clear();
        self.start(&found.item.uri);
        self.note(format!("{album} · {count} tracks, from track {}", at + 1));
    }

    /// Right click on a listen.
    pub(super) fn open_activity_menu(&mut self, index: usize) {
        let Some(row) = self.activity_row(index) else {
            return;
        };
        self.select_history(index);
        let mut source = QueueItem::new(crate::playlist::uri::TrackUri::parse(&row.uri));
        source.title = Some(row.name());
        self.over.settings = None;
        self.over.playlist_add = Some(PlaylistAddState {
            source,
            view_index: index,
            step: PlaylistAddStep::Activity,
            cursor: 0,
            scroll: 0,
        });
    }

    /// A row chosen from the Activity menu. `index` is where the listen was
    /// when the menu opened; the id makes sure it is still the same listen.
    pub(super) fn take_activity_menu(&mut self, choice: usize, index: usize, uri: &str) {
        let recent = self.activity.snapshot().recent;
        let index = match recent.get(index) {
            Some(r) if r.uri == uri => index,
            _ => match recent.iter().position(|r| r.uri == uri) {
                Some(i) => i,
                None => return self.note("that listen has left the activity list".into()),
            },
        };
        match choice {
            0 => self.play_activity(index),
            1 => self.play_activity_album(index),
            2 => self.play_activity_next(index),
            3 => self.add_activity(index),
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Listen ids, newest first, as the activity log hands them over.
    fn log(newest: i64, n: i64) -> Vec<i64> {
        (0..n).map(|i| newest - i).collect()
    }

    #[test]
    fn a_selection_stays_on_its_listen_as_new_ones_arrive() {
        let mut l = Listens::default();
        l.follow(&log(20, 20), 5);
        l.selected = Some(18);
        l.selected_at = 2;
        // Two listens finish: the selected one is now two rows further down,
        // and the viewport moves with it rather than letting it slide.
        l.follow(&log(22, 22), 5);
        assert_eq!(l.selected, Some(18));
        assert_eq!(l.selected_at, 4);
        assert_eq!(l.scroll, 2);
    }

    #[test]
    fn a_scrolled_viewport_keeps_its_place() {
        let mut l = Listens {
            scroll: 6,
            ..Listens::default()
        };
        l.follow(&log(30, 30), 5);
        assert_eq!(l.top, Some((24, 6)));
        l.follow(&log(31, 31), 5);
        assert_eq!(l.scroll, 7, "the same listens stay on show");
        // Scrolling by hand is not undone on the next frame.
        l.scroll = 3;
        l.follow(&log(31, 31), 5);
        assert_eq!(l.scroll, 3);
    }

    #[test]
    fn at_the_top_with_nothing_selected_the_newest_listen_appears() {
        let mut l = Listens::default();
        l.follow(&log(10, 10), 5);
        l.follow(&log(11, 11), 5);
        assert_eq!(l.scroll, 0);
    }

    #[test]
    fn a_selection_that_ages_out_is_dropped() {
        let mut l = Listens {
            selected: Some(3),
            selected_at: 99,
            ..Listens::default()
        };
        l.follow(&log(200, 100), 5);
        assert_eq!(l.selected, None);
        assert!(l.scroll <= 95);
    }

    #[test]
    fn the_listen_menu_plays_before_it_queues() {
        let state = PlaylistAddState {
            source: QueueItem::new(crate::playlist::uri::TrackUri::parse("song.flac")),
            view_index: 3,
            step: PlaylistAddStep::Activity,
            cursor: 0,
            scroll: 0,
        };
        let (title, _, rows) = App::playlist_add_rows(&state);
        assert_eq!(title, "LISTEN");
        assert_eq!(App::playlist_add_len(&state), 4);
        let labels: Vec<_> = rows.iter().map(|r| r.label.as_str()).collect();
        assert_eq!(
            labels,
            [
                "play now",
                "play album from here",
                "play next",
                "add to end of playlist"
            ]
        );
    }
}
