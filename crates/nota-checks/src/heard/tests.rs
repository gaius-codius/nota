use super::*;

/// Whether `heard` holds `term`, both as text.
fn holds(heard: &str, term: &str) -> bool {
    holds_term(&Words::of(heard), &Words::of(term))
}

/// T2's lost neighbours: the term's words in order, whichever side the
/// other word is on, whatever the case.
#[test]
fn a_term_beside_other_words_is_held() {
    assert!(holds("a mass extinction", "mass extinction"));
    assert!(holds("Plate Tectonics came", "plate tectonics"));
    assert!(holds("across Wallace's line", "Wallace's Line"));
    assert!(holds("the big amlodipine dose", "amlodipine"));
}

/// A hyphen ends a word, so the rest of a hyphenated word is beside the
/// term, before it or after it.
#[test]
fn a_term_in_a_hyphenated_word_is_held() {
    assert!(holds("mid-Holocene", "Holocene"));
    assert!(holds("NSAID-induced", "NSAID"));
    assert!(holds("post-mass-extinction", "mass extinction"));
}

/// The plural is of the term's last word, alone or beside others.
#[test]
fn a_terms_plural_is_held() {
    assert!(holds("prokaryotes", "prokaryote"));
    assert!(holds("mass extinctions", "mass extinction"));
    assert!(holds("trilobites. They were", "trilobite"));
    assert!(holds("mid-ocean ridges", "mid-ocean ridge"));
    // Only the last word's: this isn't the term's plural.
    assert!(!holds("masses extinction", "mass extinction"));
}

/// Words that are exactly the term lose nothing to it, however they're
/// written.
#[test]
fn the_term_alone_is_not_held() {
    assert!(!holds("mass extinction", "mass extinction"));
    assert!(!holds("wallaces line", "Wallace's Line"));
    assert!(!holds("Mid Ocean-Ridge", "mid-ocean ridge"));
}

/// The words must be the term's, whole, together and in order.
#[test]
fn other_words_do_not_hold_a_term() {
    assert!(!holds("a bloody pine", "amlodipine"));
    assert!(!holds("extinction mass event", "mass extinction"));
    assert!(!holds("mass marine extinction", "mass extinction"));
    assert!(!holds("the coholocene", "Holocene"));
    // Fewer words than the term.
    assert!(!holds("extinctions", "mass extinction"));
}

/// A term split or joined differently is a mishearing, not the term.
#[test]
fn a_term_split_differently_is_not_held() {
    assert!(!holds("pro karyotes", "prokaryote"));
    assert!(!holds("the betablocker", "beta blocker"));
}

/// An apostrophe doesn't count, so a possessive is kept as a plural is.
#[test]
fn a_possessive_is_held() {
    assert!(holds("Burgess Shale's", "Burgess Shale"));
    assert!(holds("Darwin\u{2019}s", "Darwin"));
    // After a letter that takes "es", as its plural does.
    assert!(holds("Archaeopteryx's", "Archaeopteryx"));
    assert!(holds("the virus's", "virus"));
    // Not the misspelling that dropping the apostrophe would leave.
    assert!(!holds("viruss", "virus"));
}

/// A term with no letters or digits is held by nothing.
#[test]
fn a_term_with_no_words_is_not_held() {
    assert!(!holds("any words", "--"));
    assert!(!holds("", ""));
}

/// Whether putting `term` in place of the first `window` in `text` keeps
/// every place there that reads as "heart failure".
fn kept(text: &str, window: &str, term: &str) -> bool {
    let start = text.find(window).expect("the window is in the text");
    let known = Words::of("heart failure");
    let right = places(text, [&known].into_iter());
    assert!(!right.is_empty(), "{text:?} doesn't read as the term"); // check-bound
    let (span, term) = (start..start + window.len(), Words::of(term));
    right.iter().all(|place| place.kept_by(&span, &term))
}

/// Words that read as a term are kept by a window clear of them on either
/// side, and by a longer term that holds theirs over a window that holds
/// them and more, on either side.
#[test]
fn a_longer_term_over_more_words_keeps_a_place() {
    let longer = "congestive heart failure";
    assert!(kept("congested heart failure", "congested", longer));
    assert!(kept("heart failure congested", "congested", longer));
    assert!(kept(
        "congested heart failure",
        "congested heart failure",
        longer
    ));
    assert!(kept(
        "heart failure clinnic",
        "heart failure clinnic",
        "heart failure clinic"
    ));
}

/// They aren't kept by a term that doesn't hold theirs, by a window that
/// cuts them on either side, or by one that is just them, in the plural; nor
/// is a plural by a longer term in the singular.
#[test]
fn a_place_is_not_kept_by_part_of_it_or_another_term() {
    let longer = "congestive heart failure";
    let (before, after) = ("congested heart failure", "heart failure clinnic");
    assert!(!kept(before, before, "congenital heart defect"));
    assert!(!kept(before, "congested heart", longer));
    assert!(!kept(after, "failure clinnic", "heart failure clinic"));
    assert!(!kept("two heart failures", "heart failures", longer));
    assert!(!kept(
        "congested heart failures",
        "congested heart failures",
        longer
    ));
}
