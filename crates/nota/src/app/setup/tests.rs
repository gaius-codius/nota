use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Sender, channel};
use std::time::Duration;

use nota_core::recorder::Level;
use nota_core::{FakeClock, SessionTime};
use nota_recorder::capture::{CaptureError, CaptureSender, Device};
use nota_recorder::disk::BALLAST_LEN;
use nota_recorder::fs::fake::FakeFs;
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use super::*;
use crate::app::tests::TestDir;

/// How long a test waits for the preview's thread.
const WAIT: Duration = Duration::from_secs(10);

/// A backend that opens no real stream: each source it's asked to start
/// is sent on a channel, so a test sees what the preview listens to. It
/// has the same devices as [`screen`], so the preview's first report
/// doesn't change the list a test pressed keys against.
struct Opened(Sender<Capture>);

/// A backend for the tests of recovery: its streams fail to open while
/// `broken` is set, and its devices change when `plugged` is.
struct Flaky {
    opened: Sender<Capture>,
    broken: Arc<AtomicBool>,
    plugged: Arc<AtomicBool>,
}

impl CaptureBackend for Flaky {
    type Stream = ();

    fn start(
        &self,
        source: &Capture,
        _rate: nota_core::SampleRate,
        _events: CaptureSender,
    ) -> Result<(), CaptureError> {
        let _ = self.opened.send(source.clone());
        if self.broken.load(Ordering::SeqCst) {
            return Err(CaptureError::DeviceNotAvailable(source.clone()));
        }
        Ok(())
    }

    fn devices(&self) -> Result<Devices, CaptureError> {
        let mut inputs = Vec::new();
        if self.plugged.load(Ordering::SeqCst) {
            inputs.push(Device {
                name: "usb.seiren".to_owned(),
                description: "Seiren Mini".to_owned(),
            });
        }
        Ok(Devices {
            inputs,
            ..Devices::default()
        })
    }
}

impl CaptureBackend for Opened {
    type Stream = ();

    fn start(
        &self,
        source: &Capture,
        _rate: nota_core::SampleRate,
        _events: CaptureSender,
    ) -> Result<(), CaptureError> {
        let _ = self.0.send(source.clone());
        Ok(())
    }

    fn devices(&self) -> Result<Devices, CaptureError> {
        let device = |name: &str, description: &str| Device {
            name: name.to_owned(),
            description: description.to_owned(),
        };
        Ok(Devices {
            outputs: vec![
                device("alsa.speakers", "Speakers"),
                device("bluez.headphones", "Headphones"),
            ],
            inputs: vec![device("usb.seiren", "Seiren Mini")],
            default_output: Some("alsa.speakers".to_owned()),
            default_input: Some("usb.seiren".to_owned()),
        })
    }
}

fn clock() -> Arc<dyn Clock> {
    Arc::new(FakeClock::new(SessionTime::ZERO))
}

/// A screen with two outputs and two inputs, the first of each the default.
fn screen() -> nota_tui::Setup {
    let device = |name: &str, description: &str| nota_tui::Device {
        name: name.to_owned(),
        description: description.to_owned(),
    };
    let mut setup = nota_tui::Setup::new("9 Oct, 14:05", "parakeet", Theme::default());
    setup.set_devices(nota_tui::Devices {
        outputs: vec![
            device("alsa.speakers", "Speakers"),
            device("bluez.headphones", "Headphones"),
        ],
        inputs: vec![device("usb.seiren", "Seiren Mini")],
        default_output: Some("alsa.speakers".to_owned()),
        default_input: Some("usb.seiren".to_owned()),
    });
    setup
}

/// The screen's rows as text.
fn rows(setup: &mut nota_tui::Setup) -> Vec<String> {
    let mut terminal = Terminal::new(TestBackend::new(72, 20)).unwrap();
    terminal.draw(|frame| setup.draw(frame)).unwrap();
    let buf = terminal.backend().buffer();
    (0..buf.area.height)
        .map(|y| (0..buf.area.width).map(|x| buf[(x, y)].symbol()).collect())
        .collect()
}

