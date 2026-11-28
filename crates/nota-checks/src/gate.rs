//! C2, the candidate gate: what makes a model's yes safe. A model proposes
//! a replacement for a heard span, or says yes to a candidate; whatever it
//! says, the gate applies nothing that code didn't offer for that span.
//!
//! It's the bench's gate U (`regate.py`), ported. A proposal is applied only
//! if all of these hold, checked in this order:
//! 1. the heard span is found in the chunk, on word boundaries (at its
//!    place, if the proposal names one);
//! 2. C1 ([`letter_similarity`], heard span first) is at least
//!    [`SIMILARITY_MIN`];
//! 3. an **offered** candidate's term is inside the replacement (in C1's
//!    letters, so case, spaces and punctuation don't count);
//! 4. that candidate's window shares a word with the heard span;
//!
//! and, wherever it goes and once it's placed among the fixes placed
//! before it:
//!
//! 5. the replacement doesn't read words twice inside itself where its
//!    candidate's term doesn't (wherever it goes), and the revised text
//!    doesn't read words twice beside it, nor beside any fix placed before
//!    it ([`Rejection::ReadsTwice`]).
//!
//! **Only the gate makes an [`AppliedFix`]:** its fields are private and its
//! one constructor is in this module, so holding one proves the rules
//! held. The gate reads the chunk through a shared borrow and returns a new
//! value, the revised text, so nothing it does can change the text it was
//! given.
//!
//! Where it differs from the bench, deliberately (the code checks spec, C2):
//! - **A heard span with no letters or digits is refused** ([`Rejection::EmptySpan`]).
//!   C1 scores two such strings 1, so it would pass rule 2 on its own.
//! - **A term with no letters or digits counts for nothing.** In Python an
//!   empty string is inside every replacement.
//! - **The score is compared at full precision.** The bench compared the
//!   logged score, rounded to two places, so 0.595 passed there; no bench
//!   fix falls in [0.595, 0.6), so the decisions agree.
//! - **Each fix is placed in the chunk as given,** at the first match that
//!   doesn't overlap a fix already placed; a proposal whose every match
//!   overlaps one is [`Rejection::AlreadyChanged`]. The bench replaced
//!   inside its running result, so a later span could match inside an
//!   earlier replacement. Every bench chunk revises to the same text.
//! - **A proposal may name where its span is** ([`Proposal::at`]), as
//!   clean-up's yes names the occurrence the lookup offered. Then rule 1
//!   finds the span only there, and the fix goes only there: when the same
//!   words occur twice, a yes on one never changes the other. The bench's
//!   proposals name no place.
//! - **A side C1 refuses is refused** ([`Rejection::TooLong`]): more than
//!   [`crate::MAX_LETTERS`] letters and digits. No bench span comes near.
//! - **Rule 5 is new** (#316). In the revised text, with the fixes placed
//!   so far, a fix's replacement may not start with the words just before
//!   it and go on past them, nor end with the words just after it with
//!   words of its own before them: "type 2 diabetes" for "two diabetes"
//!   after a fix to "type" would read "type type 2 diabetes". A
//!   replacement that is wholly the words beside it is a term said twice,
//!   and passes. Words are [`crate::repeats_before`]'s. The proposal that
//!   would make any placed fix read so is refused, whichever comes first
//!   in the chunk, so the fixes it does place never do. A proposal that
//!   names no place goes at the first free match where none does.
//! - **So is its inner part** (#321). A replacement that holds a run of
//!   words followed at once by the same run ("type type 2 diabetes") is
//!   refused, unless the term of the candidate that let it through holds
//!   that doubled run itself: real terms double a word ("beri beri"). Of
//!   the candidates rules 3 and 4 accept, the first whose term holds every
//!   doubled run is the one that lets it through; with none, it's refused
//!   as reading twice, after [`Rejection::AlreadyChanged`] and with C1's
//!   score, as the rest of rule 5. Words and holding are
//!   `repeat::doubles_outside`'s.
//!
//! What it shares with the bench, which callers should know:
//! - A word boundary is the edge of the chunk or a character other than an
//!   ASCII letter, digit or `'` (or `İ`, `ı`, `ſ` and the Kelvin sign, which
//!   Python's ignore-case class also matches); so "up" is found in
//!   "follow-up", and "é" is a boundary.
//! - The span is matched ignoring case, a character at a time: two
//!   characters match when they're equal or have the same simple lowercase
//!   (`İ` matches `i`). Python also folds a few pairs that don't lowercase
//!   alike (`ſ` and `s`); those don't match here.
//! - A term is found inside the replacement anywhere, even inside a longer
//!   word ("NSAID" in "NSAIDs").
//! - Words, for rule 4, are runs of `a`–`z` and `0`–`9` after lowercasing
//!   (by simple lowercase, as the span match: `İnhale` is one word,
//!   `inhale`, where Python's `lower()` splits it at a combining dot).
//! - A replacement may hold words beyond the term ("amylo edema" →
//!   "ankle oedema" through the term "oedema"), and may equal the span.

