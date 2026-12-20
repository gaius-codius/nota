use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicI64, Ordering};
use std::time::Duration;

use crate::record::last_setup;
use nota_core::recorder::{Cause, Input};
use nota_core::{EpochId, FakeClock, SampleIndex, SampleRange, TrackId};
use nota_store::{Happened, NewSession, SegmentRow, Sha256Digest, Track, TrackKind};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use super::*;

/// A fresh directory under the system temp dir, removed when dropped.
pub(super) struct TestDir(pub(super) PathBuf);

impl TestDir {
    #[expect(clippy::disallowed_methods, reason = "test scaffolding")]
    pub(super) fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("nota-app-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }
}

impl Drop for TestDir {
    #[expect(clippy::disallowed_methods, reason = "test scaffolding")]
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// 09:00 UTC on 2026-10-0`n`, as UTC seconds.
fn day(n: u64) -> i64 {
    // 2026-10-01 09:00 UTC.
    1_790_845_200 + i64::try_from(n - 1).unwrap() * 86_400
}

/// Dates in UTC, with now at 2026-10-03 09:00 (19:00 in Sydney).
fn dates() -> Dates {
    Dates {
        now: WallTime::from_unix_seconds(day(3)),
        zone: TimeZone::UTC,
    }
}

/// A library with sessions 1 to 3 in the database, each a minute of
/// audio per minute of its number, and their tracks.
pub(super) fn library_of_three(dir: &Path) -> Library {
    let library = Library::open(dir).unwrap();
    for (title, mic) in [
        ("Joinery", "mic"),
        ("Turning", "usb-mic"),
        ("Finishing", "mic"),
    ] {
        let paths = library.create().unwrap();
        let id = paths.id;
        let samples = id.get() * 60 * u64::from(RATE.hz());
        let row = SegmentRow::new(
            TrackId::new(0),
            EpochId::new(0),
            SampleRange::new(SampleIndex::new(0), SampleIndex::new(samples)).unwrap(),
            Sha256Digest::new([1; 32]),
        )
        .unwrap();
        library
            .db()
            .with(|db| {
                db.create_session(&NewSession {
                    id,
                    title: Some(title.into()),
                    language: None,
                    started_at: WallTime::from_unix_seconds(day(id.get())),
                    tracks: vec![
                        Track {
                            track: TrackId::new(0),
                            kind: TrackKind::Microphone,
                            source: Some(mic.into()),
                        },
                        Track {
                            track: TrackId::new(1),
                            kind: TrackKind::System,
                            source: Some("system audio".into()),
                        },
                    ],
                })?;
                db.insert_segment(id, &row)?;
                Ok(())
            })
            .unwrap();
    }
    library
}

/// Leaves a journal in the session's audio directory.
#[expect(clippy::disallowed_methods, reason = "test scaffolding")]
fn leave_journal(dir: &Path, id: u64) {
    let name = nota_recorder::journal::JournalId::new(1).file_name();
    let audio = dir.join("sessions").join(id.to_string()).join("audio");
    std::fs::write(audio.join(name), b"").unwrap();
}

fn row(terminal: &Terminal<TestBackend>, y: u16) -> String {
    let buf = terminal.backend().buffer();
    (0..buf.area.width).map(|x| buf[(x, y)].symbol()).collect()
}

/// Home lists the library database's sessions newest first, with their
/// length, and one that needs the user is pinned at the top with the line
/// that says why.
#[test]
fn home_lists_the_library_newest_first_and_says_what_needs_you() {
    let tmp = TestDir::new("home");
    let library = library_of_three(&tmp.0);
    leave_journal(&tmp.0, 1);
    let sessions = library
        .listing(RATE)
        .unwrap()
        .into_iter()
        .map(|listed| session(listed, &[], &dates()))
        .collect();
    let mut home = Home::new(sessions, "parakeet", Theme::no_color());
    let ids: Vec<u64> = home.sessions().iter().map(|s| s.id).collect();
    assert_eq!(ids, [1, 3, 2]);

    let mut terminal = Terminal::new(TestBackend::new(62, 20)).unwrap();
    terminal.draw(|frame| home.draw(frame)).unwrap();
    assert!(row(&terminal, 0).ends_with(" ! 1 needs you ─╮"));
    let lines: Vec<String> = (12..16).map(|y| row(&terminal, y)).collect();
    assert_eq!(
        lines,
        [
            "│ ▸ ! Joinery                                     1m  1 Oct  │",
            "│     audio still to save · nota tries again when it starts  │",
            "│   ✓ Finishing                                   3m  today  │",
            "│   ✓ Turning                                     2m  2 Oct  │",
        ]
    );
}

/// `R` records with the last session's title and sources: a named device
/// stays named, the default stays the default.
#[test]
fn the_last_settings_come_from_the_last_session() {
    let tmp = TestDir::new("last");
    let library = Library::open(&tmp.0).unwrap();
    assert_eq!(last_setup(&library), None);
    let library = library_of_three(&tmp.0);
    // The newest is session 3: the default mic and system audio.
    assert_eq!(
        last_setup(&library),
        Some(Setup {
            title: "Finishing".into(),
            mic: Some(Input::Default),
            system: Some(Input::Default),
        })
    );
    // A session with a named mic, and no system audio track.
    let paths = library.create().unwrap();
    library
        .db()
        .with(|db| {
            db.create_session(&NewSession {
                id: paths.id,
                title: None,
                language: None,
                started_at: None,
                tracks: vec![Track {
                    track: TrackId::new(0),
                    kind: TrackKind::Microphone,
                    source: Some("usb-mic".into()),
                }],
            })
        })
        .unwrap();
    assert_eq!(
        last_setup(&library),
        Some(Setup {
            title: "Recording".into(),
            mic: Some(Input::Device("usb-mic".into())),
            system: Some(Input::Default),
        })
    );
}

/// Home distinguishes failed cleanup from audio still waiting to publish.
#[test]
fn home_names_an_undeletable_published_journal() {
    let held = crate::record::cleanup_report();
    assert_eq!(held.not_deleted().len(), 1);
    // The listing sees the remaining journal; salvage supplies its cause.
    let listed = Listed {
        id: SessionId::new(1),
        title: None,
        started_at: None,
        recorded: Some(Duration::from_secs(1)),
        needs: Needs::Attention("audio still to save".into()),
    };
    let shown = session(
        listed,
        &[Salvaged::Left(
            SessionId::new(1),
            Vec::new(),
            Box::new(held),
        )],
        &dates(),
    );
    assert_eq!(shown.status, Status::NeedsYou);
    assert_eq!(
        shown.detail,
        ["journal-000000: couldn't delete it (permission denied); all its audio is published"]
    );
}

/// What Home says of a session salvage held files in, as `beside` holds
/// them: why a run that stops stopped, then each held file.
fn held_detail(beside: crate::library::held::Beside) -> Vec<String> {
    let stopped = beside
        .stops()
        .then(|| format!("salvage failed: {}", crate::library::held::STOPPED));
    stopped
        .into_iter()
        .chain(beside.held_at_start().into_iter().map(str::to_owned))
        .collect()
}

/// The session `held` holds as Home shows it after startup salvage, read
/// from the fake disk as salvage left it.
fn shown_after_salvage(held: &crate::library::held::Held) -> Session {
    // Salvage first: the listing reads the disk as salvage left it.
    let salvaged = held.salvaged();
    let listed = Listed {
        id: SessionId::new(1),
        title: Some("Joinery · dovetails by hand".into()),
        started_at: None,
        recorded: None,
        needs: held.needs(),
    };
    session(listed, &[salvaged], &dates())
}

/// Home names each file salvage holds once, with its cause, however the
/// failures combine, even when salvage stopped on an error, and the
/// session needs the user.
#[test]
fn home_names_each_held_file_once_across_combined_failures() {
    use crate::library::held::{Beside, Held};
    for beside in Beside::ALL {
        let shown = shown_after_salvage(&Held::new(beside));
        assert_eq!(
            (shown.status, shown.detail),
            (Status::NeedsYou, held_detail(beside)),
            "{beside:?}"
        );
    }
}

/// Drawn at 80 columns, Home's detail for each combined failure names
/// every held file with its cause in full: each from a row of its own, the
/// rest of a long one on the rows after it.
#[test]
fn home_draws_each_held_file_in_full_at_80_columns() {
    use crate::library::held::{Beside, Held};
    for beside in Beside::ALL {
        let mut home = Home::new(
            vec![shown_after_salvage(&Held::new(beside))],
            "",
            Theme::default(),
        );
        let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
        terminal.draw(|frame| home.draw(frame)).unwrap();
        let buf = terminal.backend().buffer();
        // The detail starts under the session's row (13); the frame's
        // bottom border ends the list.
        let rows: Vec<String> = (13..23)
            .map(|y| (1..79).map(|x| buf[(x, y)].symbol()).collect::<String>())
            .map(|row| row.trim_end().to_owned())
            .filter(|row| !row.is_empty())
            .collect();
        // Items start at column 5 and the rows they wrap onto at 7.
        let mut drawn: Vec<String> = Vec::new();
        for row in &rows {
            match (row.strip_prefix("       "), drawn.last_mut()) {
                (Some(more), Some(item)) => {
                    item.push(' ');
                    item.push_str(more);
                }
                _ => drawn.push(row.trim_start().to_owned()),
            }
        }
        assert_eq!(drawn, held_detail(beside), "{beside:?}: {rows:#?}");
    }
}

/// A session salvage recovered whole but for a segment temp file it
/// couldn't remove is ready, with nothing lost, and names the temp file
/// with its cause.
#[test]
fn home_names_a_kept_temp_when_it_is_all_salvage_held() {
    use crate::library::held::Held;
    let shown = shown_after_salvage(&Held::only_a_kept_temp());
    assert_eq!(
        (shown.status, shown.detail),
        (
            Status::Ready,
            vec![
                "recovered after a crash · nothing lost".to_owned(),
                "seg-t5-000000000000.flac.tmp: couldn't remove the temporary file \
                 (permission denied)"
                    .to_owned(),
            ]
        )
    );
}

/// A salvage that failed after keeping a temp file names it once nothing
/// is left to save, and the session is ready.
#[test]
fn home_names_a_failed_salvages_kept_temp_once_nothing_is_left() {
    use crate::library::held::Held;
    let salvaged = Held::a_kept_temp_and_a_stop().salvaged();
    assert!(matches!(salvaged, Salvaged::Failed(..)), "{salvaged:?}");
    // A later salvage published the rest: the listing finds nothing.
    let listed = Listed {
        id: SessionId::new(1),
        title: None,
        started_at: None,
        recorded: None,
        needs: Needs::Nothing,
    };
    let shown = session(listed, &[salvaged], &dates());
    assert_eq!(
        (shown.status, shown.detail),
        (
            Status::Ready,
            vec![
                "seg-t5-000000000000.flac.tmp: couldn't remove the temporary file \
                 (permission denied)"
                    .to_owned()
            ]
        )
    );
}

#[test]
fn each_session_shows_what_salvage_found() {
    let listed = |needs| Listed {
        id: SessionId::new(4),
        title: None,
        started_at: None,
        recorded: Some(Duration::from_secs(60)),
        needs,
    };
    let shown = |needs, salvaged: &[Salvaged]| {
        let s = session(listed(needs), salvaged, &dates());
        (s.status, s.detail)
    };
    let id = SessionId::new(4);
    let other = SessionId::new(5);
    assert_eq!(shown(Needs::Nothing, &[]), (Status::Ready, Vec::new()));
    assert_eq!(
        shown(Needs::Nothing, &[Salvaged::Done(id, Vec::new())]),
        (
            Status::Ready,
            vec!["recovered after a crash · nothing lost".to_owned()]
        )
    );
    // A journal set aside as damaged: recovered, but not "nothing lost".
    let aside = vec![PathBuf::from("journal-000003.unreadable")];
    assert_eq!(
        shown(Needs::Nothing, &[Salvaged::Left(id, aside, Box::default())]),
        (Status::Ready, vec!["recovered after a crash".to_owned()])
    );
    // Another session's salvage says nothing about this one.
    assert_eq!(
        shown(Needs::Nothing, &[Salvaged::Done(other, Vec::new())]),
        (Status::Ready, Vec::new())
    );
    // Salvage at start failed, and its journals are still there: its
    // error says why.
    assert_eq!(
        shown(
            Needs::Attention("audio still to save".into()),
            &[Salvaged::Failed(id, "disk".into(), Box::default())]
        ),
        (Status::NeedsYou, vec!["salvage failed: disk".to_owned()])
    );
    // A later salvage (a recording's start) left nothing to save: the old
    // failure isn't shown.
    assert_eq!(
        shown(
            Needs::Nothing,
            &[Salvaged::Failed(id, "disk".into(), Box::default())]
        ),
        (Status::Ready, Vec::new())
    );
    assert_eq!(
        shown(
            Needs::Attention("why".into()),
            &[Salvaged::Done(id, Vec::new())]
        ),
        (Status::NeedsYou, vec!["why".to_owned()])
    );
    assert_eq!(
        shown(Needs::InUse, &[]),
        (Status::Processing, vec!["being recorded".to_owned()])
    );
    let untitled = session(listed(Needs::Nothing), &[], &dates());
    assert_eq!(untitled.title, "session 4");
    assert_eq!(untitled.date, None);
    assert_eq!(untitled.duration, Some(Duration::from_secs(60)));
}

#[test]
fn the_engines_are_named_when_there_are_any() {
    let mut args = RecordArgs {
        data: PathBuf::from("/d"),
        start: Command::Stop,
        models: None,
        tone: false,
        latency_log: None,
        fake_engine: false,
        choice: None,
    };
    assert_eq!(engines(&args, Decider::Local, None), "no live text");
    args.models = Some((PathBuf::from("p"), PathBuf::from("v")));
    assert_eq!(engines(&args, Decider::Local, None), "parakeet");
    // A cloud decider is named, marked ☁, so `R` never sends it unmarked.
    assert_eq!(engines(&args, Decider::Claude, None), "parakeet → claude ☁");
    assert_eq!(engines(&args, Decider::Codex, None), "parakeet → codex ☁");
}

/// The endpoint is marked ☁ on Home unless Home showed it on this
/// machine; one Home showed none of gives way to the local decider, as
/// `R` keeps it.
#[test]
fn the_endpoint_is_marked_unless_it_is_on_this_machine() {
    let args = RecordArgs {
        data: PathBuf::from("/d"),
        start: Command::Stop,
        models: Some((PathBuf::from("p"), PathBuf::from("v"))),
        tone: false,
        latency_log: None,
        fake_engine: false,
        choice: None,
    };
    let at = |place| engines::Shown {
        address: "http://h:80".to_owned(),
        place,
    };
    let (here, elsewhere) = (at(Place::Local), at(Place::Cloud));
    assert_eq!(engines(&args, Decider::Endpoint, Some(&here)), "parakeet");
    assert_eq!(
        engines(&args, Decider::Endpoint, Some(&elsewhere)),
        "parakeet → endpoint ☁"
    );
    // None shown: `R` keeps the local decider, so nothing is marked.
    assert_eq!(engines(&args, Decider::Endpoint, None), "parakeet");
    // Where the endpoint runs says nothing about Claude.
    assert_eq!(
        engines(&args, Decider::Claude, Some(&here)),
        "parakeet → claude ☁"
    );
}

/// `R` asks the decider Home showed, not one another nota kept since:
/// a re-read choice of Claude, with Home showing the local decider, keeps
/// its subject and asks the local decider.
#[test]
fn r_asks_the_decider_home_showed() {
    let pharmacy = crate::pack::glossary(
        "amlodipine",
        &crate::pack::GlossaryAbout {
            name: "pharmacy".to_owned(),
            version: "1".to_owned(),
            language: "en".to_owned(),
            author: "a tester".to_owned(),
        },
    )
    .unwrap();
    let packs = vec![crate::choice::ChosenPack::of(&pharmacy)];
    let reread = SessionChoice {
        packs: packs.clone(),
        decider: Decider::Claude,
        endpoint: None,
    };
    assert_eq!(
        repeat_choice(reread, Decider::Local),
        SessionChoice {
            packs,
            decider: Decider::Local,
            endpoint: None,
        }
    );
}

/// A re-read choice of the endpoint, with Home showing Claude, asks Claude
/// and keeps no endpoint address, which only the endpoint uses.
#[test]
fn r_drops_the_endpoint_home_did_not_show() {
    let reread = SessionChoice {
        packs: Vec::new(),
        decider: Decider::Endpoint,
        endpoint: Some("http://h:80".to_owned()),
    };
    assert_eq!(
        repeat_choice(reread, Decider::Claude),
        SessionChoice {
            packs: Vec::new(),
            decider: Decider::Claude,
            endpoint: None,
        }
    );
}

#[test]
fn dates_read_today_then_day_and_month_then_month_and_year() {
    let dates = dates();
    let at = |s| WallTime::from_unix_seconds(s).unwrap();
    assert_eq!(dates.label(at(day(3))).as_deref(), Some("today"));
    assert_eq!(dates.label(at(day(2))).as_deref(), Some("2 Oct"));
    // 2025-12-31 23:00 UTC: last year.
    assert_eq!(dates.label(at(1_767_222_000)).as_deref(), Some("Dec 2025"));
    // The local time zone decides the day: 23:30 UTC on 2 Oct is 3 Oct
    // in Sydney (UTC+10), so today there.
    let sydney = Dates {
        now: dates.now,
        zone: TimeZone::fixed(jiff::tz::offset(10)),
    };
    let late = at(day(2) + 14 * 3_600 + 1_800);
    assert_eq!(dates.label(late).as_deref(), Some("2 Oct"));
    assert_eq!(sydney.label(late).as_deref(), Some("today"));
    // Without now, nothing is today.
    let unknown = Dates {
        now: None,
        zone: TimeZone::UTC,
    };
    assert_eq!(unknown.label(at(day(3))).as_deref(), Some("3 Oct"));
}

/// A listing of `library` in UTC, timed by `clock`, with the calendar's
/// time read from `wall` (UTC seconds).
fn listing_of<'a>(
    library: &'a Library,
    clock: &Arc<FakeClock>,
    wall: &Arc<AtomicI64>,
) -> Listing<'a> {
    let wall = Arc::clone(wall);
    Listing {
        library,
        salvaged: &[],
        zone: || TimeZone::UTC,
        clock: Arc::clone(clock) as Arc<dyn Clock>,
        wall: Box::new(move || WallTime::from_unix_seconds(wall.load(Ordering::SeqCst))),
        room: Box::new(|| false),
        listed_at: None,
        said: None,
    }
}

