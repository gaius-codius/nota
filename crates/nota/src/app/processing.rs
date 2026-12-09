//! Bridges the saved post-stop jobs and heard text to Processing.

use super::{
    Arc, BoxError, Clock, Duration, InputThread, Library, QuitSignals, RunError, Screen, SessionId,
    SessionTime, Theme, mpsc,
};
use nota_recorder::fs::StdFs;
use nota_recorder::segment::needs_salvage;
use nota_recorder::session::SessionDir;
use nota_store::{
    ChunkKey, FinalLine, Job, JobKind, JobState, Outcome, RevisionNumber, SessionState, StoreError,
    TrackKind, Wait,
};
use nota_tui::{
    FixCounts, Processing, ProcessingAction, ProcessingFailure, ProcessingJob, ProcessingState,
    ProcessingWait,
};
use std::collections::BTreeSet;
use std::io;

use crate::cleanup::loading::Loading;

/// How often Processing reads the session again.
const REFRESH: Duration = Duration::from_secs(1);

/// The speech engines named on Processing's bottom border.
pub(super) enum EngineLine {
    /// The configured engine and model.
    Configured(
        /// The engine and model names shown on the page.
        String,
    ),
    /// No speech engine can be used.
    Unavailable,
}

impl EngineLine {
    /// The words shown when no final text names an engine yet.
    fn label(&self) -> &str {
        match self {
            Self::Configured(label) => label,
            Self::Unavailable => "speech engine unavailable",
        }
    }
}

/// What Processing shows beside the library's record: the speech engines
/// configured, and the clean-up deciders loading in this nota.
pub(super) struct Engines {
    /// The speech engines named on the bottom border.
    pub(super) line: EngineLine,
    /// The local deciders loading for clean-up now, by session.
    pub(super) loading: Loading,
}

/// Opens a session on Processing until it asks for another page.
pub(super) fn show(
    screen: &mut Screen,
    library: &Library,
    id: SessionId,
    engines: &Engines,
    theme: Theme,
    clock: &Arc<dyn Clock>,
    quit: &QuitSignals,
) -> Result<ProcessingAction, BoxError> {
    let mut page = Processing::new(
        format!("session {}", id.get()),
        engines.line.label().into(),
        theme,
    );
    let mut data = Data {
        library,
        id,
        engines,
        clock,
        at: None,
    };
    data.refresh(&mut page);
    let (ui, events) = mpsc::channel();
    quit.show_home(Some(ui.clone()));
    let ran = if quit.asked() {
        Ok(ProcessingAction::Quit)
    } else {
        run(screen, &mut page, &mut data, ui, &events, clock)
    };
    quit.show_home(None);
    ran
}

/// Runs the page with input timed by the app clock.
fn run(
    screen: &mut Screen,
    page: &mut Processing,
    data: &mut Data<'_>,
    ui: mpsc::Sender<nota_tui::Event>,
    events: &mpsc::Receiver<nota_tui::Event>,
    clock: &Arc<dyn Clock>,
) -> Result<ProcessingAction, BoxError> {
    let input = InputThread::spawn(ui, Arc::clone(clock))?;
    let ran = screen.clear().map_err(RunError::Terminal).and_then(|()| {
        nota_tui::run_processing(screen.terminal(), page, events, &mut |page| {
            data.refresh(page);
        })
    });
    let _ = input.stop();
    match ran {
        Ok(action) => Ok(action),
        Err(RunError::Terminal(e)) => Err(format!("the screen failed: {e}").into()),
        Err(RunError::InputLost(kind)) => Err(format!("the keyboard was lost: {kind}").into()),
        Err(RunError::CommandsClosed(_)) => Ok(ProcessingAction::Quit),
    }
}

/// The library values shown on Processing.
struct SessionView {
    /// The session's title.
    title: String,
    /// Its saved recording and the jobs that follow it.
    jobs: Vec<ProcessingJob>,
    /// The heard text, or final text if none was heard live.
    transcript: Vec<String>,
}

/// Reads one session again while Processing is open.
struct Data<'a> {
    /// The library holding this session.
    library: &'a Library,
    /// The session being shown.
    id: SessionId,
    /// The engines to name before final text is available, and the
    /// deciders loading.
    engines: &'a Engines,
    /// The app's clock.
    clock: &'a Arc<dyn Clock>,
    /// When the library was last read.
    at: Option<SessionTime>,
}

impl Data<'_> {
    /// Reads the session when due, keeping the page usable if reading fails.
    fn refresh(&mut self, page: &mut Processing) {
        let now = self.clock.now();
        page.tick(now);
        if self
            .at
            .is_some_and(|at| now.checked_duration_since(at).unwrap_or_default() < REFRESH)
        {
            return;
        }
        self.at = Some(now);
        match self.read() {
            Ok(view) => {
                page.set_title(view.title);
                page.set_jobs(view.jobs);
                page.set_transcript(view.transcript);
                page.set_notice(None);
            }
            Err(e) => page.set_notice(Some(format!("the session couldn't be read: {e}"))),
        }
    }

    /// Reads the title, steps and words for this session.
    fn read(&self) -> Result<SessionView, StoreError> {
        self.library.db().with(|db| {
            let session = db.session(self.id)?.ok_or(StoreError::NoSession(self.id))?;
            let final_text = match db.revision(self.id, RevisionNumber::FINAL) {
                Ok(lines) => lines,
                // There's no final text until the pass stores its first.
                Err(StoreError::NoRevision(..)) => Vec::new(),
                Err(e) => return Err(e),
            };
            // The count is a side note: a record that can't be read leaves
            // its line out rather than keep the page from the session.
            let not_boosted = db
                .hotword_left_out(self.id)
                .ok()
                .flatten()
                .map_or(0, |left_out| left_out.terms().len());
            // So are the packs' names: unreadable, they're left off.
            let packs = db
                .session_packs(self.id)
                .map(|packs| packs.into_iter().map(|pack| pack.name).collect())
                .unwrap_or_default();
            let heard = db
                .utterances(self.id)?
                .into_iter()
                .map(|text| text.heard.utterance.into_text())
                .collect();
            Ok(SessionView {
                title: session
                    .title
                    .unwrap_or_else(|| format!("session {}", self.id.get())),
                jobs: self.steps(
                    session.state,
                    db.session_jobs(self.id)?,
                    &final_text,
                    &CleanUpView::of(db.proposals(self.id), not_boosted, packs),
                ),
                transcript: transcript(heard, &final_text, &db.tracks(self.id)?),
            })
        })
    }

    /// Whether the recording has stopped and all its audio is saved.
    fn saved(&self, state: SessionState) -> ProcessingState {
        if state == SessionState::Recording {
            return waiting(ProcessingWait::Recording);
        }
        let paths = self.library.session(self.id);
        let dir = SessionDir::new(self.id, StdFs, &paths.audio());
        match needs_salvage(&dir) {
            Ok(false) => ProcessingState::Done,
            Err(e) if e.kind() == io::ErrorKind::NotFound => ProcessingState::Done,
            Ok(true) => waiting(ProcessingWait::AudioSaving),
            Err(e) => waiting(ProcessingWait::AudioUnchecked(e.to_string())),
        }
    }

    /// The saved recording followed by its queued work.
    fn steps(
        &self,
        state: SessionState,
        jobs: Vec<Job>,
        final_text: &[FinalLine],
        clean_up: &CleanUpView,
    ) -> Vec<ProcessingJob> {
        let mut steps = vec![ProcessingJob {
            name: "Recording saved".into(),
            engine: "nota".into(),
            state: self.saved(state),
            note: None,
            counts: None,
        }];
        let engine = final_text
            .first()
            .map(|line| &line.heard.heard_by)
            .map(|by| format!("{} · {}", by.engine, by.model));
        let engine = engine
            .as_deref()
            .unwrap_or_else(|| self.engines.line.label());
        let hotword = jobs
            .iter()
            .find(|job| job.kind == JobKind::HotwordPass)
            .map(|job| job.state.clone());
        steps.extend(jobs.into_iter().map(|job| match job.kind {
            // The hotword pass runs the same speech engine, boosted.
            JobKind::FinalPass | JobKind::HotwordPass => step(job, engine, None),
            JobKind::CleanUp => {
                let missing = missing_note(&job.state, hotword.as_ref());
                let notes: Vec<String> = missing.into_iter().chain(clean_up.note.clone()).collect();
                let note = (!notes.is_empty()).then(|| notes.join("; "));
                let step = step(job, &clean_up.decider, note);
                ProcessingJob {
                    state: self.starting(step.state),
                    counts: clean_up.counts.clone(),
                    ..step
                }
            }
        }));
        steps
    }

    /// Clean-up's `state`, or that it's starting its decider if it's
    /// running, or retrying, while this nota notes the decider loading. A
    /// retry keeps its reason, shown under the loading line.
    fn starting(&self, state: ProcessingState) -> ProcessingState {
        match (state, self.engines.loading.model(self.id)) {
            (ProcessingState::Running { progress }, Some(model)) => ProcessingState::Starting {
                progress,
                decider: shown_model(&model),
                last_try: None,
            },
            (ProcessingState::Retrying { progress, reason }, Some(model)) => {
                ProcessingState::Starting {
                    progress,
                    decider: shown_model(&model),
                    last_try: Some(reason),
                }
            }
            (state, _) => state,
        }
    }
}

