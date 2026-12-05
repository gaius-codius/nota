//! Bridges a session's text, corrections and timeline to Review, and
//! writes what the user does there.
//!
//! **Everything shown is what the library holds.** The page reads the
//! session every [`REFRESH`] and again at once after each action, and
//! gives the screen what it read ([`view`]). An action that changes the
//! session (an undo, a choice on a card, an accept on Terms) is one
//! [`Store::correct`](nota_store::Store::correct) ([`act`]); the screen
//! then shows it because the library does, not because the page
//! remembered it.
//!
//! **A notice stays until the next action.** A write that fails, or a
//! moment that can't play, is said above the panel until the user does
//! something else; a read that fails is said while reads keep failing.
//! Playing goes through a [`Player`] (`play`), so the drawing thread never
//! waits for audio; a moment stops once its card closes.

use std::path::Path;

use nota_core::WallTime;
use nota_store::{Pack, StoreError};
use nota_tui::{Review, ReviewAction, ReviewHeader, UnresolvedStyle};

use super::{
    Arc, BoxError, Clock, Duration, InputThread, Library, QuitSignals, RunError, Screen, SessionId,
    SessionTime, Theme, mpsc,
};
use crate::cleanup::Sources as _;
use crate::cleanup::sources::Installed;

mod act;
mod play;
mod view;

#[cfg(test)]
mod tests;

use act::Unsaved;
use play::{Moments, Player};
use view::{Aliases, View};

/// How often Review reads the session again.
const REFRESH: Duration = Duration::from_secs(1);

/// The environment variable that chooses how unresolved words are drawn,
/// until one style is chosen on the built screen (#147).
const UNRESOLVED: &str = "NOTA_UNRESOLVED";

/// How Review was left.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Left {
    /// `esc`: back to Home.
    Home,
    /// `q`, Ctrl+C or a signal: close nota.
    Quit,
}

/// What Review needs from the app.
pub(super) struct Page<'a> {
    /// The library holding the session.
    pub(super) library: &'a Library,
    /// The session.
    pub(super) id: SessionId,
    /// Its title, date and length, as Home lists it.
    pub(super) header: ReviewHeader,
    /// The data directory, whose installed packs give the cards' aliases.
    pub(super) data: &'a Path,
    /// The screen colours.
    pub(super) theme: Theme,
    /// The app's clock.
    pub(super) clock: &'a Arc<dyn Clock>,
    /// The calendar's time, which learned pairs record.
    pub(super) wall: &'a dyn Fn() -> Option<WallTime>,
    /// Signals that close the app.
    pub(super) quit: &'a QuitSignals,
}

/// Shows session `page.id` on Review until it's left.
///
/// # Errors
///
/// If the terminal fails or the keyboard is lost.
pub(super) fn show(screen: &mut Screen, page: &Page<'_>) -> Result<Left, BoxError> {
    let length = page.header.duration;
    let mut review = Review::new(page.header.clone(), page.theme);
    review.set_unresolved_style(unresolved_style(std::env::var(UNRESOLVED).ok().as_deref()));
    let installed = Installed::new(page.data, Arc::clone(page.clock));
    let mut data = Data {
        library: page.library,
        id: page.id,
        length,
        aliases: read_aliases(page.library, page.id, installed.packs()),
        clock: page.clock,
        wall: page.wall,
        player: Box::new(Moments::new(page.library, page.id)),
        at: None,
        failed: None,
        notice: None,
        shown: None,
        playing: None,
    };
    let (ui, events) = mpsc::channel();
    page.quit.show_home(Some(ui.clone()));
    let left = if page.quit.asked() {
        Ok(Left::Quit)
    } else {
        run(screen, &mut review, &mut data, ui, &events)
    };
    page.quit.show_home(None);
    // Waits for a moment playing to let the recording lock go.
    drop(data);
    left
}

/// Runs the page, acting on each action, until it's left.
fn run(
    screen: &mut Screen,
    review: &mut Review,
    data: &mut Data<'_>,
    ui: mpsc::Sender<nota_tui::Event>,
    events: &mpsc::Receiver<nota_tui::Event>,
) -> Result<Left, BoxError> {
    let input = InputThread::spawn(ui, Arc::clone(data.clock))?;
    let ran = screen
        .clear()
        .map_err(RunError::Terminal)
        .and_then(|()| until_left(screen.terminal(), review, data, events));
    let _ = input.stop();
    match ran {
        Ok(left) => Ok(left),
        Err(RunError::Terminal(e)) => Err(format!("the screen failed: {e}").into()),
        Err(RunError::InputLost(kind)) => Err(format!("the keyboard was lost: {kind}").into()),
        Err(RunError::CommandsClosed(_)) => Ok(Left::Quit),
    }
}

/// Runs `review` on `terminal`, acting on each action it gives and
/// running it again, until it's left. The keys come from `events` the
/// whole time, so none is lost between one action and the next.
///
/// # Errors
///
/// [`nota_tui::run_review`]'s, if the terminal fails or the keyboard is
/// lost.
fn until_left<B: ratatui::backend::Backend>(
    terminal: &mut ratatui::Terminal<B>,
    review: &mut Review,
    data: &mut Data<'_>,
    events: &mpsc::Receiver<nota_tui::Event>,
) -> Result<Left, RunError<B::Error>> {
    loop {
        let action = nota_tui::run_review(terminal, review, events, &mut |page| {
            data.refresh(page);
        })?;
        if let Some(left) = data.act(action) {
            return Ok(left);
        }
    }
}

