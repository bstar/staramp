//! The host models transport for paired clients. Its monotonic clock is a
//! playback estimate, never evidence of listening or an input to activity.
use std::num::NonZeroU64;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use super::catalog::Catalog;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Queue {
    pub revision: u64,
    pub queue: Vec<String>,
}

#[derive(Deserialize)]
pub struct Control {
    revision: NonZeroU64,
    #[serde(flatten)]
    action: Action,
}

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "lowercase", deny_unknown_fields)]
enum Action {
    Load { queue: Vec<String>, index: usize },
    Play {},
    Pause {},
    Stop {},
    Seek { position_ms: u64 },
    Volume { volume: u8 },
}

#[derive(Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
enum State {
    Stopped,
    Paused,
    Playing,
}

pub struct Session {
    revision: u64,
    queue: Vec<String>,
    index: usize,
    volume: u8,
    state: State,
    position: Duration,
    updated: Instant,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Error {
    Stale,
    BadControl,
    MissingTrack,
}

impl Default for Session {
    fn default() -> Self {
        Self {
            revision: 1,
            queue: Vec::new(),
            index: 0,
            volume: 60,
            state: State::Stopped,
            position: Duration::ZERO,
            updated: Instant::now(),
        }
    }
}

impl Session {
    pub fn queue(&self) -> Value {
        json!({"revision": self.revision, "queue": self.queue})
    }

    pub fn snapshot(&self, id: &str, device_id: &str) -> Value {
        let current = self.queue.get(self.index);
        json!({
            "id": id, "device_id": device_id, "revision": self.revision,
            "state": self.state, "queue": self.queue, "index": self.index,
            "position_ms": self.position.as_millis(), "volume": self.volume,
            "now_playing_id": current.filter(|_| self.state != State::Stopped),
        })
    }

    fn stop(&mut self) {
        self.state = State::Stopped;
        self.position = Duration::ZERO;
    }

    fn duration(&self, catalog: &Catalog) -> Option<Duration> {
        let track = catalog.tracks.get(self.queue.get(self.index)?)?;
        Some(Duration::from_millis(track.duration_ms? as u64))
    }

    // Settle elapsed time under the host lock before comparing revisions.
    // Carry sub-millisecond time across polls and overshoot across tracks.
    pub fn advance(&mut self, catalog: &Catalog, now: Instant) {
        let elapsed = now.duration_since(self.updated);
        self.updated = now;
        if self.state != State::Playing {
            return;
        }
        self.position += elapsed;
        while let Some(duration) = self.duration(catalog) {
            if self.position < duration {
                break;
            }
            self.revision += 1;
            if self.index + 1 == self.queue.len() {
                self.stop();
                break;
            }
            self.index += 1;
            self.position -= duration;
        }
    }

    // Preserve the selected occurrence, including duplicate IDs. Never
    // silently start a different recording when a scan removes that item.
    pub fn reconcile(&mut self, catalog: &Catalog) {
        let keep = |id: &String| catalog.tracks.contains_key(id);
        let selected = self.queue.get(self.index).is_some_and(keep);
        let index = self.queue[..self.index]
            .iter()
            .filter(|id| keep(id))
            .count();
        let len = self.queue.len();
        self.queue.retain(keep);
        if self.queue.len() != len {
            if selected {
                self.index = index;
            } else {
                self.index = 0;
                self.stop();
            }
            self.revision += 1;
        }
    }

    pub fn replace(&mut self, request: Queue, catalog: &Catalog) -> Result<(), Error> {
        if request.revision != self.revision {
            return Err(Error::Stale);
        }
        if request
            .queue
            .iter()
            .any(|id| !catalog.tracks.contains_key(id))
        {
            return Err(Error::MissingTrack);
        }
        self.queue = request.queue;
        self.index = 0;
        self.stop();
        self.revision += 1;
        Ok(())
    }

    pub fn control(&mut self, command: Control, catalog: &Catalog) -> Result<(), Error> {
        if command.revision.get() != self.revision {
            return Err(Error::Stale);
        }
        match command.action {
            Action::Load { queue, index } => {
                if index >= queue.len() || queue.iter().any(|id| !catalog.tracks.contains_key(id)) {
                    return Err(Error::BadControl);
                }
                self.queue = queue;
                self.index = index;
                self.position = Duration::ZERO;
                self.state = State::Paused;
            }
            Action::Play {} if !self.queue.is_empty() => self.state = State::Playing,
            Action::Pause {} if !self.queue.is_empty() => self.state = State::Paused,
            Action::Stop {} => self.stop(),
            Action::Seek { position_ms } => {
                let position = Duration::from_millis(position_ms);
                if position >= self.duration(catalog).ok_or(Error::BadControl)? {
                    return Err(Error::BadControl);
                }
                self.position = position;
            }
            Action::Volume { volume } if volume <= 100 => self.volume = volume,
            _ => return Err(Error::BadControl),
        }
        self.revision += 1;
        Ok(())
    }
}

#[test]
fn commands_require_one_positive_revision_and_exact_arguments() {
    for invalid in [
        r#"{"action":"stop"}"#,
        r#"{"revision":0,"action":"stop"}"#,
        r#"{"revision":true,"action":"play"}"#,
        r#"{"revision":1,"revision":2,"action":"pause"}"#,
        r#"{"revision":1,"action":"pause","action":"play"}"#,
        r#"{"revision":1,"action":"play","device_id":"other"}"#,
        r#"{"revision":1,"action":"volume","volume":1.5}"#,
        r#"{"revision":1,"action":"seek","position_ms":false}"#,
        r#"{"revision":1,"action":"load","queue":["a"],"index":-1}"#,
    ] {
        assert!(
            serde_json::from_str::<Control>(invalid).is_err(),
            "{invalid}"
        );
    }
}
