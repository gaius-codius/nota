//! Which clean-up runs have a local decider loading its model, so the
//! Processing screen can say `starting <model> …` in place of the step's
//! counts.
//!
//! A local decider loads its model when it's asked its first question
//! ([`nota_llm::local::LocalDecider`] starts its server then), and that
//! can take a while; neither the job's state nor the store says so. So a
//! run wraps its local decider in [`Announced`], which notes the model in
//! the shared [`Loading`] while that first question is asked, and takes it
//! out when the question returns, however it returns.
//!
//! The note covers the whole first question, so it stays for the first
//! answer's few seconds after the model has loaded. It covers only the
//! first: when a later question finds the server down, the local decider
//! starts and loads another, and the step shows its counts meanwhile
//! (a follow-up asks the decider itself to say when it loads).
//!
//! [`Loading`] lives in this nota only: a clean-up run by another nota on
//! the same library shows its counts while its decider loads.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use nota_core::SessionId;
use nota_core::decide::{DecideError, Decider, Decisions, Place, Question};

/// The local deciders loading for clean-up runs now, by session: shared by
/// the runner, which notes them, and Processing, which reads them.
#[derive(Debug, Clone, Default)]
pub(crate) struct Loading(Arc<Mutex<BTreeMap<SessionId, String>>>);

impl Loading {
    /// The model `session`'s clean-up decider is loading, if it is.
    pub(crate) fn model(&self, session: SessionId) -> Option<String> {
        self.held().get(&session).cloned()
    }

    /// Notes that `session`'s decider is loading `model`, until the
    /// returned value is dropped.
    pub(crate) fn begin(&self, session: SessionId, model: String) -> Begun {
        self.held().insert(session, model);
        Begun {
            loading: self.clone(),
            session,
        }
    }

    /// The map, even after a thread panicked holding it: each change is
    /// one insert or remove, so it's never left half made.
    fn held(&self) -> MutexGuard<'_, BTreeMap<SessionId, String>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// A decider noted as loading, until this is dropped.
#[must_use = "the note goes when this is dropped"]
pub(crate) struct Begun {
    /// Where it's noted.
    loading: Loading,
    /// The session whose decider it is.
    session: SessionId,
}

impl Drop for Begun {
    fn drop(&mut self) {
        self.loading.held().remove(&self.session);
    }
}

/// A decider that notes in [`Loading`] while its first question is asked,
/// if it's a local one: that's when a local decider loads its model.
pub(crate) struct Announced {
    /// The decider asked.
    decider: Box<dyn Decider + Send>,
    /// Where to note it, the session and the model, until the first
    /// question has been asked.
    first: Option<(Loading, SessionId, String)>,
}

impl Announced {
    /// `decider`, of `session`'s clean-up run, noting `model` in `loading`
    /// while its first question is asked, if it runs here
    /// ([`Place::Local`]); a remote one loads nothing of nota's, so it's
    /// never noted.
    pub(crate) fn new(
        decider: Box<dyn Decider + Send>,
        loading: &Loading,
        session: SessionId,
        model: &str,
    ) -> Self {
        let first =
            (decider.place() == Place::Local).then(|| (loading.clone(), session, model.to_owned()));
        Self { decider, first }
    }
}

impl Decider for Announced {
    fn place(&self) -> Place {
        self.decider.place()
    }

    fn decide(
        &mut self,
        question: &Question,
        stop: &dyn Fn() -> bool,
    ) -> Result<Decisions, DecideError> {
        // Held across the question, so the note goes however it returns:
        // an answer, a failure or a stop.
        let _begun = self
            .first
            .take()
            .map(|(loading, session, model)| loading.begin(session, model));
        self.decider.decide(question, stop)
    }
}

#[cfg(test)]
mod tests;