/// What the clean-up step shows from the session's proposals.
struct CleanUpView {
    /// The decider named on the step: the one the newest proposal was
    /// decided by, marked ☁ if it's in the cloud, so a decider changed
    /// between runs shows from its first proposal, or just "decider"
    /// before there are any (or if they can't be read).
    decider: String,
    /// How many chunks clean-up gave up on, in words, if any.
    note: Option<String>,
    /// The fixes and cards so far, and the terms not boosted; none if
    /// the proposals can't be read, rather than counts of nothing.
    counts: Option<FixCounts>,
}

impl CleanUpView {
    /// The view of the session's `proposals`, with `not_boosted` of its
    /// terms left unboosted by the hotword pass, and the names of its
    /// `packs`.
    fn of(
        proposals: Result<Vec<nota_store::Proposal>, StoreError>,
        not_boosted: usize,
        packs: Vec<String>,
    ) -> Self {
        let read = proposals.is_ok();
        let proposals = proposals.unwrap_or_default();
        let decider = proposals.last().map_or_else(
            || "decider".to_owned(),
            |p| {
                let by = &p.proposed.decided_by;
                format!("{} · {}{}", by.name, by.model, cloud_mark(by.place))
            },
        );
        // A chunk's candidates are given up on together, so count chunks,
        // not candidates.
        let given_up: BTreeSet<ChunkKey> = proposals
            .iter()
            .filter(|p| p.decided.gave_up())
            .map(|p| p.proposed.chunk)
            .collect();
        // A fix counts from when its chunk is committed, before the run's
        // end writes its revision; a card only once the run's end places
        // it, and until the user reviews it.
        let fixed = proposals
            .iter()
            .filter(|p| matches!(p.outcome, Outcome::Applied(_)))
            .count();
        let to_check = proposals
            .iter()
            .filter(|p| p.outcome == Outcome::Card && !p.reviewed())
            .count();
        Self {
            decider,
            note: given_up_note(given_up.len()),
            counts: read.then_some(FixCounts {
                fixed,
                to_check,
                not_boosted,
                decider: proposals.last().map(|p| {
                    let by = &p.proposed.decided_by;
                    format!("{}{}", shown_model(&by.model), cloud_mark(by.place))
                }),
                packs,
            }),
        }
    }
}

/// The mark after a decider's name if it's in the cloud, as Setup and
/// Home mark it, so a decider that sends the transcript away is never
/// named unmarked; nothing for a local one.
fn cloud_mark(place: nota_core::decide::Place) -> &'static str {
    match place {
        nota_core::decide::Place::Cloud => " ☁",
        nota_core::decide::Place::Local => "",
    }
}

/// `model` as the clean-up step names it: the local decider's models are
/// named by their file, so without the `.gguf` every one ends in.
fn shown_model(model: &str) -> String {
    model.strip_suffix(".gguf").unwrap_or(model).to_owned()
}

/// What the clean-up step says of `chunks` given up on, if any.
fn given_up_note(chunks: usize) -> Option<String> {
    match chunks {
        0 => None,
        1 => Some("1 chunk left unfixed: the decider kept failing on it".to_owned()),
        n => Some(format!(
            "{n} chunks left unfixed: the decider kept failing on them"
        )),
    }
}

/// What the clean-up step says of the hotword pass's candidates, from
/// clean-up's `state` and the hotword pass's (none for a session from
/// before the pass): nothing unless clean-up has run, or is running,
/// while the pass isn't done. A failed pass's candidates never come; one
/// whose engine keeps failing (clean-up went on without it) may still
/// finish, and clean-up then runs again with them.
fn missing_note(state: &JobState, hotword: Option<&JobState>) -> Option<String> {
    let started = matches!(
        state,
        JobState::Done | JobState::Running | JobState::Retrying(_)
    );
    match hotword? {
        _ if !started => None,
        JobState::Done => None,
        JobState::Failed(_) => Some("terms not heard again: that step failed".to_owned()),
        _ => Some("terms not heard again yet: added if that step ends".to_owned()),
    }
}

/// A step that cannot run yet, with no progress to show.
fn waiting(reason: ProcessingWait) -> ProcessingState {
    ProcessingState::Waiting {
        reason,
        progress: 0,
    }
}

