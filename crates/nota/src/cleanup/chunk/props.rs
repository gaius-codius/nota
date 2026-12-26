//! Properties of settling a chunk, over random chunks, offers, decider
//! answers and the real gate's verdicts on them. The offers' windows are
//! the chunk's own words and their terms near misses of them or not, so
//! the gate places some yeses and refuses others as dissimilar, placed
//! elsewhere, already changed, on known words or unsure; its other rules (an empty, missing or
//! over-long span, a term not offered) can't arise from what clean-up
//! offers, and the gate's own properties cover them:
//!
//! - every asked candidate ends in exactly one outcome, in order, naming
//!   its heard span, term and offered words;
//! - no answer is never applied, and neither is a no;
//! - only a yes is applied, refused or covered;
//! - a fix is applied only on a yes sure enough, unless the words are a
//!   listed mishearing, and only a yes that is neither is refused as unsure;
//! - an applied fix changes the text, names words no review holds, and
//!   reads with its term in place;
//! - an applied fix's change holds the words it was offered at, never
//!   another occurrence of them;
//! - the changes of one chunk never share a word, so they go in one
//!   revision.

use std::collections::BTreeMap;

use nota_core::decide::Probability;
use proptest::prelude::*;
use proptest::strategy::ValueTree;
use proptest::test_runner::TestRunner;

use super::*;

/// The words chunks are made of: terms' near misses, hyphenated words,
/// and everyday words.
const WORDS: [&str; 10] = [
    "amylo",
    "diping",
    "dose",
    "then",
    "fallow-upp",
    "clinic",
    "the",
    "semaglotide",
    "doses",
    "plan",
];

/// The terms offered.
const TERMS: [&str; 6] = [
    "amlodipine",
    "doses",
    "follow",
    "semaglutide",
    "clinician",
    "plan",
];

/// A chunk of one to twelve words.
fn any_chunk() -> impl Strategy<Value = Chunk> {
    prop::collection::vec(prop::sample::select(&WORDS[..]), 1..12)
        .prop_map(|words| Chunk::new(key(), words.into_iter().map(|w| (w, None))).unwrap())
}

/// Offers on `chunk`: windows of one to three of its words, each with a
/// term.
fn any_offers(chunk: Chunk) -> impl Strategy<Value = Vec<Offer>> {
    let n = chunk.spans.len();
    prop::collection::vec(
        (
            0..n,
            1..=3_usize,
            prop::sample::select(&TERMS[..]),
            any::<bool>(),
            prop::sample::select(vec![Found::Alias, Found::Hotword]),
        ),
        0..8,
    )
    .prop_map(move |picks| {
        picks
            .into_iter()
            .map(|(first, len, term, known, found)| {
                let last = (first + len - 1).min(chunk.spans.len() - 1);
                let words = span(position(first), position(last));
                let bytes = chunk.bytes(words);
                Offer {
                    window: chunk.text()[bytes.clone()].to_owned(),
                    span: bytes,
                    words,
                    term: term.to_owned(),
                    replacement: term.to_owned(),
                    inside: term.to_owned(),
                    heard: if known {
                        HeardWords::AllKnown
                    } else {
                        HeardWords::Suspect
                    },
                    found,
                    origin: Origin::Learned,
                }
            })
            .collect()
    })
}

/// A decider's answers on `n` candidates: none at all, given up on, or a
/// yes or no each, with a probability or not.
fn any_answers(n: usize) -> impl Strategy<Value = Answers> {
    let said = (any::<bool>(), prop::option::of(0.0..=1.0_f64)).prop_map(|(yes, p)| Said {
        answer: if yes { Answer::Yes } else { Answer::No },
        yes: p.and_then(Probability::new),
    });
    prop_oneof![
        1 => Just(Answers::None("no answer".to_owned())),
        1 => Just(Answers::GaveUp("no server".to_owned())),
        6 => prop::collection::vec(said, n).prop_map(Answers::Given),
    ]
}

/// A chunk, its offers, the ones asked (a subset, in order), answers on
/// those, and words held by reviews.
fn any_case() -> impl Strategy<Value = (Chunk, Vec<Offer>, Vec<Offer>, Answers, Vec<WordSpan>)> {
    any_chunk()
        .prop_flat_map(|chunk| {
            let offers = any_offers(chunk.clone());
            (Just(chunk), offers)
        })
        .prop_flat_map(|(chunk, offers)| {
            let n = offers.len();
            let held = chunk.spans.len();
            (
                Just(chunk),
                Just(offers),
                prop::collection::vec(any::<bool>(), n),
                prop::collection::vec((0..held, 0..2_usize), 0..3),
            )
        })
        .prop_flat_map(|(chunk, offers, keep, held)| {
            let asked: Vec<Offer> = offers
                .iter()
                .zip(&keep)
                .filter(|(_, k)| **k)
                .map(|(o, _)| o.clone())
                .collect();
            let last = chunk.spans.len() - 1;
            let blocked: Vec<WordSpan> = held
                .into_iter()
                .map(|(first, len)| span(position(first), position((first + len).min(last))))
                .collect();
            let answers = any_answers(asked.len());
            (
                Just(chunk),
                Just(offers),
                Just(asked),
                answers,
                Just(blocked),
            )
        })
}

