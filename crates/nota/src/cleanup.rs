//! Term clean-up: the job after the final pass that fixes misheard
//! specialist terms in its text, as tracked changes.
//!
//! For each chunk of the final text (revision 0), in session order:
//! **propose**, **decide** (the decider answers yes or no on each
//! candidate), **gate** (C2 checks every yes), and store every candidate
//! as a proposal with its outcome ([`chunk`]). A chunk's proposals are
//! committed together. Each chunk is gated between the chunks before and
//! after it, with the changes in place in them so far, this run's included
//! ([`chunk`]). The text the gate reads is the newest revision's, Review's
//! changes included, with the fixes not yet written to one (#360);
//! Review's word wins over such a fix, which a run's end then drops
//! ([`settle`], #367).
//! At the end, the yeses the gate refused are ranked as "to
//! check" cards up to the cap, leaving out those on words an applied fix
//! changed, whose reading would read words twice in that text, or whose
//! term was heard already. A card shown before that the user hasn't
//! reviewed is superseded for the first two reasons, freeing its place. The
//! applied fixes become one new revision, together with the cards in one
//! transaction ([`cards`]).
//!
//! **Two sources of candidates.** C4's lookup offers terms from the
//! session's packs and the learned pairs. Then the hotword diff compares
//! the chunk with what the hotword pass heard in it
//! ([`crate::hotword_pass`]), and offers each difference that brings in a
//! pack term, with the boosted words as the replacement; one the lookup
//! already offered (the same words and term) isn't offered twice. The job
//! waits while the session's hotword pass is still to run, and goes on
//! without its candidates if that failed or the session has none (it
//! stopped before nota had the pass).
//!
//! **A hotword pass whose engine keeps failing** doesn't hold clean-up up
//! for good: once the pass has ended with its engine down
//! [`HOTWORD_DOWN_RUNS`] times in a row (counted by the store, in any
//! nota: [`nota_store::Job::engine_downs`]), clean-up goes on with the
//! lookup alone, and the Processing screen says the hotword candidates
//! are missing. So does a pass waiting for an engine this nota hasn't
//! got ([`Wait::Engine`]): nothing would run it. The pass keeps being
//! tried; if it then finishes, the
//! store sends clean-up back to run again ([`nota_store::Store::end_job`]),
//! and that run adds the pass's candidates. A lookup candidate isn't
//! proposed twice (it has its proposal), and neither is a difference the
//! lookup offers too (it's checked against the lookup's offers first).
//!
//! **No fix without the model's yes**: only a yes reaches the gate, and
//! only the gate places a fix, whichever source offered it.
//!
//! **No fix on words that are all known** (#396): a small model says yes to
//! words that were heard right, so the gate refuses a yes on words the
//! language's list all knows, and it's ranked as a card like any other
//! refused yes. A candidate found by an alias, a pack's or a learned pair's,
//! is exempt ([`heard_as`]): its words are a listed mishearing.
//!
//! **No fix on an unsure yes** (#412): the gate refuses a yes the decider
//! gave a probability below [`YES_MIN`], and it's ranked as a card the same
//! way. A yes with no probability isn't held to the bar, and neither is a
//! candidate found by an alias.
//!
//! **C3, the similarity pre-check** (on unless the settings turn it off;
//! test 3 adopted it, #168): a candidate C1 scores
//! below the gate's minimum is rejected and logged without being asked
//! about, unless a low log-probability marks its span (its words among
//! the recording's lowest [`LOW_LOG_PROB_PERCENT`]), since a yes on it
//! can still make a card. A chunk whose every new candidate is skipped is
//! no question at all. The gate still checks each yes against every
//! candidate the lookup offered, so skipping changes no other decision;
//! what it does change is the cards: a skipped yes is no card, which
//! leaves room under the cap for another (the code checks spec, C3). A
//! session's words with no log-probability mark nothing, so there it's a
//! plain pre-check. A skipped candidate is a proposal like any other, so
//! a later run doesn't ask it either, with the pre-check on or off.
//!
//! **Safe to run again.** A candidate the session has a proposal for
//! already (the same chunk, offered words, heard span and term) isn't
//! proposed again, and neither is one whose words a review or an applied
//! fix holds. So a run stopped by a recording, or killed, carries on from
//! the chunks it committed and ends as it would have, and a run after a
//! pack update only adds what's new.
//!
//! **The decider.** With none set up, the job waits for one; one that
//! can't be started, or keeps failing, ends the run as an engine failure
//! (it's tried again later, the reason shown); a question it gives no
//! readable answer to logs its candidates as rejected. Told to stop
//! between questions, the job returns at once, which drops the decider
//! and the server it keeps loaded.
//!
//! **A chunk the decider always fails on.** After a question finds the
//! decider down, clean-up asks it a fixed question of its own; if that is
//! answered, the failure is the chunk's. Such a chunk is asked after the
//! rest on later runs, and at its [`suspects::GIVE_UP`]th such failure its
//! candidates are logged as given up on and the run carries on
//! ([`suspects`]). So one bad chunk doesn't keep a session from its
//! revision and cards, and a decider that is down gives up on nothing.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::time::Duration;

use nota_checks::{
    Bar, Candidate as Found, English, HeardWords, HotwordCandidate, HotwordList, KEEP, KEEP_RARE,
    LOW_LOG_PROB_PERCENT, Language, Lookup, LowLogProb, MAX_CANDIDATES, Matched, PreCheck,
    RARE_ZIPF, SIMILARITY_MIN, Signal, Skipped, Term, YES_MIN, heard_words, hotword_candidates,
    precheck,
};
use nota_core::decide::{Candidate, DecideError, Decider, Question, QuestionError};
use nota_core::messages::{Hotword, MAX_HOTWORDS};
use nota_core::{LogProb, SampleIndex, SampleRate, SessionId, TrackId};
use nota_store::{
    ChunkKey, DecidedBy, FinalLine, Job, JobEnd, JobKind, JobState, NewProposal, Origin, Outcome,
    Pack, Proposal, SessionTerms, StoreError, Wait, WordSpan, Writer,
};

use crate::choice::SessionChoice;
use crate::hotword_pass::job_state;
use crate::jobs::{Asks, Running};

pub(crate) mod cards;
pub(crate) mod chunk;
#[cfg(test)]
pub(crate) mod fake;
pub(crate) mod loading;
mod repeats;
pub(crate) mod settle;
pub(crate) mod sources;
pub(crate) mod suspects;

use chunk::{Answers, Applied, Before, Chunk, Context, Offer};
use loading::{Announced, Loading};
use suspects::{Failed, Suspects, probe};

#[cfg(test)]
mod tests;

