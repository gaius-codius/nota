use nota_core::decide::{Place, Probability};
use nota_core::{LogProb, SampleIndex, SampleRange, SessionId, TrackId, WallTime};

use super::*;
use crate::test_dir::TestDir;
use crate::tests::{new_session, raw, refused};
use crate::{FinalText, FinalWord, HeardBy};

const S1: SessionId = SessionId::new(1);
const S2: SessionId = SessionId::new(2);
const MIC: TrackId = TrackId::new(0);

/// A library with sessions 1 and 2, and session 1's final text: one chunk
/// on the microphone, "start amylo diping daily".
fn store(name: &str) -> (TestDir, Store, ChunkKey) {
    let dir = TestDir::new(name);
    let mut store = Store::open(&dir.db()).unwrap();
    store.create_session(&new_session(S1)).unwrap();
    store.create_session(&new_session(S2)).unwrap();
    let words = ["start", "amylo", "diping", "daily"];
    let text = FinalText {
        track: MIC,
        range: SampleRange::new(SampleIndex::new(0), SampleIndex::new(400)).unwrap(),
        text: Some(words.join(" ")),
        words: (0_u64..)
            .zip(words)
            .map(|(i, w)| FinalWord {
                text: w.to_owned(),
                range: SampleRange::new(SampleIndex::new(i * 100), SampleIndex::new(i * 100 + 100))
                    .unwrap(),
                log_prob: LogProb::new(-0.5),
            })
            .collect(),
        heard_by: HeardBy {
            engine: "sherpa-onnx".to_owned(),
            model: "parakeet".to_owned(),
        },
    };
    store
        .add_final_text(S1, MIC, SampleIndex::new(400), std::slice::from_ref(&text))
        .unwrap();
    (dir, store, text.key())
}

fn span(first: u32, last: u32) -> WordSpan {
    WordSpan::new(first, last).unwrap()
}

/// A proposal of `term` for "amylo diping" (words 1 to 2), from a pack,
/// scored, decided as `decided`.
fn proposal(chunk: ChunkKey, term: &str, decided: Decided) -> NewProposal {
    NewProposal {
        proposed: Proposed {
            chunk,
            words: span(1, 2),
            offered: span(1, 2),
            heard: "amylo diping".to_owned(),
            term: term.to_owned(),
            replacement: term.to_owned(),
            origin: Origin::Pack {
                name: "pharmacy".to_owned(),
                version: "1".to_owned(),
                digest: PackDigest::from_stored(&[7; 32]).unwrap(),
            },
            found: Found::Scored {
                score: 0.75,
                sounds: 1.0,
                trigrams: 0.25,
                jaro_winkler: 0.75,
                rare: false,
            },
            decided_by: DecidedBy {
                name: "llama-server".to_owned(),
                model: "qwen".to_owned(),
                place: Place::Local,
            },
            log_prob: LogProb::new(-0.5),
            thresholds: "similarity=0.6".to_owned(),
        },
        decided,
    }
}

fn yes(p: f64) -> Option<Probability> {
    Probability::new(p)
}

/// Every kind of decision, so each is stored and read back.
fn every_decision(chunk: ChunkKey) -> Vec<NewProposal> {
    let mut learned = proposal(chunk, "amlodipine", Decided::No { yes: None });
    learned.proposed.origin = Origin::Learned;
    learned.proposed.found = Found::Alias;
    learned.proposed.log_prob = None;
    vec![
        proposal(
            chunk,
            "amlodipine",
            Decided::Applied {
                yes: yes(0.9),
                similarity: 0.85,
            },
        ),
        proposal(
            chunk,
            "amiloride",
            Decided::Refused {
                yes: yes(0.6),
                rule: Refusal::Dissimilar,
                similarity: Some(0.4),
            },
        ),
        proposal(
            chunk,
            "amlodipin",
            Decided::Refused {
                yes: None,
                rule: Refusal::SpanNotFound,
                similarity: None,
            },
        ),
        proposal(
            chunk,
            "amylo diping",
            Decided::Unchanged {
                yes: None,
                similarity: 1.0,
            },
        ),
        proposal(
            chunk,
            "amylase",
            Decided::Covered {
                yes: None,
                similarity: 0.7,
            },
        ),
        proposal(chunk, "ampicillin", Decided::No { yes: yes(0.1) }),
        proposal(
            chunk,
            "amoxicillin",
            Decided::NoAnswer("cut short".to_owned()),
        ),
        proposal(
            chunk,
            "amiodarone",
            Decided::GaveUp("the decider isn't working: no server".to_owned()),
        ),
        proposal(chunk, "amylo edema", Decided::Skipped { similarity: 0.42 }),
        learned,
    ]
}

