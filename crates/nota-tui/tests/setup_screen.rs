//! Golden tests for the Setup screen: the UI spec's `SetupM2` mockup, and
//! `SetupM3` with its engines screen (`SetupEnginesM3`), drawn through
//! `ratatui`'s `TestBackend` and compared with insta. The device and engine
//! names are invented.
//!
//! The design is a draft. When the screen changes on purpose, update the
//! mockup and accept the new snapshot (`cargo insta review`) in the same
//! change.

#![cfg(test)]

use std::time::Duration;

use nota_core::recorder::{Input, Level};
use nota_tui::{
    Device, Devices, EngineOption, EngineStatus, Engines, Listen, Setup, Source, Subject, Theme,
};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

/// The mockup's devices: speakers as the default output, a USB microphone
/// as the default input.
fn devices() -> Devices {
    let device = |name: &str, description: &str| Device {
        name: name.to_owned(),
        description: description.to_owned(),
    };
    Devices {
        outputs: vec![
            device("alsa.speakers", "Speakers"),
            device("bluez.headphones", "Headphones"),
        ],
        inputs: vec![device("usb.seiren", "Seiren Mini")],
        default_output: Some("alsa.speakers".to_owned()),
        default_input: Some("usb.seiren".to_owned()),
    }
}

/// The mockup's moment: the system audio chosen and moving, the
/// microphone quiet, a title pre-filled with the date and time.
fn mockup_setup() -> Setup {
    let mut setup = Setup::new(
        "9 Oct, 14:05",
        "parakeet, live and after the stop",
        Theme::default(),
    )
    .remembering(Listen::System, Input::Default, Input::Default);
    setup.set_devices(devices());
    for peak in [9_000, 1_500, 100, 3_000, 22_000, 14_000, 1_500, 100] {
        setup.set_level(Source::System, Level::from_peak(peak));
    }
    for _ in 0..8 {
        setup.set_level(Source::Microphone, Level::SILENT);
    }
    setup
}

fn draw(setup: &mut Setup, width: u16, height: u16) -> Terminal<TestBackend> {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    terminal.draw(|frame| setup.draw(frame)).unwrap();
    terminal
}

/// The screen as the mockup has it, without the space line. It is drawn 72
/// columns wide rather than the mockup's 62, so the microphone's
/// `Seiren Mini · default` and the footer's hint fit whole.
#[test]
fn setup() {
    let terminal = draw(&mut mockup_setup(), 72, 20);
    insta::assert_snapshot!(terminal.backend());
}

/// With under four hours of room, the space line shows under Engines.
#[test]
fn setup_with_the_space_line() {
    let mut setup = mockup_setup();
    setup.set_space(Some(Duration::from_mins(2 * 60 + 10)));
    let terminal = draw(&mut setup, 72, 20);
    insta::assert_snapshot!(terminal.backend());
}

/// Both sources chosen: both lines of plain words, a pinned microphone
/// named by its device, and the microphone's stream failed.
#[test]
fn setup_with_both_and_a_pinned_device() {
    let mut setup = Setup::new("Joinery · mortise and tenon", "parakeet", Theme::default())
        .remembering(
            Listen::Both,
            Input::Device("bluez.headphones".to_owned()),
            Input::Default,
        );
    setup.set_devices(devices());
    setup.set_failed(Source::Microphone);
    let terminal = draw(&mut setup, 70, 22);
    insta::assert_snapshot!(terminal.backend());
}

/// A terminal below the minimum asks for more room instead of a broken
/// layout.
#[test]
fn setup_too_small() {
    let terminal = draw(&mut mockup_setup(), 50, 12);
    insta::assert_snapshot!(terminal.backend());
}

/// At the minimum size, with both sources chosen, long device names from
/// the audio server and little space left: the words are cut to two rows
/// each, so Engines and the space line stay on the screen.
#[test]
fn setup_long_descriptions_at_the_minimum_size() {
    let device = |name: &str, description: &str| Device {
        name: name.to_owned(),
        description: description.to_owned(),
    };
    let mut setup = Setup::new(
        "A long title for the minimum size",
        "parakeet",
        Theme::default(),
    )
    .remembering(Listen::Both, Input::Default, Input::Default);
    setup.set_devices(Devices {
        outputs: vec![device(
            "alsa.usb",
            "USB Audio Interface with Surround Sound Speakers and Digital Stereo Output",
        )],
        inputs: vec![device(
            "alsa.array",
            "USB Conference Microphone Array with Acoustic Echo Cancellation and Noise Suppression",
        )],
        default_output: Some("alsa.usb".to_owned()),
        default_input: Some("alsa.array".to_owned()),
    });
    setup.set_space(Some(Duration::from_hours(2)));
    let terminal = draw(&mut setup, 60, 20);
    insta::assert_snapshot!(terminal.backend());
}