/// The heard text, in session order, or if nothing was heard live the final
/// pass's text, as revision 0 gives it: in session order across tracks,
/// with chunks it can't place in time after the rest. Each run of one
/// track's text is headed by the track's name, since the tracks
/// interleave. Audio the engine couldn't transcribe has no line.
fn transcript(
    heard: Vec<String>,
    final_text: &[FinalLine],
    tracks: &[nota_store::Track],
) -> Vec<String> {
    if !heard.is_empty() {
        return heard;
    }
    let mut lines = Vec::new();
    let mut previous = None;
    for line in final_text {
        let Some(words) = &line.text else {
            continue;
        };
        let track = line.heard.track;
        if previous != Some(track) {
            lines.push(format!("{} · final pass", track_name(track, tracks)));
            previous = Some(track);
        }
        lines.push(words.clone());
    }
    lines
}

/// The track name beside final words, or its number if it is unknown.
fn track_name(id: nota_core::TrackId, tracks: &[nota_store::Track]) -> String {
    tracks.iter().find(|track| track.track == id).map_or_else(
        || format!("Track {}", id.get()),
        |track| match track.kind {
            TrackKind::Microphone => "Microphone".into(),
            TrackKind::System => "System audio".into(),
        },
    )
}

/// What a job of `kind` waiting for `wait` waits for, as Processing says
/// it, with the reason the last engine failed for, if one did. Clean-up's
/// engine is its decider, so it never waits for a speech engine.
fn wait_reason(kind: JobKind, wait: Option<Wait>, failed: Option<String>) -> ProcessingWait {
    let decider = kind == JobKind::CleanUp;
    match (wait, failed) {
        (_, Some(reason)) if decider => ProcessingWait::DeciderDown(reason),
        (_, Some(reason)) => ProcessingWait::EngineDown(reason),
        (Some(Wait::Engine), None) if decider => ProcessingWait::WorkingDecider,
        (Some(Wait::Engine), None) => ProcessingWait::Engine,
        (Some(Wait::Audio), None) => ProcessingWait::Audio,
        (Some(Wait::Space), None) => ProcessingWait::Space,
        (Some(Wait::Decider), None) => ProcessingWait::Decider,
        (Some(Wait::FinalText), None) => ProcessingWait::FinalText,
        (Some(Wait::HotwordText), None) => ProcessingWait::HotwordText,
        (None, None) => ProcessingWait::Queued,
    }
}

/// A stored job as one Processing step, by `engine`, with `note` under it.
fn step(job: Job, engine: &str, note: Option<String>) -> ProcessingJob {
    let progress = progress(job.progress);
    let state = match job.state {
        JobState::Waiting(wait) => ProcessingState::Waiting {
            reason: wait_reason(job.kind, wait, None),
            progress,
        },
        JobState::EngineDown(reason) => ProcessingState::Waiting {
            reason: wait_reason(job.kind, Some(Wait::Engine), Some(reason)),
            progress,
        },
        JobState::Running => ProcessingState::Running { progress },
        JobState::Retrying(reason) => ProcessingState::Retrying { progress, reason },
        JobState::Done => ProcessingState::Done,
        JobState::Failed(reason) => ProcessingState::Failed {
            reason: ProcessingFailure::new(reason),
            progress,
        },
    };
    ProcessingJob {
        name: match job.kind {
            JobKind::FinalPass => "Final transcript",
            JobKind::HotwordPass => "Hearing terms again",
            JobKind::CleanUp => "Fixing terms",
        }
        .into(),
        engine: engine.into(),
        state,
        note,
        counts: None,
    }
}

/// The completed fraction in percent, limited to 100.
fn progress(progress: nota_store::Progress) -> u8 {
    if progress.total == 0 {
        return 0;
    }
    u8::try_from((u128::from(progress.done) * 100 / u128::from(progress.total)).min(100))
        .unwrap_or(100)
}

#[cfg(test)]
mod tests {
    use super::*;
    use nota_core::{
        Drift, EpochAnchor, EpochId, FakeClock, SampleCount, SampleIndex, SampleRange, SampleRate,
        TrackId, Utterance,
    };
    use nota_recorder::fs::Fs as _;
    use nota_store::{
        FinalText, Heard, HeardBy, JobEnd, NewProposal, NewSession, Progress, SegmentRow,
        Sha256Digest, Track,
    };

    const MIC: TrackId = TrackId::new(0);
    const SYSTEM: TrackId = TrackId::new(1);

    /// A library with one session, kept until each test ends.
    struct Fixture {
        /// The directory kept while its library is open.
        _dir: crate::app::tests::TestDir,
        /// The library being read.
        library: Library,
        /// The session being shown.
        id: SessionId,
        /// Where a clean-up run in this nota would note its decider
        /// loading.
        loading: Loading,
    }

    impl Fixture {
        fn new(name: &str) -> Self {
            Self::create(name, Vec::new())
        }

        /// A session recorded on the microphone and system tracks.
        fn with_tracks(name: &str) -> Self {
            Self::create(name, tracks())
        }

        /// A session titled "Joinery" with `tracks`.
        fn create(name: &str, tracks: Vec<Track>) -> Self {
            let dir = crate::app::tests::TestDir::new(name);
            let library = Library::open(&dir.0).unwrap();
            let paths = library.create().unwrap();
            library
                .db()
                .with(|db| {
                    db.create_session(&NewSession {
                        title: Some("Joinery".into()),
                        tracks,
                        ..NewSession::bare(paths.id)
                    })
                })
                .unwrap();
            Self {
                _dir: dir,
                library,
                id: paths.id,
                loading: Loading::default(),
            }
        }

        fn read(&self) -> SessionView {
            let clock: Arc<dyn Clock> = Arc::new(FakeClock::new(SessionTime::ZERO));
            Data {
                library: &self.library,
                id: self.id,
                engines: &Engines {
                    line: EngineLine::Configured("parakeet".into()),
                    loading: self.loading.clone(),
                },
                clock: &clock,
                at: None,
            }
            .read()
            .unwrap()
        }

        fn finish(&self) -> nota_store::JobId {
            self.library
                .db()
                .with(|db| {
                    db.finish_recording(self.id, None)?;
                    Ok(db.session_jobs(self.id)?.remove(0).id)
                })
                .unwrap()
        }

        fn heard(&self) {
            self.library
                .db()
                .with(|db| {
                    db.add_utterance(
                        self.id,
                        &Heard {
                            utterance: Utterance::new(
                                TrackId::new(0),
                                SessionTime::ZERO,
                                SessionTime::from_nanos(1),
                                "Keep the board flat.".into(),
                            )
                            .unwrap(),
                            engine: "test".into(),
                            model: "test".into(),
                            words: vec![],
                        },
                    )
                })
                .unwrap();
        }

        fn final_text(&self) {
            self.library
                .db()
                .with(|db| {
                    db.add_final_text(
                        self.id,
                        TrackId::new(0),
                        SampleIndex::new(100),
                        &[text(TrackId::new(0), SampleIndex::ZERO, "Final words.")],
                    )
                })
                .unwrap();
        }
    }

