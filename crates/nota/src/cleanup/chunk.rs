//! One chunk of clean-up: the candidates offered in it (by the lookup, and
//! by the hotword diff), the decider's answers, the gate on each yes, and
//! the outcome each ends in.
//!
//! **The chunk is its words.** The lookup and the gate read the chunk's
//! words joined by single spaces, which is how every later revision shows
//! a changed chunk, so a byte range in that text names words by position.
//! A range is widened to the whole words it touches: the lookup splits
//! words at punctuation the chunk's words keep, so a span can sit inside a
//! word ("dose" in "dose."), and the change keeps the rest of the word.
//! Each yes is gated at the place the lookup offered it, so it never
//! changes another occurrence of the same words.
//!
//! **Every candidate ends in exactly one outcome** ([`Decided`]): a no,
//! no answer, or a candidate the similarity pre-check skipped
//! ([`skipped`]), is rejected and logged; a yes the gate refuses is to be
//! ranked as a card; a yes the gate lets through is applied, unless the
//! text wouldn't change or its words are already reviewed or changed,
//! which are rejected and logged. A yes on words that are all known
//! ([`Offer::heard`]) is one the gate refuses ([`Refusal::KnownWords`]),
//! and so is one the decider wasn't sure enough of ([`Refusal::UnsureYes`]);
//! the words of both stay free for another yes. Fixes the gate places in the
//! same words become one change.
//!
//! **Earlier runs' fixes are in place** (#322). A chunk an earlier run
//! changed is gated with that run's applied changes placed already, so a
//! yes that would read words twice beside one, or make one read words
//! twice, is refused as reading twice, as beside a fix of the same run.
//! What's in place is the text the newest revision shows, with the fixes
//! not yet written to one (#360, [`super::settle`]): a word the user
//! accepted or typed on Review is in place, and a fix they undid isn't.
//!
//! **So are the chunks beside it** (#331). The gate reads a chunk between
//! the chunks just before and after it in session order (the chunks with
//! words, whatever their track), each with the changes in place in it so
//! far, by this run, an earlier one or Review. So a yes
//! of "type 2 diabetes" opening a chunk, after a chunk that ends in
//! "type", is refused as reading twice, and so is a yes that would make a
//! fix just across the edge read twice. A chunk whose neighbour's changes
//! clash is refused the same way as one whose own do.

use std::collections::BTreeMap;
use std::ops::Range;

use nota_checks::{
    Changed, Decision as GateDecision, Earlier, HeardWords, Offered, Proposal, Rejection, Skipped,
    Yes, gate_changed,
};
use nota_core::LogProb;
use nota_core::decide::{Answer, Decision as Said, Probability};
use nota_store::{
    ChunkKey, Decided, DecidedBy, Found, NewProposal, Origin, Proposed, Refusal, WordSpan,
};

#[cfg(test)]
mod tests;

/// A chunk of revision 0 as clean-up reads it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Chunk {
    /// Which chunk it is.
    key: ChunkKey,
    /// Its words joined by single spaces.
    text: String,
    /// Where each word is in `text`, in bytes, by position.
    spans: Vec<Range<usize>>,
    /// Each word's log-probability, by position.
    log_probs: Vec<Option<LogProb>>,
}

impl Chunk {
    /// The chunk `key` with `words` (text and log-probability each), or
    /// `None` if it has no words: there's nothing to name a change by.
    pub(crate) fn new<'w>(
        key: ChunkKey,
        words: impl IntoIterator<Item = (&'w str, Option<LogProb>)>,
    ) -> Option<Self> {
        let mut text = String::new();
        let mut spans = Vec::new();
        let mut log_probs = Vec::new();
        for (word, log_prob) in words {
            if !spans.is_empty() {
                text.push(' ');
            }
            let start = text.len();
            text.push_str(word);
            spans.push(start..text.len());
            log_probs.push(log_prob);
        }
        (!spans.is_empty()).then_some(Self {
            key,
            text,
            spans,
            log_probs,
        })
    }

    /// Which chunk it is.
    pub(crate) const fn key(&self) -> ChunkKey {
        self.key
    }

    /// Its words joined by single spaces: what the lookup and gate read.
    pub(crate) fn text(&self) -> &str {
        &self.text
    }