fn date_of(home: &Home, id: u64) -> Option<String> {
    let session = home.sessions().iter().find(|s| s.id == id).unwrap();
    session.date.clone()
}

/// A Home left open past midnight words yesterday's session as its date
/// as soon as the date changes, without waiting for the next listing.
#[test]
fn home_open_past_midnight_dates_yesterday() {
    let tmp = TestDir::new("midnight");
    let library = library_of_three(&tmp.0);
    let clock = Arc::new(FakeClock::new(SessionTime::ZERO));
    // 23:59:58 UTC on 3 Oct.
    let wall = Arc::new(AtomicI64::new(day(3) + 15 * 3_600 - 2));
    let mut listing = listing_of(&library, &clock, &wall);
    let mut home = Home::new(listing.sessions().unwrap(), "parakeet", Theme::no_color());
    assert_eq!(date_of(&home, 3).as_deref(), Some("today"));
    // A second later, still the same day: nothing is listed again, so a
    // journal left meanwhile doesn't show yet.
    leave_journal(&tmp.0, 1);
    wall.fetch_add(1, Ordering::SeqCst);
    clock.advance(Duration::from_secs(1));
    listing.refresh(&mut home);
    assert_eq!(date_of(&home, 3).as_deref(), Some("today"));
    assert!(home.sessions().iter().all(|s| s.status == Status::Ready));
    // Past midnight, well within the interval: listed again.
    wall.fetch_add(2, Ordering::SeqCst);
    clock.advance(Duration::from_secs(2));
    listing.refresh(&mut home);
    assert_eq!(date_of(&home, 3).as_deref(), Some("3 Oct"));
    assert_eq!(date_of(&home, 2).as_deref(), Some("2 Oct"));
    assert_eq!(home.sessions()[0].status, Status::NeedsYou);
}

