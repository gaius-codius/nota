use nota_core::decide::{Answer, Place};
use nota_core::{SampleIndex, TrackId};

use super::*;

/// The one chunk these tests read.
fn key() -> ChunkKey {
    ChunkKey {
        track: TrackId::new(0),
        start: SampleIndex::new(0),
    }
}

/// The chunk of `text`'s words (split at spaces), with log-probabilities
/// `log_probs` where given.
fn chunk(text: &str, log_probs: &[Option<f32>]) -> Chunk {
    let words = text.split(' ').enumerate().map(|(i, w)| {
        (
            w,
            log_probs.get(i).copied().flatten().and_then(LogProb::new),
        )
    });
    Chunk::new(key(), words).unwrap()
}

/// The offer of `term` for the first `window` in `chunk` from byte `from`.
fn offer(chunk: &Chunk, window: &str, from: usize, term: &str) -> Offer {
    let start = from + chunk.text()[from..].find(window).unwrap();
    let span = start..start + window.len();
    Offer {
        window: window.to_owned(),
        words: chunk.words(&span).unwrap(),
        span,
        term: term.to_owned(),
        replacement: term.to_owned(),
        inside: term.to_owned(),
        heard: HeardWords::Suspect,
        found: Found::Alias,
        origin: Origin::Learned,
    }
}

fn context() -> Context {
    Context {
        decided_by: DecidedBy {
            name: "fake".to_owned(),
            model: "m".to_owned(),
            place: Place::Local,
        },
        thresholds: "t".to_owned(),
    }
}

fn yes() -> Said {
    Said {
        answer: Answer::Yes,
        yes: None,
    }
}

fn no() -> Said {
    Said {
        answer: Answer::No,
        yes: None,
    }
}

fn span(first: u32, last: u32) -> WordSpan {
    WordSpan::new(first, last).unwrap()
}

/// Each proposal's words, replacement and decision kind.
fn summary(proposals: &[NewProposal]) -> Vec<(WordSpan, &str, &'static str)> {
    proposals
        .iter()
        .map(|p| {
            let kind = match p.decided {
                Decided::Applied { .. } => "applied",
                Decided::Unchanged { .. } => "unchanged",
                Decided::Covered { .. } => "covered",
                Decided::Refused { .. } => "refused",
                Decided::No { .. } => "no",
                Decided::NoAnswer(_) => "no answer",
                Decided::Skipped { .. } => "skipped",
                Decided::GaveUp(_) => "given up",
            };
            (p.proposed.words, p.proposed.replacement.as_str(), kind)
        })
        .collect()
}

/// A chunk is its words joined by single spaces; a range names the whole
/// words it touches, even part of one, and none in the space between.
#[test]
fn a_range_names_the_words_it_touches() {
    let c = chunk("a follow-up plan", &[]);
    assert_eq!(c.text(), "a follow-up plan");
    assert_eq!(c.words(&(9..11)), Some(span(1, 1)), "up in follow-up");
    assert_eq!(c.words(&(0..6)), Some(span(0, 1)));
    assert_eq!(c.words(&(1..2)), None, "the space after a");
    assert_eq!(c.bytes(span(1, 2)), 2..16);
    assert!(Chunk::new(key(), std::iter::empty()).is_none());
}

/// A run of words' log-probability is its least sure word's, of those
/// known.
#[test]
fn a_run_of_words_is_as_sure_as_its_least_sure_word() {
    let c = chunk("a b c d", &[Some(-0.5), None, Some(-2.0), Some(-0.1)]);
    let lowest = |s| c.lowest_log_prob(s).map(LogProb::get);
    assert_eq!(lowest(span(0, 3)), Some(-2.0));
    assert_eq!(lowest(span(0, 1)), Some(-0.5));
    assert_eq!(lowest(span(1, 1)), None);
}

/// A yes the gate places is applied, and its change is the whole words it
/// touches, keeping the rest of each.
#[test]
fn a_placed_fix_changes_whole_words() {
    let c = chunk("start amylo diping, daily", &[]);
    let offers = [offer(&c, "amylo diping", 0, "amlodipine")];
    let settled = settle(
        &c,
        &offers,
        &offers,
        &Answers::Given(vec![yes()]),
        &Before::NONE,
        &context(),
    );
    assert_eq!(summary(&settled), [(span(1, 2), "amlodipine,", "applied")]);
    assert_eq!(settled[0].proposed.offered, span(1, 2));
}

