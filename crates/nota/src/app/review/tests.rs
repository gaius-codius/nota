//! Review's reading and writing, on a real library: what each action
//! writes, what the screen is given after it, and the rules that word the
//! text, the cards and the Terms tab.

use std::cell::RefCell;
use std::rc::Rc;

use nota_core::decide::Probability;
use nota_core::recorder::{Cause, DeviceChange, EngineState, Mark, Note};
use nota_core::{
    Drift, EpochAnchor, EpochId, FakeClock, SampleIndex, SampleRange, SampleRate, TrackId,
};
use nota_recorder::playback::PlaybackError;
use nota_store::{
    Annotation, Applied, Change, ChunkKey, Decided, DecidedBy, Dropped, FinalLine, FinalText,
    FinalWord, Found, Happened, HeardBy, Job, JobKind, JobState, NewProposal, NewSession, Origin,
    Outcome, PackDigest, Placing, Proposal, ProposalId, Proposed, Refusal, Reviewed,
    RevisionNumber, SegmentRow, Sha256Digest, Timed, TimelineEvent, Verdict, WordSpan,
};
use nota_tui::{
    BandItem, CorrectionId, Counts, Marker, NoteLine, Piece, ReviewBand, ReviewText, TermOutcome,
    TextLine, TextSource,
};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use super::view::{Stored, fix_id, in_text, outcome, pieces, runs_now, why, word_time};
use super::*;
use crate::app::tests::TestDir;
use crate::pack::{GlossaryAbout, glossary};

const MIC: TrackId = TrackId::new(0);

/// One word's samples: a second at the app's rate.
const WORD: u64 = 16_000;

/// Where the session's audio starts, in seconds of session time.
const START: u64 = 10;

/// The first chunk's text, where "met forming" is fixed.
const FIRST: &str = "take the met forming daily";

/// The second chunk's text, where "glycate" is a card.
const SECOND: &str = "check the glycate today";

/// `secs` seconds into the session.
const fn secs(secs: u64) -> SessionTime {
    SessionTime::from_nanos(secs * 1_000_000_000)
}

/// The chunk of [`MIC`] starting at its word `first`.
const fn chunk(first: u64) -> ChunkKey {
    ChunkKey {
        track: MIC,
        start: SampleIndex::new(first * WORD),
    }
}

/// The words from `first` to `last`.
fn span(first: u32, last: u32) -> WordSpan {
    WordSpan::new(first, last).unwrap()
}

/// `text`'s words as a final-pass chunk starting at word `first`, a second
/// each.
fn final_text(first: u64, text: &str) -> FinalText {
    let words: Vec<FinalWord> = (first..)
        .zip(text.split(' '))
        .map(|(n, word)| FinalWord {
            text: word.into(),
            range: SampleRange::new(SampleIndex::new(n * WORD), SampleIndex::new((n + 1) * WORD))
                .unwrap(),
            log_prob: None,
        })
        .collect();
    let end = words.last().unwrap().range.end();
    FinalText {
        track: MIC,
        range: SampleRange::new(SampleIndex::new(first * WORD), end).unwrap(),
        text: Some(text.into()),
        words,
        heard_by: HeardBy {
            engine: "test".into(),
            model: "test".into(),
        },
    }
}

/// The digest of a `pharmacy` pack, for the proposals' origin.
fn pharmacy() -> PackDigest {
    pharmacy_pack("glycated").pack_ref().digest()
}

/// A pack named `pharmacy` built from the glossary `text`.
fn pharmacy_pack(text: &str) -> Pack {
    let about = GlossaryAbout {
        name: "pharmacy".to_owned(),
        version: "1".to_owned(),
        language: "en".to_owned(),
        author: "a tester".to_owned(),
    };
    glossary(text, &about).unwrap()
}

/// A proposal on `words` of `chunk`, offering `term` for `heard`, decided
/// as `decided`, from the `pharmacy` pack.
fn proposal(
    chunk: ChunkKey,
    words: WordSpan,
    (heard, term): (&str, &str),
    decided: Decided,
) -> NewProposal {
    NewProposal {
        proposed: Proposed {
            chunk,
            words,
            offered: words,
            heard: heard.into(),
            term: term.into(),
            replacement: term.into(),
            origin: Origin::Pack {
                name: "pharmacy".into(),
                version: "1".into(),
                digest: pharmacy(),
            },
            found: Found::Alias,
            decided_by: DecidedBy {
                name: "llama-server".into(),
                model: "qwen.gguf".into(),
                place: nota_core::decide::Place::Local,
            },
            log_prob: None,
            thresholds: String::new(),
        },
        decided,
    }
}

/// A yes the gate let through.
const fn applied() -> Decided {
    Decided::Applied {
        yes: None,
        similarity: 0.9,
    }
}

/// A yes the gate refused as not sounding close enough.
const fn refused() -> Decided {
    Decided::Refused {
        yes: None,
        rule: Refusal::Dissimilar,
        similarity: Some(0.4),
    }
}

/// A player that notes each moment asked for and each stop, and refuses
/// each moment with `refusal` if it's given one.
#[derive(Default)]
struct FakePlayer {
    /// The moments asked for, by track and time.
    asked: Rc<RefCell<Vec<(TrackId, SessionTime)>>>,
    /// How many times it was told to stop.
    stops: Rc<RefCell<usize>>,
    /// What it refuses with.
    refusal: Option<String>,
    /// A refusal not yet taken.
    pending: Option<String>,
}

impl Player for FakePlayer {
    fn play(&mut self, track: TrackId, at: SessionTime) {
        self.asked.borrow_mut().push((track, at));
        self.pending.clone_from(&self.refusal);
    }

    fn stop(&mut self) {
        *self.stops.borrow_mut() += 1;
    }

    fn refused(&mut self) -> Option<String> {
        self.pending.take()
    }
}

/// The calendar's time the tests' pairs are made at, standing in for
/// `wall_now`.
const fn wall() -> Option<WallTime> {
    WallTime::from_unix_seconds(1_790_845_200)
}

/// A library with one session, "Pharmacology", kept until each test ends:
/// its microphone's audio starts [`START`] seconds in, and its final text
/// is [`FIRST`] then [`SECOND`].
struct Fixture {
    /// The directory kept while its library is open.
    _dir: TestDir,
    /// The library.
    library: Library,
    /// The session.
    id: SessionId,
    /// The clock the page reads by.
    clock: Arc<dyn Clock>,
}

impl Fixture {
    /// The session with its final text and no proposals, in a directory
    /// named for the test `name`.
    fn new(name: &str) -> Self {
        let dir = TestDir::new(&format!("review-{name}"));
        let library = Library::open(&dir.0).unwrap();
        let id = library.create().unwrap().id;
        let anchor = EpochAnchor {
            id: EpochId::new(0),
            start: secs(START),
            first_sample: SampleIndex::ZERO,
            rate: SampleRate::SPEECH,
            drift: Drift::ZERO,
        };
        let segment = SegmentRow::new(
            MIC,
            EpochId::new(0),
            SampleRange::new(SampleIndex::ZERO, SampleIndex::new(100 * WORD)).unwrap(),
            Sha256Digest::new([0; 32]),
        )
        .unwrap();
        library
            .db()
            .with(|db| {
                db.create_session(&NewSession {
                    title: Some("Pharmacology".into()),
                    ..NewSession::bare(id)
                })?;
                db.insert_epoch(id, MIC, &anchor)?;
                db.insert_segment(id, &segment)?;
                db.add_final_text(
                    id,
                    MIC,
                    SampleIndex::new(9 * WORD),
                    &[final_text(0, FIRST), final_text(5, SECOND)],
                )
            })
            .unwrap();
        Self {
            _dir: dir,
            library,
            id,
            clock: Arc::new(FakeClock::new(SessionTime::ZERO)),
        }
    }

    /// The session with a fix applied on "met forming", a card on
    /// "glycate" offering "glycated", and "glycerin" offered there too, to
    /// which the decider said no.
    fn placed(name: &str) -> Self {
        let fixture = Self::new(name);
        fixture.add(&[
            proposal(
                chunk(0),
                span(2, 3),
                ("met forming", "metformin"),
                applied(),
            ),
            proposal(chunk(5), span(2, 2), ("glycate", "glycated"), refused()),
            proposal(
                chunk(5),
                span(2, 2),
                ("glycate", "glycerin"),
                Decided::No { yes: None },
            ),
        ]);
        let ids = fixture.ids();
        fixture.place(&Placing {
            cards: vec![ids[1]],
            changes: vec![fix_change()],
            applied: vec![ids[0]],
            ..Placing::default()
        });
        fixture
    }

    /// Stores `proposals` for the session.
    fn add(&self, proposals: &[NewProposal]) {
        self.library
            .db()
            .with(|db| db.add_proposals(self.id, proposals))
            .unwrap();
    }

    /// Writes the end of a clean-up run as `placing` says.
    fn place(&self, placing: &Placing) {
        self.library
            .db()
            .with(|db| db.place_proposals(self.id, placing))
            .unwrap();
    }

    /// The session's proposals.
    fn proposals(&self) -> Vec<Proposal> {
        self.library.db().with(|db| db.proposals(self.id)).unwrap()
    }

    /// The proposals' numbers, in order.
    fn ids(&self) -> Vec<ProposalId> {
        self.proposals().iter().map(|p| p.id).collect()
    }

    /// The `n`th proposal's correction.
    fn correction(&self, n: usize) -> CorrectionId {
        CorrectionId::new(self.ids()[n].get())
    }

    /// The page's reader and writer, playing on `player`.
    fn data(&self, player: FakePlayer) -> Data<'_> {
        Data {
            library: &self.library,
            id: self.id,
            length: None,
            aliases: None,
            clock: &self.clock,
            wall: &wall,
            player: Box::new(player),
            at: None,
            failed: None,
            notice: None,
            shown: None,
            playing: None,
        }
    }

    /// What a read of the session gives.
    fn stored(&self) -> Stored {
        self.library
            .db()
            .with(|db| view::read(db, self.id))
            .unwrap()
    }

    /// The revisions' numbers.
    fn revisions(&self) -> Vec<RevisionNumber> {
        self.library.db().with(|db| db.revisions(self.id)).unwrap()
    }

    /// The revisions' numbers, as numbers.
    fn numbers(&self) -> Vec<u32> {
        self.revisions().iter().map(|r| r.get()).collect()
    }

    /// The lines of revision `n`.
    fn revision(&self, n: u32) -> Vec<FinalLine> {
        let number = self.revisions().into_iter().find(|r| r.get() == n).unwrap();
        self.library
            .db()
            .with(|db| db.revision(self.id, number))
            .unwrap()
    }

    /// The text of revision `n`, line by line.
    fn text_at(&self, n: u32) -> Vec<String> {
        self.revision(n)
            .into_iter()
            .filter_map(|line| line.text)
            .collect()
    }

    /// The learned pairs, oldest first.
    fn pairs(&self) -> Vec<(String, String, Verdict)> {
        let learned = self.library.db().with(|db| db.learned()).unwrap();
        learned
            .history()
            .iter()
            .map(|p| (p.heard.clone(), p.term.clone(), p.verdict))
            .collect()
    }

    /// Each proposal's review, in order.
    fn reviews(&self) -> Vec<Option<Reviewed>> {
        self.proposals().iter().map(|p| p.review).collect()
    }
}

