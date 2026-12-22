//! The Transcript tab: the text's lines wrapped beside a gutter of times
//! and markers, the selection that `[` and `]` move over its fixes and
//! unresolved words, and the card opened under the selected word, pushing
//! the rows below it down.
//!
//! The lines are wrapped once for a width and kept until the text or the
//! width changes: the app may give the same text before every draw, and a
//! lecture's text is long.

use std::ops::Range;

use nota_core::SessionTime;
use ratatui::buffer::Buffer;
use ratatui::crossterm::event::KeyCode;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};

use super::{
    CorrectionId, Marker, Piece, Review, ReviewText, TextLine, TextSource, clock, shown_card,
};
use crate::Theme;
use crate::text::{display_width, graphemes, is_drawn};

/// The columns before the text: the time, a space, the marker and a space.
const GUTTER: u16 = 10;

/// A fix or an unresolved word: what `[` and `]` move over.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Item {
    /// Its correction.
    pub(super) id: CorrectionId,
    /// Whether it's an unresolved word, rather than a fix.
    pub(super) open: bool,
    /// The index of its line.
    line: usize,
}

/// What the next draw brings into view.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Reveal {
    /// The selection, and its card if it has one.
    Selection,
    /// The line with this index, at the top.
    Line(usize),
}

/// The Transcript tab's place: its selection and scroll.
#[derive(Debug, Default)]
pub(super) struct Reading {
    /// The text's fixes and unresolved words, in reading order.
    items: Vec<Item>,
    /// The index in `items` of the one selected, if one is.
    selected: Option<usize>,
    /// The first row shown, counting the card's rows.
    scroll: usize,
    /// How many rows fit in the panel at the last draw.
    page_rows: usize,
    /// What the next draw scrolls into view, if anything.
    reveal: Option<Reveal>,
    /// The lines as wrapped for the last draw's width.
    wrapped: Option<Wrapped>,
    /// The first and last lines in view at the last draw.
    shown: Option<(usize, usize)>,
}

impl Reading {
    /// Takes `text`'s fixes and words. The selection stays on its fix or
    /// word if `text` still has it (the same correction, still a fix or
    /// still unresolved), else nothing is selected: a fix undone or a card
    /// answered is gone, and a key pressed before the change was seen must
    /// not act on what came into its place. A live text has no selection.
    pub(super) fn replace(&mut self, text: &ReviewText) {
        let items = items_of(text);
        self.selected = match text.source {
            TextSource::Live => None,
            TextSource::Final => self.selected_item().and_then(|selected| {
                items
                    .iter()
                    .position(|item| (item.id, item.open) == (selected.id, selected.open))
            }),
        };
        self.items = items;
        self.wrapped = None;
    }

    /// The selected fix or word.
    pub(super) fn selected_item(&self) -> Option<&Item> {
        self.items.get(self.selected?)
    }

    /// Selects the next fix or word, stopping at the last; with none
    /// selected, the first from the top of the view on.
    pub(super) fn next(&mut self) {
        let Some(last) = self.items.len().checked_sub(1) else {
            return;
        };
        let next = match self.selected {
            Some(index) => (index + 1).min(last),
            None => self.shown.map_or(0, |(top, _)| {
                self.items
                    .iter()
                    .position(|item| item.line >= top)
                    .unwrap_or(last)
            }),
        };
        self.select_index(next);
    }

    /// Selects the previous fix or word, stopping at the first; with none
    /// selected, the last up to the bottom of the view.
    pub(super) fn previous(&mut self) {
        let Some(last) = self.items.len().checked_sub(1) else {
            return;
        };
        let previous = match self.selected {
            Some(index) => index.saturating_sub(1),
            None => self.shown.map_or(last, |(_, bottom)| {
                self.items
                    .iter()
                    .rposition(|item| item.line <= bottom)
                    .unwrap_or(0)
            }),
        };
        self.select_index(previous);
    }

    /// Selects the first fix or word of correction `id`, if the text has
    /// one; whether it did.
    pub(super) fn select(&mut self, id: CorrectionId) -> bool {
        let found = self.items.iter().position(|item| item.id == id);
        if let Some(index) = found {
            self.select_index(index);
        }
        found.is_some()
    }

