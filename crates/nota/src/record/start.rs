//! Starting a recording: the terminal, the session, the tracks and the
//! threads that record them.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread::{self, JoinHandle};

use nota_core::recorder::{self, Cause, Input, Setup, TrackRole, Warning, WarningState};
use nota_core::{Clock, SessionId, SessionTime, TrackId, wall_now};
use nota_recorder::capture::{
    Capture, CaptureBackend, CaptureNotice, CaptureReceiver, RecordError, RecorderEvent, Source,
    TrackStarter, prepare_tracks, record_tracks,
};
use nota_recorder::detect::Thresholds;
use nota_recorder::disk::{
    BALLAST_LEN, Ballast, CHECK_INTERVAL, DiskMonitor, DiskReport, DiskWatch, MonitorConfig, Usage,
    WatchedFs, WatchedStore,
};
use nota_recorder::engine::{EngineCommand, EngineConfig, EngineSupervisor};
use nota_recorder::fs::{Fs, StdFs, is_disk_full};
use nota_recorder::segment::{PublishQueue, Publisher};
use nota_recorder::session::{
    RecordingLock, SessionDir, SessionLock, SessionStore, SessionWriter, Syncing,
};
use nota_store::{Heard, NewSession, Track, TrackKind};
use nota_tui::Event;

use super::ballast::BallastPlan;
use super::health::{LibraryHealth, ReportingStore};
use super::live::{LiveEnd, LiveInput, spawn_live};
use super::save::{Saver, ToSave, to_screen};
use super::signals::{SignalThread, listen_for_signals};
use super::summary::{Outcome, file_names, held_notes, track_name};
use super::{BoxError, MIC, RATE, RecordArgs, SYSTEM, segment_length};
use crate::choice::{self, SessionChoice};
use crate::inhibit::{self, Logind, Sleep};
use crate::latency::{DrawEnds, LagSamples, LatencyLog};
use crate::library::{
    Library, NewSessionRows, Salvaged, SessionPaths, discard_empty, startup_watch,
};
use crate::live::{Live, Reported};
use crate::terminal::Screen;

/// What the screen needs: the terminal, the channel its events come
/// through, and the footer's text.
pub(super) struct Screening {
    pub(super) screen: Screen,
    /// Closes the screen, among other things.
    pub(super) ui: Sender<Event>,
    pub(super) ui_events: Receiver<Event>,
    /// Every track asked for; the footer names the sources of those
    /// recording.
    pub(super) tracks: Vec<recorder::Track>,
    /// Where the screen's marks and notes go to be stored.
    pub(super) save: Sender<ToSave>,
}

/// The filesystem a recording writes through: the real one, watched for a
/// full disk (see [`nota_recorder::disk`]).
pub(super) type RecordFs = WatchedFs<StdFs>;

/// The ballast a tone recording keeps: nota's tests record many short
/// sessions, each into a data directory of its own, and needn't write
/// 256 MB for each.
const TONE_BALLAST_LEN: u64 = 1024 * 1024;

/// What stopping needs of what was started.
pub(super) struct Started<B: CaptureBackend> {
    pub(super) outcome: Outcome,
    /// The ballast to make as the recording ends.
    pub(super) ballast: BallastPlan,
    pub(super) signals: SignalThread,
    pub(super) draws: Option<DrawEnds>,
    /// How far behind its stream each track's durable position ran, if
    /// the latency log was asked for.
    pub(super) lag: Option<LagSamples>,
    pub(super) library: Library,
    pub(super) session: SessionId,
    pub(super) lock: SessionLock<RecordFs>,
    pub(super) captures: Vec<Capture<B::Stream>>,
    /// Keeps the machine from sleeping, if logind gave the lock; dropped
    /// once recording has ended.
    pub(super) sleep: Sleep,
    /// Checks the disk; stopped after publishing, so a full disk then is
    /// still in the summary.
    pub(super) disk: DiskMonitor<StdFs>,
    pub(super) publisher: Publisher,
    pub(super) live_inputs: Sender<LiveInput>,
    pub(super) live: JoinHandle<LiveEnd>,
    pub(super) saver: Saver,
    pub(super) recorder: JoinHandle<Recorded>,
    /// Counts this recording in the library, so no moment plays while it
    /// runs. Last, so that if it's dropped whole (a panic), the streams
    /// have closed before a moment can play.
    pub(super) recording: RecordingLock<RecordFs>,
}

/// The recorder thread's result.
pub(super) struct Recorded {
    /// The session's writer, handed back for the stop.
    pub(super) writer: SessionWriter<RecordFs>,
    /// How recording ended.
    pub(super) how_it_ended: Result<(), RecordError>,
    /// How many journal failures it reported.
    pub(super) journal_failures: usize,
    /// The streams that failed, each with its track and why.
    pub(super) failed_streams: Vec<String>,
    /// What the streams warned of without stopping, each with its track.
    pub(super) warned: Vec<String>,
}

/// Starts everything a recording needs, in order: the signals and the
/// terminal first (without one there's nothing to record into), then,
/// with a line on screen, the salvage of earlier sessions. Unless a stop
/// was asked for meanwhile, the session, the publisher and the recorder
/// follow, and only then the streams, one after another, each track
/// recorded as soon as its own has started; then the disk monitor, the
/// saver, the engine and the live thread. Sleep is held off (`logind`)
/// before the first stream opens. The terminal is `screen` and
/// the library `library` if given (the app's, already set up and open),
/// else they're set up here. A lent terminal was set up after the app's
/// own signal listener, so the order holds for it too.
///
/// # Errors
///
/// If any of it can't be started, a stop was asked for before the
/// session was made, or no stream at all starts. A start that fails
/// before any audio is recorded leaves no session behind.
pub(super) fn start<B: CaptureBackend>(
    args: &RecordArgs,
    setup: &Setup,
    backend: &B,
    clock: &Arc<dyn Clock>,
    logind: &dyn Logind,
    screen: Option<Screen>,
    library: Option<Library>,
) -> Result<(Started<B>, Screening), BoxError> {
    let mut notes = Vec::new();
    let handed = Handed { screen, library };
    let (mut started, screening) =
        start_with_notes(args, setup, backend, clock, logind, handed, &mut notes)
            .map_err(|error| startup_failure(error, notes))?;
    let kept = keep_choice(
        started.lock.session().fs(),
        &started.outcome.session,
        args.choice.as_ref(),
    );
    started.outcome.notes.extend(kept);
    Ok((started, screening))
}

/// What the app lent the recording: its terminal and its library, if it
/// did.
struct Handed {
    screen: Option<Screen>,
    library: Option<Library>,
}

/// Starts as [`start`] says, keeping recovery notes for a failed start.
fn start_with_notes<B: CaptureBackend>(
    args: &RecordArgs,
    setup: &Setup,
    backend: &B,
    clock: &Arc<dyn Clock>,
    logind: &dyn Logind,
    Handed { screen, library }: Handed,
    notes: &mut Vec<String>,
) -> Result<(Started<B>, Screening), BoxError> {
    let (ui, ui_events) = mpsc::channel::<Event>();
    let signals = listen_for_signals(ui.clone())?;
    // The terminal first: without one there's nothing to record into.
    let draws = args.latency_log.as_ref().map(|_| DrawEnds::default());
    let mut screen = match screen {
        Some(screen) => screen,
        None => Screen::enter(draws.clone().map(|d| (d, Arc::clone(clock))))?,
    };

    let library = library.map_or_else(|| Library::open(&args.data), Ok)?;
    show_recovering(&mut screen);
    let (watch, recording) = recover(&library, args, notes)?;
    if let Some(why) = stop_asked(&ui, &ui_events) {
        return Err(why.into());
    }
    // Before a session is made for it.
    let sources = asked_sources(setup)?;
    let session = create_session(&library, &watch)?;
    // From here, a start that fails removes the session again, unless
    // audio reached it.
    let unmade = Unmade {
        fs: watch.fs(),
        session: session.clone(),
        discard: true,
    };
    // Kept before any stream opens, naming every track asked for; narrowed
    // to those that start. With no room, startup leaves no session behind.
    let asked = session_row(setup, session.id, &sources);
    keep_before_recording(&watch, &session, &asked, notes)?;
    let (lock, writer) = open_session(&session, &watch, clock)?;
    watch.start_recording();

    // Everything that can fail to start does so before any stream opens,
    // while there's no audio to lose.
    let rows = NewSessionRows::new(library.db().clone(), asked.clone());
    let writers = Writers {
        rows: &rows,
        session: session.id,
        lock: &lock,
        watch: &watch,
        db_path: library.db_path(),
    };
    let (saver, publisher) = start_writers(&writers, args, &ui, clock)?;
    let (live_inputs, live) = start_live(args, clock, &ui, &saver)?;
    // Usage is reckoned for every track asked for: a little early with a
    // low disk if one doesn't start.
    let reports = Reporting::new(&ui, &saver, clock);
    let disk = watch_disk(args, &session.audio(), sources.len(), &watch, reports)?;
    // The recorder runs before any stream opens: each track joins it as
    // its stream starts, while the next one opens.
    let (starter, events, lag) = prepare_recording(args, &sources, clock)?;
    let recorder = spawn_recorder(
        writer,
        events,
        publisher.queue(),
        live_inputs.clone(),
        ui.clone(),
    )?;
    let ready = Ready {
        recorder,
        publisher,
        saver,
        live_inputs,
        live,
        disk,
        lock,
    };
    // Before the first audio, so no stretch of the recording is unguarded.
    let sleep = inhibit::hold(logind);
    let (streams, ready) =
        open_streams(ready, starter, backend, &sources, (&ui, &ui_events), notes)?;
    let save = ready.saver.sender();
    let asleep = sleep.report(clock.as_ref(), notes);
    unmade.keep();
    // Before the first warning reaches the saver: the saver adds the
    // session's row when it first writes, with the tracks as they are then,
    // and a track that didn't start would be in it.
    keep_started(&rows, &watch, &session, &asked, &streams.captures, notes);
    warn_of_start(&streams.failed, asleep, (&ui, &save), clock.as_ref());
    let Ready {
        recorder,
        publisher,
        saver,
        live_inputs,
        live,
        disk,
        lock,
    } = ready;

    let mut outcome = Outcome::new(session.id, session.dir.clone());
    outcome.notes = std::mem::take(notes);
    let started_save = saver.sender();
    let running = Started {
        outcome,
        ballast: BallastPlan::new(&args.data, ballast_length(args)),
        signals,
        draws,
        lag,
        library,
        session: session.id,
        lock,
        captures: streams.captures,
        recording,
        sleep,
        disk,
        publisher,
        live_inputs,
        live,
        recorder,
        saver,
    };
    let screening = Screening {
        screen,
        ui,
        ui_events,
        tracks: streams.tracks,
        save: started_save,
    };
    Ok((running, screening))
}

/// What the library's two writers during a recording need: the session's
/// rows, its lock and the disk watch, and the database's path.
struct Writers<'a> {
    rows: &'a NewSessionRows,
    session: SessionId,
    lock: &'a SessionLock<RecordFs>,
    watch: &'a Arc<DiskWatch<StdFs>>,
    db_path: PathBuf,
}

/// Starts the saver and the publisher. The live text, marks and notes are
/// stored as they come, on a thread of their own; whichever of it and the
/// publisher writes first adds the session's row. Both note whether the
/// library takes their writes, for the one warning that says it doesn't.
fn start_writers(
    writers: &Writers<'_>,
    args: &RecordArgs,
    ui: &Sender<Event>,
    clock: &Arc<dyn Clock>,
) -> std::io::Result<(Saver, Publisher)> {
    let health = LibraryHealth::default();
    let saver = Saver::spawn(
        saving(
            writers.rows.clone(),
            writers.session,
            args.models.as_ref().map(heard_by),
        ),
        ui.clone(),
        Arc::clone(clock),
        health.clone(),
    )?;
    let reporting = ReportingStore::new(
        writers.rows.clone(),
        health,
        ui.clone(),
        saver.sender(),
        Arc::clone(clock),
    );
    // SQLite writes the database itself, so the segment rows' commits are
    // watched for a full disk too.
    let store = WatchedStore::new(reporting, Arc::clone(writers.watch), &writers.db_path);
    let session = SessionStore::new(writers.lock.clone(), store);
    let publisher = Publisher::spawn(session, segment_length())?;
    Ok((saver, publisher))
}

