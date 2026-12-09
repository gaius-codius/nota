//! Processing snapshots use invented session text.
#![cfg(test)]

use nota_tui::{
    FixCounts, Processing, ProcessingAction, ProcessingFailure, ProcessingJob, ProcessingState,
    ProcessingWait, Theme,
};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};

fn screen() -> Processing {
    let mut screen = Processing::new(
        "Woodwork workshop".into(),
        "parakeet".into(),
        Theme::default(),
    );
    screen.set_jobs(vec![
        job("Recording saved", ProcessingState::Done),
        job(
            "Final transcript",
            ProcessingState::Running { progress: 40 },
        ),
    ]);
    screen.set_transcript(vec!["Use a sharp plane on the edge of the board.".into()]);
    screen
}

fn job(name: &str, state: ProcessingState) -> ProcessingJob {
    ProcessingJob {
        name: name.into(),
        engine: "parakeet".into(),
        state,
        note: None,
        counts: None,
    }
}

fn draw(screen: &mut Processing, width: u16, height: u16) -> String {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    terminal.draw(|frame| screen.draw(frame)).unwrap();
    terminal.backend().to_string()
}

fn press(screen: &mut Processing, code: KeyCode) -> Option<ProcessingAction> {
    screen.key(KeyEvent::new(code, KeyModifiers::NONE))
}

/// A long transcript opened at its first line.
fn transcript() -> Processing {
    let mut screen = screen();
    // Enough lines to need scrolling, with a known first page.
    screen.set_transcript((0..40).map(|n| format!("Line {n}")).collect());
    press(&mut screen, KeyCode::Tab);
    draw(&mut screen, 62, 20);
    screen
}

/// A long transcript opened at its second page.
fn scrolled_transcript() -> Processing {
    let mut screen = transcript();
    // Drawing after the key fixes the position before an update.
    press(&mut screen, KeyCode::PageDown);
    draw(&mut screen, 62, 20);
    screen
}

/// The Summary view keeps the existing layout while a step runs.
#[test]
fn processing_running() {
    // Draw the same invented session as the Summary mockup.
    insta::assert_snapshot!(draw(&mut screen(), 62, 20));
}

/// Tab opens the heard transcript in the existing layout.
#[test]
fn processing_transcript() {
    let mut screen = screen();
    // Open the heard words before comparing the Transcript mockup.
    press(&mut screen, KeyCode::Tab);
    insta::assert_snapshot!(draw(&mut screen, 62, 20));
}

/// A pass waiting after its engine failed says why under its step.
#[test]
fn processing_engine_down() {
    let mut screen = screen();
    // A reason long enough to wrap, as an engine's error output can be.
    screen.set_jobs(vec![
        job("Recording saved", ProcessingState::Done),
        job(
            "Final transcript",
            ProcessingState::Waiting {
                reason: ProcessingWait::EngineDown(
                    "the transcriber stopped working: exited (exit status: 1): \
                     nota engine asr: the model file is not a model"
                        .into(),
                ),
                progress: 30,
            },
        ),
    ]);
    insta::assert_snapshot!(draw(&mut screen, 62, 20));
}

/// A pass running again after its engine failed keeps the reason in view.
#[test]
fn processing_retrying() {
    let mut screen = screen();
    // The retry has made no progress yet, so the reason still applies.
    screen.set_jobs(vec![
        job("Recording saved", ProcessingState::Done),
        job(
            "Final transcript",
            ProcessingState::Retrying {
                progress: 30,
                reason: "the transcriber stopped working: couldn't start: \
                         No such file or directory (os error 2)"
                    .into(),
            },
        ),
    ]);
    insta::assert_snapshot!(draw(&mut screen, 62, 20));
}

/// A finished step with a note shows it under the step: here, the
/// chunks term clean-up gave up on.
#[test]
fn processing_done_with_a_note() {
    let mut screen = screen();
    let mut fixing = job("Fixing terms", ProcessingState::Done);
    fixing.engine = "llama-server · qwen".into();
    // The words the app gives for chunks given up on.
    fixing.note = Some("2 chunks left unfixed: the decider kept failing on them".into());
    screen.set_jobs(vec![
        job("Recording saved", ProcessingState::Done),
        job("Final transcript", ProcessingState::Done),
        fixing,
    ]);
    insta::assert_snapshot!(draw(&mut screen, 62, 20));
}

/// Term clean-up's step, by `decider`, in `state`, with `counts` so far.
fn fixing(state: ProcessingState, counts: FixCounts) -> ProcessingJob {
    ProcessingJob {
        name: "Fixing terms".into(),
        engine: "llama-server · qwen".into(),
        state,
        note: None,
        counts: Some(counts),
    }
}

