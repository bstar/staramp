use super::*;
use crate::activity::{Handle, Provider};
use starcore::ratatui::buffer::Buffer;
use std::fs;

fn overlay(app: &mut App) -> String {
    let area = Rect::new(0, 0, 120, 24);
    let mut buf = Buffer::empty(area);
    app.draw_overlays(area, &mut buf);
    buf.content.iter().map(|c| c.symbol()).collect()
}

fn wait_until(mut ready: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while !ready() {
        assert!(Instant::now() < deadline, "worker did not respond");
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn starlisten_activity_settings() {
    // Keep the real credential writer and activity worker in a private home.
    const CHILD: &str = "STARAMP_TEST_ACTIVITY_SETTINGS";
    if std::env::var_os(CHILD).is_none() {
        let dir = tempfile::tempdir().unwrap();
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "ui::app::connection_tests::starlisten_activity_settings",
            ])
            .env(CHILD, "1")
            .env("HOME", dir.path())
            .env("STARAMP_DIR", dir.path())
            .env("STARAMP_CONFIG_DIR", dir.path())
            .env("XDG_RUNTIME_DIR", dir.path())
            .status()
            .unwrap();
        assert!(status.success());
        return;
    }
    let root = crate::paths::base_dir().unwrap();
    let vfs = Arc::new(crate::vfs::Vfs::local(root));
    let player = Player::new_embedded(vfs, None, None).unwrap();
    // Skip desktop integrations and use the actual activity worker.
    let mut app = App::build_player(Arc::new(player), vec![], &Default::default(), true).unwrap();
    app.activity = Handle::spawn(Default::default(), None).unwrap();
    app.open_settings(Focus::History);
    for provider in Provider::ALL {
        let settings = app.over.settings.as_ref().unwrap();
        let i = settings
            .items
            .iter()
            .position(|s| *s == Setting::Scrobble(provider))
            .unwrap();
        assert!(settings.rows[i].value.starts_with("off · 0 pending"));
    }
    for provider in Provider::ALL {
        for enabled in [true, false] {
            app.apply_setting(Setting::Scrobble(provider));
            wait_until(|| app.settings_now().scrobble.enabled(provider) == enabled);
            let switches = app.settings_now().scrobble;
            for other in Provider::ALL {
                assert_eq!(switches.enabled(other), other == provider && enabled);
            }
        }
    }

    let file = crate::paths::credentials_file().unwrap();
    assert!(!file.exists());
    let accounts =
        "[lastfm]\nsession_key='private-session'\n[listenbrainz]\ntoken='private-token'\n";
    fs::write(&file, accounts).unwrap();
    let enter = KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE);
    app.apply_setting(Setting::AuthStarlisten);
    assert!(app.auth_paste("https://listen.example.invalid/"));
    app.dispatch_key(enter);
    assert!(app.auth_paste("bad-device-token"));
    let screen = overlay(&mut app);
    assert!(screen.contains("••••") && screen.contains("listen.example.invalid"));
    assert!(!screen.contains("bad-device-token"));
    app.dispatch_key(enter);
    wait_until(|| {
        app.poll_auth();
        matches!(app.edit.auth, Some(AuthInput::StarlistenResult { .. }))
    });
    let screen = overlay(&mut app);
    assert!(screen.contains("failed") && !screen.contains("bad-device-token"));
    assert_eq!(fs::read_to_string(&file).unwrap(), accounts);

    // Simulate a validated response arriving before the UI polls the worker.
    let checked = || {
        let credentials = serde_json::from_value(serde_json::json!({
            "server": "https://listen.example.invalid", "token": "a".repeat(64),
            "device_id": uuid::Uuid::new_v4(), "owner_id": uuid::Uuid::new_v4()
        }))
        .unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        tx.send(Ok(StarlistenCheck::Connect(credentials))).unwrap();
        AuthInput::CheckingStarlisten(rx)
    };
    app.edit.auth = Some(checked());
    app.dispatch_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
    app.poll_auth();
    assert_eq!(fs::read_to_string(&file).unwrap(), accounts);
    app.edit.auth = Some(checked());
    app.poll_auth();
    assert!(overlay(&mut app).contains("Connected"));
    let saved: toml::Table = toml::from_str(&fs::read_to_string(&file).unwrap()).unwrap();
    let before: toml::Table = toml::from_str(accounts).unwrap();
    for (provider, fields) in before {
        for (key, value) in fields.as_table().unwrap() {
            assert_eq!(&saved[&provider][key], value);
        }
    }
    assert_eq!(app.settings_now().scrobble, Default::default());
    app.dispatch_key(enter);
    wait_until(|| {
        app.refresh_settings();
        overlay(&mut app).contains("listen.example.invalid")
    });
    assert!(!overlay(&mut app).contains("aaaa"));
}