    fn text(track: TrackId, start: SampleIndex, words: &str) -> FinalText {
        FinalText {
            track,
            range: SampleRange::new(start, start.checked_add(SampleCount::new(100)).unwrap())
                .unwrap(),
            text: Some(words.into()),
            words: vec![],
            heard_by: HeardBy {
                engine: "stored-engine".into(),
                model: "stored-model".into(),
            },
        }
    }

    /// Processing reads the title saved in the library.
    #[test]
    fn session_title_is_read_from_the_library() {
        // A named session gives the screen a title to read.
        let fixture = Fixture::new("session_title_is_read_from_the_library");
        assert_eq!(fixture.read().title, "Joinery");
    }

    /// Heard text can be read while the final pass waits.
    #[test]
    fn heard_text_is_readable_before_the_pass() {
        let fixture = Fixture::new("heard_text_is_readable_before_the_pass");
        // Stopping queues a pass, but the live words are already there.
        fixture.heard();
        fixture.finish();
        assert_eq!(fixture.read().transcript, ["Keep the board flat."]);
    }

    /// A queued job keeps its waiting reason as a value.
    #[test]
    fn queued_job_has_a_typed_waiting_reason() {
        let fixture = Fixture::new("queued_job_has_a_typed_waiting_reason");
        // A stop queues the pass without starting it.
        fixture.finish();
        assert_eq!(
            fixture.read().jobs[1].state,
            ProcessingState::Waiting {
                reason: ProcessingWait::Queued,
                progress: 0
            }
        );
    }

    /// A running job shows the fraction reported by the worker.
    #[test]
    fn running_job_shows_its_progress() {
        let fixture = Fixture::new("running_job_shows_its_progress");
        let job = fixture.finish();
        // The worker has finished two of its five parts.
        fixture
            .library
            .db()
            .with(|db| {
                db.start_job(job)?;
                db.job_progress(job, Progress { done: 2, total: 5 })
            })
            .unwrap();
        assert_eq!(
            fixture.read().jobs[1].state,
            ProcessingState::Running { progress: 40 }
        );
    }

    /// A completed job shows Done on the next read.
    #[test]
    fn completed_job_shows_done() {
        let fixture = Fixture::new("completed_job_shows_done");
        let job = fixture.finish();
        // Starting and finishing the worker follows the job's allowed steps.
        fixture
            .library
            .db()
            .with(|db| {
                db.start_job(job)?;
                db.end_job(job, &JobEnd::Done)
            })
            .unwrap();
        assert_eq!(fixture.read().jobs[1].state, ProcessingState::Done);
    }

    /// Final text names the engine that heard it.
    #[test]
    fn final_text_names_its_stored_engine() {
        let fixture = Fixture::new("final_text_names_its_stored_engine");
        fixture.finish();
        // The final pass may have used a different engine from today's setting.
        fixture.final_text();
        assert_eq!(
            fixture.read().jobs[1].engine,
            "stored-engine · stored-model"
        );
    }

    /// The hotword pass is a step of its own after the final transcript,
    /// named for the speech engine it boosts.
    #[test]
    fn the_hotword_pass_is_a_step_naming_the_speech_engine() {
        let fixture = Fixture::new("the_hotword_pass_is_a_step_naming_the_speech_engine");
        fixture.finish();
        fixture.final_text();
        let step = fixture.read().jobs[2].clone();
        assert_eq!(
            (step.name.as_str(), step.engine.as_str()),
            ("Hearing terms again", "stored-engine · stored-model")
        );
    }

    /// The clean-up step names its decider, not the speech engine: the
    /// one its proposals name, or just "decider" before there are any.
    #[test]
    fn the_clean_up_step_names_its_decider() {
        let fixture = Fixture::new("the_clean_up_step_names_its_decider");
        fixture.finish();
        let range = |a, b| SampleRange::new(SampleIndex::new(a), SampleIndex::new(b)).unwrap();
        let mut line = text(TrackId::new(0), SampleIndex::ZERO, "dose");
        line.words = vec![nota_store::FinalWord {
            text: "dose".into(),
            range: range(0, 100),
            log_prob: None,
        }];
        let db = fixture.library.db();
        db.with(|db| {
            db.add_final_text(fixture.id, TrackId::new(0), SampleIndex::new(100), &[line])
        })
        .unwrap();
        let clean_up = |fixture: &Fixture| fixture.read().jobs[3].clone();
        assert_eq!(clean_up(&fixture).name, "Fixing terms");
        assert_eq!(clean_up(&fixture).engine, "decider");
        let words = nota_store::WordSpan::new(0, 0).unwrap();
        let proposal = NewProposal {
            proposed: nota_store::Proposed {
                chunk: ChunkKey {
                    track: TrackId::new(0),
                    start: SampleIndex::ZERO,
                },
                words,
                offered: words,
                heard: "dose".into(),
                term: "doses".into(),
                replacement: "doses".into(),
                origin: nota_store::Origin::Learned,
                found: nota_store::Found::Alias,
                decided_by: nota_store::DecidedBy {
                    name: "llama-server".into(),
                    model: "qwen.gguf".into(),
                    place: nota_core::decide::Place::Local,
                },
                log_prob: None,
                thresholds: String::new(),
            },
            decided: nota_store::Decided::No { yes: None },
        };
        db.with(|db| db.add_proposals(fixture.id, &[proposal]))
            .unwrap();
        assert_eq!(clean_up(&fixture).engine, "llama-server · qwen.gguf");
        // A decision the decider made leaves no note.
        assert_eq!(clean_up(&fixture).note, None);
    }

    /// A decider in the cloud is marked ☁ on the clean-up step, as Setup
    /// and Home mark it, so the step never names it unmarked.
    #[test]
    fn a_cloud_decider_is_marked_on_the_clean_up_step() {
        let fixture = Fixture::new("a_cloud_decider_is_marked_on_the_clean_up_step");
        fixture.finish();
        let mut proposal = proposal_at(0, 0, nota_store::Decided::No { yes: None });
        proposal.proposed.decided_by = nota_store::DecidedBy {
            name: "claude".into(),
            model: "sonnet".into(),
            place: nota_core::decide::Place::Cloud,
        };
        // The proposal's word, which the store wants there first.
        let range = SampleRange::new(SampleIndex::ZERO, SampleIndex::new(100)).unwrap();
        let mut line = text(TrackId::new(0), SampleIndex::ZERO, "dose");
        line.words = vec![nota_store::FinalWord {
            text: "dose".into(),
            range,
            log_prob: None,
        }];
        let db = fixture.library.db();
        db.with(|db| {
            db.add_final_text(fixture.id, TrackId::new(0), SampleIndex::new(100), &[line])
        })
        .unwrap();
        db.with(|db| db.add_proposals(fixture.id, &[proposal]))
            .unwrap();
        let step = &fixture.read().jobs[3];
        assert_eq!(step.engine, "claude · sonnet ☁");
        // The decider the step draws, on its counts line.
        assert_eq!(
            step.counts.as_ref().and_then(|c| c.decider.as_deref()),
            Some("sonnet ☁")
        );
    }

