//! The job runner: runs the jobs queued after each stop, one at a time,
//! in the order they were queued (see [`nota_store::jobs`]).
//!
//! **Capture first.** No job starts while a recording is going, in this
//! nota or another one, and a job running when one starts is stopped: at
//! once for this nota's recording, within a second or two for another's
//! (seen once it has written its first journal). It waits, keeping what
//! it committed, and carries on once the recording has stopped. Only the
//! live pass runs while recording.
//!
//! **One runner for the library.** The runner holds a lock in the data
//! directory (`jobs/`) for as long as it runs, so a second nota open on
//! the same library runs no jobs of its own: its runner waits for the
//! lock, and takes the queue over once the first nota closes or dies.
//! Holding it, the runner first takes back the jobs a runner that died
//! left running: they wait to run again, and run on from what they
//! committed. A job that nota has died running [`MAX_ATTEMPTS`] times
//! fails rather than taking nota down again.
//!
//! **Nothing holds the queue up.** A job runs only once what it waits for
//! is there ([`Wait`]): space, after a full disk; a speech engine; its
//! session's audio, all published; for clean-up, its session's final
//! text and a decider set up. The queue moves on past one that's
//! waiting, and past one that fails (it keeps its reason), to the next
//! session's.
//!
//! **Engine retries take turns and slow down.** A job whose engine
//! couldn't start or stopped working is tried again [`IDLE`] after its run
//! ended, then twice as long after each further failure, up to
//! [`RETRY_CAP`]. Once an engine answers, every waiting job on the same
//! engine ([`Engine`]) goes back to the shortest spacing: the speech
//! engine for final passes, and for clean-up the decider its session
//! chose (the endpoint at the address it kept), so the local decider
//! answering says nothing about Claude's usage limit. One engine working says nothing about another. Jobs not
//! waiting on an engine retry go first, in queue order; then the retries
//! take turns, the one whose last run ended longest ago first, and none
//! runs before an older one on its engine that isn't due yet. So each
//! session waiting on an engine is tried before any is tried again, however
//! long the runs take and however far each has backed off, and one
//! engine's long spacing never holds up another's retries.

use std::cell::Cell;
use std::collections::BTreeMap;
use std::io;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use nota_core::{Clock, SessionTime};
use nota_recorder::fs::{Fs, StdFs};
use nota_store::{Job, JobEnd, JobId, JobKind, JobState, Progress, StoreError, Wait, Writer};

use crate::choice::Decider;

/// A job that nota has died while running this many times fails.
pub(crate) const MAX_ATTEMPTS: u32 = 3;

/// How often an idle runner looks at the queue again without being woken:
/// space may have come back, or a recording elsewhere stopped.
const IDLE: Duration = Duration::from_secs(5);

/// The longest a job whose engine keeps failing waits before it's tried
/// again: five minutes, so a model that won't load isn't loaded every few
/// seconds all the time nota is idle.
const RETRY_CAP: Duration = Duration::from_secs(300);

/// How often a runner held off by a recording checks whether it has
/// stopped, and one waiting for another nota's runner tries its lock.
const HELD: Duration = Duration::from_secs(1);

/// The decider a clean-up job asks, as the job runner tells deciders
/// apart: the endpoint by the address its session kept too, since two
/// sessions may have chosen it at different addresses.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct Asks {
    /// The decider its session chose.
    decider: Decider,
    /// The endpoint's address its session kept, for the endpoint.
    endpoint: Option<String>,
}

impl Asks {
    /// `decider`, at the endpoint address `endpoint` if it's the
    /// endpoint; any address given for another decider is dropped.
    pub(crate) fn new(decider: Decider, endpoint: Option<String>) -> Self {
        let endpoint = endpoint.filter(|_| decider == Decider::Endpoint);
        Self { decider, endpoint }
    }
}

/// Whose engine a job waits on: its kind's, and for clean-up the decider
/// its session chose. Retries on one engine share a spacing reset and take
/// turns among themselves.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct Engine {
    /// The job's kind: each kind's speech engine is its own.
    kind: JobKind,
    /// The decider a clean-up job asks; `None` for other kinds, and for a
    /// clean-up whose session's choice can't be read.
    decider: Option<Asks>,
}

