//! What each of Review's actions writes: the [`Correction`] for
//! [`Store::correct`](nota_store::Store::correct), worked out from the
//! session as just read.
//!
//! A correction is one change to the text (or none, for "keep as heard"),
//! the reviews it gives and the learned pairs it makes, written together.
//!
//! **A pair is learned only from a text that is the term**, or its plural.
//! A fix can write words beside its term ("statins daily" for "stat ins
//! delay"), or only a word of it. A pair holds the term alone, so one
//! learned from such a text would write less, or more, the next time those
//! words are heard. Rejecting such a text still rejects its term, or the
//! fix would come back.
//!
//! The change is always on the final text's own words, so an undo and a
//! fix accepted again are each a new revision on the newest, and both
//! stay in the history.

use std::collections::BTreeMap;
use std::fmt;

use nota_checks::written_term;
use nota_store::learned::match_key;
use nota_store::{
    Change, ChunkKey, Correction, FinalLine, Proposal, Proposed, Reviewed, StoreError, Verdict,
};
use nota_tui::{CorrectionId, ReviewAction};

use super::view::{
    Placed, Stored, candidates, change_on, chunks, clean_up_running, in_text, original,
    reads_otherwise,
};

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
    /// The session's clean-up is still running: its end would write its
    /// fixes over the user's choice.
    CleanUpRunning,
    /// A fix the text shows overlaps the change's words without being on
    /// exactly them, so the change can't replace it.
    FixInTheWay,
    /// The library couldn't read the session, or refused the write.
    Store(StoreError),
}

impl fmt::Display for Unsaved {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoSuchCorrection => f.write_str("that correction isn't in this session"),
            Self::NoWords => f.write_str("its words aren't in the text"),
            Self::NoTime => f.write_str("the calendar's time can't be read"),
            Self::CleanUpRunning => f.write_str("clean-up is still running: wait for it to finish"),
            Self::FixInTheWay => f.write_str("undo the fix on those words first"),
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
    /// `e`, with a clean-up the library found running when it came to
    /// write said as Review's own check says it, so the user sees one
    /// message for both.
    fn from(e: StoreError) -> Self {
        match e {
            StoreError::CleanUpRunning(_) => Self::CleanUpRunning,
            e => Self::Store(e),
        }
    }
}

/// The correction `action` writes on the session `stored` holds; `None`
/// for an action that writes nothing (a blank word typed, playing a
/// moment, leaving).
///
/// # Errors
///
/// [`Unsaved::CleanUpRunning`] for any action that would write while the
/// session's clean-up runs, [`Unsaved::NoSuchCorrection`] if the action
/// names a proposal the session hasn't, [`Unsaved::NoWords`] if an undo's
/// words aren't in the text, and [`Unsaved::FixInTheWay`] if an accept,
/// choice or typed word would change words a wider or other fix shows.
pub(super) fn correction(
    action: &ReviewAction,
    stored: &Stored,
) -> Result<Option<Correction>, Unsaved> {
    if matches!(
        action,
        ReviewAction::Play(_) | ReviewAction::Home | ReviewAction::Quit
    ) {
        return Ok(None);
    }
    if clean_up_running(&stored.jobs) {
        return Err(Unsaved::CleanUpRunning);
    }
    let lines = stored.lines.as_deref().unwrap_or_default();
    let chunks = chunks(lines);
    let find = |id: CorrectionId| proposal(&stored.proposals, id);
    let correction = match action {
        ReviewAction::Undo(id) => return Ok(Some(undo(find(*id)?, &stored.proposals, &chunks)?)),
        ReviewAction::Accept(id) => accept(find(*id)?),
        ReviewAction::Choose { card, chosen } => choose(find(*card)?, find(*chosen)?),
        ReviewAction::Edit { card, text } => match edit(find(*card)?, text, &chunks) {
            Some(correction) => correction,
            None => return Ok(None),
        },
        ReviewAction::KeepAsHeard(card) => keep_as_heard(&candidates(
            find(*card)?,
            &stored.proposals,
            &stored.learned,
        )),
        ReviewAction::Play(_) | ReviewAction::Home | ReviewAction::Quit => return Ok(None),
    };
    clear_of_other_fixes(correction.change.as_ref(), &chunks)?;
    Ok(Some(correction))
}