/// A session's `!` clears on Home once its journal is gone, at the next
/// listing, and the selection stays on the session it was on though the
/// order changes.
#[test]
fn home_shows_a_status_change_without_leaving() {
    let tmp = TestDir::new("relist");
    let library = library_of_three(&tmp.0);
    leave_journal(&tmp.0, 1);
    let clock = Arc::new(FakeClock::new(SessionTime::ZERO));
    let wall = Arc::new(AtomicI64::new(day(3)));
    let mut listing = listing_of(&library, &clock, &wall);
    let mut home = Home::new(listing.sessions().unwrap(), "parakeet", Theme::no_color());
    let ids = |home: &Home| home.sessions().iter().map(|s| s.id).collect::<Vec<_>>();
    assert_eq!(ids(&home), [1, 3, 2]);
    home.handle_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
    home.handle_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
    assert_eq!(home.selected(), Some(2));

    remove_journal(&tmp.0, 1);
    // Before the interval: not listed again, so still `!`.
    clock.advance(RELIST.checked_sub(Duration::from_millis(1)).unwrap());
    listing.refresh(&mut home);
    assert_eq!(home.sessions()[0].status, Status::NeedsYou);
    clock.advance(Duration::from_millis(1));
    listing.refresh(&mut home);
    assert_eq!(ids(&home), [3, 2, 1]);
    assert!(home.sessions().iter().all(|s| s.status == Status::Ready));
    assert_eq!(home.selected(), Some(2));

    let mut terminal = Terminal::new(TestBackend::new(62, 20)).unwrap();
    terminal.draw(|frame| home.draw(frame)).unwrap();
    assert!(
        row(&terminal, 0).ends_with(" ✓ ready ─╮"),
        "{}",
        row(&terminal, 0)
    );
}

