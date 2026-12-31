use super::*;
use crate::playlist::uri::TrackUri;
use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Read};
use std::net::TcpListener;
use std::sync::OnceLock;

const STAR: Provider = Provider::Starlisten;

fn credentials() -> Credentials {
    serde_json::from_value(json!({
        "starlisten": {
            "server":"https://listen.example.invalid",
            "device_id":Uuid::new_v4().to_string(),
            "owner_id":Uuid::new_v4().to_string(),
            "token":"a".repeat(64)
        },
        "lastfm":{"api_key":"api","api_secret":"secret","session_key":"session"},
        "listenbrainz":{"token":"fixture"}
    }))
    .unwrap()
}

fn item() -> QueueItem {
    let mut item = QueueItem::new(TrackUri::parse("private/path/song.flac"));
    item.artist = Some("  Zoë 月 ".into());
    item.title = Some("Étude".into());
    item
}

fn open(path: &std::path::Path) -> Store {
    let mut conn = Connection::open(path).unwrap();
    migrate_schema(&mut conn).unwrap();
    Store { conn, index: None }
}

fn queue(db: &Store, c: &Credentials, title: &str) -> i64 {
    let mut track = item();
    track.title = Some(title.into());
    let id = db.start(&track, Some(180000), 1).unwrap();
    starlisten::Event::queue_fixture(&db.conn, id, &c.starlisten);
    id
}

fn states(store: &Store) -> Vec<String> {
    store
        .conn
        .prepare(
            "SELECT state FROM scrobble_delivery WHERE provider='starlisten' ORDER BY history_id",
        )
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap()
}

// Use the real serializer, HTTP client and receipt parser against loopback.
// A missing status deliberately withholds headers past the client deadline.
fn exchange(store: &Store, c: &Credentials, status: u16, statuses: &[&str]) -> (Value, Reply) {
    exchange_from(store, c, status, statuses, false)
}

fn exchange_from(
    store: &Store,
    c: &Credentials,
    status: u16,
    statuses: &[&str],
    mobile: bool,
) -> (Value, Reply) {
    let batch = c
        .starlisten
        .pending(&store.conn, now_secs(), mobile)
        .unwrap()
        .unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let mut local = serde_json::to_value(&c.starlisten).unwrap();
    local["server"] = json!(format!("http://{}", listener.local_addr().unwrap()));
    let local: starlisten::Credentials = serde_json::from_value(local).unwrap();
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .proxy(None)
        .http_status_as_error(false)
        .timeout_global(Some(Duration::from_millis(if status == 0 {
            300
        } else {
            3000
        })))
        .build()
        .into();
    let worker = thread::spawn(move || local.send(&agent, wire::Request::Batch(batch)));
    let (mut socket, _) = listener.accept().unwrap();
    socket
        .set_read_timeout(Some(Duration::from_secs(3)))
        .unwrap();
    let mut reader = BufReader::new(&socket);
    let headers: Vec<_> = reader
        .by_ref()
        .lines()
        .map(|s| s.unwrap().to_ascii_lowercase())
        .take_while(|s| !s.is_empty())
        .collect();
    assert_eq!(headers[0], "post /v1/listens http/1.1");
    assert!(headers.contains(&format!("authorization: bearer {}", "a".repeat(64))));
    let size = headers
        .iter()
        .find_map(|h| h.strip_prefix("content-length: "))
        .unwrap()
        .parse()
        .unwrap();
    let mut body = vec![0; size];
    reader.read_exact(&mut body).unwrap();
    let payload: Value = serde_json::from_slice(&body).unwrap();
    if status != 0 {
        let results = statuses
            .iter()
            .enumerate()
            .map(|(i, s)| {
                json!({
                    "event_id":payload["listens"][i]["event_id"],"status":s
                })
            })
            .collect::<Vec<_>>();
        let response = json!({"results":results}).to_string();
        write!(socket,"HTTP/1.1 {status} Test\r\nRetry-After: 120\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{response}",response.len()).unwrap();
    }
    (payload, worker.join().unwrap())
}

fn attempt(c: &Credentials, ids: Vec<i64>) -> Attempt {
    Attempt {
        provider: STAR,
        auth: c.fingerprint(STAR),
        ids,
    }
}

