//! Test stand-ins for clean-up's decider and sources: a decider that
//! answers as it's told, by heard span and term, and notes every question
//! and when it's dropped.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use nota_core::SessionId;
use nota_core::decide::{
    Answer, DecideError, Decider, Decision, Decisions, Place, Probability, Question,
};
use nota_store::{DecidedBy, Pack};

use super::{ChosenDecider, Loading, SessionChoice, Setup, Sources};

/// How the fake decider ends a question, in place of answering it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Trouble {
    /// As if told to stop.
    Stopped,
    /// An answer that can't be read.
    Failed,
    /// A server that can't be run.
    Unavailable,
}

/// What the fake decider shares with the test that made it.
#[derive(Debug, Default)]
pub(crate) struct Log {
    /// Each question's chunk, in order.
    pub(crate) asked: Mutex<Vec<String>>,
    /// Each question's candidates as `heard -> term`, in order, with
    /// `(nth of n)` after where the candidate names which time its words
    /// occur.
    pub(crate) candidates: Mutex<Vec<Vec<String>>>,
    /// How many deciders were dropped.
    pub(crate) dropped: AtomicUsize,
    /// Set by `then` after the given number of questions.
    pub(crate) flag: AtomicBool,
    /// What the [`Loading`] it was told to watch said at each question.
    pub(crate) loading: Mutex<Vec<Option<String>>>,
}

/// A decider that answers yes where its script says, and no otherwise.
#[derive(Clone)]
pub(crate) struct Fake {
    /// The yeses, by heard span and term, with the probability given.
    yes: Arc<BTreeMap<(String, String), Option<Probability>>>,
    /// The yeses in one chunk only, by its text, heard span and term.
    in_chunk: Arc<BTreeSet<(String, String, String)>>,
    /// Trouble for the question with this number (from 0, across every
    /// decider made from this one).
    trouble: Arc<BTreeMap<usize, Trouble>>,
    /// Trouble for every question about the chunk with this text.
    trouble_in: Arc<BTreeMap<String, Trouble>>,
    /// Trouble for every question, while set: a decider that is down.
    down: Arc<AtomicBool>,
    /// After this many questions, `log.flag` is set.
    flag_after: Option<usize>,
    /// Where to look, at each question, for a session's decider noted as
    /// loading.
    watching: Option<(Loading, SessionId)>,
    /// What it notes.
    pub(crate) log: Arc<Log>,
}

impl Fake {
    /// A decider that says yes to each `(heard, term)` in `yes`.
    pub(crate) fn saying_yes<'a>(yes: impl IntoIterator<Item = (&'a str, &'a str)>) -> Self {
        Self::with_probabilities(yes.into_iter().map(|(h, t)| (h, t, None)))
    }

    /// A decider that says yes to each `(heard, term)` in `yes`, with the
    /// probability given.
    pub(crate) fn with_probabilities<'a>(
        yes: impl IntoIterator<Item = (&'a str, &'a str, Option<f64>)>,
    ) -> Self {
        let yes = yes
            .into_iter()
            .map(|(h, t, p)| ((h.to_owned(), t.to_owned()), p.and_then(Probability::new)))
            .collect();
        Self {
            yes: Arc::new(yes),
            in_chunk: Arc::new(BTreeSet::new()),
            trouble: Arc::new(BTreeMap::new()),
            trouble_in: Arc::new(BTreeMap::new()),
            down: Arc::new(AtomicBool::new(false)),
            flag_after: None,
            watching: None,
            log: Arc::new(Log::default()),
        }
    }

    /// A decider that says yes to each `(chunk, heard, term)` in `yes`,
    /// only in the chunk with that text.
    pub(crate) fn saying_yes_in<'a>(
        yes: impl IntoIterator<Item = (&'a str, &'a str, &'a str)>,
    ) -> Self {
        let mut fake = Self::saying_yes([]);
        fake.in_chunk = Arc::new(
            yes.into_iter()
                .map(|(c, h, t)| (c.to_owned(), h.to_owned(), t.to_owned()))
                .collect(),
        );
        fake
    }

    /// This decider, ending question `n` (from 0) with `trouble`.
    pub(crate) fn with_trouble(mut self, n: usize, trouble: Trouble) -> Self {
        Arc::make_mut(&mut self.trouble).insert(n, trouble);
        self
    }

    /// This decider, ending every question about the chunk `text` with
    /// `trouble`, however often it's asked.
    pub(crate) fn with_trouble_in(mut self, text: &str, trouble: Trouble) -> Self {
        Arc::make_mut(&mut self.trouble_in).insert(text.to_owned(), trouble);
        self
    }

    /// Makes this decider, and every copy of it, unavailable for every
    /// question while `down` is set.
    pub(crate) fn set_down(&self, down: bool) {
        self.down.store(down, Ordering::SeqCst);
    }

    /// This decider, setting its log's flag once it has answered `n`
    /// questions.
    pub(crate) const fn flagging_after(mut self, n: usize) -> Self {
        self.flag_after = Some(n);
        self
    }

    /// This decider, noting in its log at each question what `loading`
    /// says of `session`'s decider.
    pub(crate) fn watching(mut self, loading: &Loading, session: SessionId) -> Self {
        self.watching = Some((loading.clone(), session));
        self
    }

    /// How many questions it has been asked.
    pub(crate) fn questions(&self) -> usize {
        self.log.asked.lock().unwrap().len()
    }
}

