use ratatui::crossterm::event::KeyModifiers;

use ratatui::style::Modifier;

use super::*;

fn press(setup: &mut Setup, code: KeyCode) -> Option<SetupAction> {
    setup.handle_key(KeyEvent::new(code, KeyModifiers::NONE))
}

/// A Setup screen as the app opens it, with the audio server's devices:
/// two outputs and two inputs, the first of each the default.
fn screen() -> Setup {
    let device = |name: &str, description: &str| Device {
        name: name.to_owned(),
        description: description.to_owned(),
    };
    let mut setup = Setup::new("9 Oct, 14:05", "parakeet", Theme::default());
    setup.set_devices(Devices {
        outputs: vec![
            device("alsa.speakers", "Speakers"),
            device("bluez.headphones", "Headphones"),
        ],
        inputs: vec![
            device("alsa.seiren", "Seiren Mini"),
            device("alsa.webcam", "Webcam"),
        ],
        default_output: Some("alsa.speakers".to_owned()),
        default_input: Some("alsa.seiren".to_owned()),
    });
    setup
}

/// `←→` on a source goes through the default and each named device, and
/// wraps: pinning is one step from "default", and "default" is one step
/// back.
#[test]
fn left_and_right_pin_a_device_and_default_returns_to_following() {
    let mut setup = screen();
    assert_eq!(setup.chosen().system, Input::Default);
    press(&mut setup, KeyCode::Right);
    assert_eq!(setup.chosen().system, Input::Device("alsa.speakers".into()));
    press(&mut setup, KeyCode::Right);
    assert_eq!(
        setup.chosen().system,
        Input::Device("bluez.headphones".into())
    );
    // Past the last device it wraps to the default.
    press(&mut setup, KeyCode::Right);
    assert_eq!(setup.chosen().system, Input::Default);
    press(&mut setup, KeyCode::Left);
    assert_eq!(
        setup.chosen().system,
        Input::Device("bluez.headphones".into())
    );
    // The other source's device wasn't touched.
    assert_eq!(setup.chosen().microphone, Input::Default);
}

/// `↓` picks the microphone, and `←→` then changes its device, not the
/// system audio's.
#[test]
fn arrows_change_the_chosen_sources_device() {
    let mut setup = screen();
    press(&mut setup, KeyCode::Down);
    assert_eq!(setup.chosen().listen, Listen::Microphone);
    press(&mut setup, KeyCode::Right);
    press(&mut setup, KeyCode::Right);
    assert_eq!(
        setup.chosen().microphone,
        Input::Device("alsa.webcam".into())
    );
    assert_eq!(setup.chosen().system, Input::Default);
}

/// Both has no device of its own: `←→` there changes nothing.
#[test]
fn both_has_no_device_to_change() {
    let mut setup = screen();
    press(&mut setup, KeyCode::Down);
    press(&mut setup, KeyCode::Down);
    assert_eq!(setup.chosen().listen, Listen::Both);
    press(&mut setup, KeyCode::Right);
    assert_eq!(setup.chosen().system, Input::Default);
    assert_eq!(setup.chosen().microphone, Input::Default);
}

/// The source rows don't wrap: `↑` on the first and `↓` on the last stay.
#[test]
fn the_sources_do_not_wrap() {
    let mut setup = screen();
    press(&mut setup, KeyCode::Up);
    assert_eq!(setup.chosen().listen, Listen::System);
    for _ in 0..5 {
        press(&mut setup, KeyCode::Down);
    }
    assert_eq!(setup.chosen().listen, Listen::Both);
}

/// A device pinned earlier that the audio server no longer has shows by
/// its name and can be chosen away from; once left, it isn't offered again.
#[test]
fn a_pinned_device_that_has_gone_can_be_left() {
    let mut setup = screen().remembering(
        Listen::System,
        Input::Device("usb.gone".into()),
        Input::Default,
    );
    assert_eq!(setup.device_label(Source::System), "usb.gone");
    press(&mut setup, KeyCode::Right);
    assert_eq!(setup.chosen().system, Input::Default);
    press(&mut setup, KeyCode::Left);
    assert_eq!(
        setup.chosen().system,
        Input::Device("bluez.headphones".into())
    );
}

/// `⏎` starts, `esc` goes back and Ctrl+C quits, from the title as well
/// as the sources.
#[test]
fn enter_starts_and_escape_goes_back() {
    let mut setup = screen();
    assert_eq!(press(&mut setup, KeyCode::Enter), Some(SetupAction::Start));
    assert_eq!(press(&mut setup, KeyCode::Esc), Some(SetupAction::Back));
    press(&mut setup, KeyCode::Tab);
    assert_eq!(press(&mut setup, KeyCode::Enter), Some(SetupAction::Start));
    assert_eq!(press(&mut setup, KeyCode::Esc), Some(SetupAction::Back));
    let ctrl_c = KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL);
    assert_eq!(setup.handle_key(ctrl_c), Some(SetupAction::Quit));
}

/// Letters type into the title only while it has the cursor: on the
/// sources they're not text, and `l` is `→`.
#[test]
fn typing_edits_the_title_only_on_the_title() {
    let mut setup = screen();
    press(&mut setup, KeyCode::Char('x'));
    assert_eq!(setup.chosen().title, "9 Oct, 14:05");
    press(&mut setup, KeyCode::Tab);
    for c in " lab".chars() {
        press(&mut setup, KeyCode::Char(c));
    }
    assert_eq!(setup.chosen().title, "9 Oct, 14:05 lab");
    press(&mut setup, KeyCode::Backspace);
    assert_eq!(setup.chosen().title, "9 Oct, 14:05 la");
    assert_eq!(setup.chosen().system, Input::Default);
}