    /// A proposal on the word at `position` of the chunk at `start`,
    /// decided as `decided`.
    fn proposal_at(start: u64, position: u32, decided: nota_store::Decided) -> NewProposal {
        let words = nota_store::WordSpan::new(position, position).unwrap();
        NewProposal {
            proposed: nota_store::Proposed {
                chunk: ChunkKey {
                    track: TrackId::new(0),
                    start: SampleIndex::new(start),
                },
                words,
                offered: words,
                heard: "dose".into(),
                term: "doses".into(),
                replacement: "doses".into(),
                origin: nota_store::Origin::Learned,
                found: nota_store::Found::Alias,
                decided_by: nota_store::DecidedBy {
                    name: "llama-server".into(),
                    model: "qwen.gguf".into(),
                    place: nota_core::decide::Place::Local,
                },
                log_prob: None,
                thresholds: String::new(),
            },
            decided,
        }
    }

    /// Acceptance (#278): the clean-up step says how many chunks it gave
    /// up on, counting each chunk once however many candidates it had.
    #[test]
    fn the_clean_up_step_counts_the_chunks_given_up_on() {
        let fixture = Fixture::new("the_clean_up_step_counts_the_chunks_given_up_on");
        fixture.finish();
        let range = |a, b| SampleRange::new(SampleIndex::new(a), SampleIndex::new(b)).unwrap();
        // Two chunks of two words each.
        let lines: Vec<FinalText> = [0, 100]
            .into_iter()
            .map(|start| {
                let mut line = text(TrackId::new(0), SampleIndex::new(start), "dose dose");
                line.words = [(start, start + 50), (start + 50, start + 100)]
                    .into_iter()
                    .map(|(a, b)| nota_store::FinalWord {
                        text: "dose".into(),
                        range: range(a, b),
                        log_prob: None,
                    })
                    .collect();
                line
            })
            .collect();
        let db = fixture.library.db();
        db.with(|db| db.add_final_text(fixture.id, TrackId::new(0), SampleIndex::new(200), &lines))
            .unwrap();
        let note = |fixture: &Fixture| fixture.read().jobs[3].note.clone();
        let gave_up = || nota_store::Decided::GaveUp("no server".into());
        // One chunk given up on, with both its candidates.
        db.with(|db| {
            db.add_proposals(
                fixture.id,
                &[proposal_at(0, 0, gave_up()), proposal_at(0, 1, gave_up())],
            )
        })
        .unwrap();
        assert_eq!(
            note(&fixture).as_deref(),
            Some("1 chunk left unfixed: the decider kept failing on it")
        );
        // A second, beside a candidate with an unreadable answer, which
        // isn't given up on.
        db.with(|db| {
            db.add_proposals(
                fixture.id,
                &[
                    proposal_at(100, 0, nota_store::Decided::NoAnswer("garbled".into())),
                    proposal_at(100, 1, gave_up()),
                ],
            )
        })
        .unwrap();
        assert_eq!(
            note(&fixture).as_deref(),
            Some("2 chunks left unfixed: the decider kept failing on them")
        );
    }

    /// Ends `fixture`'s session's job of `kind` as `end`.
    fn end(fixture: &Fixture, kind: JobKind, end: &JobEnd) {
        let db = fixture.library.db();
        let jobs = db.with(|db| db.session_jobs(fixture.id)).unwrap();
        let id = jobs.into_iter().find(|j| j.kind == kind).unwrap().id;
        db.with(|db| db.end_job(id, end)).unwrap();
    }

    /// Acceptance (#297): once clean-up has gone on without a hotword pass
    /// whose engine keeps failing, its step says the pass's candidates are
    /// missing and may still come; once the pass finishes, it says nothing
    /// of them.
    #[test]
    fn the_clean_up_step_says_the_hotword_candidates_are_missing() {
        let fixture = Fixture::new("the_clean_up_step_says_the_hotword_candidates_are_missing");
        fixture.finish();
        let note = |fixture: &Fixture| fixture.read().jobs[3].note.clone();
        end(
            &fixture,
            JobKind::HotwordPass,
            &JobEnd::EngineDown("stalled".into()),
        );
        // Clean-up hasn't run: it's still waiting for the pass.
        assert_eq!(note(&fixture), None);
        end(&fixture, JobKind::CleanUp, &JobEnd::Done);
        assert_eq!(
            note(&fixture).as_deref(),
            Some("terms not heard again yet: added if that step ends")
        );
        // The pass gets through: clean-up runs again with its candidates.
        end(&fixture, JobKind::HotwordPass, &JobEnd::Done);
        end(&fixture, JobKind::CleanUp, &JobEnd::Done);
        assert_eq!(note(&fixture), None);
    }

    /// Acceptance (#306): a clean-up that went on while the hotword pass
    /// waits for an engine this nota hasn't got says the pass's candidates
    /// are missing and may still come.
    #[test]
    fn the_clean_up_step_says_the_hotword_candidates_are_missing_without_an_engine() {
        let fixture = Fixture::new(
            "the_clean_up_step_says_the_hotword_candidates_are_missing_without_an_engine",
        );
        fixture.finish();
        end(
            &fixture,
            JobKind::HotwordPass,
            &JobEnd::Waiting(Some(Wait::Engine)),
        );
        end(&fixture, JobKind::CleanUp, &JobEnd::Done);
        assert_eq!(
            fixture.read().jobs[3].note.as_deref(),
            Some("terms not heard again yet: added if that step ends")
        );
    }

    /// A clean-up that ran after the hotword pass failed says that pass's
    /// candidates are missing, beside the chunks it gave up on.
    #[test]
    fn the_clean_up_step_says_a_failed_hotword_pass_left_it_without() {
        let fixture = Fixture::new("the_clean_up_step_says_a_failed_hotword_pass_left_it_without");
        fixture.finish();
        // A chunk of one word, for the proposal given up on to name.
        let mut line = text(TrackId::new(0), SampleIndex::ZERO, "dose");
        line.words = vec![nota_store::FinalWord {
            text: "dose".into(),
            range: SampleRange::new(SampleIndex::ZERO, SampleIndex::new(100)).unwrap(),
            log_prob: None,
        }];
        let db = fixture.library.db();
        db.with(|db| {
            db.add_final_text(fixture.id, TrackId::new(0), SampleIndex::new(100), &[line])
        })
        .unwrap();
        end(
            &fixture,
            JobKind::HotwordPass,
            &JobEnd::Failed("no beam".into()),
        );
        end(&fixture, JobKind::CleanUp, &JobEnd::Done);
        let gave_up = nota_store::Decided::GaveUp("no server".into());
        db.with(|db| db.add_proposals(fixture.id, &[proposal_at(0, 0, gave_up)]))
            .unwrap();
        assert_eq!(
            fixture.read().jobs[3].note.as_deref(),
            Some(
                "terms not heard again: that step failed; \
                 1 chunk left unfixed: the decider kept failing on it"
            )
        );
    }