/// The change the fix on "met forming" makes.
fn fix_change() -> Change {
    Change {
        chunk: chunk(0),
        words: span(2, 3),
        text: "metformin".into(),
    }
}

/// A pair learned for `heard` and `term`.
fn pair(heard: &str, term: &str, verdict: Verdict) -> (String, String, Verdict) {
    (heard.to_owned(), term.to_owned(), verdict)
}

/// `view`'s text, a line at a time, its pieces joined as the screen joins
/// them.
fn lines(view: &View) -> Vec<String> {
    view.text
        .lines
        .iter()
        .map(|line| joined(&line.pieces))
        .collect()
}

/// `pieces`' text, joined as given.
fn joined(pieces: &[Piece]) -> String {
    pieces
        .iter()
        .map(|piece| match piece {
            Piece::Plain(text) | Piece::Fix { text, .. } | Piece::Open { text, .. } => {
                text.as_str()
            }
        })
        .collect()
}

/// Acceptance: undoing a fix makes a revision whose text has the heard
/// words back, and accepting it again on Terms is another revision; both
/// stay in the history, each reading as it did.
#[test]
fn an_undo_and_an_accept_again_are_each_a_revision() {
    let fixture = Fixture::placed("undo-accept");
    let mut data = fixture.data(FakePlayer::default());
    let fix = fixture.correction(0);
    assert_eq!(data.act(ReviewAction::Undo(fix)), None);
    assert_eq!(data.notice, None);
    assert_eq!(fixture.numbers(), [0, 1, 2]);
    assert_eq!(fixture.text_at(2), [FIRST, SECOND]);
    assert_eq!(lines(&data.read().unwrap()), [FIRST, SECOND]);
    // The same fix, accepted again from the Terms tab.
    data.act(ReviewAction::Accept(fix));
    assert_eq!(fixture.numbers(), [0, 1, 2, 3]);
    assert_eq!(fixture.text_at(3), ["take the metformin daily", SECOND]);
    assert_eq!(fixture.text_at(2), [FIRST, SECOND]);
    assert_eq!(
        lines(&data.read().unwrap()),
        ["take the metformin daily", SECOND]
    );
}

/// Acceptance: the bottom border counts the fixes in the text and the
/// open cards, before and after an undo and a choice.
#[test]
fn the_counts_follow_the_fixes_and_cards() {
    let fixture = Fixture::placed("counts");
    let mut data = fixture.data(FakePlayer::default());
    let counts = |data: &Data<'_>| data.read().unwrap().counts;
    let both = Counts {
        fixed: 1,
        to_check: 1,
    };
    assert_eq!(counts(&data), both);
    // The fix undone leaves the card.
    data.act(ReviewAction::Undo(fixture.correction(0)));
    let card_only = Counts {
        fixed: 0,
        to_check: 1,
    };
    assert_eq!(counts(&data), card_only);
    // The card answered with its own term is a fix in the text.
    let card = fixture.correction(1);
    data.act(ReviewAction::Choose { card, chosen: card });
    let fix_only = Counts {
        fixed: 1,
        to_check: 0,
    };
    assert_eq!(counts(&data), fix_only);
}

/// Acceptance: choosing another candidate on a card writes its term into
/// the text, accepts it, rejects the card and learns the pair, and that
/// the card's own term is wrong for its words.
#[test]
fn choosing_a_candidate_writes_a_revision_and_an_accepted_pair() {
    let fixture = Fixture::placed("choose");
    let mut data = fixture.data(FakePlayer::default());
    let (card, chosen) = (fixture.correction(1), fixture.correction(2));
    data.act(ReviewAction::Choose { card, chosen });
    assert_eq!(data.notice, None);
    assert_eq!(fixture.numbers(), [0, 1, 2]);
    assert_eq!(
        fixture.text_at(2),
        ["take the metformin daily", "check the glycerin today"]
    );
    assert_eq!(
        fixture.pairs(),
        [
            pair("glycate", "glycerin", Verdict::Accepted),
            pair("glycate", "glycated", Verdict::Rejected),
        ]
    );
    assert_eq!(
        fixture.reviews(),
        [None, Some(Reviewed::Rejected), Some(Reviewed::Accepted)]
    );
}

/// Acceptance: "keep as heard" changes no text, rejects the card and its
/// candidates, and learns a rejected pair for each term.
#[test]
fn keeping_as_heard_writes_rejected_pairs_and_no_revision() {
    let fixture = Fixture::placed("keep");
    let mut data = fixture.data(FakePlayer::default());
    data.act(ReviewAction::KeepAsHeard(fixture.correction(1)));
    assert_eq!(data.notice, None);
    assert_eq!(fixture.numbers(), [0, 1]);
    assert_eq!(
        fixture.pairs(),
        [
            pair("glycate", "glycated", Verdict::Rejected),
            pair("glycate", "glycerin", Verdict::Rejected),
        ]
    );
    assert_eq!(
        fixture.reviews(),
        [None, Some(Reviewed::Rejected), Some(Reviewed::Rejected)]
    );
    assert_eq!(data.read().unwrap().cards, []);
}

/// Acceptance: a word typed on a card goes into the text in place of the
/// term, the card is accepted, and the typed word is learned; Terms shows
/// what was typed as the user's choice.
#[test]
fn editing_a_card_writes_the_typed_word_and_an_accepted_pair() {
    let fixture = Fixture::placed("edit");
    let mut data = fixture.data(FakePlayer::default());
    let card = fixture.correction(1);
    data.act(ReviewAction::Edit {
        card,
        text: " glycosylated ".into(),
    });
    assert_eq!(data.notice, None);
    assert_eq!(
        fixture.text_at(2),
        ["take the metformin daily", "check the glycosylated today"]
    );
    assert_eq!(
        fixture.pairs(),
        [pair("glycate", "glycosylated", Verdict::Accepted)]
    );
    assert_eq!(fixture.reviews(), [None, Some(Reviewed::Accepted), None]);
    let view = data.read().unwrap();
    let row = view.terms.iter().find(|row| row.id == card).unwrap();
    assert_eq!(
        (row.term.as_str(), row.outcome, row.why.as_str()),
        ("glycosylated", TermOutcome::Accepted, "you chose it")
    );
}

/// A blank word typed on a card writes nothing.
#[test]
fn a_blank_edit_writes_nothing() {
    let fixture = Fixture::placed("blank-edit");
    let mut data = fixture.data(FakePlayer::default());
    data.act(ReviewAction::Edit {
        card: fixture.correction(1),
        text: "  ".into(),
    });
    assert_eq!(
        (fixture.numbers(), fixture.pairs(), fixture.reviews()),
        (vec![0, 1], vec![], vec![None, None, None])
    );
}

/// Acceptance: `space` on a card asks the player for its word's track and
/// session time.
#[test]
fn playing_asks_for_the_words_track_and_time() {
    let fixture = Fixture::placed("play");
    let player = FakePlayer::default();
    let asked = Rc::clone(&player.asked);
    let mut data = fixture.data(player);
    data.act(ReviewAction::Play(fixture.correction(1)));
    // "glycate" is the eighth second of audio, which starts ten seconds in.
    assert_eq!(*asked.borrow(), [(MIC, secs(START + 7))]);
    assert_eq!(data.notice, None);
}

/// Acceptance: a moment the player refuses shows the refusal's message as
/// the screen's notice.
#[test]
fn a_refused_moment_is_said_on_the_screen() {
    let fixture = Fixture::placed("play-refused");
    let mut data = fixture.data(FakePlayer {
        refusal: Some(PlaybackError::Recording.to_string()),
        ..FakePlayer::default()
    });
    data.act(ReviewAction::Play(fixture.correction(1)));
    // The refusal comes back from the player at the next draw, as it does
    // from the playback thread.
    let mut page = Review::new(ReviewHeader::default(), Theme::default());
    data.refresh(&mut page);
    assert_eq!(
        data.notice.as_deref(),
        Some("can't play now: a session is being recorded, or another moment is playing")
    );
}

/// A session whose fix is two merged proposals on the same words and text.
fn merged(name: &str) -> Fixture {
    let fixture = Fixture::new(name);
    let mut learned = proposal(
        chunk(0),
        span(2, 3),
        ("met forming", "metformin"),
        applied(),
    );
    learned.proposed.origin = Origin::Learned;
    fixture.add(&[
        proposal(
            chunk(0),
            span(2, 3),
            ("met forming", "metformin"),
            applied(),
        ),
        learned,
    ]);
    let ids = fixture.ids();
    fixture.place(&Placing {
        changes: vec![fix_change()],
        applied: ids,
        ..Placing::default()
    });
    fixture
}

/// Acceptance: an undo asked from the Terms tab makes the same revision as
/// one from the Transcript tab, though each names the fix by another of
/// its merged proposals.
#[test]
fn an_undo_from_terms_makes_the_same_revision_as_from_the_transcript() {
    let transcript = merged("undo-transcript");
    let terms = merged("undo-terms");
    let shown = transcript.data(FakePlayer::default()).read().unwrap();
    let Piece::Fix { id: from_text, .. } = shown.text.lines[0].pieces[1] else {
        panic!("{:?}", shown.text);
    };
    let rows = terms.data(FakePlayer::default()).read().unwrap().terms;
    let from_row = rows[1].id;
    // Two names for one fix, so the test shows they undo alike.
    assert_ne!(from_text, from_row);
    transcript
        .data(FakePlayer::default())
        .act(ReviewAction::Undo(from_text));
    terms
        .data(FakePlayer::default())
        .act(ReviewAction::Undo(from_row));
    let changes = |fixture: &Fixture| -> Vec<Vec<Applied>> {
        fixture
            .revision(2)
            .into_iter()
            .map(|line| line.changes)
            .collect()
    };
    assert_eq!(changes(&transcript), changes(&terms));
    assert_eq!(
        changes(&terms),
        [
            vec![Applied {
                words: span(2, 3),
                text: "met forming".into(),
                revision: terms.revisions()[2],
            }],
            vec![],
        ]
    );
    assert_eq!(transcript.reviews(), terms.reviews());
    assert_eq!(transcript.pairs(), terms.pairs());
    assert_eq!(
        terms.reviews(),
        [Some(Reviewed::Rejected), Some(Reviewed::Rejected)]
    );
}