/// Six fixes, one card and three terms the hotword pass couldn't boost.
const COUNTS: FixCounts = FixCounts {
    fixed: 6,
    to_check: 1,
    not_boosted: 3,
    decider: None,
    packs: Vec::new(),
};

/// [`COUNTS`] with the decider and the session's pack named.
fn named_counts() -> FixCounts {
    FixCounts {
        decider: Some("qwen 4b".into()),
        packs: vec!["joinery".into()],
        ..COUNTS
    }
}

/// Clean-up running shows its fixes and cards so far under its step, and
/// the terms not boosted under them.
#[test]
fn processing_fixing_terms() {
    let mut screen = screen();
    // Partway through, as the counts are read between chunks.
    screen.set_jobs(vec![
        job("Recording saved", ProcessingState::Done),
        job("Final transcript", ProcessingState::Done),
        fixing(ProcessingState::Running { progress: 40 }, named_counts()),
    ]);
    insta::assert_snapshot!(draw(&mut screen, 62, 20));
}

/// Clean-up waiting for its decider says so with the reason, in place of
/// its counts, and keeps the terms not boosted.
#[test]
fn processing_waiting_for_the_decider() {
    let mut screen = screen();
    // The decider failed partway, so the wait keeps the progress made.
    screen.set_jobs(vec![
        job("Recording saved", ProcessingState::Done),
        job("Final transcript", ProcessingState::Done),
        fixing(
            ProcessingState::Waiting {
                reason: ProcessingWait::DeciderDown(
                    "the decider is unavailable: connection refused".into(),
                ),
                progress: 40,
            },
            COUNTS,
        ),
    ]);
    insta::assert_snapshot!(draw(&mut screen, 62, 20));
}

/// A decider wait with no reason says it waits for the decider, keeps
/// its progress and leaves the session processing.
#[test]
fn waiting_for_a_working_decider_says_so() {
    let mut screen = Processing::new("Test".into(), "engine".into(), Theme::no_color());
    // Nothing failed yet: no reason to show.
    screen.set_jobs(vec![fixing(
        ProcessingState::Waiting {
            reason: ProcessingWait::WorkingDecider,
            progress: 40,
        },
        FixCounts::default(),
    )]);
    let output = draw(&mut screen, 100, 20);
    assert!(output.contains("○  Fixing terms "), "{output}");
    assert!(output.contains("▰▰▰▰▰▱▱▱▱▱▱▱ 40%"), "{output}");
    assert!(output.contains("     waiting for the decider"), "{output}");
    assert!(output.contains("◐ processing"), "{output}");
    assert!(!output.contains("last try"), "{output}");
    assert!(!output.contains("fixed"), "{output}");
}

/// The terms-not-boosted line is left out when every term was boosted.
#[test]
fn no_terms_not_boosted_leaves_out_their_line() {
    let mut screen = Processing::new("Test".into(), "engine".into(), Theme::no_color());
    // Done, so the counts line shows and only the boost line can be missing.
    let counts = FixCounts {
        not_boosted: 0,
        ..COUNTS
    };
    screen.set_jobs(vec![fixing(ProcessingState::Done, counts)]);
    let output = draw(&mut screen, 62, 20);
    assert!(output.contains("     6 fixed · 1 to check"), "{output}");
    assert!(!output.contains("boosted"), "{output}");
}

/// One term not boosted is a term, not terms.
#[test]
fn one_term_not_boosted_is_singular() {
    let mut screen = Processing::new("Test".into(), "engine".into(), Theme::no_color());
    // A count of one is where the plural would read wrong.
    let counts = FixCounts {
        not_boosted: 1,
        ..COUNTS
    };
    screen.set_jobs(vec![fixing(ProcessingState::Done, counts)]);
    let output = draw(&mut screen, 62, 20);
    assert!(output.contains("     1 term not boosted "), "{output}");
}

/// A retry after the decider failed shows the reason in place of the
/// counts.
#[test]
fn a_retry_replaces_the_counts() {
    let mut screen = Processing::new("Test".into(), "engine".into(), Theme::no_color());
    // The run is underway again, but the decider hasn't answered yet.
    screen.set_jobs(vec![fixing(
        ProcessingState::Retrying {
            progress: 40,
            reason: "the decider is unavailable".into(),
        },
        COUNTS,
    )]);
    let output = draw(&mut screen, 62, 20);
    assert!(
        output.contains("last try: the decider is unavailable"),
        "{output}"
    );
    assert!(!output.contains("fixed"), "{output}");
    assert!(output.contains("3 terms not boosted"), "{output}");
}

