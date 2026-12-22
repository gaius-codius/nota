//! The Terms tab: every correction in the session, grouped by where it
//! stands so what needs the user comes first, with the selected row's
//! reason under it. Its keys go to a word, accept, undo and filter.

use ratatui::buffer::Buffer;
use ratatui::crossterm::event::KeyCode;
use ratatui::layout::Rect;
use ratatui::style::Style;
use ratatui::text::{Line, Span};

use super::frame::fit;
use super::transcript::into_view;
use super::{CorrectionId, ReviewAction, TermOutcome, TermRow, clock, drawn};
use crate::Theme;
use crate::render::{spans_width, truncate};
use crate::text::{display_width, wrap};

/// The columns `▸ ` takes before a row's time.
const POINTER: usize = 2;

/// Where the heard words start, and the `why:` line under them.
const HEARD_COLUMN: usize = 11;

/// What comes before the text a row writes, on the lines under it.
const ARROW: &str = "→ ";

/// The most rows the `why:` line wraps to.
const MAX_WHY_ROWS: usize = 2;

/// The groups the rows are listed in, in this order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Group {
    /// Open cards.
    ToCheck,
    /// Fixes in the text.
    Fixed,
    /// The rest: undone, kept, logged, or still being placed.
    NotFixed,
}

impl Group {
    /// The groups in the order they're listed.
    const ALL: [Self; 3] = [Self::ToCheck, Self::Fixed, Self::NotFixed];

    /// The group a row with `outcome` is listed in.
    const fn of(outcome: TermOutcome) -> Self {
        match outcome {
            TermOutcome::ToCheck => Self::ToCheck,
            TermOutcome::Fixed | TermOutcome::Accepted => Self::Fixed,
            TermOutcome::Undone
            | TermOutcome::KeptAsHeard
            | TermOutcome::Rejected
            | TermOutcome::OverCap
            | TermOutcome::Superseded
            | TermOutcome::Placing => Self::NotFixed,
        }
    }

    /// The group's heading, before its count.
    const fn heading(self) -> &'static str {
        match self {
            Self::ToCheck => "To check",
            Self::Fixed => "Fixed",
            Self::NotFixed => "Not fixed",
        }
    }
}

/// Which rows are listed: `f` moves through them in this order.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
enum Filter {
    /// Every row.
    #[default]
    All,
    /// Only one group's.
    Only(Group),
}

impl Filter {
    /// The filter `f` moves to.
    const fn next(self) -> Self {
        match self {
            Self::All => Self::Only(Group::ToCheck),
            Self::Only(Group::ToCheck) => Self::Only(Group::Fixed),
            Self::Only(Group::Fixed) => Self::Only(Group::NotFixed),
            Self::Only(Group::NotFixed) => Self::All,
        }
    }

    /// Whether `group`'s rows are listed.
    fn admits(self, group: Group) -> bool {
        self == Self::All || self == Self::Only(group)
    }

    /// The panel's first row while filtered: `showing: to check`.
    const fn label(self) -> Option<&'static str> {
        match self {
            Self::All => None,
            Self::Only(Group::ToCheck) => Some("showing: to check"),
            Self::Only(Group::Fixed) => Some("showing: fixed"),
            Self::Only(Group::NotFixed) => Some("showing: not fixed"),
        }
    }
}

/// What a key on the Terms tab asks for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Listed {
    /// Something of the app.
    Asks(ReviewAction),
    /// The Transcript tab, at correction `id`'s word, or at `line`.
    GoTo {
        /// The correction.
        id: CorrectionId,
        /// Its line, if the text has one.
        line: Option<usize>,
    },
}

/// The Terms tab's place: its filter, selection and scroll.
#[derive(Debug, Default)]
pub(super) struct Listing {
    /// Which rows are listed.
    filter: Filter,
    /// The selected row's index among those listed, and its correction.
    selected: Option<(usize, CorrectionId)>,
    /// The first panel row shown.
    scroll: usize,
}

/// One of the panel's rows.
#[derive(Debug)]
struct PanelRow {
    /// What it shows.
    line: Line<'static>,
    /// Whether it's the selected row, which has the highlight.
    selected: bool,
}

impl PanelRow {
    /// A row that isn't the selected one.
    const fn plain(line: Line<'static>) -> Self {
        Self {
            line,
            selected: false,
        }
    }
}

