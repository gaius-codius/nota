//! The "to check" card opened under an unresolved word: its candidates,
//! the reason the best one matched, "keep as heard", and a word typed in
//! place of them. Its keys come back as the [`ReviewAction`]s that answer
//! it.

use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::text::{Line, Span};
use unicode_segmentation::UnicodeSegmentation;

use super::frame::{edge, fit, pad};
use super::{Card, CorrectionId, ReviewAction, clock, drawn};
use crate::Theme;
use crate::render::tail_within;
use crate::text::{has_visible_text, is_drawn};

/// The columns a candidate's term takes before `best match`.
const TERM_WIDTH: usize = 18;

/// The words before the word being typed.
const TYPE_PROMPT: &str = "  type the word: ";

/// The card's place: which row is chosen, and the word being typed.
#[derive(Debug, Default)]
pub(super) struct CardState {
    /// The card shown, if any: the state belongs to it.
    shown: Option<CorrectionId>,
    /// The chosen row: a candidate's index, or the candidates' count for
    /// "keep as heard".
    row: usize,
    /// The word being typed after `e`, if it is.
    typing: Option<String>,
}

/// What a key did on the card.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum CardKey {
    /// It answers the card, or plays it.
    Asks(ReviewAction),
    /// It moved on the card, or started typing.
    Taken,
    /// It isn't the card's: the screen handles it.
    Passed,
}

impl CardState {
    /// Starts afresh when `card` isn't the card the state belongs to, and
    /// keeps the chosen row on the card when its candidates change.
    pub(super) fn sync(&mut self, card: Option<&Card>) {
        match card {
            Some(card) if self.shown == Some(card.id) => {
                self.row = self.row.min(card.candidates.len());
            }
            _ => {
                *self = Self {
                    shown: card.map(|card| card.id),
                    ..Self::default()
                };
            }
        }
    }

    /// Whether a word is being typed on the card.
    pub(super) const fn is_typing(&self) -> bool {
        self.typing.is_some()
    }

    /// A key on `card` while no word is being typed.
    pub(super) fn key(&mut self, card: &Card, code: KeyCode) -> CardKey {
        let keep = card.candidates.len();
        match code {
            KeyCode::Up | KeyCode::Char('k') => self.row = self.row.saturating_sub(1),
            KeyCode::Down | KeyCode::Char('j') => self.row = (self.row + 1).min(keep),
            KeyCode::Enter => {
                return CardKey::Asks(card.candidates.get(self.row).map_or(
                    ReviewAction::KeepAsHeard(card.id),
                    |candidate| ReviewAction::Choose {
                        card: card.id,
                        chosen: candidate.id,
                    },
                ));
            }
            KeyCode::Char(' ') => return CardKey::Asks(ReviewAction::Play(card.id)),
            KeyCode::Char('e') => self.typing = Some(String::new()),
            _ => return CardKey::Passed,
        }
        CardKey::Taken
    }

    /// A key while a word is being typed on `card`: every key is the
    /// word's but `⏎`, which answers the card with it, `esc`, which stops
    /// typing, and Backspace.
    pub(super) fn typing_key(&mut self, card: &Card, key: KeyEvent) -> Option<ReviewAction> {
        let typing = self.typing.as_mut()?;
        match key.code {
            KeyCode::Esc => self.typing = None,
            // The word stays until the card goes, so a refused write
            // doesn't lose it.
            KeyCode::Enter if has_visible_text(typing) => {
                return Some(ReviewAction::Edit {
                    card: card.id,
                    text: typing.clone(),
                });
            }
            KeyCode::Backspace => {
                let keep = typing
                    .grapheme_indices(true)
                    .next_back()
                    .map_or(0, |(at, _)| at);
                typing.truncate(keep);
            }
            KeyCode::Char(c)
                if is_drawn(c)
                    && !key
                        .modifiers
                        .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
            {
                typing.push(c);
            }
            _ => {}
        }
        None
    }

    /// Adds pasted `text` to the word being typed, if one is: on one line,
    /// with only the characters that are drawn.
    pub(super) fn paste(&mut self, text: &str) {
        if let Some(typing) = &mut self.typing {
            typing.push_str(&drawn(text));
        }
    }

