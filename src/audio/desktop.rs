//! A revision belongs to one real playback worker. Only its decode loop
//! compares and applies commands, in order with local input and track changes.
use std::num::NonZeroU64;
use std::sync::atomic::Ordering;
use std::time::Instant;

use crossbeam_channel::Sender;
use serde::{Deserialize, Serialize};

use super::player::{Command, PlayState, PlayerState};
use crate::activity::{Control as Activity, ListenClock};
use crate::playlist::queue::{Queue, QueueItem};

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
    Handoff(Box<Transfer>),
    Apply { owner: String, control: Control },
}

#[derive(Serialize, Deserialize)]
pub struct Transfer {
    pub owner: String,
    pub device: String,
    pub revision: u64,
    pub operation: String,
    pub action: Move,
}

#[derive(Serialize, Deserialize)]
pub enum Move {
    Preview,
    Take,
    Give {
        tracks: Vec<QueueItem>,
        index: usize,
        position_ms: u64,
        playing: bool,
        clock: ListenClock,
    },
}

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct Handoff {
    // Only the local IPC response contains URIs. HTTP maps these back to catalog IDs.
    pub queue: Vec<String>,
    pub index: usize,
    pub position_ms: u64,
    pub playing: bool,
    pub clock: Option<ListenClock>,
}

#[derive(Debug, Serialize, Deserialize)]
pub enum Error {
    Missing,
    Stale,
    Invalid,
    Unavailable,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Snapshot {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub handoff: Option<Handoff>,
    pub device_id: String,
    pub revision: u64,
    pub state: PlayState,
    pub position: usize,
    pub count: usize,
}

pub type Reply = Result<Snapshot, Error>;

pub struct Job {
    pub activity: Option<Activity>,
    pub request: Request,
    pub deadline: Instant,
    pub reply: Sender<Reply>,
}

pub struct Session {
    // Replay an acknowledgement without re-seeking, releasing or earning credit twice.
    receipts: std::collections::VecDeque<(String, String, blake3::Hash, Snapshot)>,
    id: String,
    revision: u64,
    observed: Option<(u64, u64, PlayState)>,
}

impl Session {
    pub fn new() -> Self {
        Self {
            receipts: Default::default(),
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
            handoff: None,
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

    /// Called on the decode thread with the queue locked. Each operation
    /// checks the same revision as transport controls, before touching audio.
    pub fn handoff(
        &mut self,
        transfer: Transfer,
        queue: &mut Queue,
        state: &PlayerState,
        apply: impl FnOnce(Move) -> Result<Option<ListenClock>, Error>,
    ) -> Reply {
        if transfer.owner != self.id {
            return Err(Error::Missing);
        }
        let hash = blake3::hash(&serde_json::to_vec(&transfer).map_err(|_| Error::Invalid)?);
        if let Some((_, _, original, reply)) = self
            .receipts
            .iter()
            .find(|(device, id, _, _)| device == &transfer.device && id == &transfer.operation)
        {
            return if *original == hash {
                Ok(reply.clone())
            } else {
                Err(Error::Stale)
            };
        }
        let mut snap = self.snapshot(queue, state);
        if snap.revision != transfer.revision {
            return Err(Error::Stale);
        }
        let index = queue.view_cursor();
        let playing = snap.state == PlayState::Playing;
        let position_ms = (state.position_secs() * 1000.0) as u64;
        match transfer.action {
            Move::Give {
                ref tracks, index, ..
            } => {
                if snap.state != PlayState::Stopped || index >= tracks.len() {
                    return Err(Error::Invalid);
                }
                let items = tracks.clone();
                apply(transfer.action)?;
                queue.set_tracks(items);
                queue.set_journey_order((0..queue.len()).collect());
                queue.jump_to(index);
                self.invalidate();
                snap = self.snapshot(queue, state);
            }
            action => {
                if snap.state == PlayState::Stopped
                    || queue.current().is_none()
                    || queue.len() > 256
                    || queue.play_next_len() != 0
                {
                    return Err(Error::Invalid);
                }
                let mut handoff = Handoff {
                    queue: Vec::new(),
                    index,
                    position_ms,
                    playing,
                    clock: None,
                };
                if matches!(action, Move::Preview) {
                    handoff.queue = queue
                        .view()
                        .iter()
                        .map(|i| queue.tracks()[*i].uri.to_string())
                        .collect();
                    snap.handoff = Some(handoff);
                    return Ok(snap);
                }
                handoff.clock = apply(action)?;
                self.invalidate();
                snap = self.snapshot(queue, state);
                snap.handoff = Some(handoff);
            }
        }
        if self.receipts.len() >= 64 {
            self.receipts.pop_front();
        }
        self.receipts
            .push_back((transfer.device, transfer.operation, hash, snap.clone()));
        Ok(snap)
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