/// Acceptance: accepting on Terms a candidate the decider said no to
/// writes it into the text and learns it.
#[test]
fn accepting_a_rejected_candidate_writes_a_revision_and_an_accepted_pair() {
    let fixture = Fixture::placed("accept-rejected");
    let mut data = fixture.data(FakePlayer::default());
    let candidate = fixture.correction(2);
    data.act(ReviewAction::Accept(candidate));
    assert_eq!(fixture.numbers(), [0, 1, 2]);
    assert_eq!(
        fixture.text_at(2),
        ["take the metformin daily", "check the glycerin today"]
    );
    assert_eq!(
        fixture.pairs(),
        [pair("glycate", "glycerin", Verdict::Accepted)]
    );
    let view = data.read().unwrap();
    let row = view.terms.iter().find(|row| row.id == candidate).unwrap();
    assert_eq!(row.outcome, TermOutcome::Accepted);
}

/// A change that can't be saved is said as the notice, and nothing is
/// written.
#[test]
fn a_change_that_cant_be_saved_is_said() {
    let fixture = Fixture::placed("unsaved");
    let mut data = fixture.data(FakePlayer::default());
    data.act(ReviewAction::Accept(CorrectionId::new(999)));
    assert_eq!(
        data.notice.as_deref(),
        Some("the change couldn't be saved: that correction isn't in this session")
    );
    assert_eq!(fixture.numbers(), [0, 1]);
}

/// A notice from an action stays through the read at once after it, until
/// the next action.
#[test]
fn a_notice_stays_until_the_next_action() {
    let fixture = Fixture::placed("notice-stays");
    let mut data = fixture.data(FakePlayer::default());
    data.act(ReviewAction::Accept(CorrectionId::new(999)));
    let mut page = Review::new(ReviewHeader::default(), Theme::default());
    data.refresh(&mut page);
    assert!(data.notice.is_some());
    // An action that works takes it away.
    data.act(ReviewAction::Undo(fixture.correction(0)));
    assert_eq!(data.notice, None);
}

/// The session's text in pieces: a fix, then an unresolved word, each
/// with the spaces around it in the plain pieces, and the pieces read as
/// the revision's text does.
#[test]
fn a_fix_and_an_open_card_are_pieces_of_their_lines() {
    let fixture = Fixture::placed("pieces");
    let view = fixture.data(FakePlayer::default()).read().unwrap();
    let pieces: Vec<Vec<Piece>> = view.text.lines.iter().map(|l| l.pieces.clone()).collect();
    assert_eq!(
        pieces,
        [
            vec![
                Piece::Plain("take the ".into()),
                Piece::Fix {
                    text: "metformin".into(),
                    id: fixture.correction(0)
                },
                Piece::Plain(" daily".into()),
            ],
            vec![
                Piece::Plain("check the ".into()),
                Piece::Open {
                    text: "glycate".into(),
                    id: fixture.correction(1)
                },
                Piece::Plain(" today".into()),
            ],
        ]
    );
    assert_eq!(lines(&view), fixture.text_at(1));
}

/// An undone fix reads as heard, in one plain piece, and Terms says the
/// user undid it.
#[test]
fn an_undone_fix_is_plain_words() {
    let fixture = Fixture::placed("pieces-undone");
    let mut data = fixture.data(FakePlayer::default());
    data.act(ReviewAction::Undo(fixture.correction(0)));
    let view = data.read().unwrap();
    assert_eq!(view.text.lines[0].pieces, [Piece::Plain(FIRST.into())]);
    let row = view.terms.iter().find(|r| r.id == fixture.correction(0));
    assert_eq!(
        row.map(|r| (r.outcome, r.why.as_str())),
        Some((TermOutcome::Undone, "you undid it, or chose another term"))
    );
}

/// A line of [`FIRST`] at [`START`] with `changes`, reading `text`.
fn line_with(changes: Vec<Applied>, text: &str) -> FinalLine {
    FinalLine {
        heard: final_text(0, FIRST),
        at: Some(Timed {
            start: secs(START),
            end: secs(START + 5),
        }),
        text: Some(text.into()),
        changes,
    }
}

/// A change on `words` reading `text`.
fn applied_change(words: WordSpan, text: &str) -> Applied {
    Applied {
        words,
        text: text.into(),
        revision: RevisionNumber::FINAL,
    }
}

/// A change that leaves nothing in place of its words leaves no double
/// space.
#[test]
fn a_change_with_no_text_leaves_no_double_space() {
    let line = line_with(vec![applied_change(span(2, 3), "")], "take the daily");
    assert_eq!(
        pieces(&line, &[], &[]),
        [Piece::Plain("take the daily".into())]
    );
}

/// A change no proposal names reads as plain text.
#[test]
fn a_change_no_proposal_names_is_plain() {
    let text = "take the metformin daily";
    let line = line_with(vec![applied_change(span(2, 3), "metformin")], text);
    assert_eq!(pieces(&line, &[], &[]), [Piece::Plain(text.into())]);
}

/// The change the fix on "met forming" makes, as a line of the newest
/// revision holds it.
fn fix_applied() -> Applied {
    applied_change(span(2, 3), "metformin")
}

/// A fix names a proposal only if it's on the fix's chunk and on its
/// words: one on other words of the chunk, or on the same words of
/// another chunk, isn't the fix's.
#[test]
fn a_fix_names_only_a_proposal_on_its_chunk_and_its_words() {
    let fixture = Fixture::new("fix-id-elsewhere");
    fixture.add(&[
        proposal(chunk(0), span(0, 1), ("take the", "metformin"), applied()),
        proposal(
            chunk(5),
            span(2, 3),
            ("glycate today", "metformin"),
            applied(),
        ),
    ]);
    let proposals = fixture.proposals();
    // Each proposal matches the fix on one of chunk and words and reads
    // as it does, so only both checks together leave it out.
    let named: Vec<Option<CorrectionId>> = proposals
        .chunks(1)
        .map(|one| fix_id(one, chunk(0), &fix_applied()))
        .collect();
    assert_eq!(named, [None, None]);
}

/// Of the proposals on a fix's words, the fix names the one whose term
/// it reads, though another came first, and the first when none does.
#[test]
fn a_fix_names_the_proposal_whose_term_it_reads() {
    let fixture = Fixture::new("fix-id-reads");
    fixture.add(&[
        proposal(
            chunk(0),
            span(2, 3),
            ("met forming", "metoprolol"),
            refused(),
        ),
        proposal(
            chunk(0),
            span(2, 3),
            ("met forming", "metformin"),
            applied(),
        ),
    ]);
    let proposals = fixture.proposals();
    // The proposal reading as the fix comes second, so taking the first
    // proposal, or the first not reading as the fix, would name the other.
    assert_eq!(
        fix_id(&proposals, chunk(0), &fix_applied()),
        Some(fixture.correction(1))
    );
    let typed = applied_change(span(2, 3), "metformine");
    assert_eq!(
        fix_id(&proposals, chunk(0), &typed),
        Some(fixture.correction(0))
    );
}

/// A chunk with text but no words is one plain piece.
#[test]
fn a_chunk_without_words_is_one_plain_piece() {
    let mut line = line_with(Vec::new(), FIRST);
    line.heard.words.clear();
    assert_eq!(pieces(&line, &[], &[]), [Piece::Plain(FIRST.into())]);
}

/// A word's time is its chunk's start plus its samples since the chunk's
/// first; none for a word the chunk hasn't, or a chunk with no time.
#[test]
fn a_words_time_counts_from_its_chunks_start() {
    // The chunk starts at word 5, so its word 3 is 3 s after its start.
    let line = FinalLine {
        heard: final_text(5, SECOND),
        ..line_with(Vec::new(), SECOND)
    };
    assert_eq!(word_time(&line, 3), Some(secs(START + 3)));
    assert_eq!(word_time(&line, 4), None);
    let untimed = FinalLine { at: None, ..line };
    assert_eq!(word_time(&untimed, 0), None);
}

/// Each outcome and review a proposal can have, as the Terms tab words
/// it, in the text and not.
#[test]
fn each_proposal_stands_where_its_outcome_and_the_text_put_it() {
    let fixture = Fixture::placed("outcomes");
    let base = fixture.proposals()[0].clone();
    let at = |stands: Outcome, review: Option<Reviewed>, shown: bool| {
        let p = Proposal {
            outcome: stands,
            review,
            ..base.clone()
        };
        outcome(&p, shown)
    };
    let applied = Outcome::Applied(Some(RevisionNumber::FINAL));
    let rejected = Some(Reviewed::Rejected);
    let accepted = Some(Reviewed::Accepted);
    let cases = [
        (at(Outcome::Card, None, false), TermOutcome::ToCheck),
        (at(Outcome::Card, accepted, true), TermOutcome::Accepted),
        (at(Outcome::Card, rejected, false), TermOutcome::KeptAsHeard),
        (at(Outcome::Card, accepted, false), TermOutcome::Undone),
        (at(applied, None, true), TermOutcome::Fixed),
        (at(applied, rejected, false), TermOutcome::Undone),
        (
            at(Outcome::Applied(None), None, false),
            TermOutcome::Placing,
        ),
        (at(Outcome::ToRank, None, false), TermOutcome::Placing),
        (at(Outcome::Rejected, accepted, true), TermOutcome::Accepted),
        // Accepted from Terms, then undone: the review stays accepted,
        // but the text no longer shows it.
        (at(Outcome::Rejected, accepted, false), TermOutcome::Undone),
        (at(Outcome::OverCap, accepted, false), TermOutcome::Undone),
        (
            at(Outcome::Superseded, accepted, false),
            TermOutcome::Undone,
        ),
        (
            at(Outcome::OverCap, rejected, false),
            TermOutcome::KeptAsHeard,
        ),
        (at(Outcome::Rejected, None, false), TermOutcome::Rejected),
        (at(Outcome::OverCap, None, false), TermOutcome::OverCap),
        (
            at(Outcome::Superseded, None, false),
            TermOutcome::Superseded,
        ),
        // A fix a run's end dropped is logged as rejected, and the user
        // can still accept it from Terms like any rejected one.
        (
            at(Outcome::Dropped(Dropped::Overruled), None, false),
            TermOutcome::Rejected,
        ),
        (
            at(Outcome::Dropped(Dropped::ReadsTwice), None, false),
            TermOutcome::Rejected,
        ),
        (
            at(Outcome::Dropped(Dropped::Overruled), accepted, true),
            TermOutcome::Accepted,
        ),
        (
            at(Outcome::Dropped(Dropped::ReadsTwice), accepted, false),
            TermOutcome::Undone,
        ),
    ];
    let (got, want): (Vec<_>, Vec<_>) = cases.into_iter().unzip();
    assert_eq!(got, want);
}

