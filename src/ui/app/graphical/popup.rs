//! Native layout for the existing settings and track actions. Keep the data
//! and commands shared with ASCII, but never truncate them into terminal cells.
use super::*;
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

const FONT: u16 = 12;
const ADVANCE: usize = 8; // Leave room for the terminal's monospace font.
const LINE: u16 = 20;

pub(super) fn wrap(text: &str, columns: usize) -> Vec<String> {
    let mut lines = Vec::new();
    let mut line = String::new();
    let mut width = 0;
    for c in text.chars() {
        let n = c.width().unwrap_or(0);
        if c == '\n' {
            lines.push(std::mem::take(&mut line));
            width = 0;
        } else if width + n > columns.max(1) && !line.is_empty() {
            // Prefer word boundaries; split long paths/tokens only when they
            // cannot fit on a line. Preserve every character of the value.
            let tail = line
                .char_indices()
                .rev()
                .find(|(_, ch)| ch.is_whitespace())
                .map(|(at, ch)| line.split_off(at + ch.len_utf8()));
            lines.push(std::mem::take(&mut line));
            line = tail.unwrap_or_default();
            width = line.width();
            if width + n > columns.max(1) {
                lines.push(std::mem::take(&mut line));
                width = 0;
            }
        }
        if c != '\n' {
            line.push(c);
            width += n;
        }
    }
    lines.push(line);
    lines
}