    /// Selects `items[index]` and has the next draw bring it into view.
    const fn select_index(&mut self, index: usize) {
        self.selected = Some(index);
        self.reveal = Some(Reveal::Selection);
    }

    /// Has the next draw bring the selection's card into view, with the row
    /// the user is on.
    pub(super) const fn reveal_card(&mut self) {
        self.reveal = Some(Reveal::Selection);
    }

    /// Drops the selection and has the next draw show line `line` at the
    /// top.
    pub(super) const fn scroll_to_line(&mut self, line: usize) {
        self.selected = None;
        self.reveal = Some(Reveal::Line(line));
    }

    /// Scrolls for an arrow, `j`/`k`, a page key or Home; the next draw
    /// keeps the scroll within the text.
    pub(super) const fn scroll_key(&mut self, code: KeyCode) {
        self.scroll = match code {
            KeyCode::Down | KeyCode::Char('j') => self.scroll.saturating_add(1),
            KeyCode::Up | KeyCode::Char('k') => self.scroll.saturating_sub(1),
            KeyCode::PageDown => self.scroll.saturating_add(self.page_rows),
            KeyCode::PageUp => self.scroll.saturating_sub(self.page_rows),
            KeyCode::Home => 0,
            _ => return,
        };
        self.reveal = None;
    }

    /// Scrolls to what's to be revealed, then keeps the scroll within
    /// `layout`.
    fn settle(&mut self, layout: &Layout<'_>) {
        let page = self.page_rows;
        match self.reveal.take() {
            Some(Reveal::Selection) => {
                if let Some(rows) = self.selection_rows(layout) {
                    self.scroll = into_view(self.scroll, rows, page);
                }
                // A card taller than the page shows its top, which may
                // leave out the row the user is on.
                if let Some(rows) = layout.current_rows() {
                    self.scroll = into_view(self.scroll, rows, page);
                }
            }
            // Revealing a line drops the selection, so no card is open
            // above it to count.
            Some(Reveal::Line(line)) => {
                if let Some(rows) = layout.wrapped.lines.get(line) {
                    self.scroll = rows.start;
                }
            }
            None => {}
        }
        self.scroll = self.scroll.min(layout.len().saturating_sub(page));
    }

    /// The rows, among `layout`'s, from the selection's first to its last,
    /// or to its card's last if it has one. The card follows the
    /// selection's last row, so its rows come after the selection's.
    fn selection_rows(&self, layout: &Layout<'_>) -> Option<Range<usize>> {
        let (first, last) = self.rows_of(layout.wrapped)?;
        let end = layout.card.map_or(last, |(after, rows)| after + rows);
        Some(first..end + 1)
    }

    /// The first and last wrapped rows of the selection: its words', or
    /// its line's if it has no words to draw.
    fn rows_of(&self, wrapped: &Wrapped) -> Option<(usize, usize)> {
        let index = self.selected?;
        if let Some(rows) = wrapped.items.get(index).copied().flatten() {
            return Some(rows);
        }
        let rows = wrapped.lines.get(self.items.get(index)?.line)?;
        Some((rows.start, rows.end.checked_sub(1)?))
    }
}

/// The scroll that brings `rows` into a page of `page` rows from `scroll`,
/// moving as little as it can; their top if they don't all fit.
pub(super) fn into_view(scroll: usize, rows: Range<usize>, page: usize) -> usize {
    // At least the scroll that shows their end, and at most their start,
    // which wins when they don't all fit.
    scroll.max(rows.end.saturating_sub(page)).min(rows.start)
}

/// The text's lines wrapped to a width.
#[derive(Debug)]
struct Wrapped {
    /// The width the text is wrapped to, gutter not included.
    width: usize,
    /// The rows, in order.
    rows: Vec<Row>,
    /// Each line's rows.
    lines: Vec<Range<usize>>,
    /// Each item's first and last rows, if it has words to draw.
    items: Vec<Option<(usize, usize)>>,
}

/// A wrapped row of a line.
#[derive(Debug)]
struct Row {
    /// The index of its line.
    line: usize,
    /// Whether it's the line's first row, which has the time and marker.
    first: bool,
    /// Its text, in runs of one item or of plain words.
    runs: Vec<Run>,
}