/// Every proposal reads back as stored, numbered in order, with the
/// outcome its decision makes: applied, to rank, or rejected.
#[test]
fn proposals_read_back_as_stored() {
    let (_dir, mut store, chunk) = store("proposals-read-back");
    let stored = every_decision(chunk);
    store.add_proposals(S1, &stored).unwrap();
    let read = store.proposals(S1).unwrap();
    let back: Vec<NewProposal> = read
        .iter()
        .map(|p| NewProposal {
            proposed: p.proposed.clone(),
            decided: p.decided.clone(),
        })
        .collect();
    assert_eq!(back, stored);
    let outcomes: Vec<Outcome> = read.iter().map(|p| p.outcome).collect();
    assert_eq!(
        outcomes,
        [
            Outcome::Applied(None),
            Outcome::ToRank,
            Outcome::ToRank,
            Outcome::Rejected,
            Outcome::Rejected,
            Outcome::Rejected,
            Outcome::Rejected,
            Outcome::Rejected,
            Outcome::Rejected,
            Outcome::Rejected,
        ]
    );
    let ids: Vec<i64> = read.iter().map(|p| p.id.get()).collect();
    assert!(ids.windows(2).all(|w| w[0] < w[1]), "{ids:?}");
    assert!(read.iter().all(|p| p.review.is_none()));
    // Another session's proposals are its own.
    assert_eq!(store.proposals(S2).unwrap(), []);
}

/// A chunk's proposals are stored together or not at all: one naming a
/// word the chunk doesn't have stores none of them.
#[test]
fn a_proposal_naming_missing_words_stores_none() {
    let (_dir, mut store, chunk) = store("proposals-missing-words");
    let good = proposal(chunk, "amlodipine", Decided::No { yes: None });
    let mut bad = good.clone();
    bad.proposed.offered = span(3, 4);
    let err = store.add_proposals(S1, &[good.clone(), bad]).unwrap_err();
    assert!(
        matches!(err, StoreError::NoWords { words, .. } if words == span(3, 4)),
        "{err:?}"
    );
    // And the words the outcome names are checked too.
    let mut bad = good.clone();
    bad.proposed.words = span(0, 9);
    let err = store.add_proposals(S1, &[good, bad]).unwrap_err();
    assert!(
        matches!(err, StoreError::NoWords { words, .. } if words == span(0, 9)),
        "{err:?}"
    );
    assert_eq!(store.proposals(S1).unwrap(), []);
}

/// The run's end ranks the yeses the gate refused and writes the applied
/// changes as one new revision on the newest, which applies them.
#[test]
fn placing_ranks_cards_and_writes_one_revision() {
    let (_dir, mut store, chunk) = store("proposals-placing");
    store.add_proposals(S1, &every_decision(chunk)).unwrap();
    let read = store.proposals(S1).unwrap();
    let placing = Placing {
        cards: vec![read[1].id],
        over_cap: vec![read[2].id],
        changes: vec![Change {
            chunk,
            words: span(1, 2),
            text: "amlodipine".to_owned(),
        }],
        applied: vec![read[0].id],
        superseded: vec![],
        dropped: vec![],
    };
    let made = store.place_proposals(S1, &placing).unwrap();
    assert_eq!(made, Some(RevisionNumber::stored(1)));
    let read = store.proposals(S1).unwrap();
    let outcomes: Vec<Outcome> = read.iter().take(3).map(|p| p.outcome).collect();
    assert_eq!(
        outcomes,
        [
            Outcome::Applied(Some(RevisionNumber::stored(1))),
            Outcome::Card,
            Outcome::OverCap
        ]
    );
    let shown = store.revision(S1, RevisionNumber::stored(1)).unwrap();
    assert_eq!(
        shown[0].text.as_deref(),
        Some("start amlodipine daily"),
        "{shown:?}"
    );
}

/// Placing with nothing applied makes no revision.
#[test]
fn placing_with_no_changes_makes_no_revision() {
    let (_dir, mut store, chunk) = store("proposals-no-changes");
    store.add_proposals(S1, &every_decision(chunk)).unwrap();
    let read = store.proposals(S1).unwrap();
    let placing = Placing {
        cards: vec![read[1].id, read[2].id],
        ..Placing::default()
    };
    assert_eq!(store.place_proposals(S1, &placing).unwrap(), None);
    assert_eq!(
        store.revisions(S1).unwrap(),
        [RevisionNumber::FINAL],
        "no revision past the final text"
    );
}

