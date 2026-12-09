//! `nota` with no command: the Home screen, and the flow between screens.
//!
//! ```text
//! Home ──r──▶ Setup ──⏎──▶ Recording ──s, y──▶ Processing ──esc──▶ Home
//!  ├──────────R (last settings)──▶ Recording
//!  │                               Recording ──disk full, ⏎──▶ Home
//!  ├──⏎ (processing)──▶ Processing ──⏎──▶ Review ──esc──▶ Home
//!  └──⏎ (otherwise)─────────────────────▶ Review ──esc──▶ Home
//! ```
//!
//! The terminal is set up once, for Home, and lent to each recording: the
//! Recording screen runs on it, and Home shows "finishing the recording"
//! while the recording stops, then Processing shows its jobs and transcript.
//! Home's `⏎` opens a session in Processing while Home lists it as
//! processing, and in Review otherwise, where its text and corrections are
//! seen and changed (see `review`); Processing's `⏎` opens Review too.
//! Which page comes next is decided apart from showing it (see
//! [`from_home`]). A recording a full disk stops
//! shows again once it has stopped, saying what was saved, and `⏎` goes
//! Home, where the session needs you until there's space to process it.
//! Setup (see `setup`) listens to
//! both sources so their meters move before a session exists; `R` skips it
//! and records with the last settings, which Setup keeps (see `remembered`).
//!
//! At start, sessions an earlier run left are salvaged, as `nota record`
//! does. While Home is open, the jobs queued after each stop (the final
//! pass) run in the background, never while a recording is going, here or
//! in another nota (see `jobs`). What each recording's stop reports, and anything that went wrong,
//! is said on stderr once nota closes, as `nota record` says it.
//!
//! SIGHUP, SIGTERM and SIGINT close nota wherever it is: Home closes at
//! once, and a recording stops in order first. The app listens for them
//! from before the terminal is set up until it's restored
//! ([`QuitSignals`]).

use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use jiff::Timestamp;
use jiff::civil::Date;
use jiff::tz::TimeZone;
use nota_core::decide::Place;
use nota_core::recorder::{Command, Setup};
use nota_core::{Clock, SessionId, SessionTime, SystemClock, WallTime, wall_now};
use nota_recorder::segment::Published;
use nota_store::{JobKind, JobState, Pack, Wait};
use nota_tui::{
    Action, Event, Home, InputThread, ProcessingAction, Recording, ReviewHeader, RunError, Session,
    Status, Theme,
};
use ratatui::Terminal;
use ratatui::backend::Backend;

use crate::choice::{Decider, SessionChoice};
use crate::cleanup::loading::Loading;
use crate::cleanup::sources::Installed;
use crate::cleanup::{CleanUp, Sources as _};
use crate::final_pass::Jobs;
use crate::hotword_pass::settings_boost;
use crate::jobs::{Capture, FreeSpace, Room as _, Runner};
use crate::library::{Library, Listed, Needs, Salvaged};
use crate::record::{
    BoxError, Lent, QuitSignals, RATE, RecordArgs, Returned, final_engine, record_in,
    segment_length,
};
use crate::terminal::Screen;

mod engines;
mod processing;
mod remembered;
mod review;
mod setup;

/// What Home shows while a recording stops.
const STOPPING: &str = "finishing the recording";

/// How often the runner looks for a recording in another nota, at most.
const ELSEWHERE: Duration = Duration::from_secs(1);

/// How often Home lists the sessions again while it's open, so a status
/// another nota changes (a recording stopping, a salvage finishing) shows.
/// Listing reads the library database and each session's directory, so
/// it isn't done at every draw.
const RELIST: Duration = Duration::from_secs(5);

/// Runs Home until it's closed, recording each time `r` (through Setup)
/// or `R` (with the last settings) is pressed.
/// `args` says where the library is and how to record; its start command
/// is replaced by each recording's. SIGHUP, SIGTERM and SIGINT close nota,
/// on Home or during a recording (which stops in order first).
///
/// Returns what to say once the terminal is restored: each recording's
/// outcome and notes, as `nota record` gives them, even if nota then
/// failed.
///
/// # Errors
///
/// If the library can't be opened, or the terminal can't be set up or
/// fails.
pub(crate) fn app(args: &RecordArgs) -> (Vec<String>, Result<(), BoxError>) {
    let mut said = Vec::new();
    let ran = run_app(args, &mut said);
    (said, ran)
}