/// A yes on words that are all known says so on its card. Not shown, it
/// says why: for want of room, or because a fix changed its words.
#[test]
fn a_yes_on_known_words_says_why_it_is_or_isnt_a_card() {
    let fixture = Fixture::placed("why-known");
    let fix = fixture.proposals()[0].clone();
    let known = Proposal {
        decided: Decided::Refused {
            yes: None,
            rule: Refusal::KnownWords,
            similarity: Some(0.9),
        },
        ..fix.clone()
    };
    assert_eq!(
        why(&known, TermOutcome::ToCheck, None, &[]),
        "the decider said yes, but the words heard are all known words"
    );
    assert_eq!(
        why(&known, TermOutcome::OverCap, None, &[]),
        "past the card cap"
    );
    let fixes = [fix];
    assert_eq!(
        why(&known, TermOutcome::OverCap, None, &fixes),
        "another fix took these words"
    );
    // A rule that keeps a yes off the cards by itself is still the reason.
    let there = Proposal {
        decided: Decided::Refused {
            yes: None,
            rule: Refusal::TermHeard,
            similarity: Some(0.9),
        },
        ..known.clone()
    };
    assert_eq!(
        why(&there, TermOutcome::OverCap, None, &fixes),
        "the decider said yes, but the term is already there"
    );
    // One card asks about one place, even once a later fix closed it.
    let beside = |outcome: Outcome, chunk: ChunkKey| {
        let mut other = Proposal {
            outcome,
            ..known.clone()
        };
        other.proposed.chunk = chunk;
        why(&known, TermOutcome::OverCap, None, &[other])
    };
    let here = known.proposed.chunk;
    let elsewhere = ChunkKey {
        track: TrackId::new(7),
        ..here
    };
    for card in [Outcome::Card, Outcome::Superseded] {
        assert_eq!(beside(card, here), "another card asks about these words");
        assert_eq!(beside(card, elsewhere), "past the card cap");
    }
    assert_eq!(beside(Outcome::OverCap, here), "past the card cap");
    // A card still waiting says the rule, whatever was fixed on its words.
    assert_eq!(
        why(&known, TermOutcome::ToCheck, None, &fixes),
        "the decider said yes, but the words heard are all known words"
    );
}

/// A yes the decider wasn't sure enough of says so on its card. Not shown,
/// it says why: for want of room, or because a fix or another card took its
/// words.
#[test]
fn an_unsure_yes_says_why_it_is_or_isnt_a_card() {
    let fixture = Fixture::placed("why-unsure");
    let fix = fixture.proposals()[0].clone();
    let unsure = Proposal {
        decided: Decided::Refused {
            yes: Probability::new(0.7),
            rule: Refusal::UnsureYes,
            similarity: Some(0.9),
        },
        ..fix.clone()
    };
    let card = Proposal {
        outcome: Outcome::Card,
        ..unsure.clone()
    };
    let says = |stands, others: &[Proposal]| why(&unsure, stands, None, others);
    assert_eq!(
        says(TermOutcome::ToCheck, &[]),
        "the decider said yes, but it wasn't sure enough"
    );
    assert_eq!(says(TermOutcome::OverCap, &[]), "past the card cap");
    assert_eq!(
        says(TermOutcome::OverCap, &[fix]),
        "another fix took these words"
    );
    assert_eq!(
        says(TermOutcome::OverCap, &[card]),
        "another card asks about these words"
    );
}

/// Why each decision stands where it does, in plain words.
#[test]
fn each_decision_says_why_in_words() {
    let fixture = Fixture::placed("why");
    let base = fixture.proposals()[0].clone();
    let says = |decided: Decided, stands: TermOutcome| {
        let p = Proposal {
            decided,
            ..base.clone()
        };
        why(&p, stands, None, &[])
    };
    // The base's words, "met forming", with a fix the text shows there.
    let fixed = line_with(
        vec![applied_change(span(2, 3), "metformin")],
        "take the metformin daily",
    );
    // The same words read as heard again: the fix undone.
    let undone = line_with(
        vec![applied_change(span(2, 3), "met forming")],
        "take the met forming daily",
    );
    // The base is the fix clean-up applied on those words.
    let applied_there = std::slice::from_ref(&base);
    let superseded = |line, proposals| {
        let p = Proposal {
            decided: refused(),
            ..base.clone()
        };
        why(&p, TermOutcome::Superseded, line, proposals)
    };
    let reads_twice = Decided::Refused {
        yes: None,
        rule: Refusal::ReadsTwice,
        similarity: None,
    };
    let there = Decided::Refused {
        yes: None,
        rule: Refusal::TermHeard,
        similarity: Some(0.9),
    };
    let sure = |similarity| Decided::Unchanged {
        yes: None,
        similarity,
    };
    let covered = Decided::Covered {
        yes: None,
        similarity: 1.0,
    };
    let cases = [
        (
            says(applied(), TermOutcome::Fixed),
            "the decider said yes, and the checks agreed",
        ),
        (
            says(Decided::No { yes: None }, TermOutcome::Rejected),
            "the decider said no",
        ),
        (
            says(refused(), TermOutcome::ToCheck),
            "the decider said yes, but it doesn't sound close enough",
        ),
        (
            says(reads_twice, TermOutcome::OverCap),
            "the decider said yes, but it would read words twice",
        ),
        (
            says(there, TermOutcome::OverCap),
            "the decider said yes, but the term is already there",
        ),
        (says(refused(), TermOutcome::OverCap), "past the card cap"),
        (
            superseded(Some(&fixed), applied_there),
            "a later fix changed these words",
        ),
        (
            superseded(Some(&undone), applied_there),
            "a fix changed these words; it has since been undone",
        ),
        (
            superseded(Some(&undone), &[]),
            "a later fix beside it made it read words twice",
        ),
        (
            says(sure(1.0), TermOutcome::Rejected),
            "the text already reads that way",
        ),
        (
            says(covered, TermOutcome::Rejected),
            "those words were already changed or reviewed",
        ),
        (
            says(Decided::NoAnswer("garbled".into()), TermOutcome::Rejected),
            "no answer: garbled",
        ),
        (
            says(Decided::GaveUp("no server".into()), TermOutcome::Rejected),
            "clean-up gave up: no server",
        ),
        (
            says(Decided::Skipped { similarity: 0.1 }, TermOutcome::Rejected),
            "not asked: it doesn't sound close enough",
        ),
    ];
    let (got, want): (Vec<String>, Vec<&str>) = cases.into_iter().unzip();
    assert_eq!(got, want);
}

/// A fix a run's end dropped says why it wasn't written, not that the
/// decider and the checks agreed, as its decision alone would.
#[test]
fn a_dropped_fix_says_why_it_was_not_written() {
    let fixture = Fixture::placed("why-dropped");
    let base = fixture.proposals()[0].clone();
    let says = |dropped| {
        let p = Proposal {
            decided: Decided::Applied {
                yes: None,
                similarity: 0.9,
            },
            outcome: Outcome::Dropped(dropped),
            ..base.clone()
        };
        why(&p, TermOutcome::Rejected, None, &[])
    };
    assert_eq!(
        [says(Dropped::Overruled), says(Dropped::ReadsTwice)],
        [
            "you answered these words on Review first, so your word was kept",
            "with your changes it would read words twice",
        ]
    );
}

/// Where the user did something, Terms says what they did, whatever was
/// decided.
#[test]
fn what_the_user_did_is_said_instead_of_the_decision() {
    let fixture = Fixture::placed("why-user");
    let fix = fixture.proposals()[0].clone();
    let said: Vec<String> = [
        TermOutcome::Undone,
        TermOutcome::Accepted,
        TermOutcome::KeptAsHeard,
    ]
    .into_iter()
    .map(|stands| why(&fix, stands, None, &[]))
    .collect();
    assert_eq!(
        said,
        [
            "you undid it, or chose another term",
            "you chose it",
            "you kept what was heard"
        ]
    );
}

/// A card names why its best match matched: an alias the pack gives it,
/// or the pack alone if its aliases can't be read.
#[test]
fn a_cards_best_match_says_what_it_sounds_like() {
    let fixture = Fixture::placed("card-why");
    let mut data = fixture.data(FakePlayer::default());
    let why = |data: &Data<'_>| data.read().unwrap().cards[0].candidates[0].why.clone();
    assert_eq!(why(&data).as_deref(), Some("from pharmacy"));
    data.aliases = Some(Aliases::from([(
        ("pharmacy".to_owned(), "glycated".to_owned()),
        vec!["gly kated".to_owned()],
    )]));
    assert_eq!(
        why(&data).as_deref(),
        Some("sounds like “gly kated” · pharmacy")
    );
}

/// A card offers its own term first, then the others offered at its
/// words, leaving out a term the user rejected for them.
#[test]
fn a_card_offers_its_term_then_the_others_not_rejected() {
    let fixture = Fixture::placed("card-candidates");
    let data = fixture.data(FakePlayer::default());
    let terms = |data: &Data<'_>| -> Vec<String> {
        let view = data.read().unwrap();
        view.cards[0]
            .candidates
            .iter()
            .map(|c| c.term.clone())
            .collect()
    };
    assert_eq!(terms(&data), ["glycated", "glycerin"]);
    let at = wall().unwrap();
    fixture
        .library
        .db()
        .with(|db| db.learn(fixture.id, "glycate", "glycerin", Verdict::Rejected, at))
        .unwrap();
    assert_eq!(terms(&data), ["glycated"]);
}

