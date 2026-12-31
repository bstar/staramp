//! Replay star/LISTEN's shared playback traces through the activity worker.
use super::*;
use crate::playlist::uri::TrackUri;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Case {
    name: String,
    artist: Option<String>,
    title: Option<String>,
    duration_ms: Option<u64>,
    steps: Vec<Step>,
    history: Vec<Expected>,
}

#[derive(Clone, Copy, Deserialize)]
enum Step {
    #[serde(rename = "play_ms")]
    Play(u64),
    #[serde(rename = "pause_ms")]
    Pause(u64),
    #[serde(rename = "seek_to_ms")]
    SeekTo(u64),
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Expected {
    listened_ms: i64,
    network: bool,
    outcome: String,
}

fn all_enabled() -> Scrobble {
    let mut enabled = Scrobble::default();
    for p in Provider::ALL {
        enabled.set(p, true);
    }
    enabled
}

fn require_isolation() {
    // The worker also handles now playing and delivery. Never run it with
    // the listener's provider credentials, even if invoked by hand.
    assert_eq!(
        crate::paths::base_dir().unwrap(),
        std::path::Path::new("/dev/null")
    );
}

#[test]
#[ignore = "run starlisten/ci/eligibility with the shared v1 fixture and isolated credentials"]
fn shared_playback_traces() {
    require_isolation();
    let path = std::env::var_os("STARLISTEN_ELIGIBILITY").unwrap();
    let cases: Vec<Case> = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
    assert!(!cases.is_empty());
    for case in cases {
        // Disconnect once while still playing to prove that delivery does
        // not depend on a later stop. Only finished rows have final stats.
        for state in [PlayState::Playing, PlayState::Stopped] {
            let rows = replay(&case, state);
            let name = &case.name;
            assert_eq!(rows.len(), case.history.len(), "{name} {state:?}");
            for (row, expected) in rows.iter().rev().zip(&case.history) {
                let deliveries = if expected.network {
                    Provider::ALL.len()
                } else {
                    0
                };
                assert_eq!(row.deliveries as usize, deliveries, "{name} {state:?}");
                if state == PlayState::Stopped {
                    assert_eq!(row.listened_ms, expected.listened_ms, "{name}");
                    assert_eq!(row.outcome, expected.outcome, "{name}");
                }
            }
        }
    }
}

#[test]
#[ignore = "run starlisten/ci/eligibility with isolated credentials"]
fn only_the_owner_can_drain_pending_or_queue_a_listen() {
    require_isolation();
    let mut item = QueueItem::new(TrackUri::parse("fixture.flac"));
    item.artist = Some("Artist".into());
    item.title = Some("Track".into());
    let replay = |store, messages: Vec<Message>| {
        let (tx, rx) = unbounded();
        for message in messages {
            tx.send(message).unwrap();
        }
        drop(tx);
        let snapshot = Arc::new(Mutex::new(Snapshot::default()));
        run(rx, store, all_enabled(), snapshot.clone());
        Arc::into_inner(snapshot)
            .unwrap()
            .into_inner()
            .unwrap()
            .recent
    };
    let start = Instant::now();
    let observe = |owner, elapsed| Message::Observe {
        owner,
        revision: 1,
        state: PlayState::Playing,
        item: Some(Box::new(item.clone())),
        position: elapsed as f64,
        duration: 180.0,
        at: start + Duration::from_secs(elapsed),
    };

    // Pending rows from another window would become blocked on any delivery
    // attempt because this test has no credentials. Include startup before
    // the first observation, and a retry while mirroring.
    for owner in [false, true] {
        let store = memory_store();
        let id = store.start(&item, Some(180_000), 1).unwrap();
        for provider in Provider::ALL {
            Store::insert_delivery(&store.conn, id, provider).unwrap();
        }
        let rows = replay(
            store,
            vec![
                Message::Enabled(Provider::Lastfm, true, start),
                observe(false, 0),
                Message::Retry,
                observe(false, 90),
                observe(owner, 91),
            ],
        );
        assert_eq!(rows.len(), 1 + usize::from(owner));
        let old = rows.last().unwrap();
        assert_eq!(old.deliveries, Provider::ALL.len() as i64);
        // The two live transports block without credentials. star/LISTEN stays queued.
        assert_eq!(old.errors, if owner { 2 } else { 0 });
    }

    // Losing ownership right at the threshold closes local history only.
    let rows = replay(memory_store(), vec![observe(true, 0), observe(false, 90)]);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].listened_ms, 90_000);
    assert_eq!(rows[0].deliveries, 0);
}

fn replay(case: &Case, final_state: PlayState) -> Vec<Recent> {
    let mut item = QueueItem::new(TrackUri::parse("fixture.flac"));
    item.artist = case.artist.clone();
    item.title = case.title.clone();
    let (tx, rx) = unbounded();
    let control = Control { tx };
    let observe = |state, at, position_ms: u64| {
        control
            .tx
            .send(Message::Observe {
                owner: true,
                revision: 1,
                state,
                item: Some(Box::new(item.clone())),
                position: position_ms as f64 / 1000.0,
                duration: case.duration_ms.unwrap_or_default() as f64 / 1000.0,
                at,
            })
            .unwrap();
    };

    let mut at = Instant::now();
    let mut position = 0;
    for &step in &case.steps {
        match step {
            Step::Play(ms) => {
                observe(PlayState::Playing, at, position);
                at += Duration::from_millis(ms);
                position += ms;
            }
            Step::Pause(ms) => {
                observe(PlayState::Paused, at, position);
                at += Duration::from_millis(ms);
            }
            Step::SeekTo(target) => {
                // Settle the synthetic clock before ManualEnd samples real time.
                observe(PlayState::Paused, at, position);
                control.seek_end();
                position = target;
            }
        }
    }
    observe(final_state, at, position);
    drop(control);

    let snapshot = Arc::new(Mutex::new(Snapshot::default()));
    run(rx, memory_store(), all_enabled(), snapshot.clone());
    Arc::into_inner(snapshot)
        .unwrap()
        .into_inner()
        .unwrap()
        .recent
}