impl Engine {
    /// The engine a job of `kind` that asks `decider` waits on.
    pub(crate) const fn new(kind: JobKind, decider: Option<Asks>) -> Self {
        Self { kind, decider }
    }
}

/// When a job whose engine failed may be tried again.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Retry {
    /// The engine the job waits on.
    engine: Engine,
    /// When its last run ended.
    ended: SessionTime,
    /// The failures since its engine last answered, past the first: each
    /// doubles the spacing.
    again: u32,
}

impl Retry {
    /// The first failure of a job on `engine`, or its first since that
    /// engine answered, ended `now`: it waits [`IDLE`].
    fn first(engine: Engine, now: SessionTime) -> Self {
        Self {
            engine,
            ended: now,
            again: 0,
        }
    }

    /// This job failing again, its run ended `now`: it waits twice as long
    /// as last time, up to [`RETRY_CAP`].
    fn failed_again(self, now: SessionTime) -> Self {
        Self {
            engine: self.engine,
            ended: now,
            again: self.again.saturating_add(1),
        }
    }

    /// How long after its run ended it waits.
    fn spacing(&self) -> Duration {
        IDLE.saturating_mul(2_u32.saturating_pow(self.again))
            .min(RETRY_CAP)
    }

    /// Whether it may be tried at `now`.
    fn due(&self, now: SessionTime) -> bool {
        now.checked_duration_since(self.ended).unwrap_or_default() >= self.spacing()
    }

    /// Its engine has answered: it waits the shortest spacing again, from
    /// when its run ended.
    fn reset(&mut self) {
        self.again = 0;
    }
}

/// Whether engine retries may still run in this look at the queue.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Turn {
    /// No retry met so far is waiting out its spacing.
    Open,
    /// One is: the retries after it wait their turn.
    Closed,
}

/// How a run went, as the runner needs to know it.
#[derive(Debug)]
struct Ran {
    /// How it ended.
    end: JobEnd,
    /// Whether its engine answered at some point: the speech engine
    /// confirmed audio, or the decider answered a question.
    answered: bool,
}

/// What a job is given while it runs.
pub(crate) struct Running<'a> {
    /// Whether to stop now: a recording has started, or nota is closing.
    /// The job stops, keeping what it committed, and runs again later.
    pub(crate) stop: &'a dyn Fn() -> bool,
    /// Notes how far it has got, for the Processing screen.
    pub(crate) progress: &'a dyn Fn(Progress),
    /// Notes that its engine has answered (the speech engine for a final
    /// pass, the decider for clean-up), so the reason an earlier run's
    /// engine failed no longer shows, and the jobs waiting on that engine
    /// ([`Engine`]) are tried again soon.
    pub(crate) answered: &'a dyn Fn(),
    /// Notes why its engine is down now (`Some`), for the Processing
    /// screen to show while the run goes on, or that it's back (`None`),
    /// so it no longer shows.
    pub(crate) engine_down: &'a dyn Fn(Option<&str>),
}

/// What runs the jobs.
pub(crate) trait Worker: Send + 'static {
    /// Runs `job` until it ends or `running.stop` says to stop (then it
    /// returns [`JobEnd::Waiting`] with nothing to wait for). Whatever it
    /// committed stays: run again, it carries on from there.
    fn run(&mut self, job: &Job, running: &Running<'_>) -> JobEnd;

    /// What `job` would wait for if it were run now, if anything: the
    /// final pass waits for a speech engine, and for its session's
    /// journals to be published; clean-up waits for its session's final
    /// pass, and for a decider to be set up.
    fn lacks(&self, job: &Job) -> Option<Wait>;

    /// The decider `job` asks: for a clean-up job, the one its session
    /// chose; `None` for other jobs, or if the choice can't be read.
    fn decider(&self, job: &Job) -> Option<Asks>;
}

/// Whether a recording is going: nothing runs while one is.
pub(crate) trait Capture: Send + Sync + 'static {
    /// Whether one is going now.
    fn recording(&self) -> bool;
}