    /// `card`'s rows, `width` columns wide each, borders included.
    pub(super) fn lines(&self, card: &Card, width: usize, theme: &Theme) -> Vec<Line<'static>> {
        let inner = width.saturating_sub(2);
        let mut heading = vec![Span::styled(
            format!("heard “{}”", drawn(&card.heard)),
            theme.text,
        )];
        if let Some(at) = card.at {
            heading.push(Span::styled(format!(" at {}", clock(at)), theme.text));
        }
        let mut lines = vec![edge(('╭', '╮'), heading, width, theme.accent)];
        lines.extend(self.candidate_rows(card, inner, theme));
        let keep = vec![
            Span::raw(" "),
            self.pointer(card.candidates.len(), theme),
            Span::styled("keep as heard", theme.text),
        ];
        lines.push(body(keep, inner, theme));
        if let Some(typing) = &self.typing {
            lines.push(body(typed(typing, inner, theme), inner, theme));
        }
        lines.push(edge(('╰', '╯'), self.keys(theme), width, theme.accent));
        lines
    }

    /// The card's candidates, each a row inside its borders of `inner`
    /// columns, with the best match's reason under it.
    fn candidate_rows(&self, card: &Card, inner: usize, theme: &Theme) -> Vec<Line<'static>> {
        let mut lines = Vec::new();
        for (index, candidate) in card.candidates.iter().enumerate() {
            let mut spans = vec![
                Span::raw(" "),
                self.pointer(index, theme),
                Span::styled(pad(&drawn(&candidate.term), TERM_WIDTH), theme.text),
            ];
            if index == 0 {
                spans.push(Span::styled("best match", theme.green));
            }
            lines.push(body(spans, inner, theme));
            if let (0, Some(why)) = (index, &candidate.why) {
                let spans = vec![
                    Span::raw("   "),
                    Span::styled(drawn(why), theme.text_secondary),
                ];
                lines.push(body(spans, inner, theme));
            }
        }
        lines
    }

    /// `▸ ` on the chosen row, else two spaces.
    fn pointer(&self, row: usize, theme: &Theme) -> Span<'static> {
        if row == self.row {
            Span::styled("▸ ", theme.accent)
        } else {
            Span::raw("  ")
        }
    }

    /// The card's keys for its bottom border: while typing, only those
    /// that work then.
    fn keys(&self, theme: &Theme) -> Vec<Span<'static>> {
        let key = |key: &'static str, what: &'static str| {
            [
                Span::styled(key, theme.text),
                Span::styled(what, theme.text_hint),
            ]
        };
        if self.is_typing() {
            [key("⏎", " save  "), key("esc", " cancel")].concat()
        } else {
            [
                key("⏎", " choose  "),
                key("e", " edit  "),
                key("space", " play 5s"),
            ]
            .concat()
        }
    }
}

/// A row inside the card, `│ spans │`, its inside `inner` columns.
fn body(spans: Vec<Span<'static>>, inner: usize, theme: &Theme) -> Line<'static> {
    let mut row = vec![Span::styled("│", theme.accent)];
    row.extend(fit(spans, inner));
    row.push(Span::styled("│", theme.accent));
    Line::from(row)
}

/// The typing row: the prompt, then the end of the word that fits and the
/// cursor after it.
fn typed(typing: &str, inner: usize, theme: &Theme) -> Vec<Span<'static>> {
    let room = inner.saturating_sub(TYPE_PROMPT.len() + 1);
    vec![
        Span::styled(TYPE_PROMPT, theme.text_secondary),
        Span::styled(tail_within(typing, room).to_owned(), theme.text_bright),
        Span::styled("▏", theme.accent),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::review::Candidate;

    /// A card with two candidates.
    fn card() -> Card {
        Card {
            id: CorrectionId::new(7),
            heard: "more tease".into(),
            at: None,
            candidates: vec![
                Candidate {
                    id: CorrectionId::new(7),
                    term: "mortise".into(),
                    why: None,
                },
                Candidate {
                    id: CorrectionId::new(8),
                    term: "mortice".into(),
                    why: None,
                },
            ],
        }
    }

    /// Another card starts on its first row, without the word being typed
    /// on the last; the same card keeps both.
    #[test]
    fn another_card_starts_on_its_first_row() {
        let card = card();
        let mut state = CardState::default();
        state.sync(Some(&card));
        state.key(&card, KeyCode::Down);
        state.key(&card, KeyCode::Char('e'));
        state.sync(Some(&card));
        assert_eq!((state.row, state.is_typing()), (1, true));
        let other = Card {
            id: CorrectionId::new(9),
            ..card
        };
        state.sync(Some(&other));
        assert_eq!((state.row, state.is_typing()), (0, false));
    }

    /// Backspace takes off a whole grapheme, and a paste joins its lines.
    #[test]
    fn backspace_takes_a_grapheme_and_a_paste_one_line() {
        let card = card();
        let mut state = CardState::default();
        state.sync(Some(&card));
        state.key(&card, KeyCode::Char('e'));
        state.paste("te\nno\u{301}");
        assert_eq!(state.typing.as_deref(), Some("te no\u{301}"));
        state.typing_key(&card, KeyEvent::from(KeyCode::Backspace));
        assert_eq!(state.typing.as_deref(), Some("te n"));
    }
}