    /// The words `range` (bytes in [`Chunk::text`]) touches, or `None` if
    /// it touches none (it lies in the spaces between words).
    pub(crate) fn words(&self, range: &Range<usize>) -> Option<WordSpan> {
        let touches = |span: &Range<usize>| span.start < range.end && range.start < span.end;
        let first = self.spans.iter().position(touches)?;
        let last = self.spans.iter().rposition(touches)?;
        WordSpan::new(position(first), position(last))
    }

    /// Its words, by position.
    pub(crate) fn word_texts(&self) -> Vec<&str> {
        self.spans
            .iter()
            .filter_map(|span| self.text.get(span.clone()))
            .collect()
    }

    /// Where `words` are in [`Chunk::text`], in bytes.
    pub(crate) fn bytes(&self, words: WordSpan) -> Range<usize> {
        let at = |n: u32| usize::try_from(n).unwrap_or(usize::MAX);
        let start = self.spans.get(at(words.first())).map_or(0, |s| s.start);
        let end = self
            .spans
            .get(at(words.last()))
            .map_or(self.text.len(), |s| s.end);
        start..end
    }

    /// The lowest known log-probability among `words`.
    pub(crate) fn lowest_log_prob(&self, words: WordSpan) -> Option<LogProb> {
        let at = |n: u32| usize::try_from(n).unwrap_or(usize::MAX);
        self.log_probs
            .get(at(words.first())..=at(words.last()))
            .into_iter()
            .flatten()
            .flatten()
            .copied()
            .min_by(|a, b| a.get().total_cmp(&b.get()))
    }

    /// The text of `words` with `fixes` (byte ranges inside them, not
    /// overlapping, and what replaces each) in place.
    fn rewritten(&self, words: WordSpan, fixes: &[(Range<usize>, &str)]) -> String {
        let outer = self.bytes(words);
        let mut sorted: Vec<&(Range<usize>, &str)> = fixes.iter().collect();
        sorted.sort_by_key(|(range, _)| range.start);
        let mut out = String::new();
        let mut at = outer.start;
        for (range, replacement) in sorted {
            out.push_str(self.text.get(at..range.start).unwrap_or_default());
            out.push_str(replacement);
            at = range.end;
        }
        out.push_str(self.text.get(at..outer.end).unwrap_or_default());
        out
    }
}

/// A word position, from a count that a chunk's words never exceed.
fn position(n: usize) -> u32 {
    u32::try_from(n).unwrap_or(u32::MAX)
}

/// A candidate offered in a chunk, by the lookup or the hotword diff, with
/// where its term came from.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Offer {
    /// The heard words, as the lookup or the diff gave them.
    pub(crate) window: String,
    /// Where they are in the chunk's text, in bytes.
    pub(crate) span: Range<usize>,
    /// The chunk's words they touch.
    pub(crate) words: WordSpan,
    /// Whether they're all known, so a yes on them is a card to check and
    /// not a fix; suspect for an alias match, a listed mishearing.
    pub(crate) heard: HeardWords,
    /// The term offered.
    pub(crate) term: String,
    /// The text a yes puts in place of the heard words: the term, for the
    /// lookup's; the boosted words, for the diff's; either in the plural if
    /// the heard words end as one (#393).
    pub(crate) replacement: String,
    /// What the gate's offered list holds as the term, which it looks for
    /// inside a yes's replacement: the term, for the lookup's; for the
    /// diff's, the term if the boosted words hold it whole, or else the
    /// listed word they hold ([`nota_checks::HotwordCandidate::gate_term`]).
    pub(crate) inside: String,
    /// How it was found: by the lookup, or by the hotword diff.
    pub(crate) found: Found,
    /// Where the term came from.
    pub(crate) origin: Origin,
}

impl Offer {
    /// The candidate as the gate's offered list holds it.
    fn offered(&self) -> Offered {
        Offered {
            window: self.window.clone(),
            term: self.inside.clone(),
        }
    }
}

/// What the decider gave on a chunk's question.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Answers {
    /// One decision per candidate asked about, in order.
    Given(Vec<Said>),
    /// No answer, for the reason given: a reply that couldn't be read, or
    /// a question that couldn't be asked.
    None(String),
    /// No answer because clean-up gave up asking: the decider was down
    /// for this chunk's question on several runs, for the reason given
    /// (its last failure).
    GaveUp(String),
}

