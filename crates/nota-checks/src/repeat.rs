//! Whether a replacement repeats the words just before the span it
//! replaces: "type 2 diabetes" for "2 diabetes" where the chunk reads "type
//! 2 diabetes" would make it read "type type 2 diabetes". Neither source of
//! candidates offers one (the code checks spec, C4 and the hotword diff),
//! nor one that repeats the words after its span ([`repeats_after`]), and
//! the gate refuses a fix that reads words twice beside the words around
//! it once it's placed, after them as well as before, each side read apart
//! ([`readings`]).
//!
//! A replacement that is **wholly** the words before isn't a repeat here:
//! "furosemide" for "horosemi de" in "furosemide horosemi de" is a term
//! said twice, and the fix writes what was said. Only a replacement that
//! goes on past the repeated words, so its first words stand in front of
//! the span's own, is one. After the span it's the mirror: a replacement
//! that ends with the words after it, and has words of its own before
//! them.
//!
//! Words here are runs of letters and digits of any script, lowercased as
//! the gate's span match does, so case, punctuation and hyphens don't count
//! ("Type-2 diabetes" repeats "type"), "α" is a word, and an apostrophe
//! inside a word keeps it whole ("patient's" isn't "s"). Every count of
//! words is checked, so "type 2" before "diabetes" repeats too. The words
//! before or after may be across a sentence's end; a replacement that
//! repeats them is still passed over.
//!
//! **Inside a replacement** (#321), a run of words followed at once by the
//! same run reads twice too: the beam's "type type 2 diabetes". Real terms
//! double a word ("beri beri", "mahi mahi"), so a doubled run counts only
//! where the term it was offered through doesn't hold it ([`doubles_outside`]).

use std::ops::Range;

use crate::gate::fold;

/// Whether `replacement` starts with the last words of `before`, the text
/// just before its span, and goes on past them: for some count k of one or
/// more, fewer than its own words, its first k words are the last k words
/// of `before`.
///
/// ```
/// use nota_checks::repeats_before;
///
/// assert!(repeats_before("She has type", "type 2 diabetes"));
/// assert!(repeats_before("She has Type 2", "type 2 diabetes"));
/// assert!(!repeats_before("She has", "type 2 diabetes"));
/// // A term said twice.
/// assert!(!repeats_before("Then furosemide", "furosemide"));
/// ```
#[must_use]
pub fn repeats_before(before: &str, replacement: &str) -> bool {
    repeats(&words(before), &words(replacement))
}

/// Whether `replacement`'s words start with the last of `before`'s: the
/// same test as [`repeats_before`], on words already split.
pub(crate) fn repeats(before: &[String], replacement: &[String]) -> bool {
    !repeat_lengths(before, replacement).is_empty()
}

/// How many of `replacement`'s first words are the last of `before`'s, for
/// each count that is: none for a replacement wholly the words before,
/// which is a term said twice.
fn repeat_lengths(before: &[String], replacement: &[String]) -> Vec<usize> {
    // A replacement wholly the words before is a term said twice, even one
    // whose first words are also its last ("alpha beta alpha" after
    // itself, which would otherwise repeat "alpha").
    if before.ends_with(replacement) {
        return Vec::new();
    }
    // Fewer than all of the replacement's words: one wholly the words
    // before is a term said twice.
    let most = before.len().min(replacement.len().saturating_sub(1));
    (1..=most)
        .filter(|&k| before[before.len() - k..] == replacement[..k])
        .collect()
}

/// How a replacement reads words twice beside the text around it, side by
/// side: the counts of its first words that are the last words before it,
/// and of its last words that are the first words after it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Readings {
    /// The counts of its first words the words before it repeat.
    pub(crate) before: Vec<usize>,
    /// The counts of its last words the words after it repeat.
    pub(crate) after: Vec<usize>,
}

