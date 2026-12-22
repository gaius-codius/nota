//! Unit tests for the hotword diff, on invented chunks.

use super::*;

/// The words of `text`, split on whitespace.
fn words(text: &str) -> Vec<&str> {
    text.split_whitespace().collect()
}

/// The candidates for `heard` against `boosted` with `terms` listed.
fn found(heard: &str, boosted: &str, terms: &[&str]) -> Vec<HotwordCandidate> {
    propose(
        &words(heard),
        &words(boosted),
        &HotwordList::new(terms.iter().copied()),
    )
    .unwrap()
}

/// What a candidate changes, as `heard -> replacement (term, word)`.
fn changes(candidates: &[HotwordCandidate]) -> Vec<String> {
    candidates
        .iter()
        .map(|c| {
            format!(
                "{} -> {} ({}, {})",
                c.heard_text, c.replacement, c.term, c.word
            )
        })
        .collect()
}

/// A mishearing the beam pass corrects to a listed term is a candidate,
/// with the heard words' positions and the beam's own spelling.
#[test]
fn a_listed_term_brought_in_by_the_beam_is_a_candidate() {
    let got = found(
        "we start amylo diping daily",
        "we start amlodipine daily",
        &["amlodipine"],
    );
    assert_eq!(
        changes(&got),
        ["amylo diping -> amlodipine (amlodipine, amlodipine)"]
    );
    assert_eq!(got[0].heard, 2..4);
    assert!((got[0].similarity - 6.0 / 7.0).abs() < 1e-12, "{got:?}");
}

/// A term of several words comes in by one of its listed words, which the
/// candidate names for the gate.
#[test]
fn a_term_of_several_words_comes_in_by_one() {
    let got = found(
        "he had varycous veins",
        "he had varicose veins",
        &["varicose veins"],
    );
    assert_eq!(
        changes(&got),
        ["varycous -> varicose (varicose veins, varicose)"]
    );
}

/// A sentence the beam drops is a difference with no boosted words, so it
/// never becomes a candidate, whatever it held.
#[test]
fn a_dropped_sentence_is_no_candidate() {
    let got = found(
        "the plan. we then review amlodipine weekly. good",
        "the plan. good",
        &["amlodipine"],
    );
    assert_eq!(changes(&got), Vec::<String>::new());
}

/// A difference whose heard words already hold a listed word proposes
/// nothing, as in the bench: "self care" to "self-care" isn't new.
#[test]
fn a_term_already_heard_is_not_proposed_again() {
    let got = found(
        "good self care matters",
        "good self-care matters",
        &["self-care"],
    );
    assert_eq!(changes(&got), Vec::<String>::new());
}

/// T2's hotword offers on words heard right: a listed term isn't proposed
/// for its own plural, alone or beside another word.
#[test]
fn a_term_is_not_proposed_for_its_plural() {
    for heard in ["the dinosaurs died", "the dinosaurs. They died"] {
        let got = found(heard, "the dinosaur died", &["dinosaur"]);
        assert_eq!(changes(&got), Vec::<String>::new(), "{heard}");
    }
    // Misheard, it is.
    let got = found("the dinosores died", "the dinosaur died", &["dinosaur"]);
    assert_eq!(
        changes(&got),
        ["dinosores -> dinosaur (dinosaur, dinosaur)"]
    );
}

/// A difference that only puts an apostrophe back loses nothing, as the gate
/// finds, though without one "Wallaces" reads as a plural.
#[test]
fn a_term_is_proposed_for_its_missing_apostrophe() {
    let got = found(
        "past Wallaces line",
        "past Wallace's line",
        &["Wallace's Line"],
    );
    assert_eq!(
        changes(&got),
        ["Wallaces -> Wallace's (Wallace's Line, wallace)"]
    );
}

