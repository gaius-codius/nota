use nota_core::SessionId;

use super::*;
use crate::test_dir::TestDir;
use crate::tests::new_session;

const S1: SessionId = SessionId::new(1);
const S2: SessionId = SessionId::new(2);

fn store(name: &str) -> (TestDir, Store) {
    let dir = TestDir::new(name);
    let mut store = Store::open(&dir.db()).unwrap();
    store.create_session(&new_session(S1)).unwrap();
    store.create_session(&new_session(S2)).unwrap();
    (dir, store)
}

/// The final passes' numbers, in queue order.
fn final_passes(store: &Store) -> Vec<JobId> {
    store
        .jobs()
        .unwrap()
        .iter()
        .filter(|job| job.kind == JobKind::FinalPass)
        .map(|job| job.id)
        .collect()
}

/// Each final pass's session and state, in queue order. Every session
/// also has a clean-up job, queued with it; the tests that are about the
/// queue's states follow the final pass's.
fn states(store: &Store) -> Vec<(SessionId, JobState)> {
    store
        .jobs()
        .unwrap()
        .into_iter()
        .filter(|job| job.kind == JobKind::FinalPass)
        .map(|job| (job.session, job.state))
        .collect()
}

/// Stopping a recording marks it stopped and queues its final pass, its
/// hotword pass and its clean-up, in order of the stops; stopping again queues nothing
/// more.
#[test]
fn a_stop_queues_the_sessions_jobs_once() {
    let (_dir, mut store) = store("queue");
    assert!(store.jobs().unwrap().is_empty());
    store.finish_recording(S2, None).unwrap();
    store.finish_recording(S1, Some(Wait::Space)).unwrap();
    store.finish_recording(S2, Some(Wait::Space)).unwrap();
    let jobs = store.jobs().unwrap();
    assert_eq!(
        jobs.iter()
            .map(|j| (j.session, j.kind, j.state.clone(), j.attempts, j.progress))
            .collect::<Vec<_>>(),
        [
            (
                S2,
                JobKind::FinalPass,
                JobState::Waiting(None),
                0,
                Progress::default()
            ),
            (
                S2,
                JobKind::HotwordPass,
                JobState::Waiting(None),
                0,
                Progress::default()
            ),
            (
                S2,
                JobKind::CleanUp,
                JobState::Waiting(None),
                0,
                Progress::default()
            ),
            (
                S1,
                JobKind::FinalPass,
                JobState::Waiting(Some(Wait::Space)),
                0,
                Progress::default()
            ),
            (
                S1,
                JobKind::HotwordPass,
                JobState::Waiting(Some(Wait::Space)),
                0,
                Progress::default()
            ),
            (
                S1,
                JobKind::CleanUp,
                JobState::Waiting(Some(Wait::Space)),
                0,
                Progress::default()
            ),
        ]
    );
    assert!(jobs.windows(2).all(|w| w[0].id < w[1].id));
    for session in [S1, S2] {
        assert_eq!(
            store.session(session).unwrap().unwrap().state,
            SessionState::Stopped
        );
    }
    assert_eq!(store.session_jobs(S1).unwrap(), jobs[3..]);
    assert!(matches!(
        store.finish_recording(SessionId::new(9), None),
        Err(StoreError::NoSession(_))
    ));
}

/// Salvage's stop of a recording that never finished queues its jobs
/// too; a session that wasn't recording gets none from it.
#[test]
fn a_recording_stopped_by_salvage_gets_its_jobs() {
    let (_dir, mut store) = store("salvage");
    assert!(store.stop_recording(S1).unwrap());
    assert!(!store.stop_recording(S1).unwrap());
    store.set_state(S2, SessionState::Stopped).unwrap();
    assert!(!store.stop_recording(S2).unwrap());
    assert_eq!(states(&store), [(S1, JobState::Waiting(None))]);
}

