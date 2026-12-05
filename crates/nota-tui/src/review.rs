//! The Review screen (the UI spec's `ReviewM3` and `ReviewTermsM3`): a
//! session's title, its timeline band, the tabs, and the Transcript or
//! Terms tab, where its corrections are seen, chosen and undone.
//!
//! **The screen decides nothing about the library.** The app reads the
//! session and gives the screen what to show: the text as lines of pieces
//! (plain words, applied fixes, unresolved words), the open cards with
//! their candidates, the Terms tab's rows with their outcomes and the
//! reasons in words, and the counts. A key that changes the session (an
//! undo, a choice on a card, an accept on Terms, playing a moment) comes
//! back as a [`ReviewAction`] naming the correction by its
//! [`CorrectionId`]; the app writes it and gives the screen the session
//! again. So everything shown is what the library holds.
//!
//! **Read-only text.** A session with no final pass shows its live text
//! ([`TextSource::Live`]), which has no fixes and no cards.

use std::time::Duration;

use nota_core::SessionTime;
use ratatui::Frame;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use ratatui::layout::Rect;
use ratatui::text::Span;

use crate::Theme;
use crate::render::{Keep, MIN_HEIGHT, MIN_WIDTH, frame_row, too_small};
use crate::text::is_drawn;

/// A correction as the app names it: the number of the proposal it comes
/// from. The screen only hands it back.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct CorrectionId(i64);

impl CorrectionId {
    /// The correction numbered `id`.
    #[must_use]
    pub const fn new(id: i64) -> Self {
        Self(id)
    }

    /// The number.
    #[must_use]
    pub const fn get(self) -> i64 {
        self.0
    }
}

/// What a session's title and length read as in the top border.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ReviewHeader {
    /// The session's title.
    pub title: String,
    /// When it was recorded, as Home words it (`30 Sep`), if known.
    pub date: Option<String>,
    /// How long it recorded, if known.
    pub duration: Option<Duration>,
}

/// Where the text shown comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextSource {
    /// The final pass's text, as the session's newest revision shows it:
    /// fixes and cards can be shown and changed.
    Final,
    /// The live text, for a session with no final pass yet: read only.
    Live,
}

/// A mark or note beside a line of text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Marker {
    /// A mark (◆) falls in the line's time.
    Mark,
    /// A note (◇) falls in the line's time, and no mark does.
    Note,
}

/// A run of a line's text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Piece {
    /// Words with nothing to show about them.
    Plain(
        /// The words.
        String,
    ),
    /// An applied fix: the words it reads as, underlined in gold. `u`
    /// undoes it.
    Fix {
        /// What the words read as.
        text: String,
        /// The correction it comes from.
        id: CorrectionId,
    },
    /// An unresolved word: a "to check" card's words. Selecting it opens
    /// the card under its line.
    Open {
        /// The words as heard.
        text: String,
        /// The card ([`Card::id`]).
        id: CorrectionId,
    },
}

/// One line of the text: a chunk of the final pass, or an utterance of
/// the live pass.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TextLine {
    /// When it was said, if known.
    pub at: Option<SessionTime>,
    /// When it ended, if known: with [`TextLine::at`], the stretch the
    /// band highlights while the line is in view.
    pub end: Option<SessionTime>,
    /// A mark or note in its time, shown beside its time.
    pub marker: Option<Marker>,
    /// Its text, in order. Pieces are joined as they are, so the app puts
    /// the spaces between them.
    pub pieces: Vec<Piece>,
}

/// A candidate on a card.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Candidate {
    /// The correction choosing it accepts.
    pub id: CorrectionId,
    /// The term.
    pub term: String,
    /// Why it matched, in words (`sounds like “en-said” · pharmacy`):
    /// shown under the best match only. `None` for the others.
    pub why: Option<String>,
}

/// A "to check" card: an unresolved word and the terms offered for it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Card {
    /// The card's own correction, which its [`Piece::Open`] names.
    pub id: CorrectionId,
    /// The words as heard.
    pub heard: String,
    /// When the first of them was said, if known.
    pub at: Option<SessionTime>,
    /// The candidates, best match first; never empty. "keep as heard"
    /// follows them on the card without being one.
    pub candidates: Vec<Candidate>,
}

