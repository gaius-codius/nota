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
}

/// A term with no letters or digits is held by nothing.
#[test]
fn a_term_with_no_words_is_not_held() {
    assert!(!holds("any words", "--"));
    assert!(!holds("", ""));
}