/// A recording the full disk stopped, whose own stop never got to mark it
/// (the write that would is the one a full disk fails), is stopped by the
/// next start with its jobs waiting for space: the timeline's full-disk
/// warning says so. One whose timeline has none, or only another warning,
/// waits for nothing.
#[test]
fn a_stop_by_salvage_infers_the_wait_from_a_full_disk_in_the_timeline() {
    use crate::timeline::{Happened, TimelineEvent};
    use nota_core::SessionTime;
    use nota_core::recorder::Cause;

    let (_dir, mut store) = store("inferred-wait");
    let full = TimelineEvent {
        at: SessionTime::from_nanos(4_368_000_000_000),
        track: None,
        happened: Happened::Raised(Cause::DiskFull),
    };
    store.add_event(S1, &full).unwrap();
    // Another warning says nothing.
    let low = TimelineEvent {
        happened: Happened::Raised(Cause::DiskLow),
        ..full.clone()
    };
    store.add_event(S2, &low).unwrap();
    assert!(store.stop_recording(S1).unwrap());
    assert!(store.stop_recording(S2).unwrap());
    assert_eq!(
        states(&store),
        [
            (S1, JobState::Waiting(Some(Wait::Space))),
            (S2, JobState::Waiting(None)),
        ]
    );
}

/// A row of the timeline that can't be decoded doesn't keep the session
/// from stopping, or hide its full disk.
#[test]
fn a_stop_by_salvage_with_an_undecodable_timeline_row_still_sees_a_full_disk() {
    let (_dir, mut store) = store("unreadable-timeline");
    for (session, kind) in [
        (1, "raised:sneezed"),
        (2, "raised:sneezed"),
        (2, "raised:disk-full"),
    ] {
        store
            .conn
            .execute(
                "INSERT INTO event (session_id, track, at_ns, kind, detail) \
                 VALUES (?1, NULL, 5, ?2, NULL)",
                rusqlite::params![session, kind],
            )
            .unwrap();
    }
    assert!(store.timeline(S1).is_err());
    assert!(store.timeline(S2).is_err());
    assert!(store.stop_recording(S1).unwrap());
    assert!(store.stop_recording(S2).unwrap());
    assert_eq!(
        states(&store),
        [
            (S1, JobState::Waiting(None)),
            (S2, JobState::Waiting(Some(Wait::Space))),
        ]
    );
}

/// A job runs from waiting, notes its progress, and ends done, failed or
/// waiting again; only a waiting job can be started.
#[test]
fn a_job_runs_and_ends() {
    let (_dir, mut store) = store("run");
    store.finish_recording(S1, Some(Wait::Engine)).unwrap();
    let id = store.jobs().unwrap()[0].id;
    // Progress is noted only while running.
    let half = Progress {
        done: 50,
        total: 100,
    };
    store.job_progress(id, half).unwrap();
    assert_eq!(store.jobs().unwrap()[0].progress, Progress::default());
    assert!(store.start_job(id).unwrap());
    assert!(!store.start_job(id).unwrap());
    store.job_progress(id, half).unwrap();
    let job = &store.jobs().unwrap()[0];
    assert_eq!((job.state.clone(), job.progress), (JobState::Running, half));

    store.end_job(id, &JobEnd::Waiting(None)).unwrap();
    assert_eq!(states(&store), [(S1, JobState::Waiting(None))]);
    // Paused, it keeps its progress.
    assert_eq!(store.jobs().unwrap()[0].progress, half);
    assert!(store.start_job(id).unwrap());
    store
        .end_job(id, &JobEnd::Failed("no audio".into()))
        .unwrap();
    assert_eq!(
        states(&store),
        [(S1, JobState::Failed("no audio".to_owned()))]
    );
    assert!(!store.start_job(id).unwrap());
    store.end_job(id, &JobEnd::Done).unwrap();
    assert_eq!(states(&store), [(S1, JobState::Done)]);
    assert!(matches!(
        store.end_job(JobId(99), &JobEnd::Done),
        Err(StoreError::NoJob(99))
    ));
}