/// A clean-up paused for a recording keeps its counts: only a decider
/// wait takes their line.
#[test]
fn a_paused_clean_up_keeps_its_counts() {
    let mut screen = Processing::new("Test".into(), "engine".into(), Theme::no_color());
    // Fixes were applied before the recording started.
    screen.set_jobs(vec![fixing(
        ProcessingState::Waiting {
            reason: ProcessingWait::Queued,
            progress: 40,
        },
        COUNTS,
    )]);
    let output = draw(&mut screen, 100, 20);
    assert!(output.contains("     6 fixed · 1 to check"), "{output}");
}

/// A step waiting for a decider to be set up says so in full at the
/// narrowest page.
#[test]
fn a_decider_to_set_up_is_readable_at_the_minimum_width() {
    let mut screen = Processing::new("Test".into(), "engine".into(), Theme::no_color());
    // The step's own row is too narrow for the wait beside the decider.
    screen.set_jobs(vec![fixing(
        ProcessingState::Waiting {
            reason: ProcessingWait::Decider,
            progress: 0,
        },
        FixCounts::default(),
    )]);
    let output = draw(&mut screen, 60, 20);
    assert!(
        output.contains("     waiting for a decider to be set up"),
        "{output}"
    );
}

/// A decider's failure reason can't reorder or break its row.
#[test]
fn a_decider_failure_drops_control_characters_when_drawn() {
    let mut screen = Processing::new("Test".into(), "engine".into(), Theme::no_color());
    // A remote decider's error text comes from outside nota.
    screen.set_jobs(vec![fixing(
        ProcessingState::Waiting {
            reason: ProcessingWait::DeciderDown("a\u{202e}b\u{1b}c".into()),
            progress: 0,
        },
        FixCounts::default(),
    )]);
    let output = draw(&mut screen, 62, 20);
    assert!(output.contains("last try: abc"), "{output}");
    assert!(!output.contains('\u{202e}'), "{output}");
}

/// A reason longer than three lines is cut so the steps stay in view.
#[test]
fn an_engine_failure_reason_takes_at_most_three_lines() {
    let mut screen = Processing::new("Test".into(), "engine".into(), Theme::no_color());
    // Forty words of 9 columns each wrap to far more than three lines.
    let reason = ["overlong"; 40].join(" ");
    screen.set_jobs(vec![job(
        "Transcript",
        ProcessingState::Retrying {
            progress: 0,
            reason,
        },
    )]);
    let output = draw(&mut screen, 62, 20);
    let lines = output.lines().filter(|l| l.contains("overlong")).count();
    assert_eq!(lines, 3, "{output}");
}

/// Final text from two tracks, interleaved in session order under each
/// run's track name.
#[test]
fn processing_final_transcript_interleaved() {
    let mut screen = screen();
    // Invented text; the app supplies the lines already in session order.
    screen.set_transcript(
        [
            "Microphone · final pass",
            "Mark the face side first.",
            "System audio · final pass",
            "The clip from last week shows the jig.",
            "Microphone · final pass",
            "Now plane it flat.",
        ]
        .map(Into::into)
        .to_vec(),
    );
    press(&mut screen, KeyCode::Tab);
    insta::assert_snapshot!(draw(&mut screen, 62, 20));
}

/// A finished step uses a tick and plain words.
#[test]
fn done_is_visible_without_colour() {
    let mut screen = Processing::new("Test".into(), "engine".into(), Theme::no_color());
    // Give the page one step so its result can be read without colour.
    screen.set_jobs(vec![job("Transcript", ProcessingState::Done)]);
    let output = draw(&mut screen, 62, 20);
    assert!(output.contains("✓  Transcript · parakeet · done"));
}

/// A waiting step says what it needs.
#[test]
fn waiting_is_visible_without_colour() {
    let mut screen = Processing::new("Test".into(), "engine".into(), Theme::no_color());
    // Give the page one step so its result can be read without colour.
    screen.set_jobs(vec![job(
        "Transcript",
        ProcessingState::Waiting {
            reason: ProcessingWait::Engine,
            progress: 0,
        },
    )]);
    let output = draw(&mut screen, 100, 20);
    assert!(
        output.contains("○  Transcript · parakeet · waiting: waiting for a working speech engine")
    );
}

/// A step waiting for a decider says so, and leaves the session ready
/// once the rest is done; one waiting for the final transcript doesn't.
#[test]
fn a_step_waiting_for_a_decider_leaves_the_session_ready() {
    let mut screen = Processing::new("Test".into(), "engine".into(), Theme::no_color());
    let waiting = |reason| ProcessingState::Waiting {
        reason,
        progress: 0,
    };
    screen.set_jobs(vec![
        job("Transcript", ProcessingState::Done),
        job("Fixing terms", waiting(ProcessingWait::Decider)),
    ]);
    let output = draw(&mut screen, 100, 20);
    assert!(output.contains("✓ ready"), "{output}");
    assert!(
        output.contains("○  Fixing terms · parakeet · 0%"),
        "{output}"
    );
    assert!(
        output.contains("     waiting for a decider to be set up"),
        "{output}"
    );
    screen.set_jobs(vec![
        job("Transcript", ProcessingState::Running { progress: 10 }),
        job("Fixing terms", waiting(ProcessingWait::FinalText)),
    ]);
    let output = draw(&mut screen, 100, 20);
    assert!(output.contains("◐ processing"), "{output}");
    assert!(
        output.contains("waiting: waiting for the final transcript"),
        "{output}"
    );
}