/// A session with no final text shows its live text, read only.
#[test]
fn a_session_without_final_text_shows_its_live_text() {
    let dir = TestDir::new("review-live");
    let library = Library::open(&dir.0).unwrap();
    let id = library.create().unwrap().id;
    let utterance = nota_core::Utterance::new(MIC, secs(1), secs(2), "keep it flat".into());
    let heard = nota_store::Heard {
        utterance: utterance.unwrap(),
        engine: "test".into(),
        model: "test".into(),
        words: vec![],
    };
    library
        .db()
        .with(|db| {
            db.create_session(&NewSession::bare(id))?;
            db.add_utterance(id, &heard).map(|_| ())
        })
        .unwrap();
    let stored = library.db().with(|db| view::read(db, id)).unwrap();
    assert_eq!(
        view::view(&stored, None, None).text,
        ReviewText {
            source: TextSource::Live,
            lines: vec![TextLine {
                at: Some(secs(1)),
                end: Some(secs(2)),
                marker: None,
                pieces: vec![Piece::Plain("keep it flat".into())],
            }],
        }
    );
}

/// A fix is in the text while the newest revision reads its way, and not
/// once it's undone.
#[test]
fn a_fix_is_in_the_text_while_the_revision_reads_its_way() {
    let fixture = Fixture::placed("in-text");
    let fix = fixture.proposals()[0].clone();
    let shown = |stored: &Stored| {
        let lines = stored.lines.as_deref().unwrap();
        in_text(&fix, Some(&lines[0]), &stored.proposals)
    };
    assert!(shown(&fixture.stored()));
    fixture
        .data(FakePlayer::default())
        .act(ReviewAction::Undo(fixture.correction(0)));
    assert!(!shown(&fixture.stored()));
}

/// Only `esc` and `q` leave Review; an undo stays on it.
#[test]
fn only_home_and_quit_leave_review() {
    let fixture = Fixture::placed("leave");
    let mut data = fixture.data(FakePlayer::default());
    assert_eq!(
        [
            data.act(ReviewAction::Home),
            data.act(ReviewAction::Quit),
            data.act(ReviewAction::Undo(fixture.correction(0))),
        ],
        [Some(Left::Home), Some(Left::Quit), None]
    );
}

/// A key pressed with nothing held, as the input thread sends it.
fn key(code: KeyCode) -> nota_tui::Event {
    nota_tui::Event::Key {
        key: KeyEvent::new(code, KeyModifiers::NONE),
        at: SessionTime::ZERO,
    }
}

/// Acceptance: the page's loop reads the session before it draws and
/// leaves for Home on `esc`, and closes nota on `q`.
#[test]
fn the_loop_reads_the_session_and_leaves_on_esc_or_q() {
    let fixture = Fixture::placed("run-until-esc");
    let leaves = |pressed: KeyCode| {
        let mut data = fixture.data(FakePlayer::default());
        let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
        let mut review = Review::new(ReviewHeader::default(), Theme::no_color());
        let (ui, events) = mpsc::channel();
        ui.send(key(pressed)).unwrap();
        let left = until_left(&mut terminal, &mut review, &mut data, &events);
        // Read before the first draw, so what's drawn is the library's.
        assert_eq!(data.at, Some(SessionTime::ZERO));
        left.map_err(|e| e.to_string())
    };
    assert_eq!(leaves(KeyCode::Esc), Ok(Left::Home));
    assert_eq!(leaves(KeyCode::Char('q')), Ok(Left::Quit));
}

/// A key pressed with nothing held, as the screen takes it.
fn press(page: &mut Review, code: KeyCode) {
    page.key(KeyEvent::new(code, KeyModifiers::NONE));
}

/// A card clean-up stored as superseded stays so when the fix that
/// superseded it is undone: still not a card or counted, and Terms says
/// the fix was undone rather than that a fix changed its words.
#[test]
fn a_stored_superseded_card_says_its_fix_was_undone() {
    let fixture = Fixture::new("superseded-undone");
    // A first run shows a card on "met forming".
    fixture.add(&[proposal(
        chunk(0),
        span(2, 3),
        ("met forming", "metoprolol"),
        refused(),
    )]);
    fixture.place(&Placing {
        cards: fixture.ids(),
        ..Placing::default()
    });
    // A later run applies a fix there, and its end supersedes the card.
    fixture.add(&[proposal(
        chunk(0),
        span(2, 3),
        ("met forming", "metformin"),
        applied(),
    )]);
    let ids = fixture.ids();
    fixture.place(&Placing {
        superseded: vec![ids[0]],
        changes: vec![fix_change()],
        applied: vec![ids[1]],
        ..Placing::default()
    });
    let mut data = fixture.data(FakePlayer::default());
    let (card, fix) = (fixture.correction(0), fixture.correction(1));
    let stands = |data: &mut Data<'_>| {
        let view = data.read().unwrap();
        let row = view.terms.iter().find(|row| row.id == card).unwrap();
        (
            view.cards.len(),
            view.counts.to_check,
            row.outcome,
            row.why.clone(),
        )
    };
    assert_eq!(
        stands(&mut data),
        (
            0,
            0,
            TermOutcome::Superseded,
            "a later fix changed these words".to_owned()
        )
    );
    data.act(ReviewAction::Undo(fix));
    assert_eq!(
        stands(&mut data),
        (
            0,
            0,
            TermOutcome::Superseded,
            "a fix changed these words; it has since been undone".to_owned()
        )
    );
    // Back in the text, the fix covers the card's words again.
    data.act(ReviewAction::Accept(fix));
    assert_eq!(stands(&mut data).3, "a later fix changed these words");
}

/// A card clean-up stored as superseded because it would read words twice
/// beside a fix, not on its words, never says a fix was undone: before
/// that fix is undone or after.
#[test]
fn a_card_superseded_beside_a_fix_says_it_would_read_twice() {
    let fixture = Fixture::new("superseded-beside");
    // A first run shows a card on "daily", the first line's last word.
    fixture.add(&[proposal(chunk(0), span(4, 4), ("daily", "type"), refused())]);
    fixture.place(&Placing {
        cards: fixture.ids(),
        ..Placing::default()
    });
    // A later run fixes the next line's first word; its end supersedes
    // the card, which would read words twice beside it.
    fixture.add(&[proposal(
        chunk(5),
        span(0, 0),
        ("check", "type check"),
        applied(),
    )]);
    let ids = fixture.ids();
    fixture.place(&Placing {
        superseded: vec![ids[0]],
        changes: vec![Change {
            chunk: chunk(5),
            words: span(0, 0),
            text: "type check".into(),
        }],
        applied: vec![ids[1]],
        ..Placing::default()
    });
    let mut data = fixture.data(FakePlayer::default());
    let (card, fix) = (fixture.correction(0), fixture.correction(1));
    let why = |data: &mut Data<'_>| {
        let view = data.read().unwrap();
        let row = view.terms.iter().find(|row| row.id == card).unwrap();
        (row.outcome, row.why.clone())
    };
    let beside = (
        TermOutcome::Superseded,
        "a later fix beside it made it read words twice".to_owned(),
    );
    assert_eq!(why(&mut data), beside);
    data.act(ReviewAction::Undo(fix));
    assert_eq!(why(&mut data), beside);
}

/// A card whose words another fix comes to cover is no longer open: not
/// a card, not counted, and superseded on Terms. With that fix undone, its
/// word is unresolved in the text again.
#[test]
fn a_card_a_fix_covers_is_superseded_until_the_fix_is_undone() {
    let fixture = Fixture::placed("card-covered");
    let mut data = fixture.data(FakePlayer::default());
    let (card, other) = (fixture.correction(1), fixture.correction(2));
    // Glycerin, on the card's words, accepted from Terms.
    data.act(ReviewAction::Accept(other));
    let view = data.read().unwrap();
    let row = view.terms.iter().find(|row| row.id == card).unwrap();
    assert_eq!(
        (
            view.cards.len(),
            view.counts.to_check,
            row.outcome,
            row.why.as_str()
        ),
        (
            0,
            0,
            TermOutcome::Superseded,
            "a later fix changed these words"
        )
    );
    data.act(ReviewAction::Undo(other));
    let view = data.read().unwrap();
    assert_eq!(
        view.text.lines[1].pieces,
        [
            Piece::Plain("check the ".into()),
            Piece::Open {
                text: "glycate".into(),
                id: card
            },
            Piece::Plain(" today".into()),
        ]
    );
    assert_eq!((view.cards.len(), view.counts.to_check), (1, 1));
}

/// Undoing a word the user typed on a card rejects that word for the
/// heard words, not the card's term.
#[test]
fn undoing_a_typed_word_rejects_the_word() {
    let fixture = Fixture::placed("undo-typed");
    let mut data = fixture.data(FakePlayer::default());
    let card = fixture.correction(1);
    data.act(ReviewAction::Edit {
        card,
        text: "glycosylated".into(),
    });
    data.act(ReviewAction::Undo(card));
    assert_eq!(data.notice, None);
    assert_eq!(
        fixture.pairs(),
        [
            pair("glycate", "glycosylated", Verdict::Accepted),
            pair("glycate", "glycosylated", Verdict::Rejected),
        ]
    );
}

/// The word typed in place of a term is found between the punctuation
/// around the term; where the text doesn't fit around it, or leaves nothing
/// between, the whole text is the word.
#[test]
fn a_typed_word_is_found_between_the_punctuation_around_the_term() {
    let replacement = "(glycated),";
    let found = [
        act::typed_word(replacement, "glycated", "(glycosylated),"),
        act::typed_word(replacement, "glycated", "glycosylated,"),
        act::typed_word(replacement, "glycated", "(),"),
        act::typed_word("glycated", "glycosylated", "glucose"),
    ];
    assert_eq!(found, ["glycosylated", "glycosylated,", "(),", "glucose"]);
}

/// A text with words beside its term is replaced whole by a typed word, so
/// all of what's read there is the word, whatever it shares with that text.
#[test]
fn a_word_typed_over_words_beside_a_term_is_all_of_the_text() {
    assert_eq!(
        act::typed_word("the glycated form", "glycated", "the glycosylated form"),
        "the glycosylated form"
    );
}

