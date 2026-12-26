//! What Review shows of a session, worked out from what the library holds.
//!
//! **One read, then words.** [`read`] takes everything the page needs
//! from the library in one go ([`Stored`]); [`view`] turns it into the
//! screen's values ([`View`]) and reads nothing itself, so each rule here
//! is tested on values.
//!
//! **The text is the newest revision.** A session with no final pass
//! shows its live text, read only. Otherwise each chunk with text is a
//! line, and its words are walked once: a change the revision shows is a
//! fix ([`Piece::Fix`]) where it reads other than the words it changes,
//! an open card's words are unresolved ([`Piece::Open`]), and the rest are
//! plain. The pieces are joined as given, so they read exactly as the
//! revision's text does.
//!
//! **A card is open while its words read as heard.** A card the user
//! hasn't answered is open until a change reading other than the heard
//! words overlaps its words (another fix accepted there, say). It's then
//! superseded: not a card, not counted, and listed so on Terms. Undo that
//! change and the card is open again. A card clean-up stored as
//! superseded (its run, or the V17 upgrade, found a fix on its words, or
//! its reading would read words twice beside a fix) stays superseded once
//! that fix is undone. Terms says why: a fix that changed its words and
//! has since been undone, or one beside it; the user can still accept it
//! there.
//!
//! **Whether a fix is in the text is what the revision shows.** A
//! proposal's outcome and review say what clean-up and the user did
//! first; [`in_text`] says whether the newest revision reads its way now.
//! The Terms tab's outcome comes from both ([`outcome`]).

use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

use nota_core::SessionTime;
use nota_store::learned::match_key;
use nota_store::{
    Annotation, Applied, ChunkKey, Decided, Dropped, FinalLine, Found, Happened, Job, JobKind,
    JobState, Learned, Origin, Outcome, Proposal, Refusal, Reviewed, SessionTerms, Store,
    StoreError, StoredUtterance, TimelineEvent, WordSpan,
};
use nota_tui::{
    BandItem, Candidate, Card, CorrectionId, Counts, Marker, NoteLine, Piece, ReviewBand,
    ReviewText, TermOutcome, TermRow, TextLine, TextSource,
};

use super::act::text_shown;
use crate::record::RATE;

/// What a read of the session gives, before it's put in words.
#[derive(Debug, Clone)]
pub(super) struct Stored {
    /// The newest revision's lines, or `None` while the session has no
    /// final text (and so no revisions).
    pub(super) lines: Option<Vec<FinalLine>>,
    /// The live text, shown while there's no final text.
    pub(super) heard: Vec<StoredUtterance>,
    /// Every proposal, in number order.
    pub(super) proposals: Vec<Proposal>,
    /// The user's learned pairs.
    pub(super) learned: Learned,
    /// The marks and notes, in session order.
    pub(super) annotations: Vec<Annotation>,
    /// The recording's timeline.
    pub(super) timeline: Vec<TimelineEvent>,
    /// The session's jobs.
    pub(super) jobs: Vec<Job>,
}

/// Reads what Review shows of `session` from `db`.
///
/// # Errors
///
/// The store's error if any part can't be read.
pub(super) fn read(db: &Store, session: nota_core::SessionId) -> Result<Stored, StoreError> {
    let lines = match db.revisions(session)?.last() {
        Some(&newest) => Some(db.revision(session, newest)?),
        None => None,
    };
    Ok(Stored {
        lines,
        heard: db.utterances(session)?,
        proposals: db.proposals(session)?,
        learned: db.learned()?,
        annotations: db.annotations(session)?,
        timeline: db.timeline(session)?,
        jobs: db.session_jobs(session)?,
    })
}

/// The aliases of each term the session's packs offer, in the pack's
/// order, by pack name and the term's [`match_key`]: what a card's best
/// match says it sounds like.
pub(super) type Aliases = BTreeMap<(String, String), Vec<String>>;