    /// The Summary page as drawn from `fixture`'s session, 100 columns
    /// wide so no step's row is cut.
    fn drawn(fixture: &Fixture) -> String {
        use ratatui::Terminal;
        use ratatui::backend::TestBackend;
        let mut page = Processing::new("Joinery".into(), "parakeet".into(), Theme::no_color());
        page.set_jobs(fixture.read().jobs);
        let mut terminal = Terminal::new(TestBackend::new(100, 24)).unwrap();
        terminal.draw(|frame| page.draw(frame)).unwrap();
        terminal.backend().to_string()
    }

    /// Acceptance (#282): a clean-up taken back after nota died, while
    /// its decider's failure was kept, says it waits for the decider, with
    /// the reason, and never for a speech engine.
    #[test]
    fn a_clean_up_taken_back_after_its_decider_failed_waits_for_the_decider() {
        let fixture =
            Fixture::new("a_clean_up_taken_back_after_its_decider_failed_waits_for_the_decider");
        fixture.finish();
        let db = fixture.library.db();
        let jobs = db.with(|db| db.session_jobs(fixture.id)).unwrap();
        let id = jobs
            .into_iter()
            .find(|j| j.kind == JobKind::CleanUp)
            .unwrap()
            .id;
        // The decider failed, the run was tried again, and nota died
        // during that try: the job is taken back keeping the reason.
        db.with(|db| {
            db.start_job(id)?;
            db.end_job(id, &JobEnd::EngineDown("the decider is offline".into()))?;
            db.start_job(id)?;
            db.recover_jobs(3)
        })
        .unwrap();
        let page = drawn(&fixture);
        assert!(page.contains("waiting for the decider"), "{page}");
        assert!(page.contains("last try: the decider is offline"), "{page}");
        assert!(!page.contains("speech engine"), "{page}");
        assert!(!page.contains("engine failed"), "{page}");
    }

    /// A clean-up marked as waiting for an engine waits for its decider;
    /// the final pass, marked the same, still waits for a speech engine.
    #[test]
    fn only_clean_up_waits_for_a_decider_when_it_lacks_an_engine() {
        let fixture = Fixture::new("only_clean_up_waits_for_a_decider_when_it_lacks_an_engine");
        fixture.finish();
        for kind in [JobKind::FinalPass, JobKind::CleanUp] {
            end(&fixture, kind, &JobEnd::Waiting(Some(Wait::Engine)));
        }
        let jobs = fixture.read().jobs;
        let reason = |step: &ProcessingJob| match &step.state {
            ProcessingState::Waiting { reason, .. } => Some(reason.clone()),
            _ => None,
        };
        assert_eq!(reason(&jobs[1]), Some(ProcessingWait::Engine));
        assert_eq!(reason(&jobs[3]), Some(ProcessingWait::WorkingDecider));
    }

    /// A clean-up whose decider failed waits for it with the reason; a
    /// final pass whose engine failed still waits for the engine.
    #[test]
    fn a_failed_decider_is_a_decider_wait_and_a_failed_engine_is_not() {
        let fixture = Fixture::new("a_failed_decider_is_a_decider_wait_and_a_failed_engine_is_not");
        fixture.finish();
        for kind in [JobKind::FinalPass, JobKind::CleanUp] {
            end(&fixture, kind, &JobEnd::EngineDown("down".into()));
        }
        let jobs = fixture.read().jobs;
        let down = |reason: ProcessingWait| ProcessingState::Waiting {
            reason,
            progress: 0,
        };
        assert_eq!(
            jobs[1].state,
            down(ProcessingWait::EngineDown("down".into()))
        );
        assert_eq!(
            jobs[3].state,
            down(ProcessingWait::DeciderDown("down".into()))
        );
    }

    /// Acceptance (#282): the clean-up step counts the fixes applied so
    /// far, before the run's end writes them, and the cards placed that
    /// the user hasn't reviewed; the other steps have no counts.
    #[test]
    fn the_clean_up_step_counts_its_fixes_and_cards_so_far() {
        let fixture = Fixture::new("the_clean_up_step_counts_its_fixes_and_cards_so_far");
        fixture.finish();
        let range = |a, b| SampleRange::new(SampleIndex::new(a), SampleIndex::new(b)).unwrap();
        // One chunk of four words, a candidate on each.
        let mut line = text(TrackId::new(0), SampleIndex::ZERO, "dose dose dose dose");
        line.words = (0..4)
            .map(|n| nota_store::FinalWord {
                text: "dose".into(),
                range: range(n * 25, n * 25 + 25),
                log_prob: None,
            })
            .collect();
        let db = fixture.library.db();
        db.with(|db| {
            db.add_final_text(fixture.id, TrackId::new(0), SampleIndex::new(100), &[line])
        })
        .unwrap();
        let refused = || nota_store::Decided::Refused {
            yes: None,
            rule: nota_store::Refusal::Dissimilar,
            similarity: Some(0.5),
        };
        let applied = nota_store::Decided::Applied {
            yes: None,
            similarity: 0.9,
        };
        db.with(|db| {
            db.add_proposals(
                fixture.id,
                &[
                    proposal_at(0, 0, applied),
                    proposal_at(0, 1, refused()),
                    proposal_at(0, 2, refused()),
                    proposal_at(0, 3, refused()),
                ],
            )
        })
        .unwrap();
        let counts = |fixture: &Fixture| fixture.read().jobs[3].counts.clone();
        let so_far = |fixed, to_check| {
            Some(FixCounts {
                fixed,
                to_check,
                not_boosted: 0,
                decider: Some("qwen".into()),
                packs: Vec::new(),
            })
        };
        // Mid-run: the fix is applied, the refused yeses not yet ranked.
        assert_eq!(counts(&fixture), so_far(1, 0));
        let ids: Vec<_> = db
            .with(|db| db.proposals(fixture.id))
            .unwrap()
            .into_iter()
            .map(|p| p.id)
            .collect();
        // The run's end places two cards and leaves one over the cap; the
        // user then reviews one of the cards.
        db.with(|db| {
            db.place_proposals(
                fixture.id,
                &nota_store::Placing {
                    cards: vec![ids[1], ids[2]],
                    over_cap: vec![ids[3]],
                    ..nota_store::Placing::default()
                },
            )?;
            db.review_proposal(ids[1], nota_store::Reviewed::Rejected)
        })
        .unwrap();
        assert_eq!(counts(&fixture), so_far(1, 1));
        assert!(fixture.read().jobs[..3].iter().all(|j| j.counts.is_none()));
    }