/// A placing that can't all be written writes none of it: no outcome
/// moves and no revision is made.
#[test]
fn a_placing_that_fails_changes_nothing() {
    let (_dir, mut store, chunk) = store("proposals-placing-fails");
    store.add_proposals(S1, &every_decision(chunk)).unwrap();
    let before = store.proposals(S1).unwrap();
    let change = Change {
        chunk,
        words: span(1, 2),
        text: "amlodipine".to_owned(),
    };
    let failing = [
        // A rejected proposal can't be a card.
        Placing {
            cards: vec![before[1].id, before[5].id],
            changes: vec![change.clone()],
            applied: vec![before[0].id],
            ..Placing::default()
        },
        // A proposal that isn't applied can't be applied by the revision.
        Placing {
            cards: vec![before[1].id],
            changes: vec![change.clone()],
            applied: vec![before[0].id, before[1].id],
            ..Placing::default()
        },
        // Another session's proposal isn't this session's to rank.
        Placing {
            over_cap: vec![before[2].id],
            ..Placing::default()
        },
        // Changes that share a word.
        Placing {
            changes: vec![change.clone(), change],
            applied: vec![before[0].id],
            ..Placing::default()
        },
    ];
    let sessions = [S1, S1, S2, S1];
    for (placing, session) in failing.iter().zip(sessions) {
        assert!(
            store.place_proposals(session, placing).is_err(),
            "{placing:?}"
        );
        assert_eq!(store.proposals(S1).unwrap(), before, "{placing:?}");
        assert_eq!(store.revisions(S1).unwrap(), [RevisionNumber::FINAL]);
    }
    // Applied proposals with no change to write them aren't applied.
    let none = Placing {
        applied: vec![before[0].id],
        ..Placing::default()
    };
    assert!(matches!(
        store.place_proposals(S1, &none),
        Err(StoreError::NoProposal(_))
    ));
}

/// A card the user hasn't reviewed can be superseded once, at a run's
/// end, and is kept as it was recorded; a card reviewed since the placing
/// was worked out stays a card without failing the placing; a proposal
/// that isn't a card, and another session's card, can't be superseded,
/// and a failed placing changes nothing. A superseded card can still be
/// reviewed.
#[test]
fn only_a_card_not_reviewed_is_superseded() {
    let (_dir, mut store, chunk) = store("proposals-superseded");
    store.add_proposals(S1, &every_decision(chunk)).unwrap();
    let read = store.proposals(S1).unwrap();
    let (applied, kept, reviewed) = (read[0].id, read[1].id, read[2].id);
    let cards = Placing {
        cards: vec![kept, reviewed],
        ..Placing::default()
    };
    store.place_proposals(S1, &cards).unwrap();
    store.review_proposal(reviewed, Reviewed::Accepted).unwrap();
    let before = store.proposals(S1).unwrap();
    let supersede = |ids: Vec<ProposalId>| Placing {
        superseded: ids,
        ..Placing::default()
    };
    for (ids, session) in [(vec![kept, applied], S1), (vec![kept], S2)] {
        let placing = supersede(ids);
        assert!(
            matches!(
                store.place_proposals(session, &placing),
                Err(StoreError::NoProposal(_))
            ),
            "{placing:?}"
        );
        assert_eq!(store.proposals(S1).unwrap(), before, "{placing:?}");
    }
    store
        .place_proposals(S1, &supersede(vec![kept, reviewed]))
        .unwrap();
    let after = store.proposals(S1).unwrap();
    let mut was = before[1].clone();
    was.outcome = Outcome::Superseded;
    assert_eq!(after[1], was);
    assert_eq!(after[2], before[2]);
    // Superseded once: it isn't a card to supersede again.
    assert!(store.place_proposals(S1, &supersede(vec![kept])).is_err());
    store.review_proposal(kept, Reviewed::Rejected).unwrap();
    assert_eq!(
        store.proposals(S1).unwrap()[1].review,
        Some(Reviewed::Rejected)
    );
}