/// Checks that `change`, if there is one, doesn't overlap a fix the text
/// shows on other words: writing it would leave that fix half replaced.
/// A fix on exactly its words is fine, as the change replaces it.
///
/// # Errors
///
/// [`Unsaved::FixInTheWay`] if it would.
fn clear_of_other_fixes(
    change: Option<&Change>,
    chunks: &BTreeMap<ChunkKey, Placed<'_>>,
) -> Result<(), Unsaved> {
    let Some(change) = change else {
        return Ok(());
    };
    let Some(placed) = chunks.get(&change.chunk) else {
        return Ok(());
    };
    let line = placed.line;
    let in_the_way = line.changes.iter().any(|shown| {
        shown.words != change.words
            && shown.words.overlaps(change.words)
            && reads_otherwise(line, shown)
    });
    if in_the_way {
        Err(Unsaved::FixInTheWay)
    } else {
        Ok(())
    }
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
/// every proposal the text shows on those words is rejected, with the
/// term the text reads (a word the user typed, if they did), for its
/// heard words.
fn undo(
    p: &Proposal,
    proposals: &[Proposal],
    chunks: &BTreeMap<ChunkKey, Placed<'_>>,
) -> Result<Correction, Unsaved> {
    let line: &FinalLine = chunks.get(&p.proposed.chunk).ok_or(Unsaved::NoWords)?.line;
    let heard = original(line, p.proposed.words).ok_or(Unsaved::NoWords)?;
    let shown = change_on(line, p.proposed.words).map_or("", |change| change.text.as_str());
    let undone: Vec<&Proposal> = proposals
        .iter()
        .filter(|q| q.proposed.chunk == p.proposed.chunk && q.proposed.words == p.proposed.words)
        .filter(|q| in_text(q, Some(line), proposals))
        .collect();
    Ok(Correction {
        change: Some(change(p, heard)),
        reviews: undone.iter().map(|q| (q.id, Reviewed::Rejected)).collect(),
        pairs: undone
            .iter()
            .map(|q| pair(q, shown_term(&q.proposed, shown), Verdict::Rejected))
            .collect(),
    })
}

/// The text `replacement` where it's `term` alone, as the punctuation
/// before the term, the term as it's written there (in its plural, if a fix
/// made it one), and the punctuation after. `None` if the text hasn't the
/// term, or has a letter or digit beside it: another word, or the rest of a
/// longer one ("statin-induced").
fn around_term<'a>(replacement: &'a str, term: &str) -> Option<(&'a str, &'a str, &'a str)> {
    let at = written_term(replacement, term)?;
    let (before, rest) = replacement.split_at_checked(at.start)?;
    let (written, after) = rest.split_at_checked(at.len())?;
    let alone = !before
        .chars()
        .chain(after.chars())
        .any(char::is_alphanumeric);
    alone.then_some((before, written, after))
}

/// What Review shows `proposed` writes: its term, in the plural if its text
/// has it so, where the text is the term alone, and else all of the text.
/// It's also what a word typed on its card replaces.
pub(super) fn text_shown(proposed: &Proposed) -> &str {
    around_term(&proposed.replacement, &proposed.term)
        .map_or(proposed.replacement.as_str(), |(_, written, _)| written)
}

/// Whether the text `proposed` writes is its term alone or the term's
/// plural, so that its term may be learned for its heard words. They're
/// compared as learned pairs are, so "GLP 1" is "GLP-1".
fn writes_its_term(proposed: &Proposed) -> bool {
    around_term(
        &match_key(&proposed.replacement),
        &match_key(&proposed.term),
    )
    .is_some()
}