/// Jobs a dead runner left running wait to run again, with the attempt
/// counted; once `limit` attempts have died, the job fails instead.
#[test]
fn jobs_left_running_are_taken_back_until_they_have_died_too_often() {
    let (_dir, mut store) = store("recover");
    store.finish_recording(S1, None).unwrap();
    store.finish_recording(S2, None).unwrap();
    let ids = final_passes(&store);
    assert_eq!(store.recover_jobs(3).unwrap(), 0);
    for attempt in 1..=3 {
        assert!(store.start_job(ids[0]).unwrap());
        assert_eq!(store.recover_jobs(3).unwrap(), 1);
        let job = &store.jobs().unwrap()[0];
        assert_eq!(job.attempts, attempt);
        if attempt < 3 {
            assert_eq!(job.state, JobState::Waiting(None));
        }
    }
    assert_eq!(
        states(&store),
        [
            (
                S1,
                JobState::Failed("nota stopped while running it 3 times".to_owned())
            ),
            (S2, JobState::Waiting(None)),
        ]
    );
}

/// The reason an engine failed is kept while the job waits, goes with it
/// into its next run, and is replaced by whatever that run ends with.
#[test]
fn an_engine_failure_keeps_its_reason_until_the_next_run_ends() {
    let (_dir, mut store) = store("engine-down");
    store.finish_recording(S1, None).unwrap();
    let id = store.jobs().unwrap()[0].id;
    let down = JobEnd::EngineDown("the transcriber couldn't start".into());
    assert!(store.start_job(id).unwrap());
    store.end_job(id, &down).unwrap();
    assert_eq!(
        states(&store),
        [(
            S1,
            JobState::EngineDown("the transcriber couldn't start".into())
        )]
    );
    // The retry still shows why the last run failed.
    assert!(store.start_job(id).unwrap());
    assert_eq!(
        states(&store),
        [(
            S1,
            JobState::Retrying("the transcriber couldn't start".into())
        )]
    );
    // A second failure's reason replaces the first's.
    store
        .end_job(id, &JobEnd::EngineDown("exited: no model".into()))
        .unwrap();
    assert_eq!(
        states(&store),
        [(S1, JobState::EngineDown("exited: no model".into()))]
    );
    assert!(store.start_job(id).unwrap());
    store.end_job(id, &JobEnd::Done).unwrap();
    assert_eq!(states(&store), [(S1, JobState::Done)]);
}

/// A retry whose engine answers drops the old reason at once, not at
/// the end of a long run; only a running job is touched.
#[test]
fn an_engine_that_answers_clears_the_old_reason() {
    let (_dir, mut store) = store("engine-answered");
    store.finish_recording(S1, None).unwrap();
    let id = store.jobs().unwrap()[0].id;
    assert!(store.start_job(id).unwrap());
    store
        .end_job(id, &JobEnd::EngineDown("couldn't start".into()))
        .unwrap();
    // Waiting, the reason still says why the last run stopped.
    store.engine_answered(id).unwrap();
    assert_eq!(
        states(&store),
        [(S1, JobState::EngineDown("couldn't start".into()))]
    );
    assert!(store.start_job(id).unwrap());
    store.engine_answered(id).unwrap();
    assert_eq!(states(&store), [(S1, JobState::Running)]);
}