/// After one candidate is chosen, undone, and another accepted on the
/// same words, only the newer is in the text: undoing it rejects its term
/// alone.
#[test]
fn only_the_term_the_text_reads_is_in_it() {
    let fixture = Fixture::placed("in-text-newest");
    let mut data = fixture.data(FakePlayer::default());
    let (card, other) = (fixture.correction(1), fixture.correction(2));
    data.act(ReviewAction::Choose { card, chosen: card });
    data.act(ReviewAction::Undo(card));
    data.act(ReviewAction::Accept(other));
    let shown = |n: usize| {
        let stored = fixture.stored();
        let lines = stored.lines.as_deref().unwrap();
        in_text(&stored.proposals[n], Some(&lines[1]), &stored.proposals)
    };
    assert_eq!([shown(1), shown(2)], [false, true]);
    data.act(ReviewAction::Undo(other));
    assert_eq!(
        fixture.pairs(),
        [
            pair("glycate", "glycated", Verdict::Accepted),
            pair("glycate", "glycated", Verdict::Rejected),
            pair("glycate", "glycerin", Verdict::Accepted),
            pair("glycate", "glycerin", Verdict::Rejected),
        ]
    );
}

/// A proposal whose replacement reads as the heard words is never in the
/// text, even accepted, as a change reading so changes nothing.
#[test]
fn a_proposal_reading_as_heard_is_never_in_the_text() {
    let fixture = Fixture::placed("in-text-unchanged");
    let unchanged = Proposal {
        review: Some(Reviewed::Accepted),
        proposed: Proposed {
            replacement: "met forming".into(),
            ..fixture.proposals()[0].proposed.clone()
        },
        ..fixture.proposals()[0].clone()
    };
    let line = line_with(vec![applied_change(span(2, 3), "met forming")], FIRST);
    assert!(!in_text(&unchanged, Some(&line), &[]));
}

/// The session's fixture with another proposal on chunk 0's `words`,
/// offering `term` for `heard`, to which the decider said no.
fn with_another(name: &str, words: WordSpan, (heard, term): (&str, &str)) -> Fixture {
    let fixture = Fixture::placed(name);
    fixture.add(&[proposal(
        chunk(0),
        words,
        (heard, term),
        Decided::No { yes: None },
    )]);
    fixture
}

/// Accepting a term on words a wider fix covers is refused, and nothing
/// is written.
#[test]
fn accepting_inside_another_fix_is_refused() {
    let fixture = with_another("accept-inside", span(2, 2), ("met", "meta"));
    let mut data = fixture.data(FakePlayer::default());
    data.act(ReviewAction::Accept(fixture.correction(3)));
    assert_eq!(
        data.notice.as_deref(),
        Some("the change couldn't be saved: undo the fix on those words first")
    );
    assert_eq!(
        (fixture.numbers(), fixture.pairs()),
        (vec![0, 1], Vec::new())
    );
}

/// Accepting a term on exactly a fix's words replaces the fix.
#[test]
fn accepting_on_a_fixs_own_words_replaces_it() {
    let fixture = with_another("accept-same", span(2, 3), ("met forming", "metformine"));
    let mut data = fixture.data(FakePlayer::default());
    data.act(ReviewAction::Accept(fixture.correction(3)));
    assert_eq!(data.notice, None);
    assert_eq!(fixture.text_at(2), ["take the metformine daily", SECOND]);
}

/// While the session's clean-up runs, no action writes: each is refused
/// with the reason, and nothing is written. Playing still works.
#[test]
fn nothing_is_written_while_clean_up_runs() {
    let fixture = Fixture::placed("clean-up-running");
    fixture
        .library
        .db()
        .with(|db| {
            db.finish_recording(fixture.id, None)?;
            // A run going: it has read the proposals and writes at its end.
            // A clean-up job only waiting wouldn't hold anything back.
            let clean_up = db
                .session_jobs(fixture.id)?
                .into_iter()
                .find(|job| job.kind == JobKind::CleanUp)
                .ok_or(StoreError::NoSession(fixture.id))?;
            db.start_job(clean_up.id)
        })
        .unwrap();
    let player = FakePlayer::default();
    let asked = Rc::clone(&player.asked);
    let mut data = fixture.data(player);
    let card = fixture.correction(1);
    let actions = [
        ReviewAction::Undo(fixture.correction(0)),
        ReviewAction::Accept(fixture.correction(2)),
        ReviewAction::Choose { card, chosen: card },
        ReviewAction::Edit {
            card,
            text: "glycosylated".into(),
        },
        ReviewAction::KeepAsHeard(card),
    ];
    let notices: Vec<Option<String>> = actions
        .into_iter()
        .map(|action| {
            data.act(action);
            data.notice.clone()
        })
        .collect();
    let refused = "the change couldn't be saved: clean-up is still running: wait for it to finish";
    assert_eq!(notices, vec![Some(refused.to_owned()); 5]);
    assert_eq!(
        (fixture.numbers(), fixture.pairs(), fixture.reviews()),
        (vec![0, 1], vec![], vec![None, None, None])
    );
    data.act(ReviewAction::Play(card));
    assert_eq!(asked.borrow().len(), 1);
}

/// A moment playing stops once its card closes, here hidden by the Terms
/// tab, and not while the card is still shown.
#[test]
fn a_moment_stops_once_its_card_closes() {
    let fixture = Fixture::placed("play-stops");
    let player = FakePlayer::default();
    let stops = Rc::clone(&player.stops);
    let mut data = fixture.data(player);
    let mut page = Review::new(ReviewHeader::default(), Theme::default());
    data.refresh(&mut page);
    // The fix, then the unresolved word, whose card opens.
    press(&mut page, KeyCode::Char(']'));
    press(&mut page, KeyCode::Char(']'));
    assert_eq!(page.shown_card(), Some(fixture.correction(1)));
    data.act(ReviewAction::Play(fixture.correction(1)));
    data.refresh(&mut page);
    let while_shown = *stops.borrow();
    press(&mut page, KeyCode::Tab);
    data.refresh(&mut page);
    data.refresh(&mut page);
    assert_eq!([while_shown, *stops.borrow()], [0, 1]);
}

/// A card's best match names the alias the heard words match, and the
/// first alias when none does.
#[test]
fn a_cards_best_match_names_the_alias_heard() {
    let fixture = Fixture::placed("card-alias-heard");
    let mut data = fixture.data(FakePlayer::default());
    let why = |data: &Data<'_>| data.read().unwrap().cards[0].candidates[0].why.clone();
    let key = ("pharmacy".to_owned(), "glycated".to_owned());
    data.aliases = Some(Aliases::from([(
        key.clone(),
        vec!["gly kated".to_owned(), "Glycate".to_owned()],
    )]));
    let matched = why(&data);
    data.aliases = Some(Aliases::from([(
        key,
        vec!["gly kated".to_owned(), "glicate".to_owned()],
    )]));
    assert_eq!(
        [matched, why(&data)],
        [
            Some("sounds like “Glycate” · pharmacy".to_owned()),
            Some("sounds like “gly kated” · pharmacy".to_owned()),
        ]
    );
}

/// Only a clean-up run that is going counts as running: one waiting for a
/// decider may wait for ever, and mustn't hold every choice back.
#[test]
fn only_a_clean_up_run_going_holds_choices_back() {
    use nota_store::{JobState, Wait};
    let states = [
        (JobState::Running, true),
        (JobState::Retrying("offline".into()), true),
        (JobState::Waiting(Some(Wait::Decider)), false),
        (JobState::Waiting(None), false),
        (JobState::Done, false),
        (JobState::Failed("broke".into()), false),
    ];
    let seen: Vec<bool> = states.iter().map(|(state, _)| runs_now(state)).collect();
    let want: Vec<bool> = states.iter().map(|(_, running)| *running).collect();
    assert_eq!(seen, want);
}

/// A clean-up the store finds running when Review comes to write is said
/// as Review's own check says it, so the user sees one message for both.
#[test]
fn a_clean_up_the_store_finds_running_is_reviews_message() {
    let unsaved = Unsaved::from(StoreError::CleanUpRunning(SessionId::new(4)));
    assert!(matches!(unsaved, Unsaved::CleanUpRunning), "{unsaved:?}");
    let other = Unsaved::from(StoreError::NoSession(SessionId::new(4)));
    assert!(
        matches!(other, Unsaved::Store(StoreError::NoSession(id)) if id == SessionId::new(4)),
        "{other:?}"
    );
}

/// The cards' aliases come from the session's own packs, as installed:
/// each term that has aliases, under its pack's name, and none for a term
/// without.
#[test]
fn the_aliases_are_read_from_the_sessions_packs() {
    let fixture = Fixture::new("aliases");
    let pack = pharmacy_pack("glycated\tgly kated\tglycate\nmetformin");
    // Only the packs the session recorded give it aliases.
    fixture
        .library
        .db()
        .with(|db| db.record_session_packs(fixture.id, &[pack.pack_ref()]))
        .unwrap();
    assert_eq!(
        read_aliases(&fixture.library, fixture.id, Ok(vec![pack])),
        Some(Aliases::from([(
            ("pharmacy".to_owned(), "glycated".to_owned()),
            vec!["gly kated".to_owned(), "glycate".to_owned()],
        )]))
    );
}

/// The session is read again once [`REFRESH`] has passed since the last
/// read, and not before.
#[test]
fn the_session_is_read_again_once_a_refresh_has_passed() {
    let fixture = Fixture::placed("refresh-due");
    let fake = Arc::new(FakeClock::new(SessionTime::ZERO));
    let clock: Arc<dyn Clock> = Arc::clone(&fake) as Arc<dyn Clock>;
    let mut data = fixture.data(FakePlayer::default());
    data.clock = &clock;
    let mut page = Review::new(ReviewHeader::default(), Theme::default());
    let mut read_at = |by: Duration| {
        fake.advance(by);
        data.refresh(&mut page);
        data.at
    };
    let half = REFRESH / 2;
    // Half a refresh is too soon; the second half makes it exactly due.
    assert_eq!(
        [read_at(Duration::ZERO), read_at(half), read_at(half)],
        [
            Some(SessionTime::ZERO),
            Some(SessionTime::ZERO),
            Some(secs(1))
        ]
    );
}

/// The notices `page` draws above its panel, as drawn on a screen narrow
/// enough to show one panel.
fn drawn_notices(page: &mut Review) -> Vec<String> {
    let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
    terminal.draw(|frame| page.draw(frame)).unwrap();
    let buf = terminal.backend().buffer();
    (0..buf.area.height)
        .map(|y| {
            (0..buf.area.width)
                .map(|x| buf[(x, y)].symbol())
                .collect::<String>()
        })
        .map(|row| row.trim_matches(|c| c == '│' || c == ' ').to_owned())
        .filter(|row| row.starts_with("! "))
        .collect()
}