impl Listing {
    /// The rows listed under the filter, in their groups' order and in
    /// the given order within each.
    fn listed<'r>(&self, rows: &'r [TermRow]) -> Vec<&'r TermRow> {
        Group::ALL
            .into_iter()
            .filter(|&group| self.filter.admits(group))
            .flat_map(|group| {
                rows.iter()
                    .filter(move |row| Group::of(row.outcome) == group)
            })
            .collect()
    }

    /// Keeps the selection on its correction if it's still listed, else on
    /// the row now in its place; the first row if none was selected.
    pub(super) fn sync(&mut self, rows: &[TermRow]) {
        let listed = self.listed(rows);
        let Some(last) = listed.len().checked_sub(1) else {
            self.selected = None;
            return;
        };
        let index = match self.selected {
            Some((index, id)) => listed
                .iter()
                .position(|row| row.id == id)
                .unwrap_or_else(|| index.min(last)),
            None => 0,
        };
        self.selected = listed.get(index).map(|row| (index, row.id));
    }

    /// The selected row.
    fn selected_row<'r>(&self, rows: &'r [TermRow]) -> Option<&'r TermRow> {
        let (_, id) = self.selected?;
        rows.iter().find(|row| row.id == id)
    }

    /// Applies a key on the Terms tab to `rows`, and gives what it asks
    /// for, if anything.
    pub(super) fn key(&mut self, rows: &[TermRow], code: KeyCode) -> Option<Listed> {
        match code {
            KeyCode::Up | KeyCode::Char('k') => self.step(rows, false),
            KeyCode::Down | KeyCode::Char('j') => self.step(rows, true),
            KeyCode::Char('f') => {
                self.filter = self.filter.next();
                self.sync(rows);
            }
            KeyCode::Enter => {
                let row = self.selected_row(rows)?;
                return Some(Listed::GoTo {
                    id: row.id,
                    line: row.line,
                });
            }
            KeyCode::Char('a') => return accept(self.selected_row(rows)?).map(Listed::Asks),
            KeyCode::Char('u') => return undo(self.selected_row(rows)?).map(Listed::Asks),
            _ => {}
        }
        None
    }

    /// Moves the selection a row down (`down`) or up, stopping at the ends.
    fn step(&mut self, rows: &[TermRow], down: bool) {
        let listed = self.listed(rows);
        let Some((index, _)) = self.selected else {
            return;
        };
        let index = if down {
            (index + 1).min(listed.len().saturating_sub(1))
        } else {
            index.saturating_sub(1)
        };
        self.selected = listed.get(index).map(|row| (index, row.id));
    }

    /// Draws `rows` in `panel`, the selected row kept in view; `running`
    /// while clean-up still runs.
    pub(super) fn draw(
        &mut self,
        rows: &[TermRow],
        running: bool,
        panel: Rect,
        theme: &Theme,
        buf: &mut Buffer,
    ) {
        let width = usize::from(panel.width);
        let lines = self.panel_rows(rows, running, width, theme);
        let page = usize::from(panel.height);
        // The selected row and the lines under it are the selection's rows.
        if let Some(start) = lines.iter().position(|row| row.selected) {
            let under = self
                .selected_row(rows)
                .map_or(0, |row| lines_under(row, width, theme).len());
            self.scroll = into_view(self.scroll, start..start + 1 + under, page);
        }
        self.scroll = self.scroll.min(lines.len().saturating_sub(page));
        for (y, row) in (panel.y..panel.bottom()).zip(lines.iter().skip(self.scroll)) {
            buf.set_line(panel.x, y, &row.line, panel.width);
            if row.selected {
                buf.set_style(Rect::new(panel.x, y, panel.width, 1), theme.highlight);
            }
        }
    }

    /// Every row of the panel: the filter's label, then each group's
    /// heading and rows, with the selected row's lines under it.
    fn panel_rows(
        &self,
        rows: &[TermRow],
        running: bool,
        width: usize,
        theme: &Theme,
    ) -> Vec<PanelRow> {
        let mut out = Vec::new();
        if let Some(label) = self.filter.label() {
            out.push(PanelRow::plain(Line::styled(label, theme.text_hint)));
        } else if rows.is_empty() {
            let hint = if running {
                "No corrections yet."
            } else {
                "No corrections in this session."
            };
            out.push(PanelRow::plain(Line::styled(hint, theme.text_hint)));
        }
        for group in Group::ALL.into_iter().filter(|&g| self.filter.admits(g)) {
            out.extend(self.group_rows(rows, group, width, theme));
        }
        out
    }

    /// `group`'s heading and rows, with the selected row's lines under it
    /// ([`lines_under`]); nothing if it has no rows.
    fn group_rows(
        &self,
        rows: &[TermRow],
        group: Group,
        width: usize,
        theme: &Theme,
    ) -> Vec<PanelRow> {
        let members: Vec<&TermRow> = rows
            .iter()
            .filter(|row| Group::of(row.outcome) == group)
            .collect();
        if members.is_empty() {
            return Vec::new();
        }
        let heading = format!("{} {}", group.heading(), members.len());
        let mut out = vec![PanelRow::plain(Line::styled(heading, theme.gold))];
        let selected = self.selected.map(|(_, id)| id);
        for row in members {
            let is_selected = selected == Some(row.id);
            out.push(PanelRow {
                line: row_line(row, is_selected, width, theme),
                selected: is_selected,
            });
            if is_selected {
                out.extend(
                    lines_under(row, width, theme)
                        .into_iter()
                        .map(PanelRow::plain),
                );
            }
        }
        out
    }
}