/// A first run whose engine goes down says why at once, while it runs,
/// and stops saying it once the engine is back; a newer reason replaces
/// an older one.
#[test]
fn a_running_job_keeps_why_its_engine_is_down_now() {
    let (_dir, mut store) = store("engine-down-live");
    store.finish_recording(S1, None).unwrap();
    let id = store.jobs().unwrap()[0].id;
    assert!(store.start_job(id).unwrap());
    store.engine_down(id, "couldn't start: gone").unwrap();
    assert_eq!(
        states(&store),
        [(S1, JobState::Retrying("couldn't start: gone".into()))]
    );
    store.engine_down(id, "exited: no model").unwrap();
    assert_eq!(
        states(&store),
        [(S1, JobState::Retrying("exited: no model".into()))]
    );
    store.engine_answered(id).unwrap();
    assert_eq!(states(&store), [(S1, JobState::Running)]);
    // Down again, and the runner dies: it waits for an engine, with why.
    store.engine_down(id, "stopped answering").unwrap();
    assert_eq!(store.recover_jobs(3).unwrap(), 1);
    assert_eq!(
        states(&store),
        [(S1, JobState::EngineDown("stopped answering".into()))]
    );
}

/// A reason noted after the run has ended (or before it starts) changes
/// nothing, so no row is left with a reason its state can't have.
#[test]
fn an_engine_down_note_only_touches_a_running_job() {
    let (_dir, mut store) = store("engine-down-late");
    store.finish_recording(S1, None).unwrap();
    store.finish_recording(S2, None).unwrap();
    let ids = final_passes(&store);
    store.engine_down(ids[0], "too early").unwrap();
    assert!(store.start_job(ids[1]).unwrap());
    store.end_job(ids[1], &JobEnd::Done).unwrap();
    store.engine_down(ids[1], "too late").unwrap();
    assert_eq!(
        states(&store),
        [(S1, JobState::Waiting(None)), (S2, JobState::Done)]
    );
}

/// Any end other than an engine failure clears the kept reason, so a
/// run paused for a recording starts its next run without it.
#[test]
fn a_pause_clears_an_engine_failure_reason() {
    let (_dir, mut store) = store("engine-down-paused");
    store.finish_recording(S1, None).unwrap();
    let id = store.jobs().unwrap()[0].id;
    assert!(store.start_job(id).unwrap());
    store
        .end_job(id, &JobEnd::EngineDown("stopped answering".into()))
        .unwrap();
    assert!(store.start_job(id).unwrap());
    // Paused for a recording: nothing says the engine is still down.
    store.end_job(id, &JobEnd::Waiting(None)).unwrap();
    assert_eq!(states(&store), [(S1, JobState::Waiting(None))]);
    assert!(store.start_job(id).unwrap());
    assert_eq!(states(&store), [(S1, JobState::Running)]);
}

/// A job a dead runner left retrying waits for an engine again with its
/// reason; one left running plainly waits with none.
#[test]
fn a_retry_left_running_is_taken_back_with_its_reason() {
    let (_dir, mut store) = store("engine-down-recover");
    store.finish_recording(S1, None).unwrap();
    store.finish_recording(S2, None).unwrap();
    let ids = final_passes(&store);
    assert!(store.start_job(ids[0]).unwrap());
    store
        .end_job(ids[0], &JobEnd::EngineDown("exited: no model".into()))
        .unwrap();
    for id in &ids {
        assert!(store.start_job(*id).unwrap());
    }
    // The runner dies with both running.
    assert_eq!(store.recover_jobs(3).unwrap(), 2);
    assert_eq!(
        states(&store),
        [
            (S1, JobState::EngineDown("exited: no model".into())),
            (S2, JobState::Waiting(None)),
        ]
    );
}

/// The job of `kind` for `session`.
fn job_of(store: &Store, session: SessionId, kind: JobKind) -> Job {
    let jobs = store.session_jobs(session).unwrap();
    jobs.into_iter().find(|job| job.kind == kind).unwrap()
}

/// Runs job `id` and ends it as `end`.
fn run_to(store: &mut Store, id: JobId, end: &JobEnd) {
    assert!(store.start_job(id).unwrap());
    store.end_job(id, end).unwrap();
}

