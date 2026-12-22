//! Golden and behaviour tests for the Review screen: the UI spec's
//! `ReviewM3` and `ReviewTermsM3` mockups and the wide layout, drawn
//! through `ratatui`'s `TestBackend`. The session, a woodwork lecture, is
//! invented.
//!
//! Snapshots drop styles, so the styles that carry meaning (a fix's gold
//! underline, an unresolved word's look, the band's stretch in view) are
//! checked cell by cell.

#![cfg(test)]

use std::time::Duration;

use nota_core::SessionTime;
use nota_tui::{
    BandItem, Candidate, Card, CorrectionId, Counts, Marker, NoteLine, Piece, Review, ReviewAction,
    ReviewBand, ReviewHeader, ReviewText, TermOutcome, TermRow, TextLine, TextSource, Theme,
};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::buffer::{Buffer, Cell};
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use ratatui::style::{Color, Modifier};

/// The fix of "more tease" to "mortise".
const MORTISE: CorrectionId = CorrectionId::new(11);
/// The fix of "ten on" to "tenon".
const TENON: CorrectionId = CorrectionId::new(12);
/// The fix of "champ fur" to "chamfer".
const CHAMFER: CorrectionId = CorrectionId::new(13);
/// The open card for "dove tale".
const DOVETAIL: CorrectionId = CorrectionId::new(20);
/// The card's second candidate.
const DOVE_TAIL: CorrectionId = CorrectionId::new(21);

/// The default theme's gold, which a fix is underlined in.
const GOLD: Color = Color::Rgb(0xE8, 0xB2, 0x5C);

/// `s` seconds into the session.
fn secs(s: u64) -> SessionTime {
    SessionTime::from_elapsed(Duration::from_secs(s)).unwrap()
}

/// Plain words.
fn plain(text: &str) -> Piece {
    Piece::Plain(text.into())
}

/// A fix reading `text`.
fn fix(text: &str, id: CorrectionId) -> Piece {
    Piece::Fix {
        text: text.into(),
        id,
    }
}

/// A line said from `at` to `end` seconds in.
fn line(at: u64, end: u64, marker: Option<Marker>, pieces: Vec<Piece>) -> TextLine {
    TextLine {
        at: Some(secs(at)),
        end: Some(secs(end)),
        marker,
        pieces,
    }
}

/// The lecture's final text: three fixes and an unresolved word, then
/// enough plain lines to scroll.
fn text() -> ReviewText {
    let mut lines = vec![
        line(
            252,
            330,
            Some(Marker::Mark),
            vec![
                plain("Cut the "),
                fix("mortise", MORTISE),
                plain(" first, then pare the walls square with a sharp chisel."),
            ],
        ),
        line(
            340,
            420,
            Some(Marker::Note),
            vec![
                plain("Mark the "),
                fix("tenon", TENON),
                plain(" from the same face so the shoulders line up."),
            ],
        ),
        line(
            423,
            505,
            None,
            vec![
                plain("A "),
                Piece::Open {
                    text: "dove tale".into(),
                    id: DOVETAIL,
                },
                plain(" joint holds a drawer front against the pull of the handle."),
            ],
        ),
        line(
            510,
            590,
            None,
            vec![
                plain("Finish the edge with a small "),
                fix("chamfer", CHAMFER),
                plain(" so it doesn't split."),
            ],
        ),
    ];
    for n in 0..8 {
        let at = 600 + n * 60;
        lines.push(line(
            at,
            at + 50,
            None,
            vec![plain(
                "Then glue up, clamp it, and check the diagonals before it sets.",
            )],
        ));
    }
    ReviewText {
        source: TextSource::Final,
        lines,
    }
}

/// The card for "dove tale".
fn cards() -> Vec<Card> {
    vec![Card {
        id: DOVETAIL,
        heard: "dove tale".into(),
        at: Some(secs(424)),
        candidates: vec![
            Candidate {
                id: DOVETAIL,
                term: "dovetail".into(),
                why: Some("sounds like “dove-tail” · joinery".into()),
            },
            Candidate {
                id: DOVE_TAIL,
                term: "dove-tail".into(),
                why: None,
            },
        ],
    }]
}

/// A Terms row.
fn term(
    id: i64,
    at: Option<u64>,
    (heard, term): (&str, &str),
    outcome: TermOutcome,
    why: &str,
    line: Option<usize>,
) -> TermRow {
    TermRow {
        id: CorrectionId::new(id),
        at: at.map(secs),
        heard: heard.into(),
        term: term.into(),
        outcome,
        why: why.into(),
        line,
    }
}

/// The session's corrections, in time order, with one of each outcome.
fn terms() -> Vec<TermRow> {
    vec![
        term(
            11,
            Some(253),
            ("more tease", "mortise"),
            TermOutcome::Fixed,
            "the decider said yes",
            Some(0),
        ),
        term(
            18,
            Some(300),
            ("rasp", "rasps"),
            TermOutcome::Undone,
            "you undid it",
            None,
        ),
        term(
            12,
            Some(345),
            ("ten on", "tenon"),
            TermOutcome::Fixed,
            "the decider said yes",
            Some(1),
        ),
        term(
            20,
            Some(424),
            ("dove tale", "dovetail"),
            TermOutcome::ToCheck,
            "the decider said yes, but no second signal",
            Some(2),
        ),
        term(
            13,
            Some(530),
            ("champ fur", "chamfer"),
            TermOutcome::Fixed,
            "the decider said yes",
            Some(3),
        ),
        term(
            14,
            None,
            ("spoke shave", "spokeshave"),
            TermOutcome::Accepted,
            "you accepted it",
            None,
        ),
        term(
            15,
            Some(660),
            ("bevel", "bezel"),
            TermOutcome::Rejected,
            "the decider said no",
            Some(5),
        ),
        term(
            16,
            Some(700),
            ("jig saw", "jigsaw"),
            TermOutcome::OverCap,
            "past the card cap",
            None,
        ),
        term(
            17,
            Some(720),
            ("plain", "plane"),
            TermOutcome::Superseded,
            "a later fix changed these words",
            None,
        ),
        term(
            19,
            Some(760),
            ("marking age", "marking gauge"),
            TermOutcome::KeptAsHeard,
            "you kept it as heard",
            None,
        ),
        term(
            22,
            Some(800),
            ("glue line", "glueline"),
            TermOutcome::Placing,
            "",
            None,
        ),
    ]
}