fn run_app(args: &RecordArgs, said: &mut Vec<String>) -> Result<(), BoxError> {
    // Before the terminal is set up: a signal from here on closes nota in
    // order, never leaving the terminal raw.
    let quit = QuitSignals::listen()?;
    let library = Library::open(&args.data)?;
    let salvaged = library.salvage_all(segment_length())?;
    let clock: Arc<dyn Clock> =
        Arc::new(SystemClock::start().map_err(|_| "the system clock can't be read")?);
    let theme = Theme::load();
    let shown = endpoint_now();
    let drawn = setup::last_decider(&args.data, None);
    let engines = engines(args, drawn, shown.as_ref());
    let processing_engine = processing_engine(args);
    // Set while this nota records: no job runs then.
    let here = Arc::new(AtomicBool::new(false));
    // Shared by clean-up's runs, which note a local decider loading, and
    // Processing, which says so.
    let loading = Loading::default();
    let (runner, mut notice) = start_jobs(args, &library, &clock, &here, &loading);
    let jobs = Background { runner, here };
    let mut listing = Listing {
        library: &library,
        salvaged: &salvaged,
        zone: TimeZone::system,
        clock: Arc::clone(&clock),
        wall: Box::new(wall_now),
        room: Box::new({
            let space = FreeSpace(args.data.clone());
            move || space.room()
        }),
        listed_at: None,
        said: None,
    };
    let mut home = Home::new(listing.sessions()?, &engines, theme);
    home.set_notice(notice.take());
    Pages {
        listing,
        home,
        data: &args.data,
        engine: processing::Engines {
            line: processing_engine,
            loading,
        },
        theme,
        quit: &quit,
        notice: None,
        chosen: None,
        shown,
        drawn,
    }
    .run(args, said, &jobs)
}

/// What `R` keeps in the session: the subject read again as `reread`
/// has it, with the decider Home showed (`drawn`) in place of the one
/// read. Another nota on the library can change the kept choice after
/// Home drew it, and `R` mustn't send a recording's clean-up to a decider
/// Home never named, a ☁ one least of all. A re-read endpoint address is
/// dropped when Home drew another decider.
fn repeat_choice(reread: SessionChoice, drawn: Decider) -> SessionChoice {
    // An endpoint's address is set from what Home showed, by
    // `engines::keep_shown`, after this.
    let endpoint = reread.endpoint.filter(|_| drawn == Decider::Endpoint);
    SessionChoice {
        decider: drawn,
        endpoint,
        ..reread
    }
}

/// The final pass engine, kept as a state until the page draws its label.
fn processing_engine(args: &RecordArgs) -> processing::EngineLine {
    final_engine(args).ok().flatten().map_or_else(
        || processing::EngineLine::Unavailable,
        |engine| {
            processing::EngineLine::Configured(format!(
                "{} · {}",
                engine.heard_by.engine, engine.heard_by.model
            ))
        },
    )
}

/// Home kept between visits to Processing and Recording.
struct Pages<'a> {
    /// The library's list, refreshed while Home is open.
    listing: Listing<'a>,
    /// The page also shown while a recording stops.
    home: Home,
    /// The data directory, whose installed packs Review reads.
    data: &'a Path,
    /// The engine named on Processing, and the deciders loading.
    engine: processing::Engines,
    /// The screen colours.
    theme: Theme,
    /// Signals that close the app.
    quit: &'a QuitSignals,
    /// A recording failure to show on the next visit to Home.
    notice: Option<String>,
    /// What Setup chose for the last recording started from it in this run,
    /// which `R` repeats even if it couldn't be kept in the data directory.
    chosen: Option<remembered::Remembered>,
    /// The endpoint as Home last showed it: what `R` keeps if it repeats
    /// a choice of the endpoint.
    shown: Option<engines::Shown>,
    /// The decider Home last drew, which `R` asks even if another nota on
    /// the library has kept another choice since.
    drawn: Decider,
}