/// A lookup window joins its words with one space, but the text it was
/// found in may have punctuation between them: a yes on a term split
/// by a comma is still found at its span and applied.
#[test]
fn a_yes_on_words_split_by_punctuation_is_applied() {
    let c = chunk("start amylo, diping daily", &[]);
    let start = c.text().find("amylo").unwrap();
    let bytes = start..start + "amylo, diping".len();
    let offers = [Offer {
        window: "amylo diping".to_owned(),
        words: c.words(&bytes).unwrap(),
        span: bytes,
        term: "amlodipine".to_owned(),
        replacement: "amlodipine".to_owned(),
        inside: "amlodipine".to_owned(),
        heard: HeardWords::Suspect,
        found: Found::Alias,
        origin: Origin::Learned,
    }];
    let settled = settle(
        &c,
        &offers,
        &offers,
        &Answers::Given(vec![yes()]),
        &Before::NONE,
        &context(),
    );
    assert_eq!(summary(&settled), [(span(1, 2), "amlodipine", "applied")]);
}

/// Two fixes the gate places in one word become one change, which both
/// proposals name.
#[test]
fn two_fixes_in_one_word_are_one_change() {
    let c = chunk("a fallow-upp plan", &[]);
    let offers = [offer(&c, "fallow", 0, "follow"), offer(&c, "upp", 0, "up")];
    let answers = Answers::Given(vec![yes(), yes()]);
    let settled = settle(&c, &offers, &offers, &answers, &Before::NONE, &context());
    assert_eq!(
        summary(&settled),
        [
            (span(1, 1), "follow-up", "applied"),
            (span(1, 1), "follow-up", "applied")
        ]
    );
}

/// Acceptance: a yes is applied at the occurrence the lookup offered it,
/// and never changes another occurrence of the same words. With a no on
/// the first "dose" and a yes on the second, only the second changes.
#[test]
fn a_yes_changes_only_the_occurrence_it_was_offered_at() {
    let c = chunk("dose then dose", &[]);
    let offers = [offer(&c, "dose", 0, "doses"), offer(&c, "dose", 5, "doses")];
    let answers = Answers::Given(vec![no(), yes()]);
    let settled = settle(&c, &offers, &offers, &answers, &Before::NONE, &context());
    assert_eq!(
        summary(&settled),
        [
            (span(0, 0), "doses", "no"),
            (span(2, 2), "doses", "applied")
        ]
    );
    // The applied change is the words it was offered at.
    assert_eq!(settled[1].proposed.offered, span(2, 2));
}

/// A word the lookup reads as one, hyphen and all, holds no occurrence of
/// its parts: a yes on a lone "dose" isn't placed inside "dose-response".
#[test]
fn a_yes_is_not_placed_inside_a_hyphenated_word() {
    let c = chunk("dose-response then dose", &[]);
    let offers = [offer(&c, "dose", 10, "doses")];
    let settled = settle(
        &c,
        &offers,
        &offers,
        &Answers::Given(vec![yes()]),
        &Before::NONE,
        &context(),
    );
    assert_eq!(summary(&settled), [(span(2, 2), "doses", "applied")]);
}

/// Acceptance: words a review or an earlier fix holds don't stop another
/// occurrence of the same words being fixed, before them or after.
#[test]
fn held_words_leave_another_occurrence_free_to_fix() {
    let c = chunk("dose then dose", &[]);
    let first = offer(&c, "dose", 0, "doses");
    let second = offer(&c, "dose", 5, "doses");
    for (held, asked, want) in [
        (span(0, 0), &second, span(2, 2)),
        (span(2, 2), &first, span(0, 0)),
    ] {
        let offers = [first.clone(), second.clone()];
        let settled = settle(
            &c,
            &offers,
            std::slice::from_ref(asked),
            &Answers::Given(vec![yes()]),
            &Before {
                blocked: &[held],
                ..Before::NONE
            },
            &context(),
        );
        // The yes lands on its own occurrence, which no review holds.
        assert_eq!(summary(&settled), [(want, "doses", "applied")], "{held:?}");
    }
}

/// A fix on words a review or an earlier fix holds is rejected as
/// covered, and changes nothing.
#[test]
fn a_fix_on_held_words_is_covered() {
    let c = chunk("dose then dose", &[]);
    let offers = [offer(&c, "dose", 5, "doses")];
    let settled = settle(
        &c,
        &offers,
        &offers,
        &Answers::Given(vec![yes()]),
        &Before {
            blocked: &[span(2, 2)],
            ..Before::NONE
        },
        &context(),
    );
    assert_eq!(summary(&settled), [(span(2, 2), "doses", "covered")]);
}

