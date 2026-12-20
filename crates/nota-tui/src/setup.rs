//! The Setup screen (the UI spec's `SetupM3`): the title, the subject (the
//! term pack the session uses), what to listen to with a live level meter
//! for each source, the engines, and the space left. Given no subjects or
//! engines ([`Setup::with_subjects`], [`Setup::with_engines`]), it's the
//! `SetupM2` screen: no Subject row, and a read-only engines line.
//!
//! ```text
//! ╭─ ≈ nota · new recording ─────────────────── last settings ─╮
//! │                                                            │
//! │   Title      Pharmacy · 9 Oct                              │
//! │                                                            │
//! │   Subject    ● pharmacy v1   ○ none                        │
//! │                                                            │
//! │ ▸ Listen to  pick the one that moves                       │
//! │              ● System audio  Speakers · default  ▅▂▁▄▇▆▂▁  │
//! │              ○ Microphone    Seiren Mini         ▁▁▁▁▁▁▁▁  │
//! │              ○ Both                                        │
//! │                                                            │
//! │              Records everything playing on Speakers,       │
//! │              notifications included.                       │
//! │                                                            │
//! │   Engines    parakeet → qwen 4b                            │
//! │              ✓ everything stays on this machine            │
//! │                                                            │
//! │              ⚠ space for about 2h 10m of recording         │
//! ╰─ ⏎ start  tab next  ↑↓ source  ←→ device  m engines  esc back ─╯
//! ```
//!
//! The title starts as the chosen subject's (`Pharmacy · 9 Oct`), or the
//! date and time with none, and follows the subject until it's typed in.
//!
//! A session can use several packs. While one pack or none is chosen,
//! `←→` picks one, as a radio button. With more than one pack installed,
//! `+` chooses another: the one `←→` is on if it isn't chosen, else the
//! next not chosen, which `←→` then moves to (`● pharmacy v1   ● chemistry
//! v2   ○ none`). While several are chosen, `←→` only moves (the pack it's
//! on is underlined), `+` chooses and `-` drops; dropping down to one pack
//! makes `←→` pick again. Two versions of one pack are never chosen
//! together. The title follows the first pack chosen.
//! `m` opens the engines screen ([`Engines`]), where the decider is
//! chosen; the engines line names it, with `☁` and who the transcript is
//! sent to when it leaves the machine.
//!
//! Both sources' meters move whichever is chosen: the recorder listens to
//! each in a preview, with nothing written. The screen only draws what it's
//! given ([`Setup::set_level`], [`Setup::set_devices`]) and says what the
//! user chose ([`Setup::chosen`]); it opens no stream itself.
//!
//! A source names its device, never an app. It follows the system's
//! default until `←→` pins a named device; "default" is one of the choices.
//!
//! `⏎` starts, `esc` goes back to Home, and Ctrl+C closes nota. The footer
//! offers only keys that work in the field the cursor is on.

use std::time::Duration;

use nota_core::recorder::{Input, Level};
use ratatui::Frame;
use ratatui::buffer::Buffer;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use ratatui::layout::Rect;
use ratatui::text::{Line, Span};

pub use engines::{EngineOption, EngineStatus, Engines};

use self::engines::EnginesScreen;
use crate::home::duration;
use crate::level::bar;
use crate::render::{Keep, MIN_HEIGHT, MIN_WIDTH, frame_row, too_small, truncate};
use crate::text::{display_width, graphemes, is_drawn, wrap};
use crate::theme::Theme;

/// The longest title, in characters. A title is one line; this only keeps a
/// stuck key from growing it without bound.
const MAX_TITLE_CHARS: usize = 120;

/// How many recent levels a meter shows, one bar each.
const METER_BARS: usize = 8;

/// The space line shows only below this much recording time left.
const SPACE_SHOWN_BELOW: Duration = Duration::from_hours(4);

/// Below this much time left the space line is in the accent colour
/// rather than gold.
const SPACE_URGENT_BELOW: Duration = Duration::from_hours(1);

/// The most rows the plain words about one source take. A device's
/// description comes from the audio server and can be long; the words
/// stop there so the engines and the space line stay on the screen.
const MAX_WORD_ROWS: usize = 2;

/// The column inside the frame where each field's content starts.
const CONTENT_COL: u16 = 14;

/// Columns a source's name takes in its row: `● System audio`.
const NAME_WIDTH: usize = 14;

/// The columns of a meter, and four more: two for the gap before it and two
/// for the frame's padding after it. Written as one sum, since `2 + 2` and
/// `2 * 2` are the same number and a mutation test can't tell them apart.
const METER_ROOM: usize = METER_BARS + 4;

/// A source the recorder can listen to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    /// What the output plays.
    System,
    /// The room, through an input.
    Microphone,
}

/// What to listen to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Listen {
    /// The system audio only.
    System,
    /// The microphone only.
    Microphone,
    /// Both, as two tracks.
    Both,
}

impl Listen {
    /// The three choices, in the order they're listed.
    const ALL: [Self; 3] = [Self::System, Self::Microphone, Self::Both];

    /// The source whose device `←→` changes while this is chosen: none for
    /// both, which has no device of its own.
    const fn source(self) -> Option<Source> {
        match self {
            Self::System => Some(Source::System),
            Self::Microphone => Some(Source::Microphone),
            Self::Both => None,
        }
    }

    /// Whether `source` is recorded when this is chosen.
    #[must_use]
    pub const fn records(self, source: Source) -> bool {
        matches!(
            (self, source),
            (Self::Both, _)
                | (Self::System, Source::System)
                | (Self::Microphone, Source::Microphone)
        )
    }
}

