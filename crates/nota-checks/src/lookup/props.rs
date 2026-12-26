//! Properties of the term lookup, over invented text and term lists:
//! - no candidate's window has fewer than 5 letters and digits;
//! - at most 6 candidates per chunk;
//! - no candidate's window has a word that is a term, or is a term;
//! - the term list's order, and terms listed twice, don't change the
//!   result;
//! - no two candidates share a word, and each one's span holds its window;
//! - no candidate's term repeats the words just before its window, nor
//!   those just after it, and so no fix the gate applies on a yes to each
//!   candidate does;
//! - no candidate's words in the chunk hold its term already, beside other words, in
//!   a hyphenated word or in its plural, and the gate refuses no yes to a
//!   candidate for that;
//! - a scored candidate's words are all known exactly when it was held to
//!   the usual bar, not the one for a nearly unknown word.

use proptest::prelude::*;
use proptest::strategy::ValueTree;
use proptest::test_runner::TestRunner;

use super::*;
use crate::gate::props::plain_holds;
use crate::language::english;
use crate::{Offered, Proposal, Rejection, Yes, gate, heard_words};

/// Terms the lists are drawn from: one and several words, a digit.
const TERMS: [&str; 13] = [
    "amlodipine",
    "nifedipine",
    "felodipine",
    "ibuprofen",
    "naproxen",
    "beta blocker",
    "heart failure",
    "type 1 diabetes",
    "type 2 diabetes",
    "NSAID",
    "GLP-1",
    "ramipril",
    "chronic kidney disease",
];

/// Aliases a term may have.
const ALIASES: [&str; 5] = [
    "a dlp one",
    "endside",
    "en said",
    "gee el pee one",
    "ram a pril",
];

/// Words the chunks are made of: common and function words, the terms'
/// words, mishearings, numbers and punctuation.
const WORDS: [&str; 34] = [
    "the",
    "a",
    "of",
    "and",
    "to",
    "patient",
    "dose",
    "daily",
    "with",
    "for",
    "one",
    "amlodipine",
    "amlodipin",
    "amlo",
    "dipin",
    "a",
    "dlp",
    "ibuprofin",
    "eye",
    "bee",
    "profen",
    "beta",
    "blocker",
    "bluk",
    "heart",
    "failure",
    "type",
    "diabetes",
    "endside",
    "en",
    "said",
    "2",
    "45-year-old",
    "nifedipin",
];

/// A term list: some of [`TERMS`], each with some of [`ALIASES`].
fn any_terms() -> impl Strategy<Value = Vec<Term>> {
    proptest::collection::vec(
        (
            proptest::sample::select(&TERMS[..]),
            proptest::sample::subsequence(&ALIASES[..], 0..2),
        ),
        0..10,
    )
    .prop_map(|list| {
        list.into_iter()
            .map(|(t, aliases)| Term {
                term: t.to_owned(),
                aliases: aliases.into_iter().map(str::to_owned).collect(),
                language: "en".to_owned(),
            })
            .collect()
    })
}

/// A chunk: words from [`WORDS`] and random letters, with punctuation.
fn any_text() -> impl Strategy<Value = String> {
    proptest::collection::vec(
        prop_oneof![
            4 => proptest::sample::select(&WORDS[..]).prop_map(str::to_owned),
            1 => "[a-z]{1,10}[,.]?",
        ],
        0..30,
    )
    .prop_map(|words| words.join(" "))
}

/// Phrases planted in a chunk so a term's first words come just before
/// words it may be offered for: the term heard right, or its last words
/// misheard.
const PLANTED: [&str; 8] = [
    "type 2 diabetes",
    "type 1 diabetes",
    "type 2 diabetis",
    "type two diabetes",
    "beta blocker",
    "beta bluk",
    "heart failure",
    "heart failyer",
];

/// A chunk with one of [`PLANTED`] among words from [`any_text`].
fn any_planted_text() -> impl Strategy<Value = String> {
    (
        any_text(),
        proptest::sample::select(&PLANTED[..]),
        any_text(),
    )
        .prop_map(|(before, planted, after)| format!("{before} {planted} {after}"))
}