/// A title cleared to nothing (or spaces) starts the recording under the
/// pre-filled one.
#[test]
fn a_cleared_title_is_the_prefilled_one() {
    let mut setup = screen();
    press(&mut setup, KeyCode::Tab);
    for _ in 0..20 {
        press(&mut setup, KeyCode::Backspace);
    }
    press(&mut setup, KeyCode::Char(' '));
    assert_eq!(setup.chosen().title, "9 Oct, 14:05");
}

/// A pasted title is one line, and only while the title has the cursor.
#[test]
fn a_paste_is_one_line_and_lands_on_the_title_only() {
    let mut setup = screen();
    setup.paste("ignored");
    assert_eq!(setup.chosen().title, "9 Oct, 14:05");
    press(&mut setup, KeyCode::Tab);
    setup.paste("\u{202e}x\ny\tz");
    assert_eq!(setup.chosen().title, "9 Oct, 14:05x y z");
}

/// The title stops growing at its limit.
#[test]
fn the_title_has_a_limit() {
    let mut setup = screen();
    press(&mut setup, KeyCode::Tab);
    setup.paste(&"a".repeat(500));
    assert_eq!(setup.chosen().title.chars().count(), MAX_TITLE_CHARS);
}

/// Each source is recorded when it's chosen or both are; the preview
/// listens to both whichever is chosen.
#[test]
fn every_source_is_previewed_whichever_is_chosen() {
    let mut setup = screen();
    assert!(Listen::System.records(Source::System));
    assert!(!Listen::System.records(Source::Microphone));
    assert!(Listen::Both.records(Source::Microphone));
    press(&mut setup, KeyCode::Down);
    assert_eq!(setup.tracks(), 1);
    assert_eq!(
        setup.inputs(),
        [
            (Source::System, Input::Default),
            (Source::Microphone, Input::Default)
        ]
    );
    press(&mut setup, KeyCode::Down);
    assert_eq!(setup.tracks(), 2);
}

/// A meter shows the latest eight levels, oldest first, and a failed
/// stream shows no bars until a level arrives.
#[test]
fn a_meter_shows_the_latest_levels() {
    let mut setup = screen();
    for peak in [100, 200, 300, 400, 500, 600, 700, 800, 900] {
        setup.set_level(Source::System, Level::from_peak(peak));
    }
    let peaks: Vec<_> = setup.meters[0]
        .bars
        .iter()
        .map(|level| level.map(Level::peak))
        .collect();
    assert_eq!(peaks, [200, 300, 400, 500, 600, 700, 800, 900].map(Some));
    setup.set_failed(Source::System);
    assert!(setup.meters[0].failed);
    setup.set_level(Source::System, Level::SILENT);
    assert!(!setup.meters[0].failed);
}

/// The space line shows under four hours, and not at or over it.
#[test]
fn the_space_line_shows_only_under_four_hours() {
    let mut setup = screen();
    let hours = |h: u64| Some(Duration::from_secs(h * 3_600));
    assert!(setup.space_line().is_none());
    setup.set_space(hours(4));
    assert!(setup.space_line().is_none());
    setup.set_space(Some(Duration::from_mins(4 * 60 - 1)));
    assert!(setup.space_line().is_some());
    setup.set_space(None);
    assert!(setup.space_line().is_none());
}

/// `←→` pinning a device clears its meter: the bars heard from the old
/// device aren't the new one's.
#[test]
fn pinning_a_device_clears_its_meter() {
    let mut setup = screen();
    for _ in 0..8 {
        setup.set_level(Source::System, Level::FULL_SCALE);
        setup.set_level(Source::Microphone, Level::FULL_SCALE);
    }
    press(&mut setup, KeyCode::Right);
    assert!(setup.meters[0].bars.iter().all(Option::is_none));
    assert!(setup.meters[1].bars.iter().all(Option::is_some));
}

/// Backspace takes a whole grapheme: a letter with its accent, or a
/// joined emoji, goes at once rather than leaving its parts.
#[test]
fn backspace_removes_a_whole_grapheme() {
    let mut setup = screen();
    press(&mut setup, KeyCode::Tab);
    setup.paste(" e\u{301}");
    assert_eq!(setup.chosen().title, "9 Oct, 14:05 e\u{301}");
    // The title is trimmed, so the space left behind doesn't show: only an
    // `e` left without its accent would.
    press(&mut setup, KeyCode::Backspace);
    assert_eq!(setup.chosen().title, "9 Oct, 14:05");
}

/// The end of a long text is what shows while typing, behind `…`.
#[test]
fn the_end_of_a_long_title_shows_with_the_cursor() {
    assert_eq!(tail_of("short", 10), "short");
    assert_eq!(tail_of("a title that is long▏", 8), "…s long▏");
    assert_eq!(tail_of("日本語のタイトル▏", 7), "…トル▏");
}

/// A source's words take at most two rows, the second cut short.
#[test]
fn a_sources_words_take_at_most_two_rows() {
    let lines = ["one", "two", "three four"].map(str::to_owned).to_vec();
    assert_eq!(capped(lines, 20), ["one", "two …"]);
    let lines = ["one", "two"].map(str::to_owned).to_vec();
    assert_eq!(capped(lines.clone(), 20), lines);
}

/// One engine for the engines screen, on this machine unless `sends_to`.
fn engine(name: &str, sends_to: Option<&str>) -> EngineOption {
    EngineOption {
        name: name.to_owned(),
        runs_on: "here".to_owned(),
        status: EngineStatus::Ready,
        sends_to: sends_to.map(str::to_owned),
    }
}