/// Says on screen that earlier sessions are being checked, so a long
/// salvage doesn't look like a blank, stuck screen. Only a courtesy: if
/// drawing fails, the next screen says so.
fn show_recovering(screen: &mut Screen) {
    let _ = screen.clear();
    let _ = screen.terminal().draw(|frame| {
        let area = frame.area();
        let line = ratatui::widgets::Paragraph::new(RECOVERING)
            .alignment(ratatui::layout::Alignment::Center);
        let middle = ratatui::layout::Rect {
            y: area.y + area.height / 2,
            height: 1.min(area.height),
            ..area
        };
        frame.render_widget(line, middle);
    });
}

/// The line shown while earlier sessions are checked.
pub(super) const RECOVERING: &str = "Checking earlier recordings…";

/// Why the start gives up, if a stop was asked for since the signals were
/// first listened for: the full disk, when the disk monitor's warning came
/// with it, otherwise [`STOPPED_BEFORE`]. Whatever else is waiting (the disk
/// monitor's first report, say) is put back on `ui` for the screen, after
/// the others: it's read only once the screen runs.
fn stop_asked(ui: &Sender<Event>, ui_events: &Receiver<Event>) -> Option<&'static str> {
    // Taken first, so what is put back isn't read again.
    let waiting: Vec<Event> = ui_events.try_iter().collect();
    let disk_full = waiting.iter().any(|event| {
        matches!(
            event,
            Event::Recorder(recorder::Event::Warning(Warning {
                cause: Cause::DiskFull,
                state: WarningState::Raised,
                ..
            }))
        )
    });
    let mut asked = false;
    for event in waiting {
        if matches!(event, Event::Recorder(recorder::Event::Stopping)) {
            asked = true;
        } else {
            // The receiver is the caller's, still open.
            let _ = ui.send(event);
        }
    }
    asked.then_some(if disk_full {
        STOPPED_BY_FULL_DISK
    } else {
        STOPPED_BEFORE
    })
}

/// Opens the streams once everything else has started, unless a stop was
/// asked for meanwhile; with none started, or stopped first, stops what
/// did start ([`Ready::abandon`]) and fails.
fn open_streams<B: CaptureBackend>(
    ready: Ready,
    starter: TrackStarter,
    backend: &B,
    sources: &[(TrackId, Source)],
    (ui, ui_events): (&Sender<Event>, &Receiver<Event>),
    notes: &mut Vec<String>,
) -> Result<Opened<B::Stream>, BoxError> {
    // A stop asked for while all that started: still no audio.
    if let Some(why) = stop_asked(ui, ui_events) {
        drop(starter);
        ready.abandon();
        return Err(why.into());
    }
    let streams = start_streams(starter, backend, sources, notes);
    if streams.captures.is_empty() {
        ready.abandon();
        return Err(NOTHING_TO_RECORD.into());
    }
    Ok((streams, ready))
}

/// What opening the streams came to.
struct Streams<S> {
    /// The streams that started, running.
    captures: Vec<Capture<S>>,
    /// Every track asked for, as the screen shows it: `recording` is false
    /// for those that didn't start.
    tracks: Vec<recorder::Track>,
    /// The tracks that didn't start, with the start error's text.
    failed: Vec<(TrackId, String)>,
}

/// Opens each source's stream through `starter`, one after another,
/// noting those that don't start. Returns the running captures, every
/// track asked for as the screen shows it, and those that failed to start.
fn start_streams<B: CaptureBackend>(
    starter: TrackStarter,
    backend: &B,
    sources: &[(TrackId, Source)],
    notes: &mut Vec<String>,
) -> Streams<B::Stream> {
    let mut streams = Streams {
        captures: Vec::new(),
        tracks: Vec::new(),
        failed: Vec::new(),
    };
    for (result, (track, source)) in starter.start(backend).into_iter().zip(sources) {
        streams
            .tracks
            .push(screen_track(*track, source, result.is_ok()));
        match result {
            Ok(capture) => streams.captures.push(capture),
            Err(e) => {
                notes.push(format!("not recording {source}: {e}"));
                streams.failed.push((*track, e.to_string()));
            }
        }
    }
    streams
}

/// Warns of what the start found once the streams were tried: a warning
/// for each of the `failed` tracks, then the `sleep` one, if there is one.
/// All go to the screen and the saver (`ui`, `save`) as a stream's failure
/// mid-recording does, so they reach the timeline too.
fn warn_of_start(
    failed: &[(TrackId, String)],
    sleep: Option<recorder::Event>,
    (ui, save): (&Sender<Event>, &Sender<ToSave>),
    clock: &dyn Clock,
) {
    let unstarted = failed
        .iter()
        .map(|(track, why)| not_started(*track, why.clone(), clock.now()));
    for warning in unstarted.chain(sleep) {
        to_screen(ui, save, warning, clock.now());
    }
}

/// The warning that `track`'s stream didn't start, for `why`, raised at
/// `at`: the same one a stream that fails mid-recording raises.
fn not_started(track: TrackId, why: String, at: SessionTime) -> recorder::Event {
    recorder::Event::Warning(Warning {
        cause: Cause::StreamFailed(why),
        track: Some(track),
        at,
        state: WarningState::Raised,
    })
}

/// `track`, asked to record `source`, as the screen shows it: `recording`
/// says whether its stream started.
fn screen_track(track: TrackId, source: &Source, recording: bool) -> recorder::Track {
    let role = match track_kind(track) {
        TrackKind::Microphone => TrackRole::Microphone,
        TrackKind::System => TrackRole::System,
    };
    recorder::Track {
        id: track,
        role,
        source: source_name(source),
        recording,
    }
}

/// Starts the engine, if there are models, and the live thread that
/// feeds it: the live thread's inputs, and the thread.
fn start_live(
    args: &RecordArgs,
    clock: &Arc<dyn Clock>,
    ui: &Sender<Event>,
    saver: &Saver,
) -> Result<(Sender<LiveInput>, JoinHandle<LiveEnd>), BoxError> {
    let (live_inputs, live_received) = mpsc::channel::<LiveInput>();
    let engine = match &args.models {
        Some((parakeet, vad)) => Some(start_engine(parakeet, vad, clock, &live_inputs)?),
        None => None,
    };
    let log = args.latency_log.clone().map(LatencyLog::new);
    // Each track's epochs reach the live thread from the recorder, the
    // first ones too.
    let live = spawn_live(
        Live::new(&[]),
        engine,
        live_received,
        ui.clone(),
        saver.sender(),
        Arc::clone(clock),
        log,
    )?;
    Ok((live_inputs, live))
}

/// The tracks of `sources`, ready to start: the recorder's end of each,
/// and the starter of their streams. With a latency log, the lag of each
/// track's durable position is sampled from here on.
fn prepare_recording(
    args: &RecordArgs,
    sources: &[(TrackId, Source)],
    clock: &Arc<dyn Clock>,
) -> std::io::Result<(TrackStarter, CaptureReceiver, Option<LagSamples>)> {
    let (starter, mut events) = prepare_tracks(sources, RATE, clock);
    // A pinned system device is a `Source::Device`, held to the
    // microphone's 5 s of zeros unless it's told it's the system audio.
    events.set_thresholds(SYSTEM, Thresholds::SYSTEM_AUDIO);
    let mut lag = args.latency_log.as_ref().map(|_| LagSamples::default());
    if let Some(lag) = &mut lag {
        lag.start(&events, Arc::clone(clock))?;
    }
    Ok((starter, events, lag))
}

/// What opening the streams came to, and what started before them.
type Opened<S> = (Streams<S>, Ready);

/// What a start says when no stream started.
const NOTHING_TO_RECORD: &str = "nothing to record";

/// What a start that fails before any stream opens says.
const STOPPED_BEFORE: &str = "stopped before recording started; no session was made";

/// The same stop, when the disk monitor found the disk full first.
const STOPPED_BY_FULL_DISK: &str =
    "stopped before recording started because the disk is full; no session was made";

/// The session a start made, removed again ([`discard_empty`]) when this
/// is dropped, unless it's kept: a start that fails before any audio
/// leaves no session behind.
struct Unmade {
    fs: RecordFs,
    session: SessionPaths,
    /// Cleared once the start has succeeded.
    discard: bool,
}

impl Unmade {
    /// The start succeeded: the session stays.
    fn keep(mut self) {
        self.discard = false;
    }
}

impl Drop for Unmade {
    fn drop(&mut self) {
        if self.discard {
            discard_empty(&self.fs, &self.session);
        }
    }
}

/// Everything started before the streams.
struct Ready {
    recorder: JoinHandle<Recorded>,
    publisher: Publisher,
    saver: Saver,
    live_inputs: Sender<LiveInput>,
    live: JoinHandle<LiveEnd>,
    disk: DiskMonitor<StdFs>,
    lock: SessionLock<RecordFs>,
}

impl Ready {
    /// Stops it all, in order, when no stream started: the recorder, which
    /// has heard that none did (or that none will), returns with nothing
    /// recorded, the publisher has nothing to publish, and the saver,
    /// the live thread (with the engine) and the disk monitor stop. The
    /// session is then removed, as [`Unmade`] does.
    fn abandon(self) {
        // A recorder that panicked leaves its journals, if any, for
        // salvage; `discard_empty` keeps a session with audio in it.
        drop(self.recorder.join());
        let _ = self.publisher.finish();
        let _ = self.live_inputs.send(LiveInput::Done);
        drop(self.live_inputs);
        drop(self.live.join());
        // The disk monitor holds a channel to the saver, which ends only
        // once every one is dropped.
        drop(self.disk.stop());
        drop(self.saver.finish());
        drop(self.lock);
    }
}

/// Narrows the session's row, `asked`, to the tracks of `captures`, those
/// that started, if some didn't: in the database's row, and in the row
/// kept with the audio. A failure is a note: the row names a track with
/// no audio.
fn keep_started<S>(
    rows: &NewSessionRows,
    watch: &Arc<DiskWatch<StdFs>>,
    session: &SessionPaths,
    asked: &NewSession,
    captures: &[Capture<S>],
    notes: &mut Vec<String>,
) {
    let mut row = asked.clone();
    row.tracks
        .retain(|t| captures.iter().any(|c| c.track() == t.track));
    if row.tracks.len() == asked.tracks.len() {
        return;
    }
    if !rows.set_tracks(&row.tracks) {
        notes.push(
            "the library database already lists every track asked for, \
             though not all of them recorded"
                .to_owned(),
        );
    }
    if let Err(error) = session.keep_on(&watch.fs(), &row) {
        notes.push(format!(
            "the session's tracks weren't kept with its audio: {error}"
        ));
    }
}

/// Keeps `choice`, what Setup chose beyond the audio, in the session
/// directory `dir` on `fs` (the recording's watched filesystem) for its
/// clean-up. It's kept once the streams have started, so a start that
/// fails has nothing more to remove; a session a crash ends before then
/// uses no packs and the local decider. A failure is the note returned,
/// which says what clean-up will use: the recording goes on without it.
fn keep_choice<F: Fs>(fs: &F, dir: &Path, choice: Option<&SessionChoice>) -> Option<String> {
    let error = choice::write(fs, dir, choice?).err()?;
    // A write that failed after its rename may have left the choice in
    // place: cleared, so the note says what clean-up will do.
    Some(match choice::clear(fs, dir) {
        Ok(()) => format!(
            "the session's subject and engine weren't kept, so it uses no \
             pack and the local decider: {error}"
        ),
        Err(cleared) => format!(
            "the session's subject and engine may not have been kept, so it \
             may use no pack and the local decider: {error}; clearing it \
             failed too: {cleared}"
        ),
    })
}