/// The aliases of each term in `terms` that has any, keeping the first
/// pack's where two packs of one name have the term.
pub(super) fn aliases(terms: &SessionTerms) -> Aliases {
    let mut aliases = Aliases::new();
    for offered in &terms.terms {
        if !offered.aliases.is_empty() {
            aliases
                .entry((offered.pack.name().to_owned(), match_key(&offered.term)))
                .or_insert_with(|| offered.aliases.clone());
        }
    }
    aliases
}

/// Everything Review shows of the session, in the screen's values.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct View {
    /// The text.
    pub(super) text: ReviewText,
    /// The open cards.
    pub(super) cards: Vec<Card>,
    /// The Terms tab's rows.
    pub(super) terms: Vec<TermRow>,
    /// Whether clean-up is still to finish.
    pub(super) running: bool,
    /// What's left, for the bottom border.
    pub(super) counts: Counts,
    /// The timeline band.
    pub(super) band: ReviewBand,
    /// The notes, in time order.
    pub(super) notes: Vec<NoteLine>,
}

/// A chunk of the newest revision and the index of its line in the text,
/// if it has one (a chunk with no text has none).
#[derive(Debug, Clone, Copy)]
pub(super) struct Placed<'a> {
    /// The chunk as the revision shows it.
    pub(super) line: &'a FinalLine,
    /// Its index in [`ReviewText::lines`].
    pub(super) index: Option<usize>,
}

/// The newest revision's chunks by key, each with its line's index.
pub(super) fn chunks(lines: &[FinalLine]) -> BTreeMap<ChunkKey, Placed<'_>> {
    let mut index = 0;
    lines
        .iter()
        .map(|line| {
            let shown = line.text.is_some().then(|| {
                index += 1;
                index - 1
            });
            (line.heard.key(), Placed { line, index: shown })
        })
        .collect()
}

/// What Review shows of `stored`: `aliases` for the cards' reasons (`None`
/// if the session's packs couldn't be read), and the band `length` from
/// Home's duration if it knows one.
pub(super) fn view(stored: &Stored, aliases: Option<&Aliases>, length: Option<Duration>) -> View {
    let lines = stored.lines.as_deref().unwrap_or_default();
    let chunks = chunks(lines);
    let open = open_cards(&stored.proposals, &chunks);
    let text = match &stored.lines {
        Some(lines) => ReviewText {
            source: TextSource::Final,
            lines: final_text(lines, &stored.proposals, &open, &stored.annotations),
        },
        None => ReviewText {
            source: TextSource::Live,
            lines: live_text(&stored.heard, &stored.annotations),
        },
    };
    let cards = cards(&open, stored, &chunks, aliases);
    let counts = Counts {
        fixed: text
            .lines
            .iter()
            .flat_map(|line| &line.pieces)
            .filter(|piece| matches!(piece, Piece::Fix { .. }))
            .count(),
        to_check: cards.len(),
    };
    let band = band(stored, &text, length);
    View {
        terms: terms(&stored.proposals, &chunks),
        running: clean_up_running(&stored.jobs),
        notes: notes(&stored.annotations),
        cards,
        counts,
        band,
        text,
    }
}

/// The open cards: proposals placed as cards that the user hasn't
/// answered, and whose words no fix in the newest revision covers.
fn open_cards<'a>(
    proposals: &'a [Proposal],
    chunks: &BTreeMap<ChunkKey, Placed<'_>>,
) -> Vec<&'a Proposal> {
    proposals
        .iter()
        .filter(|p| p.outcome == Outcome::Card && p.review.is_none())
        .filter(|p| !covered(p, chunks.get(&p.proposed.chunk).map(|placed| placed.line)))
        .collect()
}

/// Whether `change` on `line` reads other than its words as heard: a fix
/// shown in the text, rather than an undo putting them back.
pub(super) fn reads_otherwise(line: &FinalLine, change: &Applied) -> bool {
    original(line, change.words).as_deref() != Some(change.text.as_str())
}

/// Whether a fix shown on `line`, `proposal`'s chunk if the revision has
/// it, overlaps `proposal`'s words: a card there is then superseded.
fn covered(proposal: &Proposal, line: Option<&FinalLine>) -> bool {
    line.is_some_and(|line| {
        line.changes.iter().any(|change| {
            change.words.overlaps(proposal.proposed.words) && reads_otherwise(line, change)
        })
    })
}

