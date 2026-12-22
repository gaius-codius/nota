use std::path::PathBuf;

use nota_core::decide::{Place, Probability};
use nota_core::{LogProb, SampleIndex, SampleRange, SessionId, TrackId};
use nota_store::{
    ChunkKey, DecidedBy, FinalLine, FinalText, FinalWord, Found, HeardBy, NewProposal, NewSession,
    Origin, ProposalId, Proposed, Refusal, Reviewed, RevisionNumber, Store, WordSpan,
};

use super::*;

/// A fresh directory under the system temp dir, removed when dropped.
struct TestDir(PathBuf);

impl TestDir {
    #[expect(
        clippy::disallowed_methods,
        reason = "test scaffolding outside the recorder's write path"
    )]
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("nota-cards-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }
}

impl Drop for TestDir {
    #[expect(
        clippy::disallowed_methods,
        reason = "test scaffolding outside the recorder's write path"
    )]
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

const SESSION: SessionId = SessionId::new(1);
/// How many words the one chunk has.
const WORDS: u32 = 20;

/// The chunk every proposal here is in.
fn chunk() -> ChunkKey {
    ChunkKey {
        track: TrackId::new(0),
        start: SampleIndex::new(0),
    }
}

/// A library whose session has one chunk of [`WORDS`] words.
fn library(name: &str) -> (TestDir, Store) {
    let dir = TestDir::new(name);
    let mut store = Store::open(&dir.0.join("library.db")).unwrap();
    store.create_session(&NewSession::bare(SESSION)).unwrap();
    let range =
        |a: u64, b: u64| SampleRange::new(SampleIndex::new(a), SampleIndex::new(b)).unwrap();
    let text = FinalText {
        track: TrackId::new(0),
        range: range(0, u64::from(WORDS) * 100),
        text: Some("w".repeat(usize::try_from(WORDS).unwrap())),
        words: (0..u64::from(WORDS))
            .map(|i| FinalWord {
                text: format!("w{i}"),
                range: range(i * 100, i * 100 + 100),
                log_prob: None,
            })
            .collect(),
        heard_by: HeardBy {
            engine: "e".to_owned(),
            model: "m".to_owned(),
        },
    };
    store
        .add_final_text(SESSION, TrackId::new(0), text.range.end(), &[text])
        .unwrap();
    (dir, store)
}

/// A yes the gate refused, on word `word`, with these signals.
fn refused(
    word: u32,
    term: &str,
    yes: Option<f64>,
    log_prob: Option<f32>,
    similarity: Option<f64>,
) -> NewProposal {
    let words = WordSpan::new(word, word).unwrap();
    NewProposal {
        proposed: Proposed {
            chunk: chunk(),
            words,
            offered: words,
            heard: format!("w{word}"),
            term: term.to_owned(),
            replacement: term.to_owned(),
            origin: Origin::Learned,
            found: Found::Alias,
            decided_by: DecidedBy {
                name: "fake".to_owned(),
                model: "m".to_owned(),
                place: Place::Local,
            },
            log_prob: log_prob.and_then(LogProb::new),
            thresholds: String::new(),
        },
        decided: Decided::Refused {
            yes: yes.and_then(Probability::new),
            rule: Refusal::Dissimilar,
            similarity,
        },
    }
}

/// An applied fix of words `first` to `last`, reading `text`.
fn applied(first: u32, last: u32, text: &str) -> NewProposal {
    let mut p = refused(first, text, None, None, None);
    p.proposed.words = WordSpan::new(first, last).unwrap();
    p.proposed.replacement = text.to_owned();
    p.decided = Decided::Applied {
        yes: None,
        similarity: 0.9,
    };
    p
}

/// Each to-rank proposal's term that can be a card, best first.
fn terms(proposals: &[Proposal]) -> Vec<String> {
    to_rank(
        proposals,
        &applied_fixes(proposals, &Settled::default()),
        &Text::new(&[], &[]),
    )
    .0
    .iter()
    .map(|p| p.proposed.term.clone())
    .collect()
}

/// One card per five minutes of final text, rounded up.
#[test]
fn a_card_is_allowed_per_five_minutes_rounded_up() {
    let minutes = |m: u64| Duration::from_secs(m * 60);
    assert_eq!(card_cap(Duration::ZERO), 0);
    assert_eq!(card_cap(Duration::from_secs(1)), 1);
    assert_eq!(card_cap(minutes(5)), 1);
    assert_eq!(card_cap(minutes(5) + Duration::from_nanos(1)), 2);
    assert_eq!(card_cap(minutes(22)), 5);
    assert_eq!(card_cap(minutes(60)), 12);
}

