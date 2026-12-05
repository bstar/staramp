//! The rack while Apple Music fills it: the source switch in the player's
//! header, and the browser in the playlist's place.
//!
//! Drawn natively, like the rest of the rack, from the same STAR/TUNES state
//! the terminal panels draw. Clicks come back as `source:*` and `am-*`
//! actions through [`Rack::cloud_action`].
use super::*;

use crate::cloud::Source;
use startunes::tunes::{Purpose, Row, Severity, Tab};

const ROW_H: u16 = 22;
const TAB_ADVANCE: u16 = 7;
const SWITCH_ADVANCE: u16 = 7;

impl Rack<'_> {
    /// LOCAL · APPLE MUSIC · ..., after the player's title: the sources set
    /// up on this machine, or nothing when the local collection is the only
    /// one. The active source sits on an accent plate.
    pub(super) fn source_switch(&self, s: &mut Surface, w: u16, c: &Colors) {
        // Past the "S T A R / A M P" title, and clear of the bit-perfect
        // badge and settings on the right.
        let mut x = 176u16;
        let sources = self.app.cloud.switchable();
        if sources.is_empty() {
            return;
        }
        let total: u16 = sources
            .iter()
            .map(|src| src.label().len() as u16 * SWITCH_ADVANCE + 24)
            .sum();
        if x + total > w.saturating_sub(230) {
            return;
        }
        for &source in sources {
            let text = source.label();
            let width = text.len() as u16 * SWITCH_ADVANCE;
            let plate = R::new(x - 8, 9, width + 16, 20);
            let active = source == self.app.cloud.source;
            let action = format!("source:{}", source.name());
            let hovered = self.skin.hovered.as_deref() == Some(action.as_str());
            if active {
                s.fill(plate, &c.accent, 3);
            } else if hovered {
                s.fill(plate, &c.raised, 3);
            }
            classic::label(
                s,
                R::new(x, 7, width + 4, 24),
                text,
                if active { &c.inset } else { &c.ink },
                10,
                active,
            );
            s.hits.push(HitRegion {
                rect: plate,
                action,
            });
            x += width + 24;
        }
    }

    /// The Apple Music browser, in the playlist's place.
    pub(super) fn cloud_browser(&mut self, w: u16, h: u16, c: &Colors, font: u16) -> Surface {
        let mut s = self.window(w, h, c, "APPLE MUSIC", font);
        let t = self.app.cloud.tunes();
        let crumb = format!("\u{b7} {}", t.breadcrumb());
        classic::label(
            &mut s,
            R::new(130, 7, w.saturating_sub(300), 24),
            crate::ui::panels::player::truncate(&crumb, usize::from(w.saturating_sub(300) / 8)),
            &crate::embed::skin::tone(&self.palette(), "#bbc6d5", true),
            12,
            false,
        );
        let t = self.app.cloud.tunes();

        // Tabs.
        let mut x = 22u16;
        let tabs_y = 42;
        for (i, tab) in Tab::ALL.into_iter().enumerate() {
            let label = tab.label();
            let width = label.chars().count() as u16 * TAB_ADVANCE;
            if x + width > w - 24 {
                break;
            }
            let active = tab == t.tab;
            classic::label(
                &mut s,
                R::new(x, tabs_y, width + 4, 22),
                label,
                if active { &c.accent } else { &c.ink },
                11,
                active,
            );
            if active {
                s.fill(R::new(x, tabs_y + 21, width, 2), &c.accent, 0);
            }
            s.hits.push(HitRegion {
                rect: R::new(x - 6, tabs_y, width + 12, 24),
                action: format!("am-tab:{i}"),
            });
            x += width + 20;
        }

        // Search or new-playlist field.
        let mut top = tabs_y + 32;
        let field = if let Some(p) = &t.prompt {
            Some(("new playlist:", p.text.clone(), true))
        } else if t.tab == Tab::Search && t.stack.len() == 1 {
            Some(("search", t.search.text.clone(), t.search.editing))
        } else {
            None
        };
        if let Some((label, text, editing)) = field {
            let well = R::new(14, top, w - 28, 28);
            s.fill(well, &c.inset, 3);
            if editing {
                s.nodes.push(Primitive::Border {
                    rect: well,
                    color: c.accent.clone(),
                    radius: 3,
                });
            }
            let lw = label.len() as u16 * 7 + 14;
            classic::label(
                &mut s,
                R::new(24, top + 2, lw, 24),
                label,
                &c.accent,
                11,
                true,
            );
            let shown = if text.is_empty() && !editing {
                "click here or press / to search Apple Music and your library".to_string()
            } else if editing {
                format!("{text}\u{258f}")
            } else {
                text
            };
            classic::label(
                &mut s,
                R::new(24 + lw, top + 2, w.saturating_sub(lw + 60), 24),
                shown,
                if editing { &c.ink } else { &c.dim },
                font.saturating_sub(1),
                false,
            );
            s.hits.push(HitRegion {
                rect: well,
                action: "am-search".into(),
            });
            top += 36;
        }

        // The list.
        let footer_y = s.height - 34;
        let well = R::new(10, top, w - 20, footer_y.saturating_sub(top + 6));
        s.fill(well, &c.inset, 0);
        let visible = (well.height / ROW_H).max(1) as usize;
        // browse_key pages by the list's height.
        t.hits.list = Rect::new(0, 0, 1, visible as u16);
        let playing = t
            .status
            .track
            .as_ref()
            .map(|tr| (tr.name.clone(), tr.artist.clone()));
        let [r, g, b] = self.palette().selected;
        let selection = crate::theme::color::Rgb::parse_hex(&c.inset)
            .expect("browser well color")
            .mix(crate::theme::color::Rgb::new(r, g, b), 0.5)
            .to_hex();
        let focused = self.app.panels.focus == Focus::Playlist;
        let row_font = font.saturating_sub(1);
        let t = self.app.cloud.tunes();
        let level = t.level_mut();
        level.follow(visible);
        let scroll = level.scroll;
        s.hits.push(HitRegion {
            rect: well,
            action: "am-body".into(),
        });
        if level.rows.is_empty() {
            let msg = if level.loading {
                "loading\u{2026}"
            } else if matches!(level.purpose, Purpose::AddTo(_)) {
                "you have no playlists of your own"
            } else {
                "nothing here"
            };
            classic::label(
                &mut s,
                R::new(well.x + 12, well.y + 8, well.width - 24, 28),
                msg,
                &c.dim,
                row_font,
                false,
            );
        }
        for (line, (i, row)) in level
            .rows
            .iter()
            .enumerate()
            .skip(scroll)
            .take(visible)
            .enumerate()
        {
            let r = R::new(
                well.x + 4,
                well.y + line as u16 * ROW_H,
                well.width - 8,
                ROW_H,
            );
            match row {
                Row::Heading(text) => {
                    classic::label(
                        &mut s,
                        R::new(r.x + 8, r.y, r.width - 16, ROW_H),
                        text.to_uppercase(),
                        &c.dim,
                        row_font.saturating_sub(1),
                        true,
                    );
                }
                Row::Item(item) => {
                    let cursor = i == level.cursor;
                    let is_playing = playing
                        .as_ref()
                        .is_some_and(|(n, a)| *n == item.name && *a == item.artist);
                    if cursor {
                        s.fill(r, if focused { &selection } else { &c.raised }, 0);
                    }
                    let right = if item.kind().is_song() {
                        startunes::panels::clock(item.duration_ms as f64 / 1000.0)
                    } else if item.track_count > 0 {
                        format!("{} {}", item.track_count, item.kind().tag())
                    } else {
                        item.kind().tag().to_string()
                    };
                    let right_w = right.chars().count() as u16 * 8 + 8;
                    let right_x = r.x + r.width - right_w - 8;
                    classic::label(
                        &mut s,
                        R::new(right_x, r.y, right_w, ROW_H),
                        right,
                        &c.dim,
                        row_font,
                        false,
                    );
                    let mut text_end = right_x.saturating_sub(8);
                    if let Some(quality) = item.quality() {
                        let qw = quality.len() as u16 * 7 + 8;
                        let qx = text_end.saturating_sub(qw);
                        classic::label(
                            &mut s,
                            R::new(qx, r.y, qw, ROW_H),
                            quality,
                            &c.accent,
                            row_font.saturating_sub(2),
                            true,
                        );
                        text_end = qx.saturating_sub(8);
                    }
                    let marker = if is_playing {
                        "\u{266a}"
                    } else if item.explicit {
                        "E"
                    } else {
                        ""
                    };
                    if !marker.is_empty() {
                        classic::label(
                            &mut s,
                            R::new(r.x + 8, r.y, 16, ROW_H),
                            marker,
                            &c.accent,
                            row_font,
                            false,
                        );
                    }
                    let sub = item.subtitle();
                    let line = if sub.is_empty() {
                        item.name.clone()
                    } else {
                        format!("{} \u{b7} {sub}", item.name)
                    };
                    let text_x = r.x + 28;
                    let text_w = text_end.saturating_sub(text_x);
                    classic::label(
                        &mut s,
                        R::new(text_x, r.y, text_w, ROW_H),
                        crate::ui::panels::player::truncate(&line, usize::from(text_w / 8)),
                        if is_playing || cursor {
                            &c.accent
                        } else {
                            &c.ink
                        },
                        row_font,
                        is_playing,
                    );
                }
            }
            s.hits.push(HitRegion {
                rect: r,
                action: format!("am-row:{i}"),
            });
        }

        // Footer: what is happening, then the keys.
        let status = if let Some(busy) = &t.busy {
            Some((format!("\u{2026} {busy}"), c.dim.clone()))
        } else {
            t.notice.as_ref().map(|n| {
                (
                    n.text.clone(),
                    if n.severity == Severity::Error {
                        "#e06c75".to_string()
                    } else {
                        c.accent.clone()
                    },
                )
            })
        };
        let hint = if t.search.editing || t.prompt.is_some() {
            "\u{21b5} done \u{b7} esc cancel"
        } else if matches!(t.level().purpose, Purpose::AddTo(_)) {
            "\u{21b5} add here \u{b7} esc cancel"
        } else {
            "\u{21b5} open \u{b7} p play \u{b7} a add \u{b7} A to playlist \u{b7} L love \u{b7} / search \u{b7} esc back"
        };
        let hint_w = (hint.chars().count() as u16 * 7).min(w / 2);
        classic::label(
            &mut s,
            R::new(w - 18 - hint_w, footer_y, hint_w, 24),
            hint,
            &c.dim,
            10,
            false,
        );
        // Where the sound comes out, as a switch: the Mac's own output
        // (whatever device it is set to), or streamed to this machine.
        let here = self.app.cloud.here();
        let chip = if here {
            match crate::cloud::live::format() {
                Some(f) => format!(
                    "\u{25cf} PLAYING HERE \u{b7} LOSSLESS STREAM {}",
                    startunes::engine::khz(f.rate)
                ),
                None => "\u{25cf} PLAYING HERE \u{b7} CONNECTING TO THE MAC".to_string(),
            }
        } else {
            "\u{25cb} PLAYING ON THE MAC \u{b7} CLICK FOR HERE".to_string()
        };
        let chip_w = chip.chars().count() as u16 * 7 + 16;
        let plate = R::new(18, footer_y + 3, chip_w, 18);
        if here {
            s.fill(plate, &c.accent, 3);
        }
        classic::label(
            &mut s,
            R::new(26, footer_y, chip_w, 24),
            &chip,
            if here { &c.inset } else { &c.accent },
            10,
            true,
        );
        s.hits.push(HitRegion {
            rect: plate,
            action: "am-route".into(),
        });
        if let Some((text, color)) = status {
            let left = 30 + chip_w;
            let room = w.saturating_sub(hint_w + 60 + left);
            classic::label(
                &mut s,
                R::new(left, footer_y, room, 24),
                crate::ui::panels::player::truncate(&text, usize::from(room / 7)),
                &color,
                11,
                false,
            );
        }
        s
    }

    /// The rack's Apple Music controls. Returns whether `name` was one.
    pub(super) fn cloud_action(&mut self, name: &str) -> bool {
        if let Some(source) = name.strip_prefix("source:") {
            self.app.set_source(Source::parse(source));
            return true;
        }
        if !name.starts_with("am-") {
            return false;
        }
        if name.starts_with("am-route") {
            // Apple Music only plays here: the chip reconnects the stream.
            if !self.app.cloud.here() {
                self.app.cloud_route();
            }
            return true;
        }
        self.app.panels.focus = Focus::Playlist;
        let t = self.app.cloud.tunes();
        if let Some(i) = name
            .strip_prefix("am-tab:")
            .and_then(|i| i.parse::<usize>().ok())
        {
            if let Some(tab) = Tab::ALL.get(i) {
                t.set_tab(*tab);
            }
        } else if name == "am-search" {
            if t.tab != Tab::Search {
                t.set_tab(Tab::Search);
            }
            if t.prompt.is_none() {
                t.search.editing = true;
                t.search.cursor = t.search.text.chars().count();
            }
        } else if let Some(i) = name
            .strip_prefix("am-row:")
            .and_then(|i| i.parse::<usize>().ok())
        {
            t.search.editing = false;
            let level = t.level_mut();
            if matches!(level.rows.get(i), Some(Row::Item(_))) {
                if level.cursor == i {
                    t.open();
                } else {
                    level.cursor = i;
                }
            }
        }
        true
    }

    /// Wheel over the browser. Returns whether it was there.
    pub(super) fn cloud_scroll(&mut self, target: Option<&str>, up: bool) -> bool {
        if !self.app.cloud.active() || !target.is_some_and(|a| a.starts_with("am-")) {
            return false;
        }
        self.app
            .cloud
            .tunes()
            .level_mut()
            .step(if up { -3 } else { 3 });
        true
    }
}