/// The decider a run would use, as the settings leave it now.
#[cfg_attr(
    all(not(unix), not(test)),
    expect(
        dead_code,
        reason = "only unix reads a decider's settings, so elsewhere none is set up"
    )
)]
pub(crate) enum Setup {
    /// None is set up: the job waits for one.
    NotSetUp,
    /// One is set up but can't be used, for the reason given.
    Unavailable(String),
    /// One to ask, and what to record as having answered.
    Ready(Box<dyn Decider + Send>, DecidedBy),
}

/// Whether a run puts its candidates through C3, the similarity
/// pre-check, before asking about them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum Precheck {
    /// Every new candidate is asked about: what `[clean_up]
    /// similarity_precheck = false` and the bench's `--precheck off` ask
    /// for.
    Off,
    /// A candidate C1 scores below the gate's minimum, with nothing else
    /// marking its span, isn't: clean-up's default, and the bench's.
    #[default]
    On,
}

/// Where a run finds its decider and the installed packs.
pub(crate) trait Sources: Send {
    /// The decider a session's `chosen` choice names, as the settings
    /// leave it now.
    fn decider(&self, chosen: &SessionChoice) -> Setup;

    /// What `session` was set up with, if it kept a choice: none for a
    /// session from before Setup chose, which uses no packs and the local
    /// decider.
    ///
    /// # Errors
    ///
    /// The reason, for the user, if the kept choice can't be read.
    fn chosen(&self, session: SessionId) -> Result<Option<SessionChoice>, String>;

    /// Whether the settings turn the similarity pre-check on now.
    fn precheck(&self) -> Precheck;

    /// The packs installed on this machine.
    ///
    /// # Errors
    ///
    /// The reason, for the user, if they can't be read.
    fn packs(&self) -> Result<Vec<Pack>, String>;
}

/// How many runs in a row of a session's hotword pass end with its engine
/// down before clean-up goes on without it. Such a run is one whose engine
/// stalled (the pass gives up after 10 minutes with nothing confirmed) or
/// whose supervisor couldn't start; an engine that can't start, or dies
/// on its first audio, fails the pass at once instead. So three is about
/// half an hour of stalls, with the runner's spacing between: long enough
/// to ride out an engine briefly stuck, and the candidates still come
/// later if the pass gets through.
pub(crate) const HOTWORD_DOWN_RUNS: u32 = 3;

/// Runs term clean-up jobs.
pub(crate) struct CleanUp {
    /// Where the decider and packs come from.
    sources: Box<dyn Sources>,
    /// The final pass's sample rate, which times the recording for the
    /// card cap.
    rate: SampleRate,
    /// The English rules, built at the first run: unpacking the word list
    /// takes a while, and most nota sessions never need it.
    english: Option<Arc<English>>,
    /// The chunks whose question found the decider down, across runs.
    suspects: Suspects,
    /// Where a run notes its local decider loading, for Processing.
    loading: Loading,
}

impl CleanUp {
    /// Clean-up taking its decider and packs from `sources`, over text at
    /// `rate`, noting in `loading` while a run's local decider loads.
    pub(crate) fn new(sources: Box<dyn Sources>, rate: SampleRate, loading: Loading) -> Self {
        Self {
            sources,
            rate,
            english: None,
            suspects: Suspects::default(),
            loading,
        }
    }

    /// What a clean-up job of `session` waits for now, if anything: its
    /// session's final pass, its hotword pass (unless its engine has kept
    /// failing), then a decider.
    pub(crate) fn lacks(&self, db: &Writer, session: SessionId) -> Option<Wait> {
        match job_state(db, session, JobKind::FinalPass) {
            Ok(Some(JobState::Done) | None) => {}
            // A failed final pass, or one that can't be read, is reported
            // by the run, without waiting for a decider first.
            Ok(Some(JobState::Failed(_))) | Err(_) => return None,
            Ok(Some(_)) => return Some(Wait::FinalText),
        }
        // A hotword pass that can't be read is reported by the run too;
        // none at all (an older session) leaves nothing to wait for.
        // The same test as the run's, so the runner never starts a run
        // that only waits again.
        if let Ok(Some(job)) = hotword_job(db, session)
            && !settled(&job.state)
            && !past_hotwords(&job)
        {
            return Some(Wait::HotwordText);
        }
        // A choice that can't be read is reported by the run.
        let chosen = self.session_choice(session).ok()?;
        matches!(self.sources.decider(&chosen), Setup::NotSetUp).then_some(Wait::Decider)
    }

    /// The decider `session` chose, the local one if it kept no choice,
    /// with the endpoint's address it kept; `None` if its choice can't be
    /// read. The job runner keeps its retries' spacing per decider by it.
    pub(crate) fn decider(&self, session: SessionId) -> Option<Asks> {
        let choice = self.session_choice(session).ok()?;
        Some(Asks::new(choice.decider, choice.endpoint))
    }

    /// What `session` chose: no packs and the local decider if it kept
    /// no choice.
    ///
    /// # Errors
    ///
    /// The reason, if its choice can't be read.
    fn session_choice(&self, session: SessionId) -> Result<SessionChoice, String> {
        Ok(self.sources.chosen(session)?.unwrap_or_default())
    }

    /// Records in the library the packs `session` chose, found among
    /// `installed`, if it kept a choice and they aren't recorded yet. The
    /// recorder doesn't record them while it records, so this is the first
    /// moment the session's row is sure to be there.
    ///
    /// # Errors
    ///
    /// How the job asking ends: failed if the choice can't be read or names
    /// a pack that isn't installed, and as [`stored`] says on a store error.
    fn record_packs(
        &self,
        db: &Writer,
        session: SessionId,
        installed: &[Pack],
    ) -> Result<(), JobEnd> {
        let Some(choice) = self.sources.chosen(session).map_err(JobEnd::Failed)? else {
            return Ok(());
        };
        let packs = choice
            .packs
            .iter()
            .map(|chosen| {
                let pack = installed.iter().find(|pack| chosen.is(pack));
                pack.map(Pack::pack_ref).ok_or_else(|| {
                    JobEnd::Failed(format!(
                        "the session's pack {} {} isn't installed",
                        chosen.name, chosen.version
                    ))
                })
            })
            .collect::<Result<Vec<_>, _>>()?;
        match db.with(|db| db.record_session_packs(session, &packs)) {
            // An earlier run recorded them: a session's packs never change.
            Ok(()) | Err(StoreError::PacksRecorded(_)) => Ok(()),
            Err(e) => Err(stored(&e)),
        }
    }