impl Pages<'_> {
    /// Visits each page until nota closes.
    fn run(
        &mut self,
        args: &RecordArgs,
        said: &mut Vec<String>,
        jobs: &Background,
    ) -> Result<(), BoxError> {
        let mut screen = None;
        let mut opened = None;
        while !self.quit.asked() {
            let mut current = match screen.take() {
                Some(screen) => screen,
                None => Screen::enter(None)?,
            };
            let (setup, choice) = match self.action(&mut current, &mut opened)? {
                Next::Quit => return Ok(()),
                Next::Home => {
                    screen = Some(current);
                    continue;
                }
                Next::Record => self.last_setup(args, said),
                Next::Setup => match self.setup(args, &mut current, said)? {
                    setup::Done::Start(setup, chosen, note, shown) => {
                        said.extend(note.map(|note| format!("nota: {note}")));
                        let (choice, fell) = engines::keep_shown(chosen.choice(), shown.as_ref());
                        said.extend(fell.map(|note| format!("nota: {note}")));
                        self.chosen = Some(*chosen);
                        self.show_decider(args);
                        (setup, choice)
                    }
                    setup::Done::Back(note) => {
                        said.extend(note.map(|note| format!("nota: {note}")));
                        self.show_decider(args);
                        screen = Some(current);
                        continue;
                    }
                    setup::Done::Quit => return Ok(()),
                },
            };
            match self.record(args, (setup, choice), current, said, jobs) {
                Recorded::Back(back, id) => {
                    screen = Some(back);
                    opened = Some(Open::Processing(id));
                }
                // Home next, not Processing: there's no space to process it.
                Recorded::Stopped(back, mut stopped) => {
                    let clock = &self.listing.clock;
                    screen = Some(show_stopped(back, &mut stopped, clock, self.quit)?);
                }
                Recorded::Failed(e) => self.notice = Some(format!("the recording failed: {e}")),
                Recorded::TerminalGone => return Ok(()),
            }
        }
        Ok(())
    }

    /// Names on Home's border the decider `R` would ask, as Setup last
    /// left it.
    fn show_decider(&mut self, args: &RecordArgs) {
        self.drawn = setup::last_decider(&args.data, self.chosen.as_ref());
        self.shown = endpoint_now();
        self.home
            .set_engines(&engines(args, self.drawn, self.shown.as_ref()));
    }

    /// What `R` records with: the last settings, or a first recording's
    /// default sources; the last subject, as far as the installed packs
    /// still have it, with a note in `said` if not; and the decider Home
    /// drew.
    fn last_setup(&self, args: &RecordArgs, said: &mut Vec<String>) -> (Setup, SessionChoice) {
        let setup = setup::last_setup_for(self.listing.library, &args.data, self.chosen.as_ref());
        let packs = installed_packs(args, &self.listing.clock, said);
        let (choice, note) = setup::last_session_choice(&args.data, self.chosen.as_ref(), &packs);
        said.extend(note.map(|note| format!("nota: {note}")));
        // The decider Home named, not the one kept now: another nota on
        // the library may have kept a ☁ one since Home drew.
        let choice = repeat_choice(choice, self.drawn);
        // The endpoint Home showed, not the settings now: what `R` was
        // marked with is what the recording keeps.
        let (choice, fell) = engines::keep_shown(choice, self.shown.as_ref());
        said.extend(fell.map(|note| format!("nota: {note}")));
        (setup, choice)
    }

    /// Shows Setup, with the date and time as the title it starts with, and
    /// the installed packs as its subjects.
    fn setup(
        &mut self,
        args: &RecordArgs,
        screen: &mut Screen,
        said: &mut Vec<String>,
    ) -> Result<setup::Done, BoxError> {
        let dates = self.listing.dates();
        let packs = installed_packs(args, &self.listing.clock, said);
        setup::show(
            screen,
            &setup::Page {
                args,
                library: self.listing.library,
                theme: self.theme,
                clock: &self.listing.clock,
                quit: self.quit,
                engines: engines_line(args),
                transcriber: args.models.as_ref().map(|_| "parakeet"),
                title: dates.title(),
                day: dates.day(),
                packs: &packs,
            },
        )
    }

    /// Starts a recording as `setup` says, keeping `choice` in its session,
    /// with the kept Home page for its stop.
    fn record(
        &mut self,
        args: &RecordArgs,
        (setup, choice): (Setup, SessionChoice),
        screen: Screen,
        said: &mut Vec<String>,
        jobs: &Background,
    ) -> Recorded {
        self.listing.relist(&mut self.home);
        record_from(
            args,
            (setup, choice),
            self.listing.library,
            screen,
            &mut self.home,
            said,
            jobs,
        )
    }

    /// Shows the page `opened` names, or Home, and keeps Home's list for
    /// a later stop. What's opened next, if anything, is left in `opened`.
    fn action(&mut self, screen: &mut Screen, opened: &mut Option<Open>) -> Result<Next, BoxError> {
        match opened.take() {
            Some(Open::Processing(id)) => self.processing(screen, id, opened),
            Some(Open::Review(id, header)) => self.review(screen, id, header),
            None => self.home(screen, opened),
        }
    }

    /// Shows Home until it asks for something.
    fn home(&mut self, screen: &mut Screen, opened: &mut Option<Open>) -> Result<Next, BoxError> {
        self.home.set_busy(None);
        if let Some(notice) = self.notice.take() {
            self.home.set_notice(Some(notice));
        }
        self.listing.relist(&mut self.home);
        let action = show_home(screen, &mut self.home, &mut self.listing, self.quit)?;
        let (next, open) = from_home(action, self.home.sessions());
        *opened = open;
        Ok(next)
    }

    /// Shows session `id` on Processing until it asks for another page.
    fn processing(
        &mut self,
        screen: &mut Screen,
        id: SessionId,
        opened: &mut Option<Open>,
    ) -> Result<Next, BoxError> {
        let action = processing::show(
            screen,
            self.listing.library,
            id,
            &self.engine,
            self.theme,
            &self.listing.clock,
            self.quit,
        )?;
        // A session just recorded isn't on Home's list until it's listed
        // again, and Review's title and length come from it.
        if action == ProcessingAction::Review {
            self.listing.relist(&mut self.home);
        }
        let (next, open) = from_processing(action, id, self.home.sessions());
        *opened = open;
        Ok(next)
    }

    /// Shows session `id` on Review, headed by `header`, until it's left.
    fn review(
        &mut self,
        screen: &mut Screen,
        id: SessionId,
        header: ReviewHeader,
    ) -> Result<Next, BoxError> {
        let left = review::show(
            screen,
            &review::Page {
                library: self.listing.library,
                id,
                header,
                data: self.data,
                theme: self.theme,
                clock: &self.listing.clock,
                wall: &*self.listing.wall,
                quit: self.quit,
            },
        )?;
        Ok(from_review(left))
    }
}

/// A session page to open next.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Open {
    /// Processing, for the session.
    Processing(SessionId),
    /// Review, for the session, headed as Home lists it.
    Review(SessionId, ReviewHeader),
}

