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
//!    letters, so case, spaces and punctuation don't count), or its regular
//!    English plural is;
//! 4. that candidate's window shares a word with the heard span, and the
//!    span doesn't hold the term already ([`Rejection::TermHeard`]);
//!
//! and, wherever it goes and once it's placed among the fixes placed
//! before it:
//!
//! 5. the replacement doesn't read words twice inside itself where its
//!    candidate's term doesn't (wherever it goes), and the revised text
//!    doesn't read words twice beside it, nor beside any fix placed before
//!    it ([`Rejection::ReadsTwice`]);
//!
//! and last, in this order, once rules 1 to 5 have let it through:
//!
//! 6. its heard words aren't all known ones ([`HeardWords::AllKnown`]),
//!    unless it changes nothing ([`Rejection::KnownWords`]);
//! 7. the model was sure enough of its yes ([`Yes::Sure`]), unless it
//!    changes nothing ([`Rejection::UnsureYes`]).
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
//! - **A chunk may hold fixes an earlier gate call placed** (#322), as a
//!   chunk an earlier clean-up run changed does: [`gate_changed`] takes
//!   them in a [`Changed`] chunk, and places each proposal among them as
//!   among its own call's fixes. So rule 5 reads the text with them in
//!   place, a fix that would make one read words twice is refused, and a
//!   proposal whose every match overlaps one is
//!   [`Rejection::AlreadyChanged`]. An earlier fix that reads words twice
//!   already, beside another or the chunk's words (a library from before
//!   rule 5), refuses only a proposal that changes how it reads on a side
//!   that reads twice, or makes it read twice on the other: each side's
//!   repeated runs are compared, before and after the proposal.
//! - **A chunk may be read between its neighbours** (#331), the chunks read
//!   just before and after it, each with its own fixes in place
//!   ([`Changed::between`]). Rule 5 then reads the three joined by single
//!   spaces, so no fix may read words twice, or make another read twice,
//!   across either edge: a fix at the chunk's start may not repeat the last
//!   words of the chunk before ("type" ending it, "type 2 diabetes" opening
//!   this one), and a fix at its end may not make a fix at the next chunk's
//!   start read twice, nor the mirrors of those. A neighbour's fix counts as an earlier fix: one that
//!   already reads twice across the edge refuses only what changes how it
//!   reads. Rules 1 to 4 read only the chunk's own text, so a span is never
//!   found, nor a fix placed, in a neighbour. [`would_read_twice`] puts one
//!   reading that isn't gated, such as a card's, to the same test.
//! - **A term already heard is refused** (#392, [`Rejection::TermHeard`]).
//!   A candidate whose term the heard span holds, beside other words ("a
//!   mass extinction"), as part of a hyphenated word ("mid-Holocene") or in
//!   its plural ("prokaryotes"), lets nothing through: the fix would only
//!   lose the word beside it, or the plural. Another candidate still may.
//!   A span that is exactly the term isn't refused, nor a replacement with
//!   the span's own words: nothing is lost. Holding is [`crate::heard`]'s,
//!   which reads plurals as English's.
//!
//! - **An offered term's plural is let in as the term is** (#393). A fix on
//!   words heard as a plural writes the term's plural, which clean-up makes
//!   before it asks ([`Language::plural_for`](crate::Language::plural_for)).
//!   Most plurals hold the term's letters, so the bench's rule 3 takes them;
//!   "phylogenies" for "phylogeny" doesn't.
//! - **Rule 6 is new** (#396). A small model says yes to words that were
//!   heard right, so a yes on words that are all known is refused, for a
//!   person to check. The caller says which words those are
//!   ([`crate::heard_words`]): the gate has no word list. It comes after
//!   rules 1 to 5, so a yes one of them refuses keeps that rule's name, and
//!   a yes it refuses takes no place: another on overlapping words may still
//!   be applied.
//! - **Rule 7 is new** (#412). On the recording that led to it, 8 of the
//!   default model's 10 wrong fixes rested on a yes below [`YES_MIN`], and 4
//!   of its 22 right ones, so such a yes is refused, for a person to check.
//!   The caller says which yeses those are ([`Yes::given`]). It's the last
//!   rule, and a yes it refuses takes no place either.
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

