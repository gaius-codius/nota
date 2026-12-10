//! The Setup page: the Setup screen on the app's terminal, with the
//! recorder listening to both sources so each one's meter moves before a
//! session exists.
//!
//! Nothing here records. A [`Preview`] opens a stream per source and
//! reports levels; it has no session, journal or database. Only `⏎` ends
//! the page with a [`Done::Start`], and the recording starts after the
//! preview's streams are closed.
//!
//! What the user chose is kept (see `remembered`) before the recording
//! starts, for `R` to use next time. If it can't be kept, the recording
//! still starts and the closing report says so. The subjects are the
//! installed packs; the engines screen's deciders and statuses come from
//! [`super::engines`](mod@super::engines), and `d` there keeps the default as it's pressed.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver};
use std::time::Duration;

use nota_core::recorder::{Input, Setup};
use nota_core::{Clock, SessionTime};
use nota_recorder::capture::{CaptureBackend, Devices, Preview, PreviewEvent, Source as Capture};
use nota_recorder::disk::{CHECK_INTERVAL, Usage};
use nota_recorder::fs::{Fs, StdFs};
use nota_store::Pack;
use nota_tui::{Choice, InputThread, RunError, SetupAction, Theme};

use super::engines;
use super::remembered::{self, Remembered, Subject};
use crate::choice::{ChosenPack, Decider, SessionChoice};
use crate::library::Library;
use crate::record::{
    BoxError, MIC, QuitSignals, RATE, RecordArgs, SYSTEM, last_setup, segment_length, source_of,
};
use crate::terminal::Screen;

/// How the Setup page ended.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Done {
    /// `⏎`: record with this setup, which is what the choice was. The note
    /// says why the choice couldn't be kept for next time, if it couldn't.
    /// Last, the endpoint as the engines screen showed it, which a
    /// recording that chose it keeps.
    Start(
        Setup,
        Box<Remembered>,
        Option<String>,
        Option<engines::Shown>,
    ),
    /// `esc`: back to Home. The note says why a new default couldn't be
    /// kept, if it couldn't.
    Back(Option<String>),
    /// Ctrl+C, or a signal: close nota.
    Quit,
}

/// What the page needs from the app.
pub(super) struct Page<'a> {
    /// Where the library is, and whether to record a tone.
    pub(super) args: &'a RecordArgs,
    /// The library, for the last recording's settings.
    pub(super) library: &'a Library,
    /// The screen colours.
    pub(super) theme: Theme,
    /// The app's clock.
    pub(super) clock: &'a Arc<dyn Clock>,
    /// Signals that close the app.
    pub(super) quit: &'a QuitSignals,
    /// The line under Engines, without engines to choose from.
    pub(super) engines: &'a str,
    /// The transcriber's name, or `None` with no live text.
    pub(super) transcriber: Option<&'a str>,
    /// The title a recording starts with unless it's changed, with no
    /// subject.
    pub(super) title: String,
    /// Today's date in words (`9 Oct`), for a subject's title; `None` if
    /// the calendar's time can't be read.
    pub(super) day: Option<String>,
    /// The installed packs, which Subject offers.
    pub(super) packs: &'a [Pack],
}

/// Shows Setup on `screen` until it asks for something, with the preview
/// on the backend the app records with.
///
/// # Errors
///
/// If the terminal fails or the keyboard is lost, or the preview's thread
/// can't be started.
pub(super) fn show(screen: &mut Screen, page: &Page<'_>) -> Result<Done, BoxError> {
    #[cfg(feature = "fake-capture")]
    if page.args.tone {
        let tone =
            crate::tone::Tone::new(Arc::clone(page.clock), crate::tone::Happenings::default());
        return show_with(screen, page, tone);
    }
    #[cfg(target_os = "linux")]
    return show_with(screen, page, nota_recorder::capture::AudioBackend::detect());
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (screen, page);
        Err("recording needs Linux for now".into())
    }
}