/// A device the audio server has, as the screen lists it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Device {
    /// The audio server's name for it, which pins it.
    pub name: String,
    /// Its name as the user knows it (`Speakers`).
    pub description: String,
}

/// The audio server's devices, and which are its defaults.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Devices {
    /// The outputs: capturing one records what plays on it.
    pub outputs: Vec<Device>,
    /// The inputs, such as microphones.
    pub inputs: Vec<Device>,
    /// The default output's name.
    pub default_output: Option<String>,
    /// The default input's name.
    pub default_input: Option<String>,
}

impl Devices {
    /// The devices a source can be pinned to.
    fn of(&self, source: Source) -> &[Device] {
        match source {
            Source::System => &self.outputs,
            Source::Microphone => &self.inputs,
        }
    }

    /// The name of the device `source` follows by default.
    fn default_of(&self, source: Source) -> Option<&str> {
        match source {
            Source::System => self.default_output.as_deref(),
            Source::Microphone => self.default_input.as_deref(),
        }
    }
}

/// What the user chose, once `⏎` starts the recording.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Choice {
    /// The session's title: what was typed, or the pre-filled one if it was
    /// cleared.
    pub title: String,
    /// What to listen to.
    pub listen: Listen,
    /// Where the system audio is recorded from.
    pub system: Input,
    /// Where the microphone is recorded from.
    pub microphone: Input,
    /// The chosen subjects, by their places in what
    /// [`Setup::with_subjects`] gave, in the order they were chosen; empty
    /// for none.
    pub subjects: Vec<usize>,
    /// The decider, by its place in [`Engines::deciders`], or `None` if
    /// Setup was given no engines.
    pub decider: Option<usize>,
}

/// A subject Setup offers: an installed term pack.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Subject {
    /// The pack's name (`pharmacy`): two subjects with one name, versions
    /// of one pack, are never chosen together, since a session uses one
    /// version of a pack.
    pub name: String,
    /// How the row names it (`pharmacy v1`).
    pub label: String,
    /// The title a recording on it starts with (`Pharmacy · 9 Oct`).
    pub title: String,
}

/// What Setup asks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SetupAction {
    /// `⏎`: start recording as [`Setup::chosen`] says.
    Start,
    /// `esc`: back to Home.
    Back,
    /// Ctrl+C: close nota.
    Quit,
}

/// The field the cursor is on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Field {
    /// The title, which takes typing.
    Title,
    /// The subject: `←→` picks a pack or none, `+` adds one, `-` drops one.
    Subject,
    /// The sources: `↑↓` picks one, `←→` its device.
    Listen,
}

/// The last few levels one source's preview heard.
#[derive(Debug, Clone, Copy, Default)]
struct Meter {
    /// Oldest first; none before the first level arrives.
    bars: [Option<Level>; METER_BARS],
    /// Whether the source's stream couldn't be opened or failed.
    failed: bool,
}

impl Meter {
    /// Adds `level` as the newest bar, dropping the oldest. A level means
    /// the stream is running.
    fn push(&mut self, level: Level) {
        self.bars.rotate_left(1);
        self.bars[METER_BARS - 1] = Some(level);
        self.failed = false;
    }
}

/// The Setup screen.
#[derive(Debug)]
pub struct Setup {
    /// The title as typed.
    title: String,
    /// The title it was pre-filled with with no subject, kept for a
    /// cleared one.
    default_title: String,
    /// Whether the title has been typed in: until it has, it follows the
    /// subject.
    title_typed: bool,
    /// Whether Setup has a Subject row: given subjects, even none.
    subject_row: bool,
    /// The subjects offered besides none.
    subjects: Vec<Subject>,
    /// The subject `←→` is on, by its place in `subjects`, or none.
    subject: Option<usize>,
    /// The chosen packs, by their places in `subjects`, in the order
    /// chosen; none for none. While at most one is chosen, it's the one
    /// `←→` is on.
    chosen: Vec<usize>,
    /// The engines screen, if Setup was given engines.
    engines: Option<EnginesScreen>,
    field: Field,
    listen: Listen,
    /// The device each source is pinned to, or the default.
    system: Input,
    microphone: Input,
    devices: Devices,
    meters: [Meter; 2],
    /// The engines line Setup was made with, shown without engines.
    engines_text: String,
    /// How much recording the disk has room for, if known.
    space: Option<Duration>,
    /// Whether the choices came from the last recording.
    remembered: bool,
    theme: Theme,
}

impl Setup {
    /// A Setup screen pre-filled with `title`, listening to the system audio
    /// on the default devices, naming `engines` (the line under Engines).
    /// Control and bidirectional formatting characters are dropped from
    /// both, so they can't reorder or break a row.
    #[must_use]
    pub fn new(title: &str, engines: &str, theme: Theme) -> Self {
        let title = drawn(title);
        Self {
            default_title: title.clone(),
            title,
            title_typed: false,
            subject_row: false,
            subjects: Vec::new(),
            subject: None,
            chosen: Vec::new(),
            engines: None,
            field: Field::Listen,
            listen: Listen::System,
            system: Input::Default,
            microphone: Input::Default,
            devices: Devices::default(),
            meters: [Meter::default(); 2],
            engines_text: drawn(engines),
            space: None,
            remembered: false,
            theme,
        }
    }

    /// Starts from the last recording's choices, which the top border says.
    #[must_use]
    pub fn remembering(mut self, listen: Listen, system: Input, microphone: Input) -> Self {
        self.listen = listen;
        self.system = system;
        self.microphone = microphone;
        self.remembered = true;
        self
    }