/// Where a Terms row's correction stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TermOutcome {
    /// `! to check`: an open card.
    ToCheck,
    /// `✓ fixed`: applied by clean-up, and in the text.
    Fixed,
    /// `✓ accepted`: accepted by the user, and in the text.
    Accepted,
    /// `○ undone`: a fix the user undid.
    Undone,
    /// `○ kept as heard`: a card the user answered with "keep as heard",
    /// or a candidate on it they didn't choose.
    KeptAsHeard,
    /// `○ rejected`: rejected and logged by clean-up.
    Rejected,
    /// `○ over the cap`: a refused yes that didn't become a card.
    OverCap,
    /// `○ superseded`: a card whose words a later fix changed.
    Superseded,
    /// `◐ placing`: clean-up is still running and hasn't placed it.
    Placing,
}

/// One row of the Terms tab.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TermRow {
    /// The correction.
    pub id: CorrectionId,
    /// When its words were said, if known.
    pub at: Option<SessionTime>,
    /// The words as heard.
    pub heard: String,
    /// The term offered for them, or the words the user typed.
    pub term: String,
    /// Where it stands.
    pub outcome: TermOutcome,
    /// Why, from the decision log in words (`the decider said no`): the
    /// `why:` line under the selected row.
    pub why: String,
    /// The index in the text's lines ([`ReviewText::lines`]) of the line
    /// holding its words, for `⏎`; `None` if the text has no such line.
    pub line: Option<usize>,
}

/// The session's text, as the Transcript tab shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReviewText {
    /// Where it comes from.
    pub source: TextSource,
    /// Its lines, in session order.
    pub lines: Vec<TextLine>,
}

impl Default for ReviewText {
    fn default() -> Self {
        Self {
            source: TextSource::Final,
            lines: Vec::new(),
        }
    }
}

/// What's left of the session's corrections, for the bottom border:
/// `13 fixed · 1 to check`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Counts {
    /// Fixes in the text: each place a fix changes, once.
    pub fixed: usize,
    /// Open cards.
    pub to_check: usize,
}

/// Something shown on the timeline band.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BandItem {
    /// A mark (◆), in the mark row.
    Mark(SessionTime),
    /// A note (◇), in the mark row.
    Note(SessionTime),
    /// `·` in the band's row: no track recorded anything from the first
    /// time to the second.
    Gap(SessionTime, SessionTime),
    /// `┊` in the band's row: a change (a route change, a track lost or
    /// back, a fault starting).
    Change(SessionTime),
}

/// The timeline band of a recorded session. No levels are stored, so its
/// row shows where the session is, its gaps and changes, and the stretch
/// in view, not a waveform.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ReviewBand {
    /// How long the session is, from its start: the band's right end.
    pub length: SessionTime,
    /// The marks, notes, gaps and changes, in any order.
    pub items: Vec<BandItem>,
}

/// A note made while recording, as the wide layout's summary panel lists
/// it, verbatim.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NoteLine {
    /// When it was made.
    pub at: SessionTime,
    /// What was typed.
    pub text: String,
}

/// How an unresolved word is drawn. Both are built so one can be chosen on
/// the built screen (#147); the other is then removed.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum UnresolvedStyle {
    /// The highlight background.
    #[default]
    Highlight,
    /// An underline in the accent colour, unlike a fix's gold one.
    Underline,
}

/// What Review asks the app for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReviewAction {
    /// `u` on a fix, on the Transcript or Terms tab: put the heard words
    /// back.
    Undo(CorrectionId),
    /// `a` on a Terms row that isn't in the text: apply it.
    Accept(CorrectionId),
    /// `⏎` on a card's candidate: the card `card` is answered with the
    /// candidate `chosen` (the card's own correction, or another offered
    /// for its words).
    Choose {
        /// The card.
        card: CorrectionId,
        /// The candidate chosen.
        chosen: CorrectionId,
    },
    /// `e`, a word typed and `⏎` on a card: the card is answered with
    /// `text` in place of its words.
    Edit {
        /// The card.
        card: CorrectionId,
        /// What was typed, as typed.
        text: String,
    },
    /// `⏎` on "keep as heard": the card's words stay as heard, and none of
    /// its candidates is offered for them again.
    KeepAsHeard(CorrectionId),
    /// `space` on a card: play about 5 s around its word.
    Play(CorrectionId),
    /// `esc`: back to Home.
    Home,
    /// `q` or Ctrl+C: close nota.
    Quit,
}

