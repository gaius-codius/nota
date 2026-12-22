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
//!
//! **Two layouts.** Below 100 columns the screen is one framed panel. From
//! 100 a summary panel sits on its left (the spec's `ReviewWide`); its key
//! points come in a later version, so for now it lists the notes.
//!
//! The parts are drawn in their own modules: the frame, band and tabs in
//! `frame`, the Transcript tab in `transcript` and its card in `card`, the
//! Terms tab in `terms`, and the wide layout's summary panel in `summary`.

mod card;
mod frame;
mod summary;
mod terms;
mod transcript;

use std::time::Duration;

use nota_core::SessionTime;
use ratatui::Frame;
use ratatui::buffer::Buffer;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use ratatui::layout::Rect;

use crate::Theme;
use crate::render::{MIN_HEIGHT, MIN_WIDTH, WIDE_MIN_WIDTH, too_small};
use crate::text::is_drawn;

/// How wide the wide layout's summary panel is at most, frame included.
const SUMMARY_WIDTH: u16 = 50;

/// The columns between the summary panel and the main one.
const PANEL_GAP: u16 = 2;

/// The fewest columns the main panel keeps in the wide layout: what the
/// house breakpoint ([`WIDE_MIN_WIDTH`]) leaves it, so its bottom border's
/// keys and counts fit beside the summary panel.
const WIDE_MAIN_MIN_WIDTH: u16 = 66;

/// The modifiers that make a character key a command rather than text: a
/// character held with either is never typed on a card, and of them only
/// Ctrl+C acts on the screen.
const CONTROL_OR_ALT: KeyModifiers = KeyModifiers::CONTROL.union(KeyModifiers::ALT);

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
    /// What choosing it writes: the term, or all of the text where that
    /// holds more than the term. Shown whole.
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
    /// What's written for them: the term offered, all of the fix's text
    /// where that holds more than the term, or the words the user typed.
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

/// The tabs that are built. Summary and Marks come in a later version, so
/// `tab` passes over them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Tab {
    /// The text, with its fixes and cards.
    Transcript,
    /// Every correction in the session.
    Terms,
}

impl Tab {
    /// The other built tab, reached with `tab`.
    const fn other(self) -> Self {
        match self {
            Self::Transcript => Self::Terms,
            Self::Terms => Self::Transcript,
        }
    }