/// The ranking's keys, each deciding between two proposals equal on the
/// keys before it: the yes probability, then the lowest log-probability,
/// then C1's score, then place in the session, then the term.
#[test]
fn signals_rank_in_order_of_their_keys() {
    let (_dir, mut store) = library("rank-keys");
    let proposals = [
        refused(0, "place-later", Some(0.5), Some(-1.0), Some(0.5)),
        refused(5, "no-probability", None, Some(-9.0), Some(0.9)),
        refused(1, "sure-words", Some(0.5), Some(-0.1), Some(0.9)),
        refused(1, "less-similar", Some(0.5), Some(-1.0), Some(0.4)),
        refused(0, "most-likely", Some(0.9), None, None),
        refused(1, "unknown-words", Some(0.5), None, Some(0.9)),
        refused(0, "a-term-first", Some(0.5), Some(-1.0), Some(0.5)),
        refused(1, "unsure-words", Some(0.5), Some(-3.0), Some(0.1)),
    ];
    store.add_proposals(SESSION, &proposals).unwrap();
    assert_eq!(
        terms(&store.proposals(SESSION).unwrap()),
        [
            "most-likely",
            "unsure-words",
            "a-term-first",
            "place-later",
            "less-similar",
            "sure-words",
            "unknown-words",
            "no-probability",
        ]
    );
}

/// Acceptance: the ranking is stable. The same proposals stored in
/// another order rank the same, and so give the same cards.
#[test]
fn the_ranking_is_stable_whatever_the_order() {
    let signals: Vec<NewProposal> = (0..WORDS)
        .map(|w| {
            let p = f64::from(w % 4) / 4.0;
            let log_prob = (w % 3 != 0).then(|| -f32::from(u8::try_from(w % 5).unwrap()));
            refused(w, &format!("t{w}"), Some(p), log_prob, Some(0.5))
        })
        .collect();
    let (_a, mut forwards) = library("stable-forwards");
    forwards.add_proposals(SESSION, &signals).unwrap();
    let mut backwards_signals = signals.clone();
    backwards_signals.reverse();
    let (_b, mut backwards) = library("stable-backwards");
    backwards
        .add_proposals(SESSION, &backwards_signals)
        .unwrap();
    let forwards = forwards.proposals(SESSION).unwrap();
    let backwards = backwards.proposals(SESSION).unwrap();
    assert_eq!(terms(&forwards), terms(&backwards));
    let cards = |proposals: &[Proposal]| -> Vec<String> {
        let placing = placing(proposals, CARD_EVERY * 3, &[]);
        proposals
            .iter()
            .filter(|p| placing.cards.contains(&p.id))
            .map(|p| p.proposed.term.clone())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect()
    };
    // The likeliest yeses are words 3, 7, 11, 15 and 19; 3 and 15 have no
    // log-probability, and of the rest 19's words are least sure, then 7's,
    // then 11's. Three times `CARD_EVERY` allows three cards.
    assert_eq!(cards(&forwards), ["t11", "t19", "t7"]); // check-bound
    assert_eq!(cards(&forwards), cards(&backwards));
}

/// Cards already shown count against the cap: a run places only what's
/// left, and the rest go over it.
#[test]
fn cards_shown_already_count_against_the_cap() {
    let (_dir, mut store) = library("cap-shown");
    store
        .add_proposals(
            SESSION,
            &[
                refused(0, "shown", Some(0.9), None, None),
                refused(1, "next", Some(0.8), None, None),
                refused(2, "last", Some(0.7), None, None),
            ],
        )
        .unwrap();
    let first = store.proposals(SESSION).unwrap();
    let shown = Placing {
        cards: vec![first[0].id],
        ..Placing::default()
    };
    store.place_proposals(SESSION, &shown).unwrap();
    let after = store.proposals(SESSION).unwrap();
    let placing = placing(&after, CARD_EVERY * 2, &[]);
    assert_eq!(placing.cards, [after[1].id]);
    assert_eq!(placing.over_cap, [after[2].id]);
    // With the cap spent, everything left is over it.
    let spent = super::placing(&after, CARD_EVERY, &[]);
    assert_eq!(spent.cards, []);
    assert_eq!(spent.over_cap, [after[1].id, after[2].id]);
}