    /// The session's hotwords: the terms of its packs, in the session's
    /// order, each once, as the hotword pass boosts them and clean-up
    /// compares its text by them, with the terms that can't be hotwords
    /// ([`hotwords`]).
    ///
    /// # Errors
    ///
    /// How the job asking ends if they can't be read: failed if the packs
    /// can't be, and as [`stored`] says on a store error.
    pub(crate) fn hotwords(&self, db: &Writer, session: SessionId) -> Result<Hotwords, JobEnd> {
        let packs = self.sources.packs().map_err(JobEnd::Failed)?;
        self.record_packs(db, session, &packs)?;
        let terms = db
            .with(|db| db.session_terms(session, &packs))
            .map_err(|e| stored(&e))?;
        Ok(hotwords(&terms))
    }

    /// Runs clean-up over `session` until it's done or `running` says to
    /// stop.
    pub(crate) fn run(&mut self, db: &Writer, session: SessionId, running: &Running<'_>) -> JobEnd {
        match job_state(db, session, JobKind::FinalPass) {
            Ok(Some(JobState::Done) | None) => {}
            Ok(Some(JobState::Failed(why))) => {
                return JobEnd::Failed(format!("there's no final transcript to fix: {why}"));
            }
            Ok(Some(_)) => return JobEnd::Waiting(Some(Wait::FinalText)),
            Err(e) => return stored(&e),
        }
        // Only a finished hotword pass's text is compared: a failed one's
        // may stop partway, a session from before the pass has none, and
        // one whose engine keeps failing, or that has none, isn't waited
        // for.
        let boosted = match hotword_job(db, session) {
            Ok(Some(job)) if job.state == JobState::Done => true,
            Ok(None) => false,
            Ok(Some(job)) if settled(&job.state) || past_hotwords(&job) => false,
            Ok(Some(_)) => return JobEnd::Waiting(Some(Wait::HotwordText)),
            Err(e) => return stored(&e),
        };
        let chosen = match self.session_choice(session) {
            Ok(chosen) => chosen,
            Err(why) => return JobEnd::Failed(why),
        };
        let (decider, by) = match self.sources.decider(&chosen) {
            Setup::NotSetUp => return JobEnd::Waiting(Some(Wait::Decider)),
            Setup::Unavailable(why) => return JobEnd::EngineDown(why),
            Setup::Ready(decider, by) => (decider, by),
        };
        // Its first question loads a local decider's model, which can take
        // a while: Processing says so meanwhile.
        let decider = Box::new(Announced::new(decider, &self.loading, session, &by.model));
        let english = match self.english() {
            Ok(english) => english,
            Err(why) => return JobEnd::Failed(why),
        };
        let packs = match self.sources.packs() {
            Ok(packs) => packs,
            Err(why) => return JobEnd::Failed(why),
        };
        if let Err(end) = self.record_packs(db, session, &packs) {
            return end;
        }
        let found = db.with(|db| read(db, session, &packs, boosted));
        let read = match found {
            Ok(read) => read,
            Err(e) => return stored(&e),
        };
        let precheck = self.sources.precheck();
        self.suspects.asking(session, &by);
        let mut pass = Pass {
            db,
            session,
            english: &english,
            context: Context {
                decided_by: by,
                thresholds: thresholds(precheck),
            },
            running,
            screen: Screen::new(precheck, &read.lines),
            suspects: &mut self.suspects,
            answered: false,
        };
        let end = pass.run(&read, decider, self.rate);
        // A session whose clean-up has ended asks the decider nothing more.
        if matches!(end, JobEnd::Done | JobEnd::Failed(_)) {
            self.suspects.forget(session);
        }
        end
    }

    /// The English rules, built once.
    fn english(&mut self) -> Result<Arc<English>, String> {
        if let Some(english) = &self.english {
            return Ok(Arc::clone(english));
        }
        let english =
            Arc::new(English::new().map_err(|e| format!("the term lookup can't start: {e}"))?);
        self.english = Some(Arc::clone(&english));
        Ok(english)
    }
}

/// `session`'s hotword pass job, if it has one (a session from before the
/// pass has none).
fn hotword_job(db: &Writer, session: SessionId) -> Result<Option<Job>, StoreError> {
    let jobs = db.with(|db| db.session_jobs(session))?;
    Ok(jobs
        .into_iter()
        .find(|job| job.kind == JobKind::HotwordPass))
}

/// Whether clean-up goes on without the hotword pass `job`: its engine
/// has kept failing ([`HOTWORD_DOWN_RUNS`] of its runs in a row ended with
/// it down), or there's no engine to run it (the runner marks it waiting
/// for one).
const fn past_hotwords(job: &Job) -> bool {
    job.engine_downs >= HOTWORD_DOWN_RUNS
        || matches!(job.state, JobState::Waiting(Some(Wait::Engine)))
}

/// Whether a job in `state` has finished for good: done, or failed.
const fn settled(state: &JobState) -> bool {
    matches!(state, JobState::Done | JobState::Failed(_))
}

/// A session's hotwords, and its terms that can't be.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Hotwords {
    /// The hotwords, in the session's order: what the engine is given.
    pub(crate) list: Vec<Hotword>,
    /// The session's terms that aren't in the list, in its order: ones the
    /// engine can't take as a hotword (a `/` in it, say), and any past
    /// [`MAX_HOTWORDS`]. They're never boosted.
    pub(crate) refused: Vec<String>,
}

impl Hotwords {
    /// How many of the session's terms there are, each once.
    pub(crate) const fn terms(&self) -> usize {
        self.list.len() + self.refused.len()
    }
}

/// The hotwords from a session's vocabulary `terms`: its packs' terms, in
/// the session's order, each once, without aliases or learned pairs, and
/// at most [`MAX_HOTWORDS`]. A term that can't be one is refused.
fn hotwords(terms: &SessionTerms) -> Hotwords {
    let mut seen = BTreeSet::new();
    let mut hotwords = Hotwords::default();
    for offered in &terms.terms {
        if !seen.insert(offered.term.as_str()) {
            continue;
        }
        match Hotword::new(&offered.term) {
            Ok(hotword) if hotwords.list.len() < MAX_HOTWORDS => hotwords.list.push(hotword),
            _ => hotwords.refused.push(offered.term.clone()),
        }
    }
    hotwords
}

/// How a job ends on a store error: waiting for space if the disk is
/// full, failed otherwise.
fn stored(e: &StoreError) -> JobEnd {
    crate::final_pass::stored(e)
}