/// Where Home's `action` leads, given the `sessions` it lists: what comes
/// next, and the session page to open then, if any.
fn from_home(action: Action, sessions: &[Session]) -> (Next, Option<Open>) {
    match action {
        Action::Quit => (Next::Quit, None),
        Action::Record => (Next::Record, None),
        Action::Setup => (Next::Setup, None),
        Action::Open(id) => (Next::Home, Some(opening(SessionId::new(id), sessions))),
    }
}

/// The page that opens session `id` from Home: Processing while Home
/// lists it as processing, Review otherwise.
fn opening(id: SessionId, sessions: &[Session]) -> Open {
    let processing = sessions
        .iter()
        .any(|s| s.id == id.get() && s.status == Status::Processing);
    if processing {
        Open::Processing(id)
    } else {
        Open::Review(id, header(id, sessions))
    }
}

/// Where Processing's `action` on session `id` leads, given the
/// `sessions` Home lists.
fn from_processing(
    action: ProcessingAction,
    id: SessionId,
    sessions: &[Session],
) -> (Next, Option<Open>) {
    match action {
        ProcessingAction::Quit => (Next::Quit, None),
        ProcessingAction::Home => (Next::Home, None),
        ProcessingAction::Review => (Next::Home, Some(Open::Review(id, header(id, sessions)))),
        // Another recording is set up first, as from Home's `r`.
        ProcessingAction::Record => (Next::Setup, None),
    }
}

/// Where leaving Review leads.
const fn from_review(left: review::Left) -> Next {
    match left {
        review::Left::Home => Next::Home,
        review::Left::Quit => Next::Quit,
    }
}

/// Review's header for session `id`: its title, date and length as Home
/// lists it, or just its number if Home doesn't list it.
fn header(id: SessionId, sessions: &[Session]) -> ReviewHeader {
    sessions.iter().find(|s| s.id == id.get()).map_or_else(
        || ReviewHeader {
            title: format!("session {}", id.get()),
            ..ReviewHeader::default()
        },
        |s| ReviewHeader {
            title: s.title.clone(),
            date: s.date.clone(),
            duration: s.duration,
        },
    )
}

/// Where the app goes from a page.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Next {
    /// Close nota.
    Quit,
    /// The session page opened next, if one is, else Home.
    Home,
    /// Set up a recording.
    Setup,
    /// Record with the last settings.
    Record,
}

/// The jobs that run after each stop, and whether this nota is recording.
struct Background {
    /// `None` if they can't run.
    runner: Option<Runner>,
    /// Whether this nota is recording.
    here: Arc<AtomicBool>,
}

/// Starts the job runner, or says why it couldn't be.
fn start_jobs(
    args: &RecordArgs,
    library: &Library,
    clock: &Arc<dyn Clock>,
    here: &Arc<AtomicBool>,
    loading: &Loading,
) -> (Option<Runner>, Option<String>) {
    let cant = |e: io::Error| format!("the work after a recording can't run: {e}");
    let engine = match final_engine(args) {
        Ok(engine) => engine,
        Err(e) => return (None, Some(cant(e))),
    };
    let capture = Recordings {
        library: library.clone(),
        here: Arc::clone(here),
        clock: Arc::clone(clock),
        elsewhere: Mutex::new(None),
    };
    match Runner::spawn(
        &args.data,
        library.db().clone(),
        Jobs::new(
            library.clone(),
            engine,
            Arc::clone(clock),
            CleanUp::new(
                Box::new(Installed::new(&args.data, Arc::clone(clock))),
                RATE,
                loading.clone(),
            ),
            Box::new(settings_boost),
        ),
        capture,
        FreeSpace(args.data.clone()),
        Arc::clone(clock),
    ) {
        Ok(runner) => (Some(runner), None),
        Err(e) => (None, Some(cant(e))),
    }
}

/// Whether a recording is going: this nota's, known at once, or another
/// nota's, found in the library's recording lock ([`Library::recording`])
/// at most every [`ELSEWHERE`].
struct Recordings {
    /// The library checked for another recording.
    library: Library,
    /// Whether this nota is recording.
    here: Arc<AtomicBool>,
    /// Times the interval between checks.
    clock: Arc<dyn Clock>,
    /// When another nota was last looked for, and whether one was
    /// recording.
    elsewhere: Mutex<Option<(SessionTime, bool)>>,
}

impl Capture for Recordings {
    fn recording(&self) -> bool {
        if self.here.load(Ordering::SeqCst) {
            return true;
        }
        let now = self.clock.now();
        let mut seen = self
            .elsewhere
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if let Some((at, was)) = *seen
            && now.checked_duration_since(at).unwrap_or_default() < ELSEWHERE
        {
            return was;
        }
        let is = self.library.recording();
        *seen = Some((now, is));
        is
    }
}