/// Of two listed terms a difference brings in, the one not heard already
/// names it, whichever is listed first, so the gate can let it through.
#[test]
fn a_term_not_heard_yet_names_the_difference() {
    for list in [
        ["Crohn's disease", "colitis"],
        ["colitis", "Crohn's disease"],
    ] {
        let got = found("has Crohns collitis now", "has Crohn's colitis now", &list);
        assert_eq!(
            changes(&got),
            ["Crohns collitis -> Crohn's colitis (colitis, colitis)"],
            "{list:?}"
        );
    }
    // With no other, the gate would refuse it.
    let got = found(
        "has Crohns collitis now",
        "has Crohn's colitis now",
        &["Crohn's disease"],
    );
    assert_eq!(changes(&got), Vec::<String>::new());
}

/// A difference that puts one term right and loses another's plural isn't
/// proposed, whichever is listed first: the gate is given only one of them.
#[test]
fn a_difference_that_loses_another_terms_plural_is_not_proposed() {
    for list in [["amlodipine", "dinosaur"], ["dinosaur", "amlodipine"]] {
        let got = found(
            "two dinosaurs amylodipin now",
            "two dinosaur amlodipine now",
            &list,
        );
        assert_eq!(changes(&got), Vec::<String>::new(), "{list:?}");
    }
}

/// A difference that brings in a listed word but sounds unlike what was
/// heard (C1 under 0.6) is refused: a long span replaced by one term.
#[test]
fn a_replacement_unlike_the_heard_words_is_refused() {
    let got = found(
        "notes say the patient gained weight. so",
        "notes say Node safety so",
        &["safety"],
    );
    assert_eq!(changes(&got), Vec::<String>::new());
}

/// A word the beam inserts has no heard words, which C1 scores 0, so an
/// insertion is never a candidate.
#[test]
fn an_inserted_term_is_no_candidate() {
    let got = found("take it daily", "take amlodipine it daily", &["amlodipine"]);
    assert_eq!(changes(&got), Vec::<String>::new());
}

/// Words of three characters or fewer aren't listed, as in `propose.py`:
/// "gp" in "gp review" introduces nothing, "review" does.
#[test]
fn short_words_of_a_term_are_not_listed() {
    let list = HotwordList::new(["gp review"]);
    assert_eq!(list.words, BTreeSet::from(["review".to_owned()]));
    let got = found("see the cheap", "see the gp", &["gp review"]);
    assert_eq!(changes(&got), Vec::<String>::new());
}

/// Digits count in the similarity, as in C1 (where `propose.py` dropped
/// them): "h b a one c" against `HbA1c` is scored on "hbaonec" and
/// "hba1c", 2 × 4 / 12.
#[test]
fn digits_count_in_the_similarity() {
    let got = found(
        "check the h b a one c level",
        "check the HbA1c level",
        &["HbA1c"],
    );
    assert_eq!(changes(&got), ["h b a one c -> HbA1c (HbA1c, hba1c)"]);
    assert!((got[0].similarity - 8.0 / 12.0).abs() < 1e-12, "{got:?}");
}

/// When two listed terms could name a candidate, the first in list order
/// does.
#[test]
fn the_first_listed_term_names_the_candidate() {
    let got = found(
        "a progressing breathliness",
        "a progressive breathlessness",
        &["exertional breathlessness", "breathlessness"],
    );
    assert_eq!(
        changes(&got),
        [
            "progressing breathliness -> progressive breathlessness (exertional breathlessness, breathlessness)"
        ]
    );
}

/// A chunk over the word limit gives no candidates rather than an
/// unbounded comparison.
#[test]
fn a_chunk_over_the_word_limit_is_refused() {
    let long = vec!["word"; MAX_WORDS + 1];
    assert_eq!(
        propose(&long, &["word"], &HotwordList::default()),
        Err(TooManyWords)
    );
    assert_eq!(
        propose(&["word"], &long, &HotwordList::default()),
        Err(TooManyWords)
    );
    assert!(propose(&long[..MAX_WORDS], &["word"], &HotwordList::default()).is_ok());
}