/// The thresholds a proposal records, as `name=value` pairs: the gate's,
/// the lookup's, the least Zipf of a known word (the gate's, for a yes on
/// known words), the least probability of a yes it applies, the card cap's,
/// and whether the pre-check ran (with its low log-probability share).
pub(crate) fn thresholds(precheck: Precheck) -> String {
    let precheck = match precheck {
        Precheck::Off => "precheck=off".to_owned(),
        Precheck::On => format!("precheck=on;low_log_prob_percent={LOW_LOG_PROB_PERCENT}"),
    };
    format!(
        "similarity_min={SIMILARITY_MIN};keep={KEEP};keep_rare={KEEP_RARE};\
         max_candidates={MAX_CANDIDATES};known_zipf={RARE_ZIPF};yes_min={YES_MIN};\
         card_every_s={};{precheck}",
        cards::CARD_EVERY.as_secs()
    )
}

/// How a run sorts its new candidates before asking: C3 on or off, and
/// the recording's low log-probability band it reads signals from.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Screen {
    /// Whether C3 runs.
    precheck: Precheck,
    /// The recording's lowest log-probabilities, over every word of its
    /// final text on both tracks; none if too few words have one.
    low: Option<LowLogProb>,
}

impl Screen {
    /// The screen for a run over `lines` with `precheck`.
    pub(crate) fn new(precheck: Precheck, lines: &[FinalLine]) -> Self {
        let known = lines
            .iter()
            .flat_map(|line| &line.heard.words)
            .filter_map(|word| word.log_prob)
            .map(LogProb::get);
        let low = match precheck {
            Precheck::Off => None,
            Precheck::On => LowLogProb::of(known),
        };
        Self { precheck, low }
    }

    /// `new` offers in `chunk`, split into those to ask about and those
    /// C3 skips (none while it's off), each in the order given. An offer
    /// that can't go in a question is asked about, so the question fails
    /// as it would with C3 off, and C3 changes no other answer.
    pub(crate) fn sort(
        &self,
        chunk: &Chunk,
        new: Vec<Offer>,
    ) -> (Vec<Offer>, Vec<(Offer, Skipped)>) {
        if self.precheck == Precheck::Off {
            return (new, Vec::new());
        }
        let mut asked = Vec::new();
        let mut skipped = Vec::new();
        for offer in new {
            if Candidate::new(offer.window.clone(), offer.replacement.clone(), None).is_err() {
                asked.push(offer);
                continue;
            }
            // Scored as the gate scores a yes: the heard words against the
            // text it would put in (the term or its plural, for the
            // lookup's offers).
            match precheck(
                &offer.window,
                &offer.replacement,
                self.signal(chunk, &offer),
            ) {
                PreCheck::Ask(_) => asked.push(offer),
                PreCheck::Skip(skip) => skipped.push((offer, skip)),
            }
        }
        (asked, skipped)
    }

    /// What marks `offer`'s span in `chunk` as suspect, if anything: one
    /// of its words in the recording's low band.
    fn signal(&self, chunk: &Chunk, offer: &Offer) -> Option<Signal> {
        let low = self.low?;
        let lowest = chunk.lowest_log_prob(offer.words)?;
        low.marks(lowest.get()).then_some(Signal::LowLogProb)
    }
}

/// What a run reads before it starts.
pub(crate) struct Read {
    /// The newest revision, in session order: revision 0's words, which
    /// the lookup and the gate read, with the changes the text shows now,
    /// Review's among them (#360).
    pub(crate) lines: Vec<FinalLine>,
    /// The session's vocabulary.
    pub(crate) terms: SessionTerms,
    /// The proposals made already.
    pub(crate) proposals: Vec<Proposal>,
    /// What the hotword pass heard in each chunk it heard text in.
    pub(crate) boosted: BTreeMap<ChunkKey, String>,
}

/// Reads `session`'s text as its newest revision shows it, vocabulary
/// (from `installed` packs) and proposals, and if `boosted` the hotword
/// pass's texts. A session with no final text has no revision, and no
/// lines.
pub(crate) fn read(
    db: &nota_store::Store,
    session: SessionId,
    installed: &[Pack],
    boosted: bool,
) -> Result<Read, StoreError> {
    let lines = match db.revisions(session)?.last() {
        Some(&newest) => db.revision(session, newest)?,
        None => Vec::new(),
    };
    let texts = if boosted {
        db.hotword_texts(session)?
    } else {
        Vec::new()
    };
    Ok(Read {
        lines,
        terms: db.session_terms(session, installed)?,
        proposals: db.proposals(session)?,
        boosted: texts
            .into_iter()
            .filter_map(|heard| {
                let key = ChunkKey {
                    track: heard.track,
                    start: heard.range.start(),
                };
                Some((key, heard.text?))
            })
            .collect(),
    })
}

/// The lookup's terms from a session's vocabulary, and where each came
/// from: a term two packs offer is one term, from the first pack in the
/// session's order, with both packs' aliases; a term only the learned
/// pairs give is a term of its own. A span the user accepted for a term
/// is one of the term's aliases.
fn vocabulary(terms: &SessionTerms, language: &str) -> (Vec<Term>, BTreeMap<String, Origin>) {
    let mut order: Vec<Term> = Vec::new();
    let mut origins: BTreeMap<String, Origin> = BTreeMap::new();
    for offered in &terms.terms {
        origins.entry(offered.term.clone()).or_insert_with(|| {
            let pack = &offered.pack;
            Origin::Pack {
                name: pack.name().to_owned(),
                version: pack.version().to_owned(),
                digest: pack.digest(),
            }
        });
        order.push(Term {
            term: offered.term.clone(),
            aliases: offered.aliases.clone(),
            language: offered.language.clone(),
        });
    }
    for (heard, term) in terms.learned.accepted() {
        origins.entry(term.to_owned()).or_insert(Origin::Learned);
        order.push(Term {
            term: term.to_owned(),
            aliases: vec![heard.to_owned()],
            language: language.to_owned(),
        });
    }
    (order, origins)
}

/// How the lookup found a candidate, as a proposal records it.
fn found(matched: Matched) -> nota_store::Found {
    match matched {
        Matched::Alias => nota_store::Found::Alias,
        Matched::Scored(score) => nota_store::Found::Scored {
            score: score.total,
            sounds: score.sounds,
            trigrams: score.trigrams,
            jaro_winkler: score.jaro_winkler,
            rare: score.bar == Bar::Rare,
        },
    }
}

/// A chunk of the final text and every candidate offered in it: the
/// lookup's, then the hotword diff's.
pub(crate) type Offering = (Chunk, Vec<Offer>);

/// The chunks of `read`'s final text with their words stored, in session
/// order, each with what the lookup offers in it from the session's
/// vocabulary, in `english`, and then what the hotword diff offers
/// against the hotword pass's text, if `read` has it.
pub(crate) fn offering(english: &English, read: &Read) -> Vec<Offering> {
    let (vocab, origins) = vocabulary(&read.terms, english.code());
    let chunks = read.lines.iter().filter_map(chunk_of).collect();
    let hotwords = hotwords(&read.terms);
    let list = HotwordList::new(hotwords.list.iter().map(Hotword::as_str));
    let allows = |h: &str, t: &str| read.terms.allows(h, t);
    let diff = Diff {
        list: &list,
        origins: &origins,
        allows: &allows,
    };
    offering_in(
        english,
        &vocab,
        &origins,
        &allows,
        chunks,
        Some((&diff, &read.boosted)),
    )
}