/// The session as the app gives it: text, card, terms, counts, band and
/// notes.
fn review() -> Review {
    let mut review = Review::new(
        ReviewHeader {
            title: "Woodwork workshop".into(),
            date: Some("30 Sep".into()),
            duration: Some(Duration::from_mins(30)),
        },
        Theme::default(),
    );
    review.set_text(text());
    review.set_cards(cards());
    review.set_terms(terms(), false);
    review.set_counts(Counts {
        fixed: 4,
        to_check: 1,
    });
    review.set_band(ReviewBand {
        length: secs(30 * 60),
        items: vec![
            BandItem::Mark(secs(252)),
            BandItem::Note(secs(345)),
            BandItem::Mark(secs(1_500)),
            BandItem::Change(secs(120)),
            BandItem::Gap(secs(1_200), secs(1_290)),
        ],
    });
    review.set_notes(vec![
        NoteLine {
            at: secs(345),
            text: "ask which glue gives the longest open time for a big glue-up".into(),
        },
        NoteLine {
            at: secs(1_380),
            text: "buy a marking gauge".into(),
        },
    ]);
    review
}

/// Draws `review` at `width` × `height`, and gives the buffer.
fn draw_buffer(review: &mut Review, width: u16, height: u16) -> Buffer {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    terminal.draw(|frame| review.draw(frame)).unwrap();
    terminal.backend().buffer().clone()
}

/// Draws `review` at `width` × `height`, as text.
fn draw(review: &mut Review, width: u16, height: u16) -> String {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    terminal.draw(|frame| review.draw(frame)).unwrap();
    terminal.backend().to_string()
}

/// The buffer's row `y`, as text.
fn row(buf: &Buffer, y: u16) -> String {
    (0..buf.area.width).map(|x| buf[(x, y)].symbol()).collect()
}

/// The cell where `word` first starts in `buf`.
fn cell_of<'b>(buf: &'b Buffer, word: &str) -> &'b Cell {
    let wanted: Vec<String> = word.chars().map(String::from).collect();
    for y in 0..buf.area.height {
        let symbols: Vec<&str> = (0..buf.area.width).map(|x| buf[(x, y)].symbol()).collect();
        let found = symbols
            .windows(wanted.len())
            .position(|window| window == wanted);
        if let Some(x) = found {
            return &buf[(u16::try_from(x).unwrap(), y)];
        }
    }
    panic!("{word:?} isn't drawn");
}

/// Presses `code` with no modifiers, and gives what Review asks for.
fn press(review: &mut Review, code: KeyCode) -> Option<ReviewAction> {
    review.key(KeyEvent::new(code, KeyModifiers::NONE))
}

/// Types each character of `text`.
fn type_text(review: &mut Review, text: &str) {
    for c in text.chars() {
        press(review, KeyCode::Char(c));
    }
}

/// Review with the card for "dove tale" open: the third item.
fn with_card() -> Review {
    let mut review = review();
    for _ in 0..3 {
        press(&mut review, KeyCode::Char(']'));
    }
    review
}

/// The narrow Transcript tab: fixes, an unresolved word, the gutter of
/// times and markers, and the counts in the bottom border.
#[test]
fn review_transcript() {
    insta::assert_snapshot!(draw(&mut review(), 62, 20));
}

/// From 100 columns the summary panel sits beside the transcript.
#[test]
fn review_transcript_wide() {
    insta::assert_snapshot!(draw(&mut review(), 120, 22));
}

/// At the wide layout's breakpoint the summary panel narrows, so the main
/// panel's bottom border has its keys and the whole count.
#[test]
fn review_transcript_wide_at_the_breakpoint() {
    let buf = draw_buffer(&mut review(), 100, 22);
    assert_eq!(
        row(&buf, 21),
        "╰─ esc home ───────────────────╯  ╰─ [ ] prev/next fix  u undo ───────────── 4 fixed · 1 to check ─╯"
    );
}

/// The card opens under the unresolved word's row and pushes the rest
/// down.
#[test]
fn review_card() {
    insta::assert_snapshot!(draw(&mut with_card(), 62, 20));
}

/// The card fits the narrower text column of the wide layout.
#[test]
fn review_card_wide() {
    insta::assert_snapshot!(draw(&mut with_card(), 120, 22));
}

/// Typing a word on the card shows it in the card, and the borders offer
/// only the keys that work while typing.
#[test]
fn review_card_typing() {
    let mut review = with_card();
    // `e`, then a word with a key that would otherwise quit.
    press(&mut review, KeyCode::Char('e'));
    type_text(&mut review, "dovetails q");
    insta::assert_snapshot!(draw(&mut review, 62, 20));
}

/// The Terms tab, grouped by outcome, with the selected row's reason.
#[test]
fn review_terms() {
    let mut review = review();
    // The open card's row comes first, selected.
    press(&mut review, KeyCode::Tab);
    insta::assert_snapshot!(draw(&mut review, 62, 20));
}

/// The Terms tab in the wide layout.
#[test]
fn review_terms_wide() {
    let mut review = review();
    press(&mut review, KeyCode::Tab);
    // A fixed row selected, its reason under it.
    press(&mut review, KeyCode::Down);
    insta::assert_snapshot!(draw(&mut review, 120, 22));
}

/// Filtered to the fixes, the panel says so first.
#[test]
fn review_terms_filtered() {
    let mut review = review();
    press(&mut review, KeyCode::Tab);
    // All, then to check, then fixed.
    press(&mut review, KeyCode::Char('f'));
    press(&mut review, KeyCode::Char('f'));
    insta::assert_snapshot!(draw(&mut review, 62, 20));
}

/// A session with no final pass shows its live text, read only.
#[test]
fn review_live_text() {
    let mut review = review();
    review.set_text(ReviewText {
        source: TextSource::Live,
        lines: vec![
            line(
                5,
                20,
                None,
                vec![plain("Good morning, let's start with the bench.")],
            ),
            line(
                21,
                40,
                Some(Marker::Mark),
                vec![plain("Sharpen the plane iron first.")],
            ),
        ],
    });
    insta::assert_snapshot!(draw(&mut review, 62, 20));
}

/// Below the minimum size the screen asks for a larger window.
#[test]
fn review_too_small() {
    insta::assert_snapshot!(draw(&mut review(), 59, 20));
}

