//! Unit tests for the rows Processing builds: where the summary's closing
//! words fit, and how clean-up's row and counts read.

use super::*;

/// A screen in the default theme, whose gold and quiet text differ.
fn screen() -> Processing {
    Processing::new("Test".into(), "engine".into(), Theme::default())
}

/// The text of `line`, without its styles.
fn text(line: &Line<'_>) -> String {
    line.spans
        .iter()
        .map(|span| span.content.as_ref())
        .collect()
}

/// Six fixes and one card so far, by `qwen 4b`, with no packs.
fn counts() -> FixCounts {
    FixCounts {
        fixed: 6,
        to_check: 1,
        not_boosted: 0,
        decider: Some("qwen 4b".into()),
        packs: Vec::new(),
    }
}

/// The closing words show when the page has a row for them and the blank
/// line before them, and give way when it is one row short.
#[test]
fn the_closing_words_need_their_own_rows_and_a_blank_one() {
    let mut screen = screen();
    screen.set_jobs(vec![ProcessingJob {
        name: "Recording saved".into(),
        engine: "parakeet".into(),
        state: ProcessingState::Done,
        note: None,
        counts: None,
    }]);
    // Wide enough for the closing words to take one row.
    let full: Vec<String> = screen.summary_lines(80, 100).iter().map(text).collect();
    let rows = full.len();
    assert_eq!(
        full.last().map(String::as_str),
        Some("The transcript is ready to read now. You can also start another recording.")
    );
    let fits: Vec<String> = screen.summary_lines(80, rows).iter().map(text).collect();
    assert_eq!(fits, full);
    // One row short: the blank line and the closing words both go.
    let short: Vec<String> = screen
        .summary_lines(80, rows - 1)
        .iter()
        .map(text)
        .collect();
    assert_eq!(short, full[..rows - 2]);
}

/// A clean-up paused for something other than its decider says what it
/// waits for on the right, in place of its progress bar.
#[test]
fn a_paused_clean_up_names_its_wait_in_place_of_its_bar() {
    let job = ProcessingJob {
        name: "Fixing terms".into(),
        engine: "llama-server".into(),
        state: ProcessingState::Waiting {
            reason: ProcessingWait::Queued,
            progress: 40,
        },
        note: None,
        counts: Some(counts()),
    };
    let row = text(&screen().clean_up_line(&job, 60));
    assert_eq!(
        row,
        "  ○  Fixing terms  waiting: queued or paused for a recording"
    );
}

/// With cards to check, their count is drawn in gold to draw the eye.
#[test]
fn cards_to_check_are_counted_in_gold() {
    let screen = screen();
    let line = screen.so_far_line(&counts(), 60);
    assert_eq!(line.spans[2].content, "1 to check");
    assert_eq!(line.spans[2].style, screen.theme.gold);
}

/// With no cards to check, their count is as quiet as the fixes'.
#[test]
fn no_cards_to_check_are_counted_quietly() {
    let screen = screen();
    let none = FixCounts {
        to_check: 0,
        ..counts()
    };
    let line = screen.so_far_line(&none, 60);
    assert_eq!(line.spans[2].content, "0 to check");
    assert_eq!(line.spans[2].style, screen.theme.text_secondary);
}

/// A row with no room left for the decider leaves out the separator
/// before it too, so the counts don't end in a dangling `·`.
#[test]
fn a_decider_with_no_room_leaves_no_separator() {
    let screen = screen();
    // The counts and the separator take exactly this many columns.
    let width = "     6 fixed · 1 to check · ".chars().count();
    let line = screen.so_far_line(&counts(), width);
    assert_eq!(text(&line), "     6 fixed · 1 to check");
}