/// An engine for the engines screen.
fn engine(name: &str, runs_on: &str, status: EngineStatus, sends_to: Option<&str>) -> EngineOption {
    EngineOption {
        name: name.to_owned(),
        runs_on: runs_on.to_owned(),
        status,
        sends_to: sends_to.map(str::to_owned),
    }
}

/// The `SetupEnginesM3` mockup's engines, with the decider at `chosen`
/// (0 the local model, 1 Claude) and the local model the default.
fn engines(chosen: usize) -> Engines {
    Engines {
        transcriber: engine("parakeet v3", "local · cpu", EngineStatus::Ready, None),
        deciders: vec![
            engine("qwen 3.5 4b", "local · vulkan0", EngineStatus::Ready, None),
            engine(
                "claude",
                "your CLI login",
                EngineStatus::Cloud,
                Some("Claude"),
            ),
            engine(
                "codex",
                "your CLI login",
                EngineStatus::Cloud,
                Some("Codex"),
            ),
        ],
        chosen,
        default: 0,
    }
}

/// The `SetupM3` mockup's moment: the pharmacy pack chosen, the system
/// audio moving, and the decider at `chosen`.
fn m3_setup(chosen: usize) -> Setup {
    let mut setup = Setup::new("9 Oct, 14:05", "parakeet", Theme::default())
        .remembering(Listen::System, Input::Default, Input::Default)
        .with_subjects(
            vec![Subject {
                name: "pharmacy".to_owned(),
                label: "pharmacy v1".to_owned(),
                title: "Pharmacy · 9 Oct".to_owned(),
            }],
            &[0],
        )
        .with_engines(engines(chosen));
    setup.set_devices(devices());
    for peak in [9_000, 1_500, 100, 3_000, 22_000, 14_000, 1_500, 100] {
        setup.set_level(Source::System, Level::from_peak(peak));
    }
    for _ in 0..8 {
        setup.set_level(Source::Microphone, Level::SILENT);
    }
    setup
}

fn press(setup: &mut Setup, code: KeyCode) {
    setup.handle_key(KeyEvent::new(code, KeyModifiers::NONE));
}

/// Acceptance (#163): Setup with Subject, the pack's title, and a local
/// decider, whose words say everything stays on this machine.
#[test]
fn setup_m3_local() {
    let terminal = draw(&mut m3_setup(0), 72, 20);
    insta::assert_snapshot!(terminal.backend());
}

/// Acceptance (#163): with Claude chosen, the engines line carries `☁`
/// and the words say the transcript and its terms go to Claude.
#[test]
fn setup_m3_cloud() {
    let terminal = draw(&mut m3_setup(1), 72, 20);
    insta::assert_snapshot!(terminal.backend());
}

/// Acceptance (#163): the engines screen with the local default chosen:
/// each engine with where it runs and its status, and the bottom border
/// saying the transcript stays on the machine.
#[test]
fn setup_engines_local() {
    let mut setup = m3_setup(0);
    press(&mut setup, KeyCode::Char('m'));
    let terminal = draw(&mut setup, 62, 20);
    insta::assert_snapshot!(terminal.backend());
}

/// Acceptance (#163): the engines screen with Claude chosen for this
/// recording: `☁ leaves machine`, and the top border says the choice
/// isn't the default. The other statuses show on their rows.
#[test]
fn setup_engines_cloud() {
    let mut setup =
        Setup::new("9 Oct, 14:05", "parakeet", Theme::default()).with_engines(Engines {
            deciders: vec![
                engine(
                    "qwen 3.5 4b",
                    "local · vulkan0",
                    EngineStatus::NotSetUp,
                    None,
                ),
                engine(
                    "claude",
                    "your CLI login",
                    EngineStatus::Cloud,
                    Some("Claude"),
                ),
                engine(
                    "codex",
                    "your CLI login",
                    EngineStatus::Problem("codex isn't in any PATH folder".to_owned()),
                    Some("Codex"),
                ),
                engine("gpt-oss 20b", "localhost:8002", EngineStatus::Offline, None),
            ],
            ..engines(1)
        });
    press(&mut setup, KeyCode::Char('m'));
    let terminal = draw(&mut setup, 62, 20);
    insta::assert_snapshot!(terminal.backend());
}