/// Shows Setup, previewing through `backend`.
fn show_with<B: CaptureBackend + Send + 'static>(
    screen: &mut Screen,
    page: &Page<'_>,
    backend: B,
) -> Result<Done, BoxError> {
    let (preview, heard) = Preview::start(backend, RATE, Arc::clone(page.clock))?;
    let mut meters = Meters::new(
        preview,
        heard,
        page.args.data.clone(),
        Arc::clone(page.clock),
    );
    let remembered = last_choice(page.library, &page.args.data);
    let (mut setup, shown) =
        screen_for(page, remembered.as_ref(), default_decider(&page.args.data));
    let mut default_note = None;
    let (ui, events) = mpsc::channel();
    page.quit.show_home(Some(ui.clone()));
    let ran = if page.quit.asked() {
        Ok(SetupAction::Quit)
    } else {
        // The spawn's failure is the page's, after the signals are let go.
        InputThread::spawn(ui, Arc::clone(page.clock))
            .map_err(|e| RunError::InputLost(e.kind()))
            .and_then(|input| {
                let ran = screen.clear().map_err(RunError::Terminal).and_then(|()| {
                    nota_tui::run_setup(screen.terminal(), &mut setup, &events, &mut |setup| {
                        meters.refresh(setup);
                        keep_default(setup, &page.args.data, &mut default_note);
                    })
                });
                let _ = input.stop();
                ran
            })
    };
    page.quit.show_home(None);
    // A `d` in the last batch of keys, before Setup ended, is kept too.
    keep_default(&mut setup, &page.args.data, &mut default_note);
    // The preview's streams close before anything else opens them.
    drop(meters);
    match ran {
        Ok(SetupAction::Start) => Ok(start(
            &setup.chosen(),
            &page.args.data,
            page.packs,
            default_note,
            shown,
        )),
        Ok(SetupAction::Back) => Ok(Done::Back(default_note)),
        Ok(SetupAction::Quit) | Err(RunError::CommandsClosed(_)) => Ok(Done::Quit),
        Err(RunError::Terminal(e)) => Err(format!("the screen failed: {e}").into()),
        Err(RunError::InputLost(kind)) => Err(format!("the keyboard was lost: {kind}").into()),
    }
}

/// The screen as the page opens it: the title, the subjects with the
/// last one chosen, the engines with `default` chosen, and the last
/// settings if there are any; and the endpoint as its engines show it.
fn screen_for(
    page: &Page<'_>,
    remembered: Option<&Remembered>,
    default: Decider,
) -> (nota_tui::Setup, Option<engines::Shown>) {
    let subject = remembered.and_then(|last| last.subject.as_ref());
    let setup = nota_tui::Setup::new(&page.title, page.engines, page.theme)
        .with_subjects(subjects(page), &chosen_subjects(subject, page.packs));
    let (setup, shown) = with_engines(setup, page.transcriber, default);
    let setup = match remembered {
        Some(last) => setup.remembering(last.listen, last.system.clone(), last.microphone.clone()),
        None => setup,
    };
    (setup, shown)
}

/// `setup` with the engines screen's engines, `default` chosen, and the
/// endpoint as they show it; deciders are set up on unix only, so
/// elsewhere it has none.
#[cfg(unix)]
fn with_engines(
    setup: nota_tui::Setup,
    transcriber: Option<&str>,
    default: Decider,
) -> (nota_tui::Setup, Option<engines::Shown>) {
    let env = crate::settings::Environment::current();
    let (listed, shown) = engines::listed_showing(transcriber, &env, default, default);
    (setup.with_engines(listed), shown)
}

/// `setup` as it is: there are no deciders to choose off unix.
#[cfg(not(unix))]
fn with_engines(
    setup: nota_tui::Setup,
    _: Option<&str>,
    _: Decider,
) -> (nota_tui::Setup, Option<engines::Shown>) {
    (setup, None)
}

/// The installed packs as Subject offers them: `pharmacy 2026.11`, with
/// the title `Pharmacy · 9 Oct`.
fn subjects(page: &Page<'_>) -> Vec<nota_tui::Subject> {
    page.packs
        .iter()
        .map(|pack| {
            let pack = pack.pack_ref();
            let name = capitalised(pack.name());
            nota_tui::Subject {
                name: pack.name().to_owned(),
                label: format!("{} {}", pack.name(), pack.version()),
                title: match &page.day {
                    Some(day) => format!("{name} · {day}"),
                    None => name,
                },
            }
        })
        .collect()
}

/// `text` with its first letter in capitals.
fn capitalised(text: &str) -> String {
    let mut chars = text.chars();
    chars.next().map_or_else(String::new, |first| {
        first.to_uppercase().chain(chars).collect()
    })
}