/// The row of the screen that starts with `name` after its marker.
fn row_of(rows: &[String], name: &str) -> String {
    rows.iter()
        .find(|row| row.contains(name))
        .unwrap_or_else(|| panic!("no row names {name}: {rows:?}"))
        .clone()
}

fn meters(data: &Path) -> (Meters, Receiver<Capture>) {
    let (opened, sources) = channel();
    let (preview, heard) = Preview::start(Opened(opened), RATE, clock()).unwrap();
    (
        Meters::new(preview, heard, data.to_path_buf(), clock()),
        sources,
    )
}

/// A level the preview heard moves the meter of its own source, and not
/// the other's.
#[test]
fn a_level_moves_its_sources_meter() {
    let mut setup = screen();
    for _ in 0..8 {
        apply(
            &mut setup,
            PreviewEvent::Level {
                track: SYSTEM,
                level: Level::FULL_SCALE,
            },
        );
    }
    let rows = rows(&mut setup);
    assert!(row_of(&rows, "System audio").contains("████████"));
    assert!(row_of(&rows, "Microphone").contains("▁▁▁▁▁▁▁▁"));
    for _ in 0..8 {
        apply(
            &mut setup,
            PreviewEvent::Level {
                track: MIC,
                level: Level::FULL_SCALE,
            },
        );
    }
    assert!(row_of(&rows_of(&mut setup), "Microphone").contains("████████"));
}

fn rows_of(setup: &mut nota_tui::Setup) -> Vec<String> {
    rows(setup)
}

/// A stream that fails says so on its own row.
#[test]
fn a_failed_stream_says_there_is_no_signal() {
    let mut setup = screen();
    apply(
        &mut setup,
        PreviewEvent::Failed {
            track: MIC,
            error: CaptureError::DeviceNotAvailable(Capture::Microphone),
        },
    );
    let rows = rows(&mut setup);
    assert!(row_of(&rows, "Microphone").contains("⚠ no signal"));
    assert!(!row_of(&rows, "System audio").contains("⚠"));
}

/// The devices the preview reports are what the screen names and lists.
#[test]
fn the_devices_reported_are_named_on_the_screen() {
    let mut setup = nota_tui::Setup::new("T", "parakeet", Theme::default());
    let device = |name: &str, description: &str| Device {
        name: name.to_owned(),
        description: description.to_owned(),
    };
    apply(
        &mut setup,
        PreviewEvent::Devices(Devices {
            outputs: vec![device("alsa.speakers", "Speakers")],
            inputs: vec![device("usb.seiren", "Seiren Mini")],
            default_output: Some("alsa.speakers".to_owned()),
            default_input: Some("usb.seiren".to_owned()),
        }),
    );
    let rows = rows(&mut setup);
    assert!(row_of(&rows, "System audio").contains("Speakers · default"));
    assert!(row_of(&rows, "Microphone").contains("Seiren Mini · default"));
}

/// The preview listens to both sources on the defaults at first, and to
/// the new device once `→` pins one: every meter moves whichever source
/// is chosen, and a new choice reopens its stream.
#[test]
fn the_preview_follows_the_choice() {
    let tmp = TestDir::new("preview-follows");
    let (mut meters, opened) = meters(&tmp.0);
    let mut setup = screen();
    meters.refresh(&mut setup);
    let first = [
        opened.recv_timeout(WAIT).unwrap(),
        opened.recv_timeout(WAIT).unwrap(),
    ];
    assert_eq!(first, [Capture::SystemAudio, Capture::Microphone]);
    // Nothing changed: the preview is left alone.
    meters.refresh(&mut setup);
    setup.handle_key(KeyEvent::new(KeyCode::Right, KeyModifiers::NONE));
    meters.refresh(&mut setup);
    let then = [
        opened.recv_timeout(WAIT).unwrap(),
        opened.recv_timeout(WAIT).unwrap(),
    ];
    assert_eq!(
        then,
        [
            Capture::Device("alsa.speakers".to_owned()),
            Capture::Microphone
        ]
    );
}