/// When the word at `position` of `line`'s chunk was said: the chunk's
/// start plus the samples from the chunk's first to the word's first, at
/// the app's rate. A chunk with text never spans two epochs, so that
/// offset is sound. `None` if the chunk has no time or no such word.
pub(super) fn word_time(line: &FinalLine, position: u32) -> Option<SessionTime> {
    let start = line.at?.start;
    let word = line.heard.words.get(usize::try_from(position).ok()?)?;
    let offset = word
        .range
        .start()
        .checked_count_since(line.heard.range.start())?
        .duration_at(RATE)?;
    start.checked_add(offset)
}

/// `line`'s words from `words.first()` to `words.last()`, as heard, joined
/// by single spaces, leaving out any with no text as the revision's text
/// does. `None` if the chunk hasn't those words. Clean-up reads an undone
/// fix by the same words, so the two share it.
pub(super) use crate::cleanup::heard as original;

/// The change `line` shows on exactly `words`, if any.
pub(super) fn change_on(line: &FinalLine, words: WordSpan) -> Option<&Applied> {
    line.changes.iter().find(|change| change.words == words)
}

/// Whether the newest revision shows `proposal` in the text: a change on
/// exactly its words that reads other than the words as heard, and either
/// reads as its replacement or, once the user has accepted it, reads as
/// no other replacement among `proposals` on those words (so it's a word
/// they typed, not another term chosen there since). `line` is the
/// proposal's chunk, if the revision has it.
pub(super) fn in_text(
    proposal: &Proposal,
    line: Option<&FinalLine>,
    proposals: &[Proposal],
) -> bool {
    let Some(line) = line else {
        return false;
    };
    let words = proposal.proposed.words;
    let Some(change) = change_on(line, words).filter(|change| reads_otherwise(line, change)) else {
        return false;
    };
    if change.text == proposal.proposed.replacement {
        return true;
    }
    let another_reads_so = proposals.iter().any(|other| {
        other.id != proposal.id
            && other.proposed.chunk == proposal.proposed.chunk
            && other.proposed.words == words
            && other.proposed.replacement == change.text
    });
    proposal.review == Some(Reviewed::Accepted) && !another_reads_so
}

/// What the user typed for `proposal`, as the change on its words reads:
/// only for one [`in_text`] whose change doesn't read as its replacement.
fn typed<'a>(
    proposal: &Proposal,
    line: Option<&'a FinalLine>,
    proposals: &[Proposal],
) -> Option<&'a str> {
    let line = line?;
    let change = change_on(line, proposal.proposed.words)?;
    (in_text(proposal, Some(line), proposals) && change.text != proposal.proposed.replacement)
        .then_some(change.text.as_str())
}

/// The final text's lines: one per chunk with text, in the revision's
/// order.
fn final_text(
    lines: &[FinalLine],
    proposals: &[Proposal],
    open: &[&Proposal],
    annotations: &[Annotation],
) -> Vec<TextLine> {
    lines
        .iter()
        .filter(|line| line.text.is_some())
        .map(|line| {
            let at = line.at.map(|timed| timed.start);
            let end = line.at.map(|timed| timed.end);
            TextLine {
                at,
                end,
                marker: marker(annotations, at, end),
                pieces: pieces(line, proposals, open),
            }
        })
        .collect()
}

/// The live text's lines: one per utterance, plain.
fn live_text(heard: &[StoredUtterance], annotations: &[Annotation]) -> Vec<TextLine> {
    heard
        .iter()
        .map(|stored| {
            let utterance = &stored.heard.utterance;
            let (at, end) = (Some(utterance.start()), Some(utterance.end()));
            let text = utterance.text();
            TextLine {
                at,
                end,
                marker: marker(annotations, at, end),
                pieces: if text.is_empty() {
                    Vec::new()
                } else {
                    vec![Piece::Plain(text.to_owned())]
                },
            }
        })
        .collect()
}