/// What `a` asks for on `row`: an open card is answered with its own
/// text, and a correction not in the text is applied; a fix already in
/// the text, or one still being placed, has nothing to accept.
fn accept(row: &TermRow) -> Option<ReviewAction> {
    match row.outcome {
        TermOutcome::ToCheck => Some(ReviewAction::Choose {
            card: row.id,
            chosen: row.id,
        }),
        TermOutcome::Undone
        | TermOutcome::KeptAsHeard
        | TermOutcome::Rejected
        | TermOutcome::OverCap
        | TermOutcome::Superseded => Some(ReviewAction::Accept(row.id)),
        TermOutcome::Fixed | TermOutcome::Accepted | TermOutcome::Placing => None,
    }
}

/// What `u` asks for on `row`: only a fix in the text can be undone.
fn undo(row: &TermRow) -> Option<ReviewAction> {
    matches!(row.outcome, TermOutcome::Fixed | TermOutcome::Accepted)
        .then_some(ReviewAction::Undo(row.id))
}

/// `row` as the list shows it, `width` columns: the pointer, the time,
/// `heard → term` cut short to fit, and the outcome at the right, never
/// cut.
fn row_line(row: &TermRow, selected: bool, width: usize, theme: &Theme) -> Line<'static> {
    let room = words_room(row, width, theme);
    let mut spans = lead(row, selected, theme);
    spans.extend(fit(truncate(words(row, theme), room), room + 1));
    spans.push(outcome_span(row.outcome, theme));
    Line::from(spans)
}

/// What comes before `row`'s words: the pointer and the time.
fn lead(row: &TermRow, selected: bool, theme: &Theme) -> Vec<Span<'static>> {
    let pointer = if selected {
        Span::styled("▸ ", theme.accent)
    } else {
        Span::raw(" ".repeat(POINTER))
    };
    let time = row.at.map_or_else(String::new, clock);
    vec![
        pointer,
        Span::styled(format!("{time:<7}  "), theme.text_secondary),
    ]
}

/// `row`'s `heard → term`, uncut.
fn words(row: &TermRow, theme: &Theme) -> Vec<Span<'static>> {
    vec![
        Span::styled(drawn(&row.heard), theme.text),
        Span::styled(" → ", theme.text_hint),
        Span::styled(drawn(&row.term), theme.text),
    ]
}

/// The columns `row`'s words have, between what comes before them and at
/// least a space before the outcome.
fn words_room(row: &TermRow, width: usize, theme: &Theme) -> usize {
    let lead = spans_width(&lead(row, false, theme));
    let outcome = spans_width(&[outcome_span(row.outcome, theme)]);
    width.saturating_sub(lead + outcome + 1)
}

/// The lines under the selected `row`: all of the text it writes, where the
/// row cuts it, then its reason. `a` writes that text, so none of it may be
/// hidden.
fn lines_under(row: &TermRow, width: usize, theme: &Theme) -> Vec<Line<'static>> {
    let mut lines = cut_lines(row, width, theme);
    lines.extend(why_lines(row, width, theme));
    lines
}

/// All of the text `row` writes after an arrow, wrapped under its heard
/// words; none if the row has room for it.
fn cut_lines(row: &TermRow, width: usize, theme: &Theme) -> Vec<Line<'static>> {
    if spans_width(&words(row, theme)) <= words_room(row, width, theme) {
        return Vec::new();
    }
    let hang = HEARD_COLUMN + display_width(ARROW);
    wrap(&drawn(&row.term), width.saturating_sub(hang))
        .into_iter()
        .enumerate()
        .map(|(n, text)| {
            let arrow = if n == 0 { ARROW } else { "" };
            Line::from(vec![
                Span::styled(format!("{arrow:>hang$}"), theme.text_hint),
                Span::styled(text, theme.text),
            ])
        })
        .collect()
}