/// What a chunk's proposals record beyond each candidate.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Context {
    /// The decider the run asks: the one that answered, or for a
    /// candidate C3 skipped, the one it would have asked.
    pub(crate) decided_by: DecidedBy,
    /// The thresholds in force.
    pub(crate) thresholds: String,
}

/// A change an earlier run applied in a chunk: its words, and what they
/// read as now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Change {
    /// The chunk's words it changed.
    pub(crate) words: WordSpan,
    /// What they read as with it in place.
    pub(crate) text: String,
}

/// The changes applied in a session's chunks, by chunk, each once: every
/// fix of a change records its words and text.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Applied(BTreeMap<ChunkKey, Vec<Change>>);

impl Applied {
    /// The `changes` (each once and clear of the others), by chunk.
    pub(crate) fn new(changes: &[nota_store::Change]) -> Self {
        let mut applied = Self::default();
        for change in changes {
            applied.add(change.chunk, change.words, &change.text);
        }
        applied
    }

    /// Notes the change to `words` of `chunk`, reading `text`, unless a
    /// change to those words is noted already.
    pub(crate) fn add(&mut self, chunk: ChunkKey, words: WordSpan, text: &str) {
        let changes = self.0.entry(chunk).or_default();
        if !changes.iter().any(|c| c.words == words) {
            changes.push(Change {
                words,
                text: text.to_owned(),
            });
        }
    }

    /// The changes applied in `chunk`.
    pub(crate) fn of(&self, chunk: ChunkKey) -> &[Change] {
        self.0.get(&chunk).map_or(&[], Vec::as_slice)
    }

    /// `chunk`, if there is one, with the changes applied in it, as a
    /// neighbour the gate reads.
    pub(crate) fn beside<'a>(&'a self, chunk: Option<&'a Chunk>) -> Option<Neighbour<'a>> {
        chunk.map(|chunk| Neighbour {
            chunk,
            applied: self.of(chunk.key()),
        })
    }
}

/// A chunk read just before or after the one gated, with the changes
/// applied in it, by this run or an earlier one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Neighbour<'a> {
    /// The chunk.
    pub(crate) chunk: &'a Chunk,
    /// The changes applied in it, each once and clear of the others.
    pub(crate) applied: &'a [Change],
}

/// What's settled in and around a chunk before it is gated: the words no
/// new fix may change, the changes applied in it, and the chunks beside
/// it, all of which the gate reads as in place.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Before<'a> {
    /// Words a review or an earlier fix holds.
    pub(crate) blocked: &'a [WordSpan],
    /// The changes applied in it so far, each once and clear of the
    /// others.
    pub(crate) applied: &'a [Change],
    /// The chunk just before it in session order, if any.
    pub(crate) previous: Option<Neighbour<'a>>,
    /// The chunk just after it in session order, if any.
    pub(crate) next: Option<Neighbour<'a>>,
}

impl Before<'_> {
    /// Nothing settled in or around a chunk: a chunk no run has changed,
    /// read alone, as `nota bench` settles each.
    pub(crate) const NONE: Before<'static> = Before {
        blocked: &[],
        applied: &[],
        previous: None,
        next: None,
    };
}

/// The gate's verdict on one yes, as the outcome needs it.
#[derive(Debug, Clone, PartialEq)]
enum Verdict {
    /// Placed at `range`, with this C1 score.
    Placed {
        /// Where in the chunk's text, in bytes.
        range: Range<usize>,
        /// The text that replaces it.
        replacement: String,
        /// C1's score.
        similarity: f64,
    },
    /// Refused by `rule`, with C1's score if it was reached.
    Refused {
        /// The rule.
        rule: Refusal,
        /// C1's score.
        similarity: Option<f64>,
    },
}

impl Verdict {
    /// The gate's `decision`, as clean-up keeps it.
    fn of(decision: &GateDecision) -> Self {
        let similarity = decision.similarity().map(nota_checks::Similarity::value);
        match (decision.applied(), decision.rejection()) {
            (Some(fix), _) => Self::Placed {
                range: fix.range(),
                replacement: fix.replacement().to_owned(),
                similarity: fix.similarity().value(),
            },
            (None, Some(rule)) => Self::Refused {
                rule: refusal(rule),
                similarity,
            },
            // A decision is always one or the other.
            (None, None) => Self::Refused {
                rule: Refusal::NotOffered,
                similarity,
            },
        }
    }
}