/// Whether there's space for jobs to write.
pub(crate) trait Room: Send + Sync + 'static {
    /// Whether there's room now.
    fn room(&self) -> bool;
}

/// Free space under the data directory: at least [`JOB_ROOM`].
#[derive(Debug, Clone)]
pub(crate) struct FreeSpace(
    /// The data directory whose free space is checked.
    pub(crate) std::path::PathBuf,
);

/// The space a job waiting for it needs: as much as the ballast a
/// recording keeps (256 MB), so jobs don't fill the room a recording needs
/// to finish.
pub(crate) const JOB_ROOM: u64 = nota_recorder::disk::BALLAST_LEN;

impl Room for FreeSpace {
    fn room(&self) -> bool {
        // A disk that can't say how full it is might have room: try.
        StdFs
            .free_space(&self.0)
            .map_or(true, |free| free >= JOB_ROOM)
    }
}

/// What the runner thread shares with its handle.
#[derive(Debug, Default)]
struct Shared {
    /// Set when nota is closing.
    stopping: AtomicBool,
    /// Set when the runner should look at the queue now.
    woken: Mutex<bool>,
    /// Wakes the thread when the queue or recording changes.
    wake: Condvar,
}

impl Shared {
    /// Waits up to `limit`, or until woken or stopping.
    fn sleep(&self, limit: Duration) {
        let woken = self.woken.lock().unwrap_or_else(PoisonError::into_inner);
        let (mut woken, _) = self
            .wake
            .wait_timeout_while(woken, limit, |woken| {
                !*woken && !self.stopping.load(Ordering::SeqCst)
            })
            .unwrap_or_else(PoisonError::into_inner);
        *woken = false;
    }

    fn wake(&self) {
        *self.woken.lock().unwrap_or_else(PoisonError::into_inner) = true;
        self.wake.notify_all();
    }

    fn stopping(&self) -> bool {
        self.stopping.load(Ordering::SeqCst)
    }
}

/// The running runner. Dropping it stops it, pausing the job it runs.
#[derive(Debug)]
pub(crate) struct Runner {
    /// Lets this handle wake and stop the thread.
    shared: Arc<Shared>,
    /// The thread to join when the runner stops.
    thread: Option<JoinHandle<()>>,
}

impl Runner {
    /// Starts the runner for the library whose data directory is `data`
    /// and database `db`. While another nota runs the library's jobs, it
    /// waits, and takes over when that one stops. Engine retries use the
    /// supplied clock.
    ///
    /// # Errors
    ///
    /// If the lock's directory can't be made, or the thread can't be
    /// started.
    pub(crate) fn spawn(
        data: &Path,
        db: Writer,
        worker: impl Worker,
        capture: impl Capture,
        room: impl Room,
        clock: Arc<dyn Clock>,
    ) -> io::Result<Self> {
        let dir = data.join("jobs");
        match StdFs.create_dir(&dir) {
            Ok(()) => StdFs.sync_dir(data)?,
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e),
        }
        let shared = Arc::new(Shared::default());
        let looping = Arc::clone(&shared);
        let thread = thread::Builder::new()
            .name("nota-jobs".into())
            .spawn(move || {
                let Some(_lock) = wait_for_lock(&dir, &looping) else {
                    return;
                };
                Loop {
                    db,
                    worker,
                    capture,
                    room,
                    shared: looping,
                    clock,
                    retries: BTreeMap::new(),
                }
                .run();
            })?;
        Ok(Self {
            shared,
            thread: Some(thread),
        })
    }

    /// Asks the runner to look at the queue now: a job was queued, or a
    /// recording stopped.
    pub(crate) fn wake(&self) {
        self.shared.wake();
    }

    fn stop(&mut self) {
        self.shared.stopping.store(true, Ordering::SeqCst);
        self.shared.wake();
        if let Some(thread) = self.thread.take() {
            // A panic in the runner has nothing left to clean up: its job
            // is taken back at the next start.
            let _ = thread.join();
        }
    }
}