/// Each of `chunks` with what the lookup offers in it from `vocab`, as far
/// as `allows` lets it; `origins` says where each term came from. With a
/// hotword `diff` and the hotword pass's text for a chunk, the diff's
/// offers follow the lookup's, as many as a question has room for.
pub(crate) fn offering_in(
    english: &English,
    vocab: &[Term],
    origins: &BTreeMap<String, Origin>,
    allows: &dyn Fn(&str, &str) -> bool,
    chunks: Vec<Chunk>,
    hotword: Option<(&Diff<'_>, &BTreeMap<ChunkKey, String>)>,
) -> Vec<Offering> {
    let lookup = Lookup::new(english, vocab);
    chunks
        .into_iter()
        .map(|chunk| {
            let found = lookup.find(chunk.text(), allows);
            let mut offered = offers(english, &chunk, found, origins);
            if let Some(boosted) =
                hotword.and_then(|(diff, texts)| texts.get(&chunk.key()).map(|text| (diff, text)))
            {
                let (diff, text) = boosted;
                // A question holds a bounded number of candidates, and one
                // with more is no question at all: the lookup's come first,
                // and the diff's fill what's left.
                let room = nota_core::decide::MAX_CANDIDATES.saturating_sub(offered.len());
                let more = hotword_offers(english, &chunk, text, &offered, diff);
                offered.extend(more.into_iter().take(room));
            }
            (chunk, offered)
        })
        .collect()
}

/// The candidates the lookup gave in `chunk`, as offers, each putting in
/// its term as [`lookup_text`] writes it. The lookup's spans are always
/// inside the chunk's words.
fn offers(
    english: &English,
    chunk: &Chunk,
    found_in: Vec<Found>,
    origins: &BTreeMap<String, Origin>,
) -> Vec<Offer> {
    found_in
        .into_iter()
        .filter_map(|c| {
            let words = chunk.words(&c.span())?;
            let origin = origins.get(c.term()).cloned().unwrap_or(Origin::Learned);
            Some(Offer {
                window: c.window().to_owned(),
                span: c.span(),
                words,
                heard: heard_as(english, chunk, &c),
                term: c.term().to_owned(),
                replacement: lookup_text(english, chunk, &c, &origin),
                inside: c.term().to_owned(),
                found: found(c.matched()),
                origin,
            })
        })
        .collect()
}

/// Whether the words the lookup's candidate `c` was found for in `chunk`
/// are all known ones. Those of an alias, a pack's or a learned pair's, are
/// suspect however common they are: someone listed them as a mishearing.
fn heard_as(english: &English, chunk: &Chunk, c: &Found) -> HeardWords {
    match c.matched() {
        Matched::Alias => HeardWords::Suspect,
        Matched::Scored(_) => {
            heard_words(english, chunk.text().get(c.span()).unwrap_or(c.window()))
        }
    }
}

/// What a yes to the lookup's candidate `c` in `chunk` writes: its term, in
/// the plural if the words it replaces end as one. A word only the user's
/// learned pairs give (`origin`), matched on the words they gave it for, is
/// written as the pair has it: that's how they typed it, unless they
/// accepted it from a pack the session hasn't, which a pair doesn't say.
fn lookup_text(english: &English, chunk: &Chunk, c: &Found, origin: &Origin) -> String {
    let as_learned = *origin == Origin::Learned && c.matched() == Matched::Alias;
    // The chunk's own words, as the gate reads them: the window's are cut
    // at any character that isn't ASCII.
    let heard = chunk.text().get(c.span()).unwrap_or(c.window());
    let plural = (!as_learned).then(|| english.plural_for(heard, c.term()));
    plural.flatten().unwrap_or_else(|| c.term().to_owned())
}

/// What a yes to the hotword diff's candidate writes: the boosted words
/// `replacement`, with the term in the plural if they end in it and the
/// words `heard` end as a plural. They may bring in only one `word` of
/// `term`; that takes the plural if it's the term's last. The boost favours
/// the term as it's listed, so its singular there says little about what was
/// said.
fn boosted_text(
    english: &English,
    heard: &str,
    replacement: &str,
    (term, word): (&str, &str),
) -> String {
    let words = replacement.trim_end_matches(|c: char| !c.is_alphanumeric());
    let ending_in = |term: &str| {
        words
            .len()
            .checked_sub(term.len())
            .and_then(|at| words.split_at_checked(at))
            .filter(|(before, own)| {
                own.eq_ignore_ascii_case(term) && !before.ends_with(char::is_alphanumeric)
            })
    };
    let last = term.rsplit(|c: char| !c.is_alphanumeric()).next();
    let is_last = last.is_some_and(|last| last.eq_ignore_ascii_case(word));
    let ending = ending_in(term).or_else(|| ending_in(word).filter(|_| is_last));
    match ending.and_then(|(before, own)| Some((before, english.plural_for(heard, own)?))) {
        Some((before, plural)) => format!("{before}{plural}{}", &replacement[words.len()..]),
        None => replacement.to_owned(),
    }
}

/// What a chunk's hotword offers are found from.
pub(crate) struct Diff<'a> {
    /// The session's hotwords, as the diff lists them.
    list: &'a HotwordList,
    /// Where each term came from.
    origins: &'a BTreeMap<String, Origin>,
    /// Whether a term may be offered for a heard span (the learned
    /// rejections).
    allows: &'a dyn Fn(&str, &str) -> bool,
}