use std::collections::BTreeSet;
use std::ops::Range;

use crate::repeat::{doubles_outside, reads_twice};
use crate::similarity::{Similarity, TooLong, letter_similarity, letters};

/// The least C1 score a proposal needs: the bench's filter, used by every
/// bench script, and not yet measured beyond the bench (the code checks
/// spec, "Measuring the thresholds").
pub const SIMILARITY_MIN: f64 = 0.6; // check-bound

/// A candidate code offered for a chunk: a window of the heard text, and a
/// term it may have been meant as (C4's lookup).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Offered {
    /// The words of the chunk the term was offered for.
    pub window: String,
    /// The term.
    pub term: String,
}

/// What a model proposed: a span of the chunk as it heard it, the text to
/// put there, and where the span is, if the proposal says. A yes to a
/// candidate is the proposal of its window as the span and its term as the
/// replacement, at the window's place.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Proposal {
    /// The span of the chunk to replace.
    pub heard: String,
    /// The text to put in its place.
    pub replacement: String,
    /// Where the span is in the chunk, in bytes: the gate finds it only
    /// there, on word boundaries, and places the fix only there. With
    /// `None`, it's every match, and the fix goes at the first that doesn't
    /// overlap an earlier fix, as on the bench.
    pub at: Option<Range<usize>>,
}

/// Why the gate refused a proposal, in the order the rules are checked.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Rejection {
    /// The heard span has no letters or digits, so it can't be compared.
    EmptySpan,
    /// The heard span isn't in the chunk on word boundaries, or not at the
    /// place the proposal names (rule 1).
    SpanNotFound,
    /// The span or the replacement is longer than C1 compares.
    TooLong,
    /// C1 is below [`SIMILARITY_MIN`] (rule 2).
    Dissimilar,
    /// No offered term is inside the replacement (rule 3).
    NotOffered,
    /// An offered term is inside the replacement, but no such candidate's
    /// window shares a word with the heard span (rule 4).
    WindowElsewhere,
    /// Every rule held, but each match of the span (the one at the
    /// proposal's place, if it names one) overlaps a fix placed before it,
    /// so there was nothing left to change.
    AlreadyChanged,
    /// It reads words twice (rule 5): its replacement holds runs of words
    /// each followed at once by the same run, and no one term of the
    /// candidates that let it through holds every such doubled run; or, placed among the fixes before it, it would
    /// make the revised text read words twice, since its replacement, or a
    /// fix placed before it, starts with the words just before it and goes
    /// on past them, or ends with the words just after it and has words of
    /// its own before them.
    ReadsTwice,
}

