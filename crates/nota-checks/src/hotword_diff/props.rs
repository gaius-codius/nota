//! Property tests for the hotword diff.
//!
//! The contract, checked on every input:
//! - every candidate's term is on the list, and its word is one of that
//!   term's listed words, found among the boosted words;
//! - no candidate's heard words hold a listed word;
//! - every candidate's similarity is at least [`SIMILARITY_MIN`];
//! - no candidate's replacement repeats the heard words just before it,
//!   or ends with the heard words just after it and has words of its own
//!   before them;
//! - no candidate's replacement doubles a run of words its gate term
//!   doesn't hold;
//! - a beam pass that only drops words (a dropped sentence, or several)
//!   gives no candidate;
//! - the same heard and boosted words give no candidate;
//! - the matching blocks are real matches, in order on both sides, and
//!   never adjacent, so difflib's joining of adjacent blocks has nothing to
//!   do.

use proptest::prelude::*;
use proptest::strategy::ValueTree;
use proptest::test_runner::TestRunner;

use super::*;
use crate::gate::props::plain_holds;

/// A short word from a small alphabet, so the two sides often share words
/// and the listed words often turn up.
fn any_word() -> impl Strategy<Value = String> {
    prop_oneof![
        "[a-d]{1,6}",
        Just("amlodipine".to_owned()),
        Just("amylo".to_owned()),
        Just("Amlodipine.".to_owned()),
        Just("amlodipines".to_owned()),
        Just("care".to_owned()),
        Just("Care.".to_owned()),
        Just("cared".to_owned()),
        Just("self-care".to_owned()),
    ]
}

/// A chunk's words.
fn any_words() -> impl Strategy<Value = Vec<String>> {
    prop::collection::vec(any_word(), 0..24)
}

/// A hotword list from the same alphabet.
fn any_terms() -> impl Strategy<Value = Vec<String>> {
    prop::collection::vec(
        prop_oneof![
            "[a-d]{1,6}( [a-d]{1,6})?",
            Just("amlodipine".to_owned()),
            Just("care".to_owned()),
            Just("self-care".to_owned())
        ],
        0..5,
    )
}

/// `words` as the `&str`s [`propose`] takes.
fn refs(words: &[String]) -> Vec<&str> {
    words.iter().map(String::as_str).collect()
}

/// The positions to keep of `len` words: all but those `drop` marks.
fn kept(words: &[String], drop: &[bool]) -> Vec<String> {
    words
        .iter()
        .zip(drop.iter().chain(std::iter::repeat(&false)))
        .filter(|(_, d)| !**d)
        .map(|(w, _)| w.clone())
        .collect()
}