/// A yes whose replacement is the text that's there changes nothing: it's
/// rejected and logged.
#[test]
fn a_fix_that_changes_nothing_is_rejected() {
    let c = chunk("take Inhale now", &[]);
    let offers = [offer(&c, "Inhale", 0, "Inhale")];
    let settled = settle(
        &c,
        &offers,
        &offers,
        &Answers::Given(vec![yes()]),
        &Before::NONE,
        &context(),
    );
    assert_eq!(summary(&settled), [(span(1, 1), "Inhale", "unchanged")]);
}

/// A yes the gate refuses keeps the rule and score; a no and a missing
/// answer are rejected with what was said.
#[test]
fn refusals_noes_and_missing_answers_keep_why() {
    let c = chunk("patients with chronic conditions here", &[]);
    let offers = [
        offer(&c, "chronic conditions", 0, "chronic kidney disease"),
        offer(&c, "patients", 0, "patience"),
    ];
    let answers = Answers::Given(vec![yes(), no()]);
    let settled = settle(&c, &offers, &offers, &answers, &Before::NONE, &context());
    assert_eq!(
        summary(&settled),
        [
            (span(2, 3), "chronic kidney disease", "refused"),
            (span(0, 0), "patience", "no")
        ]
    );
    assert!(matches!(
        settled[0].decided,
        Decided::Refused {
            rule: Refusal::Dissimilar,
            similarity: Some(s),
            ..
        } if s < 0.6
    ));
    let none = settle(
        &c,
        &offers,
        &offers,
        &Answers::None("cut short".to_owned()),
        &Before::NONE,
        &context(),
    );
    assert_eq!(
        none.iter().map(|p| &p.decided).collect::<Vec<_>>(),
        [
            &Decided::NoAnswer("cut short".to_owned()),
            &Decided::NoAnswer("cut short".to_owned())
        ]
    );
    // Given up on, every candidate is, with the decider's last failure.
    let given_up = settle(
        &c,
        &offers,
        &offers,
        &Answers::GaveUp("no server".to_owned()),
        &Before::NONE,
        &context(),
    );
    assert_eq!(
        given_up.iter().map(|p| &p.decided).collect::<Vec<_>>(),
        [
            &Decided::GaveUp("no server".to_owned()),
            &Decided::GaveUp("no server".to_owned())
        ]
    );
    // A list of answers that doesn't match the candidates is no answer.
    let short = settle(
        &c,
        &offers,
        &offers,
        &Answers::Given(vec![yes()]),
        &Before::NONE,
        &context(),
    );
    assert_eq!(
        short[1].decided,
        Decided::NoAnswer("1 answers for 2 candidates".to_owned())
    );
}

/// The gate checks a yes against everything offered in the chunk, not
/// only what was asked: a candidate asked again on a later run still has
/// its window offered.
#[test]
fn a_yes_is_gated_against_every_offer_in_the_chunk() {
    let c = chunk("amylo diping daily", &[]);
    let offered = [
        offer(&c, "amylo diping", 0, "amlodipine"),
        offer(&c, "daily", 0, "DailyMed"),
    ];
    // Asked about a proposal whose term the asked list doesn't hold.
    let asked = [Offer {
        term: "amlodipine".to_owned(),
        replacement: "amlodipine".to_owned(),
        ..offered[1].clone()
    }];
    let settled = settle(
        &c,
        &offered,
        &asked,
        &Answers::Given(vec![yes()]),
        &Before::NONE,
        &context(),
    );
    assert!(
        matches!(
            settled[0].decided,
            Decided::Refused {
                rule: Refusal::WindowElsewhere | Refusal::Dissimilar,
                ..
            }
        ),
        "{settled:?}"
    );
}

#[path = "props.rs"]
mod props;

/// Two yeses side by side that together read a word twice ("type type 2
/// diabetes"): the first is applied, and the gate refuses the second under
/// its own rule, which clean-up keeps as the store names it.
#[test]
fn a_yes_that_reads_a_word_twice_is_refused_as_such() {
    let c = chunk("She has tyype two diabetes", &[]);
    let offers = [
        offer(&c, "tyype", 0, "type"),
        offer(&c, "two diabetes", 0, "type 2 diabetes"),
    ];
    let answers = Answers::Given(vec![yes(), yes()]);
    let settled = settle(&c, &offers, &offers, &answers, &Before::NONE, &context());
    assert_eq!(
        summary(&settled),
        [
            (span(2, 2), "type", "applied"),
            (span(3, 4), "type 2 diabetes", "refused")
        ]
    );
    assert!(
        matches!(
            settled[1].decided,
            Decided::Refused {
                rule: Refusal::ReadsTwice,
                similarity: Some(_),
                ..
            }
        ),
        "{:?}",
        settled[1].decided
    );
}