/// Text in a row that's all of one item, or all plain.
#[derive(Debug)]
struct Run {
    /// The text.
    text: String,
    /// The index of its item, or `None` for plain words.
    item: Option<usize>,
}

/// A grapheme of a line, with the columns it takes and its item.
#[derive(Debug)]
struct Glyph {
    /// The grapheme, with only what is drawn.
    text: String,
    /// The columns it takes.
    width: usize,
    /// The index of its item, or `None` in plain words.
    item: Option<usize>,
}

/// The rows the panel shows: the wrapped rows with the card's rows after
/// the row that ends the selected word.
#[derive(Debug)]
struct Layout<'w> {
    /// The wrapped rows.
    wrapped: &'w Wrapped,
    /// The wrapped row the card follows, and how many rows it has.
    card: Option<(usize, usize)>,
    /// Which of the card's rows the user is on.
    current: Range<usize>,
}

/// What one of the panel's rows is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Slot {
    /// The wrapped row with this index.
    Text(usize),
    /// The card's row with this index.
    Card(usize),
}

impl Layout<'_> {
    /// How many rows there are, the card's included.
    fn len(&self) -> usize {
        self.wrapped.rows.len() + self.card.map_or(0, |(_, rows)| rows)
    }

    /// The rows, among these, of the card's that the user is on, if there's
    /// a card.
    fn current_rows(&self) -> Option<Range<usize>> {
        let first = self.card?.0 + 1;
        Some(first + self.current.start..first + self.current.end)
    }

    /// What row `place` is.
    fn at(&self, place: usize) -> Slot {
        match self.card {
            Some((after, _)) if place <= after => Slot::Text(place),
            Some((after, rows)) if place <= after + rows => Slot::Card(place - after - 1),
            Some((_, rows)) => Slot::Text(place - rows),
            None => Slot::Text(place),
        }
    }
}

/// The fixes and unresolved words of `text`, in reading order.
fn items_of(text: &ReviewText) -> Vec<Item> {
    let mut items = Vec::new();
    for (line, text_line) in text.lines.iter().enumerate() {
        for piece in &text_line.pieces {
            match piece {
                Piece::Plain(_) => {}
                Piece::Fix { id, .. } => items.push(Item {
                    id: *id,
                    open: false,
                    line,
                }),
                Piece::Open { id, .. } => items.push(Item {
                    id: *id,
                    open: true,
                    line,
                }),
            }
        }
    }
    items
}

/// `text`'s lines wrapped to `width` columns, each at least one row;
/// `items` is how many fixes and words it has.
fn wrap_text(text: &ReviewText, width: usize, items: usize) -> Wrapped {
    let mut wrapped = Wrapped {
        width,
        rows: Vec::new(),
        lines: Vec::new(),
        items: vec![None; items],
    };
    let mut next_item = 0;
    for (line, text_line) in text.lines.iter().enumerate() {
        let start = wrapped.rows.len();
        let words = words_of(&text_line.pieces, &mut next_item);
        for (n, glyphs) in fill(words, width).into_iter().enumerate() {
            let row = wrapped.rows.len();
            for item in glyphs.iter().filter_map(|glyph| glyph.item) {
                if let Some(rows) = wrapped.items.get_mut(item) {
                    *rows = Some(rows.map_or((row, row), |(first, _)| (first, row)));
                }
            }
            wrapped.rows.push(Row {
                line,
                first: n == 0,
                runs: runs_of(glyphs),
            });
        }
        wrapped.lines.push(start..wrapped.rows.len());
    }
    wrapped
}

