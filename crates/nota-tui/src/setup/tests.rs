use ratatui::crossterm::event::KeyModifiers;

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
                    label: "pharmacy v1".to_owned(),
                    title: "Pharmacy · 9 Oct".to_owned(),
                },
                Subject {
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
        label: format!("pharmacology {}", "x".repeat(40)),
        title: "Pharmacology".to_owned(),
    };
    let short = Subject {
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

/// The footer's words.
fn footer_text(setup: &mut Setup) -> String {
    let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(110, 24)).unwrap();
    terminal.draw(|frame| setup.draw(frame)).unwrap();
    let buffer = terminal.backend().buffer();
    (0..buffer.area.width)
        .map(|x| buffer[(x, buffer.area.height - 1)].symbol())
        .collect()
}

/// Acceptance (#347): with more than one pack installed, `+` on Subject
/// keeps the pack chosen and adds the next one, so the session has both,
/// in the order chosen; the title stays the first pack's.
#[test]
fn plus_adds_another_pack_to_the_session() {
    let mut setup = three_packs();
    press(&mut setup, KeyCode::Char('+'));
    assert_eq!(setup.chosen().subjects, [0, 1]);
    assert_eq!(setup.chosen().title, "Pharmacy · 9 Oct");
    // `←→` then moves on from the added pack, and the kept one stays.
    press(&mut setup, KeyCode::Right);
    assert_eq!(setup.chosen().subjects, [0, 2]);
    press(&mut setup, KeyCode::Char('+'));
    assert_eq!(setup.chosen().subjects, [0, 2, 1]);
    // Every pack is chosen: another `+` has nothing to add.
    press(&mut setup, KeyCode::Char('+'));
    assert_eq!(setup.chosen().subjects, [0, 2, 1]);
}

/// `+` from none adds the first pack not kept, rather than doing nothing.
#[test]
fn plus_from_none_adds_the_first_pack_not_kept() {
    let mut setup = three_packs();
    press(&mut setup, KeyCode::Char('+'));
    // To none: only the kept pack stays chosen.
    press(&mut setup, KeyCode::Right);
    press(&mut setup, KeyCode::Right);
    assert_eq!(setup.chosen().subjects, [0]);
    press(&mut setup, KeyCode::Char('+'));
    assert_eq!(setup.chosen().subjects, [0, 1]);
}

/// With one pack installed, `+` adds nothing and the footer doesn't
/// offer it: there's no other pack to add.
#[test]
fn plus_does_nothing_with_one_pack() {
    let mut setup = screen().with_subjects(
        vec![Subject {
            label: "pharmacy v1".to_owned(),
            title: "Pharmacy · 9 Oct".to_owned(),
        }],
        &[0],
    );
    press(&mut setup, KeyCode::Tab);
    press(&mut setup, KeyCode::Tab);
    press(&mut setup, KeyCode::Char('+'));
    assert_eq!(setup.chosen().subjects, [0]);
    assert!(!footer_text(&mut setup).contains("+ add"));
}

/// `-` drops the pack `←→` is on and moves to the last one kept; with a
/// single pack chosen it does nothing, since `←→` picks another or none.
#[test]
fn minus_drops_the_pack_it_is_on() {
    let mut setup = three_packs();
    press(&mut setup, KeyCode::Char('+'));
    press(&mut setup, KeyCode::Char('+'));
    assert_eq!(setup.chosen().subjects, [0, 1, 2]);
    press(&mut setup, KeyCode::Char('-'));
    assert_eq!(setup.chosen().subjects, [0, 1]);
    press(&mut setup, KeyCode::Char('-'));
    assert_eq!(setup.chosen().subjects, [0]);
    press(&mut setup, KeyCode::Char('-'));
    assert_eq!(setup.chosen().subjects, [0]);
}

/// Dropping the first pack makes the title the next one's, while it
/// hasn't been typed in.
#[test]
fn the_title_follows_the_first_pack_chosen() {
    let mut setup = three_packs();
    press(&mut setup, KeyCode::Char('+'));
    press(&mut setup, KeyCode::Char('+'));
    // Back over chemistry to pharmacy: both stay kept.
    press(&mut setup, KeyCode::Left);
    press(&mut setup, KeyCode::Left);
    assert_eq!(setup.chosen().subjects, [0, 1]);
    assert_eq!(setup.chosen().title, "Pharmacy · 9 Oct");
    press(&mut setup, KeyCode::Char('-'));
    assert_eq!(setup.chosen().subjects, [1]);
    assert_eq!(setup.chosen().title, "Chemistry · 9 Oct");
}

/// The footer offers `+ add` while a pack can be added and `- drop` while
/// several are chosen, and neither off the Subject row.
#[test]
fn the_footer_offers_add_and_drop_when_they_work() {
    let mut setup = three_packs();
    let footer = footer_text(&mut setup);
    assert!(
        footer.contains("+ add") && !footer.contains("- drop"),
        "{footer:?}"
    );
    press(&mut setup, KeyCode::Char('+'));
    press(&mut setup, KeyCode::Char('+'));
    let footer = footer_text(&mut setup);
    assert!(
        !footer.contains("+ add") && footer.contains("- drop"),
        "{footer:?}"
    );
    press(&mut setup, KeyCode::Tab);
    let footer = footer_text(&mut setup);
    assert!(
        !footer.contains("+ add") && !footer.contains("- drop"),
        "{footer:?}"
    );
}

/// Every chosen pack has `●` on the row; none has `○` while a pack is
/// chosen.
#[test]
fn the_row_marks_every_chosen_pack() {
    let mut setup = three_packs();
    press(&mut setup, KeyCode::Char('+'));
    assert_eq!(
        subject_text(&setup, 80),
        " ▸ Subject    ● pharmacy v1   ● chemistry v2   ○ law v1   ○ none"
    );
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