/// The screen with the pharmacy and chemistry packs offered (pharmacy
/// chosen), and a local decider (the default) and Claude.
fn m3_screen() -> Setup {
    screen()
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
            &[0],
        )
        .with_engines(Engines {
            transcriber: engine("parakeet", None),
            deciders: vec![engine("qwen", None), engine("claude", Some("Claude"))],
            chosen: 0,
            default: 0,
        })
}

/// `tab` goes round the title, the subject and the sources, and
/// `shift+tab` back; with no subjects offered, the subject is skipped.
#[test]
fn tab_goes_round_the_three_fields() {
    let mut setup = m3_screen();
    assert_eq!(setup.field, Field::Listen);
    press(&mut setup, KeyCode::Tab);
    assert_eq!(setup.field, Field::Title);
    press(&mut setup, KeyCode::Tab);
    assert_eq!(setup.field, Field::Subject);
    press(&mut setup, KeyCode::Tab);
    assert_eq!(setup.field, Field::Listen);
    press(&mut setup, KeyCode::BackTab);
    assert_eq!(setup.field, Field::Subject);
    // Without subjects there are two fields, as built in M2.
    let mut setup = screen();
    press(&mut setup, KeyCode::Tab);
    assert_eq!(setup.field, Field::Title);
    press(&mut setup, KeyCode::Tab);
    assert_eq!(setup.field, Field::Listen);
}

/// `←→` on the subject goes through each pack and none, wrapping, and the
/// title follows the subject: the pack's, or the date and time with none.
#[test]
fn the_subject_is_chosen_and_the_title_follows_it() {
    let mut setup = m3_screen();
    assert_eq!(setup.chosen().subjects, [0]);
    assert_eq!(setup.chosen().title, "Pharmacy · 9 Oct");
    press(&mut setup, KeyCode::BackTab);
    assert_eq!(setup.field, Field::Subject);
    press(&mut setup, KeyCode::Right);
    assert_eq!(setup.chosen().subjects, [1]);
    assert_eq!(setup.chosen().title, "Chemistry · 9 Oct");
    press(&mut setup, KeyCode::Right);
    assert!(setup.chosen().subjects.is_empty());
    assert_eq!(setup.chosen().title, "9 Oct, 14:05");
    // Past none it wraps to the first pack; back from it is none again.
    press(&mut setup, KeyCode::Right);
    assert_eq!(setup.chosen().subjects, [0]);
    press(&mut setup, KeyCode::Left);
    assert!(setup.chosen().subjects.is_empty());
}

/// Once the title is typed in, choosing another subject leaves it as
/// typed: only a title nobody touched follows the subject.
#[test]
fn a_typed_title_stays_when_the_subject_changes() {
    let mut setup = m3_screen();
    press(&mut setup, KeyCode::Tab);
    press(&mut setup, KeyCode::Char('!'));
    assert_eq!(setup.chosen().title, "Pharmacy · 9 Oct!");
    press(&mut setup, KeyCode::Tab);
    press(&mut setup, KeyCode::Right);
    assert_eq!(setup.chosen().subjects, [1]);
    assert_eq!(setup.chosen().title, "Pharmacy · 9 Oct!");
}

/// A cleared title starts the recording with the chosen subject's.
#[test]
fn a_cleared_title_is_the_subject_s() {
    let mut setup = m3_screen();
    press(&mut setup, KeyCode::Tab);
    for _ in 0.."Pharmacy · 9 Oct".chars().count() {
        press(&mut setup, KeyCode::Backspace);
    }
    assert_eq!(setup.chosen().title, "Pharmacy · 9 Oct");
}

/// `m` opens the engines screen; `↓` and `space` choose Claude for this
/// recording, without making it the default; `esc` closes the screen and
/// leaves Setup open.
#[test]
fn the_engines_screen_chooses_the_decider_for_this_recording() {
    let mut setup = m3_screen();
    assert_eq!(setup.chosen().decider, Some(0));
    press(&mut setup, KeyCode::Char('m'));
    assert!(setup.engines_open());
    press(&mut setup, KeyCode::Down);
    assert_eq!(setup.chosen().decider, Some(0), "moving isn't choosing");
    press(&mut setup, KeyCode::Char(' '));
    assert_eq!(setup.chosen().decider, Some(1));
    assert_eq!(setup.take_new_default(), None);
    // `esc` closes the engines screen, not Setup.
    assert_eq!(press(&mut setup, KeyCode::Esc), None);
    assert!(!setup.engines_open());
    assert_eq!(press(&mut setup, KeyCode::Esc), Some(SetupAction::Back));
}

/// `d` chooses the decider under the cursor and makes it the default,
/// which the app is told once.
#[test]
fn d_makes_the_decider_the_default() {
    let mut setup = m3_screen();
    press(&mut setup, KeyCode::Char('m'));
    press(&mut setup, KeyCode::Down);
    press(&mut setup, KeyCode::Char('d'));
    assert_eq!(setup.chosen().decider, Some(1));
    assert_eq!(setup.take_new_default(), Some(1));
    assert_eq!(setup.take_new_default(), None, "told once");
    let engines = &setup.engines.as_ref().unwrap().engines;
    assert_eq!((engines.chosen, engines.default), (1, 1));
}

/// The default is the decider `d` was pressed on: choosing another for
/// this recording before the app asks doesn't change it.
#[test]
fn the_new_default_is_the_one_d_was_pressed_on() {
    let mut setup = m3_screen();
    press(&mut setup, KeyCode::Char('m'));
    press(&mut setup, KeyCode::Char('d'));
    press(&mut setup, KeyCode::Down);
    press(&mut setup, KeyCode::Char(' '));
    assert_eq!(setup.chosen().decider, Some(1));
    assert_eq!(setup.take_new_default(), Some(0));
}

