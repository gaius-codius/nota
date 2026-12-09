//! Setup's engines screen (the UI spec's `SetupEnginesM3`): the
//! transcriber, read-only, and the deciders that fix terms, each with where
//! it runs and its status. `space` chooses one for this recording, `d`
//! makes it the default too, and `esc` goes back to Setup.
//!
//! ```text
//! ╭─ ≈ nota · engines ──────────────────────── this recording ─╮
//! │                                                            │
//! │ Transcribe                                                 │
//! │   ● parakeet v3    local · cpu                     ✓ ready │
//! │                                                            │
//! │ Fix terms                                                  │
//! │ ▸ ● qwen 3.5 4b    local · b580                    ✓ ready │
//! │   ○ claude         your CLI login                  ☁ cloud │
//! │   ○ codex          your CLI login                  ☁ cloud │
//! │                                                            │
//! │   Summaries come in a later version.                       │
//! ╰─ space choose  d default  esc done ─── ✓ stays on machine ─╯
//! ```
//!
//! The screen draws what the app gives it ([`Engines`]) and says which
//! decider is chosen and which is the default; it asks no engine anything.
//! The top border says `default` while the chosen decider is the default,
//! and `this recording` while it isn't.

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::Style;
use ratatui::text::{Line, Span};

use crate::render::{Keep, frame_row, truncate};
use crate::text::{display_width, is_drawn};
use crate::theme::Theme;

/// Columns an engine's name takes in its row, its padding included.
const NAME_WIDTH: usize = 15;

/// The most columns an engine's name may take: a longer one (an
/// endpoint's model, as the settings name it) is cut, so its row keeps
/// room for where it runs and its status, `☁ cloud` above all.
const MAX_NAME: usize = 24;

/// What an engine's status is, as the screen shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EngineStatus {
    /// It can be used here: `✓ ready`.
    Ready,
    /// It can be used, and the transcript leaves the machine: `☁ cloud`.
    Cloud,
    /// It's set up but doesn't answer now: `○ offline`.
    Offline,
    /// The settings don't describe it: `○ not set up`.
    NotSetUp,
    /// The settings name it but it can't be used, and why: `! <reason>`.
    Problem(String),
}

/// One engine the screen lists.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EngineOption {
    /// Its name (`qwen 3.5 4b`, `claude`), also the pipeline's on Setup.
    pub name: String,
    /// Where it runs (`local · cpu`, `your CLI login`).
    pub runs_on: String,
    /// Its status.
    pub status: EngineStatus,
    /// Who the transcript is sent to when it's chosen (`Claude`), or
    /// `None` for an engine on this machine.
    pub sends_to: Option<String>,
}

/// The engines the app offers: the transcriber and the deciders, with the
/// one chosen and the default.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Engines {
    /// The transcriber, the only one: shown, never chosen.
    pub transcriber: EngineOption,
    /// The deciders that fix terms, in the order listed.
    pub deciders: Vec<EngineOption>,
    /// The decider this recording uses, by its place in `deciders`.
    pub chosen: usize,
    /// The default decider, by its place in `deciders`.
    pub default: usize,
}

impl Engines {
    /// The chosen decider, if `deciders` has it.
    #[must_use]
    pub fn decider(&self) -> Option<&EngineOption> {
        self.deciders.get(self.chosen)
    }
}

/// The engines screen's state: the engines, the row the cursor is on,
/// whether it's showing, and whether `d` changed the default.
#[derive(Debug)]
pub(super) struct EnginesScreen {
    /// What's listed.
    pub(super) engines: Engines,
    /// The decider row the cursor is on.
    cursor: usize,
    /// Whether it's showing, over Setup.
    open: bool,
    /// The decider `d` last made the default, by its place, if it did
    /// since the app last asked.
    made_default: Option<usize>,
}

impl EnginesScreen {
    /// The screen over `engines`, with the cursor on the chosen decider.
    /// Control and bidirectional formatting characters are dropped from
    /// every label, so they can't reorder or break a row.
    pub(super) fn new(engines: Engines) -> Self {
        let engines = Engines {
            transcriber: drawn_option(engines.transcriber),
            deciders: engines.deciders.into_iter().map(drawn_option).collect(),
            ..engines
        };
        Self {
            cursor: engines.chosen,
            engines,
            open: false,
            made_default: None,
        }
    }