    /// The tab's name as the wide layout's top border shows it.
    const fn name(self) -> &'static str {
        match self {
            Self::Transcript => "transcript",
            Self::Terms => "terms",
        }
    }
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
    /// A problem, or a refusal (playback while recording), shown above the
    /// panel.
    notice: Option<String>,
    /// The tab shown.
    tab: Tab,
    /// The Transcript tab's selection and place.
    reading: transcript::Reading,
    /// The card's chosen row, and the word being typed on it.
    card: card::CardState,
    /// The Terms tab's selection, filter and place.
    listing: terms::Listing,
    /// Whether the last draw asked for a larger window: nothing else was
    /// drawn, so keys that act on it are ignored.
    too_small: bool,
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
            notice: None,
            tab: Tab::Transcript,
            reading: transcript::Reading::default(),
            card: card::CardState::default(),
            listing: terms::Listing::default(),
            too_small: false,
        }
    }

    /// Replaces the text, keeping the reader's place where it can: the
    /// selection stays on its fix or word if the text still has it, else
    /// nothing is selected, and the scroll stays. A key pressed before the
    /// change was seen then can't act on whatever came into its place.
    pub fn set_text(&mut self, text: ReviewText) {
        // The app may give the same text before every draw; the wrapped
        // rows and the card's state are kept unless it changed.
        if self.text == text {
            return;
        }
        self.reading.replace(&text);
        self.text = text;
        self.sync_card();
    }

    /// Replaces the open cards.
    pub fn set_cards(&mut self, cards: Vec<Card>) {
        if self.cards != cards {
            self.cards = cards;
            self.sync_card();
        }
    }

    /// Replaces the Terms tab's rows; `running` while clean-up still runs.
    /// The selection stays on its correction if it's still listed.
    pub fn set_terms(&mut self, terms: Vec<TermRow>, running: bool) {
        self.terms_running = running;
        if self.terms != terms {
            self.terms = terms;
        }
        self.listing.sync(&self.terms);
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

    /// Shows `notice` above the panel, or clears it.
    pub fn set_notice(&mut self, notice: Option<String>) {
        self.notice = notice.map(|mut text| {
            text.retain(is_drawn);
            text
        });
    }

    /// The card drawn under the selected word, and so the one keys act
    /// on: `None` when no card is open, or the Transcript tab isn't shown.
    #[must_use]
    pub fn shown_card(&self) -> Option<CorrectionId> {
        if self.tab != Tab::Transcript {
            return None;
        }
        shown_card(&self.text, &self.reading, &self.cards).map(|card| card.id)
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
        // The screen asks for a larger window and shows nothing else, so
        // only the keys that leave work.
        if self.too_small {
            return match key.code {
                KeyCode::Esc => Some(ReviewAction::Home),
                KeyCode::Char('q') if key.modifiers.is_empty() => Some(ReviewAction::Quit),
                _ => None,
            };
        }
        if key.kind == KeyEventKind::Repeat && self.writes_on_repeat(key.code) {
            return None;
        }
        // A word being typed takes every other key, `q` and `esc` too.
        if self.card.is_typing() {
            let card = shown_card(&self.text, &self.reading, &self.cards)?;
            self.reading.reveal_card();
            return self.card.typing_key(card, key);
        }
        if key.modifiers.intersects(CONTROL_OR_ALT) {
            return None;
        }
        match key.code {
            KeyCode::Esc => Some(ReviewAction::Home),
            KeyCode::Char('q') => Some(ReviewAction::Quit),
            KeyCode::Tab | KeyCode::BackTab => {
                self.tab = self.tab.other();
                None
            }
            code => match self.tab {
                Tab::Transcript => self.transcript_key(code),
                Tab::Terms => self.terms_key(code),
            },
        }
    }

    /// Whether a held `code` would repeat an action rather than a step: a
    /// second undo, answer, accept or play the user didn't ask for. Letters
    /// being typed on a card still repeat.
    const fn writes_on_repeat(&self, code: KeyCode) -> bool {
        match code {
            KeyCode::Enter => true,
            KeyCode::Char('u' | 'a' | ' ') => !self.card.is_typing(),
            _ => false,
        }
    }

    /// A key on the Transcript tab: the card's first, if one is open, then
    /// the selection's and the scroll's.
    fn transcript_key(&mut self, code: KeyCode) -> Option<ReviewAction> {
        let card = shown_card(&self.text, &self.reading, &self.cards);
        if let Some(card) = card {
            match self.card.key(card, code) {
                card::CardKey::Asks(action) => return Some(action),
                card::CardKey::Taken => {
                    self.reading.reveal_card();
                    return None;
                }
                card::CardKey::Passed => {}
            }
        }
        let final_text = self.text.source == TextSource::Final;
        match code {
            KeyCode::Char(']') if final_text => self.reading.next(),
            KeyCode::Char('[') if final_text => self.reading.previous(),
            KeyCode::Char('u') => {
                return self
                    .reading
                    .selected_item()
                    .filter(|item| !item.open)
                    .map(|item| ReviewAction::Undo(item.id));
            }
            // With a card open, the arrows move on the card instead.
            code if card.is_none() => self.reading.scroll_key(code),
            _ => {}
        }
        self.sync_card();
        None
    }

    /// A key on the Terms tab.
    fn terms_key(&mut self, code: KeyCode) -> Option<ReviewAction> {
        match self.listing.key(&self.terms, code)? {
            terms::Listed::Asks(action) => Some(action),
            terms::Listed::GoTo { id, line } => {
                self.go_to(id, line);
                None
            }
        }
    }

    /// Opens the Transcript tab at correction `id`: selects its fix or
    /// word if the text has one, else scrolls to `line`.
    fn go_to(&mut self, id: CorrectionId, line: Option<usize>) {
        self.tab = Tab::Transcript;
        let selected = self.text.source == TextSource::Final && self.reading.select(id);
        if !selected && let Some(line) = line {
            self.reading.scroll_to_line(line);
        }
        self.sync_card();
    }

    /// Starts the card afresh when the card shown is another one, and drops
    /// the word being typed when none is shown.
    fn sync_card(&mut self) {
        self.card
            .sync(shown_card(&self.text, &self.reading, &self.cards));
    }

    /// Takes pasted text: into the word being typed on a card, if one is.
    pub fn paste(&mut self, text: &str) {
        self.card.paste(text);
    }

    /// Draws the screen: below 100 columns one panel, from 100 the summary
    /// panel beside it.
    pub fn draw(&mut self, frame: &mut Frame<'_>) {
        let area = frame.area();
        let buf = frame.buffer_mut();
        self.too_small = area.width < MIN_WIDTH || area.height < MIN_HEIGHT;
        if self.too_small {
            too_small(area, &self.theme, buf);
            return;
        }
        if area.width < WIDE_MIN_WIDTH {
            self.draw_main(area, false, buf);
            return;
        }
        // The summary panel narrows, down to 32 columns at the breakpoint,
        // before the main panel gets less than it needs.
        let summary = SUMMARY_WIDTH.min(area.width - WIDE_MAIN_MIN_WIDTH - PANEL_GAP);
        let side = summary + PANEL_GAP;
        self.draw_summary(
            Rect {
                width: summary,
                ..area
            },
            buf,
        );
        self.draw_main(
            Rect {
                x: area.x + side,
                width: area.width - side,
                ..area
            },
            true,
            buf,
        );
    }

    /// The main panel over `area`: the frame, band, tabs and notice, and
    /// the tab shown. `wide` when the summary panel is beside it.
    fn draw_main(&mut self, area: Rect, wide: bool, buf: &mut Buffer) {
        let inside = self.draw_frame(area, buf);
        self.draw_top(area, wide, buf);
        // The panel, under the band, the tabs and the notice, with a column
        // of padding each side.
        let panel = Rect::new(
            inside.x + 1,
            inside.y + 5,
            inside.width.saturating_sub(2),
            inside.height.saturating_sub(5),
        );
        // The tab first: what's in view decides the band's stretch.
        let in_view = match self.tab {
            Tab::Transcript => self.draw_transcript(panel, buf),
            Tab::Terms => {
                self.listing
                    .draw(&self.terms, self.terms_running, panel, &self.theme, buf);
                None
            }
        };
        self.draw_band(inside, in_view, buf);
        self.draw_tabs(inside, wide, buf);
        self.draw_notice(inside, buf);
        self.draw_bottom(area, buf);
    }
}