/// If listing fails while Home is open, Home keeps its list and says so
/// once, and the next listing that works replaces it.
#[test]
fn a_failed_listing_keeps_the_list_and_says_so_once() {
    let tmp = TestDir::new("relist-fails");
    let library = library_of_three(&tmp.0);
    let clock = Arc::new(FakeClock::new(SessionTime::ZERO));
    let wall = Arc::new(AtomicI64::new(day(3)));
    let mut listing = listing_of(&library, &clock, &wall);
    let mut home = Home::new(listing.sessions().unwrap(), "parakeet", Theme::no_color());
    let sessions = tmp.0.join("sessions");
    let aside = tmp.0.join("sessions-aside");
    rename(&sessions, &aside);
    // Where the sessions were, a file: listing it fails.
    write_file(&sessions);
    let mut terminal = Terminal::new(TestBackend::new(62, 20)).unwrap();
    let notice = |terminal: &mut Terminal<TestBackend>, home: &mut Home| {
        terminal.draw(|frame| home.draw(frame)).unwrap();
        row(terminal, 10)
    };
    clock.advance(RELIST);
    listing.refresh(&mut home);
    assert_eq!(home.sessions().len(), 3);
    assert!(
        notice(&mut terminal, &mut home).contains("the sessions couldn't be listed"),
        "{}",
        notice(&mut terminal, &mut home)
    );
    // Seen, then the next failure says nothing more.
    home.handle_key(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::NONE));
    clock.advance(RELIST);
    listing.refresh(&mut home);
    assert!(!notice(&mut terminal, &mut home).contains("couldn't be listed"));
    assert_eq!(home.sessions().len(), 3);
    // Back again: listed, with what changed meanwhile.
    remove_file(&sessions);
    rename(&aside, &sessions);
    leave_journal(&tmp.0, 2);
    clock.advance(RELIST);
    listing.refresh(&mut home);
    assert_eq!(home.sessions()[0].id, 2);
    assert_eq!(home.sessions()[0].status, Status::NeedsYou);
    // A failure after that is said again.
    rename(&sessions, &aside);
    write_file(&sessions);
    clock.advance(RELIST);
    listing.refresh(&mut home);
    assert!(notice(&mut terminal, &mut home).contains("couldn't be listed"));
}