/// Every file under `dir`, with its size, so a test can see that nothing
/// was written.
fn files(dir: &Path) -> Vec<(PathBuf, u64)> {
    let mut found = Vec::new();
    let mut pending = vec![dir.to_path_buf()];
    while let Some(next) = pending.pop() {
        for entry in std::fs::read_dir(&next).unwrap() {
            let entry = entry.unwrap();
            let meta = entry.metadata().unwrap();
            if meta.is_dir() {
                pending.push(entry.path());
            }
            found.push((entry.path(), meta.len()));
        }
    }
    found.sort();
    found
}

/// A preview creates no session and no journal: the data directory holds
/// the same files after it ran as before, with `sessions/` empty.
#[test]
fn a_preview_creates_no_session_and_no_journal() {
    let tmp = TestDir::new("preview-writes-nothing");
    let library = Library::open(&tmp.0).unwrap();
    let before = files(&tmp.0);
    let (mut meters, opened) = meters(&tmp.0);
    let mut setup = screen();
    meters.refresh(&mut setup);
    // Both streams were opened, so the preview ran.
    opened.recv_timeout(WAIT).unwrap();
    opened.recv_timeout(WAIT).unwrap();
    // The preview's streams close before anything else opens them.
    drop(meters);
    assert_eq!(files(&tmp.0), before);
    assert!(library.listing(RATE).unwrap().is_empty());
    assert!(
        std::fs::read_dir(tmp.0.join("sessions"))
            .unwrap()
            .next()
            .is_none()
    );
}

/// What `R` records with: nothing kept and no earlier recording is both
/// sources on the defaults; Setup's kept choice wins over the tracks of
/// the last recording, which still give its title.
#[test]
fn r_records_with_what_setup_kept_or_else_the_last_recording() {
    let tmp = TestDir::new("r-settings");
    let library = Library::open(&tmp.0).unwrap();
    assert_eq!(
        last_setup_for(&library, &tmp.0, None),
        Setup {
            title: "Recording".to_owned(),
            mic: Some(Input::Default),
            system: Some(Input::Default),
        }
    );
    let library = crate::app::tests::library_of_three(&tmp.0);
    // No file yet: the last recording's tracks, as before Setup existed.
    assert_eq!(
        last_setup_for(&library, &tmp.0, None),
        Setup {
            title: "Finishing".to_owned(),
            mic: Some(Input::Default),
            system: Some(Input::Default),
        }
    );
    let kept = Remembered {
        listen: nota_tui::Listen::Microphone,
        system: Input::Default,
        microphone: Input::Device("mic".to_owned()),
        ..Remembered::both()
    };
    remembered::write(&StdFs, &tmp.0, &kept).unwrap();
    // The kept choice: only the microphone, pinned to a device named `mic`,
    // which the tracks' display names couldn't tell from the default.
    assert_eq!(
        last_setup_for(&library, &tmp.0, None),
        Setup {
            title: "Finishing".to_owned(),
            mic: Some(Input::Device("mic".to_owned())),
            system: None,
        }
    );
}

/// `⏎` keeps the choice for `R` and records it; a choice that can't be
/// kept still records, with a note.
#[test]
fn starting_keeps_the_choice_and_says_when_it_could_not() {
    let tmp = TestDir::new("start-keeps");
    let mut setup = screen();
    setup.handle_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
    let choice = setup.chosen();
    let Done::Start(started, _, note, _) = start(&choice, &tmp.0, &[], None, None) else {
        panic!("Setup didn't start");
    };
    assert_eq!(note, None);
    assert_eq!(
        started,
        Setup {
            title: "9 Oct, 14:05".to_owned(),
            mic: Some(Input::Default),
            system: None,
        }
    );
    assert_eq!(
        remembered::read(&StdFs, &tmp.0).unwrap().unwrap().listen,
        nota_tui::Listen::Microphone
    );
    // A data directory that isn't there can't keep anything.
    let Done::Start(started, _, note, _) = start(&choice, &tmp.0.join("gone"), &[], None, None)
    else {
        panic!("Setup didn't start");
    };
    assert_eq!(started.mic, Some(Input::Default));
    assert!(note.unwrap().starts_with("the choices couldn't be kept"));
}