    /// Offers `subjects` and none in a Subject row, with `chosen` (their
    /// places in `subjects`, in order; none for none) chosen. A place past
    /// the list, given twice, or another version of a pack chosen before it
    /// is left out. `←→` starts on the last one. The title follows the first
    /// chosen
    /// subject until it's typed in. Control and bidirectional formatting
    /// characters are dropped from each label and title.
    #[must_use]
    pub fn with_subjects(mut self, subjects: Vec<Subject>, chosen: &[usize]) -> Self {
        self.subjects = subjects
            .into_iter()
            .map(|subject| Subject {
                name: subject.name,
                label: drawn(&subject.label),
                title: drawn(&subject.title),
            })
            .collect();
        self.subject_row = true;
        for &at in chosen {
            if self.choosable(at) {
                self.chosen.push(at);
            }
        }
        self.subject = self.chosen.last().copied();
        self.follow_subject();
        self
    }

    /// Offers `engines`: the engines line names the transcriber and the
    /// chosen decider, and `m` opens the engines screen.
    #[must_use]
    pub fn with_engines(mut self, engines: Engines) -> Self {
        self.engines = Some(EnginesScreen::new(engines));
        self
    }

    /// The decider `d` on the engines screen last made the default, by
    /// its place in [`Engines::deciders`], if it did since this was last
    /// asked: the app keeps it for later recordings. It's the one `d` was
    /// pressed on, even if another was chosen for this recording after.
    /// Asking clears it.
    pub const fn take_new_default(&mut self) -> Option<usize> {
        match &mut self.engines {
            Some(engines) => engines.take_made_default(),
            None => None,
        }
    }

    /// Whether the engines screen is showing.
    #[cfg(test)]
    fn engines_open(&self) -> bool {
        self.engines.as_ref().is_some_and(EnginesScreen::is_open)
    }

    /// Lists `devices` as what `←→` chooses between.
    pub fn set_devices(&mut self, devices: Devices) {
        self.devices = devices;
    }

    /// Shows `level` as `source`'s newest bar.
    pub fn set_level(&mut self, source: Source, level: Level) {
        self.meters[meter_index(source)].push(level);
    }

    /// Says that `source`'s stream couldn't be opened, or failed: its meter
    /// shows that instead of bars, until a level arrives.
    pub fn set_failed(&mut self, source: Source) {
        self.meters[meter_index(source)].failed = true;
    }

    /// Shows how much recording the disk has room for, or nothing if it
    /// isn't known. It shows only under four hours.
    pub fn set_space(&mut self, left: Option<Duration>) {
        self.space = left;
    }

    /// What the user has chosen so far.
    #[must_use]
    pub fn chosen(&self) -> Choice {
        let title = self.title.trim();
        Choice {
            title: if title.is_empty() {
                self.current_default().to_owned()
            } else {
                title.to_owned()
            },
            listen: self.listen,
            system: self.system.clone(),
            microphone: self.microphone.clone(),
            subjects: self.chosen.clone(),
            decider: self.engines.as_ref().map(|e| e.engines.chosen),
        }
    }

    /// Whether the pack at `at` can join the chosen ones: it's offered, and
    /// neither it nor another version of it is chosen.
    fn choosable(&self, at: usize) -> bool {
        let Some(subject) = self.subjects.get(at) else {
            return false;
        };
        !self
            .chosen
            .iter()
            .any(|&c| self.subjects.get(c).is_some_and(|s| s.name == subject.name))
    }

    /// The title a recording starts with unless one is typed: the first
    /// chosen subject's, or the date and time with none.
    fn current_default(&self) -> &str {
        self.chosen
            .first()
            .and_then(|&at| self.subjects.get(at))
            .map_or(&self.default_title, |subject| &subject.title)
    }

    /// Sets the title to the chosen subject's, unless it's been typed in.
    fn follow_subject(&mut self) {
        if !self.title_typed {
            self.title = self.current_default().to_owned();
        }
    }

    /// The input each source listens to now, for the preview: both, whichever
    /// is chosen, so every meter moves.
    #[must_use]
    pub fn inputs(&self) -> [(Source, Input); 2] {
        [
            (Source::System, self.system.clone()),
            (Source::Microphone, self.microphone.clone()),
        ]
    }

    /// How many tracks the choice records: one for a source, two for both.
    #[must_use]
    pub const fn tracks(&self) -> usize {
        match self.listen {
            Listen::Both => 2,
            Listen::System | Listen::Microphone => 1,
        }
    }