/// A step waiting for the hotword pass says so.
#[test]
fn a_step_waiting_for_the_hotword_pass_says_so() {
    let mut screen = Processing::new("Test".into(), "engine".into(), Theme::no_color());
    screen.set_jobs(vec![job(
        "Fixing terms",
        ProcessingState::Waiting {
            reason: ProcessingWait::HotwordText,
            progress: 0,
        },
    )]);
    let output = draw(&mut screen, 100, 20);
    assert!(
        output.contains(
            "○  Fixing terms · parakeet · waiting: waiting for the terms to be heard again"
        ),
        "{output}"
    );
}

/// A failed step keeps its explanation.
#[test]
fn failure_is_visible_without_colour() {
    let mut screen = Processing::new("Test".into(), "engine".into(), Theme::no_color());
    // Give the page one step so its result can be read without colour.
    screen.set_jobs(vec![job(
        "Transcript",
        ProcessingState::Failed {
            reason: ProcessingFailure::new("disk full".into()),
            progress: 0,
        },
    )]);
    let output = draw(&mut screen, 80, 20);
    assert!(output.contains("!  Transcript · parakeet · failed: disk full"));
}

/// A waiting step with no work done has an empty band.
#[test]
fn waiting_has_no_progress_before_work_starts() {
    let mut screen = Processing::new("Test".into(), "engine".into(), Theme::no_color());
    // Give the page one step so its result can be read without colour.
    screen.set_jobs(vec![job(
        "Transcript",
        ProcessingState::Waiting {
            reason: ProcessingWait::Queued,
            progress: 0,
        },
    )]);
    let output = draw(&mut screen, 62, 20);
    assert_eq!(output.matches('▰').count(), 0);
}

/// A half-finished step fills half the band.
#[test]
fn running_progress_fills_half_the_band() {
    let mut screen = Processing::new("Test".into(), "engine".into(), Theme::no_color());
    // Give the page one step so its result can be read without colour.
    screen.set_jobs(vec![job(
        "Transcript",
        ProcessingState::Running { progress: 50 },
    )]);
    let output = draw(&mut screen, 62, 20);
    assert_eq!(output.matches('▰').count(), 29);
    assert_eq!(output.matches('▱').count(), 29);
}

/// Progress above 100 is drawn as 100 percent.
#[test]
fn running_progress_is_limited_to_a_full_band() {
    let mut screen = Processing::new("Test".into(), "engine".into(), Theme::no_color());
    // Give the page one step so its result can be read without colour.
    screen.set_jobs(vec![job(
        "Transcript",
        ProcessingState::Running { progress: 255 },
    )]);
    let output = draw(&mut screen, 62, 20);
    assert_eq!(output.matches('▰').count(), 58);
    assert!(output.contains("100%"));
}

/// A finished step fills the whole band.
#[test]
fn finished_work_fills_the_band() {
    let mut screen = Processing::new("Test".into(), "engine".into(), Theme::no_color());
    // Give the page one step so its result can be read without colour.
    screen.set_jobs(vec![job("Transcript", ProcessingState::Done)]);
    let output = draw(&mut screen, 62, 20);
    assert_eq!(output.matches('▰').count(), 58);
}

/// A paused step keeps the progress already made.
#[test]
fn waiting_keeps_progress() {
    let mut screen = Processing::new("Test".into(), "engine".into(), Theme::no_color());
    // Give the page one step so its result can be read without colour.
    screen.set_jobs(vec![job(
        "Transcript",
        ProcessingState::Waiting {
            reason: ProcessingWait::Engine,
            progress: 40,
        },
    )]);
    let output = draw(&mut screen, 62, 20);
    assert_eq!(output.matches('▰').count(), 23);
}

/// Finished work has a ready heading and top border.
#[test]
fn finished_heading_matches_status() {
    let mut screen = Processing::new("Test".into(), "engine".into(), Theme::no_color());
    // Give the page one step so its result can be read without colour.
    screen.set_jobs(vec![job("Transcript", ProcessingState::Done)]);
    let output = draw(&mut screen, 62, 20);
    assert!(output.contains("✓ ready"));
    assert!(output.contains("Transcript ready"));
}

