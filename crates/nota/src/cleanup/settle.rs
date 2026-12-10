//! What a session's text reads as, for rule 5 and for what a run's end
//! writes, once the applied fixes not yet written to a revision are
//! settled against what Review did since (#367).
//!
//! **A fix not yet written** is one a run applied and stored, but whose
//! run stopped before its end (a recording started, say): no revision
//! holds it yet. The job then waits, and Review can write while it waits.
//! The next run's end writes it, unless Review got there first.
//!
//! **Review's word wins.** A fix not yet written is overruled, and never
//! written, when in its chunk a change the newest revision shows overlaps
//! its words (a word accepted or typed on Review, or an undo, which writes
//! the words as heard), or a proposal the user reviewed does (a card
//! answered "keep as heard" writes no change). Neither can come before the
//! fix: a run offers nothing on reviewed or changed words, so either came
//! after it, from Review.
//!
//! **The rest are put to rule 5 again**, in the order they were stored,
//! which is the order the gate let them through: each with the newest
//! revision's changes in place and the fixes kept before it. One that
//! would now make the text read words twice (a word the user accepted just
//! beside it, say) is dropped too, and never written. Fixes merged into one
//! change share its words and text, so they share one fate.
//!
//! The gate of a later run reads the same text ([`Settled::in_place`]), so
//! it never gates a yes against a fix its own end then drops.

use std::collections::BTreeMap;

use nota_store::{Change, ChunkKey, Dropped, FinalLine, Outcome, Proposal, ProposalId, WordSpan};

use super::cards::Text;
use super::{chunk_of, heard};
use crate::cleanup::chunk::Chunk;

/// A session's text once its fixes not yet written are settled.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Settled {
    /// The changes in place, each once and clear of the others: each
    /// change the newest revision shows that doesn't read as the words
    /// heard (an undone fix is no change), then each fix not yet written
    /// that is kept.
    pub(crate) in_place: Vec<Change>,
    /// The fixes not yet written that are dropped, each with why, in the
    /// order they were stored.
    pub(crate) dropped: Vec<(ProposalId, Dropped)>,
}

impl Settled {
    /// Whether proposal `id` is a fix not yet written that is dropped.
    pub(crate) fn drops(&self, id: ProposalId) -> bool {
        self.dropped.iter().any(|&(d, _)| d == id)
    }
}

/// One change the fixes not yet written make: the fixes merged into it,
/// in the order they were stored, and the change.
struct Unwritten {
    /// The fixes.
    fixes: Vec<ProposalId>,
    /// The change they make.
    change: Change,
}

/// The session's text as the newest revision shows it in `lines`, with
/// the fixes not yet written among `proposals` settled against it (the
/// module's docs).
pub(crate) fn settle(lines: &[FinalLine], proposals: &[Proposal]) -> Settled {
    let mut in_place = shown(lines);
    let chunks: Vec<Chunk> = lines.iter().filter_map(chunk_of).collect();
    let mut text = Text::new(&chunks, &in_place);
    let touched = touched(lines, proposals);
    let mut dropped = Vec::new();
    for unwritten in unwritten(proposals) {
        let at = &unwritten.change;
        let why = if overlaps(&touched, at.chunk, at.words) {
            Some(Dropped::Overruled)
        } else if text.reads_twice_at(at.chunk, at.words, &at.text) {
            Some(Dropped::ReadsTwice)
        } else {
            None
        };
        if let Some(why) = why {
            dropped.extend(unwritten.fixes.iter().map(|&id| (id, why)));
        } else {
            text.add(at);
            in_place.push(unwritten.change);
        }
    }
    Settled { in_place, dropped }
}

/// The changes the newest revision shows in `lines` that don't read as
/// the words heard: an undone fix is no change.
fn shown(lines: &[FinalLine]) -> Vec<Change> {
    let mut changes = Vec::new();
    for line in lines {
        for shown in &line.changes {
            if heard(line, shown.words).as_deref() != Some(shown.text.as_str()) {
                changes.push(Change {
                    chunk: line.heard.key(),
                    words: shown.words,
                    text: shown.text.clone(),
                });
            }
        }
    }
    changes
}

/// The words Review touched, by chunk: every change the newest revision
/// shows in `lines`, one that reads as heard included, and the words of
/// every proposal among `proposals` the user reviewed.
fn touched(lines: &[FinalLine], proposals: &[Proposal]) -> BTreeMap<ChunkKey, Vec<WordSpan>> {
    let mut touched: BTreeMap<ChunkKey, Vec<WordSpan>> = BTreeMap::new();
    for line in lines {
        let words = line.changes.iter().map(|shown| shown.words);
        touched.entry(line.heard.key()).or_default().extend(words);
    }
    for p in proposals.iter().filter(|p| p.reviewed()) {
        let at = &p.proposed;
        touched.entry(at.chunk).or_default().push(at.words);
    }
    touched
}

/// Whether `words` of `chunk` overlap any of the `touched` words.
fn overlaps(touched: &BTreeMap<ChunkKey, Vec<WordSpan>>, chunk: ChunkKey, words: WordSpan) -> bool {
    touched
        .get(&chunk)
        .is_some_and(|spans| spans.iter().any(|w| w.overlaps(words)))
}

/// The changes the fixes not yet written among `proposals` make, in the
/// order their first fix was stored, each with every fix merged into it.
fn unwritten(proposals: &[Proposal]) -> Vec<Unwritten> {
    let mut changes: Vec<Unwritten> = Vec::new();
    // Where each chunk and words' change is in `changes`.
    let mut at: BTreeMap<(ChunkKey, WordSpan), usize> = BTreeMap::new();
    for p in proposals
        .iter()
        .filter(|p| p.outcome == Outcome::Applied(None))
    {
        let fix = &p.proposed;
        // Fixes merged into one change carry the same words and text.
        let same = at.get(&(fix.chunk, fix.words)).copied();
        if let Some(same) = same.and_then(|i| changes.get_mut(i)) {
            same.fixes.push(p.id);
        } else {
            at.insert((fix.chunk, fix.words), changes.len());
            changes.push(Unwritten {
                fixes: vec![p.id],
                change: Change {
                    chunk: fix.chunk,
                    words: fix.words,
                    text: fix.replacement.clone(),
                },
            });
        }
    }
    changes
}