/// The differences are difflib's opcodes without the equal runs: a
/// replacement, a deletion and an insertion, each where Python puts it.
#[test]
fn the_differences_are_difflibs() {
    let a = ["a", "b", "c", "d", "e"];
    let b = ["a", "x", "c", "e", "f"];
    // Python: [('equal',0,1,0,1), ('replace',1,2,1,2), ('equal',2,3,2,3),
    // ('delete',3,4,3,3), ('equal',4,5,3,4), ('insert',5,5,4,5)].
    assert_eq!(
        differences(&a, &b),
        [(1..2, 1..2), (3..4, 3..3), (5..5, 4..5)]
    );
}

/// difflib finds the leftmost longest block first, so a repeated word
/// lines up where Python lines it up.
#[test]
fn a_repeated_word_lines_up_as_in_python() {
    let a = ["x", "y", "x"];
    let b = ["x"];
    // Python: [('equal',0,1,0,1), ('delete',1,3,1,1)].
    assert_eq!(differences(&a, &b), [(1..3, 1..1)]);
}

/// A beam text that only lost sentences gives nothing, even where the
/// matching pairs a lost word with a kept one: here difflib lines up the
/// kept "Care." words with the heard ones so that a lost "Cared." sits
/// opposite a kept "Care.", which would read as a listed word coming in.
#[test]
fn a_beam_text_that_only_lost_words_gives_nothing_however_it_aligns() {
    let list = HotwordList::new(["care"]);
    let heard = ["Care.", "Cared.", "Care.", "Care.", "Cared."];
    let boosted = ["Care.", "Care.", "Care."];
    assert_eq!(propose(&heard, &boosted, &list).unwrap(), Vec::new());
}

/// Another alignment of a beam text that only lost words: difflib lines
/// "take it" up with its first occurrence, setting the kept "amlodipine"
/// opposite the heard "amlodipin". It gives nothing.
#[test]
fn a_lost_repeat_isnt_read_as_a_replacement() {
    let list = HotwordList::new(["amlodipine"]);
    let heard: Vec<&str> = "amlodipin take it daily amlodipine now take it"
        .split(' ')
        .collect();
    let boosted = ["amlodipine", "take", "it"];
    assert_eq!(propose(&heard, &boosted, &list).unwrap(), Vec::new());
}

/// The matching blocks of the words of `a` and `b`, as the `(a, b, len)`
/// triples Python's `get_matching_blocks` prints.
fn blocks(a: &str, b: &str) -> Vec<(usize, usize, usize)> {
    matching_blocks(&words(a), &words(b))
        .iter()
        .map(|block| (block.a, block.b, block.len))
        .collect()
}

/// Two blocks that touch in `b` but have a word between them in `a` stay
/// two blocks, as in Python: only blocks touching on both sides are one.
#[test]
fn blocks_touching_only_in_b_stay_apart() {
    // Python: [(3, 0, 2), (6, 2, 2), (8, 4, 0)].
    assert_eq!(
        blocks("p q r A B X C D", "A B C D"),
        [(3, 0, 2), (6, 2, 2), (8, 4, 0)]
    );
}

/// The same with the sides swapped: touching in `a`, a word between them
/// in `b`.
#[test]
fn blocks_touching_only_in_a_stay_apart() {
    // Python: [(0, 3, 2), (2, 6, 2), (4, 8, 0)].
    assert_eq!(
        blocks("A B C D", "p q r A B X C D"),
        [(0, 3, 2), (2, 6, 2), (4, 8, 0)]
    );
}

/// A block before the longest one is found too, by matching the region
/// left of it.
#[test]
fn a_block_left_of_the_longest_is_found() {
    // Python: [(0, 0, 1), (1, 2, 2), (3, 4, 0)].
    assert_eq!(
        blocks("x A B", "x y A B"),
        [(0, 0, 1), (1, 2, 2), (3, 4, 0)]
    );
}