/// A notice that's new is given to the page, which draws it above the
/// panel.
#[test]
fn a_new_notice_is_drawn_on_the_page() {
    let fixture = Fixture::placed("notice-drawn");
    let mut data = fixture.data(FakePlayer::default());
    let mut page = Review::new(ReviewHeader::default(), Theme::no_color());
    data.act(ReviewAction::Accept(CorrectionId::new(999)));
    // The refresh after the action is what hands its notice to the page.
    data.refresh(&mut page);
    assert_eq!(
        drawn_notices(&mut page),
        ["! the change couldn't be saved: that correction isn't in this session"]
    );
}

/// A store error that stops a change is kept as the change's source.
#[test]
fn a_store_error_is_the_source_of_the_unsaved_change() {
    let id = SessionId::new(4);
    let unsaved = Unsaved::Store(StoreError::NoSession(id));
    let source = std::error::Error::source(&unsaved).and_then(|e| e.downcast_ref::<StoreError>());
    assert!(
        matches!(source, Some(StoreError::NoSession(at)) if *at == id),
        "{source:?}"
    );
}

/// A chunk with no text has no line in the text, so the chunks after it
/// keep the index of their own line.
#[test]
fn a_chunk_without_text_takes_no_line() {
    let silent = FinalLine {
        heard: final_text(5, SECOND),
        text: None,
        ..line_with(Vec::new(), SECOND)
    };
    let last = FinalLine {
        heard: final_text(10, "and again"),
        ..line_with(Vec::new(), "and again")
    };
    let lines = [line_with(Vec::new(), FIRST), silent, last];
    let placed: Vec<(ChunkKey, Option<usize>)> = view::chunks(&lines)
        .iter()
        .map(|(key, placed)| (*key, placed.index))
        .collect();
    assert_eq!(
        placed,
        [(chunk(0), Some(0)), (chunk(5), None), (chunk(10), Some(1))]
    );
}

/// A card names its own term on Terms while another term accepted on its
/// words reads there: only a word typed for the card replaces its term.
#[test]
fn a_card_keeps_its_term_while_another_term_reads_there() {
    let fixture = Fixture::placed("terms-typed");
    let mut data = fixture.data(FakePlayer::default());
    // Glycerin is accepted from Terms on the card's words: the text reads
    // it now, but nobody typed it for the card.
    data.act(ReviewAction::Accept(fixture.correction(2)));
    let view = data.read().unwrap();
    let terms: Vec<&str> = view.terms.iter().map(|row| row.term.as_str()).collect();
    assert_eq!(terms, ["metformin", "glycated", "glycerin"]);
}

/// A fix that leaves nothing in place of its words reads as plain text,
/// even when a proposal names it: there's no word to show as a fix.
#[test]
fn a_named_change_with_no_text_is_plain() {
    let fixture = Fixture::placed("named-empty");
    // The fixture's first proposal is on exactly these words of chunk 0.
    let line = line_with(vec![applied_change(span(2, 3), "")], "take the daily");
    assert_eq!(
        pieces(&line, &fixture.proposals(), &[]),
        [Piece::Plain("take the daily".into())]
    );
}

/// A card whose words no fix covers is still to check on Terms, not
/// superseded.
#[test]
fn an_uncovered_card_is_to_check_on_terms() {
    let fixture = Fixture::placed("terms-to-check");
    let view = fixture.data(FakePlayer::default()).read().unwrap();
    let outcomes: Vec<(CorrectionId, TermOutcome)> =
        view.terms.iter().map(|row| (row.id, row.outcome)).collect();
    assert_eq!(
        outcomes,
        [
            (fixture.correction(0), TermOutcome::Fixed),
            (fixture.correction(1), TermOutcome::ToCheck),
            (fixture.correction(2), TermOutcome::Rejected),
        ]
    );
}

/// Only the clean-up job running counts as clean-up running: another job
/// running doesn't, and nor does a clean-up waiting.
#[test]
fn only_the_clean_up_job_running_holds_choices_back() {
    let fixture = Fixture::new("clean-up-kinds");
    fixture
        .library
        .db()
        .with(|db| db.finish_recording(fixture.id, None))
        .unwrap();
    let queued = fixture.stored().jobs;
    // The session's jobs with the one of kind `running` running, if any,
    // and the rest waiting.
    let with = |running: Option<JobKind>| -> Vec<Job> {
        queued
            .iter()
            .map(|job| Job {
                state: if Some(job.kind) == running {
                    JobState::Running
                } else {
                    JobState::Waiting(None)
                },
                ..job.clone()
            })
            .collect()
    };
    let cases = [
        (Some(JobKind::FinalPass), false),
        (Some(JobKind::HotwordPass), false),
        (Some(JobKind::CleanUp), true),
        (None, false),
    ];
    let seen: Vec<bool> = cases
        .iter()
        .map(|(running, _)| view::clean_up_running(&with(*running)))
        .collect();
    let want: Vec<bool> = cases.iter().map(|(_, held)| *held).collect();
    assert_eq!(seen, want);
}

/// The wide layout's notes list each note with its time, and leaves the
/// marks out.
#[test]
fn the_notes_list_holds_the_notes_alone() {
    let fixture = Fixture::placed("notes");
    let note = Note::new(secs(START + 2), "ask about the dose").unwrap();
    fixture
        .library
        .db()
        .with(|db| {
            db.add_annotation(
                fixture.id,
                &Annotation::Mark(Mark {
                    at: secs(START + 1),
                }),
            )?;
            db.add_annotation(fixture.id, &Annotation::Note(note))
        })
        .unwrap();
    let view = fixture.data(FakePlayer::default()).read().unwrap();
    assert_eq!(
        view.notes,
        [NoteLine {
            at: secs(START + 2),
            text: "ask about the dose".to_owned(),
        }]
    );
}

/// Adds `happened` to `fixture`'s timeline at `at` seconds into the
/// session, about `track` (`None` for an event about no track, such as
/// the transcriber's state).
fn add_event(fixture: &Fixture, at: u64, track: Option<TrackId>, happened: Happened) {
    let event = TimelineEvent {
        at: secs(at),
        track,
        happened,
    };
    fixture
        .library
        .db()
        .with(|db| db.add_event(fixture.id, &event))
        .unwrap();
}

/// `items` in one fixed order, so two lists holding the same items compare
/// equal whatever order the band put them in.
fn sorted(items: &[BandItem]) -> Vec<BandItem> {
    let mut items = items.to_vec();
    items.sort_by_key(|item| format!("{item:?}"));
    items
}

/// The band shows the session's marks, notes, gaps and changes (a device
/// change, a warning raised), and leaves out a warning cleared and the
/// transcriber's state.
#[test]
fn the_band_holds_the_marks_notes_gaps_and_changes() {
    let fixture = Fixture::placed("band-items");
    let note = Note::new(secs(START + 2), "ask about the dose").unwrap();
    fixture
        .library
        .db()
        .with(|db| {
            db.add_annotation(
                fixture.id,
                &Annotation::Mark(Mark {
                    at: secs(START + 1),
                }),
            )?;
            db.add_annotation(fixture.id, &Annotation::Note(note))
        })
        .unwrap();
    let mic = Some(MIC);
    let gap = Happened::Gap {
        until: secs(START + 4),
    };
    add_event(&fixture, START + 3, mic, gap);
    add_event(
        &fixture,
        START + 5,
        mic,
        Happened::Device(DeviceChange::Lost),
    );
    add_event(&fixture, START + 6, mic, Happened::Raised(Cause::Stalled));
    add_event(&fixture, START + 7, mic, Happened::Cleared(Cause::Stalled));
    // The recorder stores the transcriber's state about no track.
    add_event(
        &fixture,
        START + 8,
        None,
        Happened::Engine(EngineState::Online),
    );
    let view = fixture.data(FakePlayer::default()).read().unwrap();
    // The band draws its items in any order, so both lists are sorted.
    assert_eq!(
        sorted(&view.band.items),
        sorted(&[
            BandItem::Mark(secs(START + 1)),
            BandItem::Note(secs(START + 2)),
            BandItem::Gap(secs(START + 3), secs(START + 4)),
            BandItem::Change(secs(START + 5)),
            BandItem::Change(secs(START + 6)),
        ])
    );
}

/// The band is as long as Home says the session is, and without that as
/// far as the text reaches.
#[test]
fn the_band_is_as_long_as_home_says_else_as_the_text() {
    let fixture = Fixture::placed("band-length");
    let mut data = fixture.data(FakePlayer::default());
    // The text's last word ends nine seconds after the audio starts.
    let from_text = data.read().unwrap().band;
    data.length = Some(Duration::from_secs(60));
    let from_home = data.read().unwrap().band;
    assert_eq!(
        [from_text, from_home],
        [
            ReviewBand {
                length: secs(START + 9),
                items: Vec::new(),
            },
            ReviewBand {
                length: secs(60),
                items: Vec::new(),
            },
        ]
    );
}

/// Each line shows a mark when one falls in its time, though a note does
/// too, and a note when only a note does.
#[test]
fn a_line_shows_its_mark_else_its_note() {
    let fixture = Fixture::placed("markers");
    let early = Note::new(secs(START + 1), "a word on the dose").unwrap();
    let late = Note::new(secs(START + 7), "check the label").unwrap();
    fixture
        .library
        .db()
        .with(|db| {
            // The first line holds only a note; the second a note and a
            // mark, so the mark has to win over it.
            db.add_annotation(fixture.id, &Annotation::Note(early))?;
            db.add_annotation(fixture.id, &Annotation::Note(late))?;
            db.add_annotation(
                fixture.id,
                &Annotation::Mark(Mark {
                    at: secs(START + 8),
                }),
            )
        })
        .unwrap();
    let view = fixture.data(FakePlayer::default()).read().unwrap();
    let markers: Vec<Option<Marker>> = view.text.lines.iter().map(|l| l.marker).collect();
    assert_eq!(markers, [Some(Marker::Note), Some(Marker::Mark)]);
}

/// A card offers only the proposals on its own words of its own chunk:
/// not one on other words of the chunk, nor one on the same words of
/// another chunk.
#[test]
fn a_card_offers_only_proposals_on_its_chunk_and_its_words() {
    let fixture = Fixture::placed("card-candidates-elsewhere");
    // Each matches the card on one of chunk and words, so only both checks
    // together leave it out.
    fixture.add(&[
        proposal(chunk(5), span(1, 1), ("the", "glyburide"), refused()),
        proposal(chunk(0), span(2, 2), ("met", "glycol"), refused()),
    ]);
    let view = fixture.data(FakePlayer::default()).read().unwrap();
    let terms: Vec<&str> = view.cards[0]
        .candidates
        .iter()
        .map(|c| c.term.as_str())
        .collect();
    assert_eq!(terms, ["glycated", "glycerin"]);
}