/// A fix the gate applied: the chunk's text at `range` gives way to the
/// replacement, through an offered candidate.
///
/// Only [`gate()`] makes one: the fields are private and the one constructor
/// is the gate's own, so a value of this type shows the five rules held.
/// Reached through the gate, it compiles:
///
/// ```
/// use nota_checks::{AppliedFix, Offered, Proposal, gate, letter_similarity};
///
/// let offered = [Offered { window: "amylo diping".to_owned(), term: "amlodipine".to_owned() }];
/// let proposal = Proposal { heard: "amylo diping".to_owned(), replacement: "amlodipine".to_owned(), at: None };
/// let gated = gate("start amylo diping daily", &offered, &[proposal]);
/// let fix: &AppliedFix = gated.applied().next().unwrap();
/// assert_eq!(fix.range(), 6..18);
/// # let _ = letter_similarity;
/// ```
///
/// Built any other way, it doesn't, whether by its fields (rustdoc checks
/// the error codes only on nightly; each block differs from the one above
/// only in how it builds the fix, so privacy is what's left to fail):
///
/// ```compile_fail,E0451
/// use nota_checks::{AppliedFix, Offered, Proposal, gate, letter_similarity};
///
/// let offered = Offered { window: "amylo diping".to_owned(), term: "amlodipine".to_owned() };
/// let fix = AppliedFix {
///     range: 6..18,
///     heard: "amylo diping".to_owned(),
///     replacement: "amlodipine".to_owned(),
///     offered,
///     similarity: letter_similarity("amylo diping", "amlodipine").unwrap(),
/// };
/// # let _ = (gate, Proposal { heard: String::new(), replacement: String::new(), at: None });
/// ```
///
/// or by its constructor:
///
/// ```compile_fail,E0624
/// use nota_checks::{AppliedFix, Offered, Proposal, gate, letter_similarity};
///
/// let offered = Offered { window: "amylo diping".to_owned(), term: "amlodipine".to_owned() };
/// let similarity = letter_similarity("amylo diping", "amlodipine").unwrap();
/// let fix = AppliedFix::new(6..18, "amylo diping", "amlodipine", &offered, similarity);
/// # let _ = (gate, Proposal { heard: String::new(), replacement: String::new(), at: None });
/// ```
#[derive(Debug, Clone, PartialEq)]
pub struct AppliedFix {
    /// Where the replaced text is in the chunk, in bytes.
    range: Range<usize>,
    /// The chunk's text at `range`, as it was given.
    heard: String,
    /// The text that replaces it.
    replacement: String,
    /// The offered candidate that let it through (rules 3 and 4).
    offered: Offered,
    /// Its C1 score (rule 2).
    similarity: Similarity,
}

impl AppliedFix {
    /// A fix of the chunk's `heard` text at `range`; only the gate calls
    /// it, once all five rules held.
    fn new(
        range: Range<usize>,
        heard: &str,
        replacement: &str,
        offered: &Offered,
        similarity: Similarity,
    ) -> Self {
        Self {
            range,
            heard: heard.to_owned(),
            replacement: replacement.to_owned(),
            offered: offered.clone(),
            similarity,
        }
    }

    /// Where the replaced text is in the chunk, in bytes, on character
    /// boundaries.
    #[must_use]
    pub fn range(&self) -> Range<usize> {
        self.range.clone()
    }

    /// The chunk's text that's replaced, as it was given (its case may
    /// differ from the proposal's).
    #[must_use]
    pub fn heard(&self) -> &str {
        &self.heard
    }

    /// The text that replaces it.
    #[must_use]
    pub fn replacement(&self) -> &str {
        &self.replacement
    }

    /// The offered candidate that let it through.
    #[must_use]
    pub fn offered(&self) -> &Offered {
        &self.offered
    }

    /// Its C1 score.
    #[must_use]
    pub fn similarity(&self) -> Similarity {
        self.similarity
    }
}

/// What the gate decided on one proposal.
#[derive(Debug, Clone, PartialEq)]
pub enum Verdict {
    /// Every rule held, and the fix was placed.
    Applied(AppliedFix),
    /// A rule refused it.
    Rejected(Rejection),
}

/// The gate's decision on one proposal, with the score it rests on, for
/// the decision log.
#[derive(Debug, Clone, PartialEq)]
pub struct Decision {
    /// C1's score, once rule 2 was reached and C1 compared the two sides.
    similarity: Option<Similarity>,
    /// The verdict, and the rule that decided it.
    verdict: Verdict,
}

impl Decision {
    /// A refusal by `rule`, with the score if C1 was reached.
    fn rejected(rule: Rejection, similarity: Option<Similarity>) -> Self {
        Self {
            similarity,
            verdict: Verdict::Rejected(rule),
        }
    }

    /// C1's score, if the gate got as far as rule 2 and C1 compared the
    /// two sides.
    #[must_use]
    pub fn similarity(&self) -> Option<Similarity> {
        self.similarity
    }

    /// The verdict.
    #[must_use]
    pub fn verdict(&self) -> &Verdict {
        &self.verdict
    }

    /// The fix, if it was applied.
    #[must_use]
    pub fn applied(&self) -> Option<&AppliedFix> {
        match &self.verdict {
            Verdict::Applied(fix) => Some(fix),
            Verdict::Rejected(_) => None,
        }
    }

    /// The rule that refused it, if it was refused.
    #[must_use]
    pub fn rejection(&self) -> Option<Rejection> {
        match self.verdict {
            Verdict::Applied(_) => None,
            Verdict::Rejected(rule) => Some(rule),
        }
    }
}