impl Drop for Runner {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Waits for the library's lock, unless nota is closing.
fn wait_for_lock(dir: &Path, shared: &Shared) -> Option<<StdFs as Fs>::Lock> {
    while !shared.stopping() {
        match StdFs.lock_dir(dir) {
            Ok(lock) => return Some(lock),
            // Another nota's runner, or a directory replaced meanwhile.
            Err(_) => shared.sleep(HELD),
        }
    }
    None
}

/// The runner thread's state.
struct Loop<W, C, R> {
    /// The library whose queue it runs.
    db: Writer,
    /// Runs each job once it is ready.
    worker: W,
    /// Tells it whether a recording is going.
    capture: C,
    /// Checks whether jobs have room to write.
    room: R,
    /// Lets its handle wake and stop it.
    shared: Arc<Shared>,
    /// The app's clock, used to space engine retries.
    clock: Arc<dyn Clock>,
    /// The jobs whose last run stopped because their engine couldn't
    /// start or stopped working, or they had none, and when each may be
    /// tried again.
    retries: BTreeMap<JobId, Retry>,
}

impl<W: Worker, C: Capture, R: Room> Loop<W, C, R> {
    fn run(mut self) {
        // The jobs a runner that died left running, before anything else.
        while !self.shared.stopping() {
            match self.db.with(|db| db.recover_jobs(MAX_ATTEMPTS)) {
                Ok(_) => break,
                Err(_) => self.shared.sleep(IDLE),
            }
        }
        while !self.shared.stopping() {
            if self.capture.recording() {
                self.shared.sleep(HELD);
                continue;
            }
            match self.next() {
                Ok(Some(job)) => self.run_one(&job),
                // Nothing to run, or the database can't be read now.
                Ok(None) | Err(_) => self.shared.sleep(IDLE),
            }
        }
    }

    /// The first job that can run now: those not waiting on an engine
    /// retry in queue order, then the retries, the one that last ran
    /// longest ago first, as long as no older one on its engine is still
    /// waiting out its spacing. A waiting job that lacks what it needs is marked as waiting
    /// for it, so the Processing screen can say why.
    fn next(&self) -> Result<Option<Job>, StoreError> {
        let mut jobs = self.db.with(|db| db.jobs())?;
        // A stable sort: jobs with no retry (`None`) keep queue order
        // ahead of the rest, and retries that ended together keep it too.
        // Taking the oldest retry first means a session tried a while ago
        // isn't passed over by one whose runs keep ending sooner.
        jobs.sort_by_key(|job| self.retries.get(&job.id).map(|retry| retry.ended));
        // Each engine's retries take turns among themselves: one engine's
        // long spacing doesn't hold up another's retries.
        let mut turns: BTreeMap<Engine, Turn> = BTreeMap::new();
        for job in jobs {
            let waits = match &job.state {
                JobState::Waiting(waits) => *waits,
                JobState::EngineDown(_) => Some(Wait::Engine),
                _ => continue,
            };
            if !self.has_turn(job.id, &mut turns) {
                continue;
            }
            // A job waiting for space keeps waiting for it until there's
            // room, whatever else it lacks meanwhile.
            if waits == Some(Wait::Space) && !self.room.room() {
                continue;
            }
            // A job whose engine failed is rewritten too when it lacks
            // anything now (no engine this time, or audio to publish):
            // the old reason no longer says why it waits.
            if let Some(lacks) = self.worker.lacks(&job) {
                if job.state != JobState::Waiting(Some(lacks)) && waits != Some(Wait::Space) {
                    self.db
                        .with(|db| db.end_job(job.id, &JobEnd::Waiting(Some(lacks))))?;
                }
                continue;
            }
            return Ok(Some(job));
        }
        Ok(None)
    }

    /// Whether job `id` may run now as far as engine retries go, given the
    /// retries on its engine before it in turn order; a retry not due yet
    /// closes its engine's turn in `turns` to every retry on it after it.
    fn has_turn(&self, id: JobId, turns: &mut BTreeMap<Engine, Turn>) -> bool {
        let Some(retry) = self.retries.get(&id) else {
            return true;
        };
        let turn = turns.entry(retry.engine.clone()).or_insert(Turn::Open);
        // Without this, a session that backed off less (queued later, say)
        // would be retried again and again while an older one waits.
        if *turn == Turn::Closed || !retry.due(self.clock.now()) {
            *turn = Turn::Closed;
            return false;
        }
        true
    }

