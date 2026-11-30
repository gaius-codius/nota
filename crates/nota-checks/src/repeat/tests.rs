//! The repeat check on the cases that bound it.

use super::*;

/// The T3 bench's fix: the replacement's first word is the word before.
#[test]
fn a_replacement_starting_with_the_word_before_repeats_it() {
    assert!(repeats_before("she has type ", "type 2 diabetes"));
}

/// Two words before, "type 2", are the replacement's first two.
#[test]
fn a_replacement_starting_with_the_two_words_before_repeats_them() {
    assert!(repeats_before("she has type 2 ", "type 2 diabetes"));
}

/// Case, punctuation and hyphens don't count: words are runs of letters
/// and digits.
#[test]
fn case_punctuation_and_hyphens_do_not_count() {
    assert!(repeats_before("She has Type-", "type 2 diabetes"));
    assert!(repeats_before("she has type.", "Type 2 diabetes"));
    assert!(repeats_before("she has type-2 ", "type 2 diabetes"));
}

/// Other words before, or none, don't repeat.
#[test]
fn other_words_before_do_not_repeat() {
    assert!(!repeats_before("she has ", "type 2 diabetes"));
    assert!(!repeats_before("", "type 2 diabetes"));
    assert!(!repeats_before("she has type ", ""));
    // Only the last words count: "type" earlier doesn't.
    assert!(!repeats_before("type of a ", "type 2 diabetes"));
    // A whole word: "types" isn't "type".
    assert!(!repeats_before("she has types ", "type 2 diabetes"));
}

/// The last words before must be the replacement's first, in order: "type
/// 1" before "type 2 diabetes" shares its first word but doesn't end on it.
#[test]
fn the_words_before_must_end_on_the_first_words() {
    assert!(!repeats_before("she has type 1 ", "type 2 diabetes"));
    assert!(!repeats_before("she has 2 type 1 ", "type 2 diabetes"));
    assert!(!repeats_before("2 ", "type 2 diabetes"));
}

/// A replacement that is wholly the words before is a term said twice,
/// not a repeat: the fix writes what was said.
#[test]
fn a_replacement_that_is_wholly_the_words_before_is_not_a_repeat() {
    assert!(!repeats_before("then furosemide ", "furosemide"));
    assert!(!repeats_before(
        "she has type 2 diabetes ",
        "type 2 diabetes"
    ));
    // One word past them is.
    assert!(repeats_before("then furosemide ", "furosemide forty"));
}

/// Words are runs of letters and digits of any script, lowercased, with an
/// apostrophe inside a word kept.
#[test]
fn words_are_letters_and_digits_of_any_script() {
    assert_eq!(
        words("Type-2 diabetes, İnhale α patient's don’t 'quoted'"),
        [
            "type",
            "2",
            "diabetes",
            "inhale",
            "α",
            "patient's",
            "don't",
            "quoted"
        ]
    );
    assert_eq!(words("  "), Vec::<String>::new());
}

/// Each word's span runs from its first character's start to its last
/// one's end.
#[test]
fn spans_hold_each_word() {
    assert_eq!(
        spans("a bé, c"),
        [
            (0..1, "a".to_owned()),
            (2..5, "bé".to_owned()),
            (7..8, "c".to_owned())
        ]
    );
    assert_eq!(
        spans(" é's x"),
        [(1..5, "é's".to_owned()), (6..7, "x".to_owned())]
    );
}

/// A possessive isn't the letter after its apostrophe: "S phase" after
/// "patient's" doesn't repeat it.
#[test]
fn a_possessive_is_one_word() {
    assert!(!repeats_before("the patient's ", "S phase"));
}

/// A letter of another script is a word: "α amylase" after "α" repeats it.
#[test]
fn a_greek_letter_is_a_word() {
    assert!(repeats_before("this is α ", "α amylase"));
}

/// A term said twice whose first word is also its last is still said
/// twice, not a repeat of that word.
#[test]
fn a_term_said_twice_that_ends_as_it_starts_does_not_repeat() {
    assert!(!repeats_before("alpha beta alpha ", "alpha beta alpha"));
    // After other words that end on its first word, it does.
    assert!(repeats_before("gamma alpha ", "alpha beta alpha"));
}

/// The beam's doubled "type" isn't in the term "type 2 diabetes": it
/// doubles outside it, and so does one of two words or a run across a
/// comma and a change of case.
#[test]
fn a_doubled_run_the_term_lacks_doubles_outside_it() {
    assert!(doubles_outside("type type 2 diabetes", "type 2 diabetes"));
    assert!(doubles_outside("she has type type", "diabetes"));
    assert!(doubles_outside("type 2 Type 2 diabetes", "type 2 diabetes"));
    assert!(doubles_outside("Type, type", "type"));
}

/// A term that holds the doubled run lets it stand, with words around it;
/// a replacement with no doubled run never doubles.
#[test]
fn a_doubled_run_the_term_holds_does_not_double_outside_it() {
    assert!(!doubles_outside("beri beri", "beri beri"));
    assert!(!doubles_outside("wet Beri-beri", "beri beri"));
    assert!(!doubles_outside("type 2 diabetes", "diabetes"));
    assert!(!doubles_outside("type to type", "type"));
    assert!(!doubles_outside("", ""));
}