/// The gate's answer for a chunk: a decision per proposal, in order, and
/// the revised text.
#[derive(Debug, Clone, PartialEq)]
pub struct Gated {
    /// One decision per proposal, in the proposals' order.
    decisions: Vec<Decision>,
    /// The chunk with every applied fix in place.
    text: String,
}

impl Gated {
    /// One decision per proposal, in the proposals' order.
    #[must_use]
    pub fn decisions(&self) -> &[Decision] {
        &self.decisions
    }

    /// The applied fixes, in the proposals' order.
    pub fn applied(&self) -> impl Iterator<Item = &AppliedFix> {
        self.decisions.iter().filter_map(Decision::applied)
    }

    /// The chunk with every applied fix in place: a new text, so the one
    /// the gate was given is unchanged.
    #[must_use]
    pub fn text(&self) -> &str {
        &self.text
    }
}

/// C2: gates each of `proposals` for `chunk` against the candidates
/// `offered` for it, in order, and makes the revised text.
///
/// Rules 1 to 4 check each proposal against the chunk as given. An earlier
/// fix changes where a later one may go (it can't overlap it), and the
/// words a later one is placed beside (rule 5); a proposal that names its
/// place goes there or nowhere.
#[must_use]
pub fn gate(chunk: &str, offered: &[Offered], proposals: &[Proposal]) -> Gated {
    let mut placed = Vec::new();
    let decisions: Vec<Decision> = proposals
        .iter()
        .map(|proposal| decide(chunk, offered, proposal, &mut placed))
        .collect();
    let fixes: Vec<Placed<'_>> = decisions
        .iter()
        .filter_map(Decision::applied)
        .map(|fix| Placed {
            range: fix.range.clone(),
            replacement: &fix.replacement,
        })
        .collect();
    let (text, _) = revise(chunk, &fixes);
    Gated { decisions, text }
}

/// A fix placed in the chunk: where, and the text that replaces it.
#[derive(Clone)]
struct Placed<'a> {
    /// Where the replaced text is in the chunk, in bytes.
    range: Range<usize>,
    /// The text that replaces it.
    replacement: &'a str,
}

/// What rules 1 to 4 found for a proposal that passed them.
struct Passed<'a> {
    /// Its C1 score.
    similarity: Similarity,
    /// The candidate that let it through.
    offered: &'a Offered,
    /// Whether its replacement doubles words its candidate's term doesn't
    /// (rule 5's inner part), so it can't be applied.
    doubles: bool,
}

/// The decision on `proposal`, placing its fix after the fixes already
/// `placed` and adding its own.
fn decide<'p>(
    chunk: &str,
    offered: &[Offered],
    proposal: &'p Proposal,
    placed: &mut Vec<Placed<'p>>,
) -> Decision {
    let passed = match check(chunk, offered, proposal) {
        Ok(passed) => passed,
        Err(refused) => return Decision::rejected(refused.rule, refused.similarity),
    };
    // The places clear of every earlier fix: a fix changes only the
    // chunk's own words, never another fix's replacement.
    let free: Vec<Range<usize>> = places(chunk, proposal)
        .filter(|r| !placed.iter().any(|p| overlap(&p.range, r)))
        .collect();
    if free.is_empty() {
        return Decision::rejected(Rejection::AlreadyChanged, Some(passed.similarity));
    }
    // Rule 5 inside the replacement, wherever it goes.
    if passed.doubles {
        return Decision::rejected(Rejection::ReadsTwice, Some(passed.similarity));
    }
    // Rule 5: the first of them where, with this fix in place, no fix reads
    // words twice. The fixes placed before it read none twice among
    // themselves, so if one does now, this fix is why.
    let fits = |range: &Range<usize>| {
        let mut with = placed.clone();
        with.push(Placed {
            range: range.clone(),
            replacement: &proposal.replacement,
        });
        !any_reads_twice(chunk, &with)
    };
    let Some(range) = free.into_iter().find(fits) else {
        return Decision::rejected(Rejection::ReadsTwice, Some(passed.similarity));
    };
    placed.push(Placed {
        range: range.clone(),
        replacement: &proposal.replacement,
    });
    let heard = &chunk[range.clone()];
    let fix = AppliedFix::new(
        range,
        heard,
        &proposal.replacement,
        passed.offered,
        passed.similarity,
    );
    Decision {
        similarity: Some(passed.similarity),
        verdict: Verdict::Applied(fix),
    }
}

