//! Restart the real worker in separate processes with synthetic credentials.
use super::*;
use crate::playlist::uri::TrackUri;
use std::process::Command;
use uuid::Uuid;

#[test]
fn starlisten_queues_only_new_owner_plays_across_restarts() {
    const PHASE: &str = "STARAMP_TEST_LISTEN_PHASE";
    if let Ok(phase) = std::env::var(PHASE) {
        run_phase(&phase);
        return;
    }

    let root = tempfile::tempdir().unwrap();
    let db = Connection::open(root.path().join("activity.sqlite")).unwrap();
    let phase = |name| {
        let child = Command::new(std::env::current_exe().unwrap())
            .arg("activity::tests::new_plays::starlisten_queues_only_new_owner_plays_across_restarts")
            .arg("--exact")
            .env(PHASE, name)
            .env("STARAMP_DIR", root.path())
            .env("STARAMP_CONFIG_DIR", root.path())
            .output()
            .unwrap();
        assert!(
            child.status.success(),
            "{name}: {}",
            String::from_utf8_lossy(&child.stdout)
        );
    };
    let ids = || {
        db.prepare("SELECT event_id FROM starlisten_event ORDER BY history_id")
            .unwrap()
            .query_map([], |row| row.get::<_, String>(0))
            .unwrap()
            .map(|id| Uuid::parse_str(&id.unwrap()).unwrap())
            .collect::<Vec<_>>()
    };
    let deliveries = || {
        db.query_row(
            "SELECT count(*) FROM scrobble_delivery WHERE provider='starlisten'",
            [],
            |r| r.get::<_, i64>(0),
        )
        .unwrap()
    };

    phase("history");
    assert_eq!(
        db.query_row(
            "SELECT count(*) FROM play_history WHERE local_play=1",
            [],
            |row| row.get::<_, i64>(0)
        )
        .unwrap(),
        3
    );
    assert!(ids().is_empty());
    assert_eq!(deliveries(), 0);
    let credentials = root.path().join("credentials.toml");
    let owner = Uuid::new_v4().to_string();
    let device = Uuid::new_v4().to_string();
    std::fs::write(&credentials, format!(
        "[starlisten]\nserver='https://listen.example.invalid'\nowner_id='{owner}'\ndevice_id='{device}'\ntoken='{}'\n",
        "a".repeat(64)
    )).unwrap();
    phase("enable");
    assert_eq!(deliveries(), 0);
    phase("play");
    let first = ids();
    assert_eq!(first.len(), 1);
    assert_eq!(first[0].get_version_num(), 4);
    assert_eq!(deliveries(), 1);
    db.execute(
        "UPDATE play_history SET title='edited',duration_ms=200000",
        [],
    )
    .unwrap();
    std::fs::write(credentials, "").unwrap();
    phase("restart");
    assert_eq!(ids(), first);
    assert_eq!(deliveries(), 1);
    assert!(db
        .prepare(
            "SELECT 1 FROM starlisten_event e JOIN play_history h ON h.id=e.history_id
         JOIN scrobble_delivery d USING(history_id)
         WHERE d.state='queued' AND e.started_at=h.started_at AND e.duration_ms=180000
           AND e.artist='  Zoë 月 ' AND e.title='Étude' AND e.album='夜'
           AND e.source='staramp' AND e.server='https://listen.example.invalid'
           AND e.owner_id=?1 AND e.device_id=?2"
        )
        .unwrap()
        .exists(params![owner, device])
        .unwrap());

    phase("replay");
    let both = ids();
    assert_eq!(both.len(), 2);
    assert_eq!(both[0], first[0]);
    assert_ne!(both[0], both[1]);
    assert_eq!(deliveries(), 2);
    assert!(db
        .prepare(
            "SELECT 1 FROM starlisten_event WHERE device_id IS NULL
        AND server IS NULL AND owner_id IS NULL"
        )
        .unwrap()
        .exists([])
        .unwrap());
}

fn run_phase(phase: &str) {
    let store = Store::open().unwrap();
    store.reap_stale().unwrap();
    let start = Instant::now();
    let at = |ms| start + Duration::from_millis(ms);
    let mut item = QueueItem::new(TrackUri::parse("private/track.flac"));
    item.artist = Some("  Zoë 月 ".into());
    item.title = Some("Étude".into());
    item.album = Some("夜".into());
    let observe = |revision, ms, state| Message::Observe {
        owner: true,
        revision,
        state,
        item: Some(Box::new(item.clone())),
        position: 0.0,
        duration: 180.0,
        at: at(ms),
    };
    let switch = |ms, on| Message::Enabled(Provider::Starlisten, on, at(ms));
    use PlayState::{Paused, Playing, Stopped};
    let messages = match phase {
        "history" => vec![
            observe(1, 0, Playing),
            observe(1, 90000, Stopped),
            observe(2, 91000, Playing),
            observe(2, 181000, Paused),
            switch(181001, true),
            observe(2, 181002, Stopped),
            switch(181003, false),
            observe(3, 182000, Playing),
            // First threshold crossing falls between regular samples.
            switch(272001, true),
            observe(3, 273000, Stopped),
        ],
        "enable" => vec![switch(0, true), Message::Retry, Message::Shutdown],
        "play" => vec![
            observe(1, 0, Playing),
            switch(89999, true),
            observe(1, 90000, Playing),
            switch(90001, false),
            switch(90002, true),
            observe(1, 91000, Playing),
            // Disconnect mid-play without a final observation.
        ],
        "restart" => vec![observe(1, 0, Stopped), Message::Retry, Message::Shutdown],
        "replay" => vec![observe(1, 0, Playing), observe(1, 90000, Stopped)],
        _ => unreachable!(),
    };
    let (tx, rx) = unbounded();
    for msg in messages {
        tx.send(msg).unwrap();
    }
    drop(tx);
    let enabled = Scrobble {
        starlisten: matches!(phase, "restart" | "replay"),
        ..Default::default()
    };
    // Exercise only qualification. No synthetic credential should reach a network.
    run_with(rx, store, enabled, Arc::default(), |_, _, _| {
        Err(Failure::Temporary(None))
    });
}