/// The card under the selected word: its piece is unresolved, the text is
/// the final pass's, and the app gave its card.
fn shown_card<'c>(
    text: &ReviewText,
    reading: &transcript::Reading,
    cards: &'c [Card],
) -> Option<&'c Card> {
    if text.source != TextSource::Final {
        return None;
    }
    let item = reading.selected_item().filter(|item| item.open)?;
    cards.iter().find(|card| card.id == item.id)
}

/// `text` on one line, with only what is drawn: each whitespace
/// character a space, and control and bidirectional characters dropped.
fn drawn(text: &str) -> String {
    text.chars()
        .map(|c| if c.is_whitespace() { ' ' } else { c })
        .filter(|&c| is_drawn(c))
        .collect()
}

/// A session time as Review shows it beside text, `H:MM:SS` with no
/// padding on the hours: `0:04:12`, `1:10:41`.
fn clock(at: SessionTime) -> String {
    let secs = at.elapsed().as_secs();
    format!("{}:{:02}:{:02}", secs / 3600, secs / 60 % 60, secs % 60)
}

/// A session time to the minute, as the notes list shows it: `0:27`.
fn clock_minutes(at: SessionTime) -> String {
    let mins = at.elapsed().as_secs() / 60;
    format!("{}:{:02}", mins / 60, mins % 60)
}

/// How long a session is, in words: `2h 42m` from an hour, `12m` from a
/// minute, else `45s`.
fn length_words(length: Duration) -> String {
    let secs = length.as_secs();
    match (secs / 3600, secs / 60 % 60) {
        (0, 0) => format!("{secs}s"),
        (0, m) => format!("{m}m"),
        (h, m) => format!("{h}h {m}m"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Times beside text have no padding on the hours, and lengths drop
    /// the units they don't need.
    #[test]
    fn times_and_lengths_read_as_the_mockups_write_them() {
        let at = |s| SessionTime::from_elapsed(Duration::from_secs(s)).unwrap();
        assert_eq!(clock(at(4 * 60 + 12)), "0:04:12");
        assert_eq!(clock(at(3600 + 10 * 60 + 41)), "1:10:41");
        assert_eq!(clock_minutes(at(27 * 60 + 59)), "0:27");
        assert_eq!(clock_minutes(at(2 * 3600 + 19 * 60)), "2:19");
        assert_eq!(length_words(Duration::from_secs(45)), "45s");
        assert_eq!(length_words(Duration::from_secs(12 * 60 + 5)), "12m");
        assert_eq!(length_words(Duration::from_mins(2 * 60 + 42)), "2h 42m");
    }

    /// A correction gives back the number it was made with.
    #[test]
    fn a_correction_id_gives_back_its_number() {
        assert_eq!(CorrectionId::new(42).get(), 42);
    }
}