/// A listing that fails just after midnight waits the interval before
/// trying again, like any other failure, rather than at every draw.
#[test]
fn a_failed_listing_after_midnight_waits_to_try_again() {
    let tmp = TestDir::new("midnight-fails");
    let library = library_of_three(&tmp.0);
    let clock = Arc::new(FakeClock::new(SessionTime::ZERO));
    // 23:59:59 UTC on 3 Oct.
    let wall = Arc::new(AtomicI64::new(day(3) + 15 * 3_600 - 1));
    let mut listing = listing_of(&library, &clock, &wall);
    let mut home = Home::new(listing.sessions().unwrap(), "parakeet", Theme::no_color());
    let sessions = tmp.0.join("sessions");
    let aside = tmp.0.join("sessions-aside");
    rename(&sessions, &aside);
    write_file(&sessions);
    wall.fetch_add(2, Ordering::SeqCst);
    listing.refresh(&mut home);
    assert_eq!(date_of(&home, 3).as_deref(), Some("today"));
    // Listing works again, but the interval since the failure hasn't
    // passed: nothing is listed.
    remove_file(&sessions);
    rename(&aside, &sessions);
    clock.advance(RELIST.checked_sub(Duration::from_millis(1)).unwrap());
    listing.refresh(&mut home);
    assert_eq!(date_of(&home, 3).as_deref(), Some("today"));
    clock.advance(Duration::from_millis(1));
    listing.refresh(&mut home);
    assert_eq!(date_of(&home, 3).as_deref(), Some("3 Oct"));
}

/// A failed listing doesn't replace a problem Home already shows, and the
/// notice it gives is taken back once a listing works.
#[test]
fn a_listing_notice_leaves_another_and_goes_once_listing_works() {
    let tmp = TestDir::new("relist-notice");
    let library = library_of_three(&tmp.0);
    let clock = Arc::new(FakeClock::new(SessionTime::ZERO));
    let wall = Arc::new(AtomicI64::new(day(3)));
    let mut listing = listing_of(&library, &clock, &wall);
    let mut home = Home::new(listing.sessions().unwrap(), "parakeet", Theme::no_color());
    home.set_notice(Some("the recording failed: no mic".into()));
    let sessions = tmp.0.join("sessions");
    let aside = tmp.0.join("sessions-aside");
    rename(&sessions, &aside);
    write_file(&sessions);
    clock.advance(RELIST);
    listing.refresh(&mut home);
    assert_eq!(home.notice(), Some("the recording failed: no mic"));
    // Once that's dismissed, the next failure says so.
    let mut terminal = Terminal::new(TestBackend::new(62, 20)).unwrap();
    terminal.draw(|frame| home.draw(frame)).unwrap();
    home.handle_key(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::NONE));
    clock.advance(RELIST);
    listing.refresh(&mut home);
    let failed = home.notice().unwrap();
    assert!(
        failed.starts_with("the sessions couldn't be listed: "),
        "{failed}"
    );
    // Listing works again: the notice goes, unread or not.
    remove_file(&sessions);
    rename(&aside, &sessions);
    clock.advance(RELIST);
    listing.refresh(&mut home);
    assert_eq!(home.notice(), None);
}

/// Removes the journal [`leave_journal`] left.
#[expect(clippy::disallowed_methods, reason = "test scaffolding")]
fn remove_journal(dir: &Path, id: u64) {
    let name = nota_recorder::journal::JournalId::new(1).file_name();
    let audio = dir.join("sessions").join(id.to_string()).join("audio");
    std::fs::remove_file(audio.join(name)).unwrap();
}

#[expect(clippy::disallowed_methods, reason = "test scaffolding")]
fn rename(from: &Path, to: &Path) {
    std::fs::rename(from, to).unwrap();
}

#[expect(clippy::disallowed_methods, reason = "test scaffolding")]
fn write_file(path: &Path) {
    std::fs::write(path, b"").unwrap();
}

#[expect(clippy::disallowed_methods, reason = "test scaffolding")]
fn remove_file(path: &Path) {
    std::fs::remove_file(path).unwrap();
}

/// A stopped session's final pass and the page listing it.
fn stopped_job(library: &Library) -> nota_store::Job {
    let id = SessionId::new(3);
    library
        .db()
        .with(|db| db.finish_recording(id, None))
        .unwrap();
    library
        .db()
        .with(|db| db.session_jobs(id))
        .unwrap()
        .remove(0)
}

/// Session 3 as Home lists it after its job changes.
fn shown_job(library: &Library) -> Session {
    let clock = Arc::new(FakeClock::new(SessionTime::ZERO));
    let wall = Arc::new(AtomicI64::new(day(3)));
    listing_of(library, &clock, &wall)
        .sessions()
        .unwrap()
        .into_iter()
        .find(|s| s.id == 3)
        .unwrap()
}

/// A session's processing status comes before what salvage said of it,
/// which stays: a kept temp file is still named.
#[test]
fn a_processing_status_keeps_what_salvage_said() {
    let tmp = TestDir::new("job-after-salvage");
    let library = library_of_three(&tmp.0);
    stopped_job(&library);
    let jobs = library.db().with(|db| db.jobs()).unwrap();
    let recovered = vec![
        "recovered after a crash · nothing lost".to_owned(),
        "seg-t5-000000000000.flac.tmp: couldn't remove the temporary file".to_owned(),
    ];
    let mut shown = shown_job(&library);
    shown.detail.clone_from(&recovered);
    shown.status = Status::Ready;
    job_status(&mut shown, &jobs, |_| None);
    let mut expected = vec!["final transcript queued or running".to_owned()];
    expected.extend(recovered);
    assert_eq!((shown.status, shown.detail), (Status::Processing, expected));
}

