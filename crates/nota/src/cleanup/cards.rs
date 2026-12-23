//! The end of a clean-up run: which yeses the gate refused become "to
//! check" cards, and the change each applied fix it writes makes.
//!
//! **The cap.** A session shows at most one card per started
//! [`CARD_EVERY`] (300 s) of its final text, so any recording with a
//! signal can show one. The final text's length is its longest span on
//! one track, from the start of its first line to the end of its last
//! (#313), not the length of the recording. Cards already shown count
//! against it, so a run on a session that has them adds only what's left.
//!
//! **Yeses on changed words.** A refused yes whose words overlap a word
//! an applied fix changed, in the same chunk (the fix's widened words),
//! asks about text that no longer reads that way: "glycate" once
//! "glycated haemoglobin" is in. It is never ranked and never a card, and
//! takes no place under the cap; it is stored as refused and logged, as a
//! yes over the cap is. Such a yes comes from the same run as its fix: a
//! later run offers nothing on an applied fix's words, but a fix an
//! earlier run applied counts too, so the rule doesn't rest on that.
//!
//! **Cards on words a later fix changed.** A card an earlier run showed
//! whose words a fix applied since overlaps, in the same chunk, asks about
//! text that no longer reads that way too. Clean-up holds only reviewed or
//! applied words, so a card the user hasn't reviewed can have its words
//! offered and fixed by a later run (after a pack update, say). At the
//! run's end such a card, if still not reviewed, is superseded by the fix
//! ([`Outcome::Superseded`]): no longer a card, it takes no place under
//! the cap, so the run can show another in its place. It stays stored.
//! A reviewed card stays a card, and so do its words: clean-up holds them.
//!
//! **Yeses on known words** (#396). A yes the gate refused only because
//! its words are all known ([`Refusal::KnownWords`]) is ranked like any
//! other: these are the yeses a person can settle. One whose words another
//! yes then changed is left out as above.
//!
//! **Unsure yeses** (#412). So is one the gate refused only because the
//! decider wasn't sure enough of it ([`Refusal::UnsureYes`]). The ranking
//! puts it after the yeses with a higher probability, so over the cap these
//! are the first to go unasked.
//!
//! **One card for one place.** The gate places none of the yeses it
//! refuses, so two can be on overlapping words: the lookup's "samples now"
//! and the hotword diff's "samples". Only the best ranked is a card; the
//! others are stored as over the cap, and so is a yes on the words of a
//! card already shown, reviewed or not: a run offers nothing on reviewed
//! words, but one stopped before its end can leave such a yes to rank.
//!
//! **Yeses that read words twice.** A yes the gate refused because it
//! would make the text read words twice ([`Refusal::ReadsTwice`]) is left
//! out the same way: its card would offer the doubled reading ("type 2
//! diabetes" just after "type") that the gate refused.
//!
//! **Yeses on a term heard already.** So is a yes the gate refused because
//! its words hold the term ([`Refusal::TermHeard`]): its card would offer
//! to lose a word or a plural that was heard right ("dinosaurs" for
//! "dinosaur").
//!
//! **Cards that would read words twice beside a fix** (#333). A card's
//! reading is put to rule 5 at the run's end, with the changes in place in
//! its chunk and in the chunks just before and after it
//! ([`nota_checks::would_read_twice`]): its text in place of its words may
//! not read words twice beside the text around it, nor make one of those
//! changes read twice in a way it didn't. The changes in place are the
//! ones the newest revision shows, with the fixes not yet written to one
//! ([`super::settle`], #360), as the gate reads them: a word the user
//! accepted or typed on Review counts, and a fix they undid doesn't. A
//! card the gate refused for an earlier rule never met rule 5, one on known
//! words or an unsure yes met it only as the text stood then, and a fix
//! applied since, beside it or just across a chunk's edge, can change what
//! it reads beside: a card "type" for "tyype" just before a later fix's
//! "type 2 diabetes". A card shown already that fails it, if not reviewed,
//! is superseded as one on changed words is, freeing its place; a refused
//! yes still to rank that fails it is left out, as one that reads twice is.
//! The test is the gate's as it
//! stands, so a card that would read twice beside the text alone is left
//! out too: the lookup offers inside one chunk, so one can repeat a
//! neighbour's last words. A card whose words a fix
//! changed, or where the changes in its chunk or a chunk beside it clash,
//! is left out without the test: rule 5 can't place it. Rule 5's inner
//! part, a doubled run inside the replacement, needs the term the gate let
//! through, so it isn't read.
//!
//! **Fixes not yet written that Review got to first** (#367). A run
//! stopped before its end leaves its fixes unwritten, and Review can write
//! while the job waits. The run's end settles them first
//! ([`super::settle`]): one whose words the user changed or reviewed since
//! is dropped as overruled, and one that would now read words twice with
//! the text Review left is dropped as reading twice. Neither is written or
//! counts as in place. An overruled fix's words were answered on Review, so
//! no card or yes asks about them; a fix dropped for reading twice leaves
//! its words as heard, open to a card.
//!
//! **The ranking**, best first, is a total order, so the same proposals
//! always rank the same way whatever order they're read in: the decider's
//! yes probability (highest first, none last); then the lowest
//! log-probability among the heard words (lowest first, none last): the
//! recogniser was least sure of them; then C1's score (highest first);
//! then place in the session (track, chunk, first word); then the term;
//! then the proposal's number.