/// On the title `m` is a letter typed, and without engines `m` opens
/// nothing.
#[test]
fn m_types_on_the_title_and_needs_engines() {
    let mut setup = m3_screen();
    press(&mut setup, KeyCode::Tab);
    press(&mut setup, KeyCode::Char('m'));
    assert!(!setup.engines_open());
    assert_eq!(setup.chosen().title, "Pharmacy · 9 Octm");
    let mut setup = screen();
    press(&mut setup, KeyCode::Char('m'));
    assert!(!setup.engines_open());
    assert_eq!(setup.chosen().decider, None);
}

/// While the engines screen is open, Ctrl+C still closes nota, and `⏎`
/// doesn't start a recording.
#[test]
fn the_engines_screen_keeps_ctrl_c_and_holds_enter() {
    let mut setup = m3_screen();
    press(&mut setup, KeyCode::Char('m'));
    assert_eq!(press(&mut setup, KeyCode::Enter), None);
    assert_eq!(
        setup.handle_key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL)),
        Some(SetupAction::Quit)
    );
}

/// The Subject row's words.
fn subject_text(setup: &Setup, width: usize) -> String {
    setup
        .subject_line(width)
        .spans
        .iter()
        .map(|span| span.content.as_ref())
        .collect()
}

/// On a row too narrow for every subject, the chosen one still shows,
/// whole: a later pack, or `none`, isn't cut off after the first.
#[test]
fn the_chosen_subject_shows_on_a_narrow_row() {
    let long = Subject {
        name: "pharmacology".to_owned(),
        label: format!("pharmacology {}", "x".repeat(40)),
        title: "Pharmacology".to_owned(),
    };
    let short = Subject {
        name: "chemistry".to_owned(),
        label: "chemistry v2".to_owned(),
        title: "Chemistry".to_owned(),
    };
    let subjects = vec![long, short];
    for (chosen, shown) in [(&[1][..], "● chemistry v2"), (&[], "● none")] {
        let setup = screen().with_subjects(subjects.clone(), chosen);
        let row = subject_text(&setup, 60);
        assert!(row.contains(shown), "{row:?}");
    }
    // The first, chosen, starts the row as before.
    let setup = screen().with_subjects(subjects, &[0]);
    assert!(subject_text(&setup, 60).contains("● pharmacology"));
}

/// The Engines row's words.
fn engines_text(setup: &Setup) -> String {
    setup
        .engines_line(72)
        .spans
        .iter()
        .map(|span| span.content.as_ref())
        .collect()
}

/// The Engines row names the transcriber and the chosen decider, marks a
/// cloud one `☁`, and says `no live text` for a transcriber that isn't
/// set up rather than name one that won't run.
#[test]
fn the_engines_row_names_what_will_run() {
    let mut setup = m3_screen();
    assert!(engines_text(&setup).ends_with("parakeet → qwen"));
    press(&mut setup, KeyCode::Char('m'));
    press(&mut setup, KeyCode::Down);
    press(&mut setup, KeyCode::Char(' '));
    assert!(engines_text(&setup).ends_with("parakeet → claude ☁"));
    let mut unset = engine("parakeet", None);
    unset.status = EngineStatus::NotSetUp;
    let setup = screen().with_engines(Engines {
        transcriber: unset,
        deciders: vec![engine("qwen", None)],
        chosen: 0,
        default: 0,
    });
    assert!(engines_text(&setup).ends_with("no live text → qwen"));
}

/// The screen with three packs offered (pharmacy chosen), the cursor on
/// the Subject row.
fn three_packs() -> Setup {
    let subject = |label: &str, title: &str| Subject {
        name: label.split(' ').next().unwrap_or_default().to_owned(),
        label: label.to_owned(),
        title: title.to_owned(),
    };
    let mut setup = screen().with_subjects(
        vec![
            subject("pharmacy v1", "Pharmacy · 9 Oct"),
            subject("chemistry v2", "Chemistry · 9 Oct"),
            subject("law v1", "Law · 9 Oct"),
        ],
        &[0],
    );
    press(&mut setup, KeyCode::Tab);
    press(&mut setup, KeyCode::Tab);
    assert_eq!(setup.field, Field::Subject);
    setup
}

/// The footer's words, on a frame `width` columns wide.
fn footer_text(setup: &mut Setup, width: u16) -> String {
    let mut terminal =
        ratatui::Terminal::new(ratatui::backend::TestBackend::new(width, 24)).unwrap();
    terminal.draw(|frame| setup.draw(frame)).unwrap();
    let buffer = terminal.backend().buffer();
    (0..buffer.area.width)
        .map(|x| buffer[(x, buffer.area.height - 1)].symbol())
        .collect()
}

/// Acceptance (#347): with more than one pack installed, `+` on Subject
/// chooses the next pack besides the chosen one, so the session has both,
/// in the order chosen; the title stays the first pack's.
#[test]
fn plus_adds_another_pack_to_the_session() {
    let mut setup = three_packs();
    press(&mut setup, KeyCode::Char('+'));
    assert_eq!(setup.chosen().subjects, [0, 1]);
    assert_eq!(setup.chosen().title, "Pharmacy · 9 Oct");
    // `+` again chooses the next one, law; then every pack is chosen.
    press(&mut setup, KeyCode::Char('+'));
    assert_eq!(setup.chosen().subjects, [0, 1, 2]);
    press(&mut setup, KeyCode::Char('+'));
    assert_eq!(setup.chosen().subjects, [0, 1, 2]);
}