    /// Shows the screen, the cursor on the chosen decider.
    pub(super) const fn open(&mut self) {
        self.cursor = self.engines.chosen;
        self.open = true;
    }

    /// Whether it's showing.
    pub(super) const fn is_open(&self) -> bool {
        self.open
    }

    /// The decider `d` last made the default, by its place, if it did
    /// since this was last asked: the one `d` was pressed on, whatever was
    /// chosen after. Asking clears it.
    pub(super) const fn take_made_default(&mut self) -> Option<usize> {
        self.made_default.take()
    }

    /// Handles `code`: `↑↓` (or `k` `j`) moves between the deciders,
    /// `space` chooses one for this recording, `d` chooses it and makes it
    /// the default, and `esc` closes the screen.
    pub(super) fn handle_key(&mut self, code: ratatui::crossterm::event::KeyCode) {
        use ratatui::crossterm::event::KeyCode;
        let count = self.engines.deciders.len();
        let last = count.saturating_sub(1);
        match code {
            KeyCode::Up | KeyCode::Char('k') => self.cursor = self.cursor.saturating_sub(1),
            KeyCode::Down | KeyCode::Char('j') => self.cursor = (self.cursor + 1).min(last),
            KeyCode::Char(' ') if self.cursor < count => self.engines.chosen = self.cursor,
            KeyCode::Char('d') if self.cursor < count => {
                self.engines.chosen = self.cursor;
                self.engines.default = self.cursor;
                self.made_default = Some(self.cursor);
            }
            KeyCode::Esc => self.open = false,
            _ => {}
        }
    }

    /// Draws the screen in `area`, the whole frame, which is at least the
    /// minimum size.
    pub(super) fn draw(&self, area: Rect, theme: &Theme, buf: &mut Buffer) {
        let inside = Rect::new(area.x + 1, area.y + 1, area.width - 2, area.height - 2);
        buf.set_style(inside, theme.panel);
        for y in inside.y..inside.bottom() {
            buf.set_string(area.x, y, "│", theme.border);
            buf.set_string(area.right() - 1, y, "│", theme.border);
        }
        self.draw_top(area, theme, buf);
        let width = usize::from(inside.width);
        let rows = (inside.y + 1..inside.bottom()).zip(self.lines(width, theme));
        for (y, line) in rows {
            buf.set_line(inside.x, y, &line, inside.width);
        }
        self.draw_bottom(area, theme, buf);
    }

    /// `≈ nota · engines`, and whether the choice is the default.
    fn draw_top(&self, area: Rect, theme: &Theme, buf: &mut Buffer) {
        let scope = if self.engines.chosen == self.engines.default {
            "default"
        } else {
            "this recording"
        };
        frame_row(
            Rect::new(area.x, area.y, area.width, 1),
            ('╭', '╮'),
            vec![Span::styled("≈ nota · engines", theme.accent)],
            vec![Span::styled(scope, theme.text_secondary)],
            Keep::Right,
            theme.border,
            buf,
        );
    }

    /// The keys, and whether the chosen decider keeps the transcript on
    /// this machine.
    fn draw_bottom(&self, area: Rect, theme: &Theme, buf: &mut Buffer) {
        let key = |key: &'static str, what: &'static str| {
            [
                Span::styled(key, theme.text),
                Span::styled(what, theme.text_hint),
            ]
        };
        let mut left = Vec::new();
        left.extend(key("space", " choose"));
        left.extend(key("  d", " default"));
        left.extend(key("  esc", " done"));
        let right = match self.engines.decider().and_then(|d| d.sends_to.as_ref()) {
            Some(_) => vec![
                Span::styled("☁ ", theme.gold),
                Span::styled("leaves machine", theme.text_secondary),
            ],
            None => vec![
                Span::styled("✓ ", theme.green),
                Span::styled("stays on machine", theme.text_secondary),
            ],
        };
        frame_row(
            Rect::new(area.x, area.bottom() - 1, area.width, 1),
            ('╰', '╯'),
            left,
            right,
            Keep::Left,
            theme.border,
            buf,
        );
    }