#[test]
fn timeout_restart_mixed_receipts_and_private_rows() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("activity.sqlite");
    let store = open(&path);
    let creds = credentials();
    let ids = ["one", "two", "three", "four"].map(|s| queue(&store, &creds, s));
    for tag in [
        "file:///private/song",
        "Authorization: Basic abc",
        "/music/path",
        "https://example.invalid",
        &"a".repeat(64),
    ] {
        queue(&store, &creds, tag);
    }
    queue(&store, &credentials(), "other device");
    let (original, reply) = exchange(&store, &creds, 0, &[]);
    assert_eq!(reply, Err(Failure::Temporary(None)));
    let sent = original["listens"].as_array().unwrap();
    assert_eq!(sent.len(), 4);
    assert_eq!(sent[0]["started_at"], "1970-01-01T00:00:01Z");
    assert_eq!(sent[0]["artist"], "  Zoë 月 ");
    assert_eq!(sent[0].as_object().unwrap().len(), 7);
    assert!(!original.to_string().contains("private"));
    let attempt = attempt(&creds, ids.to_vec());
    let now = now_secs();
    attempt.record(&store.conn, now, &reply).unwrap();
    assert!(creds
        .starlisten
        .pending(&store.conn, now + 29, false)
        .unwrap()
        .is_none());
    assert!(creds
        .starlisten
        .pending(&store.conn, now + 30, false)
        .unwrap()
        .is_some());
    store
        .conn
        .execute("UPDATE play_history SET title='changed'", [])
        .unwrap();
    drop(store);

    let store = open(&path);
    assert!(creds
        .starlisten
        .pending(&store.conn, now, false)
        .unwrap()
        .is_none());
    store.retry_all().unwrap();
    let (_, partial) = exchange(&store, &creds, 200, &["accepted"]);
    assert_eq!(partial, Err(Failure::Temporary(None)));
    let (retry, reply) = exchange(
        &store,
        &creds,
        200,
        &["accepted", "invalid", "duplicate", "conflict"],
    );
    assert_eq!(original, retry);
    attempt.record(&store.conn, now, &reply).unwrap();
    store.retry_all().unwrap();
    assert_eq!(
        states(&store),
        [
            "sent", "rejected", "sent", "rejected", "rejected", "rejected", "rejected", "rejected",
            "rejected", "queued"
        ]
    );
    assert!(creds
        .starlisten
        .pending(&store.conn, now, false)
        .unwrap()
        .is_none());
}

