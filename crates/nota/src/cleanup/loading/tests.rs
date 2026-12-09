use std::sync::Mutex;

use nota_core::decide::{Answer, Candidate, Decision};

use super::*;

const SESSION: SessionId = SessionId::new(7);

/// A decider that notes what [`Loading`] says for [`SESSION`] each time
/// it's asked, then ends the question as `ends` says.
struct Probe {
    /// Where the run notes a loading decider.
    loading: Loading,
    /// Where it runs.
    place: Place,
    /// What each question returns: an answer, or this error.
    ends: fn() -> Option<DecideError>,
    /// What `loading` said at each question.
    seen: Arc<Mutex<Vec<Option<String>>>>,
}

impl Decider for Probe {
    fn place(&self) -> Place {
        self.place
    }

    fn decide(
        &mut self,
        question: &Question,
        _stop: &dyn Fn() -> bool,
    ) -> Result<Decisions, DecideError> {
        self.seen.lock().unwrap().push(self.loading.model(SESSION));
        if let Some(e) = (self.ends)() {
            return Err(e);
        }
        let no = Decision {
            answer: Answer::No,
            yes: None,
        };
        Ok(Decisions::new(question, vec![no]).unwrap())
    }
}

fn question() -> Question {
    let candidate = Candidate::new("dose".into(), "doses".into(), None).unwrap();
    Question::new(None, "a dose".into(), vec![candidate]).unwrap()
}

/// `Announced` around a probe at `place` whose questions end as `ends`
/// says, with what the probe saw.
fn announced(
    loading: &Loading,
    place: Place,
    ends: fn() -> Option<DecideError>,
) -> (Announced, Arc<Mutex<Vec<Option<String>>>>) {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let probe = Probe {
        loading: loading.clone(),
        place,
        ends,
        seen: Arc::clone(&seen),
    };
    (
        Announced::new(Box::new(probe), loading, SESSION, "qwen 4b"),
        seen,
    )
}

/// A local decider is noted as loading while its first question is asked
/// and not after: later questions find it loaded.
#[test]
fn a_local_decider_loads_during_its_first_question_only() {
    let loading = Loading::default();
    let (mut decider, seen) = announced(&loading, Place::Local, || None);
    // Two questions: the first loads the model, the second doesn't.
    for _ in 0..2 {
        decider.decide(&question(), &|| false).unwrap();
    }
    assert_eq!(*seen.lock().unwrap(), [Some("qwen 4b".to_owned()), None]);
    assert_eq!(loading.model(SESSION), None);
}

/// A first question that fails or is stopped takes the note away too, so
/// the screen doesn't say it's starting after the run has gone.
#[test]
fn a_first_question_that_ends_short_takes_the_note_away() {
    for ends in [
        || Some(DecideError::Stopped),
        || Some(DecideError::Unavailable("no server".into())),
    ] {
        let loading = Loading::default();
        let (mut decider, seen) = announced(&loading, Place::Local, ends);
        // The note is there while the question is asked.
        assert!(decider.decide(&question(), &|| false).is_err());
        assert_eq!(*seen.lock().unwrap(), [Some("qwen 4b".to_owned())]);
        assert_eq!(loading.model(SESSION), None);
    }
}

/// A cloud decider loads nothing of nota's, so it's never noted.
#[test]
fn a_cloud_decider_is_never_noted_as_loading() {
    let loading = Loading::default();
    let (mut decider, seen) = announced(&loading, Place::Cloud, || None);
    // Its first question is where a local one would be noted.
    decider.decide(&question(), &|| false).unwrap();
    assert_eq!(*seen.lock().unwrap(), [None]);
}

/// A note is the session's own: another session's run finds nothing.
#[test]
fn a_note_is_kept_by_session() {
    let loading = Loading::default();
    // Noted for one session while another is looked up.
    let begun = loading.begin(SESSION, "qwen 4b".into());
    assert_eq!(loading.model(SessionId::new(8)), None);
    assert_eq!(loading.model(SESSION), Some("qwen 4b".to_owned()));
    drop(begun);
    assert_eq!(loading.model(SESSION), None);
}