/// The words of a line's `pieces`, each a run of graphemes between
/// whitespace; a word can run across pieces (`mortise` then `,`). Each
/// fix or word takes the next item index from `next_item`.
fn words_of(pieces: &[Piece], next_item: &mut usize) -> Vec<Vec<Glyph>> {
    let mut words = Vec::new();
    let mut word = Vec::new();
    for piece in pieces {
        let (text, item) = match piece {
            Piece::Plain(text) => (text, None),
            Piece::Fix { text, .. } | Piece::Open { text, .. } => {
                *next_item += 1;
                (text, Some(*next_item - 1))
            }
        };
        for (grapheme, _) in graphemes(text) {
            if grapheme.chars().all(char::is_whitespace) {
                if !word.is_empty() {
                    words.push(std::mem::take(&mut word));
                }
                continue;
            }
            // Control and bidirectional characters never reach the screen.
            let text: String = grapheme.chars().filter(|&c| is_drawn(c)).collect();
            let width = display_width(&text);
            if width > 0 {
                word.push(Glyph { text, width, item });
            }
        }
    }
    if !word.is_empty() {
        words.push(word);
    }
    words
}

/// `words` filled into rows of `width` columns, a space between words and
/// a word too long for a row broken between graphemes; at least one row.
fn fill(words: Vec<Vec<Glyph>>, width: usize) -> Vec<Vec<Glyph>> {
    let mut rows = Vec::new();
    let mut row: Vec<Glyph> = Vec::new();
    let mut used = 0;
    for word in words {
        let word_width: usize = word.iter().map(|glyph| glyph.width).sum();
        if used > 0 && used + 1 + word_width <= width {
            // The space is part of an item only inside it, so an underline
            // runs across a fix of two words but not past its ends.
            let before = row.last().and_then(|glyph| glyph.item);
            let after = word.first().and_then(|glyph| glyph.item);
            let item = before.filter(|_| before == after);
            row.push(Glyph {
                text: " ".to_owned(),
                width: 1,
                item,
            });
            used += 1 + word_width;
            row.extend(word);
            continue;
        }
        if used > 0 {
            rows.push(std::mem::take(&mut row));
            used = 0;
        }
        for glyph in word {
            if used > 0 && used + glyph.width > width {
                rows.push(std::mem::take(&mut row));
                used = 0;
            }
            used += glyph.width;
            row.push(glyph);
        }
    }
    if !row.is_empty() || rows.is_empty() {
        rows.push(row);
    }
    rows
}

/// `glyphs` joined into runs of one item, or of plain words.
fn runs_of(glyphs: Vec<Glyph>) -> Vec<Run> {
    let mut runs: Vec<Run> = Vec::new();
    for glyph in glyphs {
        match runs.last_mut() {
            Some(run) if run.item == glyph.item => run.text.push_str(&glyph.text),
            _ => runs.push(Run {
                text: glyph.text,
                item: glyph.item,
            }),
        }
    }
    runs
}

impl Review {
    /// Draws the Transcript tab in `panel`. Gives the stretch of the
    /// session in view, from the first line's start to the last line's
    /// end, for the band.
    pub(super) fn draw_transcript(
        &mut self,
        panel: Rect,
        buf: &mut Buffer,
    ) -> Option<(SessionTime, SessionTime)> {
        let width = usize::from(panel.width.saturating_sub(GUTTER));
        let page_rows = usize::from(panel.height).max(1);
        // A window made smaller may leave out the row `⏎` would answer with.
        let resized = self.reading.page_rows != page_rows
            || self
                .reading
                .wrapped
                .as_ref()
                .is_some_and(|w| w.width != width);
        if resized && self.shown_card().is_some() {
            self.reading.reveal_card();
        }
        self.reading.page_rows = page_rows;
        if self.text.lines.is_empty() {
            let hint = match self.text.source {
                TextSource::Final => "No text yet.",
                TextSource::Live => "No speech heard yet.",
            };
            buf.set_line(
                panel.x,
                panel.y,
                &Line::styled(hint, self.theme.text_hint),
                panel.width,
            );
            self.reading.shown = None;
            return None;
        }
        let wrapped = match self.reading.wrapped.take() {
            Some(wrapped) if wrapped.width == width => wrapped,
            _ => wrap_text(&self.text, width, self.reading.items.len()),
        };
        let card = shown_card(&self.text, &self.reading, &self.cards)
            .map(|card| self.card.rows(card, width, &self.theme))
            .unwrap_or_default();
        let anchor = self.reading.rows_of(&wrapped).map(|(_, last)| last);
        let layout = Layout {
            wrapped: &wrapped,
            card: anchor
                .filter(|_| !card.lines.is_empty())
                .map(|at| (at, card.lines.len())),
            current: card.current,
        };
        self.reading.settle(&layout);
        let in_view = self.draw_rows(panel, &layout, &card.lines, buf);
        self.reading.wrapped = Some(wrapped);
        in_view
    }