    fn run_one(&mut self, job: &Job) {
        // Taken, or ended, meanwhile; or the database can't be written (a
        // full disk): look again in a while, not at once.
        if !matches!(self.db.with(|db| db.start_job(job.id)), Ok(true)) {
            self.shared.sleep(IDLE);
            return;
        }
        let Ran { end, answered } = self.work(job);
        if !self.note_end(job.id, &end) {
            return;
        }
        self.note_retry(job, &end, answered);
        // Out of space by SQLite's count though the disk check finds room
        // (a quota, a full temp store): don't start it again at once.
        if end == JobEnd::Waiting(Some(Wait::Space)) {
            self.shared.sleep(IDLE);
        }
    }

    /// Notes when `job`, whose run ended with `end`, may be tried again,
    /// and resets the spacing of every retry on its engine if that engine
    /// `answered`.
    fn note_retry(&mut self, job: &Job, end: &JobEnd, answered: bool) {
        let id = job.id;
        let engine = Engine::new(job.kind, self.worker.decider(job));
        // An engine that answers for this job is worth trying again soon
        // for the other jobs on it too. Another engine, another kind's or
        // another decider, may still be down.
        if answered {
            self.retries
                .values_mut()
                .filter(|retry| retry.engine == engine)
                .for_each(Retry::reset);
        }
        match end {
            JobEnd::EngineDown(_) | JobEnd::Waiting(Some(Wait::Engine)) => {}
            // Stopped by a recording or by nota closing: a retry keeps its
            // place and its spacing, since nothing said the engine works.
            JobEnd::Waiting(None) => return,
            _ => {
                self.retries.remove(&id);
                return;
            }
        }
        let now = self.clock.now();
        let retry = match self.retries.get(&id) {
            // An engine that answered in this run and then went down
            // starts the spacing again.
            Some(retry) if !answered => retry.clone().failed_again(now),
            _ => Retry::first(engine, now),
        };
        self.retries.insert(id, retry);
    }

    /// Runs the job with this recording check and progress callback.
    fn work(&mut self, job: &Job) -> Ran {
        let shared = Arc::clone(&self.shared);
        let capture = &self.capture;
        let stop = move || shared.stopping() || capture.recording();
        let db = self.db.clone();
        let id = job.id;
        let progress = {
            let db = db.clone();
            move |progress: Progress| {
                // Only shown; a progress that can't be noted is shown late.
                let _ = db.with(|db| db.job_progress(id, progress));
            }
        };
        let confirmed = Cell::new(false);
        let answered = {
            let db = db.clone();
            let confirmed = &confirmed;
            move || {
                confirmed.set(true);
                // Only shown too: the reason goes at the run's end anyway.
                let _ = db.with(|db| db.engine_answered(id));
            }
        };
        let engine_down = move |why: Option<&str>| {
            // Only shown too: the run's end says why it stopped.
            let _ = db.with(|db| match why {
                Some(why) => db.engine_down(id, why),
                None => db.engine_answered(id),
            });
        };
        let end = self.worker.run(
            job,
            &Running {
                stop: &stop,
                progress: &progress,
                answered: &answered,
                engine_down: &engine_down,
            },
        );
        Ran {
            end,
            answered: confirmed.get(),
        }
    }

    /// Notes the result before another job can run.
    fn note_end(&self, id: JobId, end: &JobEnd) -> bool {
        // Until it's noted, the job stays running in the database, and
        // nothing else runs: a job that ended must not be run again.
        while self.db.with(|db| db.end_job(id, end)).is_err() {
            if self.shared.stopping() {
                // Taken back at the next start, from what it committed.
                return false;
            }
            self.shared.sleep(IDLE);
        }
        true
    }
}

#[cfg(test)]
mod tests;
