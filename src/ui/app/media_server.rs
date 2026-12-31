//! Local-only administration. No credentials or invites in the mirrored view.
use super::{on_off, settings::Row, App, KeyCode, KeyEvent, Overlay, Setting};
use crate::media::{
    desktop::Status,
    devices::{Device, Grant, Registry},
};
use std::time::{Duration, Instant};
use uuid::Uuid;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Command {
    Open,
    Hosting(bool, i64),
    Name,
    Grant(Grant),
    Pair,
    Cancel,
    Revoke(Uuid),
    Info,
}

pub(super) struct Panel {
    db: Registry,
    status: Status,
    devices: Vec<Device>,
    recent: Vec<String>,
    refreshed: Instant,
    pending: Option<u32>,
    code: Option<String>,
    grants: Vec<Grant>,
    name: String,
    editing: Option<String>,
    confirming: Option<Uuid>,
    message: Option<&'static str>,
}

const ACCESS: [(Grant, &str); 3] = [
    (Grant::Library, "Library"),
    (Grant::Playback, "Playback"),
    (Grant::RemoteControl, "Remote control"),
];

impl Panel {
    fn open() -> anyhow::Result<Self> {
        let db = Registry::open()?;
        let mut panel = Self {
            status: db.status()?,
            db,
            devices: vec![],
            recent: vec![],
            refreshed: Instant::now(),
            pending: None,
            code: None,
            grants: vec![Grant::Library],
            name: "Phone".into(),
            editing: None,
            confirming: None,
            message: None,
        };
        panel.read()?;
        Ok(panel)
    }

    fn read(&mut self) -> anyhow::Result<()> {
        self.refreshed = Instant::now();
        self.status = self.db.status()?;
        let pending = self.db.pending(self.code.as_deref())?;
        if !matches!(pending, Some((true, _))) {
            self.code = None;
        }
        self.pending = pending.map(|(_, seconds)| seconds);
        self.devices = self.db.list()?;
        self.recent = self.db.recent()?;
        if self.pending.is_some() || self.status.address.is_none() {
            self.editing = None;
        }
        Ok(())
    }

    fn rows(&self) -> (String, Vec<(Row, Setting)>) {
        use Command::*;
        let s = &self.status;
        let state = if s.error.is_some() {
            "Failed"
        } else if s.address.is_some() {
            if s.headless {
                "Online · headless"
            } else {
                "Online"
            }
        } else if s.stopping {
            "Stopping…"
        } else if s.enabled || s.headless {
            "Starting…"
        } else {
            "Off"
        };
        let mut rows = vec![];
        let mut push = |row, cmd| rows.push((row, Setting::Media(cmd)));
        push(
            Row::setting("Hosting", state),
            if s.stopping {
                Info
            } else {
                Hosting(!(s.enabled || s.headless), s.generation)
            },
        );
        if let Some(addr) = s.address {
            push(Row::action(format!("https://{addr}")), Info);
        }
        if let Some(err) = &s.error {
            push(Row::action(err), Info);
            push(Row::action("Retry hosting"), Hosting(true, s.generation));
        }
        if let Some(message) = self.message {
            push(Row::action(message), Info);
        }
        if let Some(seconds) = self.pending {
            push(
                Row::setting(
                    "Cancel pairing",
                    format!("{}:{:02} left", seconds / 60, seconds % 60),
                ),
                Cancel,
            );
            if let Some(code) = &self.code {
                push(
                    Row::action("One-time code · enter both lines together"),
                    Info,
                );
                let (first, second) = code.split_at(32);
                push(Row::action(first), Info);
                push(Row::action(second), Info);
            } else {
                push(Row::action("Code issued in another window"), Info);
            }
        } else if s.address.is_some() {
            let label = self
                .editing
                .as_ref()
                .map_or_else(|| self.name.clone(), |text| format!("{text}▏"));
            push(Row::setting("Device name", label), Name);
            for (grant, label) in ACCESS {
                push(
                    Row::setting(label, on_off(self.grants.contains(&grant))),
                    Grant(grant),
                );
            }
            push(Row::action("Start pairing · 5 minutes"), Pair);
        }
        push(
            Row::setting("Paired devices", self.devices.len().to_string()),
            Info,
        );
        for device in &self.devices {
            let Ok(id) = Uuid::parse_str(&device.id) else {
                continue;
            };
            let grants = ACCESS
                .iter()
                .filter_map(|(grant, label)| device.allows(*grant).then_some(*label))
                .collect::<Vec<_>>()
                .join(" · ");
            if self.recent.contains(&device.id) {
                push(Row::setting(&device.name, "Active in last minute"), Info);
            } else {
                push(Row::action(&device.name), Info);
            }
            push(Row::action(grants), Info);
            let label = if self.confirming == Some(id) {
                "Confirm revoke"
            } else {
                "Revoke access…"
            };
            push(Row::setting(label, &device.id[..8]), Revoke(id));
        }
        ("Private HTTPS · this library".into(), rows)
    }