    /// The rows inside the frame, from its first: each group's heading and
    /// engines, and the line about summaries.
    fn lines(&self, width: usize, theme: &Theme) -> Vec<Line<'static>> {
        let heading = |text: &'static str| Line::styled(format!(" {text}"), theme.text_secondary);
        let mut lines = vec![
            heading("Transcribe"),
            row(&self.engines.transcriber, Row::Shown, width, theme),
            Line::default(),
            heading("Fix terms"),
        ];
        for (at, decider) in self.engines.deciders.iter().enumerate() {
            let state = Row::Decider {
                chosen: at == self.engines.chosen,
                cursor: at == self.cursor,
            };
            lines.push(row(decider, state, width, theme));
        }
        lines.push(Line::default());
        lines.push(Line::styled(
            "   Summaries come in a later version.",
            theme.text_hint,
        ));
        lines
    }
}

/// How an engine's row is drawn.
#[derive(Debug, Clone, Copy)]
enum Row {
    /// The transcriber: always chosen, never the cursor's.
    Shown,
    /// A decider: whether it's chosen, and whether the cursor is on it.
    Decider {
        /// Whether this recording uses it.
        chosen: bool,
        /// Whether the cursor is on it.
        cursor: bool,
    },
}

/// `▸ ● qwen 3.5 4b    local · b580                    ✓ ready`, `width`
/// columns wide: the name and where it runs on the left, the status at the
/// right, and where it runs cut first when there's no room.
fn row(option: &EngineOption, state: Row, width: usize, theme: &Theme) -> Line<'static> {
    let (chosen, cursor) = match state {
        Row::Shown => (true, false),
        Row::Decider { chosen, cursor } => (chosen, cursor),
    };
    let marker = if cursor {
        Span::styled(" ▸ ", theme.accent)
    } else {
        Span::raw("   ")
    };
    let radio = if chosen { "●" } else { "○" };
    let name_style = if chosen {
        theme.text_bright
    } else {
        theme.text
    };
    let cut: String = truncate(vec![Span::raw(option.name.as_str())], MAX_NAME)
        .iter()
        .map(|s| s.content.as_ref())
        .collect();
    // A name as wide as its column or wider keeps one space after it.
    let pad = NAME_WIDTH.max(display_width(&cut) + 1);
    let name = format!("{radio} {cut:<pad$}");
    // A long reason is cut before it pushes past the frame.
    let status_room = width.saturating_sub(3 + display_width(&name) + 2);
    let status = truncate(status_spans(&option.status, theme), status_room);
    let status_width: usize = status.iter().map(|s| display_width(&s.content)).sum();
    // The marker, the name, a gap before the status and one after it.
    let room = width.saturating_sub(3 + display_width(&name) + status_width + 2);
    let runs_on = truncate(vec![Span::raw(option.runs_on.clone())], room);
    let runs_width: usize = runs_on.iter().map(|s| display_width(&s.content)).sum();
    let mut spans = vec![marker, Span::styled(name, name_style)];
    spans.extend(
        runs_on
            .into_iter()
            .map(|s| Span::styled(s.content.into_owned(), theme.text_secondary)),
    );
    spans.push(Span::raw(" ".repeat(room - runs_width + 1)));
    spans.extend(status);
    Line::from(spans)
}

/// `✓ ready`, `☁ cloud`, `○ offline`, `○ not set up` or `! <reason>`.
fn status_spans(status: &EngineStatus, theme: &Theme) -> Vec<Span<'static>> {
    let (mark, mark_style, words): (&str, Style, &str) = match status {
        EngineStatus::Ready => ("✓", theme.green, "ready"),
        EngineStatus::Cloud => ("☁", theme.gold, "cloud"),
        EngineStatus::Offline => ("○", theme.text_hint, "offline"),
        EngineStatus::NotSetUp => ("○", theme.text_hint, "not set up"),
        EngineStatus::Problem(why) => ("!", theme.accent, why),
    };
    vec![
        Span::styled(format!("{mark} "), mark_style),
        Span::styled(words.to_owned(), theme.text_secondary),
    ]
}

/// `option` without the characters that would reorder or break a row.
fn drawn_option(option: EngineOption) -> EngineOption {
    let drawn = |text: &str| text.chars().filter(|&c| is_drawn(c)).collect::<String>();
    EngineOption {
        name: drawn(&option.name),
        runs_on: drawn(&option.runs_on),
        status: match option.status {
            EngineStatus::Problem(why) => EngineStatus::Problem(drawn(&why)),
            other => other,
        },
        sends_to: option.sends_to.as_deref().map(drawn),
    }
}