/// `]` and `[` move over the fixes and unresolved words in reading order,
/// stopping at the ends, and `u` undoes the selected fix only.
#[test]
fn brackets_move_in_reading_order_and_u_undoes_a_fix() {
    let mut review = review();
    draw(&mut review, 62, 20);
    // Nothing is selected at first, so `u` has nothing to undo.
    let mut seen = vec![press(&mut review, KeyCode::Char('u'))];
    for key in [']', ']', ']', ']', ']', '[', '['] {
        press(&mut review, KeyCode::Char(key));
        seen.push(press(&mut review, KeyCode::Char('u')));
    }
    assert_eq!(
        seen,
        [
            None,
            Some(ReviewAction::Undo(MORTISE)),
            Some(ReviewAction::Undo(TENON)),
            // The unresolved word: not a fix.
            None,
            Some(ReviewAction::Undo(CHAMFER)),
            // Stopped at the last.
            Some(ReviewAction::Undo(CHAMFER)),
            None,
            Some(ReviewAction::Undo(TENON)),
        ]
    );
}

/// On the card, `⏎` chooses the row the arrows are on, the last row keeps
/// the words as heard, and `space` plays the moment.
#[test]
fn the_card_s_keys_answer_it() {
    let mut review = with_card();
    let enter = |review: &mut Review| press(review, KeyCode::Enter);
    let first = enter(&mut review);
    press(&mut review, KeyCode::Down);
    let second = enter(&mut review);
    // Past the last row it stays on "keep as heard".
    for _ in 0..3 {
        press(&mut review, KeyCode::Char('j'));
    }
    let keep = enter(&mut review);
    press(&mut review, KeyCode::Up);
    let back = enter(&mut review);
    let play = press(&mut review, KeyCode::Char(' '));
    assert_eq!(
        [first, second, keep, back, play],
        [
            Some(ReviewAction::Choose {
                card: DOVETAIL,
                chosen: DOVETAIL
            }),
            Some(ReviewAction::Choose {
                card: DOVETAIL,
                chosen: DOVE_TAIL
            }),
            Some(ReviewAction::KeepAsHeard(DOVETAIL)),
            Some(ReviewAction::Choose {
                card: DOVETAIL,
                chosen: DOVE_TAIL
            }),
            Some(ReviewAction::Play(DOVETAIL)),
        ]
    );
}

/// `e` and a word typed answer the card with the word; a blank word
/// answers nothing.
#[test]
fn a_typed_word_answers_the_card() {
    let mut review = with_card();
    press(&mut review, KeyCode::Char('e'));
    // Blank: nothing to save yet.
    type_text(&mut review, " ");
    assert_eq!(press(&mut review, KeyCode::Enter), None);
    press(&mut review, KeyCode::Backspace);
    type_text(&mut review, "dovetails");
    review.paste("\njoint");
    assert_eq!(
        press(&mut review, KeyCode::Enter),
        Some(ReviewAction::Edit {
            card: DOVETAIL,
            text: "dovetails joint".into()
        })
    );
}

/// While a word is typed, `q`, `u`, `[`, `]`, `tab` and `space` are the
/// word's, not the screen's; `esc` stops typing; Ctrl+C still quits.
#[test]
fn typing_takes_the_screen_s_keys() {
    let mut review = with_card();
    press(&mut review, KeyCode::Char('e'));
    let mut asked = Vec::new();
    for code in [
        KeyCode::Char('q'),
        KeyCode::Char('u'),
        KeyCode::Char('['),
        KeyCode::Char(']'),
        KeyCode::Tab,
        KeyCode::Char(' '),
        KeyCode::Char('x'),
    ] {
        asked.push(press(&mut review, code));
    }
    assert_eq!(asked, vec![None; 7]);
    assert_eq!(
        press(&mut review, KeyCode::Enter),
        Some(ReviewAction::Edit {
            card: DOVETAIL,
            text: "qu[] x".into()
        })
    );
    // Out of typing, the card's own keys and the screen's work again.
    assert_eq!(press(&mut review, KeyCode::Esc), None);
    assert_eq!(
        press(&mut review, KeyCode::Char(' ')),
        Some(ReviewAction::Play(DOVETAIL))
    );
    press(&mut review, KeyCode::Char('e'));
    assert_eq!(
        review.key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL)),
        Some(ReviewAction::Quit)
    );
}

/// The app gives the same session before every draw; that keeps the
/// card's chosen row and the word being typed.
#[test]
fn the_same_session_again_keeps_the_card_s_place() {
    let mut review = with_card();
    press(&mut review, KeyCode::Down);
    // A refresh with nothing new, then a draw, as the run loop does.
    review.set_text(text());
    review.set_cards(cards());
    review.set_terms(terms(), false);
    draw(&mut review, 62, 20);
    assert_eq!(
        press(&mut review, KeyCode::Enter),
        Some(ReviewAction::Choose {
            card: DOVETAIL,
            chosen: DOVE_TAIL
        })
    );
}

/// `tab` moves between Transcript and Terms, passing over the tabs that
/// come later, as the bottom border shows.
#[test]
fn tab_passes_over_the_later_tabs() {
    let mut review = review();
    let mut bottoms = Vec::new();
    for _ in 0..2 {
        press(&mut review, KeyCode::Tab);
        bottoms.push(row(&draw_buffer(&mut review, 62, 20), 19));
    }
    assert_eq!(
        bottoms,
        [
            "╰─ ⏎ go to  a accept  u undo  f filter ───────── 1 to check ─╯",
            "╰─ [ ] prev/next fix  u undo ───────── 4 fixed · 1 to check ─╯",
        ]
    );
}

/// `esc` goes Home and `q` quits; a key's release does nothing.
#[test]
fn esc_goes_home_and_q_quits() {
    let mut review = review();
    let mut release = KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE);
    release.kind = KeyEventKind::Release;
    assert_eq!(review.key(release), None);
    assert_eq!(press(&mut review, KeyCode::Esc), Some(ReviewAction::Home));
    assert_eq!(
        press(&mut review, KeyCode::Char('q')),
        Some(ReviewAction::Quit)
    );
}