/// Phrases planted in a chunk so a term's last words come just after words
/// it may be offered for: the term heard right, or its first words
/// misheard.
const PLANTED_AFTER: [&str; 6] = [
    "chronic kidney disease",
    "chronic kidny disease",
    "kronic kidney disease",
    "beta blocker blocker",
    "bayta bluker blocker",
    "hart failyer failure",
];

/// A chunk with one of [`PLANTED_AFTER`] among words from [`any_text`].
fn any_planted_after_text() -> impl Strategy<Value = String> {
    (
        any_text(),
        proptest::sample::select(&PLANTED_AFTER[..]),
        any_text(),
    )
        .prop_map(|(before, planted, after)| format!("{before} {planted} {after}"))
}

/// Phrases planted in a chunk that read as a term already, or nearly: as
/// its plural, in a hyphenated word, beside a longer term, or misheard.
const PLANTED_RIGHT: [&str; 8] = [
    "NSAIDs",
    "beta blockers",
    "the heart failure",
    "non-amlodipine",
    "anti-NSAID",
    "chronic kidney diseases",
    "beta blukkers",
    "amlodipins",
];

/// A chunk with one of [`PLANTED_RIGHT`] among words from [`any_text`].
fn any_planted_right_text() -> impl Strategy<Value = String> {
    (
        any_text(),
        proptest::sample::select(&PLANTED_RIGHT[..]),
        any_text(),
    )
        .prop_map(|(before, planted, after)| format!("{before} {planted} {after}"))
}

/// The candidates `terms` offer in `text`, in English, with nothing
/// rejected.
fn find(terms: &[Term], text: &str) -> Vec<Candidate> {
    Lookup::new(english(), terms).find(text, &|_, _| true)
}

proptest! {
    /// No candidate's window has fewer than 5 letters and digits.
    #[test]
    fn no_candidate_is_under_five_letters(terms in any_terms(), text in any_text()) {
        for c in find(&terms, &text) {
            prop_assert!(letters(c.window()).len() >= MIN_LETTERS, "{:?}", c);
        }
    }

    /// A chunk gets at most 6 candidates.
    #[test]
    fn at_most_six_candidates(terms in any_terms(), text in any_text()) {
        let found = find(&terms, &text);
        prop_assert!(found.len() <= MAX_CANDIDATES, "{:?}", found);
    }

    /// No candidate's window has a word that is a term, or is a term.
    #[test]
    fn no_candidate_holds_a_known_term(terms in any_terms(), text in any_text()) {
        let known: Vec<String> = terms.iter().map(|t| letters(&t.term)).collect();
        for c in find(&terms, &text) {
            let window = letters(c.window());
            prop_assert!(!known.contains(&window), "{:?}", c);
            for (word, _) in window_words(c.window()) {
                prop_assert!(!known.contains(&letters(word)), "{:?}", c);
            }
        }
    }

    /// Reversing the term list and listing a term twice change nothing.
    #[test]
    fn the_term_lists_order_doesnt_matter(terms in any_terms(), text in any_text(), shift in 0usize..10) {
        let mut other = terms.clone();
        other.reverse();
        if !other.is_empty() {
            let n = other.len();
            other.rotate_left(shift % n);
            other.push(other[0].clone());
        }
        prop_assert_eq!(find(&terms, &text), find(&other, &text));
    }

    /// No two candidates share a word, and each one's span in the chunk
    /// holds its window's words.
    #[test]
    fn candidates_are_apart_and_where_they_say(terms in any_terms(), text in any_text()) {
        let found = find(&terms, &text);
        for (i, a) in found.iter().enumerate() {
            let words: Vec<&str> = window_words(&text[a.span()]).into_iter().map(|(w, _)| w).collect();
            prop_assert_eq!(words.join(" "), a.window());
            for b in &found[i + 1..] {
                prop_assert!(a.span().end <= b.span().start || b.span().end <= a.span().start, "{:?} {:?}", a, b);
            }
        }
    }

    /// No candidate's term starts with the words just before its window and
    /// goes on past them, and no fix the gate applies on a yes to every
    /// candidate does: no revision reads them twice.
    #[test]
    fn no_candidate_or_fix_repeats_the_words_before(terms in any_terms(), text in any_planted_text()) {
        let found = find(&terms, &text);
        for c in &found {
            prop_assert!(!repeats(&text[..c.span().start], c.term()), "{:?}", c);
        }
        let gated = gate(&text, &offered(&found), &yeses(&found));
        for fix in gated.applied() {
            prop_assert!(!repeats(&text[..fix.range().start], fix.replacement()), "{:?}", fix);
        }
    }

    /// No candidate's term ends with the words just after its window and
    /// has words of its own before them, and no fix the gate applies on a
    /// yes to every candidate does.
    #[test]
    fn no_candidate_or_fix_repeats_the_words_after(terms in any_terms(), text in any_planted_after_text()) {
        let found = find(&terms, &text);
        for c in &found {
            prop_assert!(!repeats_after(&text[c.span().end..], c.term()), "{:?}", c);
        }
        let gated = gate(&text, &offered(&found), &yeses(&found));
        for fix in gated.applied() {
            prop_assert!(!repeats_after(&text[fix.range().end..], fix.replacement()), "{:?}", fix);
        }
    }
}