/// Failed work asks for the user in the heading and border.
#[test]
fn failed_heading_matches_status() {
    let mut screen = Processing::new("Test".into(), "engine".into(), Theme::no_color());
    // Give the page one step so its result can be read without colour.
    screen.set_jobs(vec![job(
        "Transcript",
        ProcessingState::Failed {
            reason: ProcessingFailure::new("missing audio".into()),
            progress: 40,
        },
    )]);
    let output = draw(&mut screen, 62, 20);
    assert!(output.contains("! needs you"));
    assert!(output.contains("Processing needs you"));
}

/// A failed step keeps the progress already made.
#[test]
fn failed_work_keeps_progress() {
    let mut screen = Processing::new("Test".into(), "engine".into(), Theme::no_color());
    // Give the page one step so its result can be read without colour.
    screen.set_jobs(vec![job(
        "Transcript",
        ProcessingState::Failed {
            reason: ProcessingFailure::new("missing audio".into()),
            progress: 40,
        },
    )]);
    let output = draw(&mut screen, 62, 20);
    assert_eq!(output.matches('▰').count(), 23);
}

/// Page Down moves to the next page of heard words.
#[test]
fn transcript_pages_down() {
    let mut screen = transcript();
    // The first page establishes the position before scrolling.
    assert!(draw(&mut screen, 62, 20).contains("Line 0 "));
    press(&mut screen, KeyCode::PageDown);
    let output = draw(&mut screen, 62, 20);
    assert!(!output.contains("Line 0 "));
    assert!(output.contains("Line 13 "));
}

/// Updating the steps keeps the reader at the same words.
#[test]
fn job_updates_keep_transcript_position() {
    let mut screen = scrolled_transcript();
    // Finish the step while the reader is on the second page.
    screen.set_jobs(vec![job("Transcript", ProcessingState::Done)]);
    assert!(draw(&mut screen, 62, 20).contains("Line 13 "));
}

/// Returning from Summary keeps the reader at the same words.
#[test]
fn tab_changes_keep_transcript_position() {
    let mut screen = scrolled_transcript();
    // Leave Transcript and return without changing its position.
    press(&mut screen, KeyCode::Tab);
    press(&mut screen, KeyCode::Tab);
    assert!(draw(&mut screen, 62, 20).contains("Line 13 "));
}

/// Page Up returns to the previous page of heard words.
#[test]
fn transcript_pages_up() {
    let mut screen = scrolled_transcript();
    // Move back from the second page to the first.
    press(&mut screen, KeyCode::PageUp);
    assert!(draw(&mut screen, 62, 20).contains("Line 0 "));
}

/// Replacing the words with a short transcript brings it into view.
#[test]
fn shorter_transcript_keeps_words_in_view() {
    let mut screen = scrolled_transcript();
    // The old scroll position must not hide a shorter replacement.
    screen.set_transcript(vec!["short replacement".into()]);
    assert!(draw(&mut screen, 62, 20).contains("short replacement"));
}

/// R asks to start another recording.
#[test]
fn record_key_requests_recording() {
    let mut screen = screen();
    // Navigation returns a request for the caller to handle.
    assert_eq!(
        press(&mut screen, KeyCode::Char('r')),
        Some(ProcessingAction::Record)
    );
}

/// Enter asks to open the session's Review, as the bottom border says.
#[test]
fn enter_requests_review() {
    let mut screen = screen();
    // The bottom border offers `⏎ review`, so the key must do it.
    assert_eq!(
        press(&mut screen, KeyCode::Enter),
        Some(ProcessingAction::Review)
    );
}

/// Escape asks to return to Home.
#[test]
fn escape_requests_home() {
    let mut screen = screen();
    // Navigation returns a request for the caller to handle.
    assert_eq!(
        press(&mut screen, KeyCode::Esc),
        Some(ProcessingAction::Home)
    );
}

/// Q asks to close nota.
#[test]
fn quit_key_requests_quit() {
    let mut screen = screen();
    // Navigation returns a request for the caller to handle.
    assert_eq!(
        press(&mut screen, KeyCode::Char('q')),
        Some(ProcessingAction::Quit)
    );
}

/// Ctrl+C asks to close nota.
#[test]
fn control_c_requests_quit() {
    let mut screen = screen();
    // Ctrl+C still works when ordinary modified keys do not.
    assert_eq!(
        screen.key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL)),
        Some(ProcessingAction::Quit)
    );
}

/// Alt+R does not ask for a recording.
#[test]
fn alt_record_is_ignored() {
    let mut screen = screen();
    // A modified recording key is a different key.
    assert_eq!(
        screen.key(KeyEvent::new(KeyCode::Char('r'), KeyModifiers::ALT)),
        None
    );
}