proptest! {
    /// Every candidate keeps the rules: its term listed, its word among the
    /// boosted words, no listed word in what it replaces, C1 high enough,
    /// no repeat of the heard words just before or just after it, and no
    /// doubled run its gate term doesn't hold.
    #[test]
    fn every_candidate_keeps_the_rules(heard in any_words(), boosted in any_words(), terms in any_terms()) {
        let list = HotwordList::new(terms.iter().map(String::as_str));
        for c in propose(&refs(&heard), &refs(&boosted), &list).unwrap() {
            let (_, listed) = list.terms.iter().find(|(t, _)| *t == c.term).unwrap();
            prop_assert!(listed.contains(&c.word), "{c:?}");
            let new: Vec<String> = c.replacement.split_whitespace().map(normalise).collect();
            prop_assert!(new.iter().flat_map(|w| parts(w)).any(|p| p == c.word), "{c:?}");
            let old: Vec<String> = heard[c.heard.clone()].iter().map(|w| normalise(w)).collect();
            prop_assert!(!list.holds_any(&old), "{c:?}");
            prop_assert_eq!(c.heard_text.clone(), heard[c.heard.clone()].join(" "));
            prop_assert!(c.similarity >= SIMILARITY_MIN, "{c:?}");
            let before = heard[..c.heard.start].join(" ");
            prop_assert!(!crate::lookup::props::repeats(&before, &c.replacement), "{before:?} {c:?}");
            let after = heard[c.heard.end..].join(" ");
            prop_assert!(!repeats_ahead(&after, &c.replacement), "{after:?} {c:?}");
            prop_assert!(!doubles_beyond(&c.replacement, c.gate_term()), "{c:?}");
            prop_assert!(!plain_holds(&c.heard_text, c.gate_term()), "{c:?}");
        }
    }

    /// A beam pass that only drops words from what was heard gives nothing.
    #[test]
    fn dropped_words_give_no_candidate(
        heard in any_words(),
        drop in prop::collection::vec(any::<bool>(), 0..24),
        terms in any_terms(),
    ) {
        let list = HotwordList::new(terms.iter().map(String::as_str));
        let boosted = kept(&heard, &drop);
        prop_assert_eq!(propose(&refs(&heard), &refs(&boosted), &list).unwrap(), Vec::new());
    }

    /// Each matching block is equal words on both sides, each starts after
    /// the last one ends on both sides, and none starts where the last one
    /// ends on both, which would make them one longer block.
    #[test]
    fn matching_blocks_are_ordered_real_and_never_adjacent(a in any_words(), b in any_words()) {
        let blocks = matching_blocks(&a, &b);
        prop_assert_eq!(blocks.last().copied(), Some(Block { a: a.len(), b: b.len(), len: 0 }));
        for block in &blocks {
            prop_assert_eq!(&a[block.a..block.a + block.len], &b[block.b..block.b + block.len]);
        }
        for pair in blocks.windows(2) {
            let (last, next) = (pair[0], pair[1]);
            prop_assert!(last.a + last.len <= next.a && last.b + last.len <= next.b, "{blocks:?}");
            prop_assert!(
                next.len == 0 || last.a + last.len != next.a || last.b + last.len != next.b,
                "{blocks:?}"
            );
        }
    }

    /// The same words on both sides differ nowhere.
    #[test]
    fn the_same_words_give_no_candidate(heard in any_words(), terms in any_terms()) {
        let list = HotwordList::new(terms.iter().map(String::as_str));
        prop_assert_eq!(propose(&refs(&heard), &refs(&heard), &list).unwrap(), Vec::new());
    }
}

/// The hotword list the planted cases use.
const PLANTED_TERM: &str = "type 2 diabetes";

/// Heard and boosted words around a planted difference: the beam heard
/// "type 2 diabetes" for "to diabeetus", after "type" or after "the", and
/// after "type" may itself repeat it.
fn any_planted() -> impl Strategy<Value = (Vec<String>, Vec<String>)> {
    (any_words(), any_words(), any::<bool>(), any::<bool>()).prop_map(
        |(before, after, after_type, beam_repeats)| {
            let first = if after_type { "type" } else { "the" };
            let mut heard = before.clone();
            heard.extend([first, "to", "diabeetus"].map(str::to_owned));
            heard.extend(after.iter().cloned());
            let mut boosted = before;
            boosted.push(first.to_owned());
            if beam_repeats {
                boosted.push("type".to_owned());
            }
            boosted.extend(["2", "diabetes"].map(str::to_owned));
            boosted.extend(after);
            (heard, boosted)
        },
    )
}

proptest! {
    /// No candidate of the planted cases repeats the heard words before it.
    #[test]
    fn no_planted_candidate_repeats_the_words_before((heard, boosted) in any_planted()) {
        let list = HotwordList::new([PLANTED_TERM]);
        for c in propose(&refs(&heard), &refs(&boosted), &list).unwrap() {
            let before = heard[..c.heard.start].join(" ");
            prop_assert!(!crate::lookup::props::repeats(&before, &c.replacement), "{before:?} {c:?}");
        }
    }
}