/// How unresolved words are drawn, from the value of [`UNRESOLVED`]:
/// `underline` underlines them; anything else, or nothing, highlights
/// them.
fn unresolved_style(value: Option<&str>) -> UnresolvedStyle {
    match value {
        Some("underline") => UnresolvedStyle::Underline,
        _ => UnresolvedStyle::Highlight,
    }
}

/// The aliases of each term session `id`'s packs offer, from the
/// `installed` packs; `None` if they can't be read, and the cards then
/// name the pack alone.
fn read_aliases(
    library: &Library,
    id: SessionId,
    installed: Result<Vec<Pack>, String>,
) -> Option<Aliases> {
    let installed = installed.ok()?;
    let terms = library
        .db()
        .with(|db| db.session_terms(id, &installed))
        .ok()?;
    Some(view::aliases(&terms))
}

/// Reads one session for Review, and writes what the user does on it.
struct Data<'a> {
    /// The library holding the session.
    library: &'a Library,
    /// The session.
    id: SessionId,
    /// How long Home says the session is, for the band.
    length: Option<Duration>,
    /// The aliases the cards name, if the packs could be read.
    aliases: Option<Aliases>,
    /// The app's clock, which times the reads.
    clock: &'a Arc<dyn Clock>,
    /// The calendar's time, which learned pairs record.
    wall: &'a dyn Fn() -> Option<WallTime>,
    /// Plays a card's moment.
    player: Box<dyn Player + 'a>,
    /// When the session was last read; `None` to read it at the next
    /// refresh.
    at: Option<SessionTime>,
    /// Why the last read failed, while reads fail.
    failed: Option<String>,
    /// What the last action, or the player, had to say.
    notice: Option<String>,
    /// The notice last given to the screen, so it's given again only
    /// when it changes: the screen may let a key dismiss one it has shown.
    shown: Option<String>,
    /// The card whose moment was last asked for, until it's stopped.
    playing: Option<nota_tui::CorrectionId>,
}

impl Data<'_> {
    /// Reads the session when due and gives it to `page`, with the notice
    /// to show: a failed read's, else the last action's or the player's.
    fn refresh(&mut self, page: &mut Review) {
        if let Some(refused) = self.player.refused() {
            self.notice = Some(refused);
        }
        self.stop_if_closed(page);
        let now = self.clock.now();
        let due = self
            .at
            .is_none_or(|at| now.checked_duration_since(at).unwrap_or_default() >= REFRESH);
        if due {
            self.at = Some(now);
            match self.read() {
                Ok(view) => {
                    apply(view, page);
                    self.failed = None;
                }
                Err(e) => self.failed = Some(format!("the session couldn't be read: {e}")),
            }
        }
        let notice = self.failed.clone().or_else(|| self.notice.clone());
        if notice != self.shown {
            self.shown.clone_from(&notice);
            page.set_notice(notice);
        }
    }

    /// Stops the moment playing once its card is no longer the one `page`
    /// shows: answered, moved off, or hidden by the Terms tab.
    fn stop_if_closed(&mut self, page: &Review) {
        if self.playing.is_some() && self.playing != page.shown_card() {
            self.player.stop();
            self.playing = None;
        }
    }

    /// The session as Review shows it, now.
    fn read(&self) -> Result<View, StoreError> {
        let stored = self.library.db().with(|db| view::read(db, self.id))?;
        Ok(view::view(&stored, self.aliases.as_ref(), self.length))
    }

    /// Acts on `action`: writes a correction, or plays a moment, and has
    /// the session read again at once. Gives how Review is left, if the
    /// action leaves it.
    fn act(&mut self, action: ReviewAction) -> Option<Left> {
        match action {
            ReviewAction::Home => return Some(Left::Home),
            ReviewAction::Quit => return Some(Left::Quit),
            ReviewAction::Play(card) => self.notice = self.play(card),
            action => {
                self.notice = self
                    .correct(&action)
                    .err()
                    .map(|e| format!("the change couldn't be saved: {e}"));
            }
        }
        self.at = None;
        None
    }

    /// Writes the correction `action` makes, if it makes one.
    fn correct(&self, action: &ReviewAction) -> Result<(), Unsaved> {
        let stored = self.library.db().with(|db| view::read(db, self.id))?;
        let Some(correction) = act::correction(action, &stored)? else {
            return Ok(());
        };
        let at = (self.wall)().ok_or(Unsaved::NoTime)?;
        self.library
            .db()
            .with(|db| db.correct(self.id, &correction, at))?;
        Ok(())
    }

    /// Asks the player for the moment of `card`'s first word, or says why
    /// it can't be asked for.
    fn play(&mut self, card: nota_tui::CorrectionId) -> Option<String> {
        let stored = match self.library.db().with(|db| view::read(db, self.id)) {
            Ok(stored) => stored,
            Err(e) => return Some(format!("can't play now: {e}")),
        };
        let Ok(proposal) = act::proposal(&stored.proposals, card) else {
            return Some("can't play now: that word isn't in this session".to_owned());
        };
        let chunks = view::chunks(stored.lines.as_deref().unwrap_or_default());
        let Some(at) = view::time_of(proposal, &chunks) else {
            return Some("can't play now: that word has no time in the recording".to_owned());
        };
        self.player.play(proposal.proposed.chunk.track, at);
        self.playing = Some(card);
        None
    }
}

/// Gives `page` what `view` holds.
fn apply(view: View, page: &mut Review) {
    page.set_text(view.text);
    page.set_cards(view.cards);
    page.set_terms(view.terms, view.running);
    page.set_counts(view.counts);
    page.set_band(view.band);
    page.set_notes(view.notes);
}