use crate::heard;
use crate::repeat::{Readings, doubles_outside, readings};
use crate::similarity::{Similarity, TooLong, letter_similarity, letters};

/// The least C1 score a proposal needs: the bench's filter, used by every
/// bench script, and not yet measured beyond the bench (the code checks
/// spec, "Measuring the thresholds").
pub const SIMILARITY_MIN: f64 = 0.6; // check-bound

/// The least probability of a yes that may change words without a person's
/// check (rule 7). It was chosen from three recordings' yeses by the default
/// local model, `Qwen3.5-4B` at `Q4_K_M` (#412); another model's probabilities
/// would need their own measurement.
pub const YES_MIN: f64 = 0.85; // check-bound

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
/// candidate is the proposal of its window as the span and its term, or the
/// term's plural, as the replacement, at the window's place.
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
    /// Whether the span's words may be changed without a person's check
    /// (rule 6).
    pub words: HeardWords,
    /// Whether the model was sure enough to change them without one
    /// (rule 7).
    pub yes: Yes,
}

/// What a proposal's heard words say about whether they were misheard: a
/// model's yes on words that are all known isn't enough to change them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HeardWords {
    /// Every word is a known one, so they may well be right as heard: a
    /// yes on them is refused ([`Rejection::KnownWords`]).
    AllKnown,
    /// A word is nearly unknown, or the words are a listed mishearing (an
    /// alias, or a pair the user taught): a yes may change them.
    Suspect,
}

/// Whether a model's yes is enough to change words by itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Yes {
    /// It is: the model was sure enough, or gave no probability to judge it
    /// by, or the caller holds the candidate to no bar (a listed
    /// mishearing).
    Sure,
    /// The model gave it a probability below [`YES_MIN`]: it's refused
    /// ([`Rejection::UnsureYes`]).
    Unsure,
}

impl Yes {
    /// The yes a model gave `probability`, if it gave one.
    ///
    /// ```
    /// use nota_checks::{YES_MIN, Yes};
    ///
    /// assert_eq!(Yes::given(Some(YES_MIN)), Yes::Sure);
    /// assert_eq!(Yes::given(Some(0.849)), Yes::Unsure);
    /// assert_eq!(Yes::given(None), Yes::Sure);
    /// ```
    #[must_use]
    pub fn given(probability: Option<f64>) -> Self {
        if probability.is_none_or(|p| p >= YES_MIN) {
            Self::Sure
        } else {
            Self::Unsure
        }
    }
}

/// A fix an earlier gate call placed in a chunk: where, in the chunk's
/// own text, and the text in place there now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Earlier {
    /// Where the replaced text is in the chunk, in bytes.
    pub range: Range<usize>,
    /// The text in its place.
    pub replacement: String,
}

/// A chunk's text and the fixes earlier gate calls placed in it, which
/// [`gate_changed`] reads as in place, and the chunks read just before and
/// after it, if any ([`Changed::between`]). Only [`Changed::new`] makes
/// one, so holding one shows each fix's range is on the text's characters,
/// inside it, and clear of the others: the gate can cut the text at them.
/// The same holds for each neighbour's fixes in its own text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Changed<'a> {
    /// The chunk's own text, with none of the fixes in place.
    text: &'a str,
    /// The earlier fixes, by where they start.
    earlier: Vec<Earlier>,
    /// The chunk read just before it, with its fixes.
    before: Option<Side<'a>>,
    /// The chunk read just after it, with its fixes.
    after: Option<Side<'a>>,
}

/// A chunk beside the one gated, as rule 5 reads it: its own text and the
/// fixes placed in it, checked as [`Changed::new`] checks them.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Side<'a> {
    /// Its own text, with none of the fixes in place.
    text: &'a str,
    /// Its fixes, by where they start.
    earlier: Vec<Earlier>,
}