/// How `replacement`, between the texts `before` and `after`, reads words
/// twice: it starts with the last words of `before` and goes on past them
/// ([`repeats_before`]), or it ends with the first words of `after` and has
/// words of its own before them, each counted by how many words.
///
/// The gate's test for a fix in its revised text, where `before` and
/// `after` are the text on either side with the other fixes in place.
pub(crate) fn readings(before: &str, replacement: &str, after: &str) -> Readings {
    let replacement = words(replacement);
    Readings {
        before: repeat_lengths(&words(before), &replacement),
        after: after_lengths(&words(after), &replacement),
    }
}

/// Whether `replacement` ends with the first words of `after`, the text
/// just after its span, and has words of its own before them: for some
/// count k of one or more, fewer than its own words, its last k words are
/// the first k words of `after`. The mirror of [`repeats_before`]; a
/// replacement wholly the words after is a term said twice, so isn't one.
///
/// ```
/// use nota_checks::repeats_after;
///
/// assert!(repeats_after(" diabetes now", "type 2 diabetes"));
/// assert!(repeats_after(" 2 Diabetes now", "type 2 diabetes"));
/// assert!(!repeats_after(" now", "type 2 diabetes"));
/// // A term said twice.
/// assert!(!repeats_after(" furosemide then", "furosemide"));
/// ```
#[must_use]
pub fn repeats_after(after: &str, replacement: &str) -> bool {
    repeats_next(&words(after), &words(replacement))
}

/// Whether `replacement`'s words end with the first of `after`'s: the same
/// test as [`repeats_after`], on words already split.
pub(crate) fn repeats_next(after: &[String], replacement: &[String]) -> bool {
    !after_lengths(after, replacement).is_empty()
}

/// How many of `replacement`'s last words are the first of `after`'s, for
/// each count that is: none for a replacement wholly the words after,
/// which is a term said twice. The mirror of [`repeat_lengths`].
fn after_lengths(after: &[String], replacement: &[String]) -> Vec<usize> {
    if after.starts_with(replacement) {
        return Vec::new();
    }
    let most = after.len().min(replacement.len().saturating_sub(1));
    (1..=most)
        .filter(|&k| after[..k] == replacement[replacement.len() - k..])
        .collect()
}

/// Whether `replacement` holds a run of words followed at once by the same
/// run, where `term` doesn't hold that doubled run: its words, both runs,
/// aren't a stretch of `term`'s words. So "type type 2 diabetes" through
/// "type 2 diabetes" doubles outside it, and "beri beri" through "beri
/// beri" doesn't. Words are [`words`]', so "type, type" is a doubled run,
/// and a term that spells it as one word ("beriberi") doesn't hold it.
///
/// The gate's test for a replacement against the term of the candidate
/// that let it through. `TooLong` counts only ASCII letters and digits, so
/// neither side's other words are capped, and it takes time in the square
/// of the replacement's words plus their product with the term's, never
/// their cube: for each run length k it counts how many words in a row so
/// far equal the word k after them, and [`held_from`] says once, for each
/// word, how far the term holds the words from it.
pub(crate) fn doubles_outside(replacement: &str, term: &str) -> bool {
    let replacement = words(replacement);
    let held = held_from(&replacement, &words(term));
    let n = replacement.len();
    (1..=n / 2).any(|k| {
        let mut same = 0;
        (0..n - k).any(|j| {
            same = if replacement[j] == replacement[j + k] {
                same + 1
            } else {
                0
            };
            // The k words up to j each equal the word k after them: they
            // and the next k are a doubled run, from word j + 1 - k.
            same >= k && held[j + 1 - k] < 2 * k
        })
    })
}