#[test]
fn rate_limit_backoff_and_authentication_survive_reopen_and_manual_retry() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("activity.sqlite");
    let store = open(&path);
    let creds = Arc::new(credentials());
    let id = queue(&store, &creds, "first");
    let attempt = attempt(&creds, vec![id]);
    let now = now_secs();
    let (_, limited) = exchange(&store, &creds, 429, &[]);
    assert!(matches!(limited,Err(Failure::Temporary(Some(t))) if t>=now+120));
    assert_eq!(
        retry_after("Sun, 06 Nov 1994 08:49:37 GMT"),
        Some(784111777)
    );
    assert_eq!(retry_after("invalid"), None);
    attempt.record(&store.conn, now, &limited).unwrap();
    queue(&store, &creds, "new arrival");
    drop(store);
    let store = open(&path);
    let paused = |s: &Store| {
        s.retry_all().unwrap();
        let mut ch = Channel::default();
        ch.tick(s, STAR, true, creds.clone(), None, |_, _, _| {
            panic!("paused")
        })
        .unwrap();
        assert!(ch.pending.is_none());
    };
    paused(&store);
    for (i, delay) in [60, 120, 240, 480, 960, 1920, 3600, 3600]
        .into_iter()
        .enumerate()
    {
        let now = now + 200 + (i as i64) * 4000;
        attempt
            .record(&store.conn, now, &Err(Failure::Temporary(None)))
            .unwrap();
        assert_eq!(
            store
                .conn
                .query_row("SELECT retry_at FROM scrobble_pause", [], |r| r
                    .get::<_, i64>(0))
                .unwrap(),
            now + delay
        );
    }
    store.retry_all().unwrap();
    for code in [408, 503] {
        let (_, failure) = exchange(&store, &creds, code, &[]);
        assert!(matches!(failure,Err(Failure::Temporary(Some(t))) if t>=now+120));
    }
    for code in [401, 403] {
        let (_, failure) = exchange(&store, &creds, code, &[]);
        assert_eq!(failure, Err(Failure::Credentials));
        attempt.record(&store.conn, now, &failure).unwrap();
    }
    drop(store);
    let store = open(&path);
    paused(&store);
    assert!(!creds.authenticated(&store.conn, STAR).unwrap());
    for field in ["server", "device_id", "owner_id"] {
        let mut other = serde_json::to_value(&*creds).unwrap();
        other["starlisten"][field] = if field == "server" {
            json!("https://other.example.invalid")
        } else {
            json!(Uuid::new_v4().to_string())
        };
        let other: Credentials = serde_json::from_value(other).unwrap();
        assert!(other
            .starlisten
            .pending(&store.conn, now_secs(), false)
            .unwrap()
            .is_none());
    }
    let mut new = serde_json::to_value(&*creds).unwrap();
    new["starlisten"]["token"] = json!("b".repeat(64));
    let new: Credentials = serde_json::from_value(new).unwrap();
    assert!(new.authenticated(&store.conn, STAR).unwrap());
    let mut ch = Channel::default();
    ch.tick(&store, STAR, true, Arc::new(new), None, |_, _, _| {
        Ok(vec![Outcome::Sent, Outcome::Sent])
    })
    .unwrap();
    while ch.pending.is_some() {
        ch.poll(&store.conn).unwrap();
        thread::yield_now();
    }
    assert_eq!(states(&store), ["sent", "sent"]);
}

#[test]
fn request_rejection_splits_batch_and_lastfm_ignores_only_one_row() {
    let store = open(std::path::Path::new(":memory:"));
    let creds = credentials();
    let a = queue(&store, &creds, "bad");
    let b = queue(&store, &creds, "good");
    let now = now_secs();
    let (_, bad) = exchange(&store, &creds, 400, &[]);
    assert_eq!(bad, Err(Failure::Rejected));
    attempt(&creds, vec![a, b])
        .record(&store.conn, now, &bad)
        .unwrap();
    assert_eq!(
        creds
            .starlisten
            .pending(&store.conn, now, false)
            .unwrap()
            .unwrap()
            .ids,
        [a]
    );
    attempt(&creds, vec![a])
        .record(&store.conn, now, &bad)
        .unwrap();
    assert_eq!(
        creds
            .starlisten
            .pending(&store.conn, now, false)
            .unwrap()
            .unwrap()
            .ids,
        [b]
    );
    let (_, ok) = exchange(&store, &creds, 200, &["accepted"]);
    attempt(&creds, vec![b])
        .record(&store.conn, now, &ok)
        .unwrap();
    assert_eq!(states(&store), ["rejected", "sent"]);
    let body = json!({"scrobbles":{"scrobble":[{"ignoredMessage":{"code":"1"}},{"ignoredMessage":{"code":0}}]}});
    assert!(matches!(
        lastfm_outcomes(&body, 2).unwrap()[..],
        [Outcome::Rejected(_), Outcome::Sent]
    ));
}