/// A source whose stream failed to open is listened to again once the
/// devices change, as when the microphone it needed is plugged in.
#[test]
fn a_failed_source_is_listened_to_again_when_the_devices_change() {
    let tmp = TestDir::new("preview-retries");
    let (opened, sources) = channel();
    let broken = Arc::new(AtomicBool::new(true));
    let plugged = Arc::new(AtomicBool::new(false));
    let backend = Flaky {
        opened,
        broken: Arc::clone(&broken),
        plugged: Arc::clone(&plugged),
    };
    let fake = Arc::new(FakeClock::new(SessionTime::ZERO));
    let clock: Arc<dyn Clock> = Arc::<FakeClock>::clone(&fake);
    let (preview, heard) = Preview::start(backend, RATE, Arc::clone(&clock)).unwrap();
    let mut meters = Meters::new(preview, heard, tmp.0.clone(), clock);
    let mut setup = screen();
    meters.refresh(&mut setup);
    // Both streams were tried and both failed.
    for _ in 0..2 {
        sources.recv_timeout(WAIT).unwrap();
    }
    // The failures and the first list of devices, in whichever order.
    while meters.failed != [true, true] || !meters.devices_known {
        let event = meters.heard.recv_timeout(WAIT).unwrap();
        meters.take(&mut setup, event);
    }
    assert!(!meters.retry, "the first list isn't a change");
    // The microphone is plugged in, and the preview's next look at the
    // devices sees it.
    broken.store(false, Ordering::SeqCst);
    plugged.store(true, Ordering::SeqCst);
    fake.advance(Duration::from_secs(10));
    loop {
        let event = meters.heard.recv_timeout(WAIT).unwrap();
        let devices = matches!(event, PreviewEvent::Devices(_));
        meters.take(&mut setup, event);
        if devices && meters.retry {
            break;
        }
    }
    meters.refresh(&mut setup);
    let again = [
        sources.recv_timeout(WAIT).unwrap(),
        sources.recv_timeout(WAIT).unwrap(),
    ];
    assert_eq!(again, [Capture::SystemAudio, Capture::Microphone]);
    assert!(!meters.retry && meters.failed == [false, false]);
}

/// A source whose levels stop coming (its device was unplugged) says it has
/// no signal, rather than keeping the last bars up.
#[test]
fn a_source_that_goes_quiet_says_there_is_no_signal() {
    let tmp = TestDir::new("preview-expires");
    let (opened, _sources) = channel();
    let fake = Arc::new(FakeClock::new(SessionTime::ZERO));
    let clock: Arc<dyn Clock> = Arc::<FakeClock>::clone(&fake);
    let (preview, heard) = Preview::start(Opened(opened), RATE, Arc::clone(&clock)).unwrap();
    let mut meters = Meters::new(preview, heard, tmp.0.clone(), clock);
    let mut setup = screen();
    let level = PreviewEvent::Level {
        track: MIC,
        level: Level::FULL_SCALE,
    };
    meters.take(&mut setup, level);
    // Just under the limit, still a working meter.
    fake.advance(STALE.checked_sub(Duration::from_millis(1)).unwrap());
    meters.expire(&mut setup);
    assert!(!row_of(&rows(&mut setup), "Microphone").contains("⚠"));
    fake.advance(Duration::from_millis(1));
    meters.expire(&mut setup);
    assert!(row_of(&rows(&mut setup), "Microphone").contains("⚠ no signal"));
    // A source never heard isn't marked: it may still be opening.
    assert!(!row_of(&rows(&mut setup), "System audio").contains("⚠"));
}

/// Setup's own choice is what `R` repeats in this run, even when what it
/// kept in the data directory is older.
#[test]
fn r_repeats_the_choice_made_in_this_run_over_a_stale_file() {
    let tmp = TestDir::new("r-in-memory");
    let library = Library::open(&tmp.0).unwrap();
    let stale = Remembered {
        listen: nota_tui::Listen::Microphone,
        ..Remembered::both()
    };
    remembered::write(&StdFs, &tmp.0, &stale).unwrap();
    let chosen = Remembered::both();
    assert_eq!(
        last_setup_for(&library, &tmp.0, Some(&chosen)),
        Setup {
            title: "Recording".to_owned(),
            mic: Some(Input::Default),
            system: Some(Input::Default),
        }
    );
}

