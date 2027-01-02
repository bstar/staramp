//! Compact listening-history panel with network-delivery status.

use starcore::chrome::rgb;
use starcore::ratatui::buffer::Buffer;
use starcore::ratatui::layout::Rect;
use starcore::ratatui::style::{Modifier, Style};
use starcore::ratatui::widgets::Widget;

use crate::activity::Snapshot;
use crate::theme::Theme;

pub const PANEL_ROWS: u16 = 8;
pub const VISIBLE_ROWS: usize = 5;

pub struct HistoryView<'a> {
    pub theme: &'a Theme,
    pub snapshot: &'a Snapshot,
    pub focused: bool,
    /// The selected listen's position in `snapshot.recent`.
    pub selected: Option<usize>,
    /// First recent listen shown; zero is the newest.
    pub scroll: usize,
    /// Where this frame's scrollbar is recorded, so a later press or drag can
    /// find it. See `App::bars`.
    pub bars: &'a mut starcore::chrome::scrollbar::Scrollbars<super::Bar>,
}

fn provider_summary(snapshot: &Snapshot) -> String {
    let mut parts: Vec<String> = snapshot
        .providers
        .iter()
        .filter(|p| p.configured)
        .map(|p| {
            format!(
                "{} {}",
                p.provider.label(),
                if p.enabled { "ON" } else { "OFF" }
            )
        })
        .collect();
    if snapshot.pending > 0 {
        parts.push(format!("{} pending", snapshot.pending));
    }
    if parts.is_empty() {
        "LOCAL ACTIVITY".into()
    } else {
        parts.join(" · ")
    }
}