/// The marker beside a line from `at` to `end`: a mark if one falls in
/// that time, else a note if one does. None for a line with no time.
fn marker(
    annotations: &[Annotation],
    at: Option<SessionTime>,
    end: Option<SessionTime>,
) -> Option<Marker> {
    let (at, end) = (at?, end?);
    let within = |a: &&Annotation| (at..end).contains(&a.at());
    let mut inside = annotations.iter().filter(within);
    let mut marks = inside.clone().filter(|a| matches!(a, Annotation::Mark(_)));
    if marks.next().is_some() {
        Some(Marker::Mark)
    } else {
        inside.next().map(|_| Marker::Note)
    }
}

/// What a run of a line's words shows.
enum Run<'a> {
    /// Text in their place with nothing to show about it: a change no
    /// proposal names, or one that leaves nothing.
    Text(&'a str),
    /// A fix or an unresolved word.
    Piece(Piece),
}

/// A word or a piece of a line, before plain words are merged.
enum Token<'a> {
    /// A word with nothing to show about it.
    Word(&'a str),
    /// A fix or an unresolved word.
    Piece(Piece),
}

/// `line`'s text as pieces: each change the revision shows that reads
/// other than the words as heard, a fix; each of `open`'s cards on its
/// chunk that no such change overlaps, unresolved; and the rest plain,
/// with the spaces between pieces in the plain ones. A chunk with text but
/// no words is one plain piece.
pub(super) fn pieces(line: &FinalLine, proposals: &[Proposal], open: &[&Proposal]) -> Vec<Piece> {
    let Some(text) = &line.text else {
        return Vec::new();
    };
    if line.heard.words.is_empty() {
        return if text.is_empty() {
            Vec::new()
        } else {
            vec![Piece::Plain(text.clone())]
        };
    }
    let mut runs = runs(line, proposals, open);
    runs.sort_by_key(|(words, _)| *words);
    merge(tokens(line, runs))
}

/// The runs of `line`'s words that aren't plain: its changes that read
/// other than the words as heard, then the open cards on its chunk that
/// none of those overlaps, none overlapping. A change that reads as the
/// heard words (an undo) is left out: those words are drawn as they are,
/// and a card on them the user hasn't answered is open again, unless
/// clean-up stored it as superseded.
fn runs<'a>(
    line: &'a FinalLine,
    proposals: &[Proposal],
    open: &[&Proposal],
) -> Vec<(WordSpan, Run<'a>)> {
    let key = line.heard.key();
    let mut runs: Vec<(WordSpan, Run<'a>)> = line
        .changes
        .iter()
        .filter(|change| reads_otherwise(line, change))
        .map(|change| (change.words, change_run(key, change, proposals)))
        .collect();
    let mut cards: Vec<&&Proposal> = open.iter().filter(|p| p.proposed.chunk == key).collect();
    cards.sort_by_key(|p| (p.proposed.words, p.id));
    for card in cards {
        let words = card.proposed.words;
        if runs.iter().any(|(taken, _)| taken.overlaps(words)) {
            continue;
        }
        if let Some(heard) = original(line, words) {
            let id = CorrectionId::new(card.id.get());
            runs.push((words, Run::Piece(Piece::Open { text: heard, id })));
        }
    }
    runs
}

/// What `change` on chunk `key`, which reads other than its words as
/// heard, shows: a fix if a proposal names it, else its text plain.
fn change_run<'a>(key: ChunkKey, change: &'a Applied, proposals: &[Proposal]) -> Run<'a> {
    match fix_id(proposals, key, change) {
        Some(id) if !change.text.is_empty() => Run::Piece(Piece::Fix {
            text: change.text.clone(),
            id,
        }),
        _ => Run::Text(&change.text),
    }
}

/// The correction a fix names: among the proposals on `change`'s words of
/// chunk `key`, the first whose replacement reads as the change does,
/// else the first. `None` if no proposal is on those words.
pub(super) fn fix_id(
    proposals: &[Proposal],
    key: ChunkKey,
    change: &Applied,
) -> Option<CorrectionId> {
    let mut on = proposals
        .iter()
        .filter(|p| p.proposed.chunk == key && p.proposed.words == change.words);
    let first = on.clone().min_by_key(|p| p.id)?;
    let chosen = on
        .find(|p| p.proposed.replacement == change.text)
        .unwrap_or(first);
    Some(CorrectionId::new(chosen.id.get()))
}