// Run in a child so neither ambient credentials nor a user's activity store
// can be read. Stall the first star/LISTEN batch until after shutdown.
#[test]
fn stalled_upload_does_not_block_playback_other_providers_or_shutdown() {
    const CHILD: &str = "STARAMP_TEST_STALLED_UPLOAD";
    if std::env::var_os(CHILD).is_none() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("credentials.toml"),
            toml::to_string(&credentials()).unwrap(),
        )
        .unwrap();
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .arg("activity::delivery::tests::stalled_upload_does_not_block_playback_other_providers_or_shutdown")
            .arg("--exact")
            .env(CHILD, "1")
            .env("STARAMP_DIR", dir.path())
            .env("STARAMP_CONFIG_DIR", dir.path())
            .status().unwrap();
        assert!(status.success());
        return;
    }

    static STALL: OnceLock<(Sender<()>, Receiver<()>)> = OnceLock::new();
    let (start, started) = unbounded();
    let (release, stop) = unbounded();
    STALL.set((start, stop)).unwrap();
    let credentials = Credentials::load().unwrap();
    let store = Store::open().unwrap();
    let view = Store::open().unwrap();
    let (tx, rx) = unbounded();
    let snapshot = Arc::new(Mutex::new(Snapshot::default()));
    let out = snapshot.clone();
    let (done, shutdown) = unbounded();
    let enabled = Scrobble {
        starlisten: true,
        lastfm: true,
        listenbrainz: true,
    };
    let worker = thread::spawn(move || {
        run_with(rx, store, enabled, out, |_, _, job| match job {
            Job::Starlisten(wire::Request::Batch(_)) => {
                let (start, stop) = STALL.get().unwrap();
                start.send(()).unwrap();
                stop.recv_timeout(Duration::from_secs(10)).unwrap();
                Err(Failure::Temporary(None))
            }
            Job::Legacy(batch) => Ok(batch.iter().map(|_| Outcome::Sent).collect()),
            _ => Ok(vec![]),
        });
        done.send(()).unwrap();
    });
    let base = Instant::now();
    let observe = |revision, elapsed, state| {
        tx.send(Message::Observe {
            owner: true,
            revision,
            state,
            item: Some(Box::new(item())),
            position: 0.0,
            duration: 180.0,
            at: base + Duration::from_secs(elapsed),
        })
        .unwrap()
    };
    let limit = Duration::from_secs(3);
    for n in 0..3 {
        observe(n, n * 100, PlayState::Playing);
        observe(n, n * 100 + 90, PlayState::Stopped);
        if n == 0 {
            started.recv_timeout(limit).unwrap();
        }
    }
    let start = Instant::now();
    loop {
        let rows = snapshot.lock().unwrap().recent.clone();
        if rows.len() == 3
            && rows
                .iter()
                .all(|row| row.sent == 2 && row.listened_ms == 90000 && row.outcome == "played")
        {
            break;
        }
        assert!(start.elapsed() < limit);
        thread::sleep(Duration::from_millis(10));
    }
    tx.send(Message::Shutdown).unwrap();
    shutdown.recv_timeout(limit).unwrap();
    worker.join().unwrap();
    assert!(started.is_empty());
    assert_eq!(states(&view), ["queued"; 3]);
    release.send(()).unwrap();
    drop(view);

    let reopened = Store::open().unwrap();
    let (batch, ok) = exchange(
        &reopened,
        &credentials,
        200,
        &["duplicate", "accepted", "accepted"],
    );
    let ids: Vec<_> = batch["listens"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v["event_id"].as_str().unwrap())
        .collect();
    assert_eq!(
        ids.iter().collect::<std::collections::HashSet<_>>().len(),
        3
    );
    let pending = credentials
        .starlisten
        .pending(&reopened.conn, now_secs(), false)
        .unwrap()
        .unwrap();
    attempt(&credentials, pending.ids)
        .record(&reopened.conn, now_secs(), &ok)
        .unwrap();
    assert_eq!(states(&reopened), ["sent"; 3]);
}