    /// Handles a key press. Returns what Setup asks for, if anything.
    ///
    /// - `⏎` starts, `esc` goes back and Ctrl+C closes nota, from any
    ///   field.
    /// - `tab` moves to the next field (the title, the subject if offered,
    ///   the sources), and `shift+tab` to the one before.
    /// - On the title, typing fills it and `backspace` deletes.
    /// - On the subject, `←→` picks a pack or none while one or none is
    ///   chosen, and only moves while several are. With more than one pack,
    ///   `+` chooses another and `-` drops the chosen pack `←→` is on.
    /// - On the sources, `↑↓` picks System audio, Microphone or Both, and
    ///   `←→` picks the chosen source's device, the default among them.
    /// - Off the title, `m` opens the engines screen if Setup has engines.
    ///   There the keys are its own (see [`Engines`]) until `esc` closes it;
    ///   Ctrl+C still closes nota.
    pub fn handle_key(&mut self, key: KeyEvent) -> Option<SetupAction> {
        if key.kind == KeyEventKind::Release {
            return None;
        }
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        if ctrl && matches!(key.code, KeyCode::Char('c' | 'C')) {
            return Some(SetupAction::Quit);
        }
        // A key held with Ctrl or Alt is another key.
        if ctrl || key.modifiers.contains(KeyModifiers::ALT) {
            return None;
        }
        if let Some(engines) = &mut self.engines
            && engines.is_open()
        {
            engines.handle_key(key.code);
            return None;
        }
        match key.code {
            KeyCode::Enter => return Some(SetupAction::Start),
            KeyCode::Esc => return Some(SetupAction::Back),
            KeyCode::Tab => self.field = self.next_field(Step::Forward),
            KeyCode::BackTab => self.field = self.next_field(Step::Back),
            KeyCode::Char('m') if self.field != Field::Title => self.open_engines(),
            _ => match self.field {
                Field::Title => self.type_key(key.code),
                Field::Subject => self.subject_key(key.code),
                Field::Listen => self.listen_key(key.code),
            },
        }
        None
    }

    /// The field `tab` (forward) or `shift+tab` (back) moves to, round
    /// the fields there are: the Subject row only if subjects are offered.
    fn next_field(&self, step: Step) -> Field {
        let fields: &[Field] = if self.offers_subjects() {
            &[Field::Title, Field::Subject, Field::Listen]
        } else {
            &[Field::Title, Field::Listen]
        };
        let at = fields.iter().position(|&f| f == self.field).unwrap_or(0);
        let to = match step {
            Step::Forward => (at + 1) % fields.len(),
            Step::Back => (at + fields.len() - 1) % fields.len(),
        };
        fields[to]
    }

    /// Whether Setup has a Subject row: the app gave it subjects to offer,
    /// even an empty list (none is always offered).
    const fn offers_subjects(&self) -> bool {
        self.subject_row
    }

    /// Opens the engines screen, on the chosen decider, if there is one.
    fn open_engines(&mut self) {
        if let Some(engines) = &mut self.engines {
            engines.open();
        }
    }

    /// Picks the subject before or after the one `←→` is on, none last,
    /// wrapping round; or adds or drops a pack.
    fn subject_key(&mut self, code: KeyCode) {
        let step = match code {
            KeyCode::Left | KeyCode::Char('h') => Step::Back,
            KeyCode::Right | KeyCode::Char('l') => Step::Forward,
            KeyCode::Char('+') => return self.add_subject(),
            KeyCode::Char('-') => return self.drop_subject(),
            _ => return,
        };
        // The packs in order, then none, as the row lists them.
        let count = self.subjects.len() + 1;
        let at = self.subject.unwrap_or(self.subjects.len());
        let to = match step {
            Step::Back => (at + count - 1) % count,
            Step::Forward => (at + 1) % count,
        };
        self.subject = (to < self.subjects.len()).then_some(to);
        // While one pack or none is chosen, `←→` picks; with several it
        // only moves, so a choice made with `+` stays put.
        if self.chosen.len() <= 1 {
            self.chosen = self.subject.into_iter().collect();
            self.follow_subject();
        }
    }

    /// The pack `+` would choose: the one `←→` is on if it can be, else
    /// the next after it, round the packs, that can. `None` while one pack
    /// or none is installed, or none can be.
    fn to_add(&self) -> Option<usize> {
        let count = self.subjects.len();
        if count < 2 {
            return None;
        }
        // From the pack `←→` is on, or the first from none.
        let from = self.subject.unwrap_or(0);
        (0..count)
            .map(|step| (from + step) % count)
            .find(|&at| self.choosable(at))
    }

    /// Whether `-` drops a pack: `←→` is on a chosen one, and another is
    /// chosen with it. With one chosen, `←→` picks another or none.
    fn can_drop(&self) -> bool {
        self.chosen.len() > 1 && self.subject.is_some_and(|at| self.chosen.contains(&at))
    }

    /// `+`: chooses [`Setup::to_add`]'s pack and moves `←→` to it.
    fn add_subject(&mut self) {
        let Some(at) = self.to_add() else {
            return;
        };
        self.chosen.push(at);
        self.subject = Some(at);
        self.follow_subject();
    }

    /// `-`: drops the chosen pack `←→` is on. If one is left, `←→` moves
    /// to it, so it picks again from the chosen pack.
    fn drop_subject(&mut self) {
        if !self.can_drop() {
            return;
        }
        self.chosen.retain(|&at| Some(at) != self.subject);
        if let [only] = self.chosen[..] {
            self.subject = Some(only);
        }
        self.follow_subject();
    }

    /// Adds pasted `text` to the title, as a single line: breaks and tabs
    /// become spaces, other control characters are dropped, and what passes
    /// the length limit is cut off. Dropped unless the title has the cursor.
    pub fn paste(&mut self, text: &str) {
        if self.field != Field::Title {
            return;
        }
        for c in text.chars() {
            let c = if c.is_whitespace() { ' ' } else { c };
            if is_drawn(c) {
                self.push_title(c);
            }
        }
    }

    /// Types `code` into the title.
    fn type_key(&mut self, code: KeyCode) {
        match code {
            KeyCode::Backspace => {
                self.title_typed = true;
                // A whole grapheme: an accent or a joined emoji goes with
                // its base.
                let last = graphemes(&self.title).next_back().map(|(g, _)| g.len());
                if let Some(last) = last {
                    self.title.truncate(self.title.len() - last);
                }
            }
            KeyCode::Char(c) if is_drawn(c) => self.push_title(c),
            _ => {}
        }
    }