/// The subjects Setup opens on, by their places in `packs`, in order: the
/// remembered packs still installed, none if none was chosen, else the
/// first pack. Remembered packs that are all no longer installed give way
/// to the first.
fn chosen_subjects(remembered: Option<&Subject>, packs: &[Pack]) -> Vec<usize> {
    let first: Vec<usize> = (!packs.is_empty()).then_some(0).into_iter().collect();
    let Some(remembered) = remembered else {
        return first;
    };
    let chosen = remembered.packs();
    if chosen.is_empty() {
        return Vec::new();
    }
    let installed: Vec<usize> = chosen
        .iter()
        .filter_map(|chosen| packs.iter().position(|p| chosen.is(p)))
        .collect();
    if installed.is_empty() {
        first
    } else {
        installed
    }
}

/// The default decider kept in `data`, or the local one.
fn default_decider(data: &std::path::Path) -> Decider {
    remembered::read_default(&StdFs, data)
        .ok()
        .flatten()
        .unwrap_or_default()
}

/// Keeps the decider `d` made the default in `data`, if it made one since
/// the last look, noting in `note` if it couldn't be kept.
fn keep_default(setup: &mut nota_tui::Setup, data: &std::path::Path, note: &mut Option<String>) {
    let Some(made) = setup.take_new_default() else {
        return;
    };
    let decider = engines::at(made);
    *note = remembered::write_default(&StdFs, data, decider)
        .err()
        .map(|e| format!("the default engine couldn't be kept: {e}"));
}

/// Keeps `choice` for `R`, with `packs` the subjects it chose among, and
/// says what to record. `note` is what went wrong before, if anything;
/// `shown` is the endpoint as the engines screen showed it.
fn start(
    choice: &Choice,
    data: &std::path::Path,
    packs: &[Pack],
    note: Option<String>,
    shown: Option<engines::Shown>,
) -> Done {
    let subject = Subject::of(
        choice
            .subjects
            .iter()
            .filter_map(|&at| packs.get(at))
            .map(ChosenPack::of)
            .collect(),
    );
    let kept = Remembered {
        listen: choice.listen,
        system: choice.system.clone(),
        microphone: choice.microphone.clone(),
        subject: Some(subject),
        decider: engines::at(choice.decider.unwrap_or_default()),
    };
    let unkept = remembered::write(&StdFs, data, &kept)
        .err()
        .map(|e| format!("the choices couldn't be kept for next time: {e}"));
    let note = match (note, unkept) {
        (Some(a), Some(b)) => Some(format!("{a}; {b}")),
        (a, b) => a.or(b),
    };
    Done::Start(
        kept.setup(choice.title.clone()),
        Box::new(kept),
        note,
        shown,
    )
}

/// The decider `R` would ask: the last chosen (`chosen`, if Setup chose
/// in this run, else what it kept), or the default if none was kept.
pub(super) fn last_decider(data: &std::path::Path, chosen: Option<&Remembered>) -> Decider {
    chosen
        .cloned()
        .or_else(|| remembered::read(&StdFs, data).ok().flatten())
        .map_or_else(|| default_decider(data), |kept| kept.decider)
}

/// The last subject and decider (`chosen`, if Setup chose in this run,
/// else what it kept), or no pack and the default decider if none was
/// kept: what `R` keeps in the session, with the decider Home drew in
/// place of this one. A pack that's no longer among `installed` is left
/// out, and the note names it; the rest are kept.
pub(super) fn last_session_choice(
    data: &std::path::Path,
    chosen: Option<&Remembered>,
    installed: &[Pack],
) -> (SessionChoice, Option<String>) {
    let kept = chosen
        .cloned()
        .or_else(|| remembered::read(&StdFs, data).ok().flatten());
    let Some(kept) = kept else {
        let decider = default_decider(data);
        return (
            SessionChoice {
                packs: Vec::new(),
                decider,
                endpoint: None,
            },
            None,
        );
    };
    let mut choice = kept.choice();
    let gone: Vec<ChosenPack> = choice
        .packs
        .iter()
        .filter(|pack| !installed.iter().any(|p| pack.is(p)))
        .cloned()
        .collect();
    choice.packs.retain(|pack| !gone.contains(pack));
    let note = gone_note(&gone, choice.packs.is_empty());
    (choice, note)
}