/// How a recording from Home went, for what comes next, with the app's
/// terminal (`S`, a [`Screen`] but in tests).
enum Recorded<S = Screen> {
    /// It was recorded, and the terminal is back for Processing.
    Back(S, SessionId),
    /// A full disk stopped it, and the terminal is back with its Recording
    /// screen, to show stopped before Home.
    Stopped(S, Box<Recording>),
    /// It failed: the terminal was restored, and Home says why.
    Failed(String),
    /// It was recorded, but the terminal failed (as after a hangup):
    /// there's nothing to show Home on.
    TerminalGone,
}

/// Records as `setup` says on the app's terminal, `home` showing while it
/// stops, and adds what it reported to `said`. No job runs meanwhile; once
/// it has stopped, its own are queued and the runner is woken for them.
fn record_from(
    args: &RecordArgs,
    (setup, choice): (Setup, SessionChoice),
    library: &Library,
    screen: Screen,
    home: &mut Home,
    said: &mut Vec<String>,
    jobs: &Background,
) -> Recorded {
    let mut record = args.clone();
    record.start = Command::Start(setup);
    record.choice = Some(choice);
    let mut stopping = |screen: &mut Screen| {
        stopping_home(home);
        // Only a courtesy: if drawing fails, the next draw says so.
        let _ = screen.clear();
        let _ = screen.terminal().draw(|frame| home.draw(frame));
    };
    let lent = Lent {
        screen,
        library: library.clone(),
        stopping: &mut stopping,
    };
    jobs.here.store(true, Ordering::SeqCst);
    // A job running now stops within a moment; the recording doesn't wait
    // for it.
    if let Some(runner) = &jobs.runner {
        runner.wake();
    }
    let recorded = record_in(&record, Some(lent));
    jobs.here.store(false, Ordering::SeqCst);
    if let Some(runner) = &jobs.runner {
        runner.wake();
    }
    recorded_result(recorded, said)
}

/// Keeps the recording's result for the next page and the closing report.
fn recorded_result<S>(
    recorded: Result<(crate::record::Outcome, Option<Returned<S>>), BoxError>,
    said: &mut Vec<String>,
) -> Recorded<S> {
    match recorded {
        Ok((outcome, back)) => {
            said.push(format!(
                "nota: recorded to {} ({} segments)",
                outcome.session.display(),
                outcome.segments
            ));
            said.extend(outcome.notes.iter().map(|note| format!("  {note}")));
            match back {
                None => Recorded::TerminalGone,
                Some(Returned {
                    screen,
                    stopped: None,
                }) => Recorded::Back(screen, outcome.id),
                Some(Returned {
                    screen,
                    stopped: Some(stopped),
                }) => Recorded::Stopped(screen, Box::new(stopped)),
            }
        }
        Err(e) => {
            said.push(format!("nota: the recording failed: {e}"));
            Recorded::Failed(e.to_string())
        }
    }
}

/// Runs Home on `screen` until it asks for something, or a signal closes
/// it.
fn show_home(
    screen: &mut Screen,
    home: &mut Home,
    listing: &mut Listing<'_>,
    quit: &QuitSignals,
) -> Result<Action, BoxError> {
    let (ui, ui_events) = mpsc::channel();
    quit.show_home(Some(ui.clone()));
    // A signal before Home was there to take it.
    if quit.asked() {
        quit.show_home(None);
        return Ok(Action::Quit);
    }
    let input = InputThread::spawn(ui, Arc::clone(&listing.clock));
    let ran = input.map_err(BoxError::from).and_then(|input| {
        // A new screen: drawn whole, not as changes to the last one's cells.
        let ran = screen.clear().map_err(RunError::Terminal).and_then(|()| {
            nota_tui::run_home(screen.terminal(), home, &ui_events, &mut |home| {
                listing.refresh(home);
            })
        });
        let _ = input.stop();
        match ran {
            Ok(action) => Ok(action),
            Err(RunError::Terminal(e)) => Err(format!("the screen failed: {e}").into()),
            Err(RunError::InputLost(kind)) => Err(format!("the keyboard was lost: {kind}").into()),
            Err(RunError::CommandsClosed(_)) => Ok(Action::Quit),
        }
    });
    quit.show_home(None);
    ran
}

/// How the stopped Recording screen was left.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Left {
    /// `⏎`, or the keyboard was lost: Home next.
    Home,
    /// A signal asked nota to close.
    Quit,
    /// The terminal failed, for this reason.
    TerminalGone(String),
}

/// Shows `recording`, which a full disk stopped, on `screen` until `⏎`, a
/// lost keyboard or a signal (see [`wait_stopped`]), with keys read
/// afresh: the recording's own input thread has stopped. The terminal
/// comes back for Home.
///
/// # Errors
///
/// If the terminal fails, as Home's does.
fn show_stopped(
    mut screen: Screen,
    recording: &mut Recording,
    clock: &Arc<dyn Clock>,
    quit: &QuitSignals,
) -> Result<Screen, BoxError> {
    let (ui, events) = mpsc::channel();
    // Without keys there's no way to leave the screen: Home at once.
    let Ok(input) = InputThread::spawn(ui.clone(), Arc::clone(clock)) else {
        return Ok(screen);
    };
    // Drawn whole: Home's stopping line was drawn over it.
    let left = match screen.clear() {
        Ok(()) => wait_stopped(screen.terminal(), recording, (ui, &events), quit),
        Err(e) => Left::TerminalGone(e.to_string()),
    };
    let _ = input.stop();
    match left {
        Left::TerminalGone(e) => Err(format!("the screen failed: {e}").into()),
        Left::Home | Left::Quit => Ok(screen),
    }
}