/// Applied fixes not yet written become changes, one per run of words:
/// two fixes merged into one change carry the same words and text.
#[test]
fn applied_fixes_become_one_change_per_run_of_words() {
    let (_dir, mut store) = library("changes");
    store
        .add_proposals(
            SESSION,
            &[
                applied(2, 2, "follow-on"),
                applied(2, 2, "follow-on"),
                applied(4, 5, "amlodipine"),
            ],
        )
        .unwrap();
    let proposals = store.proposals(SESSION).unwrap();
    let placing = placing(&proposals, Duration::ZERO, &[]);
    assert_eq!(
        placing.applied,
        proposals.iter().map(|p| p.id).collect::<Vec<_>>()
    );
    let changes: Vec<(WordSpan, &str)> = placing
        .changes
        .iter()
        .map(|c| (c.words, c.text.as_str()))
        .collect();
    assert_eq!(
        changes,
        [
            (WordSpan::new(2, 2).unwrap(), "follow-on"),
            (WordSpan::new(4, 5).unwrap(), "amlodipine")
        ]
    );
    // Once written, they aren't written again.
    store.place_proposals(SESSION, &placing).unwrap();
    let again = super::placing(&store.proposals(SESSION).unwrap(), Duration::ZERO, &[]);
    assert_eq!(again, Placing::default());
    assert_eq!(
        store.revisions(SESSION).unwrap(),
        [RevisionNumber::FINAL, store.revisions(SESSION).unwrap()[1]]
    );
}

/// Acceptance: a refused yes on words an applied fix changed is no card
/// and takes no place under the cap, and is stored as refused; a yes on
/// other words is ranked and capped as before.
#[test]
fn a_yes_on_words_a_fix_changed_is_no_card() {
    let (_dir, mut store) = library("changed-words");
    store
        .add_proposals(
            SESSION,
            &[
                applied(4, 5, "glycated haemoglobin"),
                refused(5, "glycate", Some(0.9), None, None),
                refused(8, "next", Some(0.8), None, None),
                refused(9, "last", Some(0.7), None, None),
            ],
        )
        .unwrap();
    let proposals = store.proposals(SESSION).unwrap();
    let [fix, changed, next, last] = [0, 1, 2, 3].map(|i| proposals[i].id);
    assert_eq!(terms(&proposals), ["next", "last"]);
    // `CARD_EVERY` allows one card: the best yes on words no fix changed.
    let placing = placing(&proposals, CARD_EVERY, &[]);
    assert_eq!(placing.cards, [next]);
    assert_eq!(placing.over_cap, [last, changed]);
    assert_eq!(placing.applied, [fix]);
    store.place_proposals(SESSION, &placing).unwrap();
    let stored = store.proposals(SESSION).unwrap();
    assert_eq!(stored[1].outcome, Outcome::OverCap);
    assert!(matches!(stored[1].decided, Decided::Refused { .. }));
    assert_eq!(stored[2].outcome, Outcome::Card);
}

/// A yes refused for reading words twice is no card and takes no place
/// under the cap, though no fix changed its words: its card would offer
/// the doubled reading.
#[test]
fn a_yes_that_reads_words_twice_is_no_card() {
    let (_dir, mut store) = library("reads-twice");
    let mut twice = refused(3, "type 2 diabetes", Some(0.9), None, None);
    twice.decided = Decided::Refused {
        yes: Probability::new(0.9),
        rule: Refusal::ReadsTwice,
        similarity: None,
    };
    store
        .add_proposals(
            SESSION,
            &[
                applied(2, 2, "type"),
                twice,
                refused(8, "next", Some(0.8), None, None),
            ],
        )
        .unwrap();
    let proposals = store.proposals(SESSION).unwrap();
    let [fix, twice, next] = [0, 1, 2].map(|i| proposals[i].id);
    assert_eq!(terms(&proposals), ["next"]);
    let placing = placing(&proposals, CARD_EVERY, &[]);
    assert_eq!(placing.cards, [next]);
    assert_eq!(placing.over_cap, [twice]);
    assert_eq!(placing.applied, [fix]);
}

/// A yes refused because its words hold the term is no card and takes no
/// place under the cap: its card would offer to lose the plural.
#[test]
fn a_yes_on_a_term_heard_already_is_no_card() {
    let (_dir, mut store) = library("term-heard");
    let mut there = refused(3, "dinosaur", Some(0.9), None, None);
    there.decided = Decided::Refused {
        yes: Probability::new(0.9),
        rule: Refusal::TermHeard,
        similarity: Some(0.94),
    };
    store
        .add_proposals(SESSION, &[there, refused(8, "next", Some(0.8), None, None)])
        .unwrap();
    let proposals = store.proposals(SESSION).unwrap();
    let placing = placing(&proposals, CARD_EVERY, &[]);
    // The cap is one card, which the lower-ranked yes takes.
    assert_eq!(placing.cards, [proposals[1].id]);
    assert_eq!(placing.over_cap, [proposals[0].id]);
}