/// An applied fix not yet written can be dropped once, at a run's end,
/// with no revision made and what it records kept; a proposal that isn't
/// such a fix, another session's fix, and a fix a revision wrote can't be,
/// and a failed placing changes nothing.
#[test]
fn only_an_unwritten_fix_is_dropped() {
    let (_dir, mut store, chunk) = store("proposals-dropped");
    store.add_proposals(S1, &every_decision(chunk)).unwrap();
    let before = store.proposals(S1).unwrap();
    let (fix, ranked) = (before[0].id, before[1].id);
    let drop_them = |ids: &[ProposalId], why: Dropped| Placing {
        dropped: ids.iter().map(|&id| (id, why)).collect(),
        ..Placing::default()
    };
    for (ids, session) in [(vec![fix, ranked], S1), (vec![fix], S2)] {
        let placing = drop_them(&ids, Dropped::Overruled);
        assert!(
            matches!(
                store.place_proposals(session, &placing),
                Err(StoreError::NoProposal(_))
            ),
            "{placing:?}"
        );
        assert_eq!(store.proposals(S1).unwrap(), before, "{placing:?}");
    }
    let made = store
        .place_proposals(S1, &drop_them(&[fix], Dropped::ReadsTwice))
        .unwrap();
    // Nothing is written for it: no revision past the final text.
    assert_eq!(made, None);
    assert_eq!(store.revisions(S1).unwrap(), [RevisionNumber::FINAL]);
    let after = store.proposals(S1).unwrap();
    let mut was = before[0].clone();
    was.outcome = Outcome::Dropped(Dropped::ReadsTwice);
    assert_eq!(after[0], was);
    assert_eq!(after[1..], before[1..]);
    // Dropped once: it isn't an unwritten fix to drop again.
    assert!(
        store
            .place_proposals(S1, &drop_them(&[fix], Dropped::Overruled))
            .is_err()
    );
}

/// A fix the user overruled reads back as overruled: each reason is
/// stored as its own outcome.
#[test]
fn an_overruled_fix_reads_back_as_overruled() {
    let (_dir, mut store, chunk) = store("proposals-overruled");
    store.add_proposals(S1, &every_decision(chunk)).unwrap();
    let fix = store.proposals(S1).unwrap()[0].id;
    let dropping = Placing {
        dropped: vec![(fix, Dropped::Overruled)],
        ..Placing::default()
    };
    store.place_proposals(S1, &dropping).unwrap();
    assert_eq!(
        store.proposals(S1).unwrap()[0].outcome,
        Outcome::Dropped(Dropped::Overruled)
    );
}

/// A fix a revision wrote is in the text, so it can't be dropped.
#[test]
fn a_written_fix_is_never_dropped() {
    let (_dir, mut store, chunk) = store("proposals-written-kept");
    store.add_proposals(S1, &every_decision(chunk)).unwrap();
    let fix = store.proposals(S1).unwrap()[0].id;
    let write = Placing {
        changes: vec![Change {
            chunk,
            words: span(1, 2),
            text: "amlodipine".to_owned(),
        }],
        applied: vec![fix],
        ..Placing::default()
    };
    store.place_proposals(S1, &write).unwrap();
    let before = store.proposals(S1).unwrap();
    let dropping = Placing {
        dropped: vec![(fix, Dropped::Overruled)],
        ..Placing::default()
    };
    assert!(matches!(
        store.place_proposals(S1, &dropping),
        Err(StoreError::NoProposal(_))
    ));
    assert_eq!(store.proposals(S1).unwrap(), before);
}

/// A review is recorded once, and only on a proposal that exists.
#[test]
fn a_proposal_is_reviewed_once() {
    let (_dir, mut store, chunk) = store("proposals-review");
    store.add_proposals(S1, &every_decision(chunk)).unwrap();
    let id = store.proposals(S1).unwrap()[0].id;
    assert!(!store.proposals(S1).unwrap()[0].reviewed());
    store.review_proposal(id, Reviewed::Rejected).unwrap();
    assert!(store.proposals(S1).unwrap()[0].reviewed());
    assert_eq!(
        store.proposals(S1).unwrap()[0].review,
        Some(Reviewed::Rejected)
    );
    assert!(store.review_proposal(id, Reviewed::Accepted).is_err());
    // Not even with the same verdict.
    assert!(store.review_proposal(id, Reviewed::Rejected).is_err());
    assert!(matches!(
        store.review_proposal(ProposalId(9_999), Reviewed::Accepted),
        Err(StoreError::NoProposal(9_999))
    ));
    assert_eq!(
        store.proposals(S1).unwrap()[0].review,
        Some(Reviewed::Rejected)
    );
}