proptest! {
    /// No candidate's words in the chunk hold its term already, and so the gate
    /// refuses no yes to one for that.
    #[test]
    fn no_candidate_is_there_already(terms in any_terms(), text in any_planted_right_text()) {
        let found = find(&terms, &text);
        for c in &found {
            prop_assert!(!plain_holds(&text[c.span()], c.term()), "{:?}", c);
        }
        let gated = gate(&text, &offered(&found), &yeses(&found));
        for decision in gated.decisions() {
            prop_assert_ne!(decision.rejection(), Some(Rejection::TermHeard), "{:?}", found);
        }
    }
}

proptest! {
    /// The test for known words reads a scored candidate's words in the
    /// chunk as the lookup did when it chose the candidate's bar.
    #[test]
    fn known_words_are_the_ones_held_to_the_usual_bar(terms in any_terms(), text in any_text()) {
        for c in find(&terms, &text) {
            if let Matched::Scored(score) = c.matched() {
                let known = heard_words(english(), &text[c.span()]) == HeardWords::AllKnown;
                prop_assert_eq!(known, score.bar == Bar::Usual, "{:?}", c);
            }
        }
    }
}

/// Text like that gives scored candidates at both bars, so the property
/// above compares known words and suspect ones.
#[test]
fn any_text_reaches_both_bars() {
    let mut runner = TestRunner::deterministic();
    let (mut usual, mut rare) = (0, 0);
    for _ in 0..512 {
        // Drawn as the property draws them.
        let (terms, text) = (any_terms(), any_text())
            .new_tree(&mut runner)
            .unwrap()
            .current();
        for c in find(&terms, &text) {
            if let Matched::Scored(score) = c.matched() {
                match score.bar {
                    Bar::Usual => usual += 1,
                    Bar::Rare => rare += 1,
                }
            }
        }
    }
    // 161 at the usual bar and 566 at the rare one with this seed.
    assert!(usual >= 100, "{usual} at the usual bar"); // check-bound
    assert!(rare >= 400, "{rare} at the rare bar"); // check-bound
}

/// The chunks planted with words heard right reach the rule: in many, a
/// window holds a listed term already, so the property above meets terms
/// the lookup must pass over.
#[test]
fn the_planted_chunks_reach_words_heard_right() {
    let mut runner = TestRunner::deterministic();
    let mut reached = 0;
    for _ in 0..512 {
        // Drawn as the property draws them.
        let (terms, text) = (any_terms(), any_planted_right_text())
            .new_tree(&mut runner)
            .unwrap()
            .current();
        // Whether a window of a scored size holds a term already.
        let words = window_words(&text);
        reached += usize::from((1..=MAX_WORDS).any(|n| {
            words.windows(n).any(|run| {
                let window = &text[run[0].1.start..run[n - 1].1.end];
                terms.iter().any(|t| plain_holds(window, &t.term))
            })
        }));
    }
    // 180 of the 512 with this seed.
    assert!(reached >= 130, "{reached} chunks hold a term already"); // check-bound
}

/// Whether `replacement` starts with the last words of `before` and goes
/// on past them, written apart from [`crate::repeats_before`] so the
/// properties don't check it with itself: words are runs of ASCII letters
/// and digits, lowercased (the chunks here have no other letters).
pub(crate) fn repeats(before: &str, replacement: &str) -> bool {
    let (before, replacement) = (ascii_words(before), ascii_words(replacement));
    // Wholly the words before: a term said twice.
    !before.ends_with(&replacement)
        && (1..replacement.len()).any(|k| before.ends_with(&replacement[..k]))
}