/// An outcome's glyph and words, in its colour.
fn outcome_span(outcome: TermOutcome, theme: &Theme) -> Span<'static> {
    let (text, style): (&str, Style) = match outcome {
        TermOutcome::ToCheck => ("! to check", theme.gold),
        TermOutcome::Fixed => ("✓ fixed", theme.green),
        TermOutcome::Accepted => ("✓ accepted", theme.green),
        TermOutcome::Undone => ("○ undone", theme.text_hint),
        TermOutcome::KeptAsHeard => ("○ kept as heard", theme.text_hint),
        TermOutcome::Rejected => ("○ rejected", theme.text_hint),
        TermOutcome::OverCap => ("○ over the cap", theme.text_hint),
        TermOutcome::Superseded => ("○ superseded", theme.text_hint),
        TermOutcome::Placing => ("◐ placing", theme.text_hint),
    };
    Span::styled(text, style)
}

/// The `why:` lines under the selected `row`, under its heard words,
/// wrapped to at most [`MAX_WHY_ROWS`]; none if it has no reason.
fn why_lines(row: &TermRow, width: usize, theme: &Theme) -> Vec<Line<'static>> {
    if row.why.trim().is_empty() {
        return Vec::new();
    }
    let indent = " ".repeat(HEARD_COLUMN);
    wrap(
        &format!("why: {}", row.why),
        width.saturating_sub(HEARD_COLUMN),
    )
    .into_iter()
    .take(MAX_WHY_ROWS)
    .map(|text| {
        Line::from(vec![
            Span::raw(indent.clone()),
            Span::styled(text, theme.text_secondary),
        ])
    })
    .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `f` moves through every filter and back to all.
    #[test]
    fn the_filter_cycles_back_to_all() {
        let mut filter = Filter::All;
        let mut seen = Vec::new();
        for _ in 0..4 {
            filter = filter.next();
            seen.push(filter.label());
        }
        assert_eq!(
            seen,
            [
                Some("showing: to check"),
                Some("showing: fixed"),
                Some("showing: not fixed"),
                None
            ]
        );
    }

    /// Twelve fixed rows, each with a reason.
    fn fixed_rows() -> Vec<TermRow> {
        (0..12)
            .map(|n| TermRow {
                id: CorrectionId::new(n),
                at: None,
                heard: format!("heard {n:02}"),
                term: format!("term {n:02}"),
                outcome: TermOutcome::Fixed,
                why: "the decider said yes".into(),
                line: None,
            })
            .collect()
    }

    /// Draws `listing`'s `rows` in a panel 60 columns wide and `height`
    /// high, and gives its rows as text.
    fn shown(listing: &mut Listing, rows: &[TermRow], height: u16) -> Vec<String> {
        let panel = Rect::new(0, 0, 60, height);
        let mut buf = Buffer::empty(panel);
        listing.draw(rows, false, panel, &Theme::default(), &mut buf);
        (0..height)
            .map(|y| (0..60).map(|x| buf[(x, y)].symbol()).collect())
            .collect()
    }

    /// Going down, the view moves as little as it can and keeps the
    /// selected row's `why:` line in it; going back up, the selected row
    /// becomes the top one.
    #[test]
    fn the_selection_and_its_reason_stay_in_view() {
        let rows = fixed_rows();
        let mut listing = Listing::default();
        listing.sync(&rows);
        shown(&mut listing, &rows, 6);
        for code in [
            KeyCode::Down,
            KeyCode::Char('j'),
            KeyCode::Down,
            KeyCode::Char('j'),
            KeyCode::Down,
        ] {
            listing.key(&rows, code);
            shown(&mut listing, &rows, 6);
        }
        let down = shown(&mut listing, &rows, 6);
        for code in [
            KeyCode::Up,
            KeyCode::Char('k'),
            KeyCode::Up,
            KeyCode::Char('k'),
            KeyCode::Up,
        ] {
            listing.key(&rows, code);
            shown(&mut listing, &rows, 6);
        }
        let up = shown(&mut listing, &rows, 6);
        assert!(down[0].contains("heard 01"), "{down:#?}");
        assert!(
            down[4].starts_with("▸") && down[4].contains("heard 05"),
            "{down:#?}"
        );
        assert!(
            down[5].trim_start().starts_with("why: the decider"),
            "{down:#?}"
        );
        assert!(
            up[0].starts_with("▸") && up[0].contains("heard 00"),
            "{up:#?}"
        );
        assert!(
            up[1].trim_start().starts_with("why: the decider"),
            "{up:#?}"
        );
    }

    /// A page too short for a row and its reason shows the row.
    #[test]
    fn a_page_too_short_for_the_reason_shows_the_row() {
        let rows = fixed_rows();
        let mut listing = Listing::default();
        listing.sync(&rows);
        for n in 0..4 {
            let page = shown(&mut listing, &rows, 1);
            assert!(
                page[0].starts_with("▸") && page[0].contains(&format!("heard {n:02}")),
                "{page:?}"
            );
            listing.key(&rows, KeyCode::Down);
        }
    }
}