/// The mockup's engines with an endpoint the settings name, last:
/// `endpoint`'s row, with the decider at `chosen`.
fn with_endpoint(chosen: usize, endpoint: EngineOption) -> Engines {
    let mut engines = engines(chosen);
    engines.deciders.push(endpoint);
    engines
}

/// Acceptance (#351): the engines screen lists the endpoint the settings
/// name under Fix terms, by its model, with its host and port and its
/// status: here on this machine, and offline.
#[test]
fn setup_engines_endpoint_offline() {
    let endpoint = engine("gpt-oss-20b", "localhost:8002", EngineStatus::Offline, None);
    let mut setup = Setup::new("9 Oct, 14:05", "parakeet", Theme::default())
        .with_engines(with_endpoint(0, endpoint));
    press(&mut setup, KeyCode::Char('m'));
    let terminal = draw(&mut setup, 62, 20);
    insta::assert_snapshot!(terminal.backend());
}

/// Acceptance (#351): an endpoint on another machine, chosen, is `☁
/// cloud`, and the bottom border says the transcript leaves the machine.
#[test]
fn setup_engines_endpoint_cloud() {
    let endpoint = engine(
        "gpt-oss-20b",
        "gpu-box.example:8080",
        EngineStatus::Cloud,
        Some("gpu-box.example"),
    );
    let mut setup = Setup::new("9 Oct, 14:05", "parakeet", Theme::default())
        .with_engines(with_endpoint(3, endpoint));
    press(&mut setup, KeyCode::Char('m'));
    let terminal = draw(&mut setup, 62, 20);
    insta::assert_snapshot!(terminal.backend());
}

/// Acceptance (#351): with an endpoint on another machine chosen, Setup
/// says in words that the transcript and its terms go to its host.
#[test]
fn setup_m3_endpoint_cloud() {
    let endpoint = engine(
        "gpt-oss-20b",
        "gpu-box.example:8080",
        EngineStatus::Cloud,
        Some("gpu-box.example"),
    );
    let mut setup = m3_setup(0).with_engines(with_endpoint(3, endpoint));
    let terminal = draw(&mut setup, 72, 20);
    insta::assert_snapshot!(terminal.backend());
}

/// A remote endpoint whose model name is long, as a settings file may
/// name it.
fn long_endpoint() -> EngineOption {
    engine(
        "hf.co/bartowski/Qwen2.5-32B-Instruct-GGUF:Q4_K_M",
        "gpu-box.example:8080",
        EngineStatus::Cloud,
        Some("gpu-box.example"),
    )
}

/// A long model name is cut on the engines screen, so the endpoint's row
/// still says `☁ cloud`.
#[test]
fn setup_engines_long_endpoint_name() {
    let mut setup = Setup::new("9 Oct, 14:05", "parakeet", Theme::default())
        .with_engines(with_endpoint(0, long_endpoint()));
    press(&mut setup, KeyCode::Char('m'));
    let terminal = draw(&mut setup, 62, 20);
    insta::assert_snapshot!(terminal.backend());
}

/// Setup's Engines line cuts a long model name before its `☁`, never the
/// `☁` itself.
#[test]
fn setup_m3_long_endpoint_name() {
    let mut setup = m3_setup(0).with_engines(with_endpoint(3, long_endpoint()));
    let terminal = draw(&mut setup, 62, 20);
    insta::assert_snapshot!(terminal.backend());
}

/// Acceptance (#347): two packs chosen with `+`, the cursor on Subject:
/// both packs have `●`, and the footer offers `- drop` but no `+ add`,
/// since every pack is chosen.
#[test]
fn setup_m3_several_packs() {
    let mut setup = Setup::new("9 Oct, 14:05", "parakeet", Theme::default())
        .with_subjects(
            vec![
                Subject {
                    name: "pharmacy".to_owned(),
                    label: "pharmacy v1".to_owned(),
                    title: "Pharmacy · 9 Oct".to_owned(),
                },
                Subject {
                    name: "chemistry".to_owned(),
                    label: "chemistry v2".to_owned(),
                    title: "Chemistry · 9 Oct".to_owned(),
                },
            ],
            &[0, 1],
        )
        .with_engines(engines(0));
    setup.set_devices(devices());
    // Up to the Subject row, from the sources.
    press(&mut setup, KeyCode::BackTab);
    let terminal = draw(&mut setup, 72, 20);
    insta::assert_snapshot!(terminal.backend());
}