impl Rack<'_> {
    pub(super) fn resume_popup(&mut self, s: &mut Surface, c: &Colors) -> bool {
        let Some(session) = &self.app.over.resume else {
            self.resume_scroll = 0;
            self.resume_fresh = false;
            return false;
        };
        self.overlay = true;
        self.app.bars.begin_frame();
        let width = 760.min(s.width - 32);
        let inner = width - 40;
        let mut rows = Vec::new();
        if session.view_only {
            rows.push((session.describe(), c.accent.clone(), true));
        } else {
            if !session.artist.is_empty() {
                rows.push((session.artist.clone(), c.accent.clone(), true));
            }
            rows.push((
                if session.title.is_empty() {
                    session.uri.clone()
                } else {
                    session.title.clone()
                },
                c.ink.clone(),
                true,
            ));
        }
        rows.push((String::new(), c.dim.clone(), false));
        rows.push((session.describe_context(), c.ink.clone(), false));
        if !session.view_only {
            rows.push((
                format!(
                    "Position {} / {}",
                    crate::ui::digits::clock(session.position),
                    crate::ui::digits::clock(session.duration)
                ),
                c.accent.clone(),
                false,
            ));
        }
        rows.push((
            format!(
                "Saved {}",
                crate::session::age(session.saved_at, crate::library::db::now_secs())
            ),
            c.dim.clone(),
            false,
        ));
        if let Some(view) = session.describe_view() {
            rows.push((view, c.dim.clone(), false));
        }
        if !self.app.over.resume_playlist_available {
            rows.push((
                "The saved playlist is unavailable. Resume will use the library.".into(),
                c.accent.clone(),
                false,
            ));
        }
        let lines = rows
            .iter()
            .flat_map(|(text, color, bold)| {
                wrap(text, usize::from(inner) / ADVANCE)
                    .into_iter()
                    .map(move |line| (line, color, *bold))
            })
            .collect::<Vec<_>>();
        let header = 52;
        let footer = 86;
        let height = (lines.len() * usize::from(LINE) + usize::from(header + footer))
            .min(usize::from(s.height - 32)) as u16;
        let visible = usize::from((height - header - footer) / LINE);
        self.resume_scroll = self.resume_scroll.min(lines.len().saturating_sub(visible));
        let x = (s.width - width) / 2;
        let y = (s.height - height) / 2;
        s.hits.clear();
        self.modal_frame(s, R::new(x, y, width, height), c, false);
        s.hits.push(HitRegion {
            rect: R::new(x, y, width, height),
            action: "resume:body".into(),
        });
        classic::label(
            s,
            R::new(x + 20, y + 10, inner, 28),
            "RESUME SESSION",
            &c.accent,
            FONT,
            true,
        );
        s.fill(R::new(x + 20, y + 43, inner, 1), &c.shadow, 0);
        for (i, (text, color, bold)) in lines
            .iter()
            .skip(self.resume_scroll)
            .take(visible)
            .enumerate()
        {
            classic::label(
                s,
                R::new(x + 20, y + header + i as u16 * LINE, inner, LINE),
                text,
                color,
                FONT,
                *bold,
            );
        }
        let hint = if lines.len() > visible {
            "↑↓ scroll · Tab switch · Enter choose · N / Esc start fresh"
        } else {
            "Tab switch · Enter choose · N / Esc start fresh"
        };
        classic::label(
            s,
            R::new(x + 20, y + height - 76, inner, 20),
            hint,
            &c.dim,
            11,
            false,
        );
        for (left, text, action, selected) in [
            (
                width - 358,
                "Start fresh",
                "resume:fresh",
                self.resume_fresh,
            ),
            (width - 180, "Resume", "resume:accept", !self.resume_fresh),
        ] {
            let rect = R::new(x + left, y + height - 48, 160, 30);
            self.button(s, rect, c, text, action, FONT, selected);
        }
        true
    }

    pub(super) fn resume_key(&mut self, code: KeyCode, modifiers: KeyModifiers) -> bool {
        if self.app.over.resume.is_none()
            || !self
                .surface
                .as_ref()
                .is_some_and(|s| s.hits.iter().any(|h| h.action == "resume:body"))
        {
            return false;
        }
        match code {
            KeyCode::Tab | KeyCode::BackTab | KeyCode::Left | KeyCode::Right => {
                self.resume_fresh = !self.resume_fresh
            }
            KeyCode::Up => self.resume_scroll = self.resume_scroll.saturating_sub(1),
            KeyCode::Down => self.resume_scroll = self.resume_scroll.saturating_add(1),
            KeyCode::PageUp => self.resume_scroll = self.resume_scroll.saturating_sub(8),
            KeyCode::PageDown => self.resume_scroll = self.resume_scroll.saturating_add(8),
            KeyCode::Home => self.resume_scroll = 0,
            KeyCode::End => self.resume_scroll = usize::MAX,
            KeyCode::Enter => {
                let answer = if self.resume_fresh {
                    KeyCode::Char('n')
                } else {
                    KeyCode::Enter
                };
                self.app.answer_resume(KeyEvent::new(answer, modifiers));
            }
            _ => return false,
        }
        true
    }

    pub(super) fn resume_pointer(
        &mut self,
        action: &str,
        button: u8,
        x: u16,
        y: u16,
        pixel: Option<[u32; 2]>,
    ) -> bool {
        if self.app.over.resume.is_none() {
            return false;
        }
        let Some(surface) = &self.surface else {
            return false;
        };
        if !surface.hits.iter().any(|h| h.action == "resume:body") {
            return false;
        }
        let [px, py] = pixel.unwrap_or([
            u32::from(x) * self.viewport.width / u32::from(self.viewport.columns.max(1)),
            u32::from(y) * self.viewport.height / u32::from(self.viewport.rows.max(1)),
        ]);
        let hit = surface.hit(px as u16, py as u16).map(|h| h.action.clone());
        self.skin.hovered = hit.clone();
        match action {
            "scroll_up" => self.resume_scroll = self.resume_scroll.saturating_sub(3),
            "scroll_down" => self.resume_scroll = self.resume_scroll.saturating_add(3),
            "down" if button == 0 => match hit.as_deref() {
                Some("resume:accept") => {
                    self.app
                        .answer_resume(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
                }
                Some("resume:fresh") => {
                    self.app
                        .answer_resume(KeyEvent::new(KeyCode::Char('n'), KeyModifiers::NONE));
                }
                _ => {}
            },
            _ => {}
        }
        true
    }

    /// A real editable filter, independent of the terminal settings grid.
    /// CORE owns text editing and horizontal scrolling; AMP owns filter meaning.
    pub(super) fn filter_popup(&mut self, s: &mut Surface, c: &Colors) -> bool {
        if self.app.edit.typing.is_none() {
            return false;
        }
        self.overlay = true;
        self.app.bars.begin_frame();
        let width = 620.min(s.width - 32);
        let height = 238;
        let x = (s.width - width) / 2;
        let y = (s.height - height) / 2;
        s.hits.clear();
        s.hits.push(HitRegion {
            rect: R::new(0, 0, s.width, s.height),
            action: "filter:dismiss".into(),
        });
        self.modal_frame(s, R::new(x, y, width, height), c, false);
        s.hits.push(HitRegion {
            rect: R::new(x, y, width, height),
            action: "filter:body".into(),
        });
        classic::label(
            s,
            R::new(x + 20, y + 12, width - 80, 28),
            "FILTER PLAYLIST",
            &c.accent,
            FONT,
            true,
        );
        self.close_button(s, R::new(x + width - 44, y + 11, 30, 28), c, "filter:close");
        classic::label(
            s,
            R::new(x + 20, y + 50, width - 40, 24),
            "Match words in artist, title, album, year or path.",
            &c.dim,
            FONT,
            false,
        );
        let field = R::new(x + 20, y + 86, width - 40, 36);
        s.fill(field, &c.inset, 2);
        s.nodes.push(Primitive::Border {
            rect: field,
            color: c.accent.clone(),
            radius: 2,
        });
        s.hits.push(HitRegion {
            rect: field,
            action: "filter:field".into(),
        });
        let area = Rect::new(0, 0, (field.width - 20) / ADVANCE as u16, 1);
        let mut buffer = starcore::ratatui::buffer::Buffer::empty(area);
        let input = self.app.edit.typing.as_mut().unwrap();
        let caret = input.render(area, &mut buffer, Style::default());
        if input.is_empty() {
            classic::label(
                s,
                R::new(field.x + 10, field.y + 8, field.width - 20, 20),
                "Type words to filter…",
                &c.dim,
                FONT,
                false,
            );
        } else {
            for column in 0..area.width {
                let symbol = buffer[(column, 0)].symbol();
                if symbol.trim().is_empty() {
                    continue;
                }
                classic::label(
                    s,
                    R::new(
                        field.x + 10 + column * ADVANCE as u16,
                        field.y + 8,
                        symbol.width().max(1) as u16 * ADVANCE as u16,
                        20,
                    ),
                    symbol,
                    &c.ink,
                    FONT,
                    false,
                );
            }
        }
        if let Some((column, _)) = caret {
            s.fill(
                R::new(field.x + 10 + column * ADVANCE as u16, field.y + 9, 1, 18),
                &c.accent,
                0,
            );
        }
        classic::label(
            s,
            R::new(x + 20, y + 132, width - 40, 24),
            format!(
                "{} of {} tracks · updates as you type",
                self.app.queue.matched_count,
                self.app.queue.items.len()
            ),
            if self.app.queue.matched_count == 0 {
                &c.accent
            } else {
                &c.dim
            },
            FONT,
            false,
        );
        classic::label(
            s,
            R::new(x + 20, y + 160, width - 40, 20),
            "Enter apply · Esc cancel · Ctrl+U clear",
            &c.dim,
            11,
            false,
        );
        for (left, text, action, button_width) in [
            (20, "Clear", "filter:clear", 86),
            (width - 226, "Cancel", "filter:cancel", 96),
            (width - 122, "Apply", "filter:apply", 102),
        ] {
            self.button(
                s,
                R::new(x + left, y + 190, button_width, 30),
                c,
                text,
                action,
                FONT,
                false,
            );
        }
        true
    }

    fn album_confirmation(&mut self, s: &mut Surface, c: &Colors) -> bool {
        let Some(state) = &mut self.app.over.playlist_add else {
            return false;
        };
        let PlaylistAddStep::ConfirmAlbums(batch) = &state.step else {
            return false;
        };
        let (heading, title, actions) = App::playlist_add_rows(state);
        let width = 620.min(s.width - 32);
        let columns = usize::from(width - 48) / ADVANCE;
        let title = wrap(&title, columns);
        let lines: Vec<_> = batch
            .folders
            .iter()
            .flat_map(|path| wrap(&format!("• {}", path.display()), columns))
            .collect();
        let top = 54 + LINE * title.len() as u16;
        let shown = lines
            .len()
            .min(usize::from(s.height.saturating_sub(top + 114) / LINE).clamp(1, 12));
        let height = top + shown as u16 * LINE + 88;
        let x = (s.width - width) / 2;
        let y = s.height.saturating_sub(height) / 2;
        let scroll = state.scroll.min(lines.len() - shown);
        state.scroll = scroll;
        let cursor = state.cursor;
        self.overlay = true;
        self.app.bars.begin_frame();
        s.hits.clear();
        s.hits.push(HitRegion {
            rect: R::new(0, 0, s.width, s.height),
            action: "popup:dismiss".into(),
        });
        let frame = R::new(x, y, width, height);
        self.modal_frame(s, frame, c, true);
        s.hits.push(HitRegion {
            rect: frame,
            action: "popup:body".into(),
        });
        classic::label(
            s,
            R::new(x + 20, y + 10, width - 70, 26),
            heading,
            &c.accent,
            FONT,
            true,
        );
        self.close_button(s, R::new(x + width - 44, y + 9, 30, 28), c, "popup:close");
        for (i, line) in title.iter().enumerate() {
            classic::label(
                s,
                R::new(x + 20, y + 42 + i as u16 * LINE, width - 40, LINE),
                line,
                &c.ink,
                FONT,
                false,
            );
        }
        let bottom = y + height;
        s.fill(
            R::new(x + 16, y + top - 4, width - 32, shown as u16 * LINE + 8),
            &c.inset,
            3,
        );
        for (i, line) in lines.iter().skip(scroll).take(shown).enumerate() {
            classic::label(
                s,
                R::new(x + 24, y + top + i as u16 * LINE, width - 48, LINE),
                line,
                &c.ink,
                FONT,
                false,
            );
        }
        let hint = if shown < lines.len() {
            format!(
                "{}–{} / {} · Scroll or PgUp/PgDn · Esc cancel",
                scroll + 1,
                scroll + shown,
                lines.len()
            )
        } else {
            "↑↓ choose · Enter confirm · Esc cancel".into()
        };
        classic::label(
            s,
            R::new(x + 20, bottom - 78, width - 40, 22),
            hint,
            &c.dim,
            11,
            false,
        );
        for (i, row) in actions.iter().enumerate() {
            let rect = R::new(
                if i == 0 { x + 20 } else { x + width - 130 },
                bottom - 46,
                110,
                30,
            );
            s.fill(rect, if cursor == i { &c.raised } else { &c.inset }, 3);
            classic::label(
                s,
                R::new(rect.x + 31, rect.y, 64, 30),
                &row.label,
                if cursor == i { &c.accent } else { &c.ink },
                FONT,
                true,
            );
            s.hits.push(HitRegion {
                rect,
                action: format!("popup:row:{i}"),
            });
        }
        true
    }

    fn import_artist_popup(&mut self, s: &mut Surface, c: &Colors) -> bool {
        if !self
            .app
            .over
            .playlist_add
            .as_ref()
            .is_some_and(|state| matches!(state.step, PlaylistAddStep::ImportArtistName { .. }))
        {
            return false;
        }
        self.overlay = true;
        self.app.bars.begin_frame();
        let width = 620.min(s.width - 32);
        let height = 238;
        let x = (s.width - width) / 2;
        let y = (s.height - height) / 2;
        s.hits.clear();
        s.hits.push(HitRegion {
            rect: R::new(0, 0, s.width, s.height),
            action: "popup:dismiss".into(),
        });
        self.modal_frame(s, R::new(x, y, width, height), c, false);
        s.hits.push(HitRegion {
            rect: R::new(x, y, width, height),
            action: "popup:body".into(),
        });
        classic::label(
            s,
            R::new(x + 20, y + 12, width - 80, 28),
            "ARTIST DIRECTORY",
            &c.accent,
            FONT,
            true,
        );
        self.close_button(s, R::new(x + width - 44, y + 11, 30, 28), c, "popup:close");
        classic::label(
            s,
            R::new(x + 20, y + 50, width - 40, 24),
            "Choose the artist folder in your permanent library.",
            &c.dim,
            FONT,
            false,
        );
        let field = R::new(x + 20, y + 86, width - 40, 36);
        s.fill(field, &c.inset, 2);
        s.nodes.push(Primitive::Border {
            rect: field,
            color: c.accent.clone(),
            radius: 2,
        });
        let area = Rect::new(0, 0, (field.width - 20) / ADVANCE as u16, 1);
        let mut buffer = starcore::ratatui::buffer::Buffer::empty(area);
        let PlaylistAddStep::ImportArtistName { value: input, .. } =
            &mut self.app.over.playlist_add.as_mut().unwrap().step
        else {
            unreachable!()
        };
        let caret = input.render(area, &mut buffer, Style::default());
        if input.is_empty() {
            classic::label(
                s,
                R::new(field.x + 10, field.y + 8, field.width - 20, 20),
                "Artist directory name…",
                &c.dim,
                FONT,
                false,
            );
        } else {
            for column in 0..area.width {
                let symbol = buffer[(column, 0)].symbol();
                if symbol.trim().is_empty() {
                    continue;
                }
                classic::label(
                    s,
                    R::new(
                        field.x + 10 + column * ADVANCE as u16,
                        field.y + 8,
                        symbol.width().max(1) as u16 * ADVANCE as u16,
                        20,
                    ),
                    symbol,
                    &c.ink,
                    FONT,
                    false,
                );
            }
        }
        let start_column = input.text()[..input.cursor()]
            .width()
            .saturating_sub(caret.map_or(0, |(col, _)| usize::from(col)));
        s.hits.push(HitRegion {
            rect: field,
            action: format!("popup:field:{start_column}"),
        });
        if let Some((column, _)) = caret {
            s.fill(
                R::new(field.x + 10 + column * ADVANCE as u16, field.y + 9, 1, 18),
                &c.accent,
                0,
            );
        }
        classic::label(
            s,
            R::new(x + 20, y + 160, width - 40, 20),
            "Enter use · Esc back · Ctrl+U clear",
            &c.dim,
            11,
            false,
        );
        for (left, text, action, button_width) in [
            (20, "Back", "popup:row:2", 86),
            (width - 122, "Use", "popup:row:1", 102),
        ] {
            self.button(
                s,
                R::new(x + left, y + 190, button_width, 30),
                c,
                text,
                action,
                FONT,
                false,
            );
        }
        true
    }

    pub(super) fn filter_pointer(
        &mut self,
        action: &str,
        button: u8,
        x: u16,
        y: u16,
        pixel: Option<[u32; 2]>,
    ) -> bool {
        if self.app.edit.typing.is_none() {
            return false;
        }
        let Some(s) = &self.surface else {
            return false;
        };
        if !s.hits.iter().any(|h| h.action == "filter:body") {
            return false;
        }
        let [px, py] = pixel.unwrap_or([
            u32::from(x) * self.viewport.width / u32::from(self.viewport.columns.max(1)),
            u32::from(y) * self.viewport.height / u32::from(self.viewport.rows.max(1)),
        ]);
        let hit = s.hit(px as u16, py as u16).map(|h| h.action.clone());
        self.skin.hovered = hit.clone();
        if action == "down" && button == 0 {
            tracing::debug!(
                action = hit.as_deref().unwrap_or(""),
                "Graphical filter action"
            );
            match hit.as_deref() {
                Some("filter:apply") => {
                    self.app
                        .filter_type(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
                }
                Some("filter:clear") => {
                    self.app.edit.typing.as_mut().unwrap().clear();
                    self.app.filter_changed();
                }
                Some("filter:cancel" | "filter:close" | "filter:dismiss") => {
                    self.app
                        .filter_type(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
                }
                _ => {}
            }
        }
        true
    }

    /// Track actions are a compact context menu; destination/confirmation
    /// flows keep the roomier dialog layout below. Actions still use the same
    /// source row indices and dispatch as the ASCII menu.
    fn track_context_popup(&mut self, s: &mut Surface, c: &Colors) -> bool {
        let Some(state) = &self.app.over.playlist_add else {
            return false;
        };
        let regular = matches!(state.step, PlaylistAddStep::Menu);
        if !regular
            && !matches!(
                state.step,
                PlaylistAddStep::ImportAlbum | PlaylistAddStep::Activity
            )
        {
            return false;
        }
        let (_, _, source_rows) = App::playlist_add_rows(state);
        let rows = if regular {
            [
                "Add to playlist",
                "Remove from playlist",
                "Create Gravity playlist",
                "Create artist playlist",
                "Create library timeline",
                "Why this track?",
            ]
            .into_iter()
            .map(String::from)
            .collect::<Vec<_>>()
        } else {
            source_rows
                .into_iter()
                .map(|r| {
                    let mut chars = r.label.chars();
                    chars
                        .next()
                        .map(|first| first.to_uppercase().to_string() + chars.as_str())
                        .unwrap_or_default()
                })
                .collect()
        };
        let cursor = state.cursor;
        let width = ((rows.iter().map(|r| r.width()).max().unwrap_or(0) * ADVANCE + 56)
            .clamp(280, 400) as u16)
            .min(s.width - 12);
        let row_height = 30;
        let height = rows.len() as u16 * row_height + if regular { 18 } else { 0 } + 12;
        let [px, py] = self.context_anchor.unwrap_or([
            u32::from(s.width / 2) * u32::from(self.density),
            u32::from(s.height / 2) * u32::from(self.density),
        ]);
        let anchor_x = (px / u32::from(self.density)).min(u32::from(s.width)) as u16;
        let anchor_y = (py / u32::from(self.density)).min(u32::from(s.height)) as u16;
        let x = if u32::from(anchor_x) + 2 + u32::from(width) <= u32::from(s.width - 6) {
            anchor_x + 2
        } else {
            anchor_x.saturating_sub(width + 2)
        }
        .clamp(6, s.width - width - 6);
        let y = if u32::from(anchor_y) + u32::from(height) <= u32::from(s.height - 6) {
            anchor_y
        } else {
            anchor_y.saturating_sub(height)
        }
        .clamp(6, s.height - height - 6);
        let rect = R::new(x, y, width, height);
        self.modal_focus = Some(rect);
        let radius = self.radius.min(6);
        s.fill(R::new(x + 2, y + 3, width, height), &c.shadow, radius);
        s.fill(rect, &c.panel, radius);
        s.nodes.push(Primitive::Border {
            rect,
            color: native::hex(self.palette().border),
            radius,
        });
        s.hits.clear();
        s.hits.push(HitRegion {
            rect: R::new(0, 0, s.width, s.height),
            action: "popup:dismiss".into(),
        });
        s.hits.push(HitRegion {
            rect,
            action: "popup:body".into(),
        });
        let mut row_y = y + 6;
        for (index, text) in rows.iter().enumerate() {
            if regular && matches!(index, 2 | 5) {
                s.fill(R::new(x + 12, row_y + 4, width - 24, 1), &c.raised, 0);
                row_y += 9;
            }
            let row = R::new(x + 5, row_y, width - 10, row_height);
            if index == cursor {
                s.fill(row, &native::hex(self.palette().selected), 3);
            }
            classic::label(
                s,
                R::new(x + 16, row_y + 5, width - 50, LINE),
                text,
                &c.ink,
                FONT,
                false,
            );
            if regular && matches!(index, 0 | 4) {
                classic::label(
                    s,
                    R::new(x + width - 28, row_y + 5, 16, LINE),
                    "›",
                    &c.dim,
                    FONT,
                    true,
                );
            }
            s.hits.push(HitRegion {
                rect: row,
                action: format!("popup:row:{index}"),
            });
            row_y += row_height;
        }
        self.overlay = true;
        self.app.bars.begin_frame();
        true
    }

    pub(super) fn list_popup(&mut self, s: &mut Surface, c: &Colors) -> bool {
        // Text-entry dialogs take precedence over the list that opened them.
        if self.app.edit.eq_value.is_some()
            || self.app.edit.auth.is_some()
            || self.app.edit.typing.is_some()
            || self.app.edit.naming.is_some()
        {
            return false;
        }
        if self.album_confirmation(s, c)
            || self.import_artist_popup(s, c)
            || self.track_context_popup(s, c)
        {
            return true;
        }
        let (heading, title, rows, cursor, mut scroll) =
            if let Some(state) = &self.app.over.playlist_add {
                let (heading, title, rows) = App::playlist_add_rows(state);
                (heading, title, rows, state.cursor, state.scroll)
            } else if let Some(state) = &self.app.over.settings {
                (
                    state.kind.heading(),
                    state.title.clone(),
                    state.rows.clone(),
                    state.cursor,
                    state.scroll,
                )
            } else if self.app.panels.picker {
                let over = &self.app.over;
                let rows = over
                    .playlists
                    .iter()
                    .map(|entry| {
                        let mut detail = format!("{} tracks", entry.tracks);
                        if entry.missing > 0 {
                            detail.push_str(&format!(" · {} missing", entry.missing));
                        }
                        settings::Row::setting(&entry.name, detail)
                    })
                    .collect();
                (
                    "Load a playlist",
                    format!("{} saved playlists", over.playlists.len()),
                    rows,
                    over.picker_cursor,
                    over.picker_scroll,
                )
            } else {
                return false;
            };
        self.overlay = true;
        self.app.bars.begin_frame();
        let longest = rows
            .iter()
            .map(|r| r.label.width() + r.value.width() + 5)
            .chain([title.width(), 54])
            .max()
            .unwrap_or(54);
        let width = ((longest * ADVANCE + 48).min(900) as u16).min(s.width - 32);
        let inner = width - 40;
        let label_width = (inner * 2 / 5).saturating_sub(12);
        let value_width = inner - label_width - 20;
        let title = wrap(&title, usize::from(inner) / ADVANCE);
        let header = 42 + title.len() as u16 * LINE + 12;
        let available = s.height.saturating_sub(header + 76);
        let wrapped: Vec<_> = rows
            .iter()
            .map(|row| {
                let labels = wrap(
                    &row.label,
                    usize::from(if row.value.is_empty() {
                        inner
                    } else {
                        label_width
                    }) / ADVANCE,
                );
                let values = if row.value.is_empty() {
                    Vec::new()
                } else {
                    wrap(&row.value, usize::from(value_width) / ADVANCE)
                };
                let height = labels.len().max(values.len()) as u16 * LINE + 12;
                (labels, values, height)
            })
            .collect();
        scroll = scroll.min(cursor).min(rows.len().saturating_sub(1));
        while scroll < cursor
            && wrapped[scroll..=cursor]
                .iter()
                .map(|r| u32::from(r.2))
                .sum::<u32>()
                > u32::from(available)
        {
            scroll += 1;
        }
        let mut used = 0;
        let mut end = scroll;
        while end < wrapped.len() && used + wrapped[end].2 <= available {
            used += wrapped[end].2;
            end += 1;
        }
        if let Some(state) = &mut self.app.over.playlist_add {
            state.scroll = scroll;
        } else if let Some(state) = &mut self.app.over.settings {
            state.scroll = scroll;
        } else if self.app.panels.picker {
            self.app.over.picker_scroll = scroll;
        }
        let height = header + used + 44;
        let x = (s.width - width) / 2;
        let y = (s.height - height) / 2;
        s.hits.clear();
        s.hits.push(HitRegion {
            rect: R::new(0, 0, s.width, s.height),
            action: "popup:dismiss".into(),
        });
        let rect = R::new(x, y, width, height);
        self.modal_frame(s, rect, c, true);
        s.hits.push(HitRegion {
            rect,
            action: "popup:body".into(),
        });
        classic::label(
            s,
            R::new(x + 20, y + 10, width - 70, 26),
            heading,
            &c.accent,
            FONT,
            true,
        );
        self.close_button(s, R::new(x + width - 44, y + 9, 30, 28), c, "popup:close");
        for (i, line) in title.iter().enumerate() {
            classic::label(
                s,
                R::new(x + 20, y + 42 + i as u16 * LINE, inner, LINE),
                line,
                &c.dim,
                FONT,
                false,
            );
        }
        let mut row_y = y + header;
        for (i, (labels, values, height)) in wrapped.iter().enumerate().take(end).skip(scroll) {
            let rect = R::new(x + 12, row_y, width - 24, *height);
            if i == cursor {
                s.fill(rect, &native::hex(self.palette().selected), 3);
            }
            for (line, text) in labels.iter().enumerate() {
                classic::label(
                    s,
                    R::new(
                        x + 20,
                        row_y + 6 + line as u16 * LINE,
                        if values.is_empty() {
                            inner
                        } else {
                            label_width
                        },
                        LINE,
                    ),
                    text,
                    &c.ink,
                    FONT,
                    false,
                );
            }
            for (line, text) in values.iter().enumerate() {
                classic::label(
                    s,
                    R::new(
                        x + 20 + label_width + 20,
                        row_y + 6 + line as u16 * LINE,
                        value_width,
                        LINE,
                    ),
                    text,
                    &c.accent,
                    FONT,
                    false,
                );
            }
            s.hits.push(HitRegion {
                rect,
                action: format!("popup:row:{i}"),
            });
            row_y += height;
        }
        let footer = if scroll > 0 || end < rows.len() {
            format!(
                "{}–{} / {} · scroll or ↑↓ · Enter choose · Esc close",
                scroll + 1,
                end,
                rows.len()
            )
        } else {
            "Click to choose · Enter choose · Esc close".into()
        };
        classic::label(
            s,
            R::new(x + 20, row_y + 10, inner, 24),
            footer,
            &c.dim,
            11,
            false,
        );
        true
    }

    pub(super) fn popup_pointer(
        &mut self,
        action: &str,
        button: u8,
        x: u16,
        y: u16,
        pixel: Option<[u32; 2]>,
    ) -> bool {
        let Some(s) = &self.surface else { return false };
        if !s.hits.iter().any(|h| h.action == "popup:body") {
            return false;
        }
        let [px, py] = pixel.unwrap_or([
            u32::from(x) * self.viewport.width / u32::from(self.viewport.columns.max(1)),
            u32::from(y) * self.viewport.height / u32::from(self.viewport.rows.max(1)),
        ]);
        let hit = s.hit(px as u16, py as u16).map(|h| h.action.clone());
        if action == "move" {
            self.skin.hovered = hit.clone();
            if let Some(index) = hit
                .as_deref()
                .and_then(|h| h.strip_prefix("popup:row:"))
                .and_then(|n| n.parse().ok())
            {
                if let Some(state) = &mut self.app.over.playlist_add {
                    state.cursor = index;
                } else if let Some(state) = &mut self.app.over.settings {
                    state.cursor = index;
                } else if self.app.panels.picker {
                    self.app.over.picker_cursor = index;
                }
            }
        } else if action == "scroll_up" || action == "scroll_down" {
            let delta = if action == "scroll_up" { -1 } else { 1 };
            if let Some(state) = self
                .app
                .over
                .playlist_add
                .as_mut()
                .filter(|s| matches!(s.step, PlaylistAddStep::ConfirmAlbums(_)))
            {
                state.scroll = state.scroll.saturating_add_signed(delta as isize);
            } else if self.app.over.playlist_add.is_some() {
                self.app.move_playlist_add(delta);
            } else if self.app.panels.picker && self.app.over.settings.is_none() {
                self.app.move_picker(delta);
            } else {
                self.app.move_settings(delta);
            }
        } else if action == "down" && button == 0 {
            if let Some(start) = hit
                .as_deref()
                .and_then(|h| h.strip_prefix("popup:field:"))
                .and_then(|n| n.parse::<usize>().ok())
            {
                let region = s.hit(px as u16, py as u16).unwrap().rect;
                let density = self.density.max(1);
                let column = start
                    + usize::from(
                        (px as u16).saturating_sub(region.x + 10 * density)
                            / (ADVANCE as u16 * density),
                    );
                if let Some(PlaylistAddState {
                    step: PlaylistAddStep::ImportArtistName { value, .. },
                    ..
                }) = &mut self.app.over.playlist_add
                {
                    let mut width = 0;
                    let mut byte = value.text().len();
                    for (at, ch) in value.text().char_indices() {
                        let advance = ch.width().unwrap_or(0);
                        if width + advance > column {
                            byte = at;
                            break;
                        }
                        width += advance;
                    }
                    value.set_cursor(byte);
                }
            } else if let Some(index) = hit
                .as_deref()
                .and_then(|h| h.strip_prefix("popup:row:"))
                .and_then(|n| n.parse().ok())
            {
                tracing::debug!(index, "Graphical popup row activated");
                if let Some(state) = &mut self.app.over.playlist_add {
                    state.cursor = index;
                    self.app.take_playlist_add();
                } else if let Some(state) = &mut self.app.over.settings {
                    state.cursor = index;
                    self.app.take_setting();
                } else if self.app.panels.picker {
                    self.app.over.picker_cursor = index;
                    self.app.load_selected_playlist();
                }
            } else if matches!(hit.as_deref(), Some("popup:dismiss" | "popup:close")) {
                self.app.handle(Action::CloseOverlay);
            }
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn playlist_name_and_list_open_on_first_press_from_player() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = crate::config::Config {
            playlist_dir: Some(dir.path().to_owned()),
            ..Default::default()
        };
        let vfs = Arc::new(crate::vfs::Vfs::local(dir.path().to_owned()));
        let player = Player::new_embedded(vfs, None, None).unwrap();
        let mut app = App::build_player(Arc::new(player), vec![], &cfg, true).unwrap();
        for name in ["First", "Second"] {
            std::fs::write(
                dir.path().join(format!("{name}.m3u")),
                format!("{name}.flac\n"),
            )
            .unwrap();
        }
        let mut rack = app.rack().unwrap();
        rack.desktop = true;
        rack.app.panels.playlist = true;
        let v = Viewport {
            width: 675,
            height: 1800,
            columns: 84,
            rows: 112,
            generation: 0,
        };
        for (index, name) in ["First", "Second"].into_iter().enumerate() {
            rack.app.panels.focus = Focus::Player;
            rack.scene(v);
            let r = rack
                .surface
                .as_ref()
                .unwrap()
                .hits
                .iter()
                .filter(|h| h.action == "playlists")
                .max_by_key(|h| {
                    if index == 0 {
                        h.rect.y
                    } else {
                        u16::MAX - h.rect.y
                    }
                })
                .unwrap()
                .rect;
            if index == 1 {
                assert!(!rack.folded.is_empty());
                let panel = rack.surface.as_ref().unwrap();
                for x in [r.x + 10, r.x + r.width - 10] {
                    assert_eq!(panel.hit(x, r.y + 10).unwrap().action, "playlists");
                }
            }
            let press = |rect: R| Input::Pointer {
                action: "down".into(),
                button: 0,
                x: 0,
                y: 0,
                modifiers: 0,
                pixel: Some([
                    u32::from(rect.x + rect.width / 2),
                    u32::from(rect.y + rect.height / 2),
                ]),
            };
            rack.input(press(r));
            assert!(rack.app.panels.picker);
            assert!(!rack.folded.contains("playlist"));
            rack.scene(v);
            let row = rack
                .surface
                .as_ref()
                .unwrap()
                .hits
                .iter()
                .find(|h| h.action == format!("popup:row:{index}"))
                .unwrap()
                .rect;
            rack.input(press(row));
            assert_eq!(rack.app.queue.name, name);
            assert!(!rack.app.panels.picker);
            assert_eq!(
                rack.app.player.queue.lock().unwrap().tracks()[0]
                    .uri
                    .to_string(),
                format!("{name}.flac")
            );
            rack.folded.insert("playlist".into());
        }
        assert!(!rack.app.panels.picker);
    }

    #[test]
    fn playlist_picker_discovers_files_after_startup_and_loads_from_settings() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = crate::config::Config {
            playlist_dir: Some(dir.path().to_owned()),
            ..Default::default()
        };
        let vfs = Arc::new(crate::vfs::Vfs::local(dir.path().to_owned()));
        let player = Player::new_embedded(vfs, None, None).unwrap();
        let mut app = App::build_player(Arc::new(player), vec![], &cfg, true).unwrap();
        app.edit.words = "unrelated artist".into();
        // Like a mirror, start without calling set_playlists.
        assert!(app.over.playlists.is_empty());
        let path = dir.path().join("Disc one.m3u");
        std::fs::write(&path, "artist/track.flac\n").unwrap();
        app.open_settings(Focus::Playlist);
        app.apply_setting(Setting::LoadPlaylist);
        assert!(app.panels.picker);
        assert!(app.over.settings.is_none());
        let mut rack = app.rack().unwrap();
        rack.desktop = true;
        rack.scene(Viewport {
            width: 820,
            height: 900,
            columns: 102,
            rows: 56,
            generation: 0,
        });
        let surface = rack.surface.as_ref().unwrap();
        let row = surface
            .hits
            .iter()
            .find(|h| h.action == "popup:row:0")
            .unwrap()
            .rect;
        let pixel = [u32::from(row.x + 8), u32::from(row.y + 8)];
        assert!(rack.popup_pointer("down", 0, 0, 0, Some(pixel)));
        assert!(!rack.app.panels.picker);
        assert_eq!(rack.app.queue.source.as_ref(), Some(&path));
        assert_eq!(rack.app.queue.name, "Disc one");
        assert!(rack.app.filter_query().is_empty());
        assert!(rack.app.saving.filter_dirty);

        std::fs::write(dir.path().join("Second.m3u"), "second.flac\n").unwrap();
        rack.app.handle(Action::OpenPlaylistPicker);
        assert_eq!(rack.app.over.playlists.len(), 2);
        rack.app.handle(Action::CursorDown);
        rack.app.handle(Action::Activate);
        assert_eq!(rack.app.queue.name, "Second");

        rack.app.set_import_mode(
            dir.path().join("staging"),
            dir.path().join("library"),
            dir.path().join("rejected"),
            vec![],
        );
        let colors = crate::embed::skin::colors(&rack.palette());
        let panel = rack.playlist(820, 400, &colors, 12);
        assert!(!panel
            .hits
            .iter()
            .any(|hit| matches!(hit.action.as_str(), "settings" | "playlists")));
        assert!(panel.hits.iter().any(|hit| hit.action == "close:playlist"));
        rack.app.open_settings(Focus::Playlist);
        assert!(rack.app.over.settings.is_none());
        rack.app.handle(Action::OpenPlaylistPicker);
        assert!(!rack.app.panels.picker);
    }
}