/// A yes to a term its words hold in its plural is refused under its own
/// rule, which clean-up keeps as the store names it.
#[test]
fn a_yes_that_loses_a_plural_is_refused_as_such() {
    let c = chunk("Then the dinosaurs died", &[]);
    let offers = [offer(&c, "dinosaurs", 0, "dinosaur")];
    let answers = Answers::Given(vec![yes()]);
    let settled = settle(&c, &offers, &offers, &answers, &Before::NONE, &context());
    assert!(
        matches!(
            settled[..],
            [NewProposal {
                decided: Decided::Refused {
                    rule: Refusal::TermHeard,
                    similarity: Some(_),
                    ..
                },
                ..
            }]
        ),
        "{settled:?}"
    );
}

/// A yes beside a change an earlier run applied is gated with that change
/// in place: one that would read its word twice is refused as such, and
/// the same yes beside other words is applied.
#[test]
fn a_yes_beside_an_earlier_change_is_gated_with_it_in_place() {
    let settle_beside = |text: &str, earlier: Change| {
        let c = chunk(text, &[]);
        let offers = [offer(&c, "two diabetes", 0, "type 2 diabetes")];
        let before = Before {
            blocked: &[earlier.words],
            applied: &[earlier],
            ..Before::NONE
        };
        let answers = Answers::Given(vec![yes()]);
        settle(&c, &offers, &offers, &answers, &before, &context())
    };
    let type_at = |n| Change {
        words: span(n, n),
        text: "type".to_owned(),
    };
    let beside = settle_beside("the tyype two diabetes", type_at(1));
    assert!(
        matches!(
            beside[..],
            [NewProposal {
                decided: Decided::Refused {
                    rule: Refusal::ReadsTwice,
                    ..
                },
                ..
            }]
        ),
        "{beside:?}"
    );
    let apart = settle_beside("a tyype of two diabetes", type_at(1));
    assert_eq!(
        summary(&apart),
        [(span(3, 4), "type 2 diabetes", "applied")]
    );
}

/// Earlier changes that share words can't all be in place, so rule 5 has
/// no text to read: each yes is refused as reading twice, so nothing is
/// applied and no card offers it. Earlier runs never make such changes;
/// it's a guard.
#[test]
fn earlier_changes_that_share_words_refuse_every_yes() {
    let c = chunk("the tyype two diabetes now and amylo diping", &[]);
    let offers = [offer(&c, "amylo diping", 0, "amlodipine")];
    let applied = [
        Change {
            words: span(1, 2),
            text: "type 2".to_owned(),
        },
        Change {
            words: span(2, 3),
            text: "type 2 diabetes".to_owned(),
        },
    ];
    let before = Before {
        blocked: &[span(1, 3)],
        applied: &applied,
        ..Before::NONE
    };
    let answers = Answers::Given(vec![yes()]);
    let settled = settle(&c, &offers, &offers, &answers, &before, &context());
    assert_eq!(
        settled
            .iter()
            .map(|p| p.decided.clone())
            .collect::<Vec<_>>(),
        [Decided::Refused {
            yes: None,
            rule: Refusal::ReadsTwice,
            similarity: None,
        }]
    );
}

/// What the gate makes of a yes to "two diabetes" -> "type 2 diabetes"
/// opening the chunk "two diabetes daily", read after `previous` with the
/// changes `applied` in it.
fn settle_after(previous: &Chunk, applied: &[Change]) -> Vec<NewProposal> {
    let c = chunk("two diabetes daily", &[]);
    let offers = [offer(&c, "two diabetes", 0, "type 2 diabetes")];
    let before = Before {
        previous: Some(Neighbour {
            chunk: previous,
            applied,
        }),
        ..Before::NONE
    };
    settle(
        &c,
        &offers,
        &offers,
        &Answers::Given(vec![yes()]),
        &before,
        &context(),
    )
}

/// Whether `settled` is one yes refused for reading twice.
fn refused_as_reading_twice(settled: &[NewProposal]) -> bool {
    matches!(
        settled,
        [NewProposal {
            decided: Decided::Refused {
                rule: Refusal::ReadsTwice,
                ..
            },
            ..
        }]
    )
}