/// A key repeat does not change the view.
#[test]
fn repeat_does_not_change_view() {
    let mut screen = screen();
    // Only the first press of Tab should change the view.
    let mut key = KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE);
    key.kind = KeyEventKind::Repeat;
    assert_eq!(screen.key(key), None);
    assert!(draw(&mut screen, 62, 20).contains("Finishing up"));
}

/// A key release does not change the view.
#[test]
fn release_does_not_change_view() {
    let mut screen = screen();
    // Only the first press of Tab should change the view.
    let mut key = KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE);
    key.kind = KeyEventKind::Release;
    assert_eq!(screen.key(key), None);
    assert!(draw(&mut screen, 62, 20).contains("Finishing up"));
}

/// Navigation leaves the processing steps unchanged.
#[test]
fn navigation_keeps_jobs() {
    let mut screen = screen();
    // Returning a Home request must not finish or drop the running step.
    press(&mut screen, KeyCode::Esc);
    let output = draw(&mut screen, 62, 20);
    assert!(output.contains("Finishing up"));
    assert!(output.contains("40%"));
}

/// A terminal below the minimum size shows the size hint.
#[test]
fn narrow_terminal_shows_size_hint() {
    // The full page cannot fit at this size.
    assert!(!draw(&mut screen(), 59, 20).contains("Finishing up"));
}

/// A terminal below the minimum size shows the size hint.
#[test]
fn short_terminal_shows_size_hint() {
    // The full page cannot fit at this size.
    assert!(!draw(&mut screen(), 62, 19).contains("Finishing up"));
}

/// Control and formatting characters cannot reorder the heard words.
#[test]
fn transcript_drops_control_characters() {
    let mut screen = screen();
    // Open text that would reorder or escape a row if drawn unchanged.
    screen.set_transcript(vec!["a\u{202e}b\u{1b}c".into()]);
    press(&mut screen, KeyCode::Tab);
    let output = draw(&mut screen, 62, 20);
    assert!(output.contains("abc"));
    assert!(!output.contains('\u{202e}'));
}

/// A refresh error appears above the heard words without hiding them.
#[test]
fn refresh_error_keeps_transcript_readable() {
    let mut screen = screen();
    // A failed refresh leaves the last transcript available.
    screen.set_notice(Some("Cannot refresh session: database busy".into()));
    press(&mut screen, KeyCode::Tab);
    let output = draw(&mut screen, 62, 20);
    assert!(output.contains("! Cannot refresh session: database busy"));
    assert!(output.contains("Use a sharp plane"));
}

/// A successful refresh clears the problem from the page.
#[test]
fn recovered_refresh_clears_notice() {
    let mut screen = screen();
    // Show the error first, then clear it as a successful refresh would.
    screen.set_notice(Some("Cannot refresh session: database busy".into()));
    draw(&mut screen, 62, 20);
    screen.set_notice(None);
    assert!(!draw(&mut screen, 62, 20).contains("database busy"));
}

/// The supplied session time moves a running step's spinner.
#[test]
fn spinner_uses_session_time() {
    let mut screen = screen();
    // One quarter second advances the running step's spinner by one phase.
    screen.tick(nota_core::SessionTime::from_nanos(250_000_000));
    assert!(draw(&mut screen, 62, 20).contains("◓  Final transcript"));
}

/// A failure keeps the supplied explanation before it is drawn.
#[test]
fn failure_keeps_original_explanation() {
    // Store the original text so preparing a row cannot change the reason.
    let reason = ProcessingFailure::new("audio\u{202e} missing".into());
    assert_eq!(reason.as_str(), "audio\u{202e} missing");
}

/// A failure explanation cannot reorder or break a row.
#[test]
fn failure_drops_control_characters_when_drawn() {
    let mut screen = screen();
    // The reason comes from outside the screen and may contain formatting.
    screen.set_jobs(vec![job(
        "Transcript",
        ProcessingState::Failed {
            reason: ProcessingFailure::new("a\u{202e}b\u{1b}c".into()),
            progress: 0,
        },
    )]);
    let output = draw(&mut screen, 62, 20);
    assert!(output.contains("failed: abc"));
    assert!(!output.contains('\u{202e}'));
}

/// An audio check explanation cannot reorder or break a row.
#[test]
fn audio_check_drops_control_characters_when_drawn() {
    let mut screen = screen();
    // The check's error text is prepared just like a failure explanation.
    screen.set_jobs(vec![job(
        "Saved",
        ProcessingState::Waiting {
            reason: ProcessingWait::AudioUnchecked("a\u{202e}b\u{1b}c".into()),
            progress: 0,
        },
    )]);
    let output = draw(&mut screen, 100, 20);
    assert!(output.contains("saved audio can't be checked: abc"));
    assert!(!output.contains('\u{202e}'));
}