/// While several packs are chosen, `←→` only moves: no pack is chosen or
/// dropped by moving, onto none included, and `+` on a pack not chosen
/// chooses that one.
#[test]
fn arrows_only_move_while_several_are_chosen() {
    let mut setup = three_packs();
    press(&mut setup, KeyCode::Char('+'));
    for code in [KeyCode::Left, KeyCode::Left, KeyCode::Left, KeyCode::Right] {
        press(&mut setup, code);
        assert_eq!(setup.chosen().subjects, [0, 1], "after {code:?}");
    }
    // `←→` is on none; `→` goes to pharmacy, `→→` to law, not chosen.
    press(&mut setup, KeyCode::Right);
    press(&mut setup, KeyCode::Right);
    press(&mut setup, KeyCode::Right);
    assert_eq!(setup.subject, Some(2));
    press(&mut setup, KeyCode::Char('+'));
    assert_eq!(setup.chosen().subjects, [0, 1, 2]);
}

/// `-` drops the chosen pack `←→` is on; once one is left, `←→` moves to
/// it and picks again, so none can be chosen with `←→` once more.
#[test]
fn minus_drops_the_pack_it_is_on() {
    let mut setup = three_packs();
    press(&mut setup, KeyCode::Char('+'));
    press(&mut setup, KeyCode::Char('+'));
    // Back to pharmacy, the first chosen: only it goes.
    press(&mut setup, KeyCode::Left);
    press(&mut setup, KeyCode::Left);
    press(&mut setup, KeyCode::Char('-'));
    assert_eq!(setup.chosen().subjects, [1, 2]);
    assert_eq!(setup.chosen().title, "Chemistry · 9 Oct");
    // `-` on pharmacy, no longer chosen, does nothing.
    press(&mut setup, KeyCode::Char('-'));
    assert_eq!(setup.chosen().subjects, [1, 2]);
    press(&mut setup, KeyCode::Right);
    press(&mut setup, KeyCode::Char('-'));
    assert_eq!(setup.chosen().subjects, [2]);
    assert_eq!(setup.subject, Some(2));
    // With one chosen, `-` does nothing and `←→` picks.
    press(&mut setup, KeyCode::Char('-'));
    assert_eq!(setup.chosen().subjects, [2]);
    press(&mut setup, KeyCode::Right);
    assert!(setup.chosen().subjects.is_empty());
}

/// `+` from none chooses the first pack, as `←→` would.
#[test]
fn plus_from_none_chooses_the_first_pack() {
    let mut setup = three_packs();
    press(&mut setup, KeyCode::Left);
    assert!(setup.chosen().subjects.is_empty());
    press(&mut setup, KeyCode::Char('+'));
    assert_eq!(setup.chosen().subjects, [0]);
}

/// Two versions of one pack are never chosen together: `+` passes over
/// the other version, and Setup opening on both keeps the first.
#[test]
fn two_versions_of_a_pack_are_never_chosen_together() {
    let subject = |name: &str, label: &str| Subject {
        name: name.to_owned(),
        label: label.to_owned(),
        title: name.to_owned(),
    };
    let subjects = vec![
        subject("pharmacy", "pharmacy v1"),
        subject("pharmacy", "pharmacy v2"),
        subject("law", "law v1"),
    ];
    let mut setup = screen().with_subjects(subjects.clone(), &[0]);
    press(&mut setup, KeyCode::Tab);
    press(&mut setup, KeyCode::Tab);
    press(&mut setup, KeyCode::Char('+'));
    assert_eq!(setup.chosen().subjects, [0, 2]);
    press(&mut setup, KeyCode::Char('+'));
    assert_eq!(setup.chosen().subjects, [0, 2]);
    let setup = screen().with_subjects(subjects, &[1, 0, 2]);
    assert_eq!(setup.chosen().subjects, [1, 2]);
}

/// With one pack installed, `+` adds nothing and the footer doesn't
/// offer it: there's no other pack to add.
#[test]
fn plus_does_nothing_with_one_pack() {
    let mut setup = screen().with_subjects(
        vec![Subject {
            name: "pharmacy".to_owned(),
            label: "pharmacy v1".to_owned(),
            title: "Pharmacy · 9 Oct".to_owned(),
        }],
        &[0],
    );
    press(&mut setup, KeyCode::Tab);
    press(&mut setup, KeyCode::Tab);
    press(&mut setup, KeyCode::Char('+'));
    assert_eq!(setup.chosen().subjects, [0]);
    assert!(!footer_text(&mut setup, 110).contains("+ add"));
}

/// The footer offers `+ add` while a pack can be added and `- drop` while
/// `←→` is on one of several chosen, and neither off the Subject row.
#[test]
fn the_footer_offers_add_and_drop_when_they_work() {
    let mut setup = three_packs();
    let footer = footer_text(&mut setup, 110);
    assert!(
        footer.contains("+ add") && !footer.contains("- drop"),
        "{footer:?}"
    );
    press(&mut setup, KeyCode::Char('+'));
    press(&mut setup, KeyCode::Char('+'));
    let footer = footer_text(&mut setup, 110);
    assert!(
        !footer.contains("+ add") && footer.contains("- drop"),
        "{footer:?}"
    );
    press(&mut setup, KeyCode::Tab);
    let footer = footer_text(&mut setup, 110);
    assert!(
        !footer.contains("+ add") && !footer.contains("- drop"),
        "{footer:?}"
    );
}

/// On the narrowest frame, `+ add` and `- drop` give way rather than push
/// `esc back` off the footer.
#[test]
fn a_narrow_footer_keeps_esc_back() {
    let mut setup = three_packs();
    press(&mut setup, KeyCode::Char('+'));
    press(&mut setup, KeyCode::Left);
    let footer = footer_text(&mut setup, MIN_WIDTH);
    assert!(
        footer.contains("esc back") && !footer.contains("- drop"),
        "{footer:?}"
    );
}