/// A failed start, with the recovery notes it collected first.
#[derive(Debug)]
struct StartupFailure {
    /// What stopped the new recording from starting.
    error: BoxError,
    /// What recovery found in earlier sessions.
    notes: Vec<String>,
}

impl std::fmt::Display for StartupFailure {
    /// Shows the startup failure followed by the earlier recovery notes.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}; {}", self.error, self.notes.join("; "))
    }
}

impl std::error::Error for StartupFailure {
    /// Keeps the original startup error available to callers.
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(self.error.as_ref())
    }
}

/// Leaves the original cause intact when recovery added nothing.
fn startup_failure(error: BoxError, notes: Vec<String>) -> BoxError {
    if notes.is_empty() {
        error
    } else {
        Box::new(StartupFailure { error, notes })
    }
}

/// Recovers earlier sessions, then watches the disk for this start and
/// counts it in the library (see [`count_recording`]).
fn recover(
    library: &Library,
    args: &RecordArgs,
    notes: &mut Vec<String>,
) -> Result<(Arc<DiskWatch<StdFs>>, RecordingLock<RecordFs>), BoxError> {
    let ballast_len = ballast_length(args);
    // A ballast cut short by a crash at the last stop left its temp file:
    // it would take this recording's room until the next stop.
    if let Err(e) = Ballast::remove_unfinished(&StdFs, &args.data) {
        notes.push(format!("an unfinished ballast couldn't be removed: {e}"));
    }
    let recovery = startup_watch(&StdFs, &args.data, ballast_len)?;
    for salvaged in library.salvage_watched(segment_length(), &recovery)? {
        notes.push(salvage_note(&salvaged));
    }
    // Recovery has its own watch: a full disk it got past mustn't stop
    // the new recording. Hold whatever ballast is still there.
    let watch = startup_watch(&StdFs, &args.data, ballast_len)?;
    let recording = count_recording(library, &watch)?;
    Ok((watch, recording))
}

/// A space failure rejects this start; other title failures remain notes.
fn keep_before_recording<S: Fs + Clone + 'static>(
    watch: &Arc<DiskWatch<S>>,
    session: &SessionPaths,
    row: &NewSession,
    notes: &mut Vec<String>,
) -> Result<(), BoxError> {
    if let Err(error) = keep_session(watch, session, row) {
        if is_disk_full(&error) {
            return Err(start_error(error));
        }
        notes.push(format!(
            "the session's title and tracks weren't kept with its audio: {error}"
        ));
    }
    Ok(())
}

/// Keeps the new row before recording starts, with one full-disk retry.
fn keep_session<S: Fs + Clone + 'static>(
    watch: &Arc<DiskWatch<S>>,
    session: &SessionPaths,
    row: &NewSession,
) -> std::io::Result<()> {
    let write = || session.keep_on(&watch.fs(), row);
    let kept = retry_start(write(), watch, write);
    if let Err(error) = kept {
        if is_disk_full(&error) {
            discard_empty(&watch.fs(), session);
        }
        return Err(error);
    }
    Ok(())
}

/// Makes the session through the watch, retrying after the ballast freed.
fn create_session<S: Fs + Clone + 'static>(
    library: &Library,
    watch: &Arc<DiskWatch<S>>,
) -> Result<SessionPaths, BoxError> {
    let first = library.create_on(&watch.fs());
    retry_start(first, watch, || library.create_on(&watch.fs())).map_err(start_error)
}

/// Retries a startup operation once if freeing the ballast made room.
fn retry_start<S: Fs + Clone, T>(
    first: std::io::Result<T>,
    watch: &DiskWatch<S>,
    again: impl FnOnce() -> std::io::Result<T>,
) -> std::io::Result<T> {
    if first.as_ref().is_err_and(is_disk_full)
        && watch
            .full()
            .is_some_and(|f| f.ballast == nota_recorder::disk::Freed::Freed)
    {
        again()
    } else {
        first
    }
}

/// Says plainly when starting failed for want of space.
fn start_error(error: std::io::Error) -> BoxError {
    if is_disk_full(&error) {
        "the disk is full: free some space".into()
    } else {
        error.into()
    }
}

/// Counts the recording in `library` for as long as it runs, so no moment
/// of any session plays meanwhile; refused while one is playing. It comes
/// before the session is made, so a refused start leaves none behind, and
/// after recovery, whose watch frees the ballast if the lock's directory
/// (made the first time) finds the disk full.
fn count_recording(
    library: &Library,
    watch: &Arc<DiskWatch<StdFs>>,
) -> Result<RecordingLock<RecordFs>, BoxError> {
    let recordings = library.recordings_on(watch.fs());
    retry_start(recordings.record(), watch, || recordings.record()).map_err(|e| {
        if e.kind() == std::io::ErrorKind::WouldBlock {
            "a moment of a session is playing: stop it, then record".into()
        } else if is_disk_full(&e) {
            start_error(e)
        } else {
            Box::new(LockRefused {
                dir: recordings.dir().to_path_buf(),
                source: e,
            })
        }
    })
}

/// The library's recording lock couldn't be taken, for another reason than
/// a moment playing: what's at its directory, and why.
#[derive(Debug)]
struct LockRefused {
    /// The lock's directory, for the user to look at.
    dir: PathBuf,
    source: std::io::Error,
}

impl std::fmt::Display for LockRefused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "the library's recording lock {} can't be taken: {}",
            self.dir.display(),
            self.source
        )
    }
}

impl std::error::Error for LockRefused {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.source)
    }
}

/// Opens the new writer before any track can record audio.
fn open_session(
    session: &SessionPaths,
    watch: &Arc<DiskWatch<StdFs>>,
    clock: &Arc<dyn Clock>,
) -> Result<(SessionLock<RecordFs>, SessionWriter<RecordFs>), BoxError> {
    let lock = SessionDir::new(session.id, watch.fs(), &session.audio())
        .lock()
        .map_err(start_error)?;
    let writer = SessionWriter::open(&lock, RATE, segment_length(), Arc::clone(clock))?;
    // Inline for one track, the path the crash tests sweep; a thread per
    // track once a second starts (see `nota_recorder::capture`).
    Ok((lock, writer.with_syncing(Syncing::Auto)))
}

/// Tests keep a smaller ballast for their short recordings.
fn ballast_length(args: &RecordArgs) -> u64 {
    if args.tone {
        TONE_BALLAST_LEN
    } else {
        BALLAST_LEN
    }
}

/// Where the disk monitor's reports go: the screen, the saver (for the
/// timeline) and the clock that times them.
struct Reporting {
    ui: Sender<Event>,
    save: Sender<ToSave>,
    clock: Arc<dyn Clock>,
}

impl Reporting {
    /// Reports to `ui` and `saver`, timed by `clock`.
    fn new(ui: &Sender<Event>, saver: &Saver, clock: &Arc<dyn Clock>) -> Self {
        Self {
            ui: ui.clone(),
            save: saver.sender(),
            clock: Arc::clone(clock),
        }
    }
}

/// Starts the disk monitor for a recording of `tracks` tracks into
/// `audio`, with the ballast in the data directory, its `reports` going
/// where [`Reporting`] says.
fn watch_disk(
    args: &RecordArgs,
    audio: &Path,
    tracks: usize,
    watch: &Arc<DiskWatch<StdFs>>,
    reports: Reporting,
) -> std::io::Result<DiskMonitor<StdFs>> {
    let config = MonitorConfig {
        data_dir: args.data.clone(),
        audio_dir: audio.to_path_buf(),
        usage: Usage::new(tracks, RATE, segment_length()),
        ballast_len: ballast_length(args),
        interval: CHECK_INTERVAL,
    };
    DiskMonitor::spawn(Arc::clone(watch), config, disk_reports(reports))
}

/// Turns what the disk monitor reports into the screens' events: the
/// space, the low-disk warning, and on a full disk its warning and the
/// stop. The warnings go to the timeline too.
fn disk_reports(reporting: Reporting) -> impl FnMut(DiskReport) + Send {
    let Reporting { ui, save, clock } = reporting;
    move |report| {
        let warning = |cause, state| {
            recorder::Event::Warning(Warning {
                cause,
                track: None,
                at: clock.now(),
                state,
            })
        };
        let events = match report {
            DiskReport::Space(disk) => vec![recorder::Event::Disk(disk)],
            DiskReport::Low(state) => vec![warning(Cause::DiskLow, state)],
            DiskReport::Full(_) => vec![
                warning(Cause::DiskFull, WarningState::Raised),
                recorder::Event::Stopping,
            ],
            // A disk that couldn't be checked is in the summary, as is a
            // start with no ballast (`DiskSummary::started_without_ballast`);
            // neither reaches the screen.
            DiskReport::Unchecked(_) | DiskReport::Ballast(_) => Vec::new(),
        };
        for event in events {
            to_screen(&ui, &save, event, clock.now());
        }
    }
}

/// The recorder thread: records every track into `writer` until every
/// stream has ended (or recording fails), handing finished journals to the
/// publisher's `queue` and everything else to the live thread, and never
/// waiting on either. Then it closes the screen.
fn spawn_recorder(
    mut writer: SessionWriter<RecordFs>,
    events: CaptureReceiver,
    queue: PublishQueue,
    live_inputs: Sender<LiveInput>,
    ui: Sender<Event>,
) -> std::io::Result<JoinHandle<Recorded>> {
    thread::Builder::new()
        .name("nota-recorder".into())
        .spawn(move || -> Recorded {
            let mut failures = 0;
            let mut lost = Vec::new();
            let mut warned = Vec::new();
            let mut reported = Reported::default();
            // Every track joins as its stream starts.
            let result = record_tracks(&mut writer, &mut [], &events, &mut |track, e| {
                match e {
                    RecorderEvent::Finished(journals) => {
                        // A refused batch stays on disk for salvage.
                        let _sent = queue.send(journals);
                    }
                    e => {
                        match &e {
                            RecorderEvent::JournalFailed(_) => failures += 1,
                            RecorderEvent::CaptureFailed(error) => {
                                lost.push(format!("{}: {error}", track_name(track)));
                            }
                            RecorderEvent::Capture { notice, .. } => {
                                warned.extend(
                                    capture_warning(track, notice)
                                        .filter(|note| reported.is_new(track, note)),
                                );
                            }
                            _ => {}
                        }
                        let _ = live_inputs.send(LiveInput::Recorder(track, e));
                    }
                }
            });
            // Every stream has ended, or recording failed: the screen has
            // nothing more to show, so close it and stop.
            let _ = ui.send(Event::Recorder(recorder::Event::Stopping));
            Recorded {
                writer,
                how_it_ended: result,
                journal_failures: failures,
                failed_streams: lost,
                warned,
            }
        })
}

/// What the summary says of a notice from `track`'s stream, if it's a
/// warning: the unwatched device's text says what it is, and a backend's
/// is given its place. A host that never watches and a note the listener
/// can't act on are here too, since the screen keeps neither for the rest
/// of the recording. The audio server's words are written to the terminal,
/// so their control characters are left out; the timeline keeps them as
/// they came.
fn capture_warning(track: Option<TrackId>, notice: &CaptureNotice) -> Option<String> {
    let plain = |why: &str| why.chars().filter(|c| !c.is_control()).collect::<String>();
    match notice {
        CaptureNotice::Unwatched(why) | CaptureNotice::NotWatching(why) => {
            Some(format!("{}: {}", track_name(track), plain(why)))
        }
        CaptureNotice::Noted(why) => Some(format!(
            "{}: capture note: {}",
            track_name(track),
            plain(why)
        )),
        CaptureNotice::Warning(why) => Some(format!(
            "{}: capture warning: {}",
            track_name(track),
            plain(why)
        )),
        CaptureNotice::Overrun
        | CaptureNotice::RouteChanged
        | CaptureNotice::Suspended
        | CaptureNotice::Drifted(_) => None,
    }
}