/// Clean-up whose local decider is loading says so in place of its
/// counts, and keeps the terms not boosted.
#[test]
fn processing_starting_the_decider() {
    let mut screen = screen();
    // The run has started, but the decider hasn't answered its first
    // question: its model is still loading.
    screen.set_jobs(vec![
        job("Recording saved", ProcessingState::Done),
        job("Final transcript", ProcessingState::Done),
        fixing(
            ProcessingState::Starting {
                progress: 0,
                decider: "qwen 4b".into(),
                last_try: None,
            },
            named_counts(),
        ),
    ]);
    insta::assert_snapshot!(draw(&mut screen, 62, 20));
}

/// While its decider loads, clean-up's counts give way to the loading
/// line.
#[test]
fn a_loading_decider_replaces_the_counts() {
    let mut screen = Processing::new("Test".into(), "engine".into(), Theme::no_color());
    // Fixes from an earlier run are there, but the loading line wins.
    screen.set_jobs(vec![fixing(
        ProcessingState::Starting {
            progress: 40,
            decider: "qwen 4b".into(),
            last_try: None,
        },
        named_counts(),
    )]);
    let output = draw(&mut screen, 62, 20);
    assert!(output.contains("     starting qwen 4b …"), "{output}");
    assert!(!output.contains("fixed"), "{output}");
    assert!(output.contains("3 terms not boosted"), "{output}");
}

/// The Summary step and its tab read `later` while summaries aren't
/// built.
#[test]
fn the_summary_step_and_tab_read_later() {
    let mut screen = Processing::new("Test".into(), "engine".into(), Theme::no_color());
    // Every step done: nothing else on the page reads later.
    screen.set_jobs(vec![job("Final transcript", ProcessingState::Done)]);
    let output = draw(&mut screen, 62, 20);
    assert!(output.contains("  Summary later   Transcript"), "{output}");
    // The step's `later` sits against the panel's right edge.
    let step = output.lines().find(|line| line.contains("○  Summary"));
    assert!(
        step.is_some_and(|line| line.ends_with("later  │\"")),
        "{output}"
    );
}

/// The counts line names the decider and every pack the session chose.
#[test]
fn the_counts_name_the_decider_and_packs() {
    let mut screen = Processing::new("Test".into(), "engine".into(), Theme::no_color());
    // Two packs, so their order and separator show.
    let counts = FixCounts {
        packs: vec!["joinery".into(), "finishes".into()],
        ..named_counts()
    };
    screen.set_jobs(vec![fixing(ProcessingState::Done, counts)]);
    let output = draw(&mut screen, 100, 20);
    assert!(
        output.contains("     6 fixed · 1 to check · qwen 4b · joinery, finishes "),
        "{output}"
    );
}

/// Before a decider is known and with no packs, the counts line holds
/// the counts alone.
#[test]
fn the_counts_leave_out_an_unknown_decider_and_no_packs() {
    let mut screen = Processing::new("Test".into(), "engine".into(), Theme::no_color());
    // COUNTS names neither.
    screen.set_jobs(vec![fixing(ProcessingState::Done, COUNTS)]);
    let output = draw(&mut screen, 100, 20);
    assert!(output.contains("     6 fixed · 1 to check   "), "{output}");
}

/// At the narrowest page, a decider's long model file name is cut so the
/// session's pack stays on the counts line.
#[test]
fn a_long_decider_name_is_cut_before_the_packs() {
    let mut screen = Processing::new("Test".into(), "engine".into(), Theme::no_color());
    // The model is named by its file, which can be long.
    let counts = FixCounts {
        decider: Some("Qwen3-4B-Instruct-2507-Q4_K_M.gguf".into()),
        ..named_counts()
    };
    screen.set_jobs(vec![fixing(ProcessingState::Done, counts)]);
    let output = draw(&mut screen, 60, 20);
    assert!(
        output.contains("     6 fixed · 1 to check · Qwen3-4B-Instru… · joinery"),
        "{output}"
    );
}

/// A decider's or pack's name can't reorder or break the counts line.
#[test]
fn the_counts_drop_control_characters_from_names() {
    let mut screen = Processing::new("Test".into(), "engine".into(), Theme::no_color());
    // Both names come from files outside nota.
    let counts = FixCounts {
        decider: Some("qw\u{202e}en".into()),
        packs: vec!["join\u{1b}ery".into()],
        ..COUNTS
    };
    screen.set_jobs(vec![fixing(ProcessingState::Done, counts)]);
    let output = draw(&mut screen, 100, 20);
    assert!(output.contains("· qwen · joinery"), "{output}");
    assert!(!output.contains('\u{202e}'), "{output}");
}