/// The space shown is all the disk has free: a recording makes its ballast
/// when it ends, so it doesn't take the room first. The fake disk holds its
/// free space still, so the figure is judged against one exact reading;
/// other tests writing to the real disk can't move it.
#[test]
fn the_space_shown_is_all_the_free_space() {
    const DATA: &str = "/data";
    // Room for the reserve and a ballast many times over, so neither figure
    // below runs down to nothing and the two stay apart.
    let free = BALLAST_LEN.saturating_mul(10);
    let fs = FakeFs::with_dirs([DATA]);
    fs.set_capacity(Some(free));
    let usage = Usage::new(2, RATE, segment_length());
    let all = usage.time_left(free);
    let less_ballast = usage.time_left(free - BALLAST_LEN);
    let shown = room(&fs, Path::new(DATA), 2);
    assert_eq!(
        shown,
        Some(all),
        "{free} bytes free give {all:?}; less the ballast, {less_ballast:?}"
    );
    // The figure the old code showed, the free space less the ballast, is
    // short of it.
    assert!(
        less_ballast < all,
        "{less_ballast:?} isn't short of {all:?}"
    );
}

/// A glossary pack named `name`, version 1.
fn pack(name: &str) -> Pack {
    crate::pack::glossary(
        "amlodipine",
        &crate::pack::GlossaryAbout {
            name: name.to_owned(),
            version: "1".to_owned(),
            language: "en".to_owned(),
            author: "a tester".to_owned(),
        },
    )
    .unwrap()
}

/// Acceptance (#163): `R` keeps the last subject's pack and decider when
/// the pack is still installed; once it isn't, the recording has none,
/// keeps the decider, and the note says which pack is gone.
#[test]
fn r_repeats_the_last_pack_and_decider_while_the_pack_is_installed() {
    let tmp = TestDir::new("r-subject");
    let pharmacy = pack("pharmacy");
    let last = Remembered {
        subject: Some(Subject::Packs(vec![ChosenPack::of(&pharmacy)])),
        decider: Decider::Claude,
        ..Remembered::both()
    };
    remembered::write(&StdFs, &tmp.0, &last).unwrap();
    let (choice, note) = last_session_choice(&tmp.0, None, &[pack("chemistry"), pharmacy]);
    assert_eq!(
        choice,
        SessionChoice {
            packs: vec![ChosenPack::of(&pack("pharmacy"))],
            decider: Decider::Claude,
            endpoint: None,
        }
    );
    assert_eq!(note, None);
    let (choice, note) = last_session_choice(&tmp.0, None, &[pack("chemistry")]);
    assert_eq!(
        choice,
        SessionChoice {
            packs: Vec::new(),
            decider: Decider::Claude,
            endpoint: None,
        }
    );
    assert_eq!(
        note.as_deref(),
        Some("the last subject's pack pharmacy 1 isn't installed, so this recording has none")
    );
}

/// With nothing kept, `R` records with no pack and the default decider.
#[test]
fn r_with_nothing_kept_uses_the_default_decider() {
    let tmp = TestDir::new("r-default");
    remembered::write_default(&StdFs, &tmp.0, Decider::Codex).unwrap();
    let (choice, note) = last_session_choice(&tmp.0, None, &[pack("pharmacy")]);
    assert_eq!(
        choice,
        SessionChoice {
            packs: Vec::new(),
            decider: Decider::Codex,
            endpoint: None,
        }
    );
    assert_eq!(note, None);
}

/// Setup opens on the remembered subject, none if none was chosen, and
/// the first pack when none is remembered or the remembered pack is gone.
#[test]
fn setup_opens_on_the_remembered_subject() {
    let packs = [pack("chemistry"), pack("pharmacy")];
    let kept = |name| Subject::Packs(vec![ChosenPack::of(&pack(name))]);
    assert_eq!(chosen_subjects(Some(&kept("pharmacy")), &packs), [1]);
    assert!(chosen_subjects(Some(&Subject::None), &packs).is_empty());
    assert_eq!(chosen_subjects(None, &packs), [0]);
    assert_eq!(chosen_subjects(Some(&kept("physics")), &packs), [0]);
    assert!(chosen_subjects(None, &[]).is_empty());
}