/// `p`, on words `first` to `last`.
fn on(mut p: NewProposal, first: u32, last: u32) -> NewProposal {
    p.proposed.words = WordSpan::new(first, last).unwrap();
    p.proposed.offered = p.proposed.words;
    p
}

/// Of refused yeses on overlapping words only the best is a card, though
/// there's room for more. One clear of every card is a card too, even if
/// it overlaps one left out.
#[test]
fn overlapping_yeses_make_one_card() {
    let (_dir, mut store) = library("one-place");
    store
        .add_proposals(
            SESSION,
            &[
                on(refused(4, "middle", Some(0.8), None, None), 4, 5),
                on(refused(3, "best", Some(0.9), None, None), 3, 4),
                on(refused(5, "clear", Some(0.7), None, None), 5, 6),
            ],
        )
        .unwrap();
    let proposals = store.proposals(SESSION).unwrap();
    let [middle, best, clear] = [0, 1, 2].map(|i| proposals[i].id);
    let placing = placing(&proposals, CARD_EVERY * 3, &[]);
    assert_eq!(placing.cards, [best, clear]);
    assert_eq!(placing.over_cap, [middle]);
}

/// A card already shown keeps its words from a later, better yes; the same
/// words in another chunk are another place.
#[test]
fn a_yes_on_a_shown_cards_words_is_no_card() {
    let (_dir, mut store) = library("shown-place");
    store
        .add_proposals(
            SESSION,
            &[
                refused(4, "shown", Some(0.5), None, None),
                on(refused(4, "same", Some(0.9), None, None), 4, 5),
                refused(4, "elsewhere", Some(0.8), None, None),
            ],
        )
        .unwrap();
    let mut proposals = store.proposals(SESSION).unwrap();
    proposals[0].outcome = Outcome::Card;
    proposals[2].proposed.chunk.track = TrackId::new(1);
    let placing = placing(&proposals, CARD_EVERY * 3, &[]);
    assert_eq!(placing.cards, [proposals[2].id]);
    assert_eq!(placing.over_cap, [proposals[1].id]);
}

/// Only a shared word leaves a yes out: one on the word just past a fix
/// is ranked.
#[test]
fn a_yes_next_to_a_fix_is_ranked() {
    let (_dir, mut store) = library("next-to-fix");
    store
        .add_proposals(
            SESSION,
            &[
                refused(3, "before", Some(0.9), None, None),
                applied(4, 5, "inhaler"),
                refused(4, "first-word", Some(0.9), None, None),
                refused(6, "after", Some(0.8), None, None),
            ],
        )
        .unwrap();
    assert_eq!(
        terms(&store.proposals(SESSION).unwrap()),
        ["before", "after"]
    );
}

/// A fix in another chunk leaves out no yes on the same word numbers.
#[test]
fn a_fix_in_another_chunk_leaves_no_yes_out() {
    let (_dir, mut store) = library("other-chunk");
    store
        .add_proposals(
            SESSION,
            &[
                applied(4, 5, "inhaler"),
                refused(5, "inhale", Some(0.9), None, None),
            ],
        )
        .unwrap();
    let mut proposals = store.proposals(SESSION).unwrap();
    proposals[0].proposed.chunk = ChunkKey {
        track: TrackId::new(1),
        start: SampleIndex::new(0),
    };
    let placing = placing(&proposals, CARD_EVERY, &[]);
    assert_eq!(placing.cards, [proposals[1].id]);
    assert_eq!(placing.over_cap, []);
}

/// A fix an earlier run wrote still leaves out a later yes on its words.
/// The job offers nothing there, so this keeps the rule from resting on
/// that.
#[test]
fn a_fix_written_by_an_earlier_run_leaves_a_yes_out() {
    let (_dir, mut store) = library("earlier-fix");
    store
        .add_proposals(SESSION, &[applied(4, 5, "inhaler")])
        .unwrap();
    let first = placing(&store.proposals(SESSION).unwrap(), Duration::ZERO, &[]);
    store.place_proposals(SESSION, &first).unwrap();
    store
        .add_proposals(SESSION, &[refused(4, "inhale", Some(0.9), None, None)])
        .unwrap();
    let proposals = store.proposals(SESSION).unwrap();
    assert!(matches!(proposals[0].outcome, Outcome::Applied(Some(_))));
    let placing = placing(&proposals, CARD_EVERY, &[]);
    assert_eq!(placing.cards, []);
    assert_eq!(placing.over_cap, [proposals[1].id]);
}