/// Every chosen pack has `●` on the row, and none has `○` while a pack is
/// chosen; the pack `←→` is on is underlined while several are chosen.
#[test]
fn the_row_marks_every_chosen_pack_and_underlines_the_cursor() {
    let mut setup = three_packs();
    let line = setup.subject_line(80);
    assert!(
        line.spans
            .iter()
            .all(|s| !s.style.add_modifier.contains(Modifier::UNDERLINED))
    );
    press(&mut setup, KeyCode::Char('+'));
    assert_eq!(
        subject_text(&setup, 80),
        " ▸ Subject    ● pharmacy v1   ● chemistry v2   ○ law v1   ○ none"
    );
    let line = setup.subject_line(80);
    let underlined: Vec<_> = line
        .spans
        .iter()
        .filter(|s| s.style.add_modifier.contains(Modifier::UNDERLINED))
        .map(|s| s.content.as_ref())
        .collect();
    assert_eq!(underlined, ["● chemistry v2"]);
}

/// On a narrow row, chosen packs scrolled off the left are counted at its
/// start.
#[test]
fn chosen_packs_off_a_narrow_row_are_counted() {
    let subject = |name: &str| Subject {
        name: name.to_owned(),
        label: format!("{name} {}", "x".repeat(20)),
        title: name.to_owned(),
    };
    let subjects = ["pharmacy", "chemistry", "law"].map(subject).to_vec();
    let setup = screen().with_subjects(subjects, &[0, 2]);
    let row = subject_text(&setup, 60);
    assert!(row.contains("+1 ‹ ") && row.contains("● law"), "{row:?}");
}

/// Setup opens on several packs in the order given, starting `←→` on the
/// last; a place given twice or past the list is left out.
#[test]
fn several_subjects_can_be_chosen_from_the_start() {
    let subjects = three_packs().subjects;
    let setup = screen().with_subjects(subjects.clone(), &[2, 0]);
    assert_eq!(setup.chosen().subjects, [2, 0]);
    assert_eq!(setup.chosen().title, "Law · 9 Oct");
    assert_eq!(setup.subject, Some(0));
    let setup = screen().with_subjects(subjects, &[1, 1, 7]);
    assert_eq!(setup.chosen().subjects, [1]);
}

/// Every row of the screen drawn on a frame `width` by `height`, with
/// trailing spaces left on.
fn rows(setup: &mut Setup, width: u16, height: u16) -> Vec<String> {
    let mut terminal =
        ratatui::Terminal::new(ratatui::backend::TestBackend::new(width, height)).unwrap();
    terminal.draw(|frame| setup.draw(frame)).unwrap();
    let buffer = terminal.backend().buffer();
    (0..buffer.area.height)
        .map(|y| {
            (0..buffer.area.width)
                .map(|x| buffer[(x, y)].symbol())
                .collect()
        })
        .collect()
}

/// The Title row's words.
fn title_text(setup: &Setup, width: usize) -> String {
    setup
        .title_line(width)
        .spans
        .iter()
        .map(|span| span.content.as_ref())
        .collect()
}

/// A plain `c` is a letter, not Ctrl+C: on the title it's typed, and
/// nota stays open.
#[test]
fn a_plain_c_is_typed_rather_than_closing_nota() {
    let mut setup = screen();
    press(&mut setup, KeyCode::Tab);
    // Only Ctrl with `c` closes nota; the letter alone must reach the title.
    assert_eq!(press(&mut setup, KeyCode::Char('c')), None);
    assert_eq!(setup.chosen().title, "9 Oct, 14:05c");
}

/// A key held with Alt alone is another key: Alt+⏎ doesn't start.
#[test]
fn alt_with_enter_does_not_start() {
    let mut setup = screen();
    // Alt without Ctrl still marks the key as not Setup's.
    let alt_enter = KeyEvent::new(KeyCode::Enter, KeyModifiers::ALT);
    assert_eq!(setup.handle_key(alt_enter), None);
}

/// `shift+tab` on the title wraps round to the sources, the last field.
#[test]
fn shift_tab_from_the_title_wraps_to_the_sources() {
    let mut setup = m3_screen();
    press(&mut setup, KeyCode::Tab);
    assert_eq!(setup.field, Field::Title);
    // The title is the first field, so going back wraps past the start.
    press(&mut setup, KeyCode::BackTab);
    assert_eq!(setup.field, Field::Listen);
}

/// With exactly two packs installed, `+` chooses the other one.
#[test]
fn plus_adds_the_other_of_two_packs() {
    let mut setup = m3_screen();
    press(&mut setup, KeyCode::BackTab);
    // Two packs are the fewest `+` has work with.
    press(&mut setup, KeyCode::Char('+'));
    assert_eq!(setup.chosen().subjects, [0, 1]);
}

/// With one pack installed and none chosen, `+` still adds nothing: `←→`
/// is how that one pack is picked.
#[test]
fn plus_from_none_does_nothing_with_one_pack() {
    let mut setup = screen().with_subjects(
        vec![Subject {
            name: "pharmacy".to_owned(),
            label: "pharmacy v1".to_owned(),
            title: "Pharmacy · 9 Oct".to_owned(),
        }],
        &[],
    );
    press(&mut setup, KeyCode::BackTab);
    assert_eq!(setup.field, Field::Subject);
    // The pack could be chosen, so only the one-pack rule holds `+` back.
    press(&mut setup, KeyCode::Char('+'));
    assert_eq!(setup.chosen().subjects, Vec::<usize>::new());
}

/// A bidirectional formatting character typed on the title is dropped.
#[test]
fn a_formatting_character_typed_on_the_title_is_dropped() {
    let mut setup = screen();
    press(&mut setup, KeyCode::Tab);
    // A right-to-left override would reorder the rest of the row.
    press(&mut setup, KeyCode::Char('\u{202e}'));
    assert_eq!(setup.title, "9 Oct, 14:05");
}