/// A refusal by a rule, and the score if C1 was reached: what [`check`]
/// returns for a proposal that fails.
struct Refused {
    /// The rule that refused it.
    rule: Rejection,
    /// C1's score, once rule 2 was reached and C1 compared the two sides.
    similarity: Option<Similarity>,
}

/// Rules 1 to 4 on `proposal`, in the bench's order, after refusing a span
/// with nothing to compare.
fn check<'a>(
    chunk: &str,
    offered: &'a [Offered],
    proposal: &Proposal,
) -> Result<Passed<'a>, Refused> {
    let refused = |rule, similarity| Refused { rule, similarity };
    // Before C1, which scores two empty strings 1: a span of punctuation
    // would pass rule 2 against a replacement of punctuation.
    if letters(&proposal.heard).next().is_none() {
        return Err(refused(Rejection::EmptySpan, None));
    }
    if places(chunk, proposal).next().is_none() {
        return Err(refused(Rejection::SpanNotFound, None));
    }
    let similarity = letter_similarity(&proposal.heard, &proposal.replacement)
        .map_err(|TooLong| refused(Rejection::TooLong, None))?;
    if similarity.value() < SIMILARITY_MIN {
        return Err(refused(Rejection::Dissimilar, Some(similarity)));
    }
    let (offered, doubles) =
        offered_for(offered, proposal).map_err(|rule| refused(rule, Some(similarity)))?;
    Ok(Passed {
        similarity,
        offered,
        doubles,
    })
}

/// Rules 3 and 4: the first of `offered` whose term is inside the
/// replacement and whose window shares a word with the heard span, and
/// whose term holds every doubled run of words in the replacement (rule
/// 5's inner part); with no such term, the first that passes rules 3 and 4,
/// and `true` for a replacement that doubles words outside its term.
///
/// # Errors
///
/// [`Rejection::WindowElsewhere`] if a term is inside but no such window
/// shares a word, and [`Rejection::NotOffered`] if no term is inside.
fn offered_for<'a>(
    offered: &'a [Offered],
    proposal: &Proposal,
) -> Result<(&'a Offered, bool), Rejection> {
    let replacement: Vec<u8> = letters(&proposal.replacement).collect();
    let heard = words(&proposal.heard);
    let mut inside = false;
    // The first that passes rules 3 and 4, kept in case no term holds the
    // replacement's doubled runs.
    let mut first = None;
    for candidate in offered {
        let term: Vec<u8> = letters(&candidate.term).collect();
        // An empty term would be inside every replacement.
        if term.is_empty() || !replacement.windows(term.len()).any(|w| w == term) {
            continue;
        }
        inside = true;
        if words(&candidate.window).is_disjoint(&heard) {
            continue;
        }
        // "beri" and "beri beri" may both be offered for "beri beri": the
        // term that holds its doubled word lets it through.
        if !doubles_outside(&proposal.replacement, &candidate.term) {
            return Ok((candidate, false));
        }
        first.get_or_insert(candidate);
    }
    if let Some(candidate) = first {
        return Ok((candidate, true));
    }
    Err(if inside {
        Rejection::WindowElsewhere
    } else {
        Rejection::NotOffered
    })
}

/// The words of `s` for rule 4: its runs of `a`–`z` and `0`–`9` once each
/// character is lowercased as [`fold`] does, as the bench's
/// `re.findall(r"[a-z0-9]+", s.lower())` but for `İ`.
///
/// The same lowercase as the span match, so a span and the chunk text it
/// matched always have the same words: rule 4, checked on the proposal's
/// span, holds for the text the fix replaces. Python's `lower()` turns `İ`
/// into `i` and a combining dot, which splits the word.
fn words(s: &str) -> BTreeSet<Vec<u8>> {
    let mut out = BTreeSet::new();
    let mut word = Vec::new();
    for c in s.chars().map(fold) {
        match u8::try_from(c) {
            Ok(b) if b.is_ascii_lowercase() || b.is_ascii_digit() => word.push(b),
            _ if !word.is_empty() => {
                out.insert(std::mem::take(&mut word));
            }
            _ => {}
        }
    }
    if !word.is_empty() {
        out.insert(word);
    }
    out
}