/// Acceptance (#319): a shown card the user hasn't reviewed, whose words
/// a later run's fix changed, is superseded and stays stored; it takes no
/// place under the cap, so the run's own yes takes the card. A card in
/// another chunk, or on words next to the fix, stays shown.
#[test]
fn a_card_on_words_a_later_fix_changed_is_superseded() {
    let (_dir, mut store) = library("superseded");
    store
        .add_proposals(
            SESSION,
            &[
                refused(5, "glycate", Some(0.9), None, None),
                refused(6, "beside", Some(0.9), None, None),
            ],
        )
        .unwrap();
    let first = placing(&store.proposals(SESSION).unwrap(), CARD_EVERY * 2, &[]);
    store.place_proposals(SESSION, &first).unwrap();
    // A later run applies a fix over the first card's words, and has a
    // yes of its own the gate refused.
    store
        .add_proposals(
            SESSION,
            &[
                applied(4, 5, "glycated haemoglobin"),
                refused(9, "new", Some(0.5), None, None),
            ],
        )
        .unwrap();
    let proposals = store.proposals(SESSION).unwrap();
    let [card, beside, fix, new] = [0, 1, 2, 3].map(|i| proposals[i].id);
    assert_eq!(proposals[0].outcome, Outcome::Card);
    let placing = placing(&proposals, CARD_EVERY * 2, &[]);
    assert_eq!(placing.superseded, [card]);
    assert_eq!(placing.cards, [new]);
    assert_eq!(placing.over_cap, []);
    assert_eq!(placing.applied, [fix]);
    store.place_proposals(SESSION, &placing).unwrap();
    let stored = store.proposals(SESSION).unwrap();
    let outcomes: Vec<(ProposalId, Outcome)> = stored.iter().map(|p| (p.id, p.outcome)).collect();
    assert!(matches!(stored[0].decided, Decided::Refused { .. }));
    assert_eq!(outcomes[0], (card, Outcome::Superseded));
    assert_eq!(outcomes[1], (beside, Outcome::Card));
    assert_eq!(outcomes[3], (new, Outcome::Card));
    // Once superseded, nothing more is placed for it.
    let again = super::placing(&stored, CARD_EVERY * 2, &[]);
    assert_eq!(again, Placing::default());
}

/// A reviewed card stays a card under a fix on its words, and keeps its
/// place under the cap: the user has answered it.
#[test]
fn a_reviewed_card_is_never_superseded() {
    let (_dir, mut store) = library("reviewed-superseded");
    store
        .add_proposals(SESSION, &[refused(5, "glycate", Some(0.9), None, None)])
        .unwrap();
    let first = placing(&store.proposals(SESSION).unwrap(), CARD_EVERY, &[]);
    store.place_proposals(SESSION, &first).unwrap();
    let card = store.proposals(SESSION).unwrap()[0].id;
    store.review_proposal(card, Reviewed::Rejected).unwrap();
    store
        .add_proposals(
            SESSION,
            &[
                applied(4, 5, "glycated haemoglobin"),
                refused(9, "new", Some(0.5), None, None),
            ],
        )
        .unwrap();
    let proposals = store.proposals(SESSION).unwrap();
    let placing = placing(&proposals, CARD_EVERY, &[]);
    assert_eq!(placing.superseded, []);
    assert_eq!(placing.cards, []);
    assert_eq!(placing.over_cap, [proposals[2].id]);
}

/// A card in another chunk from the fix's isn't superseded.
#[test]
fn a_fix_in_another_chunk_supersedes_no_card() {
    let (_dir, mut store) = library("superseded-other-chunk");
    store
        .add_proposals(SESSION, &[refused(5, "inhale", Some(0.9), None, None)])
        .unwrap();
    let first = placing(&store.proposals(SESSION).unwrap(), CARD_EVERY, &[]);
    store.place_proposals(SESSION, &first).unwrap();
    store
        .add_proposals(SESSION, &[applied(4, 5, "inhaler")])
        .unwrap();
    let mut proposals = store.proposals(SESSION).unwrap();
    proposals[1].proposed.chunk = ChunkKey {
        track: TrackId::new(1),
        start: SampleIndex::new(0),
    };
    assert_eq!(placing(&proposals, CARD_EVERY, &[]).superseded, []);
}