/// The schema keeps what a proposal records, whatever connection tries:
/// it's never deleted or replaced, its record never changes, its outcome
/// moves only from to-rank to a card or over the cap, and from a card
/// nobody reviewed to superseded, and its revision and review are set
/// once.
#[test]
fn the_schema_keeps_proposals_as_recorded() {
    let (dir, mut store, chunk) = store("proposals-schema");
    store.add_proposals(S1, &every_decision(chunk)).unwrap();
    let read = store.proposals(S1).unwrap();
    let (applied, ranked, still) = (read[0].id.get(), read[1].id.get(), read[2].id.get());
    drop(store);
    let conn = raw(&dir.db());
    for sql in [
        format!("DELETE FROM proposal WHERE id = {applied}"),
        format!("UPDATE proposal SET term = 'other' WHERE id = {applied}"),
        format!("UPDATE proposal SET first_word = 0 WHERE id = {applied}"),
        format!("UPDATE proposal SET offered_first = 0 WHERE id = {applied}"),
        format!("UPDATE proposal SET similarity = 0.1 WHERE id = {applied}"),
        format!("UPDATE proposal SET outcome = 'card' WHERE id = {applied}"),
        // Whether clean-up gave up is recorded with the row, never after.
        "UPDATE proposal SET gave_up = 1 WHERE rule = 'no-answer'".to_owned(),
        "UPDATE proposal SET gave_up = 0 WHERE gave_up = 1".to_owned(),
        format!("INSERT OR REPLACE INTO proposal SELECT * FROM proposal WHERE id = {applied}"),
    ] {
        assert!(refused(&conn, &sql), "{sql}");
    }
    // To-rank may move to a card, once.
    conn.execute_batch(&format!(
        "UPDATE proposal SET outcome = 'card' WHERE id = {ranked}"
    ))
    .unwrap();
    assert!(refused(
        &conn,
        &format!("UPDATE proposal SET outcome = 'over-cap' WHERE id = {ranked}")
    ));
    // A card may be superseded only with no review, before or with it,
    // and to-rank never is.
    assert!(refused(
        &conn,
        &format!("UPDATE proposal SET outcome = 'superseded' WHERE id = {still}")
    ));
    assert!(refused(
        &conn,
        &format!(
            "UPDATE proposal SET outcome = 'superseded', review = 'rejected' WHERE id = {ranked}"
        )
    ));
    conn.execute_batch(&format!(
        "UPDATE proposal SET outcome = 'superseded' WHERE id = {ranked}"
    ))
    .unwrap();
    for to in ["card", "over-cap", "to-rank", "applied"] {
        let sql = format!("UPDATE proposal SET outcome = '{to}' WHERE id = {ranked}");
        assert!(refused(&conn, &sql), "{sql}");
    }
    conn.execute_batch(&format!(
        "UPDATE proposal SET outcome = 'card' WHERE id = {still}"
    ))
    .unwrap();
    conn.execute_batch(&format!(
        "UPDATE proposal SET review = 'accepted' WHERE id = {still}"
    ))
    .unwrap();
    assert!(refused(
        &conn,
        &format!("UPDATE proposal SET outcome = 'superseded' WHERE id = {still}")
    ));
    // A review is set once.
    conn.execute_batch(&format!(
        "UPDATE proposal SET review = 'accepted' WHERE id = {ranked}"
    ))
    .unwrap();
    assert!(refused(
        &conn,
        &format!("UPDATE proposal SET review = 'rejected' WHERE id = {ranked}")
    ));
    // The revision that applied a proposal is set once.
    conn.execute_batch(
        "INSERT INTO revision (session_id, number, parent) VALUES (1, 1, 0), (1, 2, 1)",
    )
    .unwrap();
    conn.execute_batch(&format!(
        "UPDATE proposal SET applied_in = 1 WHERE id = {applied}"
    ))
    .unwrap();
    assert!(refused(
        &conn,
        &format!("UPDATE proposal SET applied_in = 2 WHERE id = {applied}")
    ));
    // Only an applied proposal names the revision that applied it.
    assert!(
        conn.execute_batch(&format!(
            "UPDATE proposal SET applied_in = 1 WHERE id = {ranked}"
        ))
        .is_err()
    );
}

/// A row's outcome agrees with its decision: one written by hand that
/// doesn't is refused, so a read never meets it. Each is a stored row
/// copied with one decision changed; the copy unchanged goes in.
#[test]
fn the_schema_ties_each_outcome_to_its_decision() {
    let (dir, mut store, chunk) = store("proposals-outcomes");
    store.add_proposals(S1, &every_decision(chunk)).unwrap();
    drop(store);
    let conn = raw(&dir.db());
    let copy = |outcome: &str, change: &str| -> bool {
        let sql = format!(
            "CREATE TEMP TABLE copied AS SELECT * FROM proposal WHERE outcome = '{outcome}' LIMIT 1;
             UPDATE copied SET id = id + 1000 {change};
             INSERT INTO proposal SELECT * FROM copied;"
        );
        let refused = conn.execute_batch(&sql).is_err();
        conn.execute_batch("DROP TABLE IF EXISTS temp.copied")
            .unwrap();
        refused
    };
    for (outcome, change) in [
        ("applied", ", answer = 'no', gate = NULL"),
        ("applied", ", gate = 'dissimilar'"),
        ("to-rank", ", gate = 'applied'"),
        ("to-rank", ", answer = 'no', gate = NULL"),
        ("rejected", ", rule = 'no-answer'"),
        // Only a candidate with no answer can be given up on.
        ("applied", ", gave_up = 1"),
        ("rejected", ", gave_up = 2"),
    ] {
        assert!(copy(outcome, change), "{outcome}{change}");
    }
    assert!(!copy("applied", ""), "an unchanged copy goes in");
}