    /// Acceptance (#282): the clean-up step carries how many of the
    /// session's terms the hotword pass couldn't boost, none before the
    /// pass has said.
    #[test]
    fn the_clean_up_step_counts_the_terms_not_boosted() {
        let fixture = Fixture::new("the_clean_up_step_counts_the_terms_not_boosted");
        fixture.finish();
        let not_boosted = |fixture: &Fixture| {
            fixture.read().jobs[3]
                .counts
                .as_ref()
                .map(|c| c.not_boosted)
        };
        assert_eq!(not_boosted(&fixture), Some(0));
        // Two of the five terms given couldn't be boosted.
        let left_out = nota_store::hotword_text::LeftOut::new(
            5,
            vec!["ad hoc/term".into(), "unsplittable".into()],
        )
        .unwrap();
        fixture
            .library
            .db()
            .with(|db| db.set_hotword_left_out(fixture.id, &left_out))
            .unwrap();
        assert_eq!(not_boosted(&fixture), Some(2));
    }

    /// The clean-up job of `fixture`'s session.
    fn clean_up_job(fixture: &Fixture) -> nota_store::JobId {
        let jobs = fixture.library.db().with(|db| db.session_jobs(fixture.id));
        let job = jobs
            .unwrap()
            .into_iter()
            .find(|j| j.kind == JobKind::CleanUp);
        job.unwrap().id
    }

    /// Acceptance (#349): while this nota's clean-up run of the session
    /// has its local decider loading, the step is starting that decider,
    /// keeping its progress.
    #[test]
    fn a_running_clean_up_whose_decider_loads_is_starting() {
        let fixture = Fixture::new("a_running_clean_up_whose_decider_loads_is_starting");
        fixture.finish();
        let id = clean_up_job(&fixture);
        let db = fixture.library.db();
        db.with(|db| {
            db.start_job(id)?;
            db.job_progress(id, Progress { done: 2, total: 5 })
        })
        .unwrap();
        // The run has asked its first question, which loads the model.
        let begun = fixture.loading.begin(fixture.id, "qwen-4b.gguf".into());
        assert_eq!(
            fixture.read().jobs[3].state,
            ProcessingState::Starting {
                progress: 40,
                decider: "qwen-4b".into(),
                last_try: None,
            }
        );
        // Once the question returns, the run is plainly running.
        drop(begun);
        assert_eq!(
            fixture.read().jobs[3].state,
            ProcessingState::Running { progress: 40 }
        );
    }

    /// A clean-up retrying after its decider failed is starting its next
    /// decider while that loads, keeping why the last one failed.
    #[test]
    fn a_retrying_clean_up_keeps_its_reason_while_its_decider_loads() {
        let fixture = Fixture::new("a_retrying_clean_up_keeps_its_reason_while_its_decider_loads");
        fixture.finish();
        let id = clean_up_job(&fixture);
        // The last run's decider failed; this run tries again.
        fixture
            .library
            .db()
            .with(|db| {
                db.start_job(id)?;
                db.end_job(id, &JobEnd::EngineDown("the decider is offline".into()))?;
                db.start_job(id)
            })
            .unwrap();
        let _begun = fixture.loading.begin(fixture.id, "qwen 4b".into());
        assert_eq!(
            fixture.read().jobs[3].state,
            ProcessingState::Starting {
                progress: 0,
                decider: "qwen 4b".into(),
                last_try: Some("the decider is offline".into()),
            }
        );
    }

    /// A decider loading for another session leaves this one's clean-up
    /// running.
    #[test]
    fn another_sessions_loading_decider_leaves_this_one_running() {
        let fixture = Fixture::new("another_sessions_loading_decider_leaves_this_one_running");
        fixture.finish();
        let id = clean_up_job(&fixture);
        fixture.library.db().with(|db| db.start_job(id)).unwrap();
        // Noted for a session that isn't the one shown.
        let other = SessionId::new(fixture.id.get() + 1);
        let _begun = fixture.loading.begin(other, "qwen 4b".into());
        assert_eq!(
            fixture.read().jobs[3].state,
            ProcessingState::Running { progress: 0 }
        );
    }

    /// Acceptance (#349): the counts name the decider that made the
    /// session's newest proposal, without its model file's `.gguf`, and the
    /// packs the session chose, in its order.
    #[test]
    fn the_clean_up_counts_name_the_decider_and_the_packs() {
        let fixture = Fixture::new("the_clean_up_counts_name_the_decider_and_the_packs");
        let about = |name: &str| crate::pack::GlossaryAbout {
            name: name.to_owned(),
            version: "1".to_owned(),
            language: "en".to_owned(),
            author: "a tester".to_owned(),
        };
        let packs = ["joinery", "finishes"].map(|name| {
            crate::pack::glossary("dovetail", &about(name))
                .unwrap()
                .pack_ref()
        });
        let db = fixture.library.db();
        db.with(|db| db.record_session_packs(fixture.id, &packs))
            .unwrap();
        fixture.finish();
        let counts = |fixture: &Fixture| fixture.read().jobs[3].counts.clone().unwrap();
        // Before any proposal, no decider is known.
        assert_eq!(counts(&fixture).decider, None);
        assert_eq!(counts(&fixture).packs, ["joinery", "finishes"]);
        let mut line = text(TrackId::new(0), SampleIndex::ZERO, "dose");
        line.words = vec![nota_store::FinalWord {
            text: "dose".into(),
            range: SampleRange::new(SampleIndex::ZERO, SampleIndex::new(100)).unwrap(),
            log_prob: None,
        }];
        db.with(|db| {
            db.add_final_text(fixture.id, TrackId::new(0), SampleIndex::new(100), &[line])?;
            db.add_proposals(
                fixture.id,
                &[proposal_at(0, 0, nota_store::Decided::No { yes: None })],
            )
        })
        .unwrap();
        assert_eq!(counts(&fixture).decider.as_deref(), Some("qwen"));
        // A later run, with another decider set up, names that one.
        let mut later = proposal_at(0, 0, nota_store::Decided::No { yes: None });
        later.proposed.term = "dosage".into();
        later.proposed.decided_by.model = "gemma.gguf".into();
        db.with(|db| db.add_proposals(fixture.id, &[later]))
            .unwrap();
        assert_eq!(counts(&fixture).decider.as_deref(), Some("gemma"));
    }

    /// Final rows do not replace the chronological heard text.
    #[test]
    fn heard_text_stays_after_the_final_pass() {
        let fixture = Fixture::new("heard_text_stays_after_the_final_pass");
        fixture.heard();
        fixture.finish();
        // Different final words make a mistaken replacement visible.
        fixture.final_text();
        assert_eq!(fixture.read().transcript, ["Keep the board flat."]);
    }

    /// The microphone and system tracks, named as the library stores them.
    fn tracks() -> Vec<Track> {
        vec![
            Track {
                track: MIC,
                kind: TrackKind::Microphone,
                source: None,
            },
            Track {
                track: SYSTEM,
                kind: TrackKind::System,
                source: None,
            },
        ]
    }