/// The term the text `shown` on `proposed`'s words reads: its term where
/// `shown` is its replacement, else the word the user typed there.
fn shown_term<'a>(proposed: &'a Proposed, shown: &'a str) -> &'a str {
    if shown == proposed.replacement {
        &proposed.term
    } else {
        typed_word(&proposed.replacement, &proposed.term, shown)
    }
}

/// The word typed in `shown`, which [`edit`] made from `replacement` by
/// putting it in place of `term`, plural or not: what's left of `shown`
/// between the punctuation around the term, if `shown` starts and ends with
/// that and has more; else all of `shown`, as a typed word replaces all of a
/// replacement that isn't the term alone.
pub(super) fn typed_word<'a>(replacement: &str, term: &str, shown: &'a str) -> &'a str {
    around_term(replacement, term)
        .and_then(|(before, _, after)| shown.strip_prefix(before)?.strip_suffix(after))
        .filter(|middle| !middle.is_empty())
        .unwrap_or(shown)
}

/// Accepting `p`: its replacement in place of its words, and its term
/// learned for its heard words, if the replacement [`writes_its_term`].
fn accept(p: &Proposal) -> Correction {
    let learned =
        writes_its_term(&p.proposed).then(|| pair(p, &p.proposed.term, Verdict::Accepted));
    Correction {
        change: Some(change(p, p.proposed.replacement.clone())),
        reviews: vec![(p.id, Reviewed::Accepted)],
        pairs: learned.into_iter().collect(),
    }
}

/// Answering the card `card` with the candidate `chosen`: the chosen one
/// accepted ([`accept`]), and the card, if it's another, rejected with its
/// term rejected for its heard words.
fn choose(card: &Proposal, chosen: &Proposal) -> Correction {
    let mut correction = accept(chosen);
    if card.id != chosen.id {
        correction.reviews.push((card.id, Reviewed::Rejected));
        correction
            .pairs
            .push(pair(card, &card.proposed.term, Verdict::Rejected));
    }
    correction
}

/// Answering the card `card` with the word `typed`, trimmed, in place of the
/// text the card shows ([`text_shown`]): the term, with the punctuation
/// around it kept, or all of a text that isn't the term alone. The card is
/// accepted, and the typed word is learned for its heard words, unless it
/// replaces more than them ([`heard_whole`]). `None` for a blank word.
fn edit(
    card: &Proposal,
    typed: &str,
    chunks: &BTreeMap<ChunkKey, Placed<'_>>,
) -> Option<Correction> {
    let typed = typed.trim();
    if typed.is_empty() {
        return None;
    }
    let proposed = &card.proposed;
    let (text, learns) = match around_term(&proposed.replacement, &proposed.term) {
        Some((before, _, after)) => (format!("{before}{typed}{after}"), true),
        None => (typed.to_owned(), heard_whole(proposed, chunks)),
    };
    // The text the card offers, typed out, is the card accepted: what it
    // teaches is the term as it's listed or nothing, never the typed text.
    if text == proposed.replacement {
        return Some(accept(card));
    }
    Some(Correction {
        change: Some(change(card, text)),
        reviews: vec![(card.id, Reviewed::Accepted)],
        pairs: learns
            .then(|| pair(card, typed, Verdict::Accepted))
            .into_iter()
            .collect(),
    })
}

/// Whether `proposed`'s heard words are all the words its text replaces. The
/// lookup can match part of a word ("fallow" in "and/fallow"), and the text
/// then holds the rest of the word too.
fn heard_whole(proposed: &Proposed, chunks: &BTreeMap<ChunkKey, Placed<'_>>) -> bool {
    chunks
        .get(&proposed.chunk)
        .and_then(|placed| original(placed.line, proposed.words))
        .is_some_and(|words| match_key(&words) == match_key(&proposed.heard))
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