/// The gate's rule, as the store names it.
const fn refusal(rule: Rejection) -> Refusal {
    match rule {
        Rejection::EmptySpan => Refusal::EmptySpan,
        Rejection::SpanNotFound => Refusal::SpanNotFound,
        Rejection::TooLong => Refusal::TooLong,
        Rejection::Dissimilar => Refusal::Dissimilar,
        Rejection::NotOffered => Refusal::NotOffered,
        Rejection::WindowElsewhere => Refusal::WindowElsewhere,
        Rejection::AlreadyChanged => Refusal::AlreadyChanged,
        Rejection::ReadsTwice => Refusal::ReadsTwice,
        Rejection::TermHeard => Refusal::TermHeard,
        Rejection::KnownWords => Refusal::KnownWords,
        Rejection::UnsureYes => Refusal::UnsureYes,
    }
}

/// Each asked candidate's answer: yes or no with its probability, or the
/// decision it gets when the decider gave none.
fn per_candidate(answers: &Answers, n: usize) -> Vec<Result<Said, Decided>> {
    match answers {
        // A list of the wrong length is no answer: the decider's types
        // never give one, so this is only a guard.
        Answers::Given(said) if said.len() == n => said.iter().copied().map(Ok).collect(),
        Answers::Given(said) => {
            let why = format!("{} answers for {n} candidates", said.len());
            vec![Err(Decided::NoAnswer(why)); n]
        }
        Answers::None(why) => vec![Err(Decided::NoAnswer(why.clone())); n],
        Answers::GaveUp(why) => vec![Err(Decided::GaveUp(why.clone())); n],
    }
}

/// Settles a chunk: the outcome of each of `asked` (the candidates put to
/// the decider, in order), given `answers`. `offered` is every candidate
/// the lookup offered in the chunk, which the gate checks a yes against;
/// `before` is what's settled in and around it: words no new fix may
/// change, and the changes in it and in the chunks beside it, which the
/// gate reads as in place. Gives one proposal per asked
/// candidate, in order.
pub(crate) fn settle(
    chunk: &Chunk,
    offered: &[Offer],
    asked: &[Offer],
    answers: &Answers,
    before: &Before<'_>,
    context: &Context,
) -> Vec<NewProposal> {
    let said = per_candidate(answers, asked.len());
    let verdicts = gate_yeses(chunk, offered, asked, &said, before);
    let fixes = Fixes::new(chunk, &verdicts, before.blocked);
    asked
        .iter()
        .zip(&said)
        .zip(&verdicts)
        .enumerate()
        .map(|(i, ((offer, said), verdict))| {
            let decided = decided(said, verdict.as_ref(), fixes.kept(i));
            let (words, replacement) = fixes.words_of(i).unwrap_or_else(|| {
                let text =
                    chunk.rewritten(offer.words, &[(offer.span.clone(), &offer.replacement)]);
                (offer.words, text)
            });
            NewProposal {
                proposed: proposed(chunk, offer, words, replacement, context),
                decided,
            }
        })
        .collect()
}

/// The proposal for `offer` in `chunk`, which the similarity pre-check
/// skipped: rejected and logged with C1's score, its words and text those
/// a yes would have changed.
pub(crate) fn skipped(
    chunk: &Chunk,
    offer: &Offer,
    skip: Skipped,
    context: &Context,
) -> NewProposal {
    let replacement = chunk.rewritten(offer.words, &[(offer.span.clone(), &offer.replacement)]);
    NewProposal {
        proposed: proposed(chunk, offer, offer.words, replacement, context),
        decided: Decided::Skipped {
            similarity: skip.similarity().value(),
        },
    }
}