/// On Terms, `a` accepts what isn't in the text (a card with its own
/// term) and `u` undoes a fix, each row as its outcome allows.
#[test]
fn terms_accept_and_undo_follow_the_outcome() {
    let mut review = review();
    press(&mut review, KeyCode::Tab);
    let mut seen = Vec::new();
    for _ in 0..terms().len() {
        seen.push((
            press(&mut review, KeyCode::Char('a')),
            press(&mut review, KeyCode::Char('u')),
        ));
        press(&mut review, KeyCode::Down);
    }
    let id = CorrectionId::new;
    assert_eq!(
        seen,
        [
            // To check.
            (
                Some(ReviewAction::Choose {
                    card: DOVETAIL,
                    chosen: DOVETAIL
                }),
                None
            ),
            // Fixed: mortise, tenon, chamfer, then the accepted one.
            (None, Some(ReviewAction::Undo(MORTISE))),
            (None, Some(ReviewAction::Undo(TENON))),
            (None, Some(ReviewAction::Undo(CHAMFER))),
            (None, Some(ReviewAction::Undo(id(14)))),
            // Not fixed: undone, rejected, over the cap, superseded, kept
            // as heard, then placing.
            (Some(ReviewAction::Accept(id(18))), None),
            (Some(ReviewAction::Accept(id(15))), None),
            (Some(ReviewAction::Accept(id(16))), None),
            (Some(ReviewAction::Accept(id(17))), None),
            (Some(ReviewAction::Accept(id(19))), None),
            (None, None),
        ]
    );
}

/// `⏎` on a Terms row goes to its word on the Transcript tab and selects
/// it, so `u` there undoes it.
#[test]
fn enter_on_terms_selects_the_word() {
    let mut review = review();
    press(&mut review, KeyCode::Tab);
    // Down to the third fix, chamfer.
    for _ in 0..3 {
        press(&mut review, KeyCode::Down);
    }
    assert_eq!(press(&mut review, KeyCode::Enter), None);
    assert_eq!(
        press(&mut review, KeyCode::Char('u')),
        Some(ReviewAction::Undo(CHAMFER))
    );
}

/// `⏎` on a row whose word isn't in the text scrolls to its line instead.
#[test]
fn enter_on_terms_scrolls_to_a_line() {
    let mut review = review();
    press(&mut review, KeyCode::Tab);
    // The rejected row, on line 5: to check, four fixed, undone, rejected.
    for _ in 0..6 {
        press(&mut review, KeyCode::Down);
    }
    press(&mut review, KeyCode::Enter);
    let buf = draw_buffer(&mut review, 62, 20);
    // The panel's first row is line 5's, said at 0:11:00.
    let first: String = row(&buf, 6).chars().take(11).collect();
    assert_eq!(first, "│ 0:11:00  ");
}

/// `f` filters the rows: the keys then work on what's listed.
#[test]
fn the_filter_limits_the_rows() {
    let mut review = review();
    press(&mut review, KeyCode::Tab);
    // To check only: the one row, which down can't move past.
    press(&mut review, KeyCode::Char('f'));
    press(&mut review, KeyCode::Down);
    assert_eq!(
        press(&mut review, KeyCode::Char('a')),
        Some(ReviewAction::Choose {
            card: DOVETAIL,
            chosen: DOVETAIL
        })
    );
    // Fixed only: the first is mortise.
    press(&mut review, KeyCode::Char('f'));
    assert_eq!(
        press(&mut review, KeyCode::Char('u')),
        Some(ReviewAction::Undo(MORTISE))
    );
}

/// After new text, the selection stays on its correction even where it
/// moved.
#[test]
fn the_selection_follows_its_correction_across_new_text() {
    let mut review = review();
    press(&mut review, KeyCode::Char(']'));
    press(&mut review, KeyCode::Char(']'));
    // A new fix before tenon moves it from the second place to the third.
    let mut moved = text();
    moved.lines[0]
        .pieces
        .push(fix(" again", CorrectionId::new(30)));
    review.set_text(moved);
    assert_eq!(
        press(&mut review, KeyCode::Char('u')),
        Some(ReviewAction::Undo(TENON))
    );
}

/// A fix undone selects nothing: a `u` pressed again before the new text
/// was seen doesn't undo the fix that came into its place.
#[test]
fn an_undone_fix_leaves_nothing_selected() {
    let mut review = review();
    press(&mut review, KeyCode::Char(']'));
    assert_eq!(
        press(&mut review, KeyCode::Char('u')),
        Some(ReviewAction::Undo(MORTISE))
    );
    // Mortise reads as heard, and a new fix takes the first place.
    let mut undone = text();
    undone.lines[0].pieces = vec![
        plain("Cut the more tease "),
        fix("first", CorrectionId::new(30)),
        plain(", then pare the walls square with a sharp chisel."),
    ];
    review.set_text(undone);
    assert_eq!(press(&mut review, KeyCode::Char('u')), None);
}

/// A card answered with its own term selects nothing, though its fix
/// names the same correction: a `u` typed ahead doesn't undo the answer.
#[test]
fn an_answered_card_leaves_nothing_selected() {
    let mut review = with_card();
    let mut answered = text();
    answered.lines[2].pieces[1] = fix("dovetail", DOVETAIL);
    review.set_text(answered);
    review.set_cards(Vec::new());
    assert_eq!(
        (review.shown_card(), press(&mut review, KeyCode::Char('u'))),
        (None, None)
    );
}

/// A held key's repeats don't act again: not `⏎` or `space` on a card,
/// `⏎`, `a` or `u` on Terms, or `u` on a fix. Letters typed on a card
/// still repeat.
#[test]
fn a_held_key_acts_once() {
    let repeat = |code: KeyCode| {
        let mut key = KeyEvent::new(code, KeyModifiers::NONE);
        key.kind = KeyEventKind::Repeat;
        key
    };
    let mut on_card = with_card();
    let mut on_fix = review();
    press(&mut on_fix, KeyCode::Char(']'));
    let mut on_terms = review();
    press(&mut on_terms, KeyCode::Tab);
    let asked = [
        on_card.key(repeat(KeyCode::Enter)),
        on_card.key(repeat(KeyCode::Char(' '))),
        on_fix.key(repeat(KeyCode::Char('u'))),
        on_terms.key(repeat(KeyCode::Char('a'))),
        on_terms.key(repeat(KeyCode::Char('u'))),
        on_terms.key(repeat(KeyCode::Enter)),
    ];
    assert_eq!(asked, [None, None, None, None, None, None]);
    // `⏎` on Terms would have opened the Transcript tab at the card.
    assert_eq!(on_terms.shown_card(), None);
    // Typing: a held letter repeats; a held `⏎` doesn't save.
    press(&mut on_card, KeyCode::Char('e'));
    for code in [KeyCode::Char('a'), KeyCode::Char('a')] {
        on_card.key(repeat(code));
    }
    assert_eq!(on_card.key(repeat(KeyCode::Enter)), None);
    assert_eq!(
        press(&mut on_card, KeyCode::Enter),
        Some(ReviewAction::Edit {
            card: DOVETAIL,
            text: "aa".into()
        })
    );
}