/// Each run that ends with the engine down counts one more, a wait or a
/// pause leaves the count, and a finished or failed run starts it again.
#[test]
fn engine_down_runs_are_counted_until_a_run_finishes_or_fails() {
    let (_dir, mut store) = store("engine-downs");
    store.finish_recording(S1, None).unwrap();
    let id = job_of(&store, S1, JobKind::HotwordPass).id;
    let downs = |store: &Store| job_of(store, S1, JobKind::HotwordPass).engine_downs;
    assert_eq!(downs(&store), 0);
    store
        .end_job(id, &JobEnd::EngineDown("stalled".into()))
        .unwrap();
    store.end_job(id, &JobEnd::Waiting(None)).unwrap();
    store
        .end_job(id, &JobEnd::Waiting(Some(Wait::Engine)))
        .unwrap();
    store
        .end_job(id, &JobEnd::EngineDown("stalled".into()))
        .unwrap();
    assert_eq!(downs(&store), 2);
    store.end_job(id, &JobEnd::Done).unwrap();
    assert_eq!(downs(&store), 0);
    store
        .end_job(id, &JobEnd::EngineDown("stalled".into()))
        .unwrap();
    store
        .end_job(id, &JobEnd::Failed("no beam".into()))
        .unwrap();
    assert_eq!(downs(&store), 0);
}

/// A clean-up sent back to waiting starts its progress again, so its step
/// doesn't show the last run's as if it were this one's.
#[test]
fn a_clean_up_sent_back_starts_its_progress_again() {
    let (_dir, mut store) = store("clean-up-progress");
    store.finish_recording(S1, None).unwrap();
    let clean_up = job_of(&store, S1, JobKind::CleanUp).id;
    assert!(store.start_job(clean_up).unwrap());
    let all = Progress { done: 9, total: 9 };
    store.job_progress(clean_up, all).unwrap();
    store.end_job(clean_up, &JobEnd::Done).unwrap();
    let hotwords = job_of(&store, S1, JobKind::HotwordPass).id;
    run_to(&mut store, hotwords, &JobEnd::Done);
    let again = job_of(&store, S1, JobKind::CleanUp);
    assert_eq!(
        (again.state, again.progress),
        (JobState::Waiting(None), Progress::default())
    );
}

/// A hotword pass that ends done sends its session's clean-up, done
/// without it, back to waiting so it runs again; another session's
/// clean-up is left done.
#[test]
fn a_hotword_pass_ending_done_runs_a_done_clean_up_again() {
    let (_dir, mut store) = store("clean-up-again");
    store.finish_recording(S1, None).unwrap();
    store.finish_recording(S2, None).unwrap();
    for session in [S1, S2] {
        let clean_up = job_of(&store, session, JobKind::CleanUp).id;
        run_to(&mut store, clean_up, &JobEnd::Done);
    }
    let hotwords = job_of(&store, S1, JobKind::HotwordPass).id;
    run_to(&mut store, hotwords, &JobEnd::EngineDown("stalled".into()));
    // Still down: clean-up stays done.
    assert_eq!(job_of(&store, S1, JobKind::CleanUp).state, JobState::Done);
    run_to(&mut store, hotwords, &JobEnd::Done);
    assert_eq!(
        job_of(&store, S1, JobKind::CleanUp).state,
        JobState::Waiting(None)
    );
    assert_eq!(job_of(&store, S2, JobKind::CleanUp).state, JobState::Done);
}

/// Only a done clean-up runs again: one that failed stays failed, and
/// one still waiting keeps what it waits for. A hotword pass ending any
/// other way, or another kind of job ending done, changes no clean-up.
#[test]
fn only_a_done_clean_up_is_sent_back_by_a_done_hotword_pass() {
    let (_dir, mut store) = store("clean-up-not-again");
    store.finish_recording(S1, None).unwrap();
    store.finish_recording(S2, None).unwrap();
    let failed = job_of(&store, S1, JobKind::CleanUp).id;
    run_to(&mut store, failed, &JobEnd::Failed("no packs".into()));
    let waiting = job_of(&store, S2, JobKind::CleanUp).id;
    run_to(&mut store, waiting, &JobEnd::Waiting(Some(Wait::Decider)));
    for session in [S1, S2] {
        let hotwords = job_of(&store, session, JobKind::HotwordPass).id;
        run_to(&mut store, hotwords, &JobEnd::Done);
    }
    assert_eq!(
        job_of(&store, S1, JobKind::CleanUp).state,
        JobState::Failed("no packs".into())
    );
    assert_eq!(
        job_of(&store, S2, JobKind::CleanUp).state,
        JobState::Waiting(Some(Wait::Decider))
    );
}