    fn apply(&mut self, command: Command) -> anyhow::Result<()> {
        self.message = None;
        let confirming = self.confirming.take();
        if command != Command::Name {
            self.editing = None;
        }
        match command {
            Command::Open | Command::Info => {}
            Command::Hosting(enabled, generation) => self.db.set_hosting(generation, enabled)?,
            Command::Name => {
                if let Some(text) = self.editing.take() {
                    if !text.trim().is_empty() {
                        self.name = text.trim().to_owned();
                    }
                } else {
                    self.editing = Some(String::new());
                }
            }
            Command::Grant(grant) => {
                if self.grants.contains(&grant) {
                    self.grants.retain(|g| *g != grant);
                } else {
                    self.grants.push(grant);
                }
            }
            Command::Pair if self.grants.is_empty() => {
                self.message = Some("Choose at least one permission")
            }
            Command::Pair => {
                self.code = Some(
                    self.db
                        .pair(&self.name, &self.grants, self.status.generation)?,
                );
                // A new pairing always starts with the least privileged grant.
                self.grants = vec![Grant::Library];
            }
            Command::Cancel => self.db.cancel()?,
            Command::Revoke(id) if confirming == Some(id) => self.db.revoke(id)?,
            Command::Revoke(id) => self.confirming = Some(id),
        }
        Ok(())
    }
}

impl App {
    pub(super) fn media_rows(&self) -> (String, Vec<(Row, Setting)>) {
        self.media.as_ref().map(Panel::rows).unwrap_or_else(|| {
            (
                "Check media-devices.sqlite permissions".into(),
                vec![(Row::action("Retry"), Setting::Media(Command::Open))],
            )
        })
    }

    pub(super) fn media_action(&mut self, command: Command) {
        if command == Command::Open {
            self.media = Panel::open().ok();
            if let Some(settings) = self.over.settings.take() {
                self.open_overlay(settings.panel, Overlay::Media);
            }
            return;
        }
        if let Some(panel) = &mut self.media {
            if panel.apply(command).is_err() {
                panel.message = Some("Change failed. Check access and retry.");
            }
            if panel.read().is_err() {
                self.media = None;
            }
        }
        self.refresh_settings();
        if command == Command::Pair {
            if let Some(settings) = &mut self.over.settings {
                if let Some(position) = settings
                    .items
                    .iter()
                    .position(|item| *item == Setting::Media(Command::Cancel))
                {
                    settings.cursor = position;
                }
            }
        }
    }

    pub(super) fn poll_server(&mut self) {
        if !self
            .over
            .settings
            .as_ref()
            .is_some_and(|s| s.kind == Overlay::Media)
        {
            self.media = None;
        } else if let Some(panel) = &mut self.media {
            if panel.refreshed.elapsed() >= Duration::from_millis(500) {
                if panel.read().is_err() {
                    self.media = None;
                }
                self.refresh_settings();
            }
        }
    }

    pub(super) fn media_key(&mut self, key: KeyEvent) -> bool {
        let Some(panel) = &mut self.media else {
            return false;
        };
        let Some(text) = &mut panel.editing else {
            return false;
        };
        match key.code {
            KeyCode::Esc => panel.editing = None,
            KeyCode::Enter => self.media_action(Command::Name),
            KeyCode::Backspace => {
                text.pop();
            }
            KeyCode::Char(c)
                if (c.is_alphanumeric() || " -_'".contains(c)) && text.chars().count() < 20 =>
            {
                text.push(c)
            }
            _ => {}
        }
        self.refresh_settings();
        true
    }
}