impl<'a> Changed<'a> {
    /// The chunk `text` with the fixes `earlier` placed in it.
    ///
    /// # Errors
    ///
    /// [`NotInText`] for the first fix, by where they start, whose range
    /// is empty or runs backwards, ends past the text, falls inside a
    /// character, or overlaps the fix before it.
    pub fn new(text: &'a str, mut earlier: Vec<Earlier>) -> Result<Self, NotInText> {
        earlier.sort_by_key(|fix| (fix.range.start, fix.range.end));
        let mut free_from = 0;
        for fix in &earlier {
            let Range { start, end } = fix.range;
            let cut = start < end && text.is_char_boundary(start) && text.is_char_boundary(end);
            if !cut || start < free_from {
                return Err(NotInText {
                    range: fix.range.clone(),
                });
            }
            free_from = end;
        }
        Ok(Self {
            text,
            earlier,
            before: None,
            after: None,
        })
    }

    /// The chunk `text` with no earlier fix in it.
    #[must_use]
    pub const fn unchanged(text: &'a str) -> Self {
        Self {
            text,
            earlier: Vec::new(),
            before: None,
            after: None,
        }
    }

    /// This chunk read between the chunks `before` and `after`, each with
    /// its own fixes in place (#331): rule 5 reads the words across each
    /// edge as the words beside a fix, so no fix may read words twice, or
    /// make another read twice, across either edge. The
    /// neighbours' own neighbours, if they have any, aren't read. `None`
    /// for an edge with no chunk across it.
    #[must_use]
    pub fn between(self, before: Option<&Self>, after: Option<&Self>) -> Self {
        let side = |chunk: &Self| Side {
            text: chunk.text,
            earlier: chunk.earlier.clone(),
        };
        Self {
            before: before.map(side),
            after: after.map(side),
            ..self
        }
    }
}

/// An earlier fix whose range can't be placed in its chunk's text: it's
/// empty or runs backwards, ends past the text, falls inside a character,
/// or overlaps another earlier fix. Nothing was gated.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NotInText {
    /// The fix's range, in bytes.
    pub range: Range<usize>,
}

impl std::fmt::Display for NotInText {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "an earlier fix at bytes {}..{} can't be cut from the chunk's text: \
             it's empty, backwards, past the end, inside a character or over another",
            self.range.start, self.range.end
        )
    }
}

impl std::error::Error for NotInText {}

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
    /// No offered term, nor its plural, is inside the replacement (rule 3).
    NotOffered,
    /// An offered term is inside the replacement, but no such candidate's
    /// window shares a word with the heard span (rule 4).
    WindowElsewhere,
    /// A candidate's term is inside the replacement and its window shares
    /// a word with the heard span, but the span holds the term of each such
    /// candidate already: beside other words, as part of a hyphenated word,
    /// or in its plural (rule 4). The fix would lose those words, or the
    /// plural. A replacement with the span's own words loses nothing, and
    /// isn't refused for this.
    TermHeard,
    /// Every rule held, but each match of the span (the one at the
    /// proposal's place, if it names one) overlaps a fix placed before it,
    /// in this call or an earlier one, so there was nothing left to
    /// change.
    AlreadyChanged,
    /// It reads words twice (rule 5): its replacement holds runs of words
    /// each followed at once by the same run, and no one term of the
    /// candidates that let it through holds every such doubled run; or, placed among the fixes before it, it would
    /// make the revised text read words twice, since its replacement, or a
    /// fix placed before it, starts with the words just before it and goes
    /// on past them, or ends with the words just after it and has words of
    /// its own before them.
    ReadsTwice,
    /// Rules 1 to 5 held, but the heard words are all known ones and the
    /// replacement would change them (rule 6).
    KnownWords,
    /// Every other rule held, but the model wasn't sure enough of its yes
    /// and the replacement would change the words (rule 7).
    UnsureYes,
}