/// `line`'s words with `runs` (sorted, not overlapping) in place, as
/// tokens, leaving out anything with no text.
fn tokens<'a>(line: &'a FinalLine, runs: Vec<(WordSpan, Run<'a>)>) -> Vec<Token<'a>> {
    let words = &line.heard.words;
    let mut tokens = Vec::with_capacity(words.len());
    let mut runs = runs.into_iter().peekable();
    let mut next = 0_usize;
    while next < words.len() {
        let starts_here = runs
            .peek()
            .is_some_and(|(span, _)| usize::try_from(span.first()).ok() == Some(next));
        let Some((span, run)) = runs.next_if(|_| starts_here) else {
            tokens.push(Token::Word(&words[next].text));
            next += 1;
            continue;
        };
        let last = usize::try_from(span.last()).unwrap_or(usize::MAX);
        match run {
            Run::Text(text) => tokens.push(Token::Word(text)),
            Run::Piece(piece) => tokens.push(Token::Piece(piece)),
        }
        next = last.saturating_add(1);
    }
    tokens.retain(|token| !matches!(token, Token::Word("")));
    tokens
}

/// `tokens` as pieces: words run together into plain pieces, a single
/// space between each token and the next.
fn merge(tokens: Vec<Token<'_>>) -> Vec<Piece> {
    let mut pieces = Vec::new();
    let mut plain = String::new();
    for (n, token) in tokens.into_iter().enumerate() {
        if n > 0 {
            plain.push(' ');
        }
        match token {
            Token::Word(word) => plain.push_str(word),
            Token::Piece(piece) => {
                if !plain.is_empty() {
                    pieces.push(Piece::Plain(std::mem::take(&mut plain)));
                }
                pieces.push(piece);
            }
        }
    }
    if !plain.is_empty() {
        pieces.push(Piece::Plain(plain));
    }
    pieces
}

/// The proposals a card offers, best match first: the card, then each
/// other proposal in its chunk offered at the same words, once per term,
/// leaving out terms the user's learned pairs reject for its words.
pub(super) fn candidates<'a>(
    card: &'a Proposal,
    proposals: &'a [Proposal],
    learned: &Learned,
) -> Vec<&'a Proposal> {
    let mut terms = BTreeSet::from([match_key(&card.proposed.term)]);
    let mut offered = vec![card];
    for other in proposals {
        let same_words = other.proposed.chunk == card.proposed.chunk
            && other.proposed.offered == card.proposed.offered;
        if other.id != card.id
            && same_words
            && learned.allows(&other.proposed.heard, &other.proposed.term)
            && terms.insert(match_key(&other.proposed.term))
        {
            offered.push(other);
        }
    }
    offered
}

/// The open cards as the screen shows them, in order of when their words
/// were said, then number.
fn cards(
    open: &[&Proposal],
    stored: &Stored,
    chunks: &BTreeMap<ChunkKey, Placed<'_>>,
    aliases: Option<&Aliases>,
) -> Vec<Card> {
    let mut cards: Vec<Card> = open
        .iter()
        .map(|card| {
            let candidates = candidates(card, &stored.proposals, &stored.learned)
                .into_iter()
                .enumerate()
                .map(|(n, p)| Candidate {
                    id: CorrectionId::new(p.id.get()),
                    term: text_shown(&p.proposed).to_owned(),
                    why: (n == 0).then(|| best_why(p, aliases)),
                })
                .collect();
            Card {
                id: CorrectionId::new(card.id.get()),
                heard: card.proposed.heard.clone(),
                at: time_of(card, chunks),
                candidates,
            }
        })
        .collect();
    cards.sort_by_key(|card| (card.at.is_none(), card.at, card.id));
    cards
}