/// `↑` on the sources goes back up: from the microphone to the system
/// audio.
#[test]
fn up_goes_back_to_the_source_above() {
    let mut setup = screen();
    press(&mut setup, KeyCode::Down);
    assert_eq!(setup.chosen().listen, Listen::Microphone);
    // From the second row there's a row above to go to.
    press(&mut setup, KeyCode::Up);
    assert_eq!(setup.chosen().listen, Listen::System);
}

/// `←` from a device past the first goes to the one before it, without
/// wrapping.
#[test]
fn left_from_the_second_device_goes_to_the_first() {
    let mut setup = screen();
    press(&mut setup, KeyCode::Right);
    press(&mut setup, KeyCode::Right);
    assert_eq!(
        setup.chosen().system,
        Input::Device("bluez.headphones".into())
    );
    // Headphones are third of three choices, so `←` lands on speakers.
    press(&mut setup, KeyCode::Left);
    assert_eq!(setup.chosen().system, Input::Device("alsa.speakers".into()));
}

/// A source following a default the audio server doesn't have is named
/// `no output`, without `· default` after it.
#[test]
fn a_missing_default_is_not_called_default() {
    let mut setup = screen();
    // No default output: there's no device for "default" to describe.
    setup.set_devices(Devices::default());
    assert_eq!(setup.device_label(Source::System), "no output");
}

/// A frame too narrow, however tall, shows the "make the window larger"
/// message instead of the screen.
#[test]
fn a_frame_too_narrow_asks_for_more_room() {
    let mut setup = screen();
    // Tall enough, one column short: the width alone must decide.
    let shown: Vec<String> = rows(&mut setup, MIN_WIDTH - 1, 24)
        .iter()
        .map(|row| row.trim().to_owned())
        .filter(|row| !row.is_empty())
        .collect();
    assert_eq!(shown, ["make the window larger", "nota needs 60×20"]);
}

/// While the title has the cursor, the row ends with it.
#[test]
fn the_title_row_shows_the_cursor_while_typing() {
    let mut setup = screen();
    // On the title it takes typing, so the cursor marks where.
    press(&mut setup, KeyCode::Tab);
    assert_eq!(title_text(&setup, 60), " ▸ Title      9 Oct, 14:05▏");
}

/// Off the title, a long title shows its start, cut short with `…` to
/// the row's room.
#[test]
fn a_long_title_off_the_title_shows_its_start() {
    let setup = Setup::new(
        "Joinery · mortise and tenon by hand",
        "parakeet",
        Theme::default(),
    );
    // Forty columns leave 24 for the title, less than it needs.
    assert_eq!(
        title_text(&setup, 40),
        "   Title      Joinery · mortise and t…"
    );
}

/// The space line is gold with exactly an hour left.
#[test]
fn the_space_line_is_gold_at_an_hour() {
    let mut setup = screen();
    // The accent is for under an hour, so an hour itself isn't urgent.
    setup.set_space(Some(Duration::from_hours(1)));
    assert_eq!(
        setup.space_line(),
        Some(Setup::indented(
            "⚠ space for about 1h 00m of recording".to_owned(),
            Theme::default().gold
        ))
    );
}

/// The space line is in the accent colour under an hour.
#[test]
fn the_space_line_is_the_accent_under_an_hour() {
    let mut setup = screen();
    // A minute under the hour is the most an urgent line can show.
    setup.set_space(Some(Duration::from_mins(59)));
    assert_eq!(
        setup.space_line(),
        Some(Setup::indented(
            "⚠ space for about 59m of recording".to_owned(),
            Theme::default().accent
        ))
    );
}

/// `first_shown` takes in the option before the one `←→` is on when the
/// two and their gap fill the room exactly.
#[test]
fn an_option_that_fits_exactly_is_shown() {
    let options = [Span::raw("abcd"), Span::raw("efghi")];
    // Five, the gap of three and four make twelve: a full row, not over.
    assert_eq!(first_shown(&options, 1, 12), 0);
}

/// `first_shown` leaves out the option before when it and the gap would
/// pass the room by one column.
#[test]
fn an_option_one_column_too_wide_is_left_out() {
    let options = [Span::raw("abcd"), Span::raw("efghi")];
    // Twelve columns are needed and eleven given.
    assert_eq!(first_shown(&options, 1, 11), 1);
}

/// On a row too narrow for every pack, the options are cut at the row's
/// room, after the field's name.
#[test]
fn a_narrow_subject_row_is_cut_at_its_room() {
    let setup = three_packs();
    // Sixty columns leave 44 for the options, which need 50.
    assert_eq!(
        subject_text(&setup, 60),
        " ▸ Subject    ● pharmacy v1   ○ chemistry v2   ○ law v1  …"
    );
}

/// With no pack chosen, only none has `●`, though `←→` is on it.
#[test]
fn with_none_chosen_only_none_is_marked() {
    let mut setup = three_packs();
    // From pharmacy, `←` wraps back to none and picks it.
    press(&mut setup, KeyCode::Left);
    assert_eq!(
        subject_text(&setup, 80),
        " ▸ Subject    ○ pharmacy v1   ○ chemistry v2   ○ law v1   ● none"
    );
}