// Run only via scripts/test-starlisten.sh. The test CA and write token live
// in the disposable cluster directory and are never installed on the host.
#[test]
#[ignore = "requires the isolated star/LISTEN TLS and PostgreSQL fixture"]
fn service_replay_after_lost_acknowledgement() {
    use ureq::tls::{Certificate, RootCerts, TlsConfig};
    let dir = std::path::PathBuf::from(std::env::var_os("STARLISTEN_FIXTURE").unwrap());
    let cert = Certificate::from_pem(&std::fs::read(dir.join("cert.pem")).unwrap()).unwrap();
    let agent: ureq::Agent = starcore::net::builder("staramp-test")
        .proxy(None)
        .https_only(true)
        .max_redirects(0)
        .tls_config(
            TlsConfig::builder()
                .root_certs(RootCerts::from([cert]))
                .build(),
        )
        .build()
        .into();
    let token = std::fs::read_to_string(dir.join("device")).unwrap();
    let creds = Credentials {
        starlisten: starlisten::Credentials::request(
            &agent,
            "https://127.0.0.1:8443".into(),
            token.trim(),
        )
        .unwrap(),
        ..Default::default()
    };
    let path = dir.join("activity.sqlite");
    let store = open(&path);
    for title in ["One", "Two", "Three"] {
        queue(&store, &creds, title);
    }
    let submit = |s: &Store| {
        let batch = creds
            .starlisten
            .pending(&s.conn, now_secs(), false)
            .unwrap()
            .unwrap();
        assert_eq!(batch.ids.len(), 3);
        let attempt = attempt(&creds, batch.ids.clone());
        let result = creds.starlisten.send(&agent, wire::Request::Batch(batch));
        assert_eq!(
            result,
            Ok(vec![Outcome::Sent, Outcome::Sent, Outcome::Sent])
        );
        (attempt, result)
    };
    // Simulate exit after server commit, before recording any receipt.
    drop(submit(&store));
    drop(store);
    let store = open(&path);
    let (attempt, result) = submit(&store);
    attempt.record(&store.conn, now_secs(), &result).unwrap();
    assert_eq!(states(&store), ["sent"; 3]);
    let session = Uuid::new_v4();
    let start = creds.starlisten.start(session, "AC/DC", "Listen").unwrap();
    for request in [
        start,
        wire::update("heartbeat", session),
        wire::update("stop", session),
    ] {
        assert_eq!(creds.starlisten.send(&agent, request), Ok(vec![]));
    }
}

fn mobile_listen() -> mobile::Listen {
    serde_json::from_value(json!({
        "device_id": Uuid::new_v4().to_string(), "occurrence_id": Uuid::new_v4().to_string(),
        "track_id": "t_recording", "started_at": 123, "listened_ms": 90000
    }))
    .unwrap()
}

#[test]
fn mobile_receipt_commits_only_with_all_enabled_rows() {
    let mut store = open(std::path::Path::new(":memory:"));
    let creds = credentials();
    let mut event = mobile_listen();
    let enabled = Scrobble {
        starlisten: true,
        listenbrainz: true,
        lastfm: false,
    };
    let record = |s: &mut Store, event: &mobile::Listen, track: &QueueItem, duration| {
        event.record(s, track, duration, enabled, &creds)
    };
    for duration in [None, Some(30000), Some(180002), Some(600000)] {
        assert_eq!(
            record(&mut store, &event, &item(), duration).unwrap(),
            mobile::Receipt::Ineligible
        );
    }
    for title in [None, Some(" "), Some("/private/song.flac")] {
        let mut track = item();
        track.title = title.map(String::from);
        assert_eq!(
            record(&mut store, &event, &track, Some(180000)).unwrap(),
            mobile::Receipt::Ineligible
        );
    }
    store
        .conn
        .execute_batch(
            "CREATE TRIGGER fail BEFORE INSERT ON starlisten_event
        BEGIN SELECT RAISE(ABORT, 'test'); END;",
        )
        .unwrap();
    assert!(record(&mut store, &event, &item(), Some(180000)).is_err());
    for table in [
        "play_history",
        "track_stat",
        "scrobble_delivery",
        "mobile_receipt",
        "starlisten_event",
    ] {
        assert!(!store
            .conn
            .prepare(&format!("SELECT 1 FROM {table}"))
            .unwrap()
            .exists([])
            .unwrap());
    }
    store.conn.execute_batch("DROP TRIGGER fail").unwrap();
    let first = record(&mut store, &event, &item(), Some(180000)).unwrap();
    assert!(matches!(first, mobile::Receipt::Accepted(_)));
    assert_eq!(
        record(&mut store, &event, &item(), Some(180000)).unwrap(),
        first
    );
    // A different device can independently choose the same local occurrence.
    event.device_id = Uuid::new_v4().to_string();
    let second = record(&mut store, &event, &item(), Some(180000)).unwrap();
    assert_ne!(first, second);
    event.occurrence_id = Uuid::new_v4().to_string();
    let replay = record(&mut store, &event, &item(), Some(180000)).unwrap();
    assert_ne!(second, replay);
    assert_eq!(store.recent(10).unwrap().len(), 3);
    assert!(store
        .recent(10)
        .unwrap()
        .iter()
        .all(|row| row.deliveries == 2));
    assert!(store.pending(Provider::Lastfm, true).unwrap().is_empty());
}