/// When `proposal`'s words were said: the first word the lookup offered
/// it at.
pub(super) fn time_of(
    proposal: &Proposal,
    chunks: &BTreeMap<ChunkKey, Placed<'_>>,
) -> Option<SessionTime> {
    let placed = chunks.get(&proposal.proposed.chunk)?;
    word_time(placed.line, proposal.proposed.offered.first())
}

/// Why a card's best match matched, in words.
pub(super) fn best_why(proposal: &Proposal, aliases: Option<&Aliases>) -> String {
    let Origin::Pack { name, .. } = &proposal.proposed.origin else {
        return "you chose it before".to_owned();
    };
    if proposal.proposed.found == Found::Hotword {
        return format!("heard again with the terms boosted · {name}");
    }
    let key = (name.clone(), match_key(&proposal.proposed.term));
    let offered = aliases.and_then(|aliases| aliases.get(&key));
    match offered.and_then(|offered| alias_heard(offered, &proposal.proposed.heard)) {
        Some(alias) => format!("sounds like “{alias}” · {name}"),
        None => format!("from {name}"),
    }
}

/// Which of a term's `aliases` the words `heard` matched: the one with the
/// same [`match_key`], else the first, since the lookup matched one.
fn alias_heard<'a>(aliases: &'a [String], heard: &str) -> Option<&'a str> {
    let key = match_key(heard);
    aliases
        .iter()
        .find(|alias| match_key(alias) == key)
        .or_else(|| aliases.first())
        .map(String::as_str)
}

/// The Terms tab's rows: every proposal, in order of when its words were
/// said (those with no time last), then number. A card still to check
/// whose words a fix covers is superseded, as it isn't open.
fn terms(proposals: &[Proposal], chunks: &BTreeMap<ChunkKey, Placed<'_>>) -> Vec<TermRow> {
    let mut rows: Vec<TermRow> = proposals
        .iter()
        .map(|p| {
            let placed = chunks.get(&p.proposed.chunk);
            let line = placed.map(|placed| placed.line);
            let outcome = match outcome(p, in_text(p, line, proposals)) {
                TermOutcome::ToCheck if covered(p, line) => TermOutcome::Superseded,
                outcome => outcome,
            };
            TermRow {
                id: CorrectionId::new(p.id.get()),
                at: time_of(p, chunks),
                heard: p.proposed.heard.clone(),
                term: typed(p, line, proposals)
                    .unwrap_or_else(|| text_shown(&p.proposed))
                    .to_owned(),
                outcome,
                why: why(p, outcome, line, proposals),
                line: placed.and_then(|placed| placed.index),
            }
        })
        .collect();
    rows.sort_by_key(|row| (row.at.is_none(), row.at, row.id));
    rows
}

/// Where `proposal` stands on the Terms tab, given whether the newest
/// revision shows it `in_text`.
pub(super) const fn outcome(proposal: &Proposal, in_text: bool) -> TermOutcome {
    let rejected = matches!(proposal.review, Some(Reviewed::Rejected));
    let accepted = matches!(proposal.review, Some(Reviewed::Accepted));
    match proposal.outcome {
        Outcome::Card if proposal.review.is_none() => TermOutcome::ToCheck,
        Outcome::Card if in_text => TermOutcome::Accepted,
        // Accepted and then undone, or edited to another word: either way
        // the user acted, and not by keeping what was heard.
        Outcome::Card if accepted => TermOutcome::Undone,
        Outcome::Card => TermOutcome::KeptAsHeard,
        Outcome::Applied(Some(_)) if in_text => TermOutcome::Fixed,
        Outcome::Applied(Some(_)) => TermOutcome::Undone,
        Outcome::Applied(None) | Outcome::ToRank => TermOutcome::Placing,
        Outcome::Rejected | Outcome::OverCap | Outcome::Superseded | Outcome::Dropped(_)
            if in_text =>
        {
            TermOutcome::Accepted
        }
        // Accepted from Terms, then undone: the review stays accepted,
        // and the decider's outcome would read as if nobody had acted.
        Outcome::Rejected | Outcome::OverCap | Outcome::Superseded | Outcome::Dropped(_)
            if accepted =>
        {
            TermOutcome::Undone
        }
        Outcome::Rejected | Outcome::OverCap | Outcome::Superseded | Outcome::Dropped(_)
            if rejected =>
        {
            TermOutcome::KeptAsHeard
        }
        // Logged as rejected: the run's end didn't write it.
        Outcome::Rejected | Outcome::Dropped(_) => TermOutcome::Rejected,
        Outcome::OverCap => TermOutcome::OverCap,
        Outcome::Superseded => TermOutcome::Superseded,
    }
}