    /// Draws `layout`'s rows from the scroll on into `panel`, the card's
    /// from `card`. Notes the lines in view, and gives the stretch of the
    /// session they hold.
    fn draw_rows(
        &mut self,
        panel: Rect,
        layout: &Layout<'_>,
        card: &[Line<'static>],
        buf: &mut Buffer,
    ) -> Option<(SessionTime, SessionTime)> {
        let text_x = panel.x + GUTTER;
        let text_width = panel.width.saturating_sub(GUTTER);
        let mut shown: Option<(usize, usize)> = None;
        for (y, place) in (panel.y..panel.bottom()).zip(self.reading.scroll..layout.len()) {
            match layout.at(place) {
                Slot::Text(index) => {
                    let Some(row) = layout.wrapped.rows.get(index) else {
                        continue;
                    };
                    let Some(line) = self.text.lines.get(row.line) else {
                        continue;
                    };
                    buf.set_line(panel.x, y, &self.text_row(row, line), panel.width);
                    shown = Some(shown.map_or((row.line, row.line), |(top, _)| (top, row.line)));
                }
                Slot::Card(index) => {
                    if let Some(line) = card.get(index) {
                        buf.set_line(text_x, y, line, text_width);
                        buf.set_style(Rect::new(text_x, y, text_width, 1), self.theme.highlight);
                    }
                }
            }
        }
        self.reading.shown = shown;
        let (top, bottom) = shown?;
        let lines = self.text.lines.get(top..=bottom)?;
        let from = lines.iter().find_map(|line| line.at)?;
        let to = lines.iter().rev().find_map(|line| line.end.or(line.at))?;
        Some((from, to.max(from)))
    }

    /// A wrapped row of `line`: the gutter (the time and marker on the
    /// line's first row), then its runs, each in its piece's style.
    fn text_row(&self, row: &Row, line: &TextLine) -> Line<'static> {
        let mut spans = Vec::new();
        if row.first {
            // Eight columns for the time, so a line past ten hours still
            // fits the gutter.
            let time = line.at.map_or_else(String::new, clock);
            spans.push(Span::styled(
                format!("{time:<8}"),
                self.theme.text_secondary,
            ));
            spans.push(match line.marker {
                Some(Marker::Mark) => Span::styled("◆", self.theme.accent),
                Some(Marker::Note) => Span::styled("◇", self.theme.gold),
                None => Span::raw(" "),
            });
            spans.push(Span::raw(" "));
        } else {
            spans.push(Span::raw(" ".repeat(usize::from(GUTTER))));
        }
        for run in &row.runs {
            let style = run
                .item
                .and_then(|index| Some((self.reading.items.get(index)?.open, index)))
                .map_or(self.theme.text, |(open, index)| {
                    let selected = self.reading.selected == Some(index);
                    piece_style(&self.theme, open, selected)
                });
            spans.push(Span::styled(run.text.clone(), style));
        }
        Line::from(spans)
    }
}