/// Shows the stopped `recording` on `terminal` until `⏎` is pressed, the
/// keyboard is lost, or a signal asks nota to close: while it waits,
/// signals reach its events (`ui`, read from `events`), as they reach
/// Home's.
fn wait_stopped<B: Backend>(
    terminal: &mut Terminal<B>,
    recording: &mut Recording,
    (ui, events): (Sender<Event>, &Receiver<Event>),
    quit: &QuitSignals,
) -> Left {
    quit.show_home(Some(ui));
    // A signal before the wait was there to take it.
    let waited = if quit.asked() {
        Ok(())
    } else {
        recording.wait_stopped(terminal, events)
    };
    quit.show_home(None);
    match waited {
        Err(RunError::Terminal(e)) => Left::TerminalGone(e.to_string()),
        _ if quit.asked() => Left::Quit,
        Ok(()) | Err(RunError::InputLost(_) | RunError::CommandsClosed(_)) => Left::Home,
    }
}

/// The engines named on Setup, which says when they hear: live and again
/// after the stop.
const fn engines_line(args: &RecordArgs) -> &'static str {
    if args.models.is_some() {
        "parakeet, live and after the stop"
    } else {
        "no live text"
    }
}

/// The packs installed under `args`' data directory, for Setup's Subject
/// and `R`; none if they can't be read, which `said` then says.
fn installed_packs(args: &RecordArgs, clock: &Arc<dyn Clock>, said: &mut Vec<String>) -> Vec<Pack> {
    Installed::new(&args.data, Arc::clone(clock))
        .packs()
        .unwrap_or_else(|why| {
            said.push(format!("nota: {why}"));
            Vec::new()
        })
}

/// The engines named on Home's bottom border: the transcriber, and the
/// decider `R` would ask when it sends the transcript off the machine
/// (`parakeet → claude ☁`), so `R` never sends it unmarked. The endpoint,
/// as Home shows it (`shown`), is marked unless it's on this machine; one
/// that isn't shown gives way to the local decider, as `R` keeps it.
fn engines(args: &RecordArgs, decider: Decider, shown: Option<&engines::Shown>) -> String {
    let transcriber = if args.models.is_some() {
        "parakeet"
    } else {
        "no live text"
    };
    let here = shown.is_some_and(|shown| shown.place == Place::Local);
    match engines::kept_decider(decider, shown) {
        Decider::Local => transcriber.to_owned(),
        Decider::Endpoint if here => transcriber.to_owned(),
        decider @ (Decider::Claude | Decider::Codex | Decider::Endpoint) => {
            format!("{transcriber} → {} ☁", decider.as_str())
        }
    }
}

/// The endpoint the user's settings name now, as Home shows it, if they
/// name one that can be used.
#[cfg(unix)]
fn endpoint_now() -> Option<engines::Shown> {
    engines::endpoint_shown(&crate::settings::Environment::current())
}

/// No endpoint is set up off unix.
#[cfg(not(unix))]
const fn endpoint_now() -> Option<engines::Shown> {
    None
}

/// Home's list of the sessions, and when it was last read, so it can be
/// read again while Home stays open: every [`RELIST`], and as soon as the
/// local date changes, so `today` moves on at midnight.
struct Listing<'a> {
    /// The library whose sessions are shown.
    library: &'a Library,
    /// What salvage did at start.
    salvaged: &'a [Salvaged],
    /// The local time zone, read at each use so a change to it is seen.
    zone: fn() -> TimeZone,
    /// Times the interval between listings.
    clock: Arc<dyn Clock>,
    /// The calendar's time, which says what day it is.
    wall: Box<dyn Fn() -> Option<WallTime>>,
    /// Whether there's space for the jobs waiting for it, as the runner
    /// judges it.
    room: Box<dyn Fn() -> bool>,
    /// When the sessions were last listed, or a listing last failed, by
    /// `clock`, and the local date then, if the calendar's time could be
    /// read.
    listed_at: Option<(SessionTime, Option<Date>)>,
    /// While listing fails, the notice that said so on Home, once: it isn't
    /// said again at every try, and it's taken back once a listing works.
    said: Option<String>,
}