/// Why `proposal` stands at `outcome`, in plain words: what the user did,
/// where they did something, else what was decided. `line` is its chunk
/// in the newest revision, if the revision has it, and `proposals` are
/// the session's.
pub(super) fn why(
    proposal: &Proposal,
    outcome: TermOutcome,
    line: Option<&FinalLine>,
    proposals: &[Proposal],
) -> String {
    match outcome {
        TermOutcome::Undone => return "you undid it, or chose another term".to_owned(),
        TermOutcome::Accepted => return "you chose it".to_owned(),
        TermOutcome::KeptAsHeard => return "you kept what was heard".to_owned(),
        TermOutcome::Superseded => {
            return superseded_why(proposal, line, proposals).to_owned();
        }
        _ => {}
    }
    if let Outcome::Dropped(dropped) = proposal.outcome {
        return dropped_why(dropped).to_owned();
    }
    match &proposal.decided {
        Decided::Applied { .. } => "the decider said yes, and the checks agreed".to_owned(),
        Decided::Unchanged { .. } => "the text already reads that way".to_owned(),
        Decided::Covered { .. } => "those words were already changed or reviewed".to_owned(),
        Decided::Refused { rule, .. } => refused_why(*rule, proposal, outcome, proposals),
        Decided::No { .. } => "the decider said no".to_owned(),
        Decided::NoAnswer(reason) => format!("no answer: {reason}"),
        Decided::GaveUp(reason) => format!("clean-up gave up: {reason}"),
        Decided::Skipped { .. } => "not asked: it doesn't sound close enough".to_owned(),
    }
}

/// Why a fix the decider and the checks let through was dropped, not
/// written: the outcome says more than the decision.
const fn dropped_why(dropped: Dropped) -> &'static str {
    match dropped {
        Dropped::Overruled => "you answered these words on Review first, so your word was kept",
        Dropped::ReadsTwice => "with your changes it would read words twice",
    }
}

/// Why `proposal` is superseded. Clean-up stores a card as superseded for
/// one of two reasons: a fix it applied overlaps the card's words, or the
/// card would read words twice beside one. A stored card stays so when
/// that fix is undone, so a fix the text shows on `line` over its words
/// says a fix changed them; failing that, an applied fix among
/// `proposals` over its words says that fix was undone; failing both, the
/// fix was beside it.
fn superseded_why(
    proposal: &Proposal,
    line: Option<&FinalLine>,
    proposals: &[Proposal],
) -> &'static str {
    if covered(proposal, line) {
        "a later fix changed these words"
    } else if fixed_once(proposal, proposals) {
        "a fix changed these words; it has since been undone"
    } else {
        "a later fix beside it made it read words twice"
    }
}

/// Whether a proposal clean-up applied among `proposals`, in the text now
/// or not, overlaps `proposal`'s words in its chunk: what clean-up checks
/// when it supersedes a card, or leaves out a refused yes, for a fix on its
/// words, but for a fix it dropped.
fn fixed_once(proposal: &Proposal, proposals: &[Proposal]) -> bool {
    proposals.iter().any(|fix| {
        matches!(fix.outcome, Outcome::Applied(_))
            && fix.proposed.chunk == proposal.proposed.chunk
            && fix.proposed.words.overlaps(proposal.proposed.words)
    })
}