/// The Review screen.
#[derive(Debug)]
pub struct Review {
    /// The title, date and length.
    header: ReviewHeader,
    /// The colours.
    theme: Theme,
    /// The text.
    text: ReviewText,
    /// The open cards.
    cards: Vec<Card>,
    /// The Terms tab's rows, in the order the app gives them.
    terms: Vec<TermRow>,
    /// Whether clean-up is still running, so the Terms count reads `…`.
    terms_running: bool,
    /// What's left, for the bottom border.
    counts: Counts,
    /// The band.
    band: ReviewBand,
    /// The notes, for the wide layout's summary panel.
    notes: Vec<NoteLine>,
    /// How unresolved words are drawn.
    unresolved: UnresolvedStyle,
    /// A problem, or a refusal (playback while recording), shown above the
    /// panel.
    notice: Option<String>,
}

impl Review {
    /// Review of the session `header` names, on the Transcript tab, with
    /// nothing in it until the app gives it the session.
    #[must_use]
    pub fn new(mut header: ReviewHeader, theme: Theme) -> Self {
        header.title.retain(is_drawn);
        Self {
            header,
            theme,
            text: ReviewText::default(),
            cards: Vec::new(),
            terms: Vec::new(),
            terms_running: false,
            counts: Counts::default(),
            band: ReviewBand::default(),
            notes: Vec::new(),
            unresolved: UnresolvedStyle::default(),
            notice: None,
        }
    }

    /// Replaces the text, keeping the reader's place where it can.
    pub fn set_text(&mut self, text: ReviewText) {
        self.text = text;
    }

    /// Replaces the open cards.
    pub fn set_cards(&mut self, cards: Vec<Card>) {
        self.cards = cards;
    }

    /// Replaces the Terms tab's rows; `running` while clean-up still runs.
    pub fn set_terms(&mut self, terms: Vec<TermRow>, running: bool) {
        self.terms = terms;
        self.terms_running = running;
    }

    /// Replaces the counts on the bottom border.
    pub const fn set_counts(&mut self, counts: Counts) {
        self.counts = counts;
    }

    /// Replaces the band.
    pub fn set_band(&mut self, band: ReviewBand) {
        self.band = band;
    }

    /// Replaces the notes the wide layout lists, in time order.
    pub fn set_notes(&mut self, notes: Vec<NoteLine>) {
        self.notes = notes;
    }

    /// Chooses how unresolved words are drawn.
    pub const fn set_unresolved_style(&mut self, style: UnresolvedStyle) {
        self.unresolved = style;
    }

    /// Shows `notice` above the panel, or clears it.
    pub fn set_notice(&mut self, notice: Option<String>) {
        self.notice = notice.map(|mut text| {
            text.retain(is_drawn);
            text
        });
    }

    /// Applies a key, and gives what it asks the app for, if anything.
    pub fn key(&mut self, key: KeyEvent) -> Option<ReviewAction> {
        if key.kind == KeyEventKind::Release {
            return None;
        }
        if key.modifiers.contains(KeyModifiers::CONTROL)
            && matches!(key.code, KeyCode::Char('c' | 'C'))
        {
            return Some(ReviewAction::Quit);
        }
        match key.code {
            KeyCode::Esc => Some(ReviewAction::Home),
            KeyCode::Char('q') => Some(ReviewAction::Quit),
            _ => None,
        }
    }

    /// Takes pasted text: into the word being typed on a card, if one is.
    pub const fn paste(&mut self, _text: &str) {}

    /// Draws the screen.
    pub fn draw(&mut self, frame: &mut Frame<'_>) {
        let area = frame.area();
        if area.width < MIN_WIDTH || area.height < MIN_HEIGHT {
            too_small(area, &self.theme, frame.buffer_mut());
            return;
        }
        frame_row(
            Rect::new(area.x, area.y, area.width, 1),
            ('╭', '╮'),
            vec![
                Span::styled("≈ nota", self.theme.accent),
                Span::styled(format!(" · {}", self.header.title), self.theme.text),
            ],
            Vec::new(),
            Keep::Right,
            self.theme.border,
            frame.buffer_mut(),
        );
    }
}