/// Nine chosen packs scrolled off the left are counted with the room
/// `+10 ‹ ` would take, so the count never pushes the row past its room
/// when one more scrolls off.
#[test]
fn the_count_of_hidden_packs_leaves_room_for_another_digit() {
    let subjects = (0..=10)
        .map(|n| Subject {
            name: format!("p{n}"),
            label: format!("p{n}"),
            title: format!("P{n}"),
        })
        .collect();
    let chosen: Vec<usize> = (0..=8).chain([10]).collect();
    let setup = screen().with_subjects(subjects, &chosen);
    // Seventeen columns of room: `○ p9` fits beside `+9 ‹ ` but not beside
    // the six columns `+10 ‹ ` would take.
    assert_eq!(subject_text(&setup, 33), "   Subject    +9 ‹ ● p10   ○ n…");
}

/// With the title, the subject, both sources' words at two rows each and
/// the space line, a 20-row frame has no row to spare: the gap under the
/// title goes, and the Subject row comes straight after it.
#[test]
fn a_full_frame_drops_the_gap_under_the_title() {
    let device = |name: &str, description: &str| Device {
        name: name.to_owned(),
        description: description.to_owned(),
    };
    let mut setup = m3_screen().remembering(Listen::Both, Input::Default, Input::Default);
    setup.set_devices(Devices {
        outputs: vec![device(
            "alsa.usb",
            "USB Audio Interface with Surround Sound Speakers and Digital Output",
        )],
        inputs: vec![device(
            "alsa.array",
            "USB Conference Microphone Array with Echo Cancellation and Noise Gate",
        )],
        default_output: Some("alsa.usb".to_owned()),
        default_input: Some("alsa.array".to_owned()),
    });
    setup.set_space(Some(Duration::from_hours(2)));
    // Seventeen lines in seventeen rows: one more would cut the space line.
    let shown = rows(&mut setup, 60, 20);
    assert_eq!(
        shown[3],
        "│   Subject    ● pharmacy v1   ○ chemistry v2   ○ none     │"
    );
    assert_eq!(
        shown[18],
        "│              ⚠ space for about 2h 00m of recording       │"
    );
}

/// On a footer one column too narrow for `+ add` and `- drop`, both give
/// way and `R skips this` fits.
#[test]
fn the_footer_drops_add_and_drop_one_column_short() {
    let mut setup = three_packs();
    press(&mut setup, KeyCode::Char('+'));
    // The keys with both take 54 columns; a 62-column frame has room for 53.
    assert_eq!(
        footer_text(&mut setup, 62),
        "╰─ ⏎ start  tab next  ←→ subject  esc back ─── R skips this ─╯"
    );
}

/// On a footer with exactly the room for `+ add` and `- drop`, both
/// stay.
#[test]
fn the_footer_keeps_add_and_drop_that_fit_exactly() {
    let mut setup = three_packs();
    press(&mut setup, KeyCode::Char('+'));
    // A 63-column frame has room for 54, just what the keys take.
    assert_eq!(
        footer_text(&mut setup, 63),
        "╰─ ⏎ start  tab next  ←→ subject  + add  - drop  esc back ─  ─╯"
    );
}

/// `R skips this` is dropped when it would only just fill the footer's
/// room.
#[test]
fn the_footer_hint_needs_a_column_to_spare() {
    let mut setup = screen();
    // The source keys take 49 columns and the hint 12: 61, the room on a
    // 70-column frame.
    assert_eq!(
        footer_text(&mut setup, 70),
        "╰─ ⏎ start  tab next  ↑↓ source  ←→ device  esc back ─────────────  ─╯"
    );
}

/// The engines with two deciders and `chosen` past them, as settings that
/// lost a decider might give.
fn engines_past_the_list() -> Setup {
    let mut setup = screen().with_engines(Engines {
        transcriber: engine("parakeet", None),
        deciders: vec![engine("qwen", None), engine("claude", Some("Claude"))],
        chosen: 3,
        default: 3,
    });
    press(&mut setup, KeyCode::Char('m'));
    setup
}

/// On the engines screen, `↑` moves the cursor up a decider, so `space`
/// then chooses that one.
#[test]
fn up_on_the_engines_screen_moves_to_the_decider_above() {
    let mut setup = m3_screen();
    press(&mut setup, KeyCode::Char('m'));
    press(&mut setup, KeyCode::Down);
    // Back up from Claude to the local decider before choosing.
    press(&mut setup, KeyCode::Up);
    press(&mut setup, KeyCode::Char(' '));
    assert_eq!(setup.chosen().decider, Some(0));
}

/// `space` with the cursor on no decider chooses nothing.
#[test]
fn space_past_the_deciders_chooses_nothing() {
    let mut setup = engines_past_the_list();
    // From place 3, `↑` puts the cursor on place 2: still past the list.
    press(&mut setup, KeyCode::Up);
    press(&mut setup, KeyCode::Char(' '));
    assert_eq!(setup.chosen().decider, Some(3));
}

/// `d` with the cursor on no decider makes nothing the default.
#[test]
fn d_past_the_deciders_makes_no_default() {
    let mut setup = engines_past_the_list();
    // From place 3, `↑` puts the cursor on place 2: still past the list.
    press(&mut setup, KeyCode::Up);
    press(&mut setup, KeyCode::Char('d'));
    assert_eq!(setup.take_new_default(), None);
}

/// A decider's long problem is cut to the room after its name, with one
/// column to spare before the frame.
#[test]
fn a_long_problem_is_cut_before_the_frame() {
    let mut problem = engine("codex", None);
    problem.status = EngineStatus::Problem(
        "the command was found but refused every request it was given".to_owned(),
    );
    let mut setup = screen().with_engines(Engines {
        transcriber: engine("parakeet", None),
        deciders: vec![problem],
        chosen: 0,
        default: 0,
    });
    press(&mut setup, KeyCode::Char('m'));
    // The decider's row is the sixth from the top, under Fix terms.
    assert_eq!(
        rows(&mut setup, 62, 20)[6],
        "│ ▸ ● codex           ! the command was found but refused e… │"
    );
}