/// The chunk `key` of the words of `text`, split at spaces, as a
/// revision with no changes shows it.
fn words_in(key: ChunkKey, text: &str) -> FinalLine {
    let words: Vec<&str> = text.split(' ').collect();
    let at = |n: u64| SampleIndex::new(key.start.get() + n * 100);
    let range = |a: u64, b: u64| SampleRange::new(at(a), at(b)).unwrap();
    FinalLine {
        heard: FinalText {
            track: key.track,
            range: range(0, u64::try_from(words.len()).unwrap()),
            text: Some(text.to_owned()),
            words: (0_u64..)
                .zip(&words)
                .map(|(i, w)| FinalWord {
                    text: (*w).to_owned(),
                    range: range(i, i + 1),
                    log_prob: None,
                })
                .collect(),
            heard_by: HeardBy {
                engine: "e".to_owned(),
                model: "m".to_owned(),
            },
        },
        at: None,
        text: Some(text.to_owned()),
        changes: Vec::new(),
    }
}

/// A second chunk, after [`chunk`] in session order.
fn later_chunk() -> ChunkKey {
    ChunkKey {
        track: TrackId::new(0),
        start: SampleIndex::new(u64::from(WORDS) * 100),
    }
}

/// Acceptance (#333): a shown card the user hasn't reviewed, whose
/// reading a later run's fix beside it would make read words twice
/// ("type" for "tyype" just before "type 2 diabetes"), is superseded and
/// frees its place, so the run's own yes takes the card.
#[test]
fn a_card_a_later_fix_beside_it_would_make_read_twice_is_superseded() {
    let (_dir, mut store) = library("twice-beside");
    let chunks = [words_in(chunk(), "she has tyype two diabetes daily")];
    store
        .add_proposals(SESSION, &[refused(2, "type", Some(0.9), None, None)])
        .unwrap();
    let first = placing(&store.proposals(SESSION).unwrap(), CARD_EVERY, &chunks);
    // Nothing beside it yet: the card is shown.
    assert_eq!(first.cards.len(), 1);
    store.place_proposals(SESSION, &first).unwrap();
    store
        .add_proposals(
            SESSION,
            &[
                applied(3, 4, "type 2 diabetes"),
                refused(5, "new", Some(0.5), None, None),
            ],
        )
        .unwrap();
    let proposals = store.proposals(SESSION).unwrap();
    let [card, fix, new] = [0, 1, 2].map(|i| proposals[i].id);
    let placing = placing(&proposals, CARD_EVERY, &chunks);
    assert_eq!(placing.superseded, [card]);
    assert_eq!(placing.cards, [new]);
    assert_eq!(placing.applied, [fix]);
    store.place_proposals(SESSION, &placing).unwrap();
    assert_eq!(
        store.proposals(SESSION).unwrap()[0].outcome,
        Outcome::Superseded
    );
}

/// Acceptance (#333), the twin: a card whose reading reads nothing twice
/// beside the applied fixes, with a word between them, stays shown.
#[test]
fn a_card_apart_from_a_later_fix_stays_shown() {
    let (_dir, mut store) = library("apart-beside");
    let chunks = [words_in(chunk(), "she has a tyype of two diabetes")];
    store
        .add_proposals(SESSION, &[refused(3, "type", Some(0.9), None, None)])
        .unwrap();
    let first = placing(&store.proposals(SESSION).unwrap(), CARD_EVERY, &chunks);
    store.place_proposals(SESSION, &first).unwrap();
    store
        .add_proposals(SESSION, &[applied(5, 6, "type 2 diabetes")])
        .unwrap();
    let placing = placing(&store.proposals(SESSION).unwrap(), CARD_EVERY, &chunks);
    assert_eq!(placing.superseded, []);
    assert_eq!(placing.cards, []);
}

/// A fix just across a chunk's edge counts too: a card at the end of one
/// chunk is superseded by a fix at the start of the next that it would
/// make read words twice.
#[test]
fn a_card_a_fix_across_the_chunks_edge_would_make_read_twice_is_superseded() {
    let (_dir, mut store) = library("twice-across");
    let chunks = [
        words_in(chunk(), "she has tyype"),
        words_in(later_chunk(), "two diabetes daily"),
    ];
    store
        .add_proposals(SESSION, &[refused(2, "type", Some(0.9), None, None)])
        .unwrap();
    let first = placing(&store.proposals(SESSION).unwrap(), CARD_EVERY, &chunks);
    store.place_proposals(SESSION, &first).unwrap();
    store
        .add_proposals(SESSION, &[applied(0, 1, "type 2 diabetes")])
        .unwrap();
    let mut proposals = store.proposals(SESSION).unwrap();
    proposals[1].proposed.chunk = later_chunk();
    let placing = placing(&proposals, CARD_EVERY, &chunks);
    assert_eq!(placing.superseded, [proposals[0].id]);
    // Read alone, the card's chunk ends at "tyype": nothing to supersede.
    let alone = super::placing(&proposals, CARD_EVERY, &chunks[..1]);
    assert_eq!(alone.superseded, []);
}