/// The gate's verdict on each yes among `asked`, in order, with the
/// changes applied in the chunk and its neighbours (`before`) in place;
/// `None` for a candidate that isn't a yes.
fn gate_yeses(
    chunk: &Chunk,
    offered: &[Offer],
    asked: &[Offer],
    said: &[Result<Said, Decided>],
    before: &Before<'_>,
) -> Vec<Option<Verdict>> {
    let yes: Vec<usize> = said
        .iter()
        .enumerate()
        .filter(|(_, s)| {
            matches!(
                s,
                Ok(Said {
                    answer: Answer::Yes,
                    ..
                })
            )
        })
        .map(|(i, _)| i)
        .collect();
    let proposals: Vec<Proposal> = yes
        .iter()
        .map(|&i| Proposal {
            // The chunk's own text at the span, which the gate matches
            // character by character: a lookup window joins its words
            // with one space, so "amylo, diping" is offered as "amylo
            // diping" and would never be found at its span.
            heard: chunk
                .text()
                .get(asked[i].span.clone())
                .map_or_else(|| asked[i].window.clone(), str::to_owned),
            replacement: asked[i].replacement.clone(),
            // Where it was offered: a yes on one occurrence of words that
            // occur twice never changes the other. For the hotword diff,
            // that's the occurrence the beam changed.
            at: Some(asked[i].span.clone()),
            words: asked[i].heard,
            yes: sure_enough(&asked[i], &said[i]),
        })
        .collect();
    let offered: Vec<Offered> = offered.iter().map(Offer::offered).collect();
    let mut verdicts = vec![None; asked.len()];
    let Some(changed) = changed(chunk, before) else {
        // Changes that can't all be in place, in the chunk or a neighbour,
        // leave no text to check rule 5 against, so no yes passes it: each
        // is refused as reading twice, which also keeps it from being a
        // card that offers a reading rule 5 never saw. The store keeps
        // only the rule, so which changes clashed isn't recorded; no run
        // makes such changes.
        for &i in &yes {
            verdicts[i] = Some(Verdict::Refused {
                rule: Refusal::ReadsTwice,
                similarity: None,
            });
        }
        return verdicts;
    };
    let gated = gate_changed(&changed, &offered, &proposals);
    for (&i, decision) in yes.iter().zip(gated.decisions()) {
        verdicts[i] = Some(Verdict::of(decision));
    }
    verdicts
}

/// Whether what the decider `said` on `offer` is a yes sure enough to change
/// its words. One the lookup matched by an alias, a pack's or a learned
/// pair's, isn't held to the bar: its words are a listed mishearing. The
/// lookup matches none under five letters, so the hotword diff's offer on
/// those is held to it, listed or not.
fn sure_enough(offer: &Offer, said: &Result<Said, Decided>) -> Yes {
    if offer.found == Found::Alias {
        return Yes::Sure;
    }
    let yes = said.as_ref().ok().and_then(|said| said.yes);
    Yes::given(yes.map(Probability::get))
}

/// `chunk`'s text with the changes applied in it, read between its
/// neighbours with theirs, as the gate reads it (`before`), or `None` if
/// two changes in one of the three share words: runs never change words a
/// fix holds, so that's only a guard.
pub(crate) fn changed<'c>(chunk: &'c Chunk, before: &Before<'c>) -> Option<Changed<'c>> {
    let side = |n: Option<Neighbour<'c>>| match n {
        Some(n) => alone(n.chunk, n.applied).map(Some),
        None => Some(None),
    };
    let (previous, next) = (side(before.previous)?, side(before.next)?);
    Some(alone(chunk, before.applied)?.between(previous.as_ref(), next.as_ref()))
}

/// `chunk`'s text with the changes `applied` in it, read alone, or `None`
/// if two of them share words.
fn alone<'c>(chunk: &'c Chunk, applied: &[Change]) -> Option<Changed<'c>> {
    let earlier = applied
        .iter()
        .map(|change| Earlier {
            range: chunk.bytes(change.words),
            replacement: change.text.clone(),
        })
        .collect();
    Changed::new(chunk.text(), earlier).ok()
}

/// What a fix the gate placed comes to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kept {
    /// It changes the text: part of a change.
    Changes,
    /// Its replacement is the text that's there.
    Unchanged,
    /// Its words are held by a review or an earlier fix.
    Covered,
}

/// The fixes the gate placed in a chunk, as whole-word changes.
struct Fixes {
    /// For each asked candidate, what its placed fix comes to.
    kept: Vec<Option<Kept>>,
    /// For each asked candidate whose fix changes the text, its change's
    /// words and their new text.
    changes: Vec<Option<(WordSpan, String)>>,
}