/// The planted cases reach rule 4: many differences pass rules 1 to 3 with
/// boosted words that repeat the heard words before them, so the property
/// above meets differences rule 4 refuses.
#[test]
fn the_planted_cases_reach_rule_4() {
    let mut runner = TestRunner::deterministic();
    let list = HotwordList::new([PLANTED_TERM]);
    let mut reached = 0;
    for _ in 0..256 {
        let (heard, boosted) = any_planted().new_tree(&mut runner).unwrap().current();
        let (heard, boosted) = (refs(&heard), refs(&boosted));
        let a: Vec<String> = heard.iter().map(|w| normalise(w)).collect();
        let b: Vec<String> = boosted.iter().map(|w| normalise(w)).collect();
        for (old, new) in differences(&a, &b) {
            let kept = candidate(
                &heard,
                &boosted,
                &a[old.clone()],
                &b[new.clone()],
                old,
                new,
                &list,
            );
            reached += usize::from(kept.is_some_and(|c| {
                crate::lookup::props::repeats(&heard[..c.heard.start].join(" "), &c.replacement)
            }));
        }
    }
    assert!(reached >= 20, "{reached} differences reach rule 4"); // check-bound
}

/// Whether `replacement`'s words hold a run followed at once by the same
/// run that `term`'s words don't hold as a stretch of them, written apart
/// from [`crate::repeat::doubles_outside`] so the properties don't check
/// it with itself: every place and length tried, words being runs of ASCII
/// letters and digits, lowercased (the chunks here have no other letters).
fn doubles_beyond(replacement: &str, term: &str) -> bool {
    let words = |s: &str| -> Vec<String> {
        s.to_ascii_lowercase()
            .split(|c: char| !c.is_ascii_alphanumeric())
            .filter(|w| !w.is_empty())
            .map(str::to_owned)
            .collect()
    };
    let (replacement, term) = (words(replacement), words(term));
    let n = replacement.len();
    (0..n).any(|i| {
        (1..=(n - i) / 2).any(|k| {
            let doubled = &replacement[i..i + 2 * k];
            doubled[..k] == doubled[k..] && !term.windows(2 * k).any(|w| w == doubled)
        })
    })
}

/// Heard and boosted words around a planted difference the words before
/// can't repeat: the beam heard "type 2 diabetes" for "tyipe to
/// diabeetus" after "the", and may double "type" inside its own words.
fn any_doubled() -> impl Strategy<Value = (Vec<String>, Vec<String>)> {
    (any_words(), any_words(), any::<bool>()).prop_map(|(before, after, doubles)| {
        let mut heard = before.clone();
        heard.extend(["the", "tyipe", "to", "diabeetus"].map(str::to_owned));
        heard.extend(after.iter().cloned());
        let mut boosted = before;
        boosted.extend(["the", "type"].map(str::to_owned));
        if doubles {
            boosted.push("type".to_owned());
        }
        boosted.extend(["2", "diabetes"].map(str::to_owned));
        boosted.extend(after);
        (heard, boosted)
    })
}

proptest! {
    /// No candidate of the doubled cases doubles a run its gate term
    /// doesn't hold.
    #[test]
    fn no_doubled_candidate_doubles_outside_its_term((heard, boosted) in any_doubled()) {
        let list = HotwordList::new([PLANTED_TERM]);
        for c in propose(&refs(&heard), &refs(&boosted), &list).unwrap() {
            prop_assert!(!doubles_beyond(&c.replacement, c.gate_term()), "{c:?}");
        }
    }
}

/// The doubled cases reach rule 5: many differences pass rules 1 to 4
/// with boosted words that double a run their gate term doesn't hold, so
/// the property above meets differences rule 5 refuses.
#[test]
fn the_doubled_cases_reach_rule_5() {
    let mut runner = TestRunner::deterministic();
    let list = HotwordList::new([PLANTED_TERM]);
    let mut reached = 0;
    for _ in 0..256 {
        let (heard, boosted) = any_doubled().new_tree(&mut runner).unwrap().current();
        let (heard, boosted) = (refs(&heard), refs(&boosted));
        let a: Vec<String> = heard.iter().map(|w| normalise(w)).collect();
        let b: Vec<String> = boosted.iter().map(|w| normalise(w)).collect();
        for (old, new) in differences(&a, &b) {
            let kept = candidate(
                &heard,
                &boosted,
                &a[old.clone()],
                &b[new.clone()],
                old,
                new,
                &list,
            );
            reached += usize::from(kept.is_some_and(|c| {
                !crate::lookup::props::repeats(&heard[..c.heard.start].join(" "), &c.replacement)
                    && doubles_beyond(&c.replacement, c.gate_term())
            }));
        }
    }
    assert!(reached >= 20, "{reached} differences reach rule 5"); // check-bound
}

