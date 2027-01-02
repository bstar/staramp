//! Exercise the public commands on an isolated copy of the v2 schema.
use std::fs;
use std::path::Path;
use std::process::Command;

use rusqlite::Connection;
use serde_json::Value;

fn invoke(dir: &Path, args: &[&str]) -> std::process::Output {
    let output = Command::new(env!("CARGO_BIN_EXE_staramp"))
        .env("STARAMP_DIR", dir)
        .env("STARAMP_CONFIG_DIR", dir)
        .env("XDG_RUNTIME_DIR", dir)
        .env("HOME", dir)
        .arg("scrobble")
        .args(args)
        .output()
        .unwrap();
    for stream in [&output.stdout, &output.stderr] {
        let text = String::from_utf8_lossy(stream);
        assert!(!text.contains("private-") && !text.contains(&"a".repeat(64)));
    }
    output
}

fn scrobble(dir: &Path, args: &[&str]) -> String {
    let output = invoke(dir, args);
    assert!(output.status.success());
    String::from_utf8(output.stdout).unwrap()
}

#[test]
fn starlisten_new_install_and_invalid_saved_connection() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let private = root.join("credentials.toml");
    let status = scrobble(root, &["status"]);
    for name in ["Last.fm", "ListenBrainz", "str/LISTEN"] {
        let line = status.lines().find(|line| line.starts_with(name)).unwrap();
        assert!(
            line.contains("disabled")
                && line.contains("not authenticated")
                && line.contains("0 pending")
        );
    }
    let test = || {
        let output = invoke(root, &["test", "starlisten"]);
        assert!(!output.status.success());
        assert!(String::from_utf8_lossy(&output.stderr).contains("connect str/LISTEN first"));
    };
    test();
    assert!(!private.exists());
    let invalid = format!(
        "[starlisten]\nserver='https://private-token@listen.example.invalid'\ntoken='{}'\nowner_id='{}'\ndevice_id='{}'\n",
        "a".repeat(64), uuid::Uuid::new_v4(), uuid::Uuid::new_v4()
    );
    fs::write(&private, &invalid).unwrap();
    test();
    assert!(!scrobble(root, &["status"]).contains("example.invalid"));
    let snapshot: Value = serde_json::from_str(&scrobble(root, &["snapshot"])).unwrap();
    assert!(snapshot["providers"][2].get("server").is_none());
    assert_eq!(fs::read_to_string(&private).unwrap(), invalid);
}