/// The session with a card on "glycate" that writes `replacement` through
/// `term`.
fn card_writing(name: &str, term: &str, replacement: &str) -> Fixture {
    let fixture = Fixture::new(name);
    let mut card = proposal(chunk(5), span(2, 2), ("glycate", term), refused());
    card.proposed.replacement = replacement.to_owned();
    fixture.add(&[card]);
    fixture.place(&Placing {
        cards: fixture.ids(),
        ..Placing::default()
    });
    fixture
}

/// A card and its row on Terms show the plural the fix writes, and
/// accepting it writes that, learning the term as it's listed.
#[test]
fn a_card_shows_the_plural_it_writes() {
    let fixture = card_writing("plural-card", "phylogeny", "phylogenies,");
    let mut data = fixture.data(FakePlayer::default());
    let view = data.read().unwrap();
    assert_eq!(view.cards[0].candidates[0].term, "phylogenies");
    assert_eq!(view.terms[0].term, "phylogenies");
    data.act(ReviewAction::Accept(fixture.correction(0)));
    assert_eq!(data.notice, None);
    assert_eq!(fixture.text_at(1)[1], "check the phylogenies, today");
    assert_eq!(data.read().unwrap().terms[0].term, "phylogenies");
    assert_eq!(
        fixture.pairs(),
        [pair("glycate", "phylogeny", Verdict::Accepted)]
    );
}

/// A word typed on a card that writes a plural replaces the whole plural,
/// and undoing it rejects the word as it was typed.
#[test]
fn a_word_typed_over_a_plural_replaces_all_of_it() {
    let fixture = card_writing("plural-edit", "priapulid", "(priapulids,");
    let mut data = fixture.data(FakePlayer::default());
    let card = fixture.correction(0);
    data.act(ReviewAction::Edit {
        card,
        text: "priapulans".into(),
    });
    assert_eq!(fixture.text_at(1)[1], "check the (priapulans, today");
    data.act(ReviewAction::Undo(card));
    assert_eq!(data.notice, None);
    assert_eq!(
        fixture.pairs(),
        [
            pair("glycate", "priapulans", Verdict::Accepted),
            pair("glycate", "priapulans", Verdict::Rejected),
        ]
    );
}

/// Typing out the plural a card offers is accepting it: the term is learned
/// as it's listed, and undoing it rejects the same pair.
#[test]
fn typing_the_plural_a_card_offers_accepts_it() {
    let fixture = card_writing("plural-typed", "phylogeny", "phylogenies");
    let mut data = fixture.data(FakePlayer::default());
    let card = fixture.correction(0);
    data.act(ReviewAction::Edit {
        card,
        text: "phylogenies".into(),
    });
    data.act(ReviewAction::Undo(card));
    assert_eq!(data.notice, None);
    assert_eq!(
        fixture.pairs(),
        [
            pair("glycate", "phylogeny", Verdict::Accepted),
            pair("glycate", "phylogeny", Verdict::Rejected),
        ]
    );
}

/// A card shows the text it writes where its capitals aren't the term's,
/// and where it writes only a word of the term.
#[test]
fn a_card_shows_the_boosted_words_it_writes() {
    let shown = |name: &str, term: &str, replacement: &str| {
        let fixture = card_writing(name, term, replacement);
        let view = fixture.data(FakePlayer::default()).read().unwrap();
        view.terms[0].term.clone()
    };
    assert_eq!(shown("plural-case", "sampler", "Samplers,"), "Samplers");
    assert_eq!(shown("plural-word", "ankle splint", "splints"), "splints");
}

/// A card that writes words beside its term shows all of them, on the card
/// and on its row on Terms.
#[test]
fn a_card_shows_the_words_it_writes_beside_its_term() {
    let fixture = card_writing("wide-shown", "statins", "statins daily");
    let view = fixture.data(FakePlayer::default()).read().unwrap();
    assert_eq!(view.cards[0].candidates[0].term, "statins daily");
    assert_eq!(view.terms[0].term, "statins daily");
}

/// The text the second chunk reads and the pairs held after `answer`, given
/// the card's correction, on a card that writes `replacement` through
/// `term`.
fn answered(
    name: &str,
    (term, replacement): (&str, &str),
    answer: impl Fn(CorrectionId) -> ReviewAction,
) -> (String, Vec<(String, String, Verdict)>) {
    let fixture = card_writing(name, term, replacement);
    let mut data = fixture.data(FakePlayer::default());
    data.act(answer(fixture.correction(0)));
    assert_eq!(data.notice, None);
    let read = fixture.text_at(1).swap_remove(1);
    (read, fixture.pairs())
}

/// Accepting a card that writes words beside its term writes them and
/// learns nothing, from the card and from Terms: the term alone would lose
/// those words the next time.
#[test]
fn accepting_words_beside_a_term_learns_nothing() {
    let wide = ("statins", "statins daily");
    let written = ("check the statins daily today".to_owned(), vec![]);
    let from_card = answered("wide-choose", wide, |card| ReviewAction::Choose {
        card,
        chosen: card,
    });
    assert_eq!(from_card, written);
    let from_terms = answered("wide-accept", wide, ReviewAction::Accept);
    assert_eq!(from_terms, written);
}

/// Accepting a text teaches its term when it's the term but for case,
/// punctuation, spacing or a plural, and nothing when a letter stands
/// beside the term or only a word of it is written.
#[test]
fn only_a_text_that_is_the_term_teaches_it() {
    let teaches = [
        ("statin", "Statin."),
        ("statin", "\u{2018}statins\u{2019},"),
        ("NSAID", "NSAIDs"),
        ("phylogeny", "phylogenies"),
        ("GLP-1", "GLP 1"),
        ("beta-blocker", "Beta blockers,"),
    ];
    let nothing = [
        ("statin", "the statin"),
        ("statin", "statin 5"),
        ("statin", "statin-induced"),
        ("Wallace", "Wallace's"),
        ("ankle splint", "splints"),
    ];
    let accept = |(n, pair): (usize, (&str, &str))| {
        answered(&format!("teaches-{n}"), pair, ReviewAction::Accept).1
    };
    for (n, written) in teaches.into_iter().enumerate() {
        assert_eq!(
            accept((n, written)),
            [pair("glycate", written.0, Verdict::Accepted)],
            "{written:?}"
        );
    }
    for (n, written) in nothing.into_iter().enumerate() {
        assert_eq!(accept((n + teaches.len(), written)), [], "{written:?}");
    }
}

/// A word typed on a card that writes words beside its term replaces all the
/// card shows, and is learned as it was typed; undoing it rejects the same.
#[test]
fn a_word_typed_over_words_beside_a_term_replaces_them() {
    let fixture = card_writing("wide-edit", "statins", "statins daily");
    let mut data = fixture.data(FakePlayer::default());
    let card = fixture.correction(0);
    data.act(ReviewAction::Edit {
        card,
        text: "statins weekly".into(),
    });
    assert_eq!(fixture.text_at(1)[1], "check the statins weekly today");
    data.act(ReviewAction::Undo(card));
    assert_eq!(data.notice, None);
    assert_eq!(
        fixture.pairs(),
        [
            pair("glycate", "statins weekly", Verdict::Accepted),
            pair("glycate", "statins weekly", Verdict::Rejected),
        ]
    );
}

/// A word typed over a text that keeps the rest of a longer word replaces
/// all of it, and teaches nothing: the words heard are only part of what it
/// replaced.
#[test]
fn a_word_typed_over_the_rest_of_a_longer_word_teaches_nothing() {
    let fixture = Fixture::new("wide-part");
    let mut card = proposal(chunk(5), span(2, 2), ("gly", "glu"), refused());
    card.proposed.replacement = "glucate".to_owned();
    fixture.add(&[card]);
    fixture.place(&Placing {
        cards: fixture.ids(),
        ..Placing::default()
    });
    let mut data = fixture.data(FakePlayer::default());
    data.act(ReviewAction::Edit {
        card: fixture.correction(0),
        text: "gluconate".into(),
    });
    assert_eq!(data.notice, None);
    assert_eq!(fixture.text_at(1)[1], "check the gluconate today");
    assert_eq!(fixture.pairs(), []);
}

/// Typing out all that a card shows accepts it, so it learns nothing where
/// there are words beside the term.
#[test]
fn typing_the_words_a_card_shows_accepts_it() {
    let wide = ("statins", "statins daily");
    let typed = answered("wide-typed", wide, |card| ReviewAction::Edit {
        card,
        text: "statins daily".into(),
    });
    assert_eq!(typed, ("check the statins daily today".to_owned(), vec![]));
}

/// Undoing a text with words beside its term still rejects the term, so the
/// fix isn't offered for those words again.
#[test]
fn undoing_words_beside_a_term_rejects_the_term() {
    let fixture = card_writing("wide-undo", "statins", "statins daily");
    let mut data = fixture.data(FakePlayer::default());
    let card = fixture.correction(0);
    data.act(ReviewAction::Accept(card));
    data.act(ReviewAction::Undo(card));
    assert_eq!(data.notice, None);
    assert_eq!(fixture.text_at(2)[1], SECOND);
    assert_eq!(
        fixture.pairs(),
        [pair("glycate", "statins", Verdict::Rejected)]
    );
}

/// Choosing a candidate that writes words beside its term learns nothing
/// for it, and still rejects the card's own term.
#[test]
fn choosing_words_beside_a_term_rejects_only_the_card() {
    let fixture = Fixture::new("wide-chosen");
    let on = (chunk(5), span(2, 2));
    let mut wide = proposal(on.0, on.1, ("glycate", "statins"), refused());
    wide.proposed.replacement = "statins daily".to_owned();
    fixture.add(&[
        proposal(on.0, on.1, ("glycate", "glycated"), refused()),
        wide,
    ]);
    fixture.place(&Placing {
        cards: vec![fixture.ids()[0]],
        ..Placing::default()
    });
    let mut data = fixture.data(FakePlayer::default());
    let (card, chosen) = (fixture.correction(0), fixture.correction(1));
    data.act(ReviewAction::Choose { card, chosen });
    assert_eq!(data.notice, None);
    assert_eq!(fixture.text_at(1)[1], "check the statins daily today");
    assert_eq!(
        fixture.pairs(),
        [pair("glycate", "glycated", Verdict::Rejected)]
    );
    assert_eq!(
        fixture.reviews(),
        [Some(Reviewed::Rejected), Some(Reviewed::Accepted)]
    );
}