/// The card shown is the open one under the selection, and none once the
/// Terms tab hides it.
#[test]
fn the_shown_card_is_the_one_drawn() {
    let mut review = with_card();
    let open = review.shown_card();
    press(&mut review, KeyCode::Tab);
    assert_eq!([open, review.shown_card()], [Some(DOVETAIL), None]);
}

/// While the screen only asks for a larger window, keys that act on what
/// it would show are ignored; `esc`, `q` and Ctrl+C still leave.
#[test]
fn a_screen_too_small_takes_only_the_keys_that_leave() {
    let mut review = with_card();
    draw(&mut review, 59, 20);
    let ignored: Vec<Option<ReviewAction>> = [
        KeyCode::Enter,
        KeyCode::Char(' '),
        KeyCode::Char('e'),
        KeyCode::Char('['),
        KeyCode::Tab,
    ]
    .into_iter()
    .map(|code| press(&mut review, code))
    .collect();
    assert_eq!(ignored, vec![None; 5]);
    let ctrl_c = KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL);
    assert_eq!(
        [
            press(&mut review, KeyCode::Esc),
            press(&mut review, KeyCode::Char('q')),
            review.key(ctrl_c),
        ],
        [
            Some(ReviewAction::Home),
            Some(ReviewAction::Quit),
            Some(ReviewAction::Quit)
        ]
    );
    // Drawn large enough again, the card's keys work.
    draw(&mut review, 62, 20);
    assert_eq!(
        press(&mut review, KeyCode::Char(' ')),
        Some(ReviewAction::Play(DOVETAIL))
    );
}

/// After new rows, the Terms selection stays on its correction.
#[test]
fn the_terms_selection_follows_its_correction() {
    let mut review = review();
    press(&mut review, KeyCode::Tab);
    press(&mut review, KeyCode::Down);
    press(&mut review, KeyCode::Down);
    // A new fixed row ahead of the selected one, tenon.
    let mut rows = terms();
    rows.insert(
        0,
        term(
            10,
            Some(60),
            ("saw horse", "sawhorse"),
            TermOutcome::Fixed,
            "the decider said yes",
            None,
        ),
    );
    review.set_terms(rows, false);
    assert_eq!(
        press(&mut review, KeyCode::Char('u')),
        Some(ReviewAction::Undo(TENON))
    );
}

/// A fix is underlined in gold.
#[test]
fn a_fix_is_underlined_in_gold() {
    let buf = draw_buffer(&mut review(), 62, 20);
    let cell = cell_of(&buf, "mortise");
    assert_eq!(
        (cell.modifier, cell.underline_color),
        (Modifier::UNDERLINED, GOLD)
    );
}

/// An unresolved word, with colour and without, looks unlike a fix and
/// unlike plain words: underlined in the accent colour and bold.
#[test]
fn an_unresolved_word_never_looks_like_a_fix_or_plain_words() {
    let look = |cell: &Cell| (cell.fg, cell.bg, cell.underline_color, cell.modifier);
    for theme in [Theme::default(), Theme::no_color()] {
        let mut review = Review::new(ReviewHeader::default(), theme);
        review.set_text(text());
        let buf = draw_buffer(&mut review, 62, 20);
        let open = cell_of(&buf, "dove");
        assert!(
            open.modifier
                .contains(Modifier::UNDERLINED | Modifier::BOLD),
            "{theme:?}: {open:?}"
        );
        let (open, fixed, plain) = (
            look(open),
            look(cell_of(&buf, "mortise")),
            look(cell_of(&buf, "Cut")),
        );
        assert!(
            open != fixed && open != plain,
            "{theme:?}: open {open:?}, fix {fixed:?}, plain {plain:?}"
        );
    }
}

/// The band shows the stretch of the session in view on the Transcript
/// tab as taller blocks, and none on Terms.
#[test]
fn the_band_shows_the_stretch_in_view() {
    let mut review = review();
    let band = |review: &mut Review| row(&draw_buffer(review, 62, 20), 2);
    let transcript = band(&mut review);
    press(&mut review, KeyCode::Tab);
    let terms = band(&mut review);
    // Lines from 0:04:12 to about 0:16 of 30 minutes are in view.
    assert_eq!(
        [transcript, terms],
        [
            "│ ▁▁▁┊▁▁▁▁▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▁▁▁▁▁▁▁▁▁▁▁▁▁····▁▁▁▁▁▁▁▁▁▁▁▁▁▁▁▁ │".to_owned(),
            "│ ▁▁▁┊▁▁▁▁▁▁▁▁▁▁▁▁▁▁▁▁▁▁▁▁▁▁▁▁▁▁▁▁▁▁▁▁▁▁····▁▁▁▁▁▁▁▁▁▁▁▁▁▁▁▁ │".to_owned(),
        ]
    );
}

/// No state draws outside the screen or panics, at any size from the
/// minimum up.
#[test]
fn every_state_draws_at_every_size() {
    let states: [fn() -> Review; 8] = [
        review,
        || Review::new(ReviewHeader::default(), Theme::default()),
        || {
            let mut review = review();
            press(&mut review, KeyCode::Tab);
            review
        },
        with_card,
        || {
            let mut review = with_card();
            press(&mut review, KeyCode::Char('e'));
            type_text(&mut review, &"long ".repeat(30));
            review
        },
        || {
            let mut review = with_long_card();
            press(&mut review, KeyCode::Char('e'));
            review
        },
        with_long_row,
        || {
            let mut review = review();
            press(&mut review, KeyCode::Tab);
            press(&mut review, KeyCode::Char('f'));
            review
        },
    ];
    for state in states {
        for width in 60..=130 {
            for height in 20..=24 {
                draw(&mut state(), width, height);
            }
        }
    }
}

/// A text of 52 one-row lines, `Line 00` to `Line 51`: `first` ends line
/// 0 and `last` ends line 41, both out of each other's view at 80 × 24,
/// where the panel shows 17 rows (6 to 22).
fn long_text(mut first: Option<Piece>, mut last: Option<Piece>) -> ReviewText {
    let lines = (0..52u64)
        .map(|n| {
            let mut pieces = vec![plain(&format!("Line {n:02} "))];
            pieces.extend(match n {
                0 => first.take(),
                41 => last.take(),
                _ => None,
            });
            line(n * 10, n * 10 + 5, None, pieces)
        })
        .collect();
    ReviewText {
        source: TextSource::Final,
        lines,
    }
}