impl Fixes {
    /// The placed fixes among `verdicts`, widened to words and grouped
    /// where they share one; any touching `blocked` is covered.
    fn new(chunk: &Chunk, verdicts: &[Option<Verdict>], blocked: &[WordSpan]) -> Self {
        let mut kept = vec![None; verdicts.len()];
        let mut placed: Vec<(usize, WordSpan, Range<usize>, &str)> = Vec::new();
        for (i, verdict) in verdicts.iter().enumerate() {
            let Some(Verdict::Placed {
                range, replacement, ..
            }) = verdict
            else {
                continue;
            };
            let Some(words) = chunk.words(range) else {
                kept[i] = Some(Kept::Unchanged);
                continue;
            };
            kept[i] = Some(if blocked.iter().any(|b| b.overlaps(words)) {
                Kept::Covered
            } else if chunk.text().get(range.clone()) == Some(replacement.as_str()) {
                Kept::Unchanged
            } else {
                placed.push((i, words, range.clone(), replacement));
                Kept::Changes
            });
        }
        let changes = group(chunk, placed, verdicts.len());
        Self { kept, changes }
    }

    /// What candidate `i`'s placed fix comes to, if the gate placed one.
    fn kept(&self, i: usize) -> Option<Kept> {
        self.kept.get(i).copied().flatten()
    }

    /// Candidate `i`'s change's words and text, if its fix changes the
    /// text.
    fn words_of(&self, i: usize) -> Option<(WordSpan, String)> {
        self.changes.get(i).cloned().flatten()
    }
}

/// Groups `placed` fixes (candidate, words, range, replacement) whose
/// words overlap, and gives each candidate its group's words and text.
fn group(
    chunk: &Chunk,
    mut placed: Vec<(usize, WordSpan, Range<usize>, &str)>,
    n: usize,
) -> Vec<Option<(WordSpan, String)>> {
    placed.sort_by_key(|(_, words, ..)| *words);
    let mut out = vec![None; n];
    let mut start = 0;
    while start < placed.len() {
        let mut words = placed[start].1;
        // The first fix overlaps its own words, so the run starts with it.
        let mut end = start;
        while let Some(next) = placed.get(end).filter(|p| p.1.overlaps(words)) {
            words = WordSpan::new(words.first(), words.last().max(next.1.last())).unwrap_or(words);
            end += 1;
        }
        let fixes: Vec<(Range<usize>, &str)> = placed[start..end]
            .iter()
            .map(|(_, _, range, replacement)| (range.clone(), *replacement))
            .collect();
        let text = chunk.rewritten(words, &fixes);
        for (i, ..) in &placed[start..end] {
            out[*i] = Some((words, text.clone()));
        }
        start = end;
    }
    out
}

/// The decision on a candidate: its answer (or the decision for having
/// none), the gate's verdict on a yes, and what a placed fix comes to.
fn decided(said: &Result<Said, Decided>, verdict: Option<&Verdict>, kept: Option<Kept>) -> Decided {
    let said = match said {
        Ok(said) => said,
        Err(none) => return none.clone(),
    };
    let yes: Option<Probability> = said.yes;
    match (said.answer, verdict, kept) {
        (Answer::No, ..) => Decided::No { yes },
        // The gate gives every yes a verdict; a yes without one is taken
        // as refused, so nothing is applied that the gate didn't place.
        (Answer::Yes, None, _) => Decided::Refused {
            yes,
            rule: Refusal::NotOffered,
            similarity: None,
        },
        (Answer::Yes, Some(Verdict::Refused { rule, similarity }), _) => Decided::Refused {
            yes,
            rule: *rule,
            similarity: *similarity,
        },
        (Answer::Yes, Some(Verdict::Placed { similarity, .. }), kept) => {
            let similarity = *similarity;
            match kept {
                Some(Kept::Changes) => Decided::Applied { yes, similarity },
                Some(Kept::Covered) => Decided::Covered { yes, similarity },
                Some(Kept::Unchanged) | None => Decided::Unchanged { yes, similarity },
            }
        }
    }
}

/// What a proposal records about `offer`, whose outcome is for `words`
/// of `chunk`, reading `replacement`.
fn proposed(
    chunk: &Chunk,
    offer: &Offer,
    words: WordSpan,
    replacement: String,
    context: &Context,
) -> Proposed {
    Proposed {
        chunk: chunk.key(),
        words,
        offered: offer.words,
        heard: offer.window.clone(),
        term: offer.term.clone(),
        replacement,
        origin: offer.origin.clone(),
        found: offer.found,
        decided_by: context.decided_by.clone(),
        log_prob: chunk.lowest_log_prob(offer.words),
        thresholds: context.thresholds.clone(),
    }
}
