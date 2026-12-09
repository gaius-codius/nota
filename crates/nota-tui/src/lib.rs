//! nota's terminal UI, drawn with `ratatui` on crossterm.
//!
//! Screens so far:
//!
//! - [`Home`] (the UI spec's `Home` mockup): the logo, the recent sessions
//!   with their status, `r` to set up a recording and `R` to record with the
//!   last settings. [`run_home`]
//!   runs it until it asks for something ([`Action`]).
//! - [`Setup`] (the `SetupM3` mockup): the title, the subject (a term pack
//!   or none), what to listen to with a live level meter for each source,
//!   the engines with their own screen (`SetupEnginesM3`, [`Engines`]), and
//!   the space left. [`run_setup`] runs it until it asks for something
//!   ([`SetupAction`]).
//! - [`Recording`] (the `Main` mockup): the frame with `● REC` and the
//!   elapsed time, the timeline band (marks and notes above a level
//!   waveform of the whole session), the live transcript, and the keys `m`
//!   (mark), `n` (note) and `s` (stop, which asks first) in the footer.
//!   From 100 columns (`MainWide`) a panel beside it lists the marks and
//!   notes, and `j`/`k` move through them.
//!
//! - [`Processing`]: the final processing steps and their engines, a
//!   progress band, and the heard transcript available while work runs;
//!   `⏎` opens the session's Review.
//! - [`Review`] (the `ReviewM3` and `ReviewTermsM3` mockups): a session's
//!   text with its fixes and "to check" cards, and the Terms tab listing
//!   every correction. `[`/`]` move over the fixes and words, `u` undoes a
//!   fix, a word's card is answered with `⏎` or a typed word (`e`), and
//!   `space` plays its moment. From 100 columns a summary panel beside it
//!   lists the notes.
//!   [`run_review`] runs it until it asks for something
//!   ([`ReviewAction`]).
//!
//! All draw in the [`Theme`] [`Theme::load`] reads from the Omarchy theme,
//! or with no colour at all under `NO_COLOR`.
//!
//! The screen owns no threads and reads no devices. It talks to the recorder
//! only in the recorder protocol ([`nota_core::recorder`]): the recorder's
//! events and the terminal's keys come in as [`Event`]s over a channel, and
//! [`run()`] draws the screen and sends each [`Command`] it gives (a mark, a
//! note, the stop) out over another, until the stop is confirmed or the
//! recorder closes it.
//! Time comes only from the session [`Clock`], so marks and notes are stamped
//! in session time and tests run on a fake clock.
//!
//! [`Clock`]: nota_core::Clock
//! [`Command`]: nota_core::recorder::Command

mod annotation;
mod band;
mod home;
mod level;
mod logo;
mod processing;
mod render;
mod review;
mod run;
mod screen;
mod setup;
mod text;
mod theme;

pub use home::{Action, Home, Session, Status};
pub use processing::{
    FixCounts, Processing, ProcessingAction, ProcessingFailure, ProcessingJob, ProcessingState,
    ProcessingWait,
};
pub use review::{
    BandItem, Candidate, Card, CorrectionId, Counts, Marker, NoteLine, Piece, Review, ReviewAction,
    ReviewBand, ReviewHeader, ReviewText, TermOutcome, TermRow, TextLine, TextSource,
};
pub use run::{
    Ended, Event, InputThread, RunError, run, run_home, run_processing, run_review, run_setup,
};
pub use screen::{Recording, Unfinished};
pub use setup::{
    Choice, Device, Devices, EngineOption, EngineStatus, Engines, Listen, Setup, SetupAction,
    Source, Subject,
};
pub use theme::{Theme, ThemeError};