/// Where `proposal`'s span may go in `chunk`: the match at its place, if
/// it names one and the span is there, or else every match, by where they
/// start. A place off a character boundary, or past the end, matches
/// nothing, since no match starts or ends there.
fn places<'a>(chunk: &'a str, proposal: &'a Proposal) -> impl Iterator<Item = Range<usize>> + 'a {
    matches(chunk, &proposal.heard)
        .filter(|range| proposal.at.as_ref().is_none_or(|at| at == range))
}

/// Every place `heard` is in `chunk` on word boundaries, ignoring case, as
/// byte ranges, by where they start.
///
/// Matches may overlap one another, unlike Python's `finditer`; the gate
/// takes the first that's clear of earlier fixes (of those at the
/// proposal's place, if it names one).
fn matches<'a>(chunk: &'a str, heard: &'a str) -> impl Iterator<Item = Range<usize>> + 'a {
    let mut before = None;
    chunk.char_indices().filter_map(move |(start, c)| {
        // The bench's `(?<![A-Za-z0-9'])`: nothing of a word just before.
        if before.replace(c).is_some_and(in_word) {
            return None;
        }
        let end = start + match_len(&chunk[start..], heard)?;
        // And its `(?![A-Za-z0-9'])` just after.
        if chunk[end..].chars().next().is_some_and(in_word) {
            return None;
        }
        Some(start..end)
    })
}

/// How many bytes at the start of `text` match `heard`, a character at a
/// time ignoring case, or `None` if they don't.
fn match_len(text: &str, heard: &str) -> Option<usize> {
    let mut rest = text.char_indices();
    for h in heard.chars() {
        let (_, c) = rest.next()?;
        if !same_letter(h, c) {
            return None;
        }
    }
    Some(rest.next().map_or(text.len(), |(i, _)| i))
}

/// Whether `a` and `b` match ignoring case: equal, or with the same
/// lowercase.
fn same_letter(a: char, b: char) -> bool {
    a == b || fold(a) == fold(b)
}

/// `c`'s lowercase as one character, as Python's `re.IGNORECASE` takes it:
/// the first of a longer lowercase, which is Unicode's simple mapping for
/// the one letter that has one (`İ` lowercases to `i` and a dot).
pub(crate) fn fold(c: char) -> char {
    c.to_lowercase().next().unwrap_or(c)
}

/// Whether `c` counts as part of a word for the boundary test: an ASCII
/// letter or digit, `'`, or one of the four other characters the bench's
/// `[A-Za-z0-9']` matches under `re.IGNORECASE` (`İ`, `ı`, `ſ` and the
/// Kelvin sign, which Python folds into its ASCII letters).
fn in_word(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '\'' | '\u{130}' | '\u{131}' | '\u{17F}' | '\u{212A}')
}

/// Whether ranges `a` and `b` share a byte.
fn overlap(a: &Range<usize>, b: &Range<usize>) -> bool {
    a.start < b.end && b.start < a.end
}

/// Rule 5: whether, with `fixes` in place in `chunk`, any fix's
/// replacement reads words twice beside the text around it
/// ([`reads_twice`]).
fn any_reads_twice(chunk: &str, fixes: &[Placed<'_>]) -> bool {
    let (text, ranges) = revise(chunk, fixes);
    ranges
        .iter()
        .any(|r| reads_twice(&text[..r.start], &text[r.clone()], &text[r.end..]))
}

/// `chunk` with each of `fixes` in place, a new text, and where each
/// replacement is in it, by where they start. The fixes' ranges don't
/// overlap, since the gate placed each clear of the others.
fn revise(chunk: &str, fixes: &[Placed<'_>]) -> (String, Vec<Range<usize>>) {
    let mut fixes = fixes.to_vec();
    fixes.sort_by_key(|fix| fix.range.start);
    let mut out = String::with_capacity(chunk.len());
    let mut ranges = Vec::with_capacity(fixes.len());
    let mut at = 0;
    for fix in fixes {
        out.push_str(&chunk[at..fix.range.start]);
        let start = out.len();
        out.push_str(fix.replacement);
        ranges.push(start..out.len());
        at = fix.range.end;
    }
    out.push_str(&chunk[at..]);
    (out, ranges)
}

#[cfg(test)]
mod tests;

// The pre-check's properties gate the same cases.
#[cfg(test)]
pub(crate) mod props;