use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet};
use std::ops::Range;
use std::time::Duration;

use nota_checks::would_read_twice;
use nota_core::decide::Probability;
use nota_store::{
    Change, ChunkKey, Decided, Dropped, FinalLine, Outcome, Placing, Proposal, Refusal,
};

use super::chunk::{self, Applied, Before, Chunk};
use super::chunk_of;
use super::settle::{Settled, settle};

#[cfg(test)]
mod tests;

/// How much final text earns a session one card: five minutes, measured
/// as the longest span of it on one track.
pub(crate) const CARD_EVERY: Duration = Duration::from_secs(300); // check-bound

/// The most cards a session whose final text spans `recorded` shows: one
/// per [`CARD_EVERY`], rounded up.
pub(crate) fn card_cap(recorded: Duration) -> usize {
    let every = CARD_EVERY.as_nanos();
    let cards = recorded.as_nanos().div_ceil(every);
    usize::try_from(cards).unwrap_or(usize::MAX)
}

/// The decider's yes probability and C1's score that a refused yes is
/// ranked by; none for any other proposal.
fn signals(proposal: &Proposal) -> (Option<f64>, Option<f64>) {
    match &proposal.decided {
        Decided::Refused {
            yes, similarity, ..
        } => (yes.map(Probability::get), *similarity),
        _ => (None, None),
    }
}

/// `a` against `b` where higher is better and none is worst: the better
/// one first.
fn higher_first(a: Option<f64>, b: Option<f64>) -> Ordering {
    match (a, b) {
        (Some(a), Some(b)) => b.total_cmp(&a),
        (Some(_), None) => Ordering::Less,
        (None, Some(_)) => Ordering::Greater,
        (None, None) => Ordering::Equal,
    }
}

/// `a` against `b` in card order (the module's docs).
fn rank(a: &Proposal, b: &Proposal) -> Ordering {
    let (a_yes, a_similarity) = signals(a);
    let (b_yes, b_similarity) = signals(b);
    let lowest = |p: &Proposal| p.proposed.log_prob.map(|l| -f64::from(l.get()));
    let place = |p: &Proposal| (p.proposed.chunk, p.proposed.offered);
    higher_first(a_yes, b_yes)
        .then_with(|| higher_first(lowest(a), lowest(b)))
        .then_with(|| higher_first(a_similarity, b_similarity))
        .then_with(|| place(a).cmp(&place(b)))
        .then_with(|| a.proposed.term.cmp(&b.proposed.term))
        .then_with(|| a.id.cmp(&b.id))
}

/// Whether `yes` is on a word of one of `others`, in the same chunk.
fn on_words_of(yes: &Proposal, others: &[&Proposal]) -> bool {
    others.iter().any(|other| {
        other.proposed.chunk == yes.proposed.chunk
            && other.proposed.words.overlaps(yes.proposed.words)
    })
}

/// Whether the gate refused `yes` by a rule that keeps it off the cards:
/// it would read words twice, or its words hold the term already.
fn no_card(yes: &Proposal) -> bool {
    matches!(
        yes.decided,
        Decided::Refused {
            rule: Refusal::ReadsTwice | Refusal::TermHeard,
            ..
        }
    )
}

