//! The frame around Review's main panel: the borders and what they say,
//! the timeline band, the tabs and the notice. Also the rows the card and
//! the summary panel share with it: a border with words on one side only,
//! and a row cut or padded to a width.

use nota_core::SessionTime;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};

use super::{Review, Tab, TextSource, length_words};
use crate::band::column_of;
use crate::render::{Keep, frame_row, spans_width, truncate};
use crate::text::display_width;

/// What a column of the band's row shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BandCell {
    /// Recorded time out of view: `▁`.
    Recorded,
    /// Recorded time in view on the Transcript tab: `▄`, taller, so it
    /// reads without colour.
    InView,
    /// A change: `┊`.
    Change,
    /// Nothing recorded: `·`, which wins over a change.
    Gap,
}

impl Review {
    /// The wax panel and the side borders of the frame over `area`. Gives
    /// the frame's inside.
    pub(super) fn draw_frame(&self, area: Rect, buf: &mut Buffer) -> Rect {
        let inside = Rect::new(area.x + 1, area.y + 1, area.width - 2, area.height - 2);
        buf.set_style(inside, self.theme.panel);
        for y in inside.y..inside.bottom() {
            buf.set_string(area.x, y, "│", self.theme.border);
            buf.set_string(area.right() - 1, y, "│", self.theme.border);
        }
        inside
    }

    /// The top border: `≈ nota · <title>` and the date and length, or in
    /// the wide layout, where the summary panel has the title, the tab's
    /// name and the length.
    pub(super) fn draw_top(&self, area: Rect, wide: bool, buf: &mut Buffer) {
        let length = self.header.duration.map(length_words);
        let (left, right) = if wide {
            (
                vec![Span::styled(self.tab.name(), self.theme.text_secondary)],
                length,
            )
        } else {
            let when: Vec<String> = self.header.date.iter().cloned().chain(length).collect();
            (
                vec![
                    Span::styled("≈ nota", self.theme.accent),
                    Span::styled(format!(" · {}", self.header.title), self.theme.text),
                ],
                (!when.is_empty()).then(|| when.join(" · ")),
            )
        };
        let right = right.map(|text| Span::styled(text, self.theme.text_secondary));
        border_row(
            Rect { height: 1, ..area },
            ('╭', '╮'),
            left,
            right.into_iter().collect(),
            Keep::Right,
            self.theme.border,
            buf,
        );
    }

    /// The band's two rows at the top of `inside`, a column in from each
    /// side: the marks and notes over the session's recorded time, its
    /// gaps and changes, and `in_view`, the stretch of the session the
    /// Transcript tab shows.
    pub(super) fn draw_band(
        &self,
        inside: Rect,
        in_view: Option<(SessionTime, SessionTime)>,
        buf: &mut Buffer,
    ) {
        let width = usize::from(inside.width.saturating_sub(2));
        let Some(last) = width.checked_sub(1) else {
            return;
        };
        let column = |at| column_of(at, self.band.length, width).min(last);
        let cells = self.band_cells(width, column, in_view);
        let marks = self.band_marks(width, column);
        let x = inside.x + 1;
        for ((x, cell), mark) in (x..).zip(cells).zip(marks) {
            let (glyph, style) = match cell {
                BandCell::Recorded => ("▁", self.theme.text_hint),
                BandCell::InView => ("▄", self.theme.accent),
                BandCell::Change => ("┊", self.theme.text_secondary),
                BandCell::Gap => ("·", self.theme.border),
            };
            buf.set_string(x, inside.y + 1, glyph, style);
            if let Some(mark) = mark {
                buf.set_string(x, inside.y, mark.0, mark.1);
            }
        }
    }

    /// What each of the band row's `width` columns shows; `column` places
    /// a time.
    fn band_cells(
        &self,
        width: usize,
        column: impl Fn(SessionTime) -> usize,
        in_view: Option<(SessionTime, SessionTime)>,
    ) -> Vec<BandCell> {
        let mut cells = vec![BandCell::Recorded; width];
        let mut paint = |from: usize, to: usize, cell| {
            let span = from.min(to)..=from.max(to);
            if let Some(cells) = cells.get_mut(span) {
                cells.fill(cell);
            }
        };
        if let Some((from, to)) = in_view {
            paint(column(from), column(to), BandCell::InView);
        }
        // Changes, then gaps: a gap wins a column they share.
        for item in &self.band.items {
            if let super::BandItem::Change(at) = item {
                paint(column(*at), column(*at), BandCell::Change);
            }
        }
        for item in &self.band.items {
            if let super::BandItem::Gap(from, to) = item {
                paint(column(*from), column(*to), BandCell::Gap);
            }
        }
        cells
    }