/// How a fix (`open` false) or an unresolved word is drawn, `selected` or
/// not. A fix is underlined in gold; an unresolved word is underlined in
/// the accent colour and bold, so it never reads as a fix even without
/// colour (chosen on the built screen over the highlight background,
/// #162). The selection adds bold, and the highlight to a fix.
fn piece_style(theme: &Theme, open: bool, selected: bool) -> Style {
    let underlined = |colour: Style| {
        let style = theme.text.add_modifier(Modifier::UNDERLINED);
        colour
            .fg
            .map_or(style, |colour| style.underline_color(colour))
    };
    let style = if open {
        underlined(theme.accent).add_modifier(Modifier::BOLD)
    } else if selected {
        underlined(theme.gold).patch(theme.highlight)
    } else {
        underlined(theme.gold)
    };
    if selected {
        style.add_modifier(Modifier::BOLD)
    } else {
        style
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A line's pieces as one plain piece.
    fn plain(text: &str) -> Piece {
        Piece::Plain(text.into())
    }

    /// The rows `pieces` wrap to at `width`, as text.
    fn rows(pieces: &[Piece], width: usize) -> Vec<String> {
        let mut next = 0;
        fill(words_of(pieces, &mut next), width)
            .into_iter()
            .map(|row| row.into_iter().map(|glyph| glyph.text).collect())
            .collect()
    }

    /// Words wrap across pieces, a word runs on into the next piece, and
    /// whitespace collapses.
    #[test]
    fn pieces_wrap_as_one_text() {
        let fix = Piece::Fix {
            text: "mortise".into(),
            id: CorrectionId::new(1),
        };
        let pieces = vec![plain("cut the  "), fix, plain(", then the tenon")];
        assert_eq!(
            rows(&pieces, 12),
            ["cut the", "mortise,", "then the", "tenon"]
        );
    }

    /// A word longer than the row breaks between graphemes, and an empty
    /// line is still a row.
    #[test]
    fn a_long_word_breaks_and_an_empty_line_is_a_row() {
        assert_eq!(rows(&[plain("dovetailing")], 4), ["dove", "tail", "ing"]);
        assert_eq!(rows(&[], 4), [""]);
    }

    /// The space inside a fix of two words is the fix's; the spaces either
    /// side of it are plain.
    #[test]
    fn only_a_space_inside_a_fix_is_the_fix_s() {
        let fix = Piece::Fix {
            text: "dado rail".into(),
            id: CorrectionId::new(1),
        };
        let mut next = 0;
        let words = words_of(&[plain("a "), fix, plain(" here")], &mut next);
        let runs = runs_of(fill(words, 40).remove(0));
        let runs: Vec<(&str, Option<usize>)> = runs
            .iter()
            .map(|run| (run.text.as_str(), run.item))
            .collect();
        assert_eq!(
            runs,
            [("a ", None), ("dado rail", Some(0)), (" here", None)]
        );
    }

    /// The scroll moves as little as it can to bring rows into view.
    #[test]
    fn into_view_moves_as_little_as_it_can() {
        assert_eq!(into_view(10, 12..14, 5), 10);
        assert_eq!(into_view(10, 4..6, 5), 4);
        assert_eq!(into_view(10, 14..17, 5), 12);
        assert_eq!(into_view(10, 20..30, 5), 20);
    }

    /// A grapheme wider than the row takes a row of its own, with no empty
    /// row before it.
    #[test]
    fn a_glyph_wider_than_the_row_takes_one_row() {
        assert_eq!(rows(&[plain("木")], 1), ["木"]);
    }

    /// A character that isn't drawn makes no word, and so no second space.
    #[test]
    fn an_undrawn_character_makes_no_word() {
        assert_eq!(rows(&[plain("a \u{200e} b")], 40), ["a b"]);
    }

    /// The wrapped rows are kept while the width stays, and wrapped again
    /// for a new width: a row changed in the kept rows is drawn as changed
    /// until the width moves.
    #[test]
    fn the_wrapped_rows_are_kept_until_the_width_changes() {
        let mut review = Review::new(super::super::ReviewHeader::default(), Theme::default());
        review.set_text(ReviewText {
            source: TextSource::Final,
            lines: vec![TextLine {
                at: None,
                end: None,
                marker: None,
                pieces: vec![plain("mortise")],
            }],
        });
        let drawn_at = |review: &mut Review, width: u16| {
            let panel = Rect::new(0, 0, width, 1);
            let mut buf = Buffer::empty(panel);
            review.draw_transcript(panel, &mut buf);
            (0..width).map(|x| buf[(x, 0)].symbol()).collect::<String>()
        };
        drawn_at(&mut review, 40);
        let cached = review
            .reading
            .wrapped
            .as_mut()
            .and_then(|w| w.rows.first_mut());
        cached.and_then(|row| row.runs.first_mut()).unwrap().text = "tenon".into();
        let same = drawn_at(&mut review, 40);
        let wider = drawn_at(&mut review, 50);
        assert_eq!(
            [same.trim_end(), wider.trim_end()],
            ["          tenon", "          mortise"]
        );
    }
}