impl Listing<'_> {
    /// The sessions as Home shows them, now.
    ///
    /// # Errors
    ///
    /// If the library can't be listed.
    fn sessions(&mut self) -> io::Result<Vec<Session>> {
        let dates = self.dates();
        // Taken before listing, so time spent listing counts towards the
        // next one.
        let at = self.clock.now();
        let mut sessions: Vec<Session> = self
            .library
            .listing(RATE)?
            .into_iter()
            .map(|listed| session(listed, self.salvaged, &dates))
            .collect();
        self.job_statuses(&mut sessions);
        self.listed_at = Some((at, dates.today()));
        Ok(sessions)
    }

    /// Gives ready sessions their post-stop job status.
    fn job_statuses(&self, sessions: &mut [Session]) {
        let jobs = self.library.db().with(|db| db.jobs());
        for shown in sessions.iter_mut().filter(|s| s.status == Status::Ready) {
            match &jobs {
                Ok(jobs) => job_status(shown, jobs, |id| self.no_space(id)),
                Err(error) => {
                    shown.status = Status::NeedsYou;
                    shown.detail = vec![format!("processing status couldn't be read: {error}")];
                }
            }
        }
    }

    /// What Home says of `id`, whose jobs wait for space, if there's
    /// still none: that a full disk stopped its recording, if its timeline
    /// says so (a timeline that can't be read says nothing), else that the
    /// disk is full. `None` once there's space: the jobs then wait for
    /// the runner, or for whatever else they lack.
    fn no_space(&self, id: SessionId) -> Option<&'static str> {
        if (self.room)() {
            return None;
        }
        let stopped = self
            .library
            .db()
            .with(|db| db.disk_filled(id))
            .unwrap_or(false);
        Some(if stopped {
            "stopped early: disk full · free space to finish"
        } else {
            "the disk is full · free space to finish"
        })
    }

    /// Gives `home` the sessions again if a listing is due: [`RELIST`] has
    /// passed since the last, or the local date has changed. If listing
    /// fails, Home keeps the list it has and says why, once until a
    /// listing works again, without replacing another problem it shows.
    fn refresh(&mut self, home: &mut Home) {
        if self.due() {
            self.relist(home);
        }
    }

    /// Lists now after a page change, keeping the old list if reading fails.
    fn relist(&mut self, home: &mut Home) {
        match self.sessions() {
            Ok(sessions) => {
                if self
                    .said
                    .take()
                    .is_some_and(|said| home.notice() == Some(&said))
                {
                    home.set_notice(None);
                }
                home.set_sessions(sessions);
            }
            Err(e) => {
                // Not listed: wait the interval before trying again, even
                // if the date has changed since the last listing.
                self.listed_at = Some((self.clock.now(), self.today()));
                if self.said.is_none() && home.notice().is_none() {
                    home.set_notice(Some(format!("the sessions couldn't be listed: {e}")));
                    self.said = home.notice().map(str::to_owned);
                }
            }
        }
    }

    /// Now, and the local time zone.
    fn dates(&self) -> Dates {
        Dates {
            now: (self.wall)(),
            zone: (self.zone)(),
        }
    }

    /// Today's local date, if the calendar's time can be read.
    fn today(&self) -> Option<Date> {
        self.dates().today()
    }

    fn due(&self) -> bool {
        let Some((at, day)) = self.listed_at else {
            return true;
        };
        self.clock
            .now()
            .checked_duration_since(at)
            .unwrap_or_default()
            >= RELIST
            || self.today() != day
    }
}

/// Shows the recording's stop without replacing Home's list.
fn stopping_home(home: &mut Home) {
    home.set_busy(Some(STOPPING.to_owned()));
}

/// Gives one ready session the status of its jobs. Clean-up waiting for a
/// decider leaves it ready, saying so. Jobs waiting for
/// space need you to free some while there's none (`no_space` says what
/// Home says of it then, see [`Listing::no_space`]). The status comes first
/// in its detail, before what salvage said of it (a kept temp file, say).
fn job_status(
    shown: &mut Session,
    jobs: &[nota_store::Job],
    no_space: impl FnOnce(SessionId) -> Option<&'static str>,
) {
    let id = SessionId::new(shown.id);
    let own = || jobs.iter().filter(|job| job.session == id);
    if let Some(why) = own().find_map(|job| match &job.state {
        JobState::Failed(why) => Some(why),
        _ => None,
    }) {
        shown.status = Status::NeedsYou;
        shown.detail.insert(0, format!("processing failed: {why}"));
    } else if let Some(why) = own()
        .any(|job| job.state == JobState::Waiting(Some(Wait::Space)))
        .then(|| no_space(id))
        .flatten()
    {
        shown.status = Status::NeedsYou;
        shown.detail.insert(0, why.to_owned());
    } else if let Some(job) = own().find(|job| !settled(job)) {
        shown.status = Status::Processing;
        let doing = match job.kind {
            JobKind::FinalPass => "final transcript queued or running",
            JobKind::HotwordPass => "terms heard again queued or running",
            JobKind::CleanUp => "term fixes queued or running",
        };
        shown.detail.insert(0, doing.into());
    } else if own().any(|job| job.state == JobState::Waiting(Some(Wait::Decider))) {
        shown
            .detail
            .insert(0, "term fixes wait for a decider".into());
    }
}

/// Whether `job` leaves its session ready: it's done, or it waits for a
/// decider, which nothing else needs.
fn settled(job: &nota_store::Job) -> bool {
    matches!(
        job.state,
        JobState::Done | JobState::Waiting(Some(Wait::Decider))
    )
}

/// How Home words a session's date: `today`, `2 Oct` this year, `Oct 2025`
/// before it, in the local time zone.
struct Dates {
    /// Now, if the calendar's time can be read; without it, no day is
    /// `today`.
    now: Option<WallTime>,
    /// The local time zone for date labels.
    zone: TimeZone,
}

