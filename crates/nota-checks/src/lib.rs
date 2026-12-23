//! nota's code checks: the deterministic rules around the models. A model
//! may propose a fix or vote on one; only these checks decide what is
//! applied. The same input always gives the same answer: the crate reads no
//! files, no clock and no randomness, and starts no threads. (C4's word list
//! is built into the binary, not read from a file.)
//!
//! The rules are ported from the research bench's scripts, which are their
//! reference implementation; fixtures exported from the bench pin each port
//! to the bench's decisions (the code checks spec, "Principles").
//!
//! - C1, letter similarity: [`letter_similarity`].
//! - C2, the candidate gate: [`gate()`], whose [`AppliedFix`] is the only way
//!   a fix is applied.
//! - The term's plural, for a fix on words heard as one:
//!   [`Language::plural_for`], and [`written_term`] to find it again.
//! - C3, the similarity pre-check: [`precheck()`], whose
//!   [`Skipped`] is the only way a candidate goes unasked.
//! - C4, the term lookup: [`Lookup`], with a [`Language`]'s rules
//!   ([`English`]).
//! - The hotword diff, the second source of candidates:
//!   [`hotword_candidates`] with a [`HotwordList`].
//! - Neither source offers a replacement that repeats the words just before
//!   its span and goes on past them ([`repeats_before`]), nor one that ends
//!   with the words just after its span and has words of its own before
//!   them ([`repeats_after`]). One wholly the words on either side is a
//!   term said twice, and is offered. The gate refuses a fix that, among
//!   the chunk's other fixes, reads words twice beside it, or whose
//!   replacement doubles a run of words its candidate's term doesn't hold
//!   ([`Rejection::ReadsTwice`]).
//! - Neither source offers a term its span holds already, beside other
//!   words or in its plural, and the gate refuses a fix that rests on one
//!   ([`Rejection::TermHeard`]): it would lose a word or the plural.
//! - The gate refuses a yes on words that are all known
//!   ([`heard_words`], [`Rejection::KnownWords`]), and one the model gave a
//!   probability below [`YES_MIN`] ([`Rejection::UnsureYes`]), for a person
//!   to check.
//!
//! ```
//! use nota_checks::letter_similarity;
//!
//! let score = letter_similarity("amylo diping", "amlodipine")?;
//! assert!((score.value() - 6.0 / 7.0).abs() < 1e-12);
//! # Ok::<(), nota_checks::TooLong>(())
//! ```
//!
//! ```
//! use nota_checks::{English, Lookup, Term};
//!
//! let english = English::new()?;
//! let terms = [Term {
//!     term: "amlodipine".to_owned(),
//!     aliases: Vec::new(),
//!     language: "en".to_owned(),
//! }];
//! let lookup = Lookup::new(&english, &terms);
//! let found = lookup.find("start amylo diping daily", &|_, _| true);
//! assert_eq!(found[0].window(), "amylo diping");
//! assert_eq!(found[0].term(), "amlodipine");
//! # Ok::<(), nota_checks::WordListError>(())
//! ```

mod gate;
mod heard;
mod hotword_diff;
mod language;
mod lookup;
mod phonetic;
mod plural;
mod precheck;
mod repeat;
mod similarity;
mod words;

pub use gate::{
    AppliedFix, Changed, Decision, Earlier, Gated, HeardWords, NotInText, Offered, Proposal,
    Rejection, SIMILARITY_MIN, Verdict, YES_MIN, Yes, gate, gate_changed, in_word,
    would_read_twice,
};
pub use hotword_diff::{
    HotwordCandidate, HotwordList, MAX_WORDS as MAX_HOTWORD_DIFF_WORDS, MIN_LISTED_WORD,
    TooManyWords, propose as hotword_candidates,
};
pub use language::{English, Language};
pub use lookup::{
    Bar, COMMON_ZIPF, Candidate, EVERYDAY_ZIPF, FUNCTION_ZIPF, KEEP, KEEP_RARE, LENGTH_SLACK,
    Lookup, MAX_CANDIDATES, MAX_EXACT_WORDS, MAX_WORDS, MIN_LETTERS, Matched, RARE_ZIPF,
    SHORT_WORD_LEN, Score, Term, heard_words,
};
pub use phonetic::Sounds;
pub use plural::written_term;
pub use precheck::{Asked, LOW_LOG_PROB_PERCENT, LowLogProb, PreCheck, Signal, Skipped, precheck};
pub use repeat::{repeats_after, repeats_before};
pub use similarity::{MAX_LETTERS, Similarity, TooLong, letter_similarity};
pub use words::{WordListError, Zipf};
