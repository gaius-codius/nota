//! Whether heard words already hold a term, so that putting the term in
//! their place could only lose something: the word beside it ("a mass
//! extinction" for "mass extinction"), the rest of a hyphenated word
//! ("mid-Holocene" for "Holocene"), or its plural ("prokaryotes" for
//! "prokaryote"). The lookup doesn't offer such a term for the words (C4),
//! and the gate refuses a fix that rests on one, whichever source offered
//! it (C2).
//!
//! Words are [`repeat::words`]', without their apostrophes: runs of letters
//! and digits of any script, lowercased. So a hyphenated word is several
//! words, and case and punctuation don't count. A possessive reads as a
//! plural, and is kept as one is ("Darwin's" for "Darwin", "Archaeopteryx's"
//! for "Archaeopteryx").
//!
//! What it leaves alone:
//! - **Words that are exactly the term** hold nothing beside it, so nothing
//!   is lost. The lookup skips them as a known term; the gate lets through
//!   a fix that changes only their case or punctuation.
//! - **A term split or joined differently** ("pro karyotes", "betablockers"
//!   for "beta blocker") isn't held: those are mishearings to mend.

use std::ops::Range;

use crate::language::{is_english_plural, takes_only_es};
use crate::repeat;

/// A text's words, as [`holds_term`] compares them (the module's docs).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Words(Vec<String>);

impl Words {
    /// The words of `text`.
    pub(crate) fn of(text: &str) -> Self {
        Self(
            repeat::words(text)
                .into_iter()
                .map(|word| without_apostrophes(&word))
                .collect(),
        )
    }
}

/// `word`, as [`Words`] keeps it. A possessive "'s" after a letter whose
/// plural takes "es" becomes that plural ("virus's" is "viruses"), since
/// "viruss" is neither.
fn without_apostrophes(word: &str) -> String {
    match word.strip_suffix("'s") {
        Some(owner) if takes_only_es(owner) => format!("{}es", owner.replace('\'', "")),
        _ => word.replace('\'', ""),
    }
}

/// How a run of heard words reads as a term.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Reading {
    /// They are the term's words.
    Term,
    /// They are the term's words, the last one plural.
    Plural,
}

/// Each run of `heard`'s words that reads as `term`: its first word's
/// index, and how it reads. A term with no words has none.
///
/// The plural is English's, the one language nota has rules for: the gate
/// isn't told a term's language.
fn readings<'a>(
    heard: &'a [String],
    term: &'a [String],
) -> impl Iterator<Item = (usize, Reading)> + 'a {
    // `windows` takes no width of 0, and no run is that short.
    let runs = heard.windows(term.len().max(1)).enumerate();
    runs.filter_map(|(at, run)| {
        let (last, first) = term.split_last()?;
        let (end, start) = run.split_last()?;
        if start != first {
            None
        } else if end == last {
            Some((at, Reading::Term))
        } else {
            is_english_plural(end, last).then_some((at, Reading::Plural))
        }
    })
}

/// Whether `heard` holds `term` already: the term's words in order with
/// another word beside them, or its words with the last one plural, with or
/// without others beside them. A term with no words is never held.
pub(crate) fn holds_term(heard: &Words, term: &Words) -> bool {
    let others = heard.0.len() > term.0.len();
    readings(&heard.0, &term.0).any(|(_, reading)| others || reading == Reading::Plural)
}

/// Whether `replacement` in place of `heard` could only lose something to
/// `term`, which `heard` holds already ([`holds_term`]). The same words lose
/// nothing: only their case or punctuation changes.
pub(crate) fn loses_to(heard: &Words, replacement: &Words, term: &Words) -> bool {
    heard != replacement && holds_term(heard, term)
}

/// Whether `heard` reads somewhere as `term`'s plural, and `replacement`
/// nowhere does.
pub(crate) fn loses_plural(heard: &Words, replacement: &Words, term: &Words) -> bool {
    holds_plural(heard, term) && !holds_plural(replacement, term)
}

/// Whether `words` read somewhere as `term` with its last word in its
/// regular plural.
pub(crate) fn holds_plural(words: &Words, term: &Words) -> bool {
    readings(&words.0, &term.0).any(|(_, reading)| reading == Reading::Plural)
}

/// Where a text already reads as a term, or as its plural.
#[derive(Debug)]
pub(crate) struct Place {
    /// The words that read so, in bytes of the text.
    span: Range<usize>,
    /// Those words, as they were heard: the plural, if it was one.
    words: Words,
}

/// Every place in `text` that reads as one of `terms`, or as its plural.
pub(crate) fn places<'t>(text: &str, terms: impl Iterator<Item = &'t Words>) -> Vec<Place> {
    let (spans, heard): (Vec<Range<usize>>, Vec<String>) = repeat::spans(text)
        .into_iter()
        .map(|(span, word)| (span, without_apostrophes(&word)))
        .unzip();
    let mut out = Vec::new();
    for term in terms {
        for (at, _) in readings(&heard, &term.0) {
            let last = at + term.0.len() - 1;
            out.push(Place {
                span: spans[at].start..spans[last].end,
                words: Words(heard[at..=last].to_vec()),
            });
        }
    }
    out
}

impl Place {
    /// Whether putting `term` in place of the text at `window` keeps what
    /// this place already reads as: the window doesn't touch it, or it
    /// holds all of it and more, and `term` holds this place's words, plural
    /// or not, beside others ("congestive heart failure" for "congested
    /// heart failure", where "heart failure" is a term too, but not for
    /// "congested heart failures").
    pub(crate) fn kept_by(&self, window: &Range<usize>, term: &Words) -> bool {
        let apart = window.end <= self.span.start || self.span.end <= window.start;
        let wider =
            window.start <= self.span.start && self.span.end <= window.end && *window != self.span;
        apart || (wider && holds_term(term, &self.words))
    }
}

#[cfg(test)]
mod tests;