impl Fake {
    /// Its answer on `heard` as `term` in the chunk `current`.
    fn answer(&self, current: &str, heard: &str, term: &str) -> Decision {
        let key = (heard.to_owned(), term.to_owned());
        let in_chunk = (current.to_owned(), key.0.clone(), key.1.clone());
        match self.yes.get(&key) {
            Some(p) => Decision {
                answer: Answer::Yes,
                yes: *p,
            },
            None if self.in_chunk.contains(&in_chunk) => Decision {
                answer: Answer::Yes,
                yes: None,
            },
            None => Decision {
                answer: Answer::No,
                yes: None,
            },
        }
    }
}

impl Drop for Fake {
    fn drop(&mut self) {
        self.log.dropped.fetch_add(1, Ordering::SeqCst);
    }
}

impl Decider for Fake {
    fn place(&self) -> Place {
        Place::Local
    }

    fn decide(
        &mut self,
        question: &Question,
        _stop: &dyn Fn() -> bool,
    ) -> Result<Decisions, DecideError> {
        let n = {
            let mut asked = self.log.asked.lock().unwrap();
            asked.push(question.current().to_owned());
            asked.len() - 1
        };
        self.log.candidates.lock().unwrap().push(
            question
                .candidates()
                .map(|(_, c)| {
                    let line = format!("{} -> {}", c.heard(), c.term());
                    match c.occurrence() {
                        Some(o) => format!("{line} ({} of {})", o.nth(), o.of()),
                        None => line,
                    }
                })
                .collect(),
        );
        if let Some((loading, session)) = &self.watching {
            self.log
                .loading
                .lock()
                .unwrap()
                .push(loading.model(*session));
        }
        if self.flag_after.is_some_and(|after| n + 1 >= after) {
            self.log.flag.store(true, Ordering::SeqCst);
        }
        let trouble = self
            .trouble
            .get(&n)
            .or_else(|| self.trouble_in.get(question.current()))
            .or(self
                .down
                .load(Ordering::SeqCst)
                .then_some(&Trouble::Unavailable));
        match trouble {
            Some(Trouble::Stopped) => return Err(DecideError::Stopped),
            Some(Trouble::Failed) => return Err(DecideError::Failed("garbled".into())),
            Some(Trouble::Unavailable) => {
                return Err(DecideError::Unavailable("no server".into()));
            }
            None => {}
        }
        let decisions = question
            .candidates()
            .map(|(_, c)| self.answer(question.current(), c.heard(), c.term()))
            .collect();
        Ok(Decisions::new(question, decisions).unwrap())
    }
}

/// What a fake source gives as the decider.
#[derive(Clone)]
pub(crate) enum Gives {
    /// No decider is set up.
    NotSetUp,
    /// The decider can't be used, for this reason.
    Unavailable(&'static str),
    /// A copy of this fake.
    Fake(Fake),
}

/// Sources that give a fake decider and the packs given.
#[derive(Clone)]
pub(crate) struct FakeSources {
    /// The decider each run gets.
    pub(crate) gives: Gives,
    /// The installed packs.
    pub(crate) packs: Vec<Pack>,
    /// Whether the pre-check runs.
    pub(crate) precheck: super::Precheck,
}

/// What the fake decider is recorded as.
pub(crate) fn fake_by() -> DecidedBy {
    DecidedBy {
        name: "fake".to_owned(),
        model: "as-scripted".to_owned(),
        place: Place::Local,
    }
}

impl Sources for FakeSources {
    /// The same decider whichever is chosen.
    fn decider(&self, _chosen: ChosenDecider) -> Setup {
        match &self.gives {
            Gives::NotSetUp => Setup::NotSetUp,
            Gives::Unavailable(why) => Setup::Unavailable((*why).to_owned()),
            Gives::Fake(fake) => Setup::Ready(Box::new(fake.clone()), fake_by()),
        }
    }

    /// No session kept a choice: each test records its packs itself.
    fn chosen(&self, _session: SessionId) -> Result<Option<SessionChoice>, String> {
        Ok(None)
    }

    fn packs(&self) -> Result<Vec<Pack>, String> {
        Ok(self.packs.clone())
    }

    fn precheck(&self) -> super::Precheck {
        self.precheck
    }
}

/// Clean-up with no decider set up and no packs: its jobs wait.
pub(crate) fn idle() -> super::CleanUp {
    let sources = FakeSources {
        gives: Gives::NotSetUp,
        packs: Vec::new(),
        precheck: super::Precheck::Off,
    };
    super::CleanUp::new(
        Box::new(sources),
        nota_core::SampleRate::SPEECH,
        Loading::default(),
    )
}