/// Whether `replacement` ends with the first words of `after` and has
/// words of its own before them, and isn't wholly `after`'s first words,
/// written apart from [`crate::repeat::repeats_after`] so the properties
/// don't check it with itself: every count of words tried, words being
/// runs of ASCII letters and digits, lowercased (the chunks here have no
/// other letters).
fn repeats_ahead(after: &str, replacement: &str) -> bool {
    let words = |s: &str| -> Vec<String> {
        s.to_ascii_lowercase()
            .split(|c: char| !c.is_ascii_alphanumeric())
            .filter(|w| !w.is_empty())
            .map(str::to_owned)
            .collect()
    };
    let (after, replacement) = (words(after), words(replacement));
    let n = replacement.len();
    !after.starts_with(&replacement) && (1..n).any(|k| after.starts_with(&replacement[n - k..]))
}

/// Heard and boosted words around a planted difference the words before
/// can't repeat: the beam heard "type 2 diabetes" for "tyipe to
/// diabeetus" after "the", and before "diabetes", "2 diabetes" or "now",
/// which the boosted words may then repeat.
fn any_ahead() -> impl Strategy<Value = (Vec<String>, Vec<String>)> {
    (any_words(), any_words(), 0..3_usize).prop_map(|(before, after, next)| {
        let next: &[&str] = match next {
            0 => &["diabetes"],
            1 => &["2", "diabetes"],
            _ => &["now"],
        };
        let mut heard = before.clone();
        heard.extend(["the", "tyipe", "to", "diabeetus"].map(str::to_owned));
        heard.extend(next.iter().map(|w| (*w).to_owned()));
        heard.extend(after.iter().cloned());
        let mut boosted = before;
        boosted.extend(["the", "type", "2", "diabetes"].map(str::to_owned));
        boosted.extend(next.iter().map(|w| (*w).to_owned()));
        boosted.extend(after);
        (heard, boosted)
    })
}

proptest! {
    /// No candidate of the cases ahead repeats the heard words after it.
    #[test]
    fn no_candidate_ahead_repeats_the_words_after((heard, boosted) in any_ahead()) {
        let list = HotwordList::new([PLANTED_TERM]);
        for c in propose(&refs(&heard), &refs(&boosted), &list).unwrap() {
            let after = heard[c.heard.end..].join(" ");
            prop_assert!(!repeats_ahead(&after, &c.replacement), "{after:?} {c:?}");
        }
    }
}

/// The cases ahead reach rule 4's test after: many differences pass rules
/// 1 to 3 and the test before with boosted words that end with the heard
/// words after them, so the property above meets differences it refuses.
#[test]
fn the_cases_ahead_reach_the_test_after() {
    let mut runner = TestRunner::deterministic();
    let list = HotwordList::new([PLANTED_TERM]);
    let mut reached = 0;
    for _ in 0..256 {
        let (heard, boosted) = any_ahead().new_tree(&mut runner).unwrap().current();
        let (heard, boosted) = (refs(&heard), refs(&boosted));
        let a: Vec<String> = heard.iter().map(|w| normalise(w)).collect();
        let b: Vec<String> = boosted.iter().map(|w| normalise(w)).collect();
        for (old, new) in differences(&a, &b) {
            let kept = candidate(
                &heard,
                &boosted,
                &a[old.clone()],
                &b[new.clone()],
                old,
                new,
                &list,
            );
            reached += usize::from(kept.is_some_and(|c| {
                !crate::lookup::props::repeats(&heard[..c.heard.start].join(" "), &c.replacement)
                    && repeats_ahead(&heard[c.heard.end..].join(" "), &c.replacement)
            }));
        }
    }
    assert!(reached >= 20, "{reached} differences reach the test after"); // check-bound
}