/// A fix the gate applied: the chunk's text at `range` gives way to the
/// replacement, through an offered candidate.
///
/// Only [`gate()`] makes one: the fields are private and the one constructor
/// is the gate's own, so a value of this type shows the seven rules held.
/// Reached through the gate, it compiles:
///
/// ```
/// use nota_checks::{AppliedFix, HeardWords, Offered, Proposal, Yes, gate, letter_similarity};
///
/// let offered = [Offered { window: "amylo diping".to_owned(), term: "amlodipine".to_owned() }];
/// let proposal = Proposal { heard: "amylo diping".to_owned(), replacement: "amlodipine".to_owned(), at: None, words: HeardWords::Suspect, yes: Yes::Sure };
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
/// use nota_checks::{AppliedFix, HeardWords, Offered, Proposal, Yes, gate, letter_similarity};
///
/// let offered = Offered { window: "amylo diping".to_owned(), term: "amlodipine".to_owned() };
/// let fix = AppliedFix {
///     range: 6..18,
///     heard: "amylo diping".to_owned(),
///     replacement: "amlodipine".to_owned(),
///     offered,
///     similarity: letter_similarity("amylo diping", "amlodipine").unwrap(),
/// };
/// # let _ = (gate, Proposal { heard: String::new(), replacement: String::new(), at: None, words: HeardWords::Suspect, yes: Yes::Sure });
/// ```
///
/// or by its constructor:
///
/// ```compile_fail,E0624
/// use nota_checks::{AppliedFix, HeardWords, Offered, Proposal, Yes, gate, letter_similarity};
///
/// let offered = Offered { window: "amylo diping".to_owned(), term: "amlodipine".to_owned() };
/// let similarity = letter_similarity("amylo diping", "amlodipine").unwrap();
/// let fix = AppliedFix::new(6..18, "amylo diping", "amlodipine", &offered, similarity);
/// # let _ = (gate, Proposal { heard: String::new(), replacement: String::new(), at: None, words: HeardWords::Suspect, yes: Yes::Sure });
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
    /// it, once all seven rules held.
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
    /// The chunk with every applied fix in place, and any earlier ones.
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

    /// The chunk with every applied fix in place, and the earlier fixes
    /// [`gate_changed`] was given: a new text, so the one the gate was
    /// given is unchanged.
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
/// place goes there or nowhere. Rules 6 and 7 come last, and a proposal
/// they refuse changes nothing for a later one.
#[must_use]
pub fn gate(chunk: &str, offered: &[Offered], proposals: &[Proposal]) -> Gated {
    gate_changed(&Changed::unchanged(chunk), offered, proposals)
}

/// C2 on a chunk earlier gate calls changed: gates each of `proposals` for
/// `chunk`'s text as [`gate()`] does, with `chunk`'s earlier fixes placed
/// before the first. Rules 1 to 4 still check each proposal against the
/// chunk's own text; the earlier fixes change where it may go and the
/// words it's placed beside (rule 5), as the call's own fixes do.
#[must_use]
pub fn gate_changed(chunk: &Changed<'_>, offered: &[Offered], proposals: &[Proposal]) -> Gated {
    let text = chunk.text;
    let earlier = placed_from(&chunk.earlier);
    let line = Line::new(chunk);
    let mut placed = earlier.clone();
    let decisions: Vec<Decision> = proposals
        .iter()
        .map(|proposal| decide(text, offered, proposal, &mut placed, &line))
        .collect();
    let fixes: Vec<Placed<'_>> = decisions
        .iter()
        .filter_map(Decision::applied)
        .map(|fix| Placed {
            range: fix.range.clone(),
            replacement: &fix.replacement,
        })
        .chain(earlier)
        .collect();
    let (revised, _) = revise(text, &fixes);
    Gated {
        decisions,
        text: revised,
    }
}