/// A queued final pass shows that the session is still being processed.
#[test]
fn home_shows_waiting_job() {
    let tmp = TestDir::new("job-waiting");
    let library = library_of_three(&tmp.0);
    // Stopping queues the pass without starting it.
    stopped_job(&library);
    assert_eq!(shown_job(&library).status, Status::Processing);
}

/// A running final pass keeps the session marked as processing.
#[test]
fn home_shows_running_job() {
    let tmp = TestDir::new("job-running");
    let library = library_of_three(&tmp.0);
    let job = stopped_job(&library);
    // Starting the queued pass must not make the session ready.
    library.db().with(|db| db.start_job(job.id)).unwrap();
    assert_eq!(shown_job(&library).status, Status::Processing);
}

/// A failed final pass shows its reason under the session.
#[test]
fn home_shows_failed_job_reason() {
    let tmp = TestDir::new("job-failed");
    let library = library_of_three(&tmp.0);
    let job = stopped_job(&library);
    // The stored reason is shown with the failed state.
    library
        .db()
        .with(|db| db.end_job(job.id, &nota_store::JobEnd::Failed("broken".into())))
        .unwrap();
    let shown = shown_job(&library);
    assert_eq!(shown.status, Status::NeedsYou);
    assert_eq!(shown.detail, ["processing failed: broken"]);
}

/// A finished final pass leaves the hotword pass and then clean-up to
/// run; once clean-up is done, or waits for a decider nothing else needs,
/// the session is ready.
#[test]
fn home_shows_done_job() {
    let tmp = TestDir::new("job-done");
    let library = library_of_three(&tmp.0);
    let job = stopped_job(&library);
    let end = |id, end: nota_store::JobEnd| {
        library.db().with(|db| db.end_job(id, &end)).unwrap();
    };
    end(job.id, nota_store::JobEnd::Done);
    let mut jobs = library
        .db()
        .with(|db| db.session_jobs(SessionId::new(3)))
        .unwrap();
    let clean_up = jobs.remove(2);
    let hotword = jobs.remove(1);
    assert_eq!(
        (hotword.kind, clean_up.kind),
        (JobKind::HotwordPass, JobKind::CleanUp)
    );
    // The hotword pass comes next, and shows as the work going on.
    let shown = shown_job(&library);
    assert_eq!(
        (shown.status, shown.detail),
        (
            Status::Processing,
            vec!["terms heard again queued or running".to_owned()]
        )
    );
    end(hotword.id, nota_store::JobEnd::Done);
    let shown = shown_job(&library);
    assert_eq!(
        (shown.status, shown.detail),
        (
            Status::Processing,
            vec!["term fixes queued or running".to_owned()]
        )
    );
    end(
        clean_up.id,
        nota_store::JobEnd::Waiting(Some(Wait::Decider)),
    );
    let shown = shown_job(&library);
    assert_eq!(
        (shown.status, shown.detail),
        (
            Status::Ready,
            vec!["term fixes wait for a decider".to_owned()]
        )
    );
    end(clean_up.id, nota_store::JobEnd::Done);
    let shown = shown_job(&library);
    assert_eq!(
        (shown.status, shown.detail),
        (Status::Ready, Vec::<String>::new())
    );
}

/// Entering Home reads a changed session before the usual interval passes.
#[test]
fn entering_home_lists_before_the_interval() {
    let tmp = TestDir::new("enter-home-relist");
    let library = library_of_three(&tmp.0);
    let clock = Arc::new(FakeClock::new(SessionTime::ZERO));
    let wall = Arc::new(AtomicI64::new(day(3)));
    let mut listing = listing_of(&library, &clock, &wall);
    let mut home = Home::new(listing.sessions().unwrap(), "parakeet", Theme::no_color());
    // A remaining journal changes the status without advancing the clock.
    leave_journal(&tmp.0, 1);
    listing.relist(&mut home);
    assert_eq!(home.sessions()[0].id, 1);
    assert_eq!(home.sessions()[0].status, Status::NeedsYou);
}

/// A read before a new recording keeps the listed sessions if it fails.
#[test]
fn a_failed_relist_before_recording_keeps_home() {
    let tmp = TestDir::new("before-recording-relist-fails");
    let library = library_of_three(&tmp.0);
    let clock = Arc::new(FakeClock::new(SessionTime::ZERO));
    let wall = Arc::new(AtomicI64::new(day(3)));
    let mut listing = listing_of(&library, &clock, &wall);
    let mut home = Home::new(listing.sessions().unwrap(), "parakeet", Theme::no_color());
    let listed = home.sessions().to_vec();
    // Replacing the directory with a file makes the next read fail.
    let sessions = tmp.0.join("sessions");
    rename(&sessions, &tmp.0.join("sessions-aside"));
    write_file(&sessions);
    listing.relist(&mut home);
    assert_eq!(home.sessions(), listed);
    assert!(home.notice().unwrap().contains("couldn't be listed"));
}

/// A recording's default title is the local date and time, as Setup shows
/// it, and plain `Recording` where the calendar's time can't be read.
#[test]
fn the_default_title_is_the_local_date_and_time() {
    // 2026-10-03 09:00 in UTC, and 19:00 in Sydney.
    assert_eq!(dates().title(), "3 Oct, 09:00");
    let sydney = Dates {
        zone: TimeZone::get("Australia/Sydney").unwrap(),
        ..dates()
    };
    assert_eq!(sydney.title(), "3 Oct, 19:00");
    let unknown = Dates {
        now: None,
        ..dates()
    };
    assert_eq!(unknown.title(), "Recording");
}