/// Acceptance (#331): a yes opening a chunk is gated after the chunk
/// before it, with that chunk's changes in place: one that would repeat a
/// change to its last word is refused as reading twice, and the same yes
/// after other words is applied.
#[test]
fn a_yes_after_a_neighbours_change_is_gated_with_it_in_place() {
    let previous = chunk("she has tyype", &[]);
    let type_at_2 = [Change {
        words: span(2, 2),
        text: "type".to_owned(),
    }];
    let beside = settle_after(&previous, &type_at_2);
    assert!(refused_as_reading_twice(&beside), "{beside:?}");
    let other = settle_after(&chunk("she has a", &[]), &[]);
    assert_eq!(
        summary(&other),
        [(span(0, 1), "type 2 diabetes", "applied")]
    );
}

/// A neighbour whose changes share words leaves no text for rule 5 to
/// read: each yes is refused as reading twice, as for the chunk's own.
#[test]
fn a_neighbours_changes_that_share_words_refuse_every_yes() {
    let previous = chunk("she has a tyype", &[]);
    let clash = [
        Change {
            words: span(2, 3),
            text: "a type".to_owned(),
        },
        Change {
            words: span(3, 3),
            text: "type".to_owned(),
        },
    ];
    let settled = settle_after(&previous, &clash);
    assert!(refused_as_reading_twice(&settled), "{settled:?}");
}

/// Acceptance (#396): a yes stopped for its known words doesn't hold them:
/// another yes on words that overlap them is applied, whichever comes
/// first, and only the stopped one is refused.
#[test]
fn a_yes_stopped_for_known_words_lets_another_on_them_through() {
    let c = chunk("take a bloody pinne daily", &[]);
    let known = Offer {
        heard: HeardWords::AllKnown,
        ..offer(&c, "bloody", 0, "blood")
    };
    let suspect = offer(&c, "a bloody pinne", 0, "amlodipine");
    let stopped = (span(2, 2), "blood", "refused");
    let applied = (span(1, 3), "amlodipine", "applied");
    for (offers, want) in [
        ([known.clone(), suspect.clone()], [stopped, applied]),
        ([suspect, known], [applied, stopped]),
    ] {
        let answers = Answers::Given(vec![yes(), yes()]);
        let settled = settle(&c, &offers, &offers, &answers, &Before::NONE, &context());
        assert_eq!(summary(&settled), want);
    }
}

/// A yes on a listed mishearing is applied though a scored offer for the
/// same term and words, all known, stands before it in the chunk: each yes
/// is judged by how it was found itself.
#[test]
fn a_yes_is_judged_by_its_own_offer() {
    let c = chunk("take a bloody pine daily", &[]);
    let listed = offer(&c, "a bloody pine", 0, "amlodipine");
    let scored = Offer {
        heard: HeardWords::AllKnown,
        ..listed.clone()
    };
    let decided = |asked: Offer| {
        let offered = [scored.clone(), listed.clone()];
        let answers = Answers::Given(vec![yes()]);
        settle(&c, &offered, &[asked], &answers, &Before::NONE, &context())[0]
            .decided
            .clone()
    };
    let applied = decided(listed.clone());
    assert!(matches!(applied, Decided::Applied { .. }), "{applied:?}");
    let stopped = decided(scored.clone());
    assert!(
        matches!(
            stopped,
            Decided::Refused {
                rule: Refusal::KnownWords,
                similarity: Some(_),
                ..
            }
        ),
        "{stopped:?}"
    );
}

/// `offer` as the hotword diff would give it, so a yes on it is held to the
/// bar.
fn held_to_the_bar(offer: Offer) -> Offer {
    Offer {
        found: Found::Hotword,
        ..offer
    }
}

/// A yes with the probability `p`.
fn yes_at(p: f64) -> Said {
    Said {
        answer: Answer::Yes,
        yes: Probability::new(p),
    }
}

/// Acceptance (#412): an unsure yes doesn't hold its words: another yes on
/// words that overlap them is applied, whichever comes first, and only the
/// unsure one is refused.
#[test]
fn an_unsure_yes_lets_another_on_its_words_through() {
    let c = chunk("take a bloody pinne daily", &[]);
    let short = held_to_the_bar(offer(&c, "bloody", 0, "blood"));
    let long = held_to_the_bar(offer(&c, "a bloody pinne", 0, "amlodipine"));
    let stopped = (span(2, 2), "blood", "refused");
    let applied = (span(1, 3), "amlodipine", "applied");
    let (unsure, sure) = (yes_at(0.84), yes_at(0.85));
    for (offers, said, want) in [
        (
            [short.clone(), long.clone()],
            [unsure, sure],
            [stopped, applied],
        ),
        ([long, short], [sure, unsure], [applied, stopped]),
    ] {
        let answers = Answers::Given(said.to_vec());
        let settled = settle(&c, &offers, &offers, &answers, &Before::NONE, &context());
        assert_eq!(summary(&settled), want);
    }
}