/// At the smallest page, with three steps' failure reasons filling the rows
/// above it, clean-up's terms-not-boosted line and the Summary step stay
/// in view: the reasons are cut short instead.
#[test]
fn the_terms_not_boosted_stay_in_view_at_the_minimum_size() {
    let mut screen = Processing::new("Test".into(), "engine".into(), Theme::no_color());
    // Each reason alone wraps past three lines at this width.
    let reason = "the engine stopped: ".repeat(12);
    let mut clean_up = fixing(
        ProcessingState::Retrying {
            progress: 40,
            reason: reason.clone(),
        },
        COUNTS,
    );
    // Clean-up went on without the hotword pass, which adds its note.
    clean_up.note = Some("terms not heard again yet: added if that step ends".into());
    screen.set_jobs(vec![
        job("Recording saved", ProcessingState::Done),
        // A third reason, so without the cut the line falls below the panel.
        job(
            "Final transcript",
            ProcessingState::Retrying {
                progress: 90,
                reason: reason.clone(),
            },
        ),
        job(
            "Hearing terms again",
            ProcessingState::Waiting {
                reason: ProcessingWait::EngineDown(reason),
                progress: 10,
            },
        ),
        clean_up,
    ]);
    let output = draw(&mut screen, 60, 20);
    assert!(output.contains("     3 terms not boosted"), "{output}");
    assert!(output.contains("○  Summary"), "{output}");
}

/// A page with room for them keeps each reason's three lines.
#[test]
fn a_tall_page_keeps_three_reason_lines() {
    let mut screen = Processing::new("Test".into(), "engine".into(), Theme::no_color());
    // The same steps as at the minimum size, with rows to spare.
    let reason = "the engine stopped: ".repeat(12);
    screen.set_jobs(vec![
        job(
            "Hearing terms again",
            ProcessingState::Waiting {
                reason: ProcessingWait::EngineDown(reason.clone()),
                progress: 10,
            },
        ),
        fixing(
            ProcessingState::Retrying {
                progress: 40,
                reason,
            },
            COUNTS,
        ),
    ]);
    let output = draw(&mut screen, 60, 40);
    let reason_lines = output
        .lines()
        .filter(|line| line.contains("engine stopped"))
        .count();
    assert_eq!(reason_lines, 2 * 3, "{output}");
}

/// A retry whose decider is loading says it's starting, with why the
/// last decider failed under it, in place of the counts.
#[test]
fn a_retry_while_its_decider_loads_says_both() {
    let mut screen = Processing::new("Test".into(), "engine".into(), Theme::no_color());
    // The last run's decider failed; the next one is loading its model.
    screen.set_jobs(vec![fixing(
        ProcessingState::Starting {
            progress: 40,
            decider: "qwen 4b".into(),
            last_try: Some("the decider is offline".into()),
        },
        named_counts(),
    )]);
    let output = draw(&mut screen, 62, 20);
    assert!(output.contains("▰▰▰▰▰▱▱▱▱▱▱▱ 40% · retrying"), "{output}");
    assert!(output.contains("     starting qwen 4b …"), "{output}");
    assert!(
        output.contains("     last try: the decider is offline"),
        "{output}"
    );
    assert!(!output.contains("fixed"), "{output}");
}

/// At the narrowest page, a long pack name is cut after the decider, so
/// the decider stays on the counts line.
#[test]
fn a_long_pack_name_leaves_the_decider_in_view() {
    let mut screen = Processing::new("Test".into(), "engine".into(), Theme::no_color());
    // A pack name may run far past the row.
    let counts = FixCounts {
        packs: vec!["Clinical pharmacology and therapeutics".into()],
        ..named_counts()
    };
    screen.set_jobs(vec![fixing(ProcessingState::Done, counts)]);
    let output = draw(&mut screen, 60, 20);
    assert!(
        output.contains("     6 fixed · 1 to check · qwen 4b · Clinical pharma…"),
        "{output}"
    );
}

/// A decider wait names the decider once one is known, as the M3 design's
/// `waiting for claude` does.
#[test]
fn a_decider_wait_names_a_known_decider() {
    let mut screen = Processing::new("Test".into(), "engine".into(), Theme::no_color());
    // The proposals so far name the decider that went down.
    screen.set_jobs(vec![fixing(
        ProcessingState::Waiting {
            reason: ProcessingWait::DeciderDown("connection refused".into()),
            progress: 40,
        },
        named_counts(),
    )]);
    let output = draw(&mut screen, 62, 20);
    assert!(output.contains("     waiting for qwen 4b "), "{output}");
    assert!(output.contains("last try: connection refused"), "{output}");
}