impl Dates {
    /// Today's local date, if now is known.
    fn today(&self) -> Option<Date> {
        let now = Timestamp::from_second(self.now?.unix_seconds()).ok()?;
        Some(now.to_zoned(self.zone.clone()).date())
    }

    /// The default title of a recording started now: `9 Oct, 14:05`, in the
    /// local time zone, or `Recording` if the calendar's time can't be read.
    fn title(&self) -> String {
        self.now
            .and_then(|now| Timestamp::from_second(now.unix_seconds()).ok())
            .map_or_else(
                || "Recording".to_owned(),
                |now| {
                    now.to_zoned(self.zone.clone())
                        .strftime("%-d %b, %H:%M")
                        .to_string()
                },
            )
    }

    /// Today's local date in words (`9 Oct`), for a subject's title, if
    /// the calendar's time can be read.
    fn day(&self) -> Option<String> {
        let now = Timestamp::from_second(self.now?.unix_seconds()).ok()?;
        Some(
            now.to_zoned(self.zone.clone())
                .strftime("%-d %b")
                .to_string(),
        )
    }

    /// The local date of `at`, in words.
    fn label(&self, at: WallTime) -> Option<String> {
        let date = Timestamp::from_second(at.unix_seconds())
            .ok()?
            .to_zoned(self.zone.clone());
        let today = self
            .now
            .and_then(|now| Timestamp::from_second(now.unix_seconds()).ok())
            .map(|now| now.to_zoned(self.zone.clone()));
        Some(match today {
            Some(today) if today.date() == date.date() => "today".to_owned(),
            Some(today) if today.year() != date.year() => date.strftime("%b %Y").to_string(),
            _ => date.strftime("%-d %b").to_string(),
        })
    }
}

/// How Home shows `listed`, given what salvage did to it at start.
fn session(listed: Listed, salvaged: &[Salvaged], dates: &Dates) -> Session {
    let id = listed.id;
    let salvage = salvaged.iter().find(|s| salvaged_id(s) == id);
    let (status, detail) = match (listed.needs, salvage) {
        // Salvage at start failed, and what it would have saved is still
        // there: its error says why better than the listing can, and each
        // file it held before it failed is named after it.
        (Needs::Attention(_), Some(Salvaged::Failed(_, e, done))) => {
            let mut detail = vec![format!("salvage failed: {e}")];
            detail.extend(crate::record::held_notes(done));
            (Status::NeedsYou, detail)
        }
        (Needs::Attention(why), Some(Salvaged::Left(_, _, held))) => {
            let notes = crate::record::held_notes(held);
            let detail = if notes.is_empty() { vec![why] } else { notes };
            (Status::NeedsYou, detail)
        }
        (Needs::Attention(why), _) => (Status::NeedsYou, vec![why]),
        (Needs::InUse, _) => (Status::Processing, vec!["being recorded".to_owned()]),
        // Salvage at start failed, but nothing is left to save: a later
        // salvage (each recording's start salvages too) finished, or the
        // failure came once every journal was gone. Only the temp files it
        // couldn't remove are still worth naming.
        (Needs::Nothing, Some(Salvaged::Failed(_, _, done))) => {
            (Status::Ready, crate::record::kept_temp_notes(done))
        }
        (Needs::Nothing, Some(Salvaged::InUse(_)) | None) => (Status::Ready, Vec::new()),
        (Needs::Nothing, Some(Salvaged::Done(_, aside))) => (Status::Ready, recovered(aside, None)),
        (Needs::Nothing, Some(Salvaged::Left(_, aside, held))) => {
            (Status::Ready, recovered(aside, Some(held)))
        }
    };
    Session {
        id: id.get(),
        title: listed
            .title
            .unwrap_or_else(|| format!("session {}", id.get())),
        status,
        duration: listed.recorded,
        date: listed.started_at.and_then(|at| dates.label(at)),
        detail,
    }
}

/// What Home says of a session salvage recovered, once nothing in it needs
/// the user: journals it left, or set aside as damaged, show as attention
/// while they're there. "Nothing lost" only if salvage set nothing aside
/// (`aside`). The segment temp files `held` names as kept follow, each
/// with its cause: the listing doesn't look for them, and a temp is never
/// the only copy of anything, so it's still nothing lost.
fn recovered(aside: &[PathBuf], held: Option<&Published>) -> Vec<String> {
    let recovered = if aside.is_empty() {
        "recovered after a crash · nothing lost"
    } else {
        "recovered after a crash"
    };
    let mut detail = vec![recovered.to_owned()];
    detail.extend(held.map(crate::record::kept_temp_notes).unwrap_or_default());
    detail
}

const fn salvaged_id(salvaged: &Salvaged) -> SessionId {
    match salvaged {
        Salvaged::Done(id, _)
        | Salvaged::Left(id, _, _)
        | Salvaged::InUse(id)
        | Salvaged::Failed(id, _, _) => *id,
    }
}

#[cfg(test)]
mod tests;