/// An unresolved "dove tale", the card's words.
fn open_word() -> Piece {
    Piece::Open {
        text: "dove tale".into(),
        id: DOVETAIL,
    }
}

/// Review of `text`, with the card for "dove tale".
fn reading(text: ReviewText) -> Review {
    let mut review = review();
    review.set_text(text);
    review.set_cards(cards());
    review
}

/// The panel's top row at 80 × 24, after drawing.
fn top_row(review: &mut Review) -> String {
    row(&draw_buffer(review, 80, 24), 6)
}

/// A key pressed with `modifiers`.
fn press_with(review: &mut Review, code: KeyCode, modifiers: KeyModifiers) -> Option<ReviewAction> {
    review.key(KeyEvent::new(code, modifiers))
}

/// The arrows, `j` and `k`, the page keys and Home scroll the text when no
/// card is open.
#[test]
fn the_scroll_keys_move_the_text() {
    let mut review = reading(long_text(None, None));
    let mut tops = vec![top_row(&mut review)];
    for code in [
        KeyCode::Down,
        KeyCode::Char('j'),
        KeyCode::Up,
        KeyCode::Char('k'),
        KeyCode::PageDown,
        KeyCode::PageUp,
        KeyCode::Down,
        KeyCode::Down,
        KeyCode::Home,
    ] {
        press(&mut review, code);
        let top = top_row(&mut review);
        tops.push(top[top.find("Line").unwrap()..][..7].to_owned());
    }
    tops[0] = tops[0][tops[0].find("Line").unwrap()..][..7].to_owned();
    assert_eq!(
        tops,
        [
            "Line 00", "Line 01", "Line 02", "Line 01", "Line 00", "Line 17", "Line 00", "Line 01",
            "Line 02", "Line 00"
        ]
    );
}

/// With a card open, a page key leaves the text where it is: the card
/// would scroll away from its word.
#[test]
fn a_page_key_doesn_t_scroll_away_from_an_open_card() {
    let mut review = with_card();
    let before = draw(&mut review, 62, 20);
    press(&mut review, KeyCode::PageDown);
    assert_eq!(draw(&mut review, 62, 20), before);
    assert_eq!(review.shown_card(), Some(DOVETAIL));
}

/// With nothing selected, `[` selects the last fix up to the bottom of the
/// view, not one below it.
#[test]
fn bracket_back_with_nothing_selected_stays_in_view() {
    let mut review = reading(long_text(
        Some(fix("mortise", MORTISE)),
        Some(fix("chamfer", CHAMFER)),
    ));
    draw(&mut review, 80, 24);
    press(&mut review, KeyCode::Char('['));
    assert_eq!(
        press(&mut review, KeyCode::Char('u')),
        Some(ReviewAction::Undo(MORTISE))
    );
}

/// `]` to a fix below the view scrolls as little as it can: the fix's row
/// becomes the panel's last.
#[test]
fn a_fix_selected_below_the_view_comes_up_to_its_bottom() {
    let mut review = reading(long_text(
        Some(fix("mortise", MORTISE)),
        Some(fix("chamfer", CHAMFER)),
    ));
    draw(&mut review, 80, 24);
    press(&mut review, KeyCode::Char(']'));
    press(&mut review, KeyCode::Char(']'));
    let buf = draw_buffer(&mut review, 80, 24);
    assert!(
        row(&buf, 22).contains("Line 41 chamfer"),
        "{}",
        row(&buf, 22)
    );
    assert!(row(&buf, 21).contains("Line 40"), "{}", row(&buf, 21));
}

/// A card opened under a word below the view comes into view whole: its
/// bottom border is the panel's last row.
#[test]
fn a_card_below_the_view_comes_up_whole() {
    let mut review = reading(long_text(None, Some(open_word())));
    draw(&mut review, 80, 24);
    press(&mut review, KeyCode::Char(']'));
    let buf = draw_buffer(&mut review, 80, 24);
    assert_eq!(review.shown_card(), Some(DOVETAIL));
    assert!(row(&buf, 22).contains("space play 5s"), "{}", row(&buf, 22));
    assert!(
        (6..22).any(|y| row(&buf, y).contains("Line 41 dove tale")),
        "the word is in view"
    );
}

/// `[` back to a word above the view shows its first row at the top, its
/// card under it: for a word on one row, and for one wrapped over two.
#[test]
fn a_card_above_the_view_comes_down_from_its_word() {
    let wrapped = vec![plain(&"saw ".repeat(15)), open_word()];
    for (first, top) in [
        (vec![plain("Line 00 "), open_word()], "Line 00 dove tale"),
        (wrapped, "saw saw"),
    ] {
        let mut text = long_text(None, Some(fix("chamfer", CHAMFER)));
        text.lines[0].pieces = first;
        let mut review = reading(text);
        press(&mut review, KeyCode::Char(']'));
        press(&mut review, KeyCode::Char(']'));
        draw(&mut review, 80, 24);
        press(&mut review, KeyCode::Char('['));
        let buf = draw_buffer(&mut review, 80, 24);
        assert_eq!(review.shown_card(), Some(DOVETAIL));
        assert!(row(&buf, 6).contains(top), "{}", row(&buf, 6));
    }
}

/// With the card open and room for everything, every line is drawn, the
/// card's rows as well as the text's.
#[test]
fn an_open_card_pushes_no_line_out_of_a_tall_panel() {
    let mut review = with_card();
    let screen = draw(&mut review, 80, 60);
    assert_eq!(screen.matches("Then glue up").count(), 8, "{screen}");
    assert!(screen.contains("space play 5s"));
}

/// Moving off a card and back starts it on its first row again.
#[test]
fn a_card_left_and_come_back_to_starts_on_its_first_row() {
    let mut review = with_card();
    press(&mut review, KeyCode::Char('j'));
    press(&mut review, KeyCode::Char(']'));
    press(&mut review, KeyCode::Char('['));
    assert_eq!(
        press(&mut review, KeyCode::Enter),
        Some(ReviewAction::Choose {
            card: DOVETAIL,
            chosen: DOVETAIL
        })
    );
}