/// Rule 5 beside the text for a fix the gate isn't asked about, such as
/// a card's reading: whether `replacement` in place of `range` of
/// `chunk`'s own text would read words twice beside the text around it,
/// with `chunk`'s earlier fixes and its neighbours' in place
/// ([`Changed::between`]), or make one of those fixes read twice in a way
/// it didn't. This is the test the gate puts each place of a proposal to.
/// Rule 5's inner part, which needs the term offered, isn't read.
///
/// ```
/// use nota_checks::{Changed, would_read_twice};
///
/// let before = Changed::unchanged("She has type");
/// let chunk = Changed::unchanged("2 diabetes").between(Some(&before), None);
/// assert_eq!(would_read_twice(&chunk, 0..1, "type 2"), Ok(true));
/// assert_eq!(would_read_twice(&chunk, 0..1, "two"), Ok(false));
/// ```
///
/// # Errors
///
/// [`NotInText`], naming `range`, if it is empty or runs backwards, ends
/// past the text, falls inside a character, or overlaps an earlier fix.
pub fn would_read_twice(
    chunk: &Changed<'_>,
    range: Range<usize>,
    replacement: &str,
) -> Result<bool, NotInText> {
    // The earlier fixes were checked when the chunk was made, so a range
    // they and this one can't share is this one's fault.
    let mut with = chunk.earlier.clone();
    with.push(Earlier {
        range: range.clone(),
        replacement: replacement.to_owned(),
    });
    if Changed::new(chunk.text, with).is_err() {
        return Err(NotInText { range });
    }
    let fix = Placed { range, replacement };
    Ok(!Line::new(chunk).fits(&placed_from(&chunk.earlier), &fix))
}

/// The fixes `earlier` as the gate places them.
fn placed_from(earlier: &[Earlier]) -> Vec<Placed<'_>> {
    earlier
        .iter()
        .map(|fix| Placed {
            range: fix.range.clone(),
            replacement: &fix.replacement,
        })
        .collect()
}

/// What rule 5 reads around a chunk's fixes: the chunk's own text between
/// its neighbours' (#331), joined by single spaces, with the neighbours'
/// fixes in place, and how they and the chunk's earlier fixes read words
/// twice before any proposal. Rules 1 to 4 read only the chunk's own text.
struct Line<'c> {
    /// The neighbours' texts and the chunk's, in order, with no fix in
    /// place.
    text: String,
    /// Where the chunk's own text starts in `text`, in bytes.
    offset: usize,
    /// The neighbours' fixes, in `text`'s bytes.
    beside: Vec<Placed<'c>>,
    /// How each of `beside`, then each of the chunk's earlier fixes, read
    /// words twice before any proposal, beside each other or the text's
    /// own words: none of that is a proposal's doing.
    already: Vec<Readings>,
}

impl<'c> Line<'c> {
    /// What rule 5 reads around `chunk`'s fixes.
    fn new(chunk: &'c Changed<'_>) -> Self {
        let mut text = String::new();
        let mut beside = Vec::new();
        // A side's fixes are placed in its own text, so each is moved by
        // where that text starts in the line.
        let mut add = |text: &mut String, side: &'c Side<'_>| {
            let at = text.len();
            text.push_str(side.text);
            beside.extend(placed_from(&side.earlier).into_iter().map(|p| p.moved(at)));
        };
        if let Some(side) = &chunk.before {
            add(&mut text, side);
            text.push(' ');
        }
        let offset = text.len();
        text.push_str(chunk.text);
        if let Some(side) = &chunk.after {
            text.push(' ');
            add(&mut text, side);
        }
        let mut line = Self {
            text,
            offset,
            beside,
            already: Vec::new(),
        };
        line.already = line.readings(&placed_from(&chunk.earlier), None);
        line
    }