/// Every refusal rule, and a decider in the cloud, read back as stored.
#[test]
fn every_refusal_and_place_reads_back() {
    let (_dir, mut store, chunk) = store("proposals-refusals");
    let rules = [
        Refusal::EmptySpan,
        Refusal::SpanNotFound,
        Refusal::TooLong,
        Refusal::Dissimilar,
        Refusal::NotOffered,
        Refusal::WindowElsewhere,
        Refusal::AlreadyChanged,
        Refusal::ReadsTwice,
        Refusal::TermHeard,
        Refusal::KnownWords,
        Refusal::UnsureYes,
    ];
    let added: Vec<NewProposal> = rules
        .iter()
        .map(|&rule| {
            let mut p = proposal(
                chunk,
                "amlodipine",
                Decided::Refused {
                    yes: yes(0.7),
                    rule,
                    similarity: Some(0.4),
                },
            );
            p.proposed.decided_by.place = Place::Cloud;
            p
        })
        .collect();
    store.add_proposals(S1, &added).unwrap();
    let read: Vec<NewProposal> = store
        .proposals(S1)
        .unwrap()
        .into_iter()
        .map(|p| NewProposal {
            proposed: p.proposed,
            decided: p.decided,
        })
        .collect();
    assert_eq!(read, added);
}

/// Only a decision clean-up gave up on says so: not a no answer of
/// another kind, nor any decision the decider made.
#[test]
fn only_a_given_up_decision_says_it_gave_up() {
    let (_dir, _store, chunk) = store("proposals-gave-up");
    let gave_up: Vec<(String, bool)> = every_decision(chunk)
        .into_iter()
        .map(|p| (p.proposed.term, p.decided.gave_up()))
        .collect();
    assert_eq!(
        gave_up,
        [
            ("amlodipine".to_owned(), false),
            ("amiloride".to_owned(), false),
            ("amlodipin".to_owned(), false),
            ("amylo diping".to_owned(), false),
            ("amylase".to_owned(), false),
            ("ampicillin".to_owned(), false),
            ("amoxicillin".to_owned(), false),
            ("amiodarone".to_owned(), true),
            ("amylo edema".to_owned(), false),
            ("amlodipine".to_owned(), false),
        ]
    );
}

/// A moment for learned pairs made in these tests.
fn at() -> WallTime {
    WallTime::from_unix_seconds(1_700_000_000).unwrap()
}

/// Session 1's text as its newest revision shows it.
fn newest_text(store: &Store) -> Option<String> {
    let newest = *store.revisions(S1).unwrap().last().unwrap();
    store.revision(S1, newest).unwrap().remove(0).text
}

/// The change putting `text` in place of words 1 to 2.
fn change(chunk: ChunkKey, text: &str) -> Change {
    Change {
        chunk,
        words: span(1, 2),
        text: text.to_owned(),
    }
}