/// Session 3 stopped on a full disk: its jobs wait for space and, if
/// `told`, its timeline has the full disk's warning.
fn stopped_on_a_full_disk(library: &Library, told: bool) {
    let id = SessionId::new(3);
    if told {
        let full = nota_store::TimelineEvent {
            at: SessionTime::from_nanos(4_368_000_000_000),
            track: None,
            happened: Happened::Raised(Cause::DiskFull),
        };
        library.db().with(|db| db.add_event(id, &full)).unwrap();
    }
    library
        .db()
        .with(|db| db.finish_recording(id, Some(Wait::Space)))
        .unwrap();
}

/// Acceptance (GAI-426): Home shows a session a full disk stopped as
/// needing you, stopped early, until there's space to process it.
#[test]
fn home_shows_a_session_a_full_disk_stopped_as_stopped_early() {
    let tmp = TestDir::new("stopped-early");
    let library = library_of_three(&tmp.0);
    stopped_on_a_full_disk(&library, true);
    let shown = shown_job(&library);
    assert_eq!(shown.status, Status::NeedsYou);
    assert_eq!(
        shown.detail,
        ["stopped early: disk full · free space to finish"]
    );
}

/// Jobs waiting for space with no full disk on the timeline (a job that
/// ran out of it) need space too, without saying the recording stopped.
#[test]
fn home_shows_jobs_waiting_for_space_without_a_full_disk_stop() {
    let tmp = TestDir::new("waits-for-space");
    let library = library_of_three(&tmp.0);
    stopped_on_a_full_disk(&library, false);
    let shown = shown_job(&library);
    assert_eq!(shown.status, Status::NeedsYou);
    assert_eq!(shown.detail, ["the disk is full · free space to finish"]);
}

/// Once there's space, jobs that still wait (for an engine, say) show as
/// processing, as before: freeing space is no longer what they need.
#[test]
fn home_stops_asking_for_space_once_there_is_some() {
    let tmp = TestDir::new("space-back");
    let library = library_of_three(&tmp.0);
    stopped_on_a_full_disk(&library, true);
    let clock = Arc::new(FakeClock::new(SessionTime::ZERO));
    let wall = Arc::new(AtomicI64::new(day(3)));
    let mut listing = listing_of(&library, &clock, &wall);
    listing.room = Box::new(|| true);
    let shown = listing
        .sessions()
        .unwrap()
        .into_iter()
        .find(|s| s.id == 3)
        .unwrap();
    assert_eq!(shown.status, Status::Processing);
}

/// A Recording screen a full disk stopped.
fn stopped_screen() -> Recording {
    let at = SessionTime::from_nanos(4_368_000_000_000);
    let clock: Arc<dyn Clock> = Arc::new(FakeClock::new(at));
    let mut screen = Recording::new("Workshop".into(), "mic".into(), clock, Theme::no_color());
    screen.update(nota_core::recorder::Event::Warning(
        nota_core::recorder::Warning {
            cause: Cause::DiskFull,
            track: None,
            at,
            state: nota_core::recorder::WarningState::Raised,
        },
    ));
    screen
}

fn enter() -> Event {
    Event::Key {
        key: KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
        at: SessionTime::ZERO,
    }
}

/// Acceptance (GAI-426): `⏎` on the stopped screen goes Home.
#[test]
fn enter_on_the_stopped_screen_goes_home() {
    // Other tests' signals don't reach this one's listener.
    #[cfg(unix)]
    let _turn = crate::record::RAISING
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    let quit = QuitSignals::listen().unwrap();
    let mut terminal = Terminal::new(TestBackend::new(62, 20)).unwrap();
    let (ui, events) = mpsc::channel();
    ui.send(enter()).unwrap();
    let left = wait_stopped(&mut terminal, &mut stopped_screen(), (ui, &events), &quit);
    assert_eq!(left, Left::Home);
    let shown = format!("{}", terminal.backend());
    assert!(shown.contains("■ stopped · disk full"), "{shown}");
}

/// Sends `⏎` to `ui` 5 s from now, unless `done` is sent first, and says
/// whether it had to: a wait that misses what a test sends it then ends,
/// so the test fails rather than hangs. Before that, if `raise`, raises
/// SIGHUP once the wait has had time to begin.
#[cfg(unix)]
fn enter_later(ui: Sender<Event>, raise: bool) -> (std::thread::JoinHandle<bool>, Sender<()>) {
    let (done, finished) = mpsc::channel::<()>();
    let thread = std::thread::spawn(move || {
        if raise {
            if finished.recv_timeout(Duration::from_millis(200)).is_ok() {
                return false;
            }
            signal_hook::low_level::raise(signal_hook::consts::SIGHUP).unwrap();
        }
        let missed = finished.recv_timeout(Duration::from_secs(5)).is_err();
        if missed {
            let _ = ui.send(enter());
        }
        missed
    });
    (thread, done)
}

/// Acceptance (GAI-426): a signal while the stopped screen waits ends the
/// wait, and nota closes.
#[cfg(unix)]
#[test]
fn a_signal_while_the_stopped_screen_waits_closes_nota() {
    // Other tests' signals don't reach this one's listener.
    #[cfg(unix)]
    let _turn = crate::record::RAISING
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    let quit = QuitSignals::listen().unwrap();
    let mut terminal = Terminal::new(TestBackend::new(62, 20)).unwrap();
    let (ui, events) = mpsc::channel();
    let (raising, done) = enter_later(ui.clone(), true);
    let left = wait_stopped(&mut terminal, &mut stopped_screen(), (ui, &events), &quit);
    let _ = done.send(());
    assert!(!raising.join().unwrap(), "the signal didn't end the wait");
    assert_eq!(left, Left::Quit);
}