/// What `R` says of the last subject's packs that are `gone`, if any: each
/// by name and version, and whether the recording has none left (`none`)
/// or goes on with the rest.
fn gone_note(gone: &[ChosenPack], none: bool) -> Option<String> {
    let named: Vec<String> = gone
        .iter()
        .map(|pack| format!("{} {}", pack.name, pack.version))
        .collect();
    let (packs, are, them) = match named.len() {
        0 => return None,
        1 => ("pack", "isn't", "it"),
        _ => ("packs", "aren't", "them"),
    };
    let after = if none {
        "has none".to_owned()
    } else {
        format!("goes without {them}")
    };
    Some(format!(
        "the last subject's {packs} {} {are} installed, so this recording {after}",
        named.join(", ")
    ))
}

/// What Setup chose last: the file Setup keeps, else the last recording's
/// tracks.
pub(super) fn last_choice(library: &Library, data: &std::path::Path) -> Option<Remembered> {
    if let Ok(Some(kept)) = remembered::read(&StdFs, data) {
        return Some(kept);
    }
    let setup = last_setup(library)?;
    let input = |input: Option<Input>| input.unwrap_or(Input::Default);
    Some(Remembered {
        system: input(setup.system),
        microphone: input(setup.mic),
        ..Remembered::both()
    })
}

/// The recording's setup for `R`: the last recording's title, and what
/// Setup last chose (`chosen`, if it chose in this run, else what it kept),
/// or else the sources the last recording had.
pub(super) fn last_setup_for(
    library: &Library,
    data: &std::path::Path,
    chosen: Option<&Remembered>,
) -> Setup {
    let rows = last_setup(library);
    let kept = chosen
        .cloned()
        .or_else(|| remembered::read(&StdFs, data).ok().flatten());
    match (kept, rows) {
        (Some(kept), rows) => {
            kept.setup(rows.map_or_else(|| "Recording".to_owned(), |rows| rows.title))
        }
        (None, Some(rows)) => rows,
        (None, None) => Remembered::both().setup("Recording".to_owned()),
    }
}

/// How long a source may go without a level before its meter says there's
/// no signal: levels come every 100 ms while a stream runs, so a stream
/// that went quiet for this long has stopped (its device was unplugged,
/// say).
const STALE: Duration = Duration::from_secs(1);

/// The preview, and what the screen takes from it.
struct Meters {
    preview: Preview,
    heard: Receiver<PreviewEvent>,
    /// What the preview listens to now, if it's been told.
    listening: Option<[(nota_tui::Source, Input); 2]>,
    /// Where the recording would go.
    data: PathBuf,
    clock: Arc<dyn Clock>,
    /// When the space was last measured, and for how many tracks.
    measured: Option<(SessionTime, usize)>,
    /// When each source's last level came (system audio, then microphone),
    /// if one has since the preview was last pointed at it.
    heard_at: [Option<SessionTime>; 2],
    /// Whether each source's stream failed or went quiet.
    failed: [bool; 2],
    /// Whether the preview has told the devices once: the first telling is
    /// the list, not a change.
    devices_known: bool,
    /// Whether a failed source should be listened to again: the devices
    /// changed since it failed, so what it needed may be there now.
    retry: bool,
}

impl Meters {
    /// Meters for `preview`, whose events come on `heard`, measuring the
    /// space left where `data` is.
    fn new(
        preview: Preview,
        heard: Receiver<PreviewEvent>,
        data: PathBuf,
        clock: Arc<dyn Clock>,
    ) -> Self {
        Self {
            preview,
            heard,
            listening: None,
            data,
            clock,
            measured: None,
            heard_at: [None; 2],
            failed: [false; 2],
            devices_known: false,
            retry: false,
        }
    }

    /// Gives `setup` what the preview has heard, points the preview at
    /// what `setup` now says (again, if a source failed and the devices
    /// have changed), and measures the space if it's due.
    fn refresh(&mut self, setup: &mut nota_tui::Setup) {
        while let Ok(event) = self.heard.try_recv() {
            self.take(setup, event);
        }
        self.expire(setup);
        let inputs = setup.inputs();
        if self.retry || self.listening.as_ref() != Some(&inputs) {
            self.preview.listen(&sources(&inputs));
            self.listening = Some(inputs);
            self.heard_at = [None; 2];
            self.failed = [false; 2];
            self.retry = false;
        }
        self.measure(setup);
    }