/// A refused yes of this run whose reading a fix of the same run beside
/// it would make read words twice is left out before ranking, as one that
/// reads twice is: no card offers the doubled reading.
#[test]
fn a_yes_a_fix_beside_it_would_make_read_twice_is_no_card() {
    let (_dir, mut store) = library("yes-beside");
    let chunks = [words_in(chunk(), "she has tyype two diabetes daily")];
    store
        .add_proposals(
            SESSION,
            &[
                refused(2, "type", Some(0.9), None, None),
                applied(3, 4, "type 2 diabetes"),
                refused(5, "next", Some(0.5), None, None),
            ],
        )
        .unwrap();
    let proposals = store.proposals(SESSION).unwrap();
    let [beside, _, next] = [0, 1, 2].map(|i| proposals[i].id);
    let placing = placing(&proposals, CARD_EVERY, &chunks);
    assert_eq!(placing.cards, [next]);
    assert_eq!(placing.over_cap, [beside]);
}

/// The chunk before counts too: a card opening a chunk is superseded by a
/// fix ending the chunk before it that its reading would repeat.
#[test]
fn a_card_after_a_fix_in_the_chunk_before_that_it_would_repeat_is_superseded() {
    let (_dir, mut store) = library("twice-after-edge");
    let chunks = [
        words_in(chunk(), "she has tyype"),
        words_in(later_chunk(), "two diabetes daily"),
    ];
    store
        .add_proposals(
            SESSION,
            &[
                applied(2, 2, "type"),
                refused(0, "type 2 diabetes", Some(0.9), None, None),
            ],
        )
        .unwrap();
    let mut proposals = store.proposals(SESSION).unwrap();
    // The card opens the later chunk: "two diabetes" read as "type 2
    // diabetes", which reads nothing twice but for the chunk before.
    proposals[1].proposed.chunk = later_chunk();
    proposals[1].proposed.words = WordSpan::new(0, 1).unwrap();
    proposals[1].outcome = Outcome::Card;
    let placing = placing(&proposals, CARD_EVERY, &chunks);
    assert_eq!(placing.superseded, [proposals[1].id]);
    // Read without the chunk before, it stays shown.
    let alone = super::placing(&proposals, CARD_EVERY, &chunks[1..]);
    assert_eq!(alone.superseded, []);
}

/// A card rule 5 can't place is read as reading twice: one over an
/// applied change, and one in a chunk whose changes clash. Neither can be
/// put to the test, so neither is offered.
#[test]
fn a_card_rule_5_cannot_place_reads_twice() {
    let (_dir, mut store) = library("cannot-place");
    let chunks = [words_in(chunk(), "she has tyype two diabetes daily")];
    store
        .add_proposals(
            SESSION,
            &[
                applied(2, 3, "type 2"),
                refused(3, "two", Some(0.9), None, None),
                applied(3, 4, "2 diabetes"),
                refused(5, "daily", Some(0.9), None, None),
            ],
        )
        .unwrap();
    let proposals = store.proposals(SESSION).unwrap();
    let chunks: Vec<Chunk> = chunks.iter().filter_map(chunk_of).collect();
    let fixes: Vec<Change> = applied_fixes(&proposals, &Settled::default())
        .iter()
        .map(|fix| Change {
            chunk: fix.proposed.chunk,
            words: fix.proposed.words,
            text: fix.proposed.replacement.clone(),
        })
        .collect();
    // The changes over words 2-3 and 3-4 share word 3: they clash.
    let clashing = Text::new(&chunks, &fixes);
    assert!(clashing.reads_twice(&proposals[3]));
    // Over word 2-3 alone, a card on word 3 overlaps it.
    let over = Text::new(&chunks, &fixes[..1]);
    assert!(over.reads_twice(&proposals[1]));
    assert!(!over.reads_twice(&proposals[3]));
}

/// The session's text as revision 0 shows it, in `store`.
fn heard_lines(store: &Store) -> Vec<FinalLine> {
    store.revision(SESSION, RevisionNumber::FINAL).unwrap()
}

/// Stores a card on word `word` and answers it "keep as heard", as Review
/// does: a review, and no change to the text.
fn card_kept_as_heard(store: &mut Store, word: u32) {
    store
        .add_proposals(SESSION, &[refused(word, "kept", None, None, None)])
        .unwrap();
    let card = store.proposals(SESSION).unwrap().last().unwrap().id;
    let shown = Placing {
        cards: vec![card],
        ..Placing::default()
    };
    store.place_proposals(SESSION, &shown).unwrap();
    store.review_proposal(card, Reviewed::Rejected).unwrap();
}