/// For each of `replacement`'s words, how many words from it on are a
/// stretch of `term`'s: the longest run, from there, that `term` holds.
///
/// Read from the end, the words in common from replacement word i and term
/// word p are one more than from i + 1 and p + 1 where the two words are
/// equal, and none where they differ, so one row of the table is kept at a
/// time.
fn held_from(replacement: &[String], term: &[String]) -> Vec<usize> {
    let mut held = vec![0; replacement.len()];
    // The words in common from the next replacement word and term word p.
    let mut next = vec![0; term.len() + 1];
    for (i, word) in replacement.iter().enumerate().rev() {
        let mut here = vec![0; term.len() + 1];
        for (p, other) in term.iter().enumerate() {
            if word == other {
                here[p] = next[p + 1] + 1;
            }
        }
        held[i] = here.iter().copied().max().unwrap_or(0);
        next = here;
    }
    held
}

/// A text's words, split once, to read the words on either side of a place
/// in it as [`words`] reads the text on that side: the words that end by
/// the place, or start from it, and the part of a word across it. So the
/// lookup reads each window's sides as the gate reads a fix's, without
/// splitting the text again for each window. Each side is read only as far
/// as `limit` words from the place: the repeat tests read no further than
/// the replacement's own count of words.
#[derive(Debug)]
pub(crate) struct Split<'t> {
    /// The text.
    text: &'t str,
    /// Each word's bytes in the text, in order.
    spans: Vec<Range<usize>>,
    /// Each word, as [`spans`] gives it.
    words: Vec<String>,
}

impl<'t> Split<'t> {
    /// `text`'s words, split once.
    pub(crate) fn new(text: &'t str) -> Self {
        let (spans, words) = spans(text).into_iter().unzip();
        Self { text, spans, words }
    }

    /// The last `limit` words of the text before byte `at`, a character
    /// boundary: those of `words(&text[..at])`.
    pub(crate) fn before(&self, at: usize, limit: usize) -> Vec<String> {
        let whole = self.spans.partition_point(|s| s.end <= at);
        // A word across `at` has its part before as a word too; where none
        // is across, the part is empty.
        let cut = self.spans.get(whole).map_or(at, |s| s.start.min(at));
        let mut out = self.words[whole.saturating_sub(limit)..whole].to_vec();
        out.extend(words(&self.text[cut..at]));
        out.drain(..out.len().saturating_sub(limit));
        out
    }

    /// The first `limit` words of the text from byte `at`, a character
    /// boundary: those of `words(&text[at..])`.
    pub(crate) fn after(&self, at: usize, limit: usize) -> Vec<String> {
        let first = self.spans.partition_point(|s| s.end <= at);
        // The first word that ends past `at`, or its part after `at` if it
        // starts before it.
        let mut out = self
            .spans
            .get(first)
            .map_or_else(Vec::new, |s| words(&self.text[s.start.max(at)..s.end]));
        out.extend(self.words.iter().skip(first + 1).take(limit).cloned());
        out.truncate(limit);
        out
    }
}

/// The words of `s`, in order: see [`spans`].
pub(crate) fn words(s: &str) -> Vec<String> {
    spans(s).into_iter().map(|(_, word)| word).collect()
}

/// The words of `s`, in order, each with its bytes in `s`, from its first
/// character's start to its last one's end: runs of letters and digits of
/// any script, each lowercased as the gate's span match does, with an
/// apostrophe between two of them kept inside the word ("patient's" is one
/// word, so it isn't "s").
pub(crate) fn spans(s: &str) -> Vec<(Range<usize>, String)> {
    let mut out = Vec::new();
    let mut word = String::new();
    let mut start = 0;
    let mut chars = s.char_indices().peekable();
    while let Some((i, c)) = chars.next() {
        let next_in_word = chars.peek().is_some_and(|&(_, n)| n.is_alphanumeric());
        if c.is_alphanumeric() {
            if word.is_empty() {
                start = i;
            }
            word.push(fold(c));
        } else if matches!(c, '\'' | '\u{2019}') && !word.is_empty() && next_in_word {
            word.push('\'');
        } else if !word.is_empty() {
            out.push((start..i, std::mem::take(&mut word)));
        }
    }
    if !word.is_empty() {
        out.push((start..s.len(), word));
    }
    out
}

#[cfg(test)]
mod tests;