/// What the summary says of one salvaged session.
fn salvage_note(salvaged: &Salvaged) -> String {
    match salvaged {
        Salvaged::Done(id, aside) => {
            format!("salvaged session {}{}", id.get(), set_aside_part(aside))
        }
        Salvaged::Left(id, aside, held) => {
            let notes = held_notes(held);
            let why = if notes.is_empty() {
                "some of its journals are still to publish".to_owned()
            } else {
                notes.join("; ")
            };
            format!(
                "salvaged session {}: {why}{}",
                id.get(),
                set_aside_part(aside)
            )
        }
        Salvaged::InUse(id) => format!("session {} is in use; not salvaged", id.get()),
        Salvaged::Failed(id, e, done) => {
            // What it did before it failed: a published journal it couldn't
            // delete is named as published, not left to look unsaved.
            let notes = held_notes(done);
            let held = if notes.is_empty() {
                String::new()
            } else {
                format!("; {}", notes.join("; "))
            };
            format!("salvaging session {} failed: {e}{held}", id.get())
        }
    }
}

/// The end of a salvage note naming the journals set aside as damaged, or
/// nothing if there were none.
fn set_aside_part(aside: &[PathBuf]) -> String {
    match aside {
        [] => String::new(),
        [_] => format!(
            "; a journal was damaged, so part of it wasn't published: {} is kept",
            file_names(aside)
        ),
        _ => format!(
            "; journals were damaged, so parts of it weren't published: {} are kept",
            file_names(aside)
        ),
    }
}

/// This session's row: its title and every track asked for.
fn session_row(setup: &Setup, id: SessionId, sources: &[(TrackId, Source)]) -> NewSession {
    NewSession {
        id,
        title: Some(setup.title.clone()),
        language: None,
        // When it started, for its date; read once, here.
        started_at: wall_now(),
        tracks: sources
            .iter()
            .map(|(track, source)| Track {
                track: *track,
                kind: track_kind(*track),
                source: Some(source_name(source)),
            })
            .collect(),
    }
}

/// The engine that hears the live text, and its model: the Parakeet
/// directory's name.
pub(super) fn heard_by((parakeet, _): &(PathBuf, PathBuf)) -> (String, String) {
    let model = parakeet.file_name().map_or_else(
        || "parakeet".to_owned(),
        |n| n.to_string_lossy().into_owned(),
    );
    ("sherpa-onnx".to_owned(), model)
}

/// How the saver stores each item: in session `session`, adding its row
/// first if nothing has yet. Text is stored with its words, as heard by
/// `heard_by`'s engine and model.
fn saving(
    rows: NewSessionRows,
    session: SessionId,
    heard_by: Option<(String, String)>,
) -> impl FnMut(&ToSave) -> Result<(), nota_store::StoreError> + Send + 'static {
    move |item| {
        rows.added(session)?;
        rows.db().with(|db| match item {
            ToSave::Heard(utterance, words) => {
                // Text comes only from an engine, which has models.
                let (engine, model) = heard_by
                    .clone()
                    .unwrap_or_else(|| ("unknown".to_owned(), "unknown".to_owned()));
                let heard = Heard {
                    utterance: utterance.clone(),
                    engine,
                    model,
                    words: words.clone(),
                };
                db.add_utterance(session, &heard).map(drop)
            }
            ToSave::Annotation(annotation) => db.add_annotation(session, annotation),
            ToSave::Event(event) => db.add_event(session, event),
        })
    }
}

/// Starts the engine, with its events passed to the live thread.
fn start_engine(
    parakeet: &Path,
    vad: &Path,
    clock: &Arc<dyn Clock>,
    live: &Sender<LiveInput>,
) -> Result<EngineSupervisor, BoxError> {
    let command = EngineCommand {
        program: std::env::current_exe()?,
        args: vec![
            "engine".into(),
            "asr".into(),
            "--parakeet".into(),
            parakeet.as_os_str().to_owned(),
            "--vad".into(),
            vad.as_os_str().to_owned(),
        ],
    };
    let (supervisor, events) =
        EngineSupervisor::start(EngineConfig::new(command), Arc::clone(clock))?;
    let live = live.clone();
    thread::Builder::new()
        .name("nota-engine-events".into())
        .spawn(move || {
            for event in events {
                if live.send(LiveInput::Engine(event)).is_err() {
                    break;
                }
            }
        })?;
    Ok(supervisor)
}

/// What `input` captures: the device it names, or `default`, the source
/// that follows the system's default.
pub(crate) fn source_of(input: &Input, default: Source) -> Source {
    match input {
        Input::Default => default,
        Input::Device(name) => Source::Device(name.clone()),
    }
}

/// Each track `setup` asks for, as [`sources`] gives them, or an error if
/// it asks for none: then there's nothing to record.
fn asked_sources(setup: &Setup) -> Result<Vec<(TrackId, Source)>, BoxError> {
    let sources = sources(setup);
    if sources.is_empty() {
        return Err("nothing to record".into());
    }
    Ok(sources)
}

/// Each track `setup` asks for, with its source as `setup` chose it: the
/// microphone's, then the system audio's. A track the setup leaves out is
/// not recorded.
fn sources(setup: &Setup) -> Vec<(TrackId, Source)> {
    [
        (MIC, setup.mic.as_ref(), Source::Microphone),
        (SYSTEM, setup.system.as_ref(), Source::SystemAudio),
    ]
    .into_iter()
    .filter_map(|(track, input, default)| Some((track, source_of(input?, default))))
    .collect()
}

/// The setup the last session recorded with: its title, and each track's
/// source, as [`source_name`] named it in the library. A track it didn't
/// record (a stream that didn't start) follows the default, and both
/// tracks are asked for: the rows can't say whether one was left out on
/// purpose (Setup's own choice is kept apart, see `app`). `None` if
/// there's no last session, or the library database can't be read.
pub(crate) fn last_setup(library: &Library) -> Option<Setup> {
    let (session, tracks) = library
        .db()
        .with(|db| {
            let Some(last) = db.sessions()?.pop() else {
                return Ok(None);
            };
            let tracks = db.tracks(last.id)?;
            Ok(Some((last, tracks)))
        })
        .ok()??;
    let input = |kind: TrackKind, default: &str| {
        let source = tracks
            .iter()
            .find(|t| t.kind == kind)
            .and_then(|t| t.source.as_deref());
        match source {
            Some(name) if name != default => Input::Device(name.to_owned()),
            _ => Input::Default,
        }
    };
    Some(Setup {
        title: session.title.unwrap_or_else(|| "Recording".to_owned()),
        mic: Some(input(
            TrackKind::Microphone,
            &source_name(&Source::Microphone),
        )),
        system: Some(input(TrackKind::System, &source_name(&Source::SystemAudio))),
    })
}

/// What a track records.
const fn track_kind(track: TrackId) -> TrackKind {
    if track.get() == SYSTEM.get() {
        TrackKind::System
    } else {
        TrackKind::Microphone
    }
}