/// A fix not yet written that the user's "keep as heard" overrules is
/// dropped, and a refused yes on its words stays off the cards: the user
/// answered those words on Review, though the text shows no change there.
#[test]
fn a_yes_on_an_overruled_fixs_words_is_not_a_card() {
    let (_dir, mut store) = library("overruled-yes");
    card_kept_as_heard(&mut store, 3);
    store
        .add_proposals(
            SESSION,
            &[
                applied(3, 3, "fix"),
                refused(3, "yes", Some(0.9), None, Some(0.8)),
            ],
        )
        .unwrap();
    let proposals = store.proposals(SESSION).unwrap();
    let (fix, yes) = (proposals[1].id, proposals[2].id);
    let placing = placing(&proposals, CARD_EVERY * 2, &heard_lines(&store));
    assert_eq!(placing.dropped, [(fix, Dropped::Overruled)]);
    assert_eq!(placing.cards, []);
    assert_eq!(placing.over_cap, [yes]);
    assert_eq!(placing.applied, []);
    assert_eq!(placing.changes, []);
}

/// Where Review moved the text, the fixes not yet written are put to rule
/// 5 again with real text: two fixes merged into one change share its
/// fate and are both written, and a fix kept is in place for the next, so
/// one that would read "statins" twice after it is dropped.
#[test]
fn fixes_rechecked_after_a_review_read_the_fixes_kept_before_them() {
    let (_dir, mut store) = library("rechecked");
    // A review in the chunk: its text may have moved since the gate.
    card_kept_as_heard(&mut store, 15);
    store
        .add_proposals(
            SESSION,
            &[
                applied(2, 2, "statins"),
                applied(2, 2, "statins"),
                applied(3, 3, "statins daily"),
            ],
        )
        .unwrap();
    let proposals = store.proposals(SESSION).unwrap();
    let (first, second, beside) = (proposals[1].id, proposals[2].id, proposals[3].id);
    let placing = placing(&proposals, CARD_EVERY, &heard_lines(&store));
    assert_eq!(placing.dropped, [(beside, Dropped::ReadsTwice)]);
    assert_eq!(placing.applied, [first, second]);
    let changes: Vec<(WordSpan, &str)> = placing
        .changes
        .iter()
        .map(|c| (c.words, c.text.as_str()))
        .collect();
    assert_eq!(changes, [(WordSpan::new(2, 2).unwrap(), "statins")]);
}

/// Where nothing moved the text since the gate let its fixes through,
/// its verdict stands: the same two fixes are both written, as a run
/// with no Review write between it and its end writes what it applied.
#[test]
fn fixes_nothing_moved_are_written_as_the_gate_let_them_through() {
    let (_dir, mut store) = library("unmoved");
    store
        .add_proposals(
            SESSION,
            &[applied(2, 2, "statins"), applied(3, 3, "statins daily")],
        )
        .unwrap();
    let proposals = store.proposals(SESSION).unwrap();
    let placing = placing(&proposals, CARD_EVERY, &heard_lines(&store));
    assert_eq!(placing.dropped, []);
    assert_eq!(
        placing.applied,
        proposals.iter().map(|p| p.id).collect::<Vec<_>>()
    );
}

/// A fix an earlier run wrote is no Review write: the text around it reads
/// as the gate read it, so fixes not yet written beside it aren't put to
/// rule 5 again, and both are written as the gate let them through.
#[test]
fn a_written_fix_does_not_move_the_text_around_it() {
    let (_dir, mut store) = library("written-unmoved");
    store
        .add_proposals(SESSION, &[applied(10, 10, "written")])
        .unwrap();
    let written = store.proposals(SESSION).unwrap()[0].id;
    let write = Placing {
        changes: vec![Change {
            chunk: chunk(),
            words: WordSpan::new(10, 10).unwrap(),
            text: "written".to_owned(),
        }],
        applied: vec![written],
        ..Placing::default()
    };
    let newest = store.place_proposals(SESSION, &write).unwrap().unwrap();
    store
        .add_proposals(
            SESSION,
            &[applied(2, 2, "statins"), applied(3, 3, "statins daily")],
        )
        .unwrap();
    let proposals = store.proposals(SESSION).unwrap();
    let lines = store.revision(SESSION, newest).unwrap();
    let placing = placing(&proposals, CARD_EVERY, &lines);
    assert_eq!(placing.dropped, []);
    assert_eq!(placing.applied, [proposals[1].id, proposals[2].id]);
}
