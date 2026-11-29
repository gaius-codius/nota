//! The end of a clean-up run: which yeses the gate refused become "to
//! check" cards, and the change each applied fix makes.
//!
//! **The cap.** A session shows at most one card per [`CARD_EVERY`] of
//! recording, rounded up, so any recording with a signal can show one.
//! Cards already shown count against it, so a run on a session that has
//! them adds only what's left.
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
//! **Yeses that read words twice.** A yes the gate refused because it
//! would make the text read words twice ([`Refusal::ReadsTwice`]) is left
//! out the same way: its card would offer the doubled reading ("type 2
//! diabetes" just after "type") that the gate refused.
//!
//! **The ranking**, best first, is a total order, so the same proposals
//! always rank the same way whatever order they're read in: the decider's
//! yes probability (highest first, none last); then the lowest
//! log-probability among the heard words (lowest first, none last): the
//! recogniser was least sure of them; then C1's score (highest first);
//! then place in the session (track, chunk, first word); then the term;
//! then the proposal's number.

use std::cmp::Ordering;
use std::collections::BTreeSet;
use std::time::Duration;

use nota_core::decide::Probability;
use nota_store::{Change, Decided, Outcome, Placing, Proposal, Refusal};

#[cfg(test)]
mod tests;

/// How much recording earns a session one card: ten minutes.
pub(crate) const CARD_EVERY: Duration = Duration::from_secs(600); // check-bound

/// The most cards a recording `recorded` long shows: one per
/// [`CARD_EVERY`], rounded up.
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

/// Whether `yes` is on a word one of the applied `fixes` changed.
fn on_changed_words(yes: &Proposal, fixes: &[&Proposal]) -> bool {
    fixes.iter().any(|fix| {
        fix.proposed.chunk == yes.proposed.chunk && fix.proposed.words.overlaps(yes.proposed.words)
    })
}

/// Whether the gate refused `yes` because it would read words twice.
fn reads_twice(yes: &Proposal) -> bool {
    matches!(
        yes.decided,
        Decided::Refused {
            rule: Refusal::ReadsTwice,
            ..
        }
    )
}

/// The applied fixes among `proposals`, written or not.
fn applied_fixes(proposals: &[Proposal]) -> Vec<&Proposal> {
    proposals
        .iter()
        .filter(|p| matches!(p.outcome, Outcome::Applied(_)))
        .collect()
}

/// The cards shown already, split into those still shown and those not
/// reviewed on words one of the applied `fixes` changed, which it
/// supersedes (the module's docs), each in the order they were stored.
fn shown<'a>(
    proposals: &'a [Proposal],
    fixes: &[&Proposal],
) -> (Vec<&'a Proposal>, Vec<&'a Proposal>) {
    proposals
        .iter()
        .filter(|p| p.outcome == Outcome::Card)
        .partition(|p| p.reviewed() || !on_changed_words(p, fixes))
}

/// The refused yeses still to rank, split into those that can be cards,
/// best first, and those left out: on words one of the applied `fixes`
/// changed, or reading words twice (the module's docs), in the order they
/// were stored.
fn to_rank<'a>(
    proposals: &'a [Proposal],
    fixes: &[&Proposal],
) -> (Vec<&'a Proposal>, Vec<&'a Proposal>) {
    let (changed, mut rankable): (Vec<&Proposal>, Vec<&Proposal>) = proposals
        .iter()
        .filter(|p| p.outcome == Outcome::ToRank)
        .partition(|p| on_changed_words(p, fixes) || reads_twice(p));
    rankable.sort_by(|a, b| rank(a, b));
    (rankable, changed)
}

/// What the end of a run writes for a session with `proposals` and
/// `recorded` of recording: the cards shown already that an applied fix
/// supersedes, which take no place under the cap; its cards up to the
/// cap; the rest over it, after them the yeses on words an applied fix
/// changed, which take no place under the cap either; and the change each
/// applied fix not yet written makes (fixes merged into one change carry
/// the same words and text, so each is written once).
pub(crate) fn placing(proposals: &[Proposal], recorded: Duration) -> Placing {
    let fixes = applied_fixes(proposals);
    let (shown, superseded) = shown(proposals, &fixes);
    let room = card_cap(recorded).saturating_sub(shown.len());
    let (ranked, changed) = to_rank(proposals, &fixes);
    let (cards, over) = ranked.split_at(room.min(ranked.len()));
    let mut seen = BTreeSet::new();
    let mut placing = Placing {
        cards: cards.iter().map(|p| p.id).collect(),
        over_cap: over.iter().chain(&changed).map(|p| p.id).collect(),
        superseded: superseded.iter().map(|p| p.id).collect(),
        ..Placing::default()
    };
    for p in proposals
        .iter()
        .filter(|p| p.outcome == Outcome::Applied(None))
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