/// A session's text as rule 5 reads a card, or a fix not yet written
/// ([`super::settle`]), in it: its chunks in session order, and the
/// changes in place in each.
pub(super) struct Text<'a> {
    /// The chunks with words, in session order.
    chunks: &'a [Chunk],
    /// Where each chunk is in `chunks`.
    at: BTreeMap<ChunkKey, usize>,
    /// The changes in place in each chunk ([`super::settle`]).
    applied: Applied,
}

impl<'a> Text<'a> {
    /// The session's `chunks`, with the changes `in_place` (each once and
    /// clear of the others).
    pub(super) fn new(chunks: &'a [Chunk], in_place: &[Change]) -> Self {
        let applied = Applied::new(in_place);
        let at = chunks
            .iter()
            .enumerate()
            .map(|(i, c)| (c.key(), i))
            .collect();
        Self {
            chunks,
            at,
            applied,
        }
    }

    /// Whether `card`'s reading, its text in place of its words, would
    /// read words twice with the changes in place, in its chunk and the
    /// chunks beside it, or make one of those changes read twice (the
    /// module's docs). A card whose chunk has no words stored has nothing
    /// to read beside, so it doesn't; one whose chunk's changes clash, or
    /// that overlaps a change, can't be placed, so it does.
    fn reads_twice(&self, card: &Proposal) -> bool {
        let at = &card.proposed;
        self.reads_twice_at(at.chunk, |c| (c.bytes(at.words), at.replacement.as_str()))
    }

    /// Whether a reading in `chunk` would read words twice with the changes
    /// in place, as [`Self::reads_twice`] says of a card: `place` gives the
    /// bytes of the chunk's text it replaces and what replaces them.
    pub(super) fn reads_twice_at<'r>(
        &self,
        chunk: ChunkKey,
        place: impl FnOnce(&Chunk) -> (Range<usize>, &'r str),
    ) -> bool {
        let Some((&i, at_chunk)) = self
            .at
            .get(&chunk)
            .and_then(|i| Some((i, self.chunks.get(*i)?)))
        else {
            return false;
        };
        let previous = i.checked_sub(1).and_then(|p| self.chunks.get(p));
        let before = Before {
            applied: self.applied.of(chunk),
            previous: self.applied.beside(previous),
            next: self.applied.beside(self.chunks.get(i + 1)),
            ..Before::NONE
        };
        let Some(changed) = chunk::changed(at_chunk, &before) else {
            return true;
        };
        let (range, replacement) = place(at_chunk);
        would_read_twice(&changed, range, replacement).unwrap_or(true)
    }

    /// The chunks rule 5 reads for a reading in `chunk`: it and the chunks
    /// just before and after it, those the session has.
    pub(super) fn around(&self, chunk: ChunkKey) -> Vec<ChunkKey> {
        let Some(&i) = self.at.get(&chunk) else {
            return vec![chunk];
        };
        let previous = i.checked_sub(1).and_then(|p| self.chunks.get(p));
        [previous, self.chunks.get(i), self.chunks.get(i + 1)]
            .into_iter()
            .flatten()
            .map(Chunk::key)
            .collect()
    }

    /// Notes `change` as in place, unless a change to its words is noted
    /// already.
    pub(super) fn add(&mut self, change: &Change) {
        self.applied.add(change.chunk, change.words, &change.text);
    }
}

/// The applied fixes among `proposals` whose words a card or a yes may
/// not ask about: those written or to be written, and those `settled`
/// drops as overruled, whose words the user answered on Review. A fix
/// dropped for reading twice leaves its words as heard and unanswered.
fn applied_fixes<'a>(proposals: &'a [Proposal], settled: &Settled) -> Vec<&'a Proposal> {
    proposals
        .iter()
        .filter(|p| {
            matches!(p.outcome, Outcome::Applied(_))
                && settled.dropped_as(p.id) != Some(Dropped::ReadsTwice)
        })
        .collect()
}

/// Whether `card` is left out: on words one of the applied `fixes`
/// changed, or reading words twice with the changes in place in `text`
/// (the module's docs).
fn left_out(card: &Proposal, fixes: &[&Proposal], text: &Text<'_>) -> bool {
    on_words_of(card, fixes) || text.reads_twice(card)
}