    /// Adds `c` to the title, unless it's at its limit.
    fn push_title(&mut self, c: char) {
        self.title_typed = true;
        if self.title.chars().count() < MAX_TITLE_CHARS {
            self.title.push(c);
        }
    }

    /// Moves between the sources, or between the chosen source's devices.
    fn listen_key(&mut self, code: KeyCode) {
        match code {
            KeyCode::Up | KeyCode::Char('k') => self.move_listen(Step::Back),
            KeyCode::Down | KeyCode::Char('j') => self.move_listen(Step::Forward),
            KeyCode::Left | KeyCode::Char('h') => self.move_device(Step::Back),
            KeyCode::Right | KeyCode::Char('l') => self.move_device(Step::Forward),
            _ => {}
        }
    }

    /// Chooses the source above or below, without wrapping.
    fn move_listen(&mut self, step: Step) {
        let at = Listen::ALL
            .iter()
            .position(|&l| l == self.listen)
            .unwrap_or(0);
        let to = match step {
            Step::Back => at.saturating_sub(1),
            Step::Forward => (at + 1).min(Listen::ALL.len() - 1),
        };
        self.listen = Listen::ALL[to];
    }

    /// Pins the chosen source to the device before or after its current
    /// one in the list, with "default" first, wrapping round.
    fn move_device(&mut self, step: Step) {
        let Some(source) = self.listen.source() else {
            return;
        };
        let choices = self.choices(source);
        let at = choices
            .iter()
            .position(|choice| *choice == *self.input(source))
            .unwrap_or(0);
        let last = choices.len() - 1;
        let to = match step {
            Step::Back if at == 0 => last,
            Step::Back => at - 1,
            Step::Forward if at == last => 0,
            Step::Forward => at + 1,
        };
        *self.input_mut(source) = choices[to].clone();
        // What the old device sounded like isn't the new one's.
        self.meters[meter_index(source)] = Meter::default();
    }

    /// What `←→` chooses between for `source`: the default, then each
    /// device, then the device it's pinned to if the list no longer has it
    /// (so it can be chosen away from).
    fn choices(&self, source: Source) -> Vec<Input> {
        let mut choices = vec![Input::Default];
        choices.extend(
            self.devices
                .of(source)
                .iter()
                .map(|device| Input::Device(device.name.clone())),
        );
        if !choices.contains(self.input(source)) {
            choices.push(self.input(source).clone());
        }
        choices
    }

    /// Where `source` is recorded from.
    const fn input(&self, source: Source) -> &Input {
        match source {
            Source::System => &self.system,
            Source::Microphone => &self.microphone,
        }
    }

    /// Where `source` is recorded from, to change it.
    const fn input_mut(&mut self, source: Source) -> &mut Input {
        match source {
            Source::System => &mut self.system,
            Source::Microphone => &mut self.microphone,
        }
    }

    /// The device `source` records from now, as the user knows it: the
    /// description of the default or pinned device, or its name if the list
    /// doesn't have it, or nothing if there's no such device.
    fn description(&self, source: Source) -> Option<String> {
        let name = match self.input(source) {
            Input::Default => self.devices.default_of(source)?,
            Input::Device(name) => name,
        };
        let known = self
            .devices
            .of(source)
            .iter()
            .find(|device| device.name == *name);
        Some(known.map_or_else(|| drawn(name), |device| drawn(&device.description)))
    }

    /// `Speakers · default`, or the pinned device's name.
    fn device_label(&self, source: Source) -> String {
        let name = self.description(source).unwrap_or_else(|| match source {
            Source::System => "no output".to_owned(),
            Source::Microphone => "no microphone".to_owned(),
        });
        match self.input(source) {
            Input::Default if self.description(source).is_some() => format!("{name} · default"),
            Input::Default | Input::Device(_) => name,
        }
    }

    /// The plain words about what the chosen source records, one line of
    /// text per source.
    fn plain_words(&self) -> Vec<String> {
        let words = |source| match source {
            Source::System => format!(
                "Records everything playing on {}, notifications included.",
                self.description(source)
                    .unwrap_or_else(|| "the output".to_owned())
            ),
            Source::Microphone => format!(
                "Records the room through {}.",
                self.description(source)
                    .unwrap_or_else(|| "the microphone".to_owned())
            ),
        };
        match self.listen {
            Listen::System => vec![words(Source::System)],
            Listen::Microphone => vec![words(Source::Microphone)],
            Listen::Both => vec![words(Source::System), words(Source::Microphone)],
        }
    }

    /// Draws the screen over the whole frame.
    pub fn draw(&mut self, frame: &mut Frame<'_>) {
        let area = frame.area();
        let buf = frame.buffer_mut();
        if area.width < MIN_WIDTH || area.height < MIN_HEIGHT {
            too_small(area, &self.theme, buf);
            return;
        }
        if let Some(engines) = &self.engines
            && engines.is_open()
        {
            engines.draw(area, &self.theme, buf);
            return;
        }
        let inside = Rect::new(area.x + 1, area.y + 1, area.width - 2, area.height - 2);
        buf.set_style(inside, self.theme.panel);
        for y in inside.y..inside.bottom() {
            buf.set_string(area.x, y, "│", self.theme.border);
            buf.set_string(area.right() - 1, y, "│", self.theme.border);
        }
        self.draw_top(area, buf);
        self.draw_fields(inside, buf);
        self.draw_bottom(area, buf);
    }