/// The hotword diff's candidates in `chunk`, against what the hotword pass
/// heard there (`boosted`), as offers, leaving out any the lookup offered
/// already in `lookup` (the same words and term). Each puts in the boosted
/// words as [`boosted_text`] writes them. A chunk too long to compare gives
/// none.
fn hotword_offers(
    english: &English,
    chunk: &Chunk,
    boosted: &str,
    lookup: &[Offer],
    diff: &Diff<'_>,
) -> Vec<Offer> {
    let heard = chunk.word_texts();
    let beam: Vec<&str> = boosted.split_whitespace().collect();
    let Ok(candidates) = hotword_candidates(&heard, &beam, diff.list) else {
        return Vec::new();
    };
    candidates
        .into_iter()
        .filter(|c| (diff.allows)(&c.heard_text, &c.term))
        .map(|c| HotwordCandidate {
            replacement: boosted_text(english, &c.heard_text, &c.replacement, (&c.term, &c.word)),
            ..c
        })
        // One the decider's question can't hold (a span or replacement too
        // long) would make the whole chunk's question fail, its lookup
        // offers with it: it's left out alone.
        .filter(|c| Candidate::new(c.heard_text.clone(), c.replacement.clone(), None).is_ok())
        .filter_map(|c| {
            let last = c.heard.end.checked_sub(1)?;
            let words = WordSpan::new(
                u32::try_from(c.heard.start).ok()?,
                u32::try_from(last).ok()?,
            )?;
            let offer = Offer {
                span: chunk.bytes(words),
                words,
                heard: heard_words(english, &c.heard_text),
                origin: diff
                    .origins
                    .get(&c.term)
                    .cloned()
                    .unwrap_or(Origin::Learned),
                inside: c.gate_term().to_owned(),
                window: c.heard_text,
                term: c.term,
                replacement: c.replacement,
                found: nota_store::Found::Hotword,
            };
            let offered = lookup
                .iter()
                .any(|o| o.words == offer.words && o.term == offer.term);
            (!offered).then_some(offer)
        })
        .collect()
}

/// What earlier runs hold in each chunk: the candidates proposed already,
/// the words no new fix may change, and the changes applied.
#[derive(Debug, Default)]
struct Held {
    /// Each proposal's chunk, offered words, heard span and term.
    proposed: BTreeSet<(ChunkKey, WordSpan, String, String)>,
    /// The words a review or an applied fix holds, by chunk.
    blocked: BTreeMap<ChunkKey, Vec<WordSpan>>,
    /// The changes applied, by chunk, each once.
    applied: Applied,
}

impl Held {
    /// What `proposals` hold, with the changes `settled` keeps in place
    /// ([`settle::Settled::in_place`]) as the ones applied. Every reviewed
    /// proposal and every applied fix holds its words, whatever the text
    /// shows on them now, but for a fix not yet written that `settled`
    /// drops: this run's end won't write it, so its words are free (an
    /// overruled one's are held by the user's review, or refused by the
    /// gate as changed).
    fn new(proposals: &[Proposal], settled: &settle::Settled) -> Self {
        let mut held = Self {
            applied: Applied::new(&settled.in_place),
            ..Self::default()
        };
        for p in proposals {
            let at = &p.proposed;
            held.proposed
                .insert((at.chunk, at.offered, at.heard.clone(), at.term.clone()));
            let fix = matches!(p.outcome, Outcome::Applied(_)) && !settled.drops(p.id);
            if p.reviewed() || fix {
                held.blocked.entry(at.chunk).or_default().push(at.words);
            }
        }
        held
    }

    /// Notes the changes the fixes among `proposals`, just stored for
    /// `chunk`, apply: a chunk gated later in the run reads them as in
    /// place beside it. Their words aren't held for `chunk` itself, which
    /// a run asks once.
    fn add(&mut self, chunk: ChunkKey, proposals: &[NewProposal]) {
        for p in proposals {
            if matches!(p.decided, nota_store::Decided::Applied { .. }) {
                let at = &p.proposed;
                self.applied.add(chunk, at.words, &at.replacement);
            }
        }
    }

    /// What's settled in and around `chunk`, read between the chunks
    /// `previous` and `next`.
    fn before<'a>(
        &'a self,
        chunk: &Chunk,
        previous: Option<&'a Chunk>,
        next: Option<&'a Chunk>,
    ) -> Before<'a> {
        Before {
            blocked: self.blocked(chunk.key()),
            applied: self.applied.of(chunk.key()),
            previous: self.applied.beside(previous),
            next: self.applied.beside(next),
        }
    }

    /// The words a review or an applied fix holds in `chunk`.
    fn blocked(&self, chunk: ChunkKey) -> &[WordSpan] {
        self.blocked.get(&chunk).map_or(&[], Vec::as_slice)
    }

    /// Whether `offer` in `chunk` is new: not proposed before, and in no
    /// held words.
    fn is_new(&self, chunk: ChunkKey, offer: &Offer) -> bool {
        let key = (chunk, offer.words, offer.window.clone(), offer.term.clone());
        !self.proposed.contains(&key)
            && !self.blocked(chunk).iter().any(|b| b.overlaps(offer.words))
    }
}

/// `words` of `line` as heard, as Review writes them back when a fix is
/// undone ([`crate::app`]'s Review screen shares it): the words' texts,
/// empty ones left out, joined by single spaces. `None` if the line
/// hasn't those words.
pub(crate) fn heard(line: &FinalLine, words: WordSpan) -> Option<String> {
    let first = usize::try_from(words.first()).ok()?;
    let last = usize::try_from(words.last()).ok()?;
    let heard = line.heard.words.get(first..=last)?;
    Some(
        heard
            .iter()
            .map(|word| word.text.as_str())
            .filter(|text| !text.is_empty())
            .collect::<Vec<_>>()
            .join(" "),
    )
}

/// What C3 saved a session's runs so far, counted from its proposals.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) struct Saved {
    /// Candidates it skipped, each rejected and logged without a call.
    pub(crate) candidates: usize,
    /// Questions it saved: chunks whose every stored proposal it skipped,
    /// so no answer about them came from a decider. A chunk where it
    /// skipped some candidates but not all was asked about the rest. It's
    /// counted from what's stored, across runs: a chunk one run asked
    /// about and a later run skipped wholly (a new term) isn't counted,
    /// and a chunk whose question failed before a later run skipped it
    /// wholly is.
    pub(crate) questions: usize,
}

/// What C3 saved the session whose proposals are `proposals`.
pub(crate) fn saved(proposals: &[Proposal]) -> Saved {
    let mut chunks: BTreeMap<ChunkKey, bool> = BTreeMap::new();
    let mut candidates = 0;
    for p in proposals {
        let skipped = matches!(p.decided, nota_store::Decided::Skipped { .. });
        candidates += usize::from(skipped);
        *chunks.entry(p.proposed.chunk).or_insert(true) &= skipped;
    }
    Saved {
        candidates,
        questions: chunks.values().filter(|all| **all).count(),
    }
}

/// One run over a session.
struct Pass<'a> {
    /// The library.
    db: &'a Writer,
    /// The session.
    session: SessionId,
    /// The language's rules, for the lookup.
    english: &'a English,
    /// What every proposal records about the run.
    context: Context,
    /// The runner's stop, progress and engine notes.
    running: &'a Running<'a>,
    /// Which candidates are asked about.
    screen: Screen,
    /// The chunks whose question found the decider down, across runs.
    suspects: &'a mut Suspects,
    /// Whether the decider has answered in this run, and the runner been
    /// told.
    answered: bool,
}

