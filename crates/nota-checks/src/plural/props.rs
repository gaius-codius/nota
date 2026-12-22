//! Property tests for the plural a fix writes.
//!
//! The contract, checked on terms of every ending and heard words of every
//! ending:
//! - no input panics;
//! - a plural is the term with its last word in a regular English plural
//!   and its other words as they are, which is all the gate accepts beside
//!   the term;
//! - none is written for heard words that don't end in "s";
//! - the plural written is found again in the text around it.

use proptest::prelude::*;

use super::*;
use crate::language::{Language, english};

/// Words of every ending the rules tell apart, and some that aren't words.
fn any_word() -> impl Strategy<Value = String> {
    let ending = prop::sample::select(vec![
        "",
        "s",
        "ss",
        "us",
        "is",
        "x",
        "z",
        "sh",
        "ch",
        "o",
        "y",
        "ay",
        "um",
        "on",
        "a",
        "se",
        "ce",
        "ses",
        "ches",
        "ies",
        "'s",
        "\u{2019}s",
        "man",
        "AID",
        "S",
        "-1",
        "\u{e9}",
        ".",
    ]);
    ("[a-zA-Z]{0,6}", ending).prop_map(|(start, end)| format!("{start}{end}"))
}

/// One to three of [`any_word`]'s, joined by spaces.
fn any_phrase() -> impl Strategy<Value = String> {
    prop::collection::vec(any_word(), 1..=3).prop_map(|words| words.join(" "))
}

proptest! {
    /// The contract in the module's docs.
    #[test]
    fn a_plural_is_the_terms_regular_one(heard in any_phrase(), term in any_phrase()) {
        if let Some(plural) = english().plural_for(&heard, &term) {
            prop_assert!(heard.trim_end_matches(|c: char| !c.is_alphanumeric()).ends_with(['s', 'S']));
            let (mut was, mut is) = (repeat::words(&term), repeat::words(&plural));
            let (singular, last) = (was.pop().unwrap(), is.pop().unwrap());
            prop_assert!(is_english_plural(&last, &singular), "{term} -> {plural}");
            prop_assert_eq!(was, is);
            let text = format!("(the {plural}, there");
            if !"(the ".contains(&term) {
                let at = written_term(&text, &term);
                prop_assert_eq!(at.map(|r| &text[r]), Some(plural.as_str()));
            }
        }
    }

    /// Any text at all is taken without a panic.
    #[test]
    fn any_text_is_taken(heard in any::<String>(), term in any::<String>()) {
        let _ = english().plural_for(&heard, &term);
        let _ = written_term(&heard, &term);
    }
}