/// A block after the longest one is found too, by matching the region
/// right of it, on whichever side the longest block starts late.
#[test]
fn a_block_right_of_the_longest_is_found() {
    // Python: [(3, 0, 2), (5, 3, 1), (6, 4, 0)].
    assert_eq!(
        blocks("p q r A B C", "A B Y C"),
        [(3, 0, 2), (5, 3, 1), (6, 4, 0)]
    );
    // Python: [(0, 3, 2), (3, 5, 1), (4, 6, 0)].
    assert_eq!(
        blocks("A B Y C", "p q r A B C"),
        [(0, 3, 2), (3, 5, 1), (4, 6, 0)]
    );
}

/// The word limit holds on the boosted side too: exactly [`MAX_WORDS`]
/// words are compared.
#[test]
fn a_chunk_at_the_word_limit_is_compared() {
    let long = vec!["word"; MAX_WORDS];
    assert_eq!(
        propose(&["word"], &long, &HotwordList::default()),
        Ok(Vec::new())
    );
    assert_eq!(
        propose(&long, &["word"], &HotwordList::default()),
        Ok(Vec::new())
    );
}

/// A word of exactly [`MIN_LISTED_WORD`] characters isn't listed: "ace"
/// in "ace inhibitor" isn't, "inhibitor" is.
#[test]
fn a_word_at_the_listed_length_is_not_listed() {
    let list = HotwordList::new(["ace inhibitor"]);
    assert_eq!(list.words, BTreeSet::from(["inhibitor".to_owned()]));
}

/// The word-limit error says what the limit is.
#[test]
fn too_many_words_names_the_limit() {
    assert_eq!(
        TooManyWords.to_string(),
        "too many words to compare: over 2000"
    );
}

/// A beam text that repeats the heard word before the difference gives
/// nothing there: "type 2 diabetes" for "to diabeetus" after "type" would
/// make the text read "type type 2 diabetes".
#[test]
fn boosted_words_that_repeat_the_word_before_are_not_a_candidate() {
    let got = found(
        "she has type to diabeetus now",
        "she has type type 2 diabetes now",
        &["type 2 diabetes"],
    );
    assert_eq!(changes(&got), Vec::<String>::new());
}

/// The same boosted words with another word before them are a candidate.
#[test]
fn boosted_words_after_another_word_are_a_candidate() {
    let got = found(
        "she has to diabeetus now",
        "she has type 2 diabetes now",
        &["type 2 diabetes"],
    );
    assert_eq!(
        changes(&got),
        ["to diabeetus -> type 2 diabetes (type 2 diabetes, type)"]
    );
}

/// Acceptance (#343): a beam text that ends with the heard word after the
/// difference, with words of its own before it, gives nothing there:
/// "type 2 diabetes" for "tyipe to diabeetus" before "diabetes" would make
/// the text read "diabetes" twice.
#[test]
fn boosted_words_that_repeat_the_word_after_are_not_a_candidate() {
    let got = found(
        "she has tyipe to diabeetus diabetes now",
        "she has type 2 diabetes diabetes now",
        &["type 2 diabetes"],
    );
    assert_eq!(changes(&got), Vec::<String>::new());
}

/// Two words after count too: "2 diabetes" after the difference.
#[test]
fn boosted_words_that_repeat_two_words_after_are_not_a_candidate() {
    let got = found(
        "she has tyipe to diabeetus 2 diabetes now",
        "she has type 2 diabetes 2 diabetes now",
        &["type 2 diabetes"],
    );
    assert_eq!(changes(&got), Vec::<String>::new());
}

/// Acceptance (#343): boosted words that are wholly the heard word after
/// the difference are a term said twice, and still a candidate.
#[test]
fn boosted_words_wholly_the_word_after_are_a_candidate() {
    let got = found(
        "then furrow semide furosemide now",
        "then furosemide furosemide now",
        &["furosemide"],
    );
    assert_eq!(
        changes(&got),
        ["furrow semide -> furosemide (furosemide, furosemide)"]
    );
}