    /// For each of the neighbours' fixes, then each of `placed` (in the
    /// chunk's own bytes), then `fix` if given, how with them all in place
    /// its replacement reads words twice beside the text around it.
    fn readings(&self, placed: &[Placed<'_>], fix: Option<&Placed<'_>>) -> Vec<Readings> {
        let with: Vec<Placed<'_>> = self
            .beside
            .iter()
            .cloned()
            .chain(
                placed
                    .iter()
                    .chain(fix)
                    .map(|p| p.clone().moved(self.offset)),
            )
            .collect();
        reading_twice(&self.text, &with)
    }

    /// Whether `fix`, in the chunk's own bytes, can go in among `placed`
    /// (the chunk's earlier fixes first, then the gate call's): with it in
    /// place, no fix reads words twice in a way it didn't before any
    /// proposal. The fixes the call placed read none twice, so if one does
    /// now, `fix` is why. A fix that already read twice on one side (a
    /// library from before rule 5) is no reason to refuse it, unless it
    /// changes how that side reads: each side is compared, so a doubling
    /// kept on one side can't hide a new one.
    fn fits(&self, placed: &[Placed<'_>], fix: &Placed<'_>) -> bool {
        let none = Readings::default();
        self.readings(placed, Some(fix))
            .iter()
            .enumerate()
            .all(|(i, now)| {
                let was = self.already.get(i).unwrap_or(&none);
                let kept = |now: &[usize], was: &[usize]| now.is_empty() || now == was;
                kept(&now.before, &was.before) && kept(&now.after, &was.after)
            })
    }
}

/// A fix placed in the chunk: where, and the text that replaces it.
#[derive(Clone)]
struct Placed<'a> {
    /// Where the replaced text is in the chunk, in bytes.
    range: Range<usize>,
    /// The text that replaces it.
    replacement: &'a str,
}

impl Placed<'_> {
    /// The same fix in a text with `by` more bytes before it.
    fn moved(self, by: usize) -> Self {
        Self {
            range: self.range.start + by..self.range.end + by,
            ..self
        }
    }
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
/// `placed` (the earlier ones first) and adding its own. `line` is what
/// rule 5 reads around them.
fn decide<'p>(
    chunk: &str,
    offered: &[Offered],
    proposal: &'p Proposal,
    placed: &mut Vec<Placed<'p>>,
    line: &Line<'_>,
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
    // words twice in a way it didn't before any proposal ([`Line::fits`]).
    let fits = |range: &Range<usize>| {
        line.fits(
            placed,
            &Placed {
                range: range.clone(),
                replacement: &proposal.replacement,
            },
        )
    };
    let Some(range) = free.into_iter().find(fits) else {
        return Decision::rejected(Rejection::ReadsTwice, Some(passed.similarity));
    };
    let heard = &chunk[range.clone()];
    // Rules 6 and 7, last and before the fix takes its place: a yes refused
    // here is one rules 1 to 5 let through, and leaves its words free for
    // the next.
    if let Some(rule) = needs_check(proposal, heard) {
        return Decision::rejected(rule, Some(passed.similarity));
    }
    placed.push(Placed {
        range: range.clone(),
        replacement: &proposal.replacement,
    });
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

/// Rules 6 and 7: the one that leaves `proposal`, which would replace
/// `heard`, for a person to check, if either does. One that changes nothing
/// asks nothing of anyone.
fn needs_check(proposal: &Proposal, heard: &str) -> Option<Rejection> {
    if heard == proposal.replacement {
        None
    } else if proposal.words == HeardWords::AllKnown {
        Some(Rejection::KnownWords)
    } else if proposal.yes == Yes::Unsure {
        Some(Rejection::UnsureYes)
    } else {
        None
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

/// Rules 3 and 4: the first of `offered` whose term, or its plural, is
/// inside the replacement and not in the heard span already, whose window
/// shares a word with the span, and whose term holds every doubled run of
/// words in the replacement (rule 5's inner part); with no such term, the
/// first that passes rules 3 and 4, and `true` for a replacement that
/// doubles words outside its term.
///
/// # Errors
///
/// [`Rejection::TermHeard`] if the heard span holds the term of every
/// candidate that is inside and shares a word, [`Rejection::WindowElsewhere`]
/// if a term is inside but no such window shares a word, and
/// [`Rejection::NotOffered`] if no term is inside.
fn offered_for<'a>(
    offered: &'a [Offered],
    proposal: &Proposal,
) -> Result<(&'a Offered, bool), Rejection> {
    let heard = words(&proposal.heard);
    let held = heard::Words::of(&proposal.heard);
    let replacement = heard::Words::of(&proposal.replacement);
    // What refuses it if no candidate lets it through: the furthest any
    // got.
    let mut refused = Rejection::NotOffered;
    // The first that passes rules 3 and 4, kept in case no term holds the
    // replacement's doubled runs.
    let mut first = None;
    for candidate in offered {
        let term = heard::Words::of(&candidate.term);
        // Its plural too: "phylogenies" doesn't hold "phylogeny".
        let plural =
            letters(&candidate.term).next().is_some() && heard::holds_plural(&replacement, &term);
        if !holds(&proposal.replacement, &candidate.term) && !plural {
            continue;
        }
        if words(&candidate.window).is_disjoint(&heard) {
            if refused == Rejection::NotOffered {
                refused = Rejection::WindowElsewhere;
            }
            continue;
        }
        if heard::loses_to(&held, &replacement, &term) {
            refused = Rejection::TermHeard;
            continue;
        }
        // "beri" and "beri beri" may both be offered for "beri beri": the
        // term that holds its doubled word lets it through.
        if !doubles_outside(&proposal.replacement, &candidate.term) {
            return Ok((candidate, false));
        }
        first.get_or_insert(candidate);
    }
    first.map(|candidate| (candidate, true)).ok_or(refused)
}

/// Rule 3's test for a term as it's listed: whether `term` is inside
/// `replacement`, in C1's letters (case, spaces and punctuation don't
/// count). A term with no letters or digits is inside nothing, though in Python an empty string is inside
/// every replacement.
pub(crate) fn holds(replacement: &str, term: &str) -> bool {
    let term: Vec<u8> = letters(term).collect();
    let replacement: Vec<u8> = letters(replacement).collect();
    !term.is_empty() && replacement.windows(term.len()).any(|w| w == term)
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
/// Kelvin sign, which Python folds into its ASCII letters). A span the
/// gate checks starts and ends next to a character that isn't one.
#[must_use]
pub fn in_word(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '\'' | '\u{130}' | '\u{131}' | '\u{17F}' | '\u{212A}')
}

/// Whether ranges `a` and `b` share a byte.
fn overlap(a: &Range<usize>, b: &Range<usize>) -> bool {
    a.start < b.end && b.start < a.end
}

/// Rule 5: for each of `fixes`, in their order, how with them all in place
/// in `chunk` its replacement reads words twice beside the text around it
/// ([`readings`]).
fn reading_twice(chunk: &str, fixes: &[Placed<'_>]) -> Vec<Readings> {
    let (text, ranges) = revise(chunk, fixes);
    ranges
        .iter()
        .map(|r| readings(&text[..r.start], &text[r.clone()], &text[r.end..]))
        .collect()
}

/// `chunk` with each of `fixes` in place, a new text, and where each
/// replacement is in it, in the fixes' order. The fixes' ranges don't
/// overlap: the gate placed each clear of the others and of the earlier
/// fixes, which [`Changed::new`] checked clear of one another.
fn revise(chunk: &str, fixes: &[Placed<'_>]) -> (String, Vec<Range<usize>>) {
    let mut order: Vec<usize> = (0..fixes.len()).collect();
    order.sort_by_key(|&i| (fixes[i].range.start, fixes[i].range.end));
    let mut out = String::with_capacity(chunk.len());
    let mut ranges = vec![0..0; fixes.len()];
    let mut at = 0;
    for i in order {
        let fix = &fixes[i];
        out.push_str(&chunk[at..fix.range.start]);
        let start = out.len();
        out.push_str(fix.replacement);
        ranges[i] = start..out.len();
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