/// A signal that came before the stopped screen ends it at once.
#[cfg(unix)]
#[test]
fn a_signal_before_the_stopped_screen_closes_nota_at_once() {
    // Other tests' signals don't reach this one's listener.
    #[cfg(unix)]
    let _turn = crate::record::RAISING
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    let quit = QuitSignals::listen().unwrap();
    signal_hook::low_level::raise(signal_hook::consts::SIGHUP).unwrap();
    for _ in 0..500 {
        if quit.asked() {
            break;
        }
        let (_keep, never) = mpsc::channel::<()>();
        let _ = never.recv_timeout(Duration::from_millis(10));
    }
    let mut terminal = Terminal::new(TestBackend::new(62, 20)).unwrap();
    let (ui, events) = mpsc::channel();
    let (later, done) = enter_later(ui.clone(), false);
    let left = wait_stopped(&mut terminal, &mut stopped_screen(), (ui, &events), &quit);
    let _ = done.send(());
    assert!(!later.join().unwrap(), "the signal didn't end the wait");
    assert_eq!(left, Left::Quit);
}

/// Acceptance (GAI-426): a recording a full disk stopped comes back with
/// its screen to show stopped, not for Processing; any other goes on to
/// Processing.
#[test]
fn a_full_disk_stop_is_shown_stopped_rather_than_processed() {
    let id = SessionId::new(4);
    let recorded = |stopped| {
        let outcome = crate::record::Outcome::new(id, PathBuf::from("/s/4"));
        let back = Returned {
            screen: (),
            stopped,
        };
        recorded_result(Ok((outcome, Some(back))), &mut Vec::new())
    };
    assert!(matches!(
        recorded(Some(stopped_screen())),
        Recorded::Stopped((), _)
    ));
    assert!(matches!(recorded(None), Recorded::Back((), back) if back == id));
}

/// A key pressed with nothing held.
fn key(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::NONE)
}

/// Acceptance: `⏎` on a session Home lists as ready opens Review, headed
/// as Home lists it, and Review's `esc` goes back Home; one still
/// processing opens on Processing instead.
#[test]
fn enter_opens_review_and_esc_goes_home() {
    let tmp = TestDir::new("open-review");
    let library = library_of_three(&tmp.0);
    // Session 3's final pass is queued, so it's still processing.
    stopped_job(&library);
    let clock = Arc::new(FakeClock::new(SessionTime::ZERO));
    let wall = Arc::new(AtomicI64::new(day(3)));
    let mut home = Home::new(
        listing_of(&library, &clock, &wall).sessions().unwrap(),
        "parakeet",
        Theme::no_color(),
    );
    let mut terminal = Terminal::new(TestBackend::new(62, 20)).unwrap();
    terminal.draw(|frame| home.draw(frame)).unwrap();
    let open = home.handle_key(key(KeyCode::Enter)).unwrap();
    assert_eq!(
        from_home(open, home.sessions()),
        (Next::Home, Some(Open::Processing(SessionId::new(3))))
    );
    home.handle_key(key(KeyCode::Down));
    let open = home.handle_key(key(KeyCode::Enter)).unwrap();
    let header = ReviewHeader {
        title: "Turning".into(),
        date: Some("2 Oct".into()),
        duration: Some(Duration::from_secs(120)),
    };
    assert_eq!(
        from_home(open, home.sessions()),
        (
            Next::Home,
            Some(Open::Review(SessionId::new(2), header.clone()))
        )
    );
    let mut review = nota_tui::Review::new(header, Theme::no_color());
    assert_eq!(
        review.key(key(KeyCode::Esc)),
        Some(nota_tui::ReviewAction::Home)
    );
    // Nothing is opened after it, so Home shows next.
    assert_eq!(from_review(review::Left::Home), Next::Home);
    assert_eq!(from_review(review::Left::Quit), Next::Quit);
}

/// Processing's `⏎` opens the session's Review, headed by its number when
/// Home doesn't list it yet.
#[test]
fn enter_on_processing_opens_review() {
    let id = SessionId::new(7);
    assert_eq!(
        from_processing(ProcessingAction::Review, id, &[]),
        (
            Next::Home,
            Some(Open::Review(
                id,
                ReviewHeader {
                    title: "session 7".into(),
                    ..ReviewHeader::default()
                }
            ))
        )
    );
    assert_eq!(
        from_processing(ProcessingAction::Home, id, &[]),
        (Next::Home, None)
    );
}

/// Marks the process running the child test below. Only on Linux: there
/// the settings are found through `XDG_CONFIG_HOME`, which the parent sets;
/// macOS looks elsewhere, and off unix there is no endpoint.
#[cfg(target_os = "linux")]
const ENDPOINT_CHILD: &str = "NOTA_TEST_ENDPOINT_NOW";

/// The child of the test below, in a process whose settings name an
/// endpoint on this machine: Home shows that endpoint. Run on its own,
/// it does nothing.
#[cfg(target_os = "linux")]
#[test]
fn endpoint_now_child() {
    if std::env::var_os(ENDPOINT_CHILD).is_none() {
        return;
    }
    assert_eq!(
        endpoint_now(),
        Some(engines::Shown {
            address: "http://localhost:8080/v1".to_owned(),
            place: Place::Local,
        })
    );
}

/// The endpoint Home shows is the one the user's settings file names. The
/// settings are found through the process's environment, which a test
/// can only set for a process of its own, so this runs the check above in
/// one.
#[cfg(target_os = "linux")]
#[test]
#[expect(clippy::disallowed_methods, reason = "test scaffolding")]
fn home_shows_the_endpoint_the_settings_name() {
    let tmp = TestDir::new("endpoint-now");
    let config = tmp.0.join("config");
    std::fs::create_dir_all(config.join("nota")).unwrap();
    std::fs::write(
        config.join("nota").join("settings.toml"),
        "[endpoint]\nurl = 'http://localhost:8080/v1'\n",
    )
    .unwrap();
    let child = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "app::tests::endpoint_now_child", "--nocapture"])
        .env(ENDPOINT_CHILD, "1")
        .env("HOME", &tmp.0)
        .env("XDG_CONFIG_HOME", &config)
        .output()
        .unwrap();
    let said = String::from_utf8_lossy(&child.stdout);
    assert!(child.status.success(), "{}\n{said}", child.status);
    // Not vacuous: the child ran the check, and only it.
    assert!(said.contains("1 passed"), "{said}");
}