    /// `track`'s first epoch, from its sample `first`, starting `secs`
    /// seconds into the session.
    fn anchor(first: u64, secs: u64) -> EpochAnchor {
        EpochAnchor {
            id: EpochId::new(0),
            start: SessionTime::from_nanos(secs * 1_000_000_000),
            first_sample: SampleIndex::new(first),
            rate: SampleRate::SPEECH,
            drift: Drift::ZERO,
        }
    }

    /// Publishes `track`'s audio from `a` to `b` in its first epoch.
    fn segment(fixture: &Fixture, track: TrackId, a: u64, b: u64) {
        let row = SegmentRow::new(
            track,
            EpochId::new(0),
            SampleRange::new(SampleIndex::new(a), SampleIndex::new(b)).unwrap(),
            Sha256Digest::new([0; 32]),
        )
        .unwrap();
        fixture
            .library
            .db()
            .with(|db| db.insert_segment(fixture.id, &row))
            .unwrap();
    }

    /// Stores `texts` as `track`'s final text, each 100 samples long.
    fn finals(fixture: &Fixture, track: TrackId, texts: &[(u64, &str)]) {
        let rows: Vec<FinalText> = texts
            .iter()
            .map(|&(start, words)| text(track, SampleIndex::new(start), words))
            .collect();
        fixture
            .library
            .db()
            .with(|db| db.add_final_text(fixture.id, track, SampleIndex::new(100_000), &rows))
            .unwrap();
    }

    /// Acceptance: final-only text from two tracks reads in session order,
    /// the tracks interleaved, each run headed by its track's name.
    #[test]
    fn final_only_text_interleaves_its_tracks_in_session_order() {
        let fixture = Fixture::with_tracks("final_only_text_interleaves");
        // The system track's samples start later on its own clock, so
        // sample order alone would put it first or last, never between.
        for (track, epoch) in [(MIC, anchor(0, 1)), (SYSTEM, anchor(16_000, 2))] {
            fixture
                .library
                .db()
                .with(|db| db.insert_epoch(fixture.id, track, &epoch))
                .unwrap();
        }
        segment(&fixture, MIC, 0, 100_000);
        segment(&fixture, SYSTEM, 16_000, 100_000);
        finals(
            &fixture,
            MIC,
            &[(0, "mark the face side"), (48_000, "now plane it")],
        );
        finals(
            &fixture,
            SYSTEM,
            &[(32_000, "the clip from the last session")],
        );
        assert_eq!(
            fixture.read().transcript,
            [
                "Microphone · final pass",
                "mark the face side",
                "System audio · final pass",
                "the clip from the last session",
                "Microphone · final pass",
                "now plane it",
            ]
        );
    }

    /// Acceptance: a chunk whose epoch has no anchor reads after the timed
    /// ones, though its samples come first.
    #[test]
    fn final_text_without_a_session_time_reads_last() {
        let fixture = Fixture::with_tracks("final_text_without_a_session_time");
        // Only the system track's epoch is anchored.
        fixture
            .library
            .db()
            .with(|db| db.insert_epoch(fixture.id, SYSTEM, &anchor(0, 5)))
            .unwrap();
        segment(&fixture, MIC, 0, 100_000);
        segment(&fixture, SYSTEM, 0, 100_000);
        finals(&fixture, MIC, &[(0, "said first, but untimed")]);
        finals(&fixture, SYSTEM, &[(16_000, "placed in time")]);
        assert_eq!(
            fixture.read().transcript,
            [
                "System audio · final pass",
                "placed in time",
                "Microphone · final pass",
                "said first, but untimed",
            ]
        );
    }

    /// A stopped session the final pass hasn't stored text for yet reads
    /// with no transcript, not as an error.
    #[test]
    fn a_session_without_final_text_reads_empty() {
        let fixture = Fixture::new("a_session_without_final_text_reads_empty");
        // Stopped, so the pass is queued but has stored nothing.
        fixture.finish();
        assert!(fixture.read().transcript.is_empty());
    }

    /// Acceptance: a pass waiting after its engine failed shows why.
    #[test]
    fn an_engine_failure_shows_its_reason_while_waiting() {
        let fixture = Fixture::new("an_engine_failure_shows_its_reason");
        let job = fixture.finish();
        // The pass ran and its engine couldn't start.
        fixture
            .library
            .db()
            .with(|db| {
                db.start_job(job)?;
                db.end_job(job, &JobEnd::EngineDown("couldn't start: gone".into()))
            })
            .unwrap();
        assert_eq!(
            fixture.read().jobs[1].state,
            ProcessingState::Waiting {
                reason: ProcessingWait::EngineDown("couldn't start: gone".into()),
                progress: 0
            }
        );
    }

    /// The retry after an engine failure keeps showing the reason while
    /// it runs.
    #[test]
    fn a_retry_after_an_engine_failure_shows_the_reason() {
        let fixture = Fixture::new("a_retry_after_an_engine_failure");
        let job = fixture.finish();
        // Failed once, now running again.
        fixture
            .library
            .db()
            .with(|db| {
                db.start_job(job)?;
                db.end_job(job, &JobEnd::EngineDown("exited: no model".into()))?;
                db.start_job(job)
            })
            .unwrap();
        assert_eq!(
            fixture.read().jobs[1].state,
            ProcessingState::Retrying {
                progress: 0,
                reason: "exited: no model".into()
            }
        );
    }

    /// An open recording cannot yet be labelled saved.
    #[test]
    fn live_audio_waits_for_recording_to_end() {
        // A new session still has its recording open.
        let fixture = Fixture::new("live_audio_waits_for_recording_to_end");
        assert_eq!(
            fixture.read().jobs[0].state,
            ProcessingState::Waiting {
                reason: ProcessingWait::Recording,
                progress: 0
            }
        );
    }

    /// A stopped recording with no journal is saved.
    #[test]
    fn stopped_audio_without_a_journal_is_saved() {
        let fixture = Fixture::new("stopped_audio_without_a_journal_is_saved");
        // There is no remaining journal for the publisher to finish.
        fixture.finish();
        assert_eq!(fixture.read().jobs[0].state, ProcessingState::Done);
    }

    /// A remaining journal keeps the saved step waiting.
    #[test]
    fn unpublished_audio_waits_to_be_saved() {
        let fixture = Fixture::new("unpublished_audio_waits_to_be_saved");
        fixture.finish();
        // A journal still on disk means some audio has not been published.
        let paths = fixture.library.session(fixture.id);
        drop(StdFs.create(&paths.audio().join("journal-000001")).unwrap());
        assert_eq!(
            fixture.read().jobs[0].state,
            ProcessingState::Waiting {
                reason: ProcessingWait::AudioSaving,
                progress: 0
            }
        );
    }

    /// The unavailable engine line has a separate state from its wording.
    #[test]
    fn unavailable_engine_line_has_its_display_words() {
        // No engine is configured, so the screen says why it cannot run.
        assert_eq!(EngineLine::Unavailable.label(), "speech engine unavailable");
    }
}