/// What the gate looks for in each candidate's replacement.
fn gate_terms(candidates: &[HotwordCandidate]) -> Vec<&str> {
    candidates.iter().map(HotwordCandidate::gate_term).collect()
}

/// A term that doubles a word, which the beam brings in whole, is what
/// the gate looks for, so the gate reads the doubled word as the term's.
#[test]
fn a_doubled_term_brought_in_whole_is_the_gate_term() {
    let got = found("she had may he may he", "she had mahi mahi", &["mahi mahi"]);
    assert_eq!(
        changes(&got),
        ["may he may he -> mahi mahi (mahi mahi, mahi)"]
    );
    assert_eq!(gate_terms(&got), ["mahi mahi"]);
}

/// The gate's letters decide whether the replacement holds the term, so
/// case and punctuation don't count: "Mahi-Mahi" holds "mahi mahi".
#[test]
fn a_term_held_in_other_case_and_punctuation_is_the_gate_term() {
    let got = found("she had may he may he", "she had Mahi-Mahi", &["mahi mahi"]);
    assert_eq!(gate_terms(&got), ["mahi mahi"]);
}

/// A term the beam brings in by one of its words leaves that word as what
/// the gate looks for: the replacement doesn't hold the whole term.
#[test]
fn a_term_brought_in_by_one_word_leaves_that_word_the_gate_term() {
    let got = found(
        "he had varycous veins",
        "he had varicose veins",
        &["varicose veins"],
    );
    assert_eq!(gate_terms(&got), ["varicose"]);
}

/// Acceptance (#332): boosted words that double a word their gate term
/// doesn't hold ("type type 2 diabetes" through "type 2 diabetes") aren't
/// a candidate: the gate would refuse them as reading twice.
#[test]
fn boosted_words_that_double_a_word_their_term_does_not_are_not_a_candidate() {
    let got = found(
        "she has tyipe to diabeetus now",
        "she has type type 2 diabetes now",
        &["type 2 diabetes"],
    );
    assert_eq!(changes(&got), Vec::<String>::new());
}

/// A doubled run of two words across a comma is one too.
#[test]
fn boosted_words_that_double_two_words_are_not_a_candidate() {
    let got = found(
        "she has atreal flutta atreal flutta now",
        "she has atrial flutter, atrial flutter now",
        &["atrial flutter"],
    );
    assert_eq!(changes(&got), Vec::<String>::new());
}

/// A term that doubles a word but isn't held whole leaves its listed word
/// as the gate term, which doesn't hold the doubled word: no candidate.
#[test]
fn a_doubled_word_of_a_term_not_held_whole_is_not_a_candidate() {
    let got = found(
        "she had berry berry once",
        "she had beri beri once",
        &["beri beri disease"],
    );
    assert_eq!(changes(&got), Vec::<String>::new());
}

/// Acceptance (#332): a listed term that doubles a word and is held whole
/// is offered even when an earlier listed term shares its word: the diff
/// names the first term, in list order, whose gate term holds every
/// doubled run, as the gate picks among its offers.
#[test]
fn a_doubled_term_after_a_shorter_one_is_still_offered() {
    let got = found(
        "she had may he may he once",
        "she had mahi mahi once",
        &["mahi", "mahi mahi"],
    );
    assert_eq!(
        changes(&got),
        ["may he may he -> mahi mahi (mahi mahi, mahi)"]
    );
    assert_eq!(gate_terms(&got), ["mahi mahi"]);
}

/// With no listed term that holds the doubled run, the first term still
/// names the difference, and rule 5 drops it.
#[test]
fn a_doubled_run_no_term_holds_is_dropped_whatever_the_list_order() {
    let got = found(
        "she had may he may he once",
        "she had mahi mahi once",
        &["mahi", "mahi fish"],
    );
    assert_eq!(changes(&got), Vec::<String>::new());
}