/// Whether `replacement` ends with the first words of `after` and has
/// words of its own before them, written apart from
/// [`crate::repeats_after`] as [`repeats`] is from its mirror.
fn repeats_after(after: &str, replacement: &str) -> bool {
    let (after, replacement) = (ascii_words(after), ascii_words(replacement));
    // Wholly the words after: a term said twice.
    !after.starts_with(&replacement)
        && (1..replacement.len()).any(|k| after.starts_with(&replacement[replacement.len() - k..]))
}

/// The runs of ASCII letters and digits of `s`, lowercased.
fn ascii_words(s: &str) -> Vec<String> {
    s.to_ascii_lowercase()
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(str::to_owned)
        .collect()
}

/// `found` as the gate's offered list.
fn offered(found: &[Candidate]) -> Vec<Offered> {
    found
        .iter()
        .map(|c| Offered {
            window: c.window().to_owned(),
            term: c.term().to_owned(),
        })
        .collect()
}

/// A yes to each of `found`, as clean-up proposes it: the window at its
/// place, and the term in its stead.
fn yeses(found: &[Candidate]) -> Vec<Proposal> {
    found
        .iter()
        .map(|c| Proposal {
            heard: c.window().to_owned(),
            replacement: c.term().to_owned(),
            at: Some(c.span()),
            words: HeardWords::Suspect,
            yes: Yes::Sure,
        })
        .collect()
}

/// The planted chunks reach the repeat: in many, a term is offered for
/// the words after a planted phrase's first word once another word stands
/// before them, and with that first word there, nothing covers them. So
/// the property above meets terms the lookup passed over for repeating.
#[test]
fn the_planted_chunks_reach_the_repeat() {
    let mut runner = TestRunner::deterministic();
    let mut reached = 0;
    for _ in 0..256 {
        // Drawn as the property draws them.
        let (terms, text) = (any_terms(), any_planted_text())
            .new_tree(&mut runner)
            .unwrap()
            .current();
        // The planted phrase's first word, and where the words after it start.
        let Some((first, rest)) = PLANTED.iter().find_map(|p| {
            let at = text.find(p)?;
            let space = p.find(' ')?;
            Some((at..at + space, at + space + 1))
        }) else {
            continue;
        };
        let mut swapped = text.clone();
        swapped.replace_range(first.clone(), "the");
        let moved = rest - first.len() + "the".len();
        let word = &text[first];
        let offered_there = find(&terms, &swapped)
            .iter()
            .any(|c| c.span().start == moved && c.term().starts_with(word));
        let covered = find(&terms, &text)
            .iter()
            .any(|c| c.span().start <= rest && rest < c.span().end);
        reached += usize::from(offered_there && !covered);
    }
    assert!(reached >= 20, "{reached} planted chunks reach the repeat"); // check-bound
}

/// The chunks planted for the side after reach the repeat: in many, a term
/// is offered for the words before a planted phrase's last word once
/// another word stands after them, and with that last word there, nothing
/// covers them. So the property above meets terms the lookup passed over
/// for repeating the words after.
#[test]
fn the_planted_chunks_reach_the_repeat_after() {
    let mut runner = TestRunner::deterministic();
    let mut reached = 0;
    for _ in 0..256 {
        // Drawn as the property draws them.
        let (terms, text) = (any_terms(), any_planted_after_text())
            .new_tree(&mut runner)
            .unwrap()
            .current();
        // The planted phrase's last word, and where the words before it end.
        let Some((last, end)) = PLANTED_AFTER.iter().find_map(|p| {
            let at = text.find(p)?;
            let space = p.rfind(' ')?;
            Some((at + space + 1..at + p.len(), at + space))
        }) else {
            continue;
        };
        let mut swapped = text.clone();
        swapped.replace_range(last.clone(), "the");
        let word = &text[last];
        let offered_there = find(&terms, &swapped)
            .iter()
            .any(|c| c.span().end == end && c.term().ends_with(word));
        let covered = find(&terms, &text)
            .iter()
            .any(|c| c.span().start < end && end <= c.span().end);
        reached += usize::from(offered_there && !covered);
    }
    assert!(reached >= 20, "{reached} reach the repeat after"); // check-bound
}