/// Whether one of `proposals` that is or was a card overlaps `proposal`'s
/// words in its chunk: clean-up shows one card for one place.
fn asked_already(proposal: &Proposal, proposals: &[Proposal]) -> bool {
    proposals.iter().any(|card| {
        matches!(card.outcome, Outcome::Card | Outcome::Superseded)
            && card.proposed.chunk == proposal.proposed.chunk
            && card.proposed.words.overlaps(proposal.proposed.words)
    })
}

/// Why `proposal`, a yes the gate refused by `rule`, stands at `outcome`.
/// Over the cap, it's what kept it off the cards: the rule itself, a fix or
/// another card of `proposals` on its words, or the cap. Otherwise it's the
/// rule.
fn refused_why(
    rule: Refusal,
    proposal: &Proposal,
    outcome: TermOutcome,
    proposals: &[Proposal],
) -> String {
    let rule_says_more = matches!(
        rule,
        Refusal::ReadsTwice | Refusal::AlreadyChanged | Refusal::TermHeard
    );
    if outcome == TermOutcome::OverCap && !rule_says_more {
        return if fixed_once(proposal, proposals) {
            "another fix took these words"
        } else if asked_already(proposal, proposals) {
            "another card asks about these words"
        } else {
            "past the card cap"
        }
        .to_owned();
    }
    format!("the decider said yes, but {}", refusal_words(rule))
}

/// The gate's `rule`, in words.
pub(super) const fn refusal_words(rule: Refusal) -> &'static str {
    match rule {
        Refusal::EmptySpan => "the words have no letters or digits",
        Refusal::SpanNotFound => "those words aren't in the text",
        Refusal::TooLong => "the words are too long to compare",
        Refusal::Dissimilar => "it doesn't sound close enough",
        Refusal::NotOffered => "its reading doesn't hold the term",
        Refusal::WindowElsewhere => "its reading changes other words",
        Refusal::AlreadyChanged => "those words were already changed",
        Refusal::ReadsTwice => "it would read words twice",
        Refusal::TermHeard => "the term is already there",
        Refusal::KnownWords => "the words heard are all known words",
        Refusal::UnsureYes => "it wasn't sure enough",
    }
}

/// Whether the session's clean-up job is running now (or trying again):
/// a run has read the session's proposals and will write its fixes at its
/// end, so a choice made meanwhile could be written over. A job waiting
/// (for a decider to be set up, say) hasn't read anything yet, and may
/// wait for ever, so it doesn't count.
pub(super) fn clean_up_running(jobs: &[Job]) -> bool {
    jobs.iter()
        .any(|job| job.kind == JobKind::CleanUp && runs_now(&job.state))
}

/// Whether a job in `state` is running now, or trying again.
pub(super) const fn runs_now(state: &JobState) -> bool {
    matches!(state, JobState::Running | JobState::Retrying(_))
}

/// The band: as long as Home says the session is, else as far as its
/// text reaches, with its marks, notes, gaps and changes.
fn band(stored: &Stored, text: &ReviewText, length: Option<Duration>) -> ReviewBand {
    let reached = text.lines.iter().filter_map(|line| line.end).max();
    let length = length
        .and_then(SessionTime::from_elapsed)
        .or(reached)
        .unwrap_or_default();
    let marks = stored.annotations.iter().map(|a| match a {
        Annotation::Mark(mark) => BandItem::Mark(mark.at),
        Annotation::Note(note) => BandItem::Note(note.at()),
    });
    let changes = stored
        .timeline
        .iter()
        .filter_map(|event| match &event.happened {
            Happened::Gap { until } => Some(BandItem::Gap(event.at, *until)),
            Happened::Device(_) | Happened::Raised(_) => Some(BandItem::Change(event.at)),
            Happened::Cleared(_) | Happened::Engine(_) => None,
        });
    ReviewBand {
        length,
        items: marks.chain(changes).collect(),
    }
}

/// The notes, in time order, as the wide layout lists them.
fn notes(annotations: &[Annotation]) -> Vec<NoteLine> {
    annotations
        .iter()
        .filter_map(|a| match a {
            Annotation::Note(note) => Some(NoteLine {
                at: note.at(),
                text: note.text().to_owned(),
            }),
            Annotation::Mark(_) => None,
        })
        .collect()
}