/// A live text has no selection, even if it came with a fix in it: `[`
/// and `]` select nothing, so `u` undoes nothing.
#[test]
fn a_live_text_selects_nothing_even_with_a_fix() {
    let mut review = review();
    review.set_text(ReviewText {
        source: TextSource::Live,
        ..text()
    });
    let mut asked = Vec::new();
    for key in [']', '['] {
        press(&mut review, KeyCode::Char(key));
        asked.push(press(&mut review, KeyCode::Char('u')));
    }
    assert_eq!(asked, [None, None]);
}

/// Only Ctrl+C quits of the `c` keys; Alt or Ctrl with another character
/// does nothing, on the text or while a word is typed.
#[test]
fn ctrl_and_alt_keys_do_nothing_but_ctrl_c() {
    let mut review = review();
    press(&mut review, KeyCode::Char(']'));
    assert_eq!(
        [
            press(&mut review, KeyCode::Char('c')),
            press_with(&mut review, KeyCode::Char('u'), KeyModifiers::ALT),
            press_with(&mut review, KeyCode::Char('u'), KeyModifiers::CONTROL),
            press_with(&mut review, KeyCode::Char('c'), KeyModifiers::CONTROL),
        ],
        [None, None, None, Some(ReviewAction::Quit)]
    );
    let mut typing = with_card();
    press(&mut typing, KeyCode::Char('e'));
    type_text(&mut typing, "ab");
    press_with(&mut typing, KeyCode::Char('x'), KeyModifiers::ALT);
    press_with(&mut typing, KeyCode::Char('w'), KeyModifiers::CONTROL);
    assert_eq!(
        press(&mut typing, KeyCode::Enter),
        Some(ReviewAction::Edit {
            card: DOVETAIL,
            text: "ab".into()
        })
    );
}

/// On a screen too small, only a bare `q` quits: Alt+Q does nothing.
#[test]
fn a_screen_too_small_quits_on_a_bare_q_only() {
    let mut review = review();
    let screen = draw(&mut review, 59, 20);
    assert!(screen.contains("nota needs"), "{screen}");
    assert_eq!(
        [
            press_with(&mut review, KeyCode::Char('q'), KeyModifiers::ALT),
            press(&mut review, KeyCode::Char('q')),
        ],
        [None, Some(ReviewAction::Quit)]
    );
}

/// The smallest screen, 60 × 20, draws Review, not the ask for a larger
/// window.
#[test]
fn the_smallest_screen_draws_review() {
    let screen = draw(&mut review(), 60, 20);
    assert!(screen.contains("Woodwork workshop"), "{screen}");
}

/// A notice is drawn on the row above the panel, two columns in.
#[test]
fn a_notice_is_drawn_above_the_panel() {
    let mut review = review();
    review.set_notice(Some("playback waits for the recording".into()));
    let buf = draw_buffer(&mut review, 80, 24);
    assert!(
        row(&buf, 5).starts_with("│  ! playback waits for the recording"),
        "{}",
        row(&buf, 5)
    );
    review.set_notice(None);
    let buf = draw_buffer(&mut review, 80, 24);
    assert!(!row(&buf, 5).contains('!'), "{}", row(&buf, 5));
}

/// The tab shown is bold in the accent colour; the other isn't.
#[test]
fn the_tab_shown_is_bold() {
    let mut review = review();
    let bold = |buf: &Buffer, word: &str| cell_of(buf, word).modifier.contains(Modifier::BOLD);
    let buf = draw_buffer(&mut review, 80, 24);
    let transcript = (bold(&buf, "Transcript"), bold(&buf, "Terms 11"));
    press(&mut review, KeyCode::Tab);
    let buf = draw_buffer(&mut review, 80, 24);
    let terms = (bold(&buf, "Transcript"), bold(&buf, "Terms 11"));
    assert_eq!([transcript, terms], [(true, false), (false, true)]);
}

/// The words to check are gold in the bottom border while there are any.
#[test]
fn words_to_check_are_gold_only_while_there_are_any() {
    let mut review = review();
    let mut colours = Vec::new();
    for to_check in [1, 0] {
        review.set_counts(Counts { fixed: 4, to_check });
        let buf = draw_buffer(&mut review, 80, 24);
        colours.push(cell_of(&buf, &format!("{to_check} to check")).fg == GOLD);
    }
    assert_eq!(colours, [true, false]);
}

/// A long word typed on the card shows its end, with the cursor after it
/// inside the card's border.
#[test]
fn a_long_typed_word_shows_its_end_and_the_cursor() {
    let mut review = with_card();
    press(&mut review, KeyCode::Char('e'));
    let word = "0123456789".repeat(6);
    type_text(&mut review, &word);
    let screen = draw(&mut review, 80, 24);
    assert!(
        screen.contains(&format!("type the word: {}▏│", &word[word.len() - 46..])),
        "{screen}"
    );
}

/// In the wide layout, a note that just fits its first row beside its
/// time stays on that row.
#[test]
fn a_note_that_fits_beside_its_time_stays_on_one_row() {
    let mut review = review();
    review.set_notes(vec![NoteLine {
        at: secs(300),
        text: "sharpen the chisel".into(),
    }]);
    let screen = draw(&mut review, 100, 24);
    assert!(screen.contains("◇ sharpen the chisel  0:05"), "{screen}");
}

/// A window made wider wraps the text again to its new width.
#[test]
fn the_text_wraps_again_when_the_window_widens() {
    let mut review = review();
    let sentence = "Cut the mortise first, then pare the walls square with a sharp chisel.";
    let narrow = draw(&mut review, 62, 20);
    let wide = draw(&mut review, 99, 20);
    assert!(!narrow.contains(sentence), "{narrow}");
    assert!(wide.contains(sentence), "{wide}");
}

/// The words "`word` 1" to "`word` `n`", as a text a fix writes.
fn numbered(word: &str, n: usize) -> String {
    let words: Vec<String> = (1..=n).map(|n| format!("{word}{n}")).collect();
    words.join(" ")
}

/// Review with the card open, where both candidates write as much as a fix
/// can (200 bytes).
fn with_long_card() -> Review {
    let mut cards = cards();
    cards[0].candidates[0].term = numbered("glue", 29);
    cards[0].candidates[1].term = numbered("clamp", 26);
    let mut review = with_card();
    review.set_cards(cards);
    review
}

/// Review on the Terms tab, its selected card writing as much as a fix can.
fn with_long_row() -> Review {
    let mut rows = terms();
    for row in &mut rows {
        if row.outcome == TermOutcome::ToCheck {
            row.term = numbered("glue", 29);
        }
    }
    let mut review = review();
    review.set_terms(rows, false);
    press(&mut review, KeyCode::Tab);
    review
}