impl Widget for HistoryView<'_> {
    fn render(self, area: Rect, buf: &mut Buffer) {
        let t = self.theme;
        super::frame::frame(
            area,
            buf,
            &super::frame::Frame {
                theme: t,
                focused: self.focused,
                title: "activity",
                detail: None,
                heading: false,
                badge: None,
                footer: None,
                words: super::header::PLAIN,
            },
        );
        let inner = super::header::body(area);
        let header = super::header::rect(area);
        let status_x = header.x.saturating_add(1);
        let status_right = super::header::slots(area, super::header::PLAIN)
            .first()
            .map(|(_, r)| r.x.saturating_sub(2))
            .unwrap_or_else(|| header.x.saturating_add(header.width).saturating_sub(1));
        let status_width = status_right.saturating_sub(status_x) as usize;
        if header.height > 0 && status_width > 0 {
            buf.set_string(
                status_x,
                header.y,
                super::player::truncate(&provider_summary(self.snapshot), status_width),
                Style::default()
                    .fg(rgb(t.row_meta_fg))
                    .add_modifier(Modifier::BOLD),
            );
        }
        if inner.width == 0 || inner.height == 0 {
            return;
        }

        for (i, row) in self
            .snapshot
            .recent
            .iter()
            .skip(self.scroll)
            .take(VISIBLE_ROWS)
            .enumerate()
        {
            let y = inner.y + i as u16;
            if y >= inner.y + inner.height {
                break;
            }
            let state = row.state();
            let state_w = state.chars().count() as u16;
            let name_w = inner.width.saturating_sub(state_w + 4) as usize;
            let selected = self.selected == Some(self.scroll + i);
            let mut name = Style::default().fg(rgb(t.row_fg));
            if selected {
                name = Style::default()
                    .fg(rgb(t.row_selected_fg))
                    .bg(rgb(t.row_selected_bg));
                buf.set_style(
                    Rect {
                        y,
                        height: 1,
                        ..inner
                    },
                    name,
                );
            }
            buf.set_string(
                inner.x + 1,
                y,
                super::player::truncate(&row.name(), name_w),
                name,
            );
            if inner.width > state_w + 2 {
                buf.set_string(
                    inner.x + inner.width - state_w - 1,
                    y,
                    state,
                    Style::default().fg(rgb(if row.errors > 0 {
                        t.error
                    } else {
                        t.row_meta_fg
                    })),
                );
            }
        }

        let visible = inner.height.min(VISIBLE_ROWS as u16);
        let list = Rect {
            height: visible,
            ..inner
        };
        self.bars.draw(
            super::Bar::History,
            super::scrollbar::track(area, list),
            buf,
            t,
            self.snapshot.recent.len() as u32,
            self.scroll as u32,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::activity::{Provider, ProviderStatus};

    #[test]
    fn unconfigured_services_are_not_advertised_as_off() {
        let snapshot = Snapshot {
            providers: vec![
                ProviderStatus {
                    provider: Provider::Lastfm,
                    enabled: false,
                    configured: false,
                    pending: 0,
                    username: String::new(),
                    server: None,
                },
                ProviderStatus {
                    provider: Provider::Listenbrainz,
                    enabled: false,
                    configured: true,
                    pending: 0,
                    username: "listener".into(),
                    server: None,
                },
            ],
            ..Snapshot::default()
        };
        assert_eq!(provider_summary(&snapshot), "ListenBrainz OFF");
    }

    #[test]
    fn no_configured_service_leaves_local_history_only() {
        let snapshot = Snapshot {
            providers: vec![ProviderStatus {
                provider: Provider::Lastfm,
                enabled: true,
                configured: false,
                pending: 0,
                username: String::new(),
                server: None,
            }],
            ..Snapshot::default()
        };
        assert_eq!(provider_summary(&snapshot), "LOCAL ACTIVITY");
    }

    #[test]
    fn dragging_the_history_scrollbar_scrolls_it() {
        use crate::activity::Recent;
        use crate::ui::panels::Bar;
        use starcore::chrome::scrollbar::Scrollbars;

        let theme = crate::theme::builtin::load("cosmic").unwrap();
        let recent: Vec<Recent> = (0..20)
            .map(|i| Recent {
                uri: format!("track{i}.flac"),
                ..Recent::default()
            })
            .collect();
        let snapshot = Snapshot {
            recent,
            ..Snapshot::default()
        };
        let area = Rect::new(0, 0, 40, 12);
        let mut buf = Buffer::empty(area);
        let mut bars: Scrollbars<Bar> = Scrollbars::new();
        HistoryView {
            theme: &theme,
            snapshot: &snapshot,
            focused: true,
            selected: None,
            scroll: 0,
            bars: &mut bars,
        }
        .render(area, &mut buf);

        let track = bars
            .track_of(Bar::History)
            .expect("a scrollbar was drawn and recorded");

        // A press past the thumb, at the bottom of the track, jumps it there.
        let (bar, above) = bars
            .press(track.x, track.y + track.height - 1)
            .expect("the press landed on the recorded bar");
        assert_eq!(bar, Bar::History);
        assert!(
            above > 0,
            "a press at the bottom of the track should scroll down"
        );
        assert_eq!(bars.held(), Some(Bar::History));

        // Dragging back to the top of the track scrolls back toward zero --
        // a free offset, unlike the playlist's, so there is no cursor to
        // carry along with it.
        let (bar, dragged_to_top) = bars.drag(track.y).expect("still held");
        assert_eq!(bar, Bar::History);
        assert!(
            dragged_to_top < above,
            "dragging to the top of the track should scroll back up"
        );

        assert!(bars.release(), "something was held to release");
        assert_eq!(bars.held(), None);
        assert!(bars.drag(track.y).is_none(), "nothing is held any more");
    }

    #[test]
    fn the_selected_listen_is_highlighted() {
        use crate::activity::Recent;
        use crate::ui::panels::Bar;
        use starcore::chrome::scrollbar::Scrollbars;

        let theme = crate::theme::builtin::load("cosmic").unwrap();
        let snapshot = Snapshot {
            recent: (0..8)
                .map(|i| Recent {
                    id: i,
                    uri: format!("track{i}.flac"),
                    ..Recent::default()
                })
                .collect(),
            ..Snapshot::default()
        };
        let area = Rect::new(0, 0, 40, 12);
        let mut buf = Buffer::empty(area);
        let mut bars: Scrollbars<Bar> = Scrollbars::new();
        HistoryView {
            theme: &theme,
            snapshot: &snapshot,
            focused: true,
            selected: Some(4),
            scroll: 2,
            bars: &mut bars,
        }
        .render(area, &mut buf);
        let body = super::super::header::body(area);
        let bg = |row: u16| buf[(body.x + 2, body.y + row)].bg;
        // Listen 4 is the third row on show when the list starts at 2.
        assert_eq!(bg(2), rgb(theme.row_selected_bg));
        assert_ne!(bg(1), rgb(theme.row_selected_bg));
    }
}