    /// Takes in one event from the preview: gives it to `setup`, and notes
    /// when each source was heard, and whether one failed.
    fn take(&mut self, setup: &mut nota_tui::Setup, event: PreviewEvent) {
        match &event {
            PreviewEvent::Level { track, .. } => {
                if let Some(at) = meter_of(*track) {
                    self.heard_at[at] = Some(self.clock.now());
                    self.failed[at] = false;
                }
            }
            PreviewEvent::Failed { track, .. } => {
                if let Some(at) = meter_of(*track) {
                    self.heard_at[at] = None;
                    self.failed[at] = true;
                }
            }
            // The list changed: a device that wasn't there may be now.
            PreviewEvent::Devices(_) => {
                self.retry |= self.devices_known && self.failed.contains(&true);
                self.devices_known = true;
            }
        }
        apply(setup, event);
    }

    /// Marks a source whose levels stopped coming as having no signal.
    fn expire(&mut self, setup: &mut nota_tui::Setup) {
        let now = self.clock.now();
        for (at, source) in [nota_tui::Source::System, nota_tui::Source::Microphone]
            .into_iter()
            .enumerate()
        {
            let silent = self.heard_at[at].is_some_and(|heard| {
                now.checked_duration_since(heard).unwrap_or_default() >= STALE
            });
            if silent {
                self.heard_at[at] = None;
                self.failed[at] = true;
                setup.set_failed(source);
            }
        }
    }

    /// Tells `setup` how much recording the disk has room for: when it's
    /// first drawn, every [`CHECK_INTERVAL`], and when the number of tracks
    /// changes.
    fn measure(&mut self, setup: &mut nota_tui::Setup) {
        let now = self.clock.now();
        let tracks = setup.tracks();
        let due = self.measured.is_none_or(|(at, was)| {
            was != tracks || now.checked_duration_since(at).unwrap_or_default() >= CHECK_INTERVAL
        });
        if due {
            self.measured = Some((now, tracks));
            setup.set_space(room(&StdFs, &self.data, tracks));
        }
    }
}

/// Where a track's meter is in [`Meters`]: system audio, then microphone.
fn meter_of(track: nota_core::TrackId) -> Option<usize> {
    match track {
        SYSTEM => Some(0),
        MIC => Some(1),
        _ => None,
    }
}

/// How much recording `tracks` tracks would fit in what `fs` says the disk
/// holding `data` has left, or nothing if it can't say. A recording makes no
/// ballast while it runs (it makes one when it ends), so all the free space
/// is the recording's.
fn room<S: Fs>(fs: &S, data: &std::path::Path, tracks: usize) -> Option<Duration> {
    let free = fs.free_space(data).ok()?;
    Some(Usage::new(tracks, RATE, segment_length()).time_left(free))
}

/// Gives `setup` what the preview reported.
fn apply(setup: &mut nota_tui::Setup, event: PreviewEvent) {
    let screen_source = |track| match track {
        SYSTEM => Some(nota_tui::Source::System),
        MIC => Some(nota_tui::Source::Microphone),
        _ => None,
    };
    match event {
        PreviewEvent::Level { track, level } => {
            if let Some(source) = screen_source(track) {
                setup.set_level(source, level);
            }
        }
        PreviewEvent::Failed { track, .. } => {
            if let Some(source) = screen_source(track) {
                setup.set_failed(source);
            }
        }
        PreviewEvent::Devices(devices) => setup.set_devices(listed(devices)),
    }
}

/// The devices as the screen lists them.
fn listed(devices: Devices) -> nota_tui::Devices {
    let device = |d: nota_recorder::capture::Device| nota_tui::Device {
        name: d.name,
        description: d.description,
    };
    nota_tui::Devices {
        outputs: devices.outputs.into_iter().map(device).collect(),
        inputs: devices.inputs.into_iter().map(device).collect(),
        default_output: devices.default_output,
        default_input: devices.default_input,
    }
}

/// The tracks and sources the preview listens to for what `setup` chose.
fn sources(inputs: &[(nota_tui::Source, Input); 2]) -> Vec<(nota_core::TrackId, Capture)> {
    inputs
        .iter()
        .map(|(source, input)| match source {
            nota_tui::Source::System => (SYSTEM, source_of(input, Capture::SystemAudio)),
            nota_tui::Source::Microphone => (MIC, source_of(input, Capture::Microphone)),
        })
        .collect()
}

#[cfg(test)]
mod tests;