/// The cards shown already, split into those still shown and those not
/// reviewed that the applied `fixes` leave out ([`left_out`]), which they
/// supersede (the module's docs), each in the order they were stored.
fn shown<'a>(
    proposals: &'a [Proposal],
    fixes: &[&Proposal],
    text: &Text<'_>,
) -> (Vec<&'a Proposal>, Vec<&'a Proposal>) {
    proposals
        .iter()
        .filter(|p| p.outcome == Outcome::Card)
        .partition(|p| p.reviewed() || !left_out(p, fixes, text))
}

/// The refused yeses still to rank, split into those that can be cards,
/// best first, and those left out: refused by a rule that makes no card
/// ([`no_card`]), or left out by the applied `fixes` ([`left_out`]; the
/// module's docs), in the order they were stored.
fn to_rank<'a>(
    proposals: &'a [Proposal],
    fixes: &[&Proposal],
    text: &Text<'_>,
) -> (Vec<&'a Proposal>, Vec<&'a Proposal>) {
    let (changed, mut rankable): (Vec<&Proposal>, Vec<&Proposal>) = proposals
        .iter()
        .filter(|p| p.outcome == Outcome::ToRank)
        .partition(|p| no_card(p) || left_out(p, fixes, text));
    rankable.sort_by(|a, b| rank(a, b));
    (rankable, changed)
}

/// The yeses `ranked`, best first, split into those that can each be a card
/// and those on the words of a better one or of a card in `shown` (the
/// module's docs), both in the order given.
fn one_for_each_place<'a>(
    ranked: Vec<&'a Proposal>,
    shown: &[&'a Proposal],
) -> (Vec<&'a Proposal>, Vec<&'a Proposal>) {
    let mut asked = shown.to_vec();
    ranked.into_iter().partition(|yes| {
        let free = !on_words_of(yes, &asked);
        if free {
            asked.push(yes);
        }
        free
    })
}

/// What the end of a run writes for a session with `proposals`,
/// `recorded` of final text (see [`card_cap`]) and its text as `lines`,
/// its newest revision, show it, in session order:
/// the cards shown already that the applied fixes supersede, which take
/// no place under the cap; its cards up to the cap; the rest over it,
/// after them those on a better one's words (`one_for_each_place`) and the
/// yeses left out before ranking (`to_rank`), which take no
/// place under the cap either; the fixes not yet written it drops; and the
/// change each applied fix not yet written that it keeps makes (fixes
/// merged into one change carry the same words and text, so each is
/// written once).
pub(crate) fn placing(proposals: &[Proposal], recorded: Duration, lines: &[FinalLine]) -> Placing {
    let settled = settle(lines, proposals);
    let fixes = applied_fixes(proposals, &settled);
    let chunks: Vec<Chunk> = lines.iter().filter_map(chunk_of).collect();
    let text = Text::new(&chunks, &settled.in_place);
    let (shown, superseded) = shown(proposals, &fixes, &text);
    let room = card_cap(recorded).saturating_sub(shown.len());
    let (ranked, changed) = to_rank(proposals, &fixes, &text);
    let (ranked, same_place) = one_for_each_place(ranked, &shown);
    let (cards, over) = ranked.split_at(room.min(ranked.len()));
    let mut seen = BTreeSet::new();
    let mut placing = Placing {
        cards: cards.iter().map(|p| p.id).collect(),
        over_cap: over
            .iter()
            .chain(&same_place)
            .chain(&changed)
            .map(|p| p.id)
            .collect(),
        superseded: superseded.iter().map(|p| p.id).collect(),
        dropped: settled.dropped.clone(),
        ..Placing::default()
    };
    for p in proposals
        .iter()
        .filter(|p| p.outcome == Outcome::Applied(None) && !settled.drops(p.id))
    {
        placing.applied.push(p.id);
        let key = (p.proposed.chunk, p.proposed.words);
        if seen.insert(key) {
            placing.changes.push(Change {
                chunk: p.proposed.chunk,
                words: p.proposed.words,
                text: p.proposed.replacement.clone(),
            });
        }
    }
    placing
}