/// An applied fix undone and then accepted again is two revisions on the
/// newest, the first with the heard words back, and both stay in the
/// history; the proposal keeps its first review.
#[test]
fn an_undo_and_a_fix_accepted_again_are_each_a_revision() {
    let (_dir, mut store, chunk) = store("correct-undo-again");
    let fix = proposal(
        chunk,
        "amlodipine",
        Decided::Applied {
            yes: yes(0.9),
            similarity: 0.85,
        },
    );
    store.add_proposals(S1, &[fix]).unwrap();
    let id = store.proposals(S1).unwrap()[0].id;
    let placing = Placing {
        changes: vec![change(chunk, "amlodipine")],
        applied: vec![id],
        ..Placing::default()
    };
    let applied = store.place_proposals(S1, &placing).unwrap().unwrap();

    let undo = Correction {
        change: Some(change(chunk, "amylo diping")),
        reviews: vec![(id, Reviewed::Rejected)],
        pairs: vec![(
            "amylo diping".to_owned(),
            "amlodipine".to_owned(),
            Verdict::Rejected,
        )],
    };
    let undone = store.correct(S1, &undo, at()).unwrap().unwrap();
    assert_eq!(
        newest_text(&store).as_deref(),
        Some("start amylo diping daily")
    );

    let again = Correction {
        change: Some(change(chunk, "amlodipine")),
        reviews: vec![(id, Reviewed::Accepted)],
        pairs: vec![(
            "amylo diping".to_owned(),
            "amlodipine".to_owned(),
            Verdict::Accepted,
        )],
    };
    let accepted = store.correct(S1, &again, at()).unwrap().unwrap();
    assert_eq!(
        newest_text(&store).as_deref(),
        Some("start amlodipine daily")
    );
    // Each is a child of the one before, and none replaced another.
    assert_eq!(
        store.revisions(S1).unwrap(),
        [RevisionNumber::FINAL, applied, undone, accepted]
    );
    assert_eq!(
        store.revision(S1, undone).unwrap()[0].text.as_deref(),
        Some("start amylo diping daily")
    );
    // The first answer is the review; the newest pair decides the lookup.
    assert_eq!(
        store.proposals(S1).unwrap()[0].review,
        Some(Reviewed::Rejected)
    );
    let learned = store.learned().unwrap();
    assert_eq!(learned.accepted_for("amylo diping"), ["amlodipine"]);
    assert_eq!(learned.history().len(), 2);
}

/// A correction's parent is the newest revision when it's written, not one
/// read earlier: a revision written in between keeps its changes.
#[test]
fn a_correction_builds_on_the_newest_revision() {
    let (_dir, mut store, chunk) = store("correct-newest");
    let earlier = store
        .add_revision(
            S1,
            RevisionNumber::FINAL,
            &[Change {
                chunk,
                words: span(3, 3),
                text: "nightly".to_owned(),
            }],
        )
        .unwrap();
    let correction = Correction {
        change: Some(change(chunk, "amlodipine")),
        ..Correction::default()
    };
    let made = store.correct(S1, &correction, at()).unwrap().unwrap();
    assert_eq!(
        store.revision(S1, made).unwrap()[0].text.as_deref(),
        Some("start amlodipine nightly")
    );
    assert!(made > earlier, "{made:?} {earlier:?}");
}

/// "keep as heard" makes no revision: it reviews the card and writes the
/// rejected pairs.
#[test]
fn a_correction_without_a_change_makes_no_revision() {
    let (_dir, mut store, chunk) = store("correct-keep");
    store
        .add_proposals(
            S1,
            &[proposal(
                chunk,
                "amiloride",
                Decided::Refused {
                    yes: yes(0.6),
                    rule: Refusal::Dissimilar,
                    similarity: Some(0.4),
                },
            )],
        )
        .unwrap();
    let id = store.proposals(S1).unwrap()[0].id;
    let keep = Correction {
        change: None,
        reviews: vec![(id, Reviewed::Rejected)],
        pairs: vec![(
            "amylo diping".to_owned(),
            "amiloride".to_owned(),
            Verdict::Rejected,
        )],
    };
    assert_eq!(store.correct(S1, &keep, at()).unwrap(), None);
    assert_eq!(store.revisions(S1).unwrap(), [RevisionNumber::FINAL]);
    assert_eq!(
        store.proposals(S1).unwrap()[0].review,
        Some(Reviewed::Rejected)
    );
    assert!(!store.learned().unwrap().allows("amylo diping", "amiloride"));
}

/// A correction that fails part way writes nothing: not its revision, not
/// its reviews, not its pairs.
#[test]
fn a_failed_correction_writes_nothing() {
    let (_dir, mut store, chunk) = store("correct-fails");
    store
        .add_proposals(
            S1,
            &[proposal(chunk, "amlodipine", Decided::No { yes: None })],
        )
        .unwrap();
    let id = store.proposals(S1).unwrap()[0].id;
    let cases = [
        // A pair with no letters fails after the revision and the review.
        Correction {
            change: Some(change(chunk, "amlodipine")),
            reviews: vec![(id, Reviewed::Accepted)],
            pairs: vec![("…".to_owned(), "amlodipine".to_owned(), Verdict::Accepted)],
        },
        // A proposal of another session fails after the revision.
        Correction {
            change: Some(change(chunk, "amlodipine")),
            reviews: vec![(ProposalId(id.0 + 1), Reviewed::Accepted)],
            pairs: Vec::new(),
        },
    ];
    for correction in &cases {
        assert!(
            store.correct(S1, correction, at()).is_err(),
            "{correction:?}"
        );
    }
    let refused = store.correct(S1, &cases[1], at());
    assert!(
        matches!(refused, Err(StoreError::NoProposal(n)) if n == id.0 + 1),
        "{refused:?}"
    );
    assert_eq!(store.revisions(S1).unwrap(), [RevisionNumber::FINAL]);
    assert_eq!(store.proposals(S1).unwrap()[0].review, None);
    assert!(store.learned().unwrap().history().is_empty());
}