/// A final pass ending done, or a hotword pass failing, leaves a done
/// clean-up done: only a done hotword pass has candidates to add.
#[test]
fn a_done_clean_up_stays_done_unless_the_hotword_pass_is_done() {
    let (_dir, mut store) = store("clean-up-stays");
    store.finish_recording(S1, None).unwrap();
    let clean_up = job_of(&store, S1, JobKind::CleanUp).id;
    run_to(&mut store, clean_up, &JobEnd::Done);
    let final_pass = job_of(&store, S1, JobKind::FinalPass).id;
    run_to(&mut store, final_pass, &JobEnd::Done);
    let hotwords = job_of(&store, S1, JobKind::HotwordPass).id;
    run_to(&mut store, hotwords, &JobEnd::Failed("no beam".into()));
    assert_eq!(job_of(&store, S1, JobKind::CleanUp).state, JobState::Done);
}

/// A stored job that doesn't parse is an error, not a guess.
#[test]
fn a_bad_job_row_is_corrupt() {
    let (_dir, store) = store("corrupt");
    for (kind, state, waits, detail) in [
        ("summary", "waiting", None, None),
        ("final-pass", "paused", None, None),
        ("final-pass", "waiting", Some("time"), None),
        ("final-pass", "done", Some("space"), None),
        // Only a wait for an engine keeps a reason.
        ("final-pass", "waiting", None, Some("why")),
        ("final-pass", "waiting", Some("space"), Some("why")),
        ("final-pass", "running", Some("engine"), Some("why")),
    ] {
        store
            .conn
            .execute(
                "INSERT INTO job (session_id, kind, state, waits_for, detail) \
                 VALUES (1, ?1, ?2, ?3, ?4)",
                rusqlite::params![kind, state, waits, detail],
            )
            .unwrap();
        assert!(
            matches!(store.jobs(), Err(StoreError::Corrupt(_))),
            "{kind} {state} {waits:?} {detail:?}"
        );
        store.conn.execute("DELETE FROM job", []).unwrap();
    }
}

/// A session adopted from disk stopped while the library couldn't take
/// it, so its stop queued nothing: adopting it queues its jobs.
#[test]
fn an_adopted_session_gets_its_jobs() {
    let (_dir, mut store) = store("adopt");
    let found = SessionId::new(7);
    assert_eq!(
        store
            .adopt_session(&crate::NewSession::bare(found), None)
            .unwrap(),
        crate::Adopted::Added
    );
    assert_eq!(states(&store), [(found, JobState::Waiting(None))]);
    // Adopting it again changes nothing: it keeps its final pass, its
    // hotword pass and its clean-up.
    store
        .adopt_session(&crate::NewSession::bare(found), None)
        .unwrap();
    assert_eq!(store.jobs().unwrap().len(), 3);
}

/// A job's number is its row's: the one the store finds it by again.
#[test]
fn a_jobs_number_is_its_rows() {
    let (_dir, mut store) = store("job-numbers");
    store.finish_recording(S1, None).unwrap();
    store.finish_recording(S2, None).unwrap();
    let numbers: Vec<i64> = store.jobs().unwrap().iter().map(|j| j.id.get()).collect();
    // Read straight from the table, not through `Job`.
    let rows: Vec<i64> = store
        .conn
        .prepare("SELECT id FROM job ORDER BY id")
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    assert_eq!(rows.len(), 6);
    assert_eq!(numbers, rows);
}