    /// The mark row's glyph in each of `width` columns: a mark wins over a
    /// note in the same column, being the stronger signal.
    fn band_marks(
        &self,
        width: usize,
        column: impl Fn(SessionTime) -> usize,
    ) -> Vec<Option<(&'static str, Style)>> {
        let mut marks = vec![None; width];
        for item in &self.band.items {
            match item {
                super::BandItem::Mark(at) => {
                    if let Some(slot) = marks.get_mut(column(*at)) {
                        *slot = Some(("◆", self.theme.accent));
                    }
                }
                super::BandItem::Note(at) => {
                    if let Some(slot @ None) = marks.get_mut(column(*at)) {
                        *slot = Some(("◇", self.theme.gold));
                    }
                }
                super::BandItem::Gap(..) | super::BandItem::Change(_) => {}
            }
        }
        marks
    }

    /// The tabs, on the fourth row of `inside`. The wide layout leaves
    /// Summary out: the summary panel beside it is where it will be.
    pub(super) fn draw_tabs(&self, inside: Rect, wide: bool, buf: &mut Buffer) {
        let tab = |tab: Tab, label: String| {
            let style = if self.tab == tab {
                self.theme.accent.add_modifier(Modifier::BOLD)
            } else {
                self.theme.text_secondary
            };
            Span::styled(label, style)
        };
        let later = |name: &str| Span::styled(format!("{name} later"), self.theme.border);
        let terms = if self.terms_running {
            "Terms …".to_owned()
        } else {
            format!("Terms {}", self.terms.len())
        };
        let mut spans = Vec::new();
        if !wide {
            spans.extend([later("Summary"), Span::raw("   ")]);
        }
        spans.extend([
            tab(Tab::Transcript, "Transcript".to_owned()),
            Span::raw("   "),
            later("Marks"),
            Span::raw("   "),
            tab(Tab::Terms, terms),
        ]);
        buf.set_line(
            inside.x + 2,
            inside.y + 3,
            &Line::from(spans),
            inside.width.saturating_sub(3),
        );
    }

    /// The notice, on the row above the panel, if there is one.
    pub(super) fn draw_notice(&self, inside: Rect, buf: &mut Buffer) {
        if let Some(notice) = &self.notice {
            let room = inside.width.saturating_sub(4);
            buf.set_line(
                inside.x + 2,
                inside.y + 4,
                &Line::from(truncate(
                    vec![Span::styled(format!("! {notice}"), self.theme.gold)],
                    usize::from(room),
                )),
                room,
            );
        }
    }

    /// The bottom border: the keys that work on the tab shown, and what's
    /// left to check.
    pub(super) fn draw_bottom(&self, area: Rect, buf: &mut Buffer) {
        border_row(
            Rect::new(area.x, area.bottom() - 1, area.width, 1),
            ('╰', '╯'),
            self.bottom_keys(),
            self.bottom_status(),
            Keep::Left,
            self.theme.border,
            buf,
        );
    }