#[test]
fn upgrades_a_copy_without_changing_accounts_or_delivery_state() {
    let isolated = tempfile::tempdir().unwrap();
    let root = isolated.path();
    let original = root.join("v2.sqlite");
    let db = Connection::open(&original).unwrap();
    db.execute_batch(
        "PRAGMA user_version=2;
         CREATE TABLE play_history(
           id INTEGER PRIMARY KEY, uri TEXT NOT NULL, artist TEXT, title TEXT,
           album TEXT, year INTEGER, album_artist TEXT, track_no INTEGER,
           started_at INTEGER NOT NULL, ended_at INTEGER, duration_ms INTEGER,
           listened_ms INTEGER NOT NULL DEFAULT 0, outcome TEXT NOT NULL DEFAULT 'playing',
           local_play INTEGER NOT NULL DEFAULT 0, updated_at INTEGER NOT NULL);
         CREATE TABLE scrobble_delivery(
           history_id INTEGER NOT NULL REFERENCES play_history(id) ON DELETE CASCADE,
           provider TEXT NOT NULL, state TEXT NOT NULL DEFAULT 'pending',
           attempts INTEGER NOT NULL DEFAULT 0, next_retry_at INTEGER NOT NULL DEFAULT 0,
           submitted_at INTEGER, last_error TEXT, PRIMARY KEY(history_id, provider));
         INSERT INTO play_history(id,uri,started_at,ended_at,outcome,updated_at) VALUES
           (1,'one',1,2,'played',2),(2,'two',3,4,'played',4),(3,'three',5,NULL,'playing',5);
         INSERT INTO scrobble_delivery VALUES
           (1,'lastfm','pending',0,0,NULL,NULL),(1,'listenbrainz','sent',2,44,55,NULL),
           (2,'lastfm','blocked',4,777,NULL,'denied'),(2,'listenbrainz','retry',3,888,NULL,'busy');",
    ).unwrap();
    drop(db);
    let copy = root.join("activity.sqlite");
    fs::copy(&original, &copy).unwrap();
    let config = root.join("config.toml");
    let private = root.join("credentials.toml");
    let flags = "[scrobble]\nlastfm = true\nlistenbrainz = false\n";
    let accounts = r#"
        [lastfm]
        api_key = "private-key"
        api_secret = "private-secret"
        session_key = "private-session"
        username = "first"
        [listenbrainz]
        token = "private-token"
        username = "second"
    "#;
    fs::write(&config, flags).unwrap();
    fs::write(&private, accounts).unwrap();
    for _ in 0..2 {
        let snapshot: Value = serde_json::from_str(&scrobble(root, &["snapshot"])).unwrap();
        assert_eq!(
            snapshot["providers"],
            serde_json::json!([
                {"name":"Last.fm","enabled":true,"authenticated":true,"username":"first","pending":2},
                {"name":"ListenBrainz","enabled":false,"authenticated":true,"username":"second","pending":1},
                {"name":"str/LISTEN","enabled":false,"authenticated":false,"username":"","pending":0}
            ])
        );
        assert_eq!(snapshot["pending"], 3);
        for (index, state) in ["playing", "error", "partial"].iter().enumerate() {
            assert_eq!(snapshot["recent"][index]["state"], *state);
        }
        let status = scrobble(root, &["status"]);
        assert!(status.contains("str/LISTEN") && !status.contains("queue only"));
        assert_eq!(fs::read_to_string(&private).unwrap(), accounts);
        assert_eq!(fs::read_to_string(&config).unwrap(), flags);
        let db = Connection::open(&copy).unwrap();
        db.execute("ATTACH DATABASE ?1 AS old", [original.to_str().unwrap()])
            .unwrap();
        for table in ["play_history", "scrobble_delivery"] {
            for (a, b) in [("main", "old"), ("old", "main")] {
                let sql = format!("SELECT * FROM {a}.{table} EXCEPT SELECT * FROM {b}.{table}");
                assert!(!db.prepare(&sql).unwrap().exists([]).unwrap());
            }
        }
        assert_eq!(
            db.query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0))
                .unwrap(),
            6
        );
        assert!(!db
            .prepare("PRAGMA foreign_key_check")
            .unwrap()
            .exists([])
            .unwrap());
    }

    // A device token is private, independent of the opt-in switch and
    // removable without touching the other authorizations or the queue.
    let connected = format!(
        "{accounts}
        [starlisten]
        server = 'https://listen.example.invalid'
        token = '{}'
        owner_id = '{}'
        device_id = '{}'
        ",
        "a".repeat(64),
        uuid::Uuid::new_v4(),
        uuid::Uuid::new_v4()
    );
    fs::write(&private, &connected).unwrap();
    fs::write(&config, format!("{flags}starlisten = true\n")).unwrap();
    let db = Connection::open(&copy).unwrap();
    // Recreate a v3 queue on the isolated copy. An earlier delivery has
    // no recorded account and must never inherit the new connection.
    db.execute_batch(
        "DROP TABLE mobile_receipt; DROP TABLE starlisten_event;
         PRAGMA user_version=3;
         INSERT INTO scrobble_delivery(history_id,provider,state) VALUES(1,'starlisten','queued');",
    )
    .unwrap();
    let snapshot: Value = serde_json::from_str(&scrobble(root, &["snapshot"])).unwrap();
    assert_eq!(snapshot["providers"][2]["authenticated"], true);
    assert_eq!(
        snapshot["providers"][2]["server"],
        "https://listen.example.invalid"
    );
    assert_eq!(snapshot["providers"][2]["enabled"], true);
    assert_eq!(snapshot["providers"][2]["pending"], 1);
    let status = scrobble(root, &["status"]);
    assert!(status.lines().any(|line| line.starts_with("str/LISTEN")
        && line.contains("https://listen.example.invalid")
        && line.contains("1 pending")));
    assert_eq!(fs::read_to_string(&private).unwrap(), connected);
    scrobble(root, &["logout", "starlisten"]);
    let after: Value = serde_json::from_str(&scrobble(root, &["snapshot"])).unwrap();
    assert_eq!(after["providers"][2]["authenticated"], false);
    assert_eq!(after["providers"][2]["enabled"], false);
    assert_eq!(after["pending"], 4);
    assert!(!db
        .prepare("SELECT 1 FROM starlisten_event")
        .unwrap()
        .exists([])
        .unwrap());
    let before: toml::Table = toml::from_str(accounts).unwrap();
    let saved: toml::Table = toml::from_str(&fs::read_to_string(&private).unwrap()).unwrap();
    for (index, key) in ["lastfm", "listenbrainz"].iter().enumerate() {
        assert_eq!(before[*key], saved[*key]);
        assert_eq!(snapshot["providers"][index], after["providers"][index]);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            fs::metadata(private).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }
}