    fn draw_top(&self, area: Rect, buf: &mut Buffer) {
        let right = if self.remembered {
            vec![Span::styled("last settings", self.theme.text_secondary)]
        } else {
            Vec::new()
        };
        frame_row(
            Rect::new(area.x, area.y, area.width, 1),
            ('╭', '╮'),
            vec![Span::styled("≈ nota · new recording", self.theme.accent)],
            right,
            Keep::Right,
            self.theme.border,
            buf,
        );
    }

    /// The footer's keys for the field the cursor is on, with `+ add` and
    /// `- drop` while they work if `packs` says so.
    fn footer_keys(&self, packs: bool) -> Vec<Span<'static>> {
        let key = |key: &'static str, what: &'static str| {
            [
                Span::styled(key, self.theme.text),
                Span::styled(what, self.theme.text_hint),
            ]
        };
        let mut left = Vec::new();
        left.extend(key("⏎", " start"));
        left.extend(key("  tab", " next"));
        match self.field {
            Field::Title => {}
            Field::Subject => {
                left.extend(key("  ←→", " subject"));
                if packs && self.to_add().is_some() {
                    left.extend(key("  +", " add"));
                }
                if packs && self.can_drop() {
                    left.extend(key("  -", " drop"));
                }
            }
            Field::Listen => {
                left.extend(key("  ↑↓", " source"));
                if self.listen.source().is_some() {
                    left.extend(key("  ←→", " device"));
                }
            }
        }
        if self.field != Field::Title && self.engines.is_some() {
            left.extend(key("  m", " engines"));
        }
        left.extend(key("  esc", " back"));
        left
    }

    fn draw_bottom(&self, area: Rect, buf: &mut Buffer) {
        let room = usize::from(area.width).saturating_sub(crate::render::FRAME_ROW_FIXED + 1);
        // `+ add` and `- drop` give way on a narrow frame, rather than push
        // `esc back` off the end: `+` and `-` still work.
        let mut left = self.footer_keys(true);
        if crate::render::spans_width(&left) > room {
            left = self.footer_keys(false);
        }
        // The hint about Home's key is dropped rather than cut short.
        let hint = "R skips this";
        let right = if crate::render::spans_width(&left) + display_width(hint) < room {
            vec![Span::styled(hint, self.theme.text_hint)]
        } else {
            Vec::new()
        };
        frame_row(
            Rect::new(area.x, area.bottom() - 1, area.width, 1),
            ('╰', '╯'),
            left,
            right,
            Keep::Left,
            self.theme.border,
            buf,
        );
    }

    /// Every field, top to bottom, from the frame's inside. When they'd
    /// run past the frame, the gap under the title goes first.
    fn draw_fields(&self, inside: Rect, buf: &mut Buffer) {
        let width = usize::from(inside.width);
        let mut lines = vec![self.title_line(width)];
        let rest = self.lines_under_title(width);
        // One row above the title is left blank, as on every screen.
        if lines.len() + 1 + rest.len() < usize::from(inside.height) {
            lines.push(Line::default());
        }
        lines.extend(rest);
        let rows = (inside.y + 1..inside.bottom()).zip(lines);
        for (y, line) in rows {
            buf.set_line(inside.x, y, &line, inside.width);
        }
    }

    /// The rows under the title's: the subject, the sources and their
    /// words, the engines, and the space line.
    fn lines_under_title(&self, width: usize) -> Vec<Line<'static>> {
        let mut lines = Vec::new();
        if self.offers_subjects() {
            lines.push(self.subject_line(width));
            lines.push(Line::default());
        }
        lines.push(self.listen_heading());
        for listen in Listen::ALL {
            lines.push(self.listen_row(listen, width));
        }
        lines.push(Line::default());
        let room = width.saturating_sub(usize::from(CONTENT_COL) + 2);
        for words in self.plain_words() {
            for text in capped(wrap(&words, room), room) {
                lines.push(Self::indented(text, self.theme.text_secondary));
            }
        }
        lines.push(Line::default());
        lines.push(self.engines_line(width));
        lines.push(self.leaves_line());
        if let Some(line) = self.space_line() {
            lines.push(Line::default());
            lines.push(line);
        }
        lines
    }

    /// `✓ everything stays on this machine`, or `☁ the transcript is sent
    /// to Claude` when the chosen decider sends it elsewhere.
    fn leaves_line(&self) -> Line<'static> {
        let sends_to = self
            .engines
            .as_ref()
            .and_then(|e| e.engines.decider())
            .and_then(|d| d.sends_to.clone());
        let (mark, words) = match sends_to {
            Some(to) => (
                Span::styled("☁ ", self.theme.gold),
                Span::styled(
                    format!("the transcript and its terms go to {to}"),
                    self.theme.gold,
                ),
            ),
            None => (
                Span::styled("✓ ", self.theme.green),
                Span::styled(
                    "everything stays on this machine",
                    self.theme.text_secondary,
                ),
            ),
        };
        Line::from(vec![
            Span::raw(" ".repeat(usize::from(CONTENT_COL))),
            mark,
            words,
        ])
    }

    /// `  Subject    ● pharmacy v1   ○ none`, cut to `width` columns. Every
    /// chosen pack has `●`, and none has it when no pack is chosen. With
    /// several chosen, the one `←→` is on is underlined while the row has
    /// the cursor, so `-` says which it drops.
    fn subject_line(&self, width: usize) -> Line<'static> {
        let on = self.subject.unwrap_or(self.subjects.len());
        let chosen = &self.chosen;
        let several = chosen.len() > 1;
        let labels = self.subjects.iter().map(|s| s.label.as_str());
        let options: Vec<Span<'static>> = labels
            .chain(["none"])
            .enumerate()
            .map(|(at, label)| {
                let picked = chosen.contains(&at) || (at == on && chosen.is_empty());
                let (radio, mut style) = if picked {
                    ("●", self.theme.text_bright)
                } else {
                    ("○", self.theme.text)
                };
                if several && at == on && self.field == Field::Subject {
                    style = style.add_modifier(ratatui::style::Modifier::UNDERLINED);
                }
                Span::styled(format!("{radio} {label}"), style)
            })
            .collect();
        let room = width.saturating_sub(usize::from(CONTENT_COL) + 2);
        let mut spans = vec![
            self.marker(Field::Subject),
            Span::styled("Subject", self.theme.text_secondary),
            Span::raw("    "),
        ];
        spans.extend(self.shown_options(options, on, room));
        Line::from(spans)
    }

    /// The Subject row's `options` that fit in `room` columns, keeping the
    /// one at `on` whole. Chosen packs scrolled off the left are counted
    /// first (`+2 ‹`), so a choice is never out of sight unsaid.
    fn shown_options(
        &self,
        options: Vec<Span<'static>>,
        on: usize,
        room: usize,
    ) -> Vec<Span<'static>> {
        let hidden = |first: usize| self.chosen.iter().filter(|&&at| at < first).count();
        let mut first = first_shown(&options, on, room);
        let mut count = None;
        if hidden(first) > 0 {
            // The count takes room too, which may hide one more.
            let width = |n: usize| display_width(&format!("+{n} ‹ "));
            first = first_shown(&options, on, room.saturating_sub(width(hidden(first) + 1)));
            count = Some(Span::styled(
                format!("+{} ‹ ", hidden(first)),
                self.theme.text_bright,
            ));
        }
        let mut shown: Vec<Span<'static>> = count.into_iter().collect();
        for (at, option) in options.into_iter().enumerate().skip(first) {
            if at > first {
                shown.push(Span::raw(OPTION_GAP));
            }
            shown.push(option);
        }
        truncate(shown, room)
    }

    /// `text` at the content column, in `style`.
    fn indented(text: String, style: ratatui::style::Style) -> Line<'static> {
        Line::from(vec![
            Span::raw(" ".repeat(usize::from(CONTENT_COL))),
            Span::styled(text, style),
        ])
    }

    /// The marker column: `▸` on the field the cursor is on.
    fn marker(&self, field: Field) -> Span<'static> {
        if self.field == field {
            Span::styled(" ▸ ", self.theme.accent)
        } else {
            Span::raw("   ")
        }
    }

    /// `  Title      9 Oct, 14:05`, with a cursor while it takes typing.
    fn title_line(&self, width: usize) -> Line<'static> {
        let cursor = if self.field == Field::Title {
            "▏"
        } else {
            ""
        };
        let room = width.saturating_sub(usize::from(CONTENT_COL) + 2);
        // While it takes typing, the end of the title is what shows, with
        // the cursor: the new letters are never cut off.
        let shown = if self.field == Field::Title {
            vec![Span::raw(tail_of(&format!("{}{cursor}", self.title), room))]
        } else {
            truncate(vec![Span::raw(self.title.clone())], room)
        };
        let mut spans = vec![
            self.marker(Field::Title),
            Span::styled("Title", self.theme.text_secondary),
            Span::raw("      "),
        ];
        spans.extend(
            shown
                .into_iter()
                .map(|s| Span::styled(s.content.into_owned(), self.theme.text_bright)),
        );
        Line::from(spans)
    }

    /// `▸ Listen to  pick the one that moves`.
    fn listen_heading(&self) -> Line<'static> {
        Line::from(vec![
            self.marker(Field::Listen),
            Span::styled("Listen to", self.theme.text_secondary),
            Span::raw("  "),
            Span::styled("pick the one that moves", self.theme.text_hint),
        ])
    }

    /// `● System audio  Speakers · default  ▅▂▁▄▇▆▂▁`, `width` columns
    /// wide.
    fn listen_row(&self, listen: Listen, width: usize) -> Line<'static> {
        let chosen = self.listen == listen;
        let (name, source) = match listen {
            Listen::System => ("System audio", Some(Source::System)),
            Listen::Microphone => ("Microphone", Some(Source::Microphone)),
            Listen::Both => ("Both", None),
        };
        let radio = if chosen { "●" } else { "○" };
        let name_style = if chosen {
            self.theme.text_bright
        } else {
            self.theme.text
        };
        let mut spans = vec![
            Span::raw(" ".repeat(usize::from(CONTENT_COL))),
            Span::styled(
                format!("{radio} {name:<pad$}", pad = NAME_WIDTH - 2),
                name_style,
            ),
        ];
        if let Some(source) = source {
            spans.extend(self.device_and_meter(source, width));
        }
        Line::from(spans)
    }

    /// The device `source` records from and its meter. The device is cut to
    /// leave the meter its room.
    fn device_and_meter(&self, source: Source, width: usize) -> Vec<Span<'static>> {
        let room = width.saturating_sub(usize::from(CONTENT_COL) + NAME_WIDTH + 2 + METER_ROOM);
        let label = truncate(vec![Span::raw(self.device_label(source))], room);
        let label_width: usize = label.iter().map(|s| display_width(&s.content)).sum();
        // Both rows' labels are padded alike, so the meters line up.
        let column = [Source::System, Source::Microphone]
            .map(|s| display_width(&self.device_label(s)))
            .into_iter()
            .max()
            .unwrap_or(0)
            .min(room);
        let mut spans = vec![Span::raw("  ")];
        spans.extend(
            label
                .into_iter()
                .map(|s| Span::styled(s.content.into_owned(), self.theme.text_secondary)),
        );
        spans.push(Span::raw(
            " ".repeat(column.saturating_sub(label_width) + 2),
        ));
        spans.push(self.meter(source));
        spans
    }

    /// The bars of `source`'s recent levels, or why there are none.
    fn meter(&self, source: Source) -> Span<'static> {
        let meter = &self.meters[meter_index(source)];
        if meter.failed {
            return Span::styled("⚠ no signal", self.theme.gold);
        }
        let bars: String = meter
            .bars
            .iter()
            .map(|level| level.map_or('▁', bar))
            .collect();
        let style = if self.listen.records(source) {
            self.theme.accent
        } else {
            self.theme.text_hint
        };
        Span::styled(bars, style)
    }

    /// `  Engines    parakeet → qwen 4b`, with `☁` after a decider that
    /// sends the transcript elsewhere, and `no live text` in place of a
    /// transcriber that isn't set up; without engines, the line Setup was
    /// made with (`parakeet, live and after the stop`).
    fn engines_line(&self, width: usize) -> Line<'static> {
        let room = width.saturating_sub(usize::from(CONTENT_COL) + 2);
        let pipeline = self.engines.as_ref().map(|screen| {
            let engines = &screen.engines;
            let transcriber = match engines.transcriber.status {
                EngineStatus::NotSetUp => "no live text",
                _ => engines.transcriber.name.as_str(),
            };
            match engines.decider() {
                Some(d) => (format!("{transcriber} → {}", d.name), d.sends_to.is_some()),
                None => (transcriber.to_owned(), false),
            }
        });
        let (text, cloud) = pipeline.unwrap_or_else(|| (self.engines_text.clone(), false));
        // A long name is cut before the ☁, never the ☁ itself.
        let mark = if cloud { " ☁" } else { "" };
        let mut shown = truncate(
            vec![Span::raw(text)],
            room.saturating_sub(display_width(mark)),
        );
        shown.push(Span::raw(mark));
        let mut spans = vec![
            Span::raw("   "),
            Span::styled("Engines", self.theme.text_secondary),
            Span::raw("    "),
        ];
        spans.extend(
            shown
                .into_iter()
                .map(|s| Span::styled(s.content.into_owned(), self.theme.text)),
        );
        Line::from(spans)
    }

    /// `⚠ space for about 2h 10m of recording`, when the disk has less than
    /// four hours of room: gold, and the accent colour under an hour.
    fn space_line(&self) -> Option<Line<'static>> {
        let left = self.space.filter(|left| *left < SPACE_SHOWN_BELOW)?;
        let style = if left < SPACE_URGENT_BELOW {
            self.theme.accent
        } else {
            self.theme.gold
        };
        Some(Self::indented(
            format!("⚠ space for about {} of recording", duration(left)),
            style,
        ))
    }
}