/// A session with no final text has nothing to change.
#[test]
fn a_change_needs_a_revision_to_build_on() {
    let (_dir, mut store, chunk) = store("correct-no-revision");
    let correction = Correction {
        change: Some(change(chunk, "amlodipine")),
        ..Correction::default()
    };
    assert!(
        matches!(
            store.correct(S2, &correction, at()),
            Err(StoreError::NoRevision(s, 0)) if s == S2
        ),
        "{:?}",
        store.correct(S2, &correction, at())
    );
}

/// A correction for a session the library hasn't is refused as such,
/// whether it changes the text or only writes pairs, and writes nothing.
#[test]
fn a_correction_needs_its_session() {
    let (_dir, mut store, chunk) = store("correct-no-session");
    let missing = SessionId::new(9);
    let pair = (
        "amylo diping".to_owned(),
        "amlodipine".to_owned(),
        Verdict::Accepted,
    );
    let cases = [
        Correction {
            change: Some(change(chunk, "amlodipine")),
            ..Correction::default()
        },
        Correction {
            pairs: vec![pair],
            ..Correction::default()
        },
    ];
    for correction in &cases {
        let refused = store.correct(missing, correction, at());
        assert!(
            matches!(refused, Err(StoreError::NoSession(id)) if id == missing),
            "{refused:?}"
        );
    }
    assert!(store.learned().unwrap().history().is_empty());
}

/// The id of session 1's clean-up, queued by its stop.
fn clean_up(store: &mut Store) -> crate::JobId {
    store.finish_recording(S1, None).unwrap();
    let jobs = store.session_jobs(S1).unwrap();
    let ids: Vec<_> = jobs
        .iter()
        .filter(|job| job.kind == crate::JobKind::CleanUp)
        .map(|job| job.id)
        .collect();
    let [id] = ids[..] else {
        panic!("{jobs:?}");
    };
    id
}

/// A correction with a change, a review of the session's one proposal and
/// a pair: one that writes in every table a correction writes in.
fn full_correction(store: &mut Store, chunk: ChunkKey) -> Correction {
    store
        .add_proposals(
            S1,
            &[proposal(chunk, "amlodipine", Decided::No { yes: None })],
        )
        .unwrap();
    let id = store.proposals(S1).unwrap()[0].id;
    Correction {
        change: Some(change(chunk, "amlodipine")),
        reviews: vec![(id, Reviewed::Accepted)],
        pairs: vec![(
            "amylo diping".to_owned(),
            "amlodipine".to_owned(),
            Verdict::Accepted,
        )],
    }
}

/// A correction made while the session's clean-up runs is refused, and
/// writes nothing: the clean-up read the proposals before it and would
/// write its fixes over it when it ends. Review checks this before, but a
/// runner can take the clean-up between that check and the write.
#[test]
fn a_correction_waits_for_a_running_clean_up() {
    let (_dir, mut store, chunk) = store("correct-clean-up-running");
    let correction = full_correction(&mut store, chunk);
    let job = clean_up(&mut store);
    // As a runner takes it, here or in another nota on the library.
    assert!(store.start_job(job).unwrap());

    let refused = store.correct(S1, &correction, at());
    assert!(
        matches!(refused, Err(StoreError::CleanUpRunning(id)) if id == S1),
        "{refused:?}"
    );
    assert_eq!(store.revisions(S1).unwrap(), [RevisionNumber::FINAL]);
    assert_eq!(store.proposals(S1).unwrap()[0].review, None);
    assert!(store.learned().unwrap().history().is_empty());
}

/// A clean-up still waiting to run doesn't hold a correction up: it reads
/// the proposals, reviewed ones included, when it runs.
#[test]
fn a_correction_is_made_while_clean_up_waits() {
    let (_dir, mut store, chunk) = store("correct-clean-up-waiting");
    let correction = full_correction(&mut store, chunk);
    clean_up(&mut store);

    let made = store.correct(S1, &correction, at()).unwrap();
    assert_eq!(
        store.revisions(S1).unwrap(),
        [RevisionNumber::FINAL, made.unwrap()]
    );
    assert_eq!(
        store.proposals(S1).unwrap()[0].review,
        Some(Reviewed::Accepted)
    );
}