/// Setup opens on every remembered pack still installed, in the order
/// chosen, leaving out one that's gone.
#[test]
fn setup_opens_on_every_remembered_pack_still_installed() {
    let packs = [pack("chemistry"), pack("law"), pack("pharmacy")];
    let kept = Subject::Packs(
        ["pharmacy", "physics", "chemistry"]
            .map(|name| ChosenPack::of(&pack(name)))
            .to_vec(),
    );
    assert_eq!(chosen_subjects(Some(&kept), &packs), [2, 0]);
}

/// `⏎` keeps the chosen subject's pack and the chosen decider for `R`.
#[test]
fn starting_keeps_the_chosen_pack_and_decider() {
    let tmp = TestDir::new("start-subject");
    let packs = [pack("pharmacy")];
    let choice = Choice {
        subjects: vec![0],
        decider: Some(engines::place(Decider::Codex)),
        ..screen().chosen()
    };
    let Done::Start(_, kept, note, _) = start(&choice, &tmp.0, &packs, None, None) else {
        panic!("Setup didn't start");
    };
    assert_eq!(note, None);
    assert_eq!(
        kept.choice(),
        SessionChoice {
            packs: vec![ChosenPack::of(&packs[0])],
            decider: Decider::Codex,
            endpoint: None,
        }
    );
    assert_eq!(remembered::read(&StdFs, &tmp.0).unwrap(), Some(*kept));
}

/// Acceptance (#347): `⏎` with two packs chosen keeps both, in the order
/// chosen and each with its version, in what the session records, and
/// for `R`.
#[test]
fn starting_with_several_packs_keeps_every_one() {
    let tmp = TestDir::new("start-packs");
    let packs = [pack("chemistry"), pack("law"), pack("pharmacy")];
    let choice = Choice {
        subjects: vec![2, 0],
        ..screen().chosen()
    };
    let Done::Start(_, kept, note, _) = start(&choice, &tmp.0, &packs, None, None) else {
        panic!("Setup didn't start");
    };
    assert_eq!(note, None);
    let recorded = kept.choice().packs;
    assert_eq!(
        recorded,
        [ChosenPack::of(&packs[2]), ChosenPack::of(&packs[0])]
    );
    let named: Vec<_> = recorded
        .iter()
        .map(|p| (p.name.as_str(), p.version.as_str()))
        .collect();
    assert_eq!(named, [("pharmacy", "1"), ("chemistry", "1")]);
    let (again, note) = last_session_choice(&tmp.0, None, &packs);
    assert_eq!(again.packs, recorded);
    assert_eq!(note, None);
}

/// `R` with one of the last subject's packs gone records with the rest,
/// and the note names the one it goes without.
#[test]
fn r_goes_without_a_pack_that_is_gone_and_keeps_the_rest() {
    let tmp = TestDir::new("r-packs");
    let last = Remembered {
        subject: Some(Subject::Packs(
            ["pharmacy", "chemistry", "law"]
                .map(|name| ChosenPack::of(&pack(name)))
                .to_vec(),
        )),
        ..Remembered::both()
    };
    remembered::write(&StdFs, &tmp.0, &last).unwrap();
    let (choice, note) = last_session_choice(&tmp.0, None, &[pack("pharmacy")]);
    assert_eq!(choice.packs, [ChosenPack::of(&pack("pharmacy"))]);
    assert_eq!(
        note.as_deref(),
        Some(
            "the last subject's packs chemistry 1, law 1 aren't installed, \
             so this recording goes without them"
        )
    );
    let (choice, note) = last_session_choice(&tmp.0, None, &[pack("pharmacy"), pack("law")]);
    assert_eq!(choice.packs.len(), 2);
    assert_eq!(
        note.as_deref(),
        Some(
            "the last subject's pack chemistry 1 isn't installed, so this recording goes without it"
        )
    );
}