/// Whether the bar stops a yes `said` on `offer`: its probability is below
/// it, and the words aren't a listed mishearing.
fn held_to_bar(offer: &Offer, said: &Result<Said, Decided>) -> bool {
    let given = said.as_ref().ok().and_then(|said| said.yes);
    offer.found != Found::Alias && given.is_some_and(|yes| yes.get() < 0.85)
}

/// Whether `decided` is the gate's refusal of an unsure yes.
fn refused_as_unsure(decided: &Decided) -> bool {
    matches!(
        decided,
        Decided::Refused {
            rule: Refusal::UnsureYes,
            ..
        }
    )
}

proptest! {
    // 4096, not the usual 256: about one case in 190 stops an unsure yes.
    #![proptest_config(ProptestConfig::with_cases(4096))]

    #[test]
    fn every_candidate_ends_in_exactly_one_outcome(
        (chunk, offered, asked, answers, blocked) in any_case()
    ) {
        let before = Before { blocked: &blocked, ..Before::NONE };
        let settled = settle(&chunk, &offered, &asked, &answers, &before, &context());
        prop_assert_eq!(settled.len(), asked.len());
        let said = per_candidate(&answers, asked.len());
        let mut changes: BTreeMap<WordSpan, &str> = BTreeMap::new();
        for ((p, offer), said) in settled.iter().zip(&asked).zip(&said) {
            prop_assert_eq!(&p.proposed.heard, &offer.window);
            prop_assert_eq!(&p.proposed.term, &offer.term);
            prop_assert_eq!(p.proposed.offered, offer.words);
            let yes = matches!(said, Ok(Said { answer: Answer::Yes, .. }));
            match (&p.decided, said) {
                // With no answer, each candidate gets exactly the decision
                // its kind of no answer makes.
                (Decided::NoAnswer(_) | Decided::GaveUp(_), Err(none)) => {
                    prop_assert_eq!(&p.decided, none);
                }
                // Settling never skips: only the pre-check, before it, does.
                (Decided::NoAnswer(_) | Decided::GaveUp(_) | Decided::Skipped { .. }, Ok(_))
                | (_, Err(_)) => {
                    prop_assert!(false, "answer {:?} decided {:?}", said, p.decided);
                }
                (Decided::No { .. }, _) => prop_assert!(!yes),
                (
                    Decided::Applied { .. }
                    | Decided::Unchanged { .. }
                    | Decided::Covered { .. }
                    | Decided::Refused { .. },
                    _,
                ) => prop_assert!(yes, "{:?}", p.decided),
            }
            if refused_as_unsure(&p.decided) {
                prop_assert!(held_to_bar(offer, said), "{:?} on {:?}", said, offer);
            }
            if matches!(p.decided, Decided::Applied { .. }) {
                let words = p.proposed.words;
                prop_assert!(blocked.iter().all(|b| !b.overlaps(words)));
                // A change may be wider than its offer, where fixes share
                // a word, but always holds it.
                let at = offer.words;
                prop_assert!(words.first() <= at.first() && at.last() <= words.last(), "{:?} offered at {:?}", words, at);
                let was = &chunk.text()[chunk.bytes(words)];
                prop_assert_ne!(was, p.proposed.replacement.as_str());
                prop_assert_eq!(offer.heard, HeardWords::Suspect);
                prop_assert!(!held_to_bar(offer, said), "{:?} on {:?}", said, offer);
                prop_assert!(p.proposed.replacement.contains(offer.term.as_str()));
                // Fixes merged into one change agree on its text.
                let text = changes.entry(words).or_insert(&p.proposed.replacement);
                prop_assert_eq!(*text, p.proposed.replacement.as_str());
            } else {
                prop_assert_eq!(p.proposed.words, offer.words);
            }
        }
        let spans: Vec<WordSpan> = changes.into_keys().collect();
        for pair in spans.windows(2) {
            prop_assert!(!pair[0].overlaps(pair[1]), "{:?}", spans);
        }
    }
}

/// The cases stop unsure yeses, so the property above isn't passing on
/// cases where the bar never matters.
#[test]
fn the_cases_stop_unsure_yeses() {
    let mut runner = TestRunner::deterministic();
    let mut stopped = 0;
    for _ in 0..4096 {
        let (chunk, offered, asked, answers, blocked) =
            any_case().new_tree(&mut runner).unwrap().current();
        let before = Before {
            blocked: &blocked,
            ..Before::NONE
        };
        let settled = settle(&chunk, &offered, &asked, &answers, &before, &context());
        stopped += settled
            .iter()
            .filter(|p| refused_as_unsure(&p.decided))
            .count();
    }
    // 22 stopped with this seed.
    assert!(stopped >= 14, "{stopped} stopped"); // check-bound
}