/// The words starting with `word` on the screen, in reading order.
fn words_drawn(buf: &Buffer, word: &str) -> String {
    let words: Vec<String> = (0..buf.area.height)
        .flat_map(|y| {
            let words = row(buf, y);
            let words = words.split_whitespace().filter(|w| w.starts_with(word));
            words.map(str::to_owned).collect::<Vec<_>>()
        })
        .collect();
    words.join(" ")
}

/// A card whose text holds words beside its term, too long for one row.
#[test]
fn review_card_long_text() {
    let text = "dovetail and a second one cut at the other end of the board";
    let mut cards = cards();
    cards[0].candidates[0].term = text.into();
    let mut review = with_card();
    review.set_cards(cards);
    insta::assert_snapshot!(draw(&mut review, 62, 20));
}

/// The selected row on Terms, too long for the list, has all its text under
/// it.
#[test]
fn review_terms_long_text() {
    let text = "dovetail and a second one cut at the other end of the board";
    let mut rows = terms();
    for row in &mut rows {
        if row.outcome == TermOutcome::ToCheck {
            row.term = text.into();
        }
    }
    let mut review = review();
    review.set_terms(rows, false);
    press(&mut review, KeyCode::Tab);
    insta::assert_snapshot!(draw(&mut review, 62, 20));
}

/// On the smallest screen, the card shows every word of the candidate
/// chosen, however long it and the other are, and the row of "keep as heard"
/// and of a word being typed once the user is on them.
#[test]
fn a_tall_card_shows_the_row_the_user_is_on() {
    let mut review = with_long_card();
    let shown = |review: &mut Review, word: &str| words_drawn(&draw_buffer(review, 60, 20), word);
    assert_eq!(shown(&mut review, "glue"), numbered("glue", 29));
    press(&mut review, KeyCode::Down);
    assert_eq!(shown(&mut review, "clamp"), numbered("clamp", 26));
    press(&mut review, KeyCode::Down);
    assert_eq!(shown(&mut review, "keep"), "keep");
    // Back up, then typing: its row is the card's last.
    press(&mut review, KeyCode::Up);
    press(&mut review, KeyCode::Up);
    assert_eq!(shown(&mut review, "glue"), numbered("glue", 29));
    press(&mut review, KeyCode::Char('e'));
    type_text(&mut review, "tenon");
    assert_eq!(shown(&mut review, "tenon"), "tenon▏");
}

/// On the smallest screen, the selected row on Terms has all it writes under
/// it, though the row itself cuts it.
#[test]
fn a_cut_terms_row_shows_all_it_writes_under_it() {
    let buf = draw_buffer(&mut with_long_row(), 60, 20);
    let under: Vec<String> = (8..20)
        .map(|y| row(&buf, y))
        .take_while(|line| !line.contains("why:"))
        .collect();
    let words: Vec<&str> = under
        .iter()
        .flat_map(|line| line.split_whitespace())
        .filter(|word| word.starts_with("glue"))
        .collect();
    assert_eq!(words.join(" "), numbered("glue", 29));
}

/// With typing given up on a tall card, the candidate chosen before it comes
/// back into view, as `⏎` answers with it again.
#[test]
fn giving_up_typing_shows_the_chosen_candidate_again() {
    let mut review = with_long_card();
    press(&mut review, KeyCode::Char('e'));
    let buf = draw_buffer(&mut review, 60, 20);
    assert_ne!(words_drawn(&buf, "glue"), numbered("glue", 29));
    press(&mut review, KeyCode::Esc);
    let buf = draw_buffer(&mut review, 60, 20);
    assert_eq!(words_drawn(&buf, "glue"), numbered("glue", 29));
}

/// A window made smaller, in either direction, keeps the row the user is on
/// in view.
#[test]
fn a_smaller_window_keeps_the_card_s_row_in_view() {
    for (width, height) in [(60, 44), (90, 20)] {
        let mut review = with_long_card();
        press(&mut review, KeyCode::Down);
        press(&mut review, KeyCode::Down);
        draw(&mut review, width, height);
        let buf = draw_buffer(&mut review, 60, 20);
        assert_eq!(words_drawn(&buf, "keep"), "keep", "from {width}x{height}");
    }
}

/// A Terms row has its text under it only once the row is too narrow for it:
/// at 62 columns, "dove tale → " and 24 columns fill the row exactly.
#[test]
fn a_terms_row_that_just_fits_has_nothing_under_it() {
    let under = |text: &str| {
        let mut rows = terms();
        for row in &mut rows {
            if row.outcome == TermOutcome::ToCheck {
                row.term = text.into();
            }
        }
        let mut review = review();
        review.set_terms(rows, false);
        press(&mut review, KeyCode::Tab);
        let buf = draw_buffer(&mut review, 62, 20);
        (7..9).map(|y| row(&buf, y)).collect::<Vec<_>>()
    };
    let (fits, cut) = ("x".repeat(24), "x".repeat(25));
    let [on, why] = &under(&fits)[..] else {
        panic!("two rows")
    };
    assert!(on.contains(&format!("→ {fits} ! to check")), "{on}");
    assert!(why.contains("why:"), "{why}");
    let [on, all] = &under(&cut)[..] else {
        panic!("two rows")
    };
    assert!(on.contains('…'), "{on}");
    assert!(all.contains(&format!("→ {cut}")), "{all}");
}

/// The last row on Terms, moved to from above, has all its lines in view:
/// the text it writes and its reason.
#[test]
fn the_last_terms_row_comes_up_with_all_its_text() {
    let mut rows = terms();
    for row in &mut rows {
        if row.outcome == TermOutcome::Superseded {
            row.term = numbered("glue", 29);
            row.why = "because".into();
        }
    }
    let mut review = review();
    review.set_terms(rows, false);
    press(&mut review, KeyCode::Tab);
    // The last row under Not fixed is the one selected at the end.
    for _ in 0..20 {
        press(&mut review, KeyCode::Down);
        draw(&mut review, 60, 20);
        let buf = draw_buffer(&mut review, 60, 20);
        let screen: Vec<String> = (0..20).map(|y| row(&buf, y)).collect();
        if screen.iter().any(|line| line.contains("why: because")) {
            assert!(
                screen.iter().any(|line| line.contains("glue29")),
                "{screen:#?}"
            );
            return;
        }
    }
    panic!("the superseded row's reason never came into view");
}
