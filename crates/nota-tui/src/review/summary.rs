//! The wide layout's summary panel, left of the main one (the spec's
//! `ReviewWide`). Summaries come in a later version, so its key points
//! say so; the notes made while recording are listed now, verbatim.

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::text::{Line, Span};

use super::frame::border_row;
use super::{NoteLine, Review, clock_minutes};
use crate::render::Keep;
use crate::text::{display_width, wrap, wrap_hanging};

/// How far a note's text is indented: two spaces, `◇` and a space.
const NOTE_INDENT: usize = 4;

impl Review {
    /// Draws the summary panel over `area`: the title and date on its top
    /// border, the key points still to come, and the notes.
    pub(super) fn draw_summary(&self, area: Rect, buf: &mut Buffer) {
        let inside = self.draw_frame(area, buf);
        let date = self.header.date.as_deref().map_or_else(Vec::new, |date| {
            vec![Span::styled(date, self.theme.text_secondary)]
        });
        border_row(
            Rect::new(area.x, area.y, area.width, 1),
            ('╭', '╮'),
            vec![
                Span::styled("≈ nota", self.theme.accent),
                Span::styled(format!(" · {}", self.header.title), self.theme.text),
            ],
            date,
            Keep::Right,
            self.theme.border,
            buf,
        );
        // Only the key that works here: summaries can't be jumped to yet.
        border_row(
            Rect::new(area.x, area.bottom() - 1, area.width, 1),
            ('╰', '╯'),
            vec![
                Span::styled("esc", self.theme.text),
                Span::styled(" home", self.theme.text_hint),
            ],
            Vec::new(),
            Keep::Left,
            self.theme.border,
            buf,
        );
        // A row of space at the top and a column each side, as the mockup
        // has.
        let content = Rect::new(
            inside.x + 1,
            inside.y + 1,
            inside.width.saturating_sub(2),
            inside.height.saturating_sub(1),
        );
        let lines = self.summary_lines(usize::from(content.width));
        for (y, line) in (content.y..content.bottom()).zip(lines) {
            buf.set_line(content.x, y, &line, content.width);
        }
    }

    /// The panel's lines, `width` columns wide at most.
    fn summary_lines(&self, width: usize) -> Vec<Line<'static>> {
        let mut lines = vec![Line::styled("Key points", self.theme.gold)];
        lines.extend(
            wrap("later: summaries come in a later version", width)
                .into_iter()
                .map(|text| Line::styled(text, self.theme.text_hint)),
        );
        lines.push(Line::raw(""));
        lines.push(Line::styled("Your notes", self.theme.gold));
        if self.notes.is_empty() {
            lines.push(Line::styled("  no notes", self.theme.text_hint));
        }
        for note in &self.notes {
            lines.extend(self.note_lines(note, width));
        }
        lines
    }

    /// A note as the panel lists it: `◇` and its text, wrapped under
    /// itself, with its time at the right of its first row.
    fn note_lines(&self, note: &NoteLine, width: usize) -> Vec<Line<'static>> {
        let time = clock_minutes(note.at);
        let time_width = display_width(&time);
        // The first row leaves room for two spaces and the time.
        let first = width.saturating_sub(NOTE_INDENT + time_width + 2);
        let rest = width.saturating_sub(NOTE_INDENT);
        let mut rows = wrap_hanging(&note.text, first, rest);
        if rows.is_empty() {
            rows.push(String::new());
        }
        rows.into_iter()
            .enumerate()
            .map(|(n, text)| {
                if n > 0 {
                    return Line::from(vec![
                        Span::raw(" ".repeat(NOTE_INDENT)),
                        Span::styled(text, self.theme.text_secondary),
                    ]);
                }
                let gap = width.saturating_sub(NOTE_INDENT + display_width(&text) + time_width);
                Line::from(vec![
                    Span::raw("  "),
                    Span::styled("◇", self.theme.gold),
                    Span::raw(" "),
                    Span::styled(text, self.theme.text_secondary),
                    Span::raw(" ".repeat(gap)),
                    Span::styled(time.clone(), self.theme.text_hint),
                ])
            })
            .collect()
    }
}