/// Which way `←→` or `↑↓` moves.
#[derive(Debug, Clone, Copy)]
enum Step {
    /// To the one before.
    Back,
    /// To the one after.
    Forward,
}

/// The end of `text` that fits in `room` columns, with `…` before it if the
/// start was cut. Cuts fall between grapheme clusters.
fn tail_of(text: &str, room: usize) -> String {
    if display_width(text) <= room {
        return text.to_owned();
    }
    // One column for the `…`.
    let mut left = room.saturating_sub(1);
    let mut start = text.len();
    for (grapheme, width) in graphemes(text).rev() {
        if width > left {
            break;
        }
        left -= width;
        start -= grapheme.len();
    }
    format!("…{}", &text[start..])
}

/// The first two of `lines`, the second cut short with `…` if there were
/// more, so one source's words never take more than two rows.
fn capped(mut lines: Vec<String>, room: usize) -> Vec<String> {
    if lines.len() > MAX_WORD_ROWS {
        lines.truncate(MAX_WORD_ROWS);
        if let Some(last) = lines.last_mut() {
            let cut = truncate(vec![Span::raw(format!("{last} …"))], room);
            *last = cut
                .into_iter()
                .map(|span| span.content.into_owned())
                .collect();
        }
    }
    lines
}

/// Where `source`'s meter is.
const fn meter_index(source: Source) -> usize {
    match source {
        Source::System => 0,
        Source::Microphone => 1,
    }
}

/// `text` without the characters that would reorder or break a row.
fn drawn(text: &str) -> String {
    text.chars().filter(|&c| is_drawn(c)).collect()
}

mod engines;

/// The space between two of a row's options.
const OPTION_GAP: &str = "   ";

/// The first of `options` a row `room` wide shows: the first of all if
/// the one `←→` is on (at `chosen`) fits after it, else the earliest that
/// leaves that one whole, so it's never cut off the row.
fn first_shown(options: &[Span<'_>], chosen: usize, room: usize) -> usize {
    let gap = OPTION_GAP.chars().count();
    let mut used = options.get(chosen).map_or(0, Span::width);
    let mut first = chosen.min(options.len().saturating_sub(1));
    while let Some(before) = first.checked_sub(1).and_then(|at| options.get(at)) {
        let wider = used + gap + before.width();
        if wider > room {
            break;
        }
        used = wider;
        first -= 1;
    }
    first
}

#[cfg(test)]
mod tests;
