//! A revision belongs to one real playback worker. Only its decode loop
//! compares and applies commands, in order with local input and track changes.
use std::num::NonZeroU64;
use std::sync::atomic::Ordering;
use std::time::Instant;

use crossbeam_channel::Sender;
use serde::{Deserialize, Serialize};

use super::player::{Command, PlayState, PlayerState};
use crate::playlist::queue::Queue;

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Action {
    Play,
    Pause,
    Next,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Control {
    pub revision: NonZeroU64,
    pub action: Action,
}

#[derive(Serialize, Deserialize)]
pub enum Request {
    Observe,
    Apply { owner: String, control: Control },
}

#[derive(Debug, Serialize, Deserialize)]
pub enum Error {
    Missing,
    Stale,
    Invalid,
    Unavailable,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Snapshot {
    pub device_id: String,
    pub revision: u64,
    pub state: PlayState,
    pub position: usize,
    pub count: usize,
}

pub type Reply = Result<Snapshot, Error>;

pub struct Job {
    pub request: Request,
    pub deadline: Instant,
    pub reply: Sender<Reply>,
}

pub struct Session {
    id: String,
    revision: u64,
    observed: Option<(u64, u64, PlayState)>,
}

impl Session {
    pub fn new() -> Self {
        Self {
            id: uuid::Uuid::new_v4().to_string(),
            revision: 0,
            observed: None,
        }
    }

    pub fn invalidate(&mut self) {
        self.observed = None;
    }

    pub fn snapshot(&mut self, queue: &Queue, state: &PlayerState) -> Snapshot {
        let key = (
            queue.revision(),
            state.track_revision.load(Ordering::Relaxed),
            state.state(),
        );
        if self.observed != Some(key) {
            self.revision += 1;
            self.observed = Some(key);
        }
        Snapshot {
            device_id: self.id.clone(),
            revision: self.revision,
            state: key.2,
            position: if queue.is_empty() {
                0
            } else {
                queue.position()
            },
            count: queue.len(),
        }
    }

    pub fn resolve(
        &mut self,
        request: Request,
        queue: &Queue,
        state: &PlayerState,
    ) -> Result<Option<Command>, Error> {
        let Request::Apply { owner, control } = request else {
            return Ok(None);
        };
        if owner != self.id {
            return Err(Error::Missing);
        }
        let current = self.snapshot(queue, state);
        if control.revision.get() != current.revision {
            return Err(Error::Stale);
        }
        let index = queue.current_index().ok_or(Error::Invalid)?;
        Ok(Some(match control.action {
            Action::Play if current.state == PlayState::Stopped => Command::PlayIndex(index),
            Action::Play => Command::Resume,
            Action::Pause if current.state != PlayState::Stopped => Command::Pause,
            Action::Next => Command::Next,
            _ => return Err(Error::Invalid),
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audio::player::Player;
    use crate::playlist::{queue::QueueItem, uri::TrackUri};

    #[test]
    fn desktop_accepts_only_transport_with_one_observed_revision() {
        for bad in [
            r#"{"action":"load","queue":[],"revision":1}"#,
            r#"{"action":"next","revision":1,"device_id":"elsewhere"}"#,
            r#"{"action":"play","revision":0}"#,
            r#"{"action":"pause","revision":1,"revision":2}"#,
            r#"{"action":"next"}"#,
        ] {
            assert!(serde_json::from_str::<Control>(bad).is_err());
        }
    }

    #[test]
    fn desktop_revision_tracks_owner_queue_and_track_boundaries() {
        let player = Player::detached();
        let state = &player.state;
        let mut queue = player.queue.lock().unwrap();
        let mut session = Session::new();
        let apply = |snapshot: &Snapshot| Request::Apply {
            owner: snapshot.device_id.clone(),
            control: Control {
                revision: NonZeroU64::new(snapshot.revision).unwrap(),
                action: Action::Play,
            },
        };
        let empty = session.snapshot(&queue, state);
        assert!(matches!(
            session.resolve(apply(&empty), &queue, state),
            Err(Error::Invalid)
        ));
        queue.push(QueueItem::new(TrackUri::parse("sample.flac")));
        assert!(matches!(
            session.resolve(apply(&empty), &queue, state),
            Err(Error::Stale)
        ));
        let current = session.snapshot(&queue, state);
        assert!(matches!(
            Session::new().resolve(apply(&current), &queue, state),
            Err(Error::Missing)
        ));
        state.position_frames.store(1000, Ordering::Relaxed);
        assert!(matches!(
            session.resolve(apply(&current), &queue, state),
            Ok(Some(Command::PlayIndex(0)))
        ));
        state.track_revision.fetch_add(1, Ordering::Relaxed);
        assert!(matches!(
            session.resolve(apply(&current), &queue, state),
            Err(Error::Stale)
        ));
    }
}