/// The term must hold both runs as its words: a run it holds only once,
/// or only in its letters, isn't held.
#[test]
fn a_term_holds_a_doubled_run_only_as_words() {
    assert!(doubles_outside("beri beri", "beri"));
    assert!(doubles_outside("beri beri", "beriberi"));
    // Three times is a doubled run of one word the term holds, and of two
    // words ("beri beri beri beri" at the start of four) it doesn't.
    assert!(!doubles_outside("beri beri beri", "beri beri"));
    assert!(doubles_outside("beri beri beri beri", "beri beri"));
}

/// A doubled run is found at the replacement's end as well as its start,
/// after words that only nearly repeat.
#[test]
fn a_doubled_run_is_found_anywhere_in_the_replacement() {
    assert!(doubles_outside("a b a c c", "a"));
    assert!(doubles_outside("a b c a b c", "a b c"));
    assert!(!doubles_outside("a b c a b d", "a"));
}

/// How far the term holds the words from each word: the longest stretch
/// of its words that starts there.
#[test]
fn the_term_holds_the_longest_stretch_from_each_word() {
    let w = |s: &str| words(s);
    assert_eq!(
        held_from(&w("x beri beri y"), &w("wet beri beri")),
        [0, 2, 1, 0]
    );
    assert_eq!(held_from(&w("a b c"), &w("")), [0, 0, 0]);
    assert_eq!(held_from(&w("a a a"), &w("a a")), [2, 2, 1]);
}

/// A long term made of one word repeated, as long as the replacement,
/// holds every doubled run in it.
#[test]
fn a_long_doubled_term_is_checked_without_comparing_every_window() {
    let long = vec!["α"; 3000].join(" ");
    assert!(!doubles_outside(&long, &long));
    assert!(doubles_outside(&format!("{long} {long}"), &long));
}

/// The mirror of the test before (#343): a replacement whose last words
/// are the first words after its span, with words of its own before them,
/// repeats them, for every count of words.
#[test]
fn a_replacement_ending_with_the_words_after_repeats_them() {
    assert!(repeats_after(" diabetes now", "type 2 diabetes"));
    assert!(repeats_after(" 2 diabetes now", "type 2 diabetes"));
    assert!(repeats_after(", Diabetes-type", "type 2 diabetes"));
    assert!(!repeats_after(" now", "type 2 diabetes"));
    assert!(!repeats_after("", "type 2 diabetes"));
    assert!(!repeats_after(" diabetes", ""));
    // The words after start the same, but don't hold the whole ending.
    assert!(!repeats_after(" 2 diabetic", "type 2 diabetes"));
    assert!(!repeats_after(" diabetics", "type 2 diabetes"));
}

/// A replacement that is wholly the words after its span is a term said
/// twice, not a repeat after, even one whose first words are its last.
#[test]
fn a_replacement_wholly_the_words_after_is_a_term_said_twice() {
    assert!(!repeats_after(" furosemide then", "furosemide"));
    assert!(!repeats_after(" alpha beta alpha", "alpha beta alpha"));
    assert!(repeats_after(" furosemide then", "forty furosemide"));
}

/// The test after counts what the gate's reading of the side after does.
#[test]
fn the_test_after_is_the_gates_side_after() {
    for (after, replacement) in [
        (" diabetes now", "type 2 diabetes"),
        (" furosemide", "furosemide"),
        (" now", "type 2 diabetes"),
    ] {
        assert_eq!(
            repeats_after(after, replacement),
            !readings("", replacement, after).after.is_empty(),
            "{after:?} {replacement:?}"
        );
    }
}

/// A word across the place read is cut there, as splitting the text on
/// each side would cut it.
#[test]
fn a_split_cuts_a_word_across_the_place() {
    let split = Split::new("So kidneyé’s now");
    // "kidneyé’s" runs from byte 3; "kidney" ends at byte 9.
    assert_eq!(split.before(9, 5), words("So kidney"));
    assert_eq!(split.after(9, 5), words("é’s now"));
    assert_eq!(split.before(3, 5), words("So"));
    assert_eq!(split.after(3, 5), words("kidneyé’s now"));
    assert_eq!(words("é’s now"), ["é's", "now"]);
    // Only as far as the limit.
    assert_eq!(split.before(9, 1), words("kidney"));
    assert_eq!(split.after(9, 1), words("é’s"));
    assert_eq!(split.after(3, 0), Vec::<String>::new());
}

/// The first `limit` of `words`.
fn first(words: Vec<String>, limit: usize) -> Vec<String> {
    words.into_iter().take(limit).collect()
}

/// The last `limit` of `words`.
fn last(words: Vec<String>, limit: usize) -> Vec<String> {
    let skip = words.len().saturating_sub(limit);
    words.into_iter().skip(skip).collect()
}

proptest::proptest! {
    /// Reading a split text at any place gives the words of the text on
    /// each side of it, as far as the limit.
    #[test]
    fn a_split_reads_each_side_as_its_words(
        text in "([a-zé'’ ,.-]|[0-9]){0,40}",
        place in 0usize..64,
        limit in 0usize..8,
    ) {
        let split = Split::new(&text);
        let bounds: Vec<usize> = text.char_indices().map(|(i, _)| i).chain([text.len()]).collect();
        let at = bounds[place % bounds.len()];
        proptest::prop_assert_eq!(split.before(at, limit), last(words(&text[..at]), limit));
        proptest::prop_assert_eq!(split.after(at, limit), first(words(&text[at..]), limit));
    }
}