/// How a chunk's question went.
enum Asked {
    /// Answered, or no answer to read: the chunk's proposals, given, are
    /// stored.
    Settled(Vec<NewProposal>),
    /// The run must end here, as given.
    Ended(JobEnd),
}

/// What the probe after a chunk's failure showed.
enum Probed {
    /// The decider answered it: the failure was the chunk's.
    Works,
    /// It failed too: the decider is down.
    Down,
    /// A stop came while it was asked.
    Stopped,
}

impl Pass<'_> {
    /// Proposes, decides and gates each chunk, then places the run's
    /// proposals.
    fn run(&mut self, read: &Read, decider: Box<dyn Decider + Send>, rate: SampleRate) -> JobEnd {
        if let Some(end) = self.ask_each(read, decider) {
            return end;
        }
        // A stop now leaves the placing to the next run, which places what
        // this one committed.
        if (self.running.stop)() {
            return JobEnd::Waiting(None);
        }
        self.place(&read.lines, rate)
    }

    /// Proposes, decides and gates each chunk in turn, the suspects last,
    /// storing each one's proposals, and drops the decider once done.
    /// Gives how the run ends if it must end before placing.
    fn ask_each(&mut self, read: &Read, mut decider: Box<dyn Decider + Send>) -> Option<JobEnd> {
        let mut held = Held::new(
            &read.proposals,
            &settle::settle(&read.lines, &read.proposals),
        );
        let offering = offering(self.english, read);
        let total = u64::try_from(offering.len()).unwrap_or(u64::MAX);
        for (n, i) in self.order(&offering).into_iter().enumerate() {
            let Some((chunk, offered)) = offering.get(i) else {
                continue;
            };
            let done = u64::try_from(n).unwrap_or(u64::MAX);
            (self.running.progress)(nota_store::Progress { done, total });
            let new: Vec<Offer> = offered
                .iter()
                .filter(|o| held.is_new(chunk.key(), o))
                .cloned()
                .collect();
            if new.is_empty() {
                continue;
            }
            let (asked, skipped) = self.screen.sort(chunk, new);
            // Checked before each question too: the decider sees the stop
            // only while it answers, and returning drops it.
            if (self.running.stop)() {
                return Some(JobEnd::Waiting(None));
            }
            let previous = i
                .checked_sub(1)
                .and_then(|p| offering.get(p))
                .map(|(c, _)| c);
            let next = offering.get(i + 1).map(|(c, _)| c);
            let ask = Ask {
                chunk,
                previous,
                offered,
                asked: &asked,
                skipped: &skipped,
                before: held.before(chunk, previous, next),
            };
            match self.ask(&ask, &mut *decider) {
                Asked::Settled(proposals) => {
                    self.suspects.settled(self.session, chunk.key());
                    held.add(chunk.key(), &proposals);
                }
                Asked::Ended(end) => return Some(end),
            }
        }
        (self.running.progress)(nota_store::Progress { done: total, total });
        drop(decider);
        None
    }

    /// The chunks' positions in the order to ask them: session order,
    /// with the suspects after the rest, so the rest are asked even while
    /// a suspect keeps failing, and can show the decider works.
    fn order(&self, offering: &[Offering]) -> Vec<usize> {
        let (suspect, rest): (Vec<usize>, Vec<usize>) = (0..offering.len())
            .partition(|&i| self.suspects.has(self.session, offering[i].0.key()));
        rest.into_iter().chain(suspect).collect()
    }

    /// Notes that the decider answered: the first time in a run, the
    /// runner is told, so any reason shown for an earlier failure goes and
    /// the clean-up jobs that wait on the decider are tried again soon.
    fn note_answer(&mut self) {
        if !self.answered {
            (self.running.answered)();
            self.answered = true;
        }
    }

    /// Asks the decider about `ask`'s candidates left after the
    /// pre-check, if any, and stores what it makes of them with the
    /// skipped ones, together: a run stopped after it neither asks nor
    /// skips any of them again.
    fn ask(&mut self, ask: &Ask<'_>, decider: &mut dyn Decider) -> Asked {
        let answers = if ask.asked.is_empty() {
            None
        } else {
            match self.answers(ask, decider) {
                Ok(answers) => Some(answers),
                Err(end) => return Asked::Ended(end),
            }
        };
        let proposals = proposals(ask, answers.as_ref(), &self.context);
        match self
            .db
            .with(|db| db.add_proposals(self.session, &proposals))
        {
            Ok(()) => Asked::Settled(proposals),
            Err(e) => Asked::Ended(stored(&e)),
        }
    }

    /// The decider's answers on `ask`'s candidates, or how the run ends if
    /// it must end here. A decider that's down on this chunk but answers
    /// the probe has the failure counted as the chunk's, and once the
    /// count says so, the chunk is given up on.
    fn answers(&mut self, ask: &Ask<'_>, decider: &mut dyn Decider) -> Result<Answers, JobEnd> {
        let question = match question(ask) {
            Ok(question) => question,
            Err(why) => return Ok(Answers::None(why)),
        };
        match decider.decide(&question, self.running.stop) {
            Ok(decisions) => {
                // Told before the proposals are stored: the decider works
                // even if the store fails.
                self.note_answer();
                Ok(Answers::Given(decisions.iter().map(|(_, d)| *d).collect()))
            }
            Err(DecideError::Stopped) => Err(JobEnd::Waiting(None)),
            Err(e @ DecideError::Unavailable(_)) => match self.failed(ask.chunk, decider) {
                Ok(Failed::GiveUp) => Ok(Answers::GaveUp(e.to_string())),
                Ok(Failed::TryAgain) => Err(JobEnd::EngineDown(e.to_string())),
                Err(end) => Err(end.unwrap_or(JobEnd::EngineDown(e.to_string()))),
            },
            Err(e @ DecideError::Failed(_)) => Ok(Answers::None(e.to_string())),
        }
    }

    /// After `chunk`'s question found the decider down: asks the probe,
    /// and if the decider answers it, counts the failure as the chunk's.
    /// Gives what the count says to do, or `Err` if nothing counted: with
    /// how the run ends if a stop came, or `None` for the decider being
    /// down.
    fn failed(
        &mut self,
        chunk: &Chunk,
        decider: &mut dyn Decider,
    ) -> Result<Failed, Option<JobEnd>> {
        match self.probe(decider) {
            Probed::Works => Ok(self.suspects.failed(self.session, chunk.key())),
            Probed::Down => Err(None),
            Probed::Stopped => Err(Some(JobEnd::Waiting(None))),
        }
    }

    /// Asks the decider the probe question. An answer that can't be read
    /// still shows it works; what it says is never stored.
    fn probe(&mut self, decider: &mut dyn Decider) -> Probed {
        let Ok(question) = probe() else {
            return Probed::Down;
        };
        match decider.decide(&question, self.running.stop) {
            Ok(_) | Err(DecideError::Failed(_)) => {
                self.note_answer();
                Probed::Works
            }
            Err(DecideError::Unavailable(_)) => Probed::Down,
            Err(DecideError::Stopped) => Probed::Stopped,
        }
    }

    /// Ranks the cards and writes the applied fixes, from every proposal
    /// the session has and its text as `lines`, the newest revision when
    /// the run started, show it: nothing else writes one while a run goes.
    fn place(&self, lines: &[FinalLine], rate: SampleRate) -> JobEnd {
        let placed = self.db.with(|db| {
            let proposals = db.proposals(self.session)?;
            let placing = cards::placing(&proposals, recorded(lines, rate), lines);
            db.place_proposals(self.session, &placing)
        });
        match placed {
            Ok(_) => JobEnd::Done,
            Err(e) => stored(&e),
        }
    }
}