    /// The keys that work now: while a word is typed, only those that
    /// finish it.
    fn bottom_keys(&self) -> Vec<Span<'static>> {
        let key = |key: &'static str, what: &'static str| {
            [
                Span::styled(key, self.theme.text),
                Span::styled(what, self.theme.text_hint),
            ]
        };
        match (self.tab, self.text.source) {
            _ if self.card.is_typing() => [key("⏎", " save  "), key("esc", " cancel")].concat(),
            (Tab::Terms, _) => [
                key("⏎", " go to  "),
                key("a", " accept  "),
                key("u", " undo  "),
                key("f", " filter"),
            ]
            .concat(),
            (Tab::Transcript, TextSource::Final) => {
                [key("[ ]", " prev/next fix  "), key("u", " undo")].concat()
            }
            (Tab::Transcript, TextSource::Live) => {
                [key("↑↓", " scroll  "), key("esc", " home")].concat()
            }
        }
    }

    /// What's left, at the right of the bottom border: the fixes and the
    /// words to check, or that a live text can't be changed.
    fn bottom_status(&self) -> Vec<Span<'static>> {
        let style = if self.counts.to_check > 0 {
            self.theme.gold
        } else {
            self.theme.text_secondary
        };
        let to_check = Span::styled(format!("{} to check", self.counts.to_check), style);
        match (self.tab, self.text.source) {
            (Tab::Terms, _) => vec![to_check],
            (Tab::Transcript, TextSource::Final) => vec![
                Span::styled(
                    format!("{} fixed · ", self.counts.fixed),
                    self.theme.text_secondary,
                ),
                to_check,
            ],
            (Tab::Transcript, TextSource::Live) => vec![Span::styled(
                "live text · read only",
                self.theme.text_secondary,
            )],
        }
    }
}

/// A frame's top or bottom row across `row`, as [`frame_row`] draws it;
/// with nothing on the right, the border runs on from the left side's
/// words to the corner without a gap for it.
pub(super) fn border_row(
    row: Rect,
    corners: (char, char),
    left: Vec<Span<'_>>,
    right: Vec<Span<'_>>,
    keep: Keep,
    style: Style,
    buf: &mut Buffer,
) {
    if right.is_empty() {
        let line = edge(corners, left, usize::from(row.width), style);
        buf.set_line(row.x, row.y, &line, row.width);
    } else {
        frame_row(row, corners, left, right, keep, style, buf);
    }
}

/// A border `width` columns wide with `words` at its left,
/// `╭─ words ─────╮`; the words are cut short to fit, and left out when
/// there's no room at all.
pub(super) fn edge(
    (left, right): (char, char),
    words: Vec<Span<'_>>,
    width: usize,
    style: Style,
) -> Line<'_> {
    // "╭─ " + words + " " + at least one "─" + "╮".
    let words = truncate(words, width.saturating_sub(6));
    let used = spans_width(&words);
    if used == 0 {
        let fill = "─".repeat(width.saturating_sub(2));
        return Line::from(Span::styled(format!("{left}{fill}{right}"), style));
    }
    let fill = "─".repeat(width.saturating_sub(used + 5));
    let mut spans = vec![Span::styled(format!("{left}─ "), style)];
    spans.extend(words);
    spans.push(Span::styled(format!(" {fill}{right}"), style));
    Line::from(spans)
}

/// `spans` made exactly `width` columns: cut short with `…`, or padded
/// with spaces.
pub(super) fn fit(spans: Vec<Span<'_>>, width: usize) -> Vec<Span<'_>> {
    let mut spans = truncate(spans, width);
    let used = spans_width(&spans);
    if used < width {
        spans.push(Span::raw(" ".repeat(width - used)));
    }
    spans
}

/// `text` padded with spaces to `width` columns, or with one space after
/// it if it's that wide already.
pub(super) fn pad(text: &str, width: usize) -> String {
    let used = display_width(text);
    format!("{text}{}", " ".repeat(width.saturating_sub(used).max(1)))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A border with words fills to its corner, and one too narrow for
    /// words is a plain line.
    #[test]
    fn an_edge_runs_from_its_words_to_the_corner() {
        let line = edge(('╭', '╮'), vec![Span::raw("heard")], 14, Style::new());
        assert_eq!(line.to_string(), "╭─ heard ────╮");
        let bare = edge(('╰', '╯'), vec![Span::raw("heard")], 6, Style::new());
        assert_eq!(bare.to_string(), "╰────╯");
    }

    /// A row is cut or padded to exactly its width.
    #[test]
    fn fit_cuts_or_pads_to_the_width() {
        let text = |spans: Vec<Span<'_>>| Line::from(spans).to_string();
        assert_eq!(text(fit(vec![Span::raw("plane")], 8)), "plane   ");
        assert_eq!(text(fit(vec![Span::raw("chisels")], 4)), "chi…");
        assert_eq!(pad("saw", 5), "saw  ");
        assert_eq!(pad("dovetail", 5), "dovetail ");
    }
}