#[test]
fn mobile_offline_provider_recovers_without_resubmitting_desktop() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("activity.sqlite");
    let mut store = open(&path);
    let creds = Arc::new(credentials());
    let desktop = queue(&store, &creds, "desktop");
    for provider in [Provider::Lastfm, Provider::Listenbrainz] {
        Store::insert_delivery(&store.conn, desktop, provider).unwrap();
    }
    let enabled = Scrobble {
        starlisten: true,
        lastfm: true,
        listenbrainz: true,
    };
    let listen = mobile_listen();
    let receipt = listen
        .record(&mut store, &item(), Some(180000), enabled, &creds)
        .unwrap();
    let mobile::Receipt::Accepted(event_id) = &receipt else {
        panic!()
    };
    let mobile = store.recent(1).unwrap()[0].id;
    assert_ne!(desktop, mobile);

    // Hold a provider lease while another host tries the same row.
    for provider in [Provider::Lastfm, Provider::Listenbrainz] {
        let mut channel = Channel::mobile();
        channel
            .tick(&store, provider, true, creds.clone(), None, |_, _, job| {
                let Job::Legacy(batch) = job else { panic!() };
                assert_eq!(batch.len(), 1);
                assert_eq!(batch[0].title, "Étude");
                Ok(vec![Outcome::Sent])
            })
            .unwrap();
        let mut other = Channel::mobile();
        other
            .tick(
                &store,
                provider,
                true,
                creds.clone(),
                None,
                |_, _, _| panic!(),
            )
            .unwrap();
        assert!(other.pending.is_none());
        while channel.pending.is_some() {
            channel.poll(&store.conn).unwrap();
            thread::yield_now();
        }
        let desktop_batch = store.pending(provider, false).unwrap();
        assert_eq!(desktop_batch.len(), 1);
        assert_eq!(desktop_batch[0].id, desktop);
    }
    let (original, timeout) = exchange_from(&store, &creds, 0, &[], true);
    assert_eq!(timeout, Err(Failure::Temporary(None)));
    assert_eq!(original["listens"][0]["event_id"], *event_id);
    let upload = attempt(&creds, vec![mobile]);
    upload.record(&store.conn, now_secs(), &timeout).unwrap();
    drop(store);

    let mut store = open(&path);
    assert_eq!(
        listen
            .record(
                &mut store,
                &item(),
                Some(180000),
                Scrobble::default(),
                &creds
            )
            .unwrap(),
        receipt
    );
    assert!(creds
        .starlisten
        .pending(&store.conn, now_secs(), true)
        .unwrap()
        .is_none());
    store.retry_all().unwrap();
    let (retry, reply) = exchange_from(&store, &creds, 200, &["duplicate"], true);
    assert_eq!(original, retry);
    upload.record(&store.conn, now_secs(), &reply).unwrap();
    // Run both workers against the same database. Only the desktop play is left.
    for provider in Provider::ALL {
        let mut channel = Channel::default();
        channel
            .tick(&store, provider, true, creds.clone(), None, |_, _, _| {
                Ok(vec![Outcome::Sent])
            })
            .unwrap();
        assert_eq!(channel.pending.as_ref().unwrap().0.ids, [desktop]);
        while channel.pending.is_some() {
            channel.poll(&store.conn).unwrap();
            thread::yield_now();
        }
        for mut idle in [Channel::mobile(), channel] {
            idle.tick(
                &store,
                provider,
                true,
                creds.clone(),
                None,
                |_, _, _| panic!(),
            )
            .unwrap();
            assert!(idle.pending.is_none());
        }
    }
    let rows = store.recent(10).unwrap();
    assert_eq!(rows.len(), 2);
    assert!(rows.iter().all(|row| row.sent == 3 && row.deliveries == 3));
    assert!(!store
        .conn
        .prepare(
            "SELECT 1 FROM scrobble_delivery WHERE attempts !=
        CASE WHEN history_id=?1 AND provider='starlisten' THEN 2 ELSE 1 END"
        )
        .unwrap()
        .exists([mobile])
        .unwrap());
}