/// One chunk's question, and what settling it needs.
pub(crate) struct Ask<'a> {
    /// The chunk.
    pub(crate) chunk: &'a Chunk,
    /// The chunk before it, for context.
    pub(crate) previous: Option<&'a Chunk>,
    /// Every candidate offered in it, the lookup's and the diff's.
    pub(crate) offered: &'a [Offer],
    /// The new ones the pre-check left, which are asked about.
    pub(crate) asked: &'a [Offer],
    /// The new ones it skipped, with C1's score on each.
    pub(crate) skipped: &'a [(Offer, Skipped)],
    /// What's settled in and around it: what earlier runs left in it, and
    /// the chunks beside it with the changes applied in them so far.
    pub(crate) before: Before<'a>,
}

/// The decider's question for `ask`, or why it can't be asked (a span or
/// chunk longer than a question holds). A candidate whose heard words
/// occur more than once in the chunk says which time it's about, held
/// times counted too: the decider reads them all.
fn question(ask: &Ask<'_>) -> Result<Question, String> {
    let text = ask.chunk.text();
    let candidates = ask
        .asked
        .iter()
        .map(|o| {
            // The text a yes would put in: the term or its plural, for the
            // lookup's.
            let candidate = Candidate::new(o.window.clone(), o.replacement.clone(), None)?;
            Ok(match repeats::occurrence(text, &o.window, o.span.start) {
                Some(at) => candidate.at(at),
                None => candidate,
            })
        })
        .collect::<Result<Vec<_>, QuestionError>>()
        .map_err(|e| format!("the question couldn't be asked: {e}"))?;
    Question::new(
        ask.previous.map(|c| c.text().to_owned()),
        ask.chunk.text().to_owned(),
        candidates,
    )
    .map_err(|e| format!("the question couldn't be asked: {e}"))
}

/// What a chunk's candidates come to, before anything is stored.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Settled {
    /// One proposal per candidate asked about, in order, then one per
    /// candidate the pre-check skipped.
    pub(crate) proposals: Vec<NewProposal>,
    /// Whether a question was put to the decider: not when the pre-check
    /// skipped every candidate, nor when the question couldn't be made.
    pub(crate) asked: bool,
}

/// Asks `decider` once about `ask`'s candidates left after the pre-check,
/// if any, until `stop` says to stop, and settles them and the skipped
/// ones as `context` records; or how the asking must end here. Stores
/// nothing, and tries nothing again: a decider that's down ends it, where
/// a clean-up run probes and counts the failure. `nota bench` asks this
/// way.
///
/// # Errors
///
/// How the asking ends, if the decider was asked and stopped or is down:
/// an error always follows a question put to it.
pub(crate) fn settle_chunk(
    ask: &Ask<'_>,
    decider: &mut dyn Decider,
    stop: &dyn Fn() -> bool,
    context: &Context,
) -> Result<Settled, JobEnd> {
    let (answers, asked) = if ask.asked.is_empty() {
        (None, false)
    } else {
        match question(ask) {
            Ok(question) => (Some(answer_once(&question, decider, stop)?), true),
            Err(why) => (Some(Answers::None(why)), false),
        }
    };
    Ok(Settled {
        proposals: proposals(ask, answers.as_ref(), context),
        asked,
    })
}

/// The proposals for `ask`'s chunk as `context` records them: its asked
/// candidates settled with `answers` (none when none were asked), then
/// its skipped ones.
fn proposals(ask: &Ask<'_>, answers: Option<&Answers>, context: &Context) -> Vec<NewProposal> {
    let mut proposals = match answers {
        Some(answers) => chunk::settle(
            ask.chunk,
            ask.offered,
            ask.asked,
            answers,
            &ask.before,
            context,
        ),
        None => Vec::new(),
    };
    proposals.extend(
        ask.skipped
            .iter()
            .map(|(offer, skip)| chunk::skipped(ask.chunk, offer, *skip, context)),
    );
    proposals
}

/// The decider's answers to `question`, asked once, or how the
/// asking ends if it must end here: stopped, or the decider down.
fn answer_once(
    question: &Question,
    decider: &mut dyn Decider,
    stop: &dyn Fn() -> bool,
) -> Result<Answers, JobEnd> {
    match decider.decide(question, stop) {
        Ok(decisions) => Ok(Answers::Given(decisions.iter().map(|(_, d)| *d).collect())),
        Err(DecideError::Stopped) => Err(JobEnd::Waiting(None)),
        Err(e @ DecideError::Unavailable(_)) => Err(JobEnd::EngineDown(e.to_string())),
        Err(e @ DecideError::Failed(_)) => Ok(Answers::None(e.to_string())),
    }
}

/// The chunk `line` holds, if its words are stored.
fn chunk_of(line: &FinalLine) -> Option<Chunk> {
    let words = line
        .heard
        .words
        .iter()
        .map(|w| (w.text.as_str(), w.log_prob));
    Chunk::new(line.heard.key(), words)
}

/// How long the recording is, for the card cap: the longest span of final
/// text on one track, at `rate`.
fn recorded(lines: &[FinalLine], rate: SampleRate) -> Duration {
    let mut spans: BTreeMap<TrackId, (SampleIndex, SampleIndex)> = BTreeMap::new();
    for line in lines {
        let range = line.heard.range;
        spans
            .entry(line.heard.track)
            .and_modify(|(start, end)| {
                *start = (*start).min(range.start());
                *end = (*end).max(range.end());
            })
            .or_insert((range.start(), range.end()));
    }
    spans
        .values()
        .filter_map(|(start, end)| end.saturating_count_since(*start).duration_at(rate))
        .max()
        .unwrap_or_default()
}
