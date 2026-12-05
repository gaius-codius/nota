//! What each of Review's actions writes: the [`Correction`] for
//! [`Store::correct`](nota_store::Store::correct), worked out from the
//! session as just read.
//!
//! A correction is one change to the text (or none, for "keep as heard"),
//! the reviews it gives and the learned pairs it makes, written together.
//! The change is always on the final text's own words, so an undo and a
//! fix accepted again are each a new revision on the newest, and both
//! stay in the history.

use std::collections::BTreeMap;
use std::fmt;

use nota_store::{
    Change, ChunkKey, Correction, FinalLine, Proposal, Reviewed, StoreError, Verdict,
};
use nota_tui::{CorrectionId, ReviewAction};

use super::view::{Placed, Stored, candidates, chunks, in_text, original};

/// Why a change couldn't be saved. Nothing was written.
#[derive(Debug)]
pub(super) enum Unsaved {
    /// The correction named isn't one of the session's proposals.
    NoSuchCorrection,
    /// The correction's words aren't in the session's text.
    NoWords,
    /// The calendar's time, which a learned pair records, couldn't be
    /// read.
    NoTime,
    /// The library couldn't read the session, or refused the write.
    Store(StoreError),
}

impl fmt::Display for Unsaved {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoSuchCorrection => f.write_str("that correction isn't in this session"),
            Self::NoWords => f.write_str("its words aren't in the text"),
            Self::NoTime => f.write_str("the calendar's time can't be read"),
            Self::Store(e) => write!(f, "{e}"),
        }
    }
}

impl std::error::Error for Unsaved {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Store(e) => Some(e),
            _ => None,
        }
    }
}

impl From<StoreError> for Unsaved {
    fn from(e: StoreError) -> Self {
        Self::Store(e)
    }
}

/// The correction `action` writes on the session `stored` holds; `None`
/// for an action that writes nothing (a blank word typed, playing a
/// moment, leaving).
///
/// # Errors
///
/// [`Unsaved::NoSuchCorrection`] if the action names a proposal the
/// session hasn't, and [`Unsaved::NoWords`] if an undo's words aren't in
/// the text.
pub(super) fn correction(
    action: &ReviewAction,
    stored: &Stored,
) -> Result<Option<Correction>, Unsaved> {
    let lines = stored.lines.as_deref().unwrap_or_default();
    let chunks = chunks(lines);
    let find = |id: CorrectionId| proposal(&stored.proposals, id);
    Ok(Some(match action {
        ReviewAction::Undo(id) => undo(find(*id)?, &stored.proposals, &chunks)?,
        ReviewAction::Accept(id) => accept(find(*id)?),
        ReviewAction::Choose { card, chosen } => choose(find(*card)?, find(*chosen)?),
        ReviewAction::Edit { card, text } => match edit(find(*card)?, text) {
            Some(correction) => correction,
            None => return Ok(None),
        },
        ReviewAction::KeepAsHeard(card) => keep_as_heard(&candidates(
            find(*card)?,
            &stored.proposals,
            &stored.learned,
        )),
        ReviewAction::Play(_) | ReviewAction::Home | ReviewAction::Quit => return Ok(None),
    }))
}

/// The proposal `id` names among `proposals`.
///
/// # Errors
///
/// [`Unsaved::NoSuchCorrection`] if none has that number.
pub(super) fn proposal(proposals: &[Proposal], id: CorrectionId) -> Result<&Proposal, Unsaved> {
    proposals
        .iter()
        .find(|p| p.id.get() == id.get())
        .ok_or(Unsaved::NoSuchCorrection)
}

/// The change that puts `p`'s text in place of its words.
fn change(p: &Proposal, text: String) -> Change {
    Change {
        chunk: p.proposed.chunk,
        words: p.proposed.words,
        text,
    }
}

/// Undoing the fix `p` is part of: its words read as heard again, and
/// every proposal the text shows on those words is rejected, with its
/// term, for its heard words.
fn undo(
    p: &Proposal,
    proposals: &[Proposal],
    chunks: &BTreeMap<ChunkKey, Placed<'_>>,
) -> Result<Correction, Unsaved> {
    let line: &FinalLine = chunks.get(&p.proposed.chunk).ok_or(Unsaved::NoWords)?.line;
    let heard = original(line, p.proposed.words).ok_or(Unsaved::NoWords)?;
    let undone: Vec<&Proposal> = proposals
        .iter()
        .filter(|q| q.proposed.chunk == p.proposed.chunk && q.proposed.words == p.proposed.words)
        .filter(|q| in_text(q, Some(line)))
        .collect();
    Ok(Correction {
        change: Some(change(p, heard)),
        reviews: undone.iter().map(|q| (q.id, Reviewed::Rejected)).collect(),
        pairs: undone
            .iter()
            .map(|q| pair(q, &q.proposed.term, Verdict::Rejected))
            .collect(),
    })
}

/// Accepting `p`: its replacement in place of its words, and its term
/// learned for its heard words.
fn accept(p: &Proposal) -> Correction {
    Correction {
        change: Some(change(p, p.proposed.replacement.clone())),
        reviews: vec![(p.id, Reviewed::Accepted)],
        pairs: vec![pair(p, &p.proposed.term, Verdict::Accepted)],
    }
}

/// Answering the card `card` with the candidate `chosen`: the chosen
/// one's replacement in place of its words, accepted and learned, and the
/// card rejected if it's another.
fn choose(card: &Proposal, chosen: &Proposal) -> Correction {
    let mut reviews = vec![(chosen.id, Reviewed::Accepted)];
    if card.id != chosen.id {
        reviews.push((card.id, Reviewed::Rejected));
    }
    Correction {
        change: Some(change(chosen, chosen.proposed.replacement.clone())),
        reviews,
        pairs: vec![pair(chosen, &chosen.proposed.term, Verdict::Accepted)],
    }
}

/// Answering the card `card` with the word `typed`, trimmed: its
/// replacement with the typed word in place of its term's first
/// occurrence (or the typed word alone, if the replacement hasn't the
/// term), the card accepted, and the typed word learned for its heard
/// words. `None` for a blank word.
fn edit(card: &Proposal, typed: &str) -> Option<Correction> {
    let typed = typed.trim();
    if typed.is_empty() {
        return None;
    }
    let proposed = &card.proposed;
    let text = if proposed.replacement.contains(&proposed.term) {
        proposed.replacement.replacen(&proposed.term, typed, 1)
    } else {
        typed.to_owned()
    };
    Some(Correction {
        change: Some(change(card, text)),
        reviews: vec![(card.id, Reviewed::Accepted)],
        pairs: vec![pair(card, typed, Verdict::Accepted)],
    })
}

/// Keeping a card's words as heard: no change, and each of its
/// `candidates` (the card first) rejected, with its term, for its heard
/// words.
fn keep_as_heard(candidates: &[&Proposal]) -> Correction {
    Correction {
        change: None,
        reviews: candidates
            .iter()
            .map(|p| (p.id, Reviewed::Rejected))
            .collect(),
        pairs: candidates
            .iter()
            .map(|p| pair(p, &p.proposed.term, Verdict::Rejected))
            .collect(),
    }
}

/// The learned pair of `p`'s heard words and `term`, with `verdict`.
fn pair(p: &Proposal, term: &str, verdict: Verdict) -> (String, String, Verdict) {
    (p.proposed.heard.clone(), term.to_owned(), verdict)
}