/// How the footer names a source.
fn source_name(source: &Source) -> String {
    match source {
        Source::SystemAudio => "system audio".to_owned(),
        Source::Microphone => "mic".to_owned(),
        Source::Device(name) => name.clone(),
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    /// A warning, as the disk monitor sends its first one.
    fn low_disk() -> Event {
        Event::Recorder(recorder::Event::Warning(Warning {
            cause: Cause::DiskLow,
            track: None,
            at: SessionTime::ZERO,
            state: WarningState::Raised,
        }))
    }

    /// With no stop asked, whatever else is waiting is still there for the
    /// screen afterwards, in order: the disk monitor's first report would
    /// otherwise be lost.
    #[test]
    fn looking_for_a_stop_leaves_the_other_events_for_the_screen() {
        let (ui, waiting) = mpsc::channel::<Event>();
        let disk = Event::Recorder(recorder::Event::Disk(recorder::Disk {
            free_bytes: 7,
            left: None,
        }));
        ui.send(disk.clone()).unwrap();
        ui.send(low_disk()).unwrap();
        assert_eq!(stop_asked(&ui, &waiting), None);
        assert_eq!(waiting.try_iter().collect::<Vec<_>>(), [disk, low_disk()]);
    }

    /// A stop is found among the other events, taken off the channel, and
    /// the others stay.
    #[test]
    fn a_stop_is_found_among_the_other_events_and_they_stay() {
        let (ui, waiting) = mpsc::channel::<Event>();
        ui.send(low_disk()).unwrap();
        ui.send(Event::Recorder(recorder::Event::Stopping)).unwrap();
        assert_eq!(stop_asked(&ui, &waiting), Some(STOPPED_BEFORE));
        assert_eq!(waiting.try_iter().collect::<Vec<_>>(), [low_disk()]);
        // Asked once: nothing is left to ask again.
        assert_eq!(stop_asked(&ui, &waiting), None);
    }

    /// The disk monitor's full-disk warning, then its stop, as `disk_reports`
    /// sends them: the start says the disk is full, and the warning stays for
    /// the screen.
    #[test]
    fn a_stop_that_came_with_a_full_disk_says_the_disk_is_full() {
        let (ui, waiting) = mpsc::channel::<Event>();
        let full = Event::Recorder(recorder::Event::Warning(Warning {
            cause: Cause::DiskFull,
            track: None,
            at: SessionTime::ZERO,
            state: WarningState::Raised,
        }));
        ui.send(full.clone()).unwrap();
        ui.send(Event::Recorder(recorder::Event::Stopping)).unwrap();
        let why = stop_asked(&ui, &waiting).unwrap();
        assert_eq!(why, STOPPED_BY_FULL_DISK);
        assert!(why.contains("disk is full"));
        assert_eq!(waiting.try_iter().collect::<Vec<_>>(), [full]);
    }

    /// A track the setup leaves out isn't asked for, and a setup that
    /// leaves out both asks for none, which `start` refuses before it makes
    /// a session.
    #[test]
    fn a_track_left_out_of_the_setup_is_not_recorded() {
        let mut setup = Setup {
            title: "Workshop".to_owned(),
            mic: Some(Input::Default),
            system: None,
        };
        assert_eq!(sources(&setup), [(MIC, Source::Microphone)]);
        setup.mic = None;
        setup.system = Some(Input::Device("speakers.monitor".to_owned()));
        assert_eq!(
            sources(&setup),
            [(SYSTEM, Source::Device("speakers.monitor".to_owned()))]
        );
        setup.system = None;
        assert_eq!(sources(&setup), []);
    }

    /// The setup a start command carries decides what each track records.
    #[test]
    fn the_setup_chooses_each_track_s_source() {
        let mut setup = Setup {
            title: "Workshop".to_owned(),
            mic: Some(Input::Default),
            system: Some(Input::Default),
        };
        assert_eq!(
            sources(&setup),
            [(MIC, Source::Microphone), (SYSTEM, Source::SystemAudio)]
        );
        setup.mic = Some(Input::Device("usb-mic".to_owned()));
        setup.system = Some(Input::Device("speakers.monitor".to_owned()));
        assert_eq!(
            sources(&setup),
            [
                (MIC, Source::Device("usb-mic".to_owned())),
                (SYSTEM, Source::Device("speakers.monitor".to_owned()))
            ]
        );
    }

    /// The saver's writes add the session's row if nothing has yet, then
    /// store text as heard by the engine and model the models name, and
    /// marks and notes, in the session.
    #[test]
    #[expect(clippy::disallowed_methods, reason = "test scaffolding")]
    fn the_saver_stores_text_and_annotations_in_the_session() {
        use nota_core::Utterance;
        use nota_core::recorder::Mark;
        use nota_store::Annotation;

        let root = std::env::temp_dir().join(format!("nota-saving-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let library = Library::open(&root).unwrap();
        let id = SessionId::new(3);
        let rows = NewSessionRows::new(
            library.db().clone(),
            NewSession {
                id,
                title: Some("Workshop".to_owned()),
                language: None,
                started_at: None,
                tracks: Vec::new(),
            },
        );
        let models = (
            PathBuf::from("/models/parakeet-tdt-0.6b-v3-int8"),
            PathBuf::from("/models/silero_vad.onnx"),
        );
        let mut write = saving(rows, id, Some(heard_by(&models)));
        let at = SessionTime::from_nanos(2_000_000_000);
        let heard = Utterance::new(SYSTEM, at, at, "welcome".to_owned()).unwrap();
        write(&ToSave::Heard(heard.clone(), Vec::new())).unwrap();
        write(&ToSave::Annotation(Annotation::Mark(Mark { at }))).unwrap();

        let stored = library
            .db()
            .with(|db| {
                Ok((
                    db.session(id)?,
                    db.utterances(id)?,
                    db.annotations(id)?,
                    db.revisions(id)?,
                ))
            })
            .unwrap();
        let (session, utterances, annotations, revisions) = stored;
        assert_eq!(session.unwrap().title.as_deref(), Some("Workshop"));
        assert_eq!(utterances.len(), 1);
        assert_eq!(utterances[0].heard.utterance, heard);
        assert_eq!(utterances[0].heard.engine, "sherpa-onnx");
        assert_eq!(utterances[0].heard.model, "parakeet-tdt-0.6b-v3-int8");
        assert!(utterances[0].heard.words.is_empty());
        assert_eq!(annotations, [Annotation::Mark(Mark { at })]);
        // Revisions are of the final pass's text: the heard text makes none.
        assert!(revisions.is_empty(), "{revisions:?}");
        let _ = std::fs::remove_dir_all(&root);
    }

    /// A live utterance, placed by the live thread through its track's
    /// epoch and stored by the saver's writes, reads back from the store
    /// with its words, each in session time within the utterance's span.
    #[test]
    #[expect(clippy::disallowed_methods, reason = "test scaffolding")]
    fn a_live_utterance_is_stored_with_its_words_in_session_time() {
        use nota_core::messages::{HeardWord, Transcript};
        use nota_core::{SampleIndex, SampleRange};
        use nota_recorder::engine::EngineEvent;

        let root = std::env::temp_dir().join(format!("nota-saving-words-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let library = Library::open(&root).unwrap();
        let id = SessionId::new(4);
        let rows = NewSessionRows::new(
            library.db().clone(),
            NewSession {
                id,
                title: None,
                language: None,
                started_at: None,
                tracks: Vec::new(),
            },
        );
        let models = (PathBuf::from("/models/parakeet"), PathBuf::from("/vad"));
        let mut write = saving(rows, id, Some(heard_by(&models)));

        // The system audio opened 2 s into the session, at 16 kHz.
        let s = SessionTime::from_nanos;
        let mut timeline = nota_core::TrackTimeline::new(SYSTEM);
        timeline
            .open_epoch(s(2_000_000_000), SampleIndex::ZERO, RATE)
            .unwrap();
        let mut live = Live::new(&[timeline]);
        let range = |a, b| SampleRange::new(SampleIndex::new(a), SampleIndex::new(b)).unwrap();
        let word = |text: &str, a, b| HeardWord::new(text.to_owned(), range(a, b)).unwrap();
        let transcript = Transcript::new(SYSTEM, range(8_000, 40_000), "hello there".into())
            .unwrap()
            .with_words(vec![
                word("hello", 16_000, 24_000).with_log_prob(nota_core::LogProb::new(-0.75)),
                word("there", 24_000, 32_000),
            ])
            .unwrap();
        let actions = live.engine(EngineEvent::Transcript(transcript));
        let (utterance, words) = actions.heard.unwrap();
        write(&ToSave::Heard(utterance, words)).unwrap();

        let stored = library.db().with(|db| db.utterances(id)).unwrap();
        assert_eq!(stored.len(), 1);
        let heard = &stored[0].heard;
        let u = &heard.utterance;
        assert_eq!((u.start(), u.end()), (s(2_500_000_000), s(4_500_000_000)));
        let words: Vec<_> = heard
            .words
            .iter()
            .map(|w| (w.text(), w.start(), w.end()))
            .collect();
        assert_eq!(
            words,
            [
                ("hello", s(3_000_000_000), s(3_500_000_000)),
                ("there", s(3_500_000_000), s(4_000_000_000)),
            ]
        );
        for w in &heard.words {
            assert!(u.start() <= w.start() && w.end() <= u.end(), "{w:?}");
        }
        // Each word keeps the log-probability it was heard with, or none.
        let scores: Vec<_> = heard.words.iter().map(nota_core::Word::log_prob).collect();
        assert_eq!(scores, [nota_core::LogProb::new(-0.75), None]);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// Where [`saving_crash_child`] works, when it's run as the child.
    const CRASH_DIR: &str = "NOTA_SAVING_CRASH_DIR";

    /// What the crash child stores.
    fn crash_heard() -> Option<nota_core::Utterance> {
        let at = SessionTime::from_nanos(3_000_000_000);
        nota_core::Utterance::new(MIC, at, at, "said before the kill".to_owned())
    }

    /// The child of [`text_stored_before_a_kill_is_there_after_salvage`]:
    /// starts a session, stores text and a mark through the saver's
    /// writes, says so, and waits to be killed. Does nothing unless run
    /// as that child.
    #[test]
    #[expect(clippy::disallowed_methods, reason = "test scaffolding")]
    fn saving_crash_child() {
        use nota_core::recorder::Mark;
        use nota_store::Annotation;

        let Some(root) = std::env::var_os(CRASH_DIR).map(PathBuf::from) else {
            return;
        };
        let library = Library::open(&root).unwrap();
        let session = library.create().unwrap();
        let rows = NewSessionRows::new(
            library.db().clone(),
            NewSession {
                id: session.id,
                title: Some("Workshop".to_owned()),
                language: None,
                started_at: None,
                tracks: Vec::new(),
            },
        );
        let models = (PathBuf::from("/m/parakeet"), PathBuf::from("/m/vad"));
        let mut write = saving(rows, session.id, Some(heard_by(&models)));
        write(&ToSave::Heard(crash_heard().unwrap(), Vec::new())).unwrap();
        let at = crash_heard().unwrap().start();
        write(&ToSave::Annotation(Annotation::Mark(Mark { at }))).unwrap();
        std::fs::write(root.join("stored"), b"").unwrap();
        let (_keep, never) = mpsc::channel::<()>();
        let _ = never.recv_timeout(std::time::Duration::from_secs(60));
    }

    /// Acceptance (GAI-310): text the saver committed before nota was
    /// killed outright is there after the next start's salvage. (Salvage
    /// leaves this session's state alone: it has no audio yet, as a session
    /// another nota has just made.)
    #[test]
    #[expect(clippy::disallowed_methods, reason = "test scaffolding")]
    fn text_stored_before_a_kill_is_there_after_salvage() {
        use nota_core::recorder::Mark;
        use nota_store::Annotation;

        let root = std::env::temp_dir().join(format!("nota-saving-kill-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let mut child = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "record::start::tests::saving_crash_child",
                "--nocapture",
            ])
            .env(CRASH_DIR, &root)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let stored = root.join("stored");
        let (_keep, never) = mpsc::channel::<()>();
        for _ in 0..1_000 {
            if stored.exists() {
                break;
            }
            let _ = never.recv_timeout(std::time::Duration::from_millis(20));
        }
        assert!(stored.exists(), "the child never stored its text");
        child.kill().unwrap();
        let status = child.wait().unwrap();
        assert!(!status.success(), "{status:?}");

        let library = Library::open(&root).unwrap();
        library.salvage_all(segment_length()).unwrap();
        let id = SessionId::new(1);
        let (session, utterances, annotations) = library
            .db()
            .with(|db| Ok((db.session(id)?, db.utterances(id)?, db.annotations(id)?)))
            .unwrap();
        assert_eq!(session.unwrap().title.as_deref(), Some("Workshop"));
        assert_eq!(utterances.len(), 1);
        assert_eq!(utterances[0].heard.utterance, crash_heard().unwrap());
        assert_eq!(
            annotations,
            [Annotation::Mark(Mark {
                at: crash_heard().unwrap().start()
            })]
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    /// A logind that refuses the sleep lock.
    struct Refuses;

    impl Logind for Refuses {
        fn inhibit_sleep(&self) -> Result<inhibit::SleepLock, inhibit::SleepNotHeld> {
            Err(inhibit::SleepNotHeld::new("access denied"))
        }
    }

    /// A timeline entry for `happened` on `track`, at `at` ms.
    fn entry(
        at: u64,
        track: Option<TrackId>,
        happened: nota_store::Happened,
    ) -> nota_store::TimelineEvent {
        nota_store::TimelineEvent {
            at: SessionTime::from_nanos(at * 1_000_000),
            track,
            happened,
        }
    }

    /// The live thread's side of the timeline test. In a module of its
    /// own, so its helper counts as test code to clippy.
    #[cfg(test)]
    mod feeding {
        use super::*;

        /// Hands the live thread, as the recorder would, a stalled microphone,
        /// a quiet system track, a lost device, a watch lost while the
        /// microphone has no audio, and a wake from suspend, and waits for it
        /// to be done: its changes go to `ui` and `saver`.
        pub(super) fn through_live(saver: &Saver, ui: &Sender<Event>, clock: &Arc<dyn Clock>) {
            use nota_core::messages::AudioChunk;
            use nota_core::recorder::DeviceChange;
            use nota_core::{SampleIndex, TrackTimeline};
            use nota_recorder::capture::CaptureNotice;
            use nota_recorder::detect::Condition;

            let mut timeline = TrackTimeline::new(MIC);
            timeline
                .open_epoch(SessionTime::ZERO, SampleIndex::ZERO, RATE)
                .unwrap();
            let (inputs, received) = mpsc::channel();
            let live = spawn_live(
                Live::new(&[timeline]),
                None,
                received,
                ui.clone(),
                saver.sender(),
                Arc::clone(clock),
                None,
            )
            .unwrap();
            let at = |ms: u64| SessionTime::from_nanos(ms * 1_000_000);
            let detected = |track, condition, at| {
                LiveInput::Recorder(
                    Some(track),
                    RecorderEvent::Detected {
                        condition,
                        state: WarningState::Raised,
                        at,
                    },
                )
            };
            inputs
                .send(detected(MIC, Condition::Stalled, at(1_000)))
                .unwrap();
            inputs
                .send(detected(SYSTEM, Condition::Quiet, at(2_000)))
                .unwrap();
            let lost = RecorderEvent::Device {
                change: DeviceChange::Lost,
                at: at(3_000),
            };
            inputs.send(LiveInput::Recorder(Some(MIC), lost)).unwrap();
            // Dated when the stream reported it, not where the microphone's
            // audio ends: it has none yet.
            let unwatched = RecorderEvent::Capture {
                notice: CaptureNotice::Unwatched("watch lost".into()),
                at: at(3_500),
            };
            inputs
                .send(LiveInput::Recorder(Some(MIC), unwatched))
                .unwrap();
            inputs
                .send(LiveInput::Recorder(
                    Some(MIC),
                    RecorderEvent::Capture {
                        notice: CaptureNotice::Suspended,
                        // Stamped as the first audio after the wake is sent.
                        at: at(4_000),
                    },
                ))
                .unwrap();
            // The first audio after the suspend, 4 s in, says the sleep ended.
            let woke =
                AudioChunk::new(MIC, SampleIndex::new(64_000), RATE, vec![1; 16_000]).unwrap();
            inputs
                .send(LiveInput::Recorder(Some(MIC), RecorderEvent::Audio(woke)))
                .unwrap();
            inputs.send(LiveInput::Done).unwrap();
            drop(inputs);
            live.join().unwrap();
        }

        /// Hands the live thread a microphone whose audio ends at 60 s and
        /// whose watch is lost at 90 s, the stream having stalled between,
        /// and waits for it to be done: its changes go to `ui` and `saver`.
        pub(super) fn stalled_then_unwatched(
            saver: &Saver,
            ui: &Sender<Event>,
            clock: &Arc<dyn Clock>,
        ) {
            use nota_core::messages::AudioChunk;
            use nota_core::{SampleIndex, TrackTimeline};
            use nota_recorder::capture::CaptureNotice;

            let mut timeline = TrackTimeline::new(MIC);
            timeline
                .open_epoch(SessionTime::ZERO, SampleIndex::ZERO, RATE)
                .unwrap();
            let (inputs, received) = mpsc::channel();
            let live = spawn_live(
                Live::new(&[timeline]),
                None,
                received,
                ui.clone(),
                saver.sender(),
                Arc::clone(clock),
                None,
            )
            .unwrap();
            let sixty_seconds = usize::try_from(RATE.hz() * 60).unwrap();
            let audio = AudioChunk::new(MIC, SampleIndex::ZERO, RATE, vec![1; sixty_seconds]);
            inputs
                .send(LiveInput::Recorder(
                    Some(MIC),
                    RecorderEvent::Audio(audio.unwrap()),
                ))
                .unwrap();
            let unwatched = RecorderEvent::Capture {
                notice: CaptureNotice::Unwatched("watch lost".into()),
                at: SessionTime::from_nanos(90_000_000_000),
            };
            inputs
                .send(LiveInput::Recorder(Some(MIC), unwatched))
                .unwrap();
            inputs.send(LiveInput::Done).unwrap();
            drop(inputs);
            live.join().unwrap();
        }
    }

    use feeding::{stalled_then_unwatched, through_live};

    /// Acceptance (GAI-471): a microphone whose audio ends at 60 s, which
    /// then stalls and loses its watch at 90 s, has the warning's row on
    /// the session's timeline at 90 s, not where its audio ends.
    #[test]
    #[expect(clippy::disallowed_methods, reason = "test scaffolding")]
    fn a_capture_warning_is_stored_at_the_time_the_stream_reported_it() {
        use nota_core::FakeClock;
        use nota_store::Happened;

        let root = std::env::temp_dir().join(format!("nota-unwatched-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let library = Library::open(&root).unwrap();
        let id = SessionId::new(5);
        let rows = NewSessionRows::new(library.db().clone(), NewSession::bare(id));
        let fake = Arc::new(FakeClock::new(SessionTime::from_nanos(95_000_000_000)));
        let clock: Arc<dyn Clock> = fake;
        let (ui, _screen) = mpsc::channel::<Event>();
        let saver = Saver::spawn(
            saving(rows, id, None),
            ui.clone(),
            Arc::clone(&clock),
            LibraryHealth::default(),
        )
        .unwrap();

        stalled_then_unwatched(&saver, &ui, &clock);

        drop(ui);
        let report = saver.finish();
        assert_eq!((report.events, report.lost_events), (1, 0));
        let stored = library.db().with(|db| db.timeline(id)).unwrap();
        let unwatched = Cause::DevicesUnwatched("watch lost".into());
        assert_eq!(
            stored,
            [entry(90_000, Some(MIC), Happened::Raised(unwatched))]
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    /// Acceptance (GAI-320): what the detectors, the devices, the disk and
    /// sleep report reaches the session's timeline in the library
    /// database, with its track and its session time, through the real
    /// saver and the tees the sources use. A machine's sleep is the live
    /// view's, from the audio after a suspend. Acceptance (GAI-471): a
    /// capture warning's row is at the time the stream reported it.
    #[test]
    #[expect(clippy::disallowed_methods, reason = "test scaffolding")]
    fn changes_from_every_source_reach_the_sessions_timeline() {
        use nota_core::FakeClock;
        use nota_core::recorder::{DeviceChange, Disk};
        use nota_store::Happened;

        let root = std::env::temp_dir().join(format!("nota-timeline-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let library = Library::open(&root).unwrap();
        let id = SessionId::new(5);
        let rows = NewSessionRows::new(library.db().clone(), NewSession::bare(id));
        let fake = Arc::new(FakeClock::new(SessionTime::from_nanos(5_000_000_000)));
        let clock: Arc<dyn Clock> = Arc::clone(&fake) as Arc<dyn Clock>;
        let (ui, screen) = mpsc::channel::<Event>();
        let saver = Saver::spawn(
            saving(rows, id, None),
            ui.clone(),
            Arc::clone(&clock),
            LibraryHealth::default(),
        )
        .unwrap();

        through_live(&saver, &ui, &clock);

        // The disk monitor's report, at 5 s.
        let mut report = disk_reports(Reporting {
            ui: ui.clone(),
            save: saver.sender(),
            clock: Arc::clone(&clock),
        });
        report(DiskReport::Space(Disk {
            free_bytes: 9,
            left: None,
        }));
        report(DiskReport::Low(WarningState::Raised));
        drop(report);

        // Sleep logind refused, said once the streams started, at 6 s.
        fake.advance(std::time::Duration::from_secs(1));
        let mut notes = Vec::new();
        let warning = inhibit::hold(&Refuses).report(clock.as_ref(), &mut notes);
        to_screen(&ui, &saver.sender(), warning.unwrap(), clock.now());

        drop(ui);
        let report = saver.finish();
        assert_eq!((report.events, report.lost_events), (7, 0));
        let stored = library.db().with(|db| db.timeline(id)).unwrap();
        let none = |cause, ms| entry(ms, None, Happened::Raised(cause));
        assert_eq!(
            stored,
            [
                entry(1_000, Some(MIC), Happened::Raised(Cause::Stalled)),
                entry(2_000, Some(SYSTEM), Happened::Raised(Cause::Quiet)),
                entry(3_000, Some(MIC), Happened::Device(DeviceChange::Lost)),
                entry(
                    3_500,
                    Some(MIC),
                    Happened::Raised(Cause::DevicesUnwatched("watch lost".into()))
                ),
                none(Cause::Slept, 4_000),
                none(Cause::DiskLow, 5_000),
                none(Cause::SleepNotHeld, 6_000),
            ]
        );
        // The screen was told of each of them too, and of the space.
        let warned = screen
            .try_iter()
            .filter(|e| matches!(e, Event::Recorder(recorder::Event::Warning(_))))
            .count();
        assert_eq!(warned, 6);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// Each started capture is a track for the screen, its role from its
    /// id and its source named as the footer names it.
    #[test]
    fn the_screen_is_told_each_track_s_role_and_source() {
        use nota_core::recorder::Track;
        assert_eq!(
            [
                screen_track(MIC, &Source::Microphone, true),
                screen_track(SYSTEM, &Source::Device("speakers.monitor".to_owned()), true),
            ],
            [
                Track {
                    id: MIC,
                    role: TrackRole::Microphone,
                    source: "mic".to_owned(),
                    recording: true,
                },
                Track {
                    id: SYSTEM,
                    role: TrackRole::System,
                    source: "speakers.monitor".to_owned(),
                    recording: true,
                },
            ]
        );
    }

    /// A backend that opens the microphone and refuses everything else, as
    /// a system whose permission for one device is refused.
    struct MicOnly;

    impl CaptureBackend for MicOnly {
        type Stream = ();

        fn start(
            &self,
            source: &Source,
            _: nota_core::SampleRate,
            _: nota_recorder::capture::CaptureSender,
        ) -> Result<(), nota_recorder::capture::CaptureError> {
            match source {
                Source::Microphone => Ok(()),
                other => Err(nota_recorder::capture::CaptureError::DeviceNotAvailable(
                    other.clone(),
                )),
            }
        }
    }

    /// Opens the microphone and the system audio through [`MicOnly`], so
    /// the system's stream fails to start.
    fn start_with_a_failing_system() -> Streams<()> {
        let clock: Arc<dyn Clock> = Arc::new(nota_core::FakeClock::new(SessionTime::ZERO));
        let sources = [(MIC, Source::Microphone), (SYSTEM, Source::SystemAudio)];
        let (starter, events) = prepare_tracks(&sources, RATE, &clock);
        let streams = start_streams(starter, &MicOnly, &sources, &mut Vec::new());
        drop(events);
        streams
    }

    /// When one source doesn't start, the screen is still given both
    /// tracks, the failed one marked as not recording, and the failure is
    /// kept with its text.
    #[test]
    fn a_track_that_didn_t_start_is_still_told_to_the_screen() {
        let streams = start_with_a_failing_system();
        let roles: Vec<_> = streams
            .tracks
            .iter()
            .map(|track| (track.id, track.role, track.recording))
            .collect();
        assert_eq!(
            roles,
            [
                (MIC, TrackRole::Microphone, true),
                (SYSTEM, TrackRole::System, false)
            ]
        );
        let why = nota_recorder::capture::CaptureError::DeviceNotAvailable(Source::SystemAudio);
        assert_eq!(streams.failed, [(SYSTEM, why.to_string())]);
        assert_eq!(streams.captures.len(), 1);
    }

    /// Acceptance (GAI-427): a stream that never started is the same
    /// warning as one that failed mid-recording, and through the real saver
    /// it reaches the session's timeline with its track and the time it
    /// was told.
    #[test]
    #[expect(clippy::disallowed_methods, reason = "test scaffolding")]
    fn a_stream_that_didn_t_start_reaches_the_timeline() {
        use nota_core::FakeClock;
        use nota_store::Happened;

        let root = std::env::temp_dir().join(format!("nota-unstarted-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let library = Library::open(&root).unwrap();
        let id = SessionId::new(6);
        let rows = NewSessionRows::new(library.db().clone(), NewSession::bare(id));
        let fake = Arc::new(FakeClock::new(SessionTime::from_nanos(2_000_000_000)));
        let clock: Arc<dyn Clock> = Arc::clone(&fake) as Arc<dyn Clock>;
        let (ui, screen) = mpsc::channel::<Event>();
        let saver = Saver::spawn(
            saving(rows, id, None),
            ui.clone(),
            Arc::clone(&clock),
            LibraryHealth::default(),
        )
        .unwrap();

        let (track, why) = start_with_a_failing_system().failed.remove(0);
        let warning = not_started(track, why.clone(), clock.now());
        assert_eq!(
            warning,
            recorder::Event::Warning(Warning {
                cause: Cause::StreamFailed(why.clone()),
                track: Some(SYSTEM),
                at: SessionTime::from_nanos(2_000_000_000),
                state: WarningState::Raised,
            })
        );
        // Sent as the start sends them, with no sleep warning beside it.
        let failed = [(track, why.clone())];
        warn_of_start(&failed, None, (&ui, &saver.sender()), clock.as_ref());

        drop(ui);
        let report = saver.finish();
        assert_eq!((report.events, report.lost_events), (1, 0));
        let stored = library.db().with(|db| db.timeline(id)).unwrap();
        assert_eq!(
            stored,
            [nota_store::TimelineEvent {
                at: SessionTime::from_nanos(2_000_000_000),
                track: Some(SYSTEM),
                happened: Happened::Raised(Cause::StreamFailed(why)),
            }]
        );
        // The screen was told too.
        let told: Vec<_> = screen.try_iter().collect();
        assert_eq!(told, [Event::Recorder(warning)]);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn each_track_is_named_for_what_it_records() {
        assert_eq!(track_kind(MIC), TrackKind::Microphone);
        assert_eq!(track_kind(SYSTEM), TrackKind::System);
    }

    /// A refused lock's error leads on to the error the lock gave, so the
    /// whole chain reaches whoever reports it.
    #[test]
    fn a_refused_lock_s_source_is_the_lock_s_own_error() {
        let refused = LockRefused {
            dir: PathBuf::from("/data/lock"),
            source: std::io::Error::new(std::io::ErrorKind::PermissionDenied, "not yours"),
        };
        let source = std::error::Error::source(&refused)
            .and_then(|source| source.downcast_ref::<std::io::Error>())
            .unwrap_or_else(|| panic!("no io::Error under {refused}"));
        assert_eq!(
            (source.kind(), source.to_string()),
            (std::io::ErrorKind::PermissionDenied, "not yours".to_owned())
        );
    }
}

#[cfg(test)]
mod salvage_note_tests {
    use nota_core::SessionId;

    use super::*;

    fn aside(names: &[&str]) -> Vec<PathBuf> {
        names
            .iter()
            .map(|n| PathBuf::from("/data/sessions/3/audio").join(n))
            .collect()
    }

    #[test]
    fn a_salvaged_session_with_a_journal_set_aside_names_it() {
        let done = Salvaged::Done(SessionId::new(3), aside(&["journal-000000.unreadable"]));
        assert_eq!(
            salvage_note(&done),
            "salvaged session 3; a journal was damaged, so part of it wasn't published: \
             journal-000000.unreadable is kept"
        );
        let clean = Salvaged::Done(SessionId::new(3), Vec::new());
        assert_eq!(salvage_note(&clean), "salvaged session 3");
    }

    #[test]
    fn a_session_with_journals_left_and_set_aside_says_both() {
        let left = Salvaged::Left(
            SessionId::new(3),
            aside(&["journal-000000.unreadable", "journal-000004.unreadable"]),
            Box::default(),
        );
        assert_eq!(
            salvage_note(&left),
            "salvaged session 3: some of its journals are still to publish; \
             journals were damaged, so parts of it weren't published: \
             journal-000000.unreadable, journal-000004.unreadable are kept"
        );
    }
    /// Removes the fixture's files through the filesystem boundary.
    fn remove_fixture(path: &Path) {
        if let Ok(children) = StdFs.list(path) {
            for child in children {
                remove_fixture(&child);
            }
            let _ = StdFs.remove_dir(path);
        } else {
            let _ = StdFs.remove(path);
        }
    }

    /// Startup names the real directory that prevents a segment being published.
    #[test]
    fn startup_names_a_directory_blocking_salvage() {
        use nota_core::FakeClock;
        let root = std::env::temp_dir().join(format!("nota-start-held-{}", std::process::id()));
        remove_fixture(&root);
        let library = Library::open(&root).unwrap();
        let session = library.create().unwrap();
        let lock = SessionDir::new(session.id, StdFs, &session.audio())
            .lock()
            .unwrap();
        let clock: Arc<dyn Clock> = Arc::new(FakeClock::new(SessionTime::ZERO));
        let mut writer = SessionWriter::open(&lock, RATE, segment_length(), clock).unwrap();
        let (_, epoch) = writer.open_first_epoch(MIC, SessionTime::ZERO).unwrap();
        writer.start_track(MIC, &epoch).unwrap();
        writer.append(MIC, &[7; 50]).unwrap();
        writer.finish().unwrap();
        // Release the session's lock so startup can salvage, rather than report in use.
        drop(lock);
        StdFs
            .create_dir(&session.audio().join("seg-t0-000000000000.flac"))
            .unwrap();
        let salvaged = library.salvage_all(segment_length()).unwrap();
        assert_eq!(salvaged.len(), 1);
        assert_eq!(
            salvage_note(&salvaged[0]),
            "salvaged session 1: seg-t0-000000000000.flac: a directory is in the way; its audio is still to publish"
        );
        // A blocked publish must preserve its journal for a later retry.
        assert!(StdFs.list(&session.audio()).unwrap().iter().any(|path| {
            path.file_name()
                .is_some_and(|name| name == "journal-000000")
        }));
        drop(library);
        remove_fixture(&root);
    }
    /// Startup names pending repair even when another journal only needs cleanup.
    #[test]
    fn startup_reports_cleanup_and_unfinished_repair_together() {
        use nota_recorder::segment::{FakeStore, salvage};
        let fixture = crate::record::summary::tests::mixed_fixture();
        let mut bound = SessionStore::new(
            fixture.lock.clone(),
            FakeStore::new(&fixture.fs, &PathBuf::from("/held-db")),
        );
        // Startup creates its own report from the two journals retained on disk.
        let held = salvage(&mut bound, fixture.length).unwrap();
        assert_eq!(held.not_deleted().len(), 1);
        assert_eq!(held.not_repaired().len(), 1);
        let note = salvage_note(&Salvaged::Left(
            SessionId::new(1),
            Vec::new(),
            Box::new(held),
        ));
        assert!(note.contains("all its audio is published"), "{note}");
        assert!(note.contains("seg-t1-000000000000.flac: the segment file doesn't match its stored audio; couldn't repair it (permission denied); its journals are still to publish"), "{note}");
    }

    /// Startup names each file salvage holds once, with its cause, however
    /// the failures combine, even beside the error a salvage stopped on;
    /// the published journal is never called unpublished.
    #[test]
    fn startup_names_each_held_file_once_across_combined_failures() {
        use crate::library::held::{Beside, Held, STOPPED};
        for beside in Beside::ALL {
            let note = salvage_note(&Held::new(beside).salvaged());
            // The whole note: a lost or changed cause, or a file named
            // twice, fails it.
            let held = beside.held_at_start().join("; ");
            let expected = if beside.stops() {
                format!("salvaging session 1 failed: {STOPPED}; {held}")
            } else {
                format!("salvaged session 1: {held}")
            };
            assert_eq!(note, expected, "{beside:?}");
        }
    }

    /// A backend whose every stream fails to start, as when no input is
    /// there.
    struct RefusesAll;

    impl CaptureBackend for RefusesAll {
        type Stream = ();

        fn start(
            &self,
            source: &Source,
            _: nota_core::SampleRate,
            _: nota_recorder::capture::CaptureSender,
        ) -> Result<(), nota_recorder::capture::CaptureError> {
            Err(nota_recorder::capture::CaptureError::DeviceNotAvailable(
                source.clone(),
            ))
        }
    }

    /// A start that fails after recovery, because no input started, still
    /// shows every recovery note and each input's failure, each once.
    #[test]
    fn a_failed_start_keeps_combined_recovery_notes_beside_its_input_failures() {
        use crate::library::held::{Beside, Held};
        let recovered: Vec<String> = Beside::ALL
            .iter()
            .map(|&beside| salvage_note(&Held::new(beside).salvaged()))
            .collect();
        // The streams start after recovery has noted what it found.
        let mut notes = recovered.clone();
        let clock: Arc<dyn Clock> = Arc::new(nota_core::FakeClock::new(SessionTime::ZERO));
        let sources = [(MIC, Source::Microphone), (SYSTEM, Source::SystemAudio)];
        let (starter, events) = prepare_tracks(&sources, RATE, &clock);
        let streams = start_streams(starter, &RefusesAll, &sources, &mut notes);
        drop(events);
        assert!(streams.captures.is_empty());
        let failure = startup_failure(NOTHING_TO_RECORD.into(), notes).to_string();
        let inputs = sources.map(|(_, source)| {
            let why = nota_recorder::capture::CaptureError::DeviceNotAvailable(source.clone());
            format!("not recording {source}: {why}")
        });
        assert_eq!(
            failure,
            format!(
                "nothing to record; {}; {}",
                recovered.join("; "),
                inputs.join("; ")
            )
        );
        assert_eq!(failure.matches("not recording ").count(), 2, "{failure}");
    }
}

#[cfg(test)]
mod space_tests {
    use super::*;
    use nota_recorder::disk::{Ballast, Freed};
    use nota_recorder::fs::fake::FakeFs;
    use nota_recorder::fs::sweep::Sweep;

    /// The directories a new start owns before it keeps the session row.
    fn pending_session(fs: &FakeFs) -> SessionPaths {
        let session = SessionPaths {
            id: SessionId::new(1),
            dir: PathBuf::from("/data/sessions/1"),
        };
        fs.create_dir(&session.dir).unwrap();
        fs.create_dir(&session.audio()).unwrap();
        session
    }

    /// A full disk without ballast refuses startup and leaves no session.
    #[test]
    fn a_full_start_without_ballast_leaves_nothing() {
        let fs = FakeFs::with_dirs([PathBuf::from("/data"), PathBuf::from("/data/sessions")]);
        let session = pending_session(&fs);
        fs.set_capacity(Some(0));
        let watch = startup_watch(&fs, Path::new("/data"), 1_024).unwrap();
        // Keeping the row is the last startup write before capture runs.
        let error = keep_session(&watch, &session, &NewSession::bare(session.id)).unwrap_err();
        assert_eq!(
            start_error(error).to_string(),
            "the disk is full: free some space"
        );
        assert!(fs.list(Path::new("/data/sessions")).unwrap().is_empty());
        // The removal is synced, so a crash doesn't bring the empty start back.
        for outcome in nota_recorder::fs::fake::CrashOutcome::standard() {
            let crashed = fs.crash(outcome);
            assert!(
                crashed
                    .list(Path::new("/data/sessions"))
                    .unwrap()
                    .is_empty()
            );
        }
    }

    /// A title renamed before a full-disk sync failure still belongs to
    /// the rejected start, so no metadata-only session is left behind.
    #[test]
    fn a_full_start_after_the_title_rename_leaves_nothing() {
        let fs = FakeFs::with_dirs([PathBuf::from("/data"), PathBuf::from("/data/sessions")]);
        let session = pending_session(&fs);
        let watch = startup_watch(&fs, Path::new("/data"), 1_024).unwrap();
        // Removal, create, write, file sync and rename precede the last sync.
        fs.fail_after(5, std::io::ErrorKind::StorageFull);
        let error = keep_session(&watch, &session, &NewSession::bare(session.id)).unwrap_err();
        assert_eq!(
            start_error(error).to_string(),
            "the disk is full: free some space"
        );
        assert!(fs.list(Path::new("/data/sessions")).unwrap().is_empty());
        // Both the title and the session name stay removed after a crash.
        for outcome in nota_recorder::fs::fake::CrashOutcome::standard() {
            let crashed = fs.crash(outcome);
            assert!(
                crashed
                    .list(Path::new("/data/sessions"))
                    .unwrap()
                    .is_empty()
            );
        }
    }

    /// Startup retries a partial row write after freeing the ballast.
    #[test]
    fn a_full_start_frees_ballast_and_keeps_its_row() {
        let root = PathBuf::from("/data");
        let fs = FakeFs::with_dirs([root.clone(), root.join("sessions")]);
        Ballast::keep(&fs, &root, 1_024, || false).unwrap();
        let session = pending_session(&fs);
        // No byte fits until the watch unlinks the existing ballast.
        fs.set_capacity(Some(1_024));
        let watch = startup_watch(&fs, &root, 1_024).unwrap();
        keep_session(&watch, &session, &NewSession::bare(session.id)).unwrap();
        assert_eq!(watch.full().unwrap().ballast, Freed::Freed);
        assert!(
            fs.read(&session.dir.join("session.txt"))
                .unwrap()
                .starts_with(b"nota")
        );
        // A recovered startup must not stop the new recording's monitor.
        watch.start_recording();
        assert!(watch.full().is_none());
        assert!(!watch.holds_ballast());
    }

    /// A library on a real directory of its own, which numbers new
    /// sessions; the sessions themselves are made on a fake filesystem at
    /// the same paths. Removed when dropped.
    struct Numbering {
        library: Library,
        root: PathBuf,
    }

    impl Numbering {
        /// The library under a fresh directory named for `name`.
        /// Session 1 is on it, as on the fake disk, so a start numbers its
        /// session 2 straight away, as it would on a real one.
        #[expect(clippy::disallowed_methods, reason = "test scaffolding")]
        fn new(name: &str) -> Self {
            let root = std::env::temp_dir().join(format!("nota-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&root);
            let library = Library::open(&root).unwrap();
            std::fs::create_dir_all(root.join("sessions/1/audio")).unwrap();
            Self { library, root }
        }
    }

    impl Drop for Numbering {
        #[expect(clippy::disallowed_methods, reason = "test scaffolding")]
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }

    /// A fake disk under `root` holding an earlier session, number 1: a
    /// synced journal and its kept title. Its file names and bytes, too.
    fn with_an_earlier_session(root: &Path) -> (FakeFs, Vec<(PathBuf, Vec<u8>)>) {
        use nota_recorder::fs::FsFile;
        let earlier = SessionPaths {
            id: SessionId::new(1),
            dir: root.join("sessions/1"),
        };
        let fs = FakeFs::with_dirs([earlier.audio()]);
        let mut journal = fs.create(&earlier.audio().join("journal-000000")).unwrap();
        journal.write_all(&[7; 40]).unwrap();
        journal.sync().unwrap();
        drop(journal);
        fs.sync_dir(&earlier.audio()).unwrap();
        let row = NewSession {
            title: Some("Earlier".to_owned()),
            ..NewSession::bare(earlier.id)
        };
        earlier.keep_on(&fs, &row).unwrap();
        let files = files(&fs);
        (fs, files)
    }

    /// Every file on `fs`, with its bytes.
    fn files(fs: &FakeFs) -> Vec<(PathBuf, Vec<u8>)> {
        fs.paths()
            .into_iter()
            .map(|path| {
                let bytes = fs.read(&path).unwrap();
                (path, bytes)
            })
            .collect()
    }

    /// Makes a new session and keeps its row on `fs`, as a start does
    /// before any stream opens, through a startup watch over `fs`.
    fn start_session(numbering: &Numbering, fs: &FakeFs) -> Result<SessionPaths, BoxError> {
        let watch = startup_watch(fs, &numbering.root, 1_024)?;
        let session = create_session(&numbering.library, &watch)?;
        let row = NewSession {
            title: Some("New".to_owned()),
            ..NewSession::bare(session.id)
        };
        let mut notes = Vec::new();
        keep_before_recording(&watch, &session, &row, &mut notes)?;
        // Only a full disk rejects a start; nothing here is anything else.
        assert_eq!(notes, Vec::<String>::new());
        Ok(session)
    }

    /// How many operations a start makes on a copy of `fs`, failed ones
    /// (a session number already taken) included: each in turn gets a
    /// fault.
    fn start_operations(numbering: &Numbering, fs: &FakeFs) -> usize {
        let probe = fs.copy_disk();
        let made = start_session(numbering, &probe).unwrap();
        assert_eq!(made.id, SessionId::new(2));
        probe.attempted()
    }

    /// A full disk at each operation of a new start, every write of its
    /// session and the sync after its title's rename included, rejects the
    /// start: no new session is left, even after a crash, and the earlier
    /// session's journal and title are as they were.
    #[test]
    fn a_start_failing_at_any_write_leaves_no_session_and_the_earlier_one_untouched() {
        let numbering = Numbering::new("start-sweep");
        let (fs, earlier) = with_an_earlier_session(&numbering.root);
        let sessions = numbering.root.join("sessions");
        let operations = start_operations(&numbering, &fs);
        // Making both directories, keeping the title, and their syncs.
        assert!(operations >= 10, "{operations}"); // check-bound
        let mut sweep = Sweep::new();
        for at in 0..operations {
            let run = fs.copy_disk();
            run.fail_after(at, std::io::ErrorKind::StorageFull);
            assert!(start_session(&numbering, &run).is_err(), "at {at}");
            sweep.failure_point(&run);
            assert_eq!(
                run.list(&sessions).unwrap(),
                [sessions.join("1")],
                "a fault at operation {at}"
            );
            // Nothing added anywhere, the earlier session's files as they were.
            assert_eq!(files(&run), earlier, "at {at}");
            for outcome in nota_recorder::fs::fake::CrashOutcome::standard() {
                let crashed = run.crash(outcome);
                assert_eq!(
                    crashed.list(&sessions).unwrap(),
                    [sessions.join("1")],
                    "a fault at operation {at}, {outcome:?}"
                );
                assert_eq!(files(&crashed), earlier, "at {at}, {outcome:?}");
            }
        }
        // Not vacuous: the fault hit the start at every operation.
        sweep.interrupted_at_least(operations); // check-bound
    }

    /// With the ballast held, a full disk at each of a new start's writes
    /// frees it and the write is tried again: the start makes exactly one
    /// new session, with its title kept, and leaves the earlier one as it
    /// was. A fault in the watch's own look at the sessions, before any
    /// write, rejects the start and leaves nothing.
    #[test]
    fn a_start_failing_at_any_write_with_a_ballast_makes_one_session() {
        let numbering = Numbering::new("start-sweep-ballast");
        let (fs, earlier) = with_an_earlier_session(&numbering.root);
        Ballast::keep(&fs, &numbering.root, 1_024, || false).unwrap();
        let sessions = numbering.root.join("sessions");
        let looked = {
            let probe = fs.copy_disk();
            let _watch = startup_watch(&probe, &numbering.root, 1_024).unwrap();
            probe.attempted()
        };
        let operations = start_operations(&numbering, &fs);
        // Making both directories, keeping the title, and their syncs.
        assert!(operations >= looked + 10, "{looked}, {operations}"); // check-bound
        let mut sweep = Sweep::new();
        for at in 0..operations {
            let run = fs.copy_disk();
            run.fail_after(at, std::io::ErrorKind::StorageFull);
            let made = start_session(&numbering, &run);
            sweep.failure_point(&run);
            for (path, bytes) in &earlier {
                assert_eq!(&run.read(path).unwrap(), bytes, "{path:?}, at {at}");
            }
            if at < looked {
                assert!(made.is_err(), "at {at}");
                assert_eq!(run.list(&sessions).unwrap(), [sessions.join("1")]);
                continue;
            }
            // The fault freed the ballast; the retry found room.
            let made = made.unwrap_or_else(|e| panic!("at {at}: {e}"));
            assert_eq!(
                run.list(&sessions).unwrap(),
                [sessions.join("1"), made.dir.clone()],
                "at {at}"
            );
            let kept = run.read(&made.dir.join("session.txt")).unwrap();
            let kept = String::from_utf8(kept).unwrap();
            assert!(kept.lines().any(|line| line == "title New"), "{kept}");
            assert!(
                Ballast::find(&run, &numbering.root, 1_024)
                    .unwrap()
                    .is_none()
            );
        }
        // Not vacuous: the fault hit the start at every operation.
        sweep.interrupted_at_least(operations); // check-bound
    }

    /// Cleanup refuses to remove any session containing recorded audio.
    #[test]
    fn startup_cleanup_keeps_audio() {
        use nota_recorder::fs::FsFile;
        let fs = FakeFs::with_dirs([PathBuf::from("/data"), PathBuf::from("/data/sessions")]);
        let session = pending_session(&fs);
        let journal = session.audio().join("journal-000000");
        fs.create(&journal).unwrap().write_all(&[7; 40]).unwrap();
        // Another startup failure must never make the audio collateral.
        discard_empty(&fs, &session);
        assert_eq!(fs.read(&journal).unwrap(), [7; 40]);
        assert!(fs.list(&session.dir).unwrap().contains(&session.audio()));
    }

    /// A failed start still tells the user about earlier journals.
    #[test]
    fn a_failed_start_keeps_its_recovery_notes() {
        let error = start_error(std::io::Error::from(std::io::ErrorKind::StorageFull));
        // Recovery ran before the new session ran out of room.
        let failure = startup_failure(
            error,
            vec!["session 2: its journals are still to publish".into()],
        );
        assert_eq!(
            failure.to_string(),
            "the disk is full: free some space; session 2: its journals are still to publish"
        );
    }

    /// Errors unrelated to space keep their original cause.
    #[test]
    fn a_start_permission_error_keeps_its_cause() {
        let error = start_error(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "denied",
        ));
        assert_eq!(error.to_string(), "denied");
    }
}

#[cfg(test)]
mod capture_warning_tests {
    use super::*;

    /// A watch that can't run and a backend's warning are named with their
    /// track; the notices that open an epoch, or keep time, aren't.
    #[test]
    fn warning_notices_are_named_with_their_track() {
        let unwatched = CaptureNotice::Unwatched("device changes aren't watched: no socket".into());
        assert_eq!(
            capture_warning(Some(MIC), &unwatched).as_deref(),
            Some("the mic: device changes aren't watched: no socket")
        );
        let backend = CaptureNotice::Warning("stream hiccup".into());
        assert_eq!(
            capture_warning(Some(SYSTEM), &backend).as_deref(),
            Some("the system audio: capture warning: stream hiccup")
        );
        // A control sequence from the audio server doesn't reach the
        // terminal the summary is written to.
        let clearing = CaptureNotice::Warning("gone\x1b[2J\n".into());
        assert_eq!(
            capture_warning(Some(MIC), &clearing).as_deref(),
            Some("the mic: capture warning: gone[2J")
        );
        let lost = CaptureNotice::Unwatched("no longer watched: \x1b[2Jgone".into());
        assert_eq!(
            capture_warning(Some(MIC), &lost).as_deref(),
            Some("the mic: no longer watched: [2Jgone")
        );
        let never = CaptureNotice::NotWatching("ALSA: device changes aren't reported".into());
        assert_eq!(
            capture_warning(Some(MIC), &never).as_deref(),
            Some("the mic: ALSA: device changes aren't reported")
        );
        let noted = CaptureNotice::Noted("real-time\x1b[2J priority refused".into());
        assert_eq!(
            capture_warning(Some(MIC), &noted).as_deref(),
            Some("the mic: capture note: real-time[2J priority refused")
        );
        for notice in [
            CaptureNotice::Overrun,
            CaptureNotice::RouteChanged,
            CaptureNotice::Suspended,
            CaptureNotice::Drifted(nota_core::Drift::from_ppb(900_000).unwrap()),
        ] {
            assert_eq!(capture_warning(Some(MIC), &notice), None);
        }
    }
}

#[cfg(test)]
mod choice_tests {
    use std::io;

    use nota_recorder::fs::fake::FakeFs;
    use nota_recorder::fs::sweep::Sweep;

    use super::*;
    use crate::choice::Decider;

    const DIR: &str = "/data/sessions/1";

    /// A failure at any step of keeping the choice leaves a note that says
    /// what clean-up will read: no choice, if it says none was kept; and no
    /// note means the whole choice was kept.
    #[test]
    fn a_failed_choice_s_note_says_what_clean_up_reads() {
        let choice = SessionChoice {
            packs: Vec::new(),
            decider: Decider::Claude,
            endpoint: None,
        };
        let dir = Path::new(DIR);
        let mut sweep = Sweep::new();
        for step in 0..12 {
            let fs = FakeFs::with_dirs([DIR]);
            fs.fail_after(step, io::ErrorKind::Other);
            let note = keep_choice(&fs, dir, Some(&choice));
            sweep.failure_point(&fs);
            // A fault the write didn't reach is put off past the read.
            fs.fail_after(usize::MAX, io::ErrorKind::Other);
            let read = choice::read(&fs, dir);
            match &note {
                None => assert_eq!(read, Ok(Some(choice.clone())), "step {step}"),
                Some(note) => {
                    assert!(note.contains("weren't kept"), "step {step}: {note}");
                    assert_eq!(read, Ok(None), "step {step}: {note}");
                }
            }
        }
        // Not vacuous: the fault hit the write at each of its steps.
        sweep.interrupted_at_least(4); // check-bound
        // Nothing chosen (`nota record`) writes nothing and notes nothing.
        let fs = FakeFs::with_dirs([DIR]);
        assert_eq!(keep_choice(&fs, dir, None), None);
        assert_eq!(choice::read(&fs, dir), Ok(None));
    }
}
