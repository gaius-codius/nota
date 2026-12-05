//! Playing a card's moment from Review: about five seconds of the track
//! around its word.
//!
//! **Off the drawing thread.** [`play_moment`] reads and decodes whole
//! segments and may wait on the audio server, so [`Moments`] does it on a
//! thread of its own (`nota-playback`), started at the first `space`. The
//! thread keeps the moment playing ([`Playback`]) until it has played out,
//! another moment is asked for, or Review closes, and sends any refusal
//! back for the screen to show.
//!
//! **The recording lock.** A [`Playback`] holds the library's recording
//! lock, so no recording can start while it's kept. Dropping [`Moments`]
//! (Review closing) waits for the thread to let it go, so `r` on Home
//! right after `esc` isn't refused.

use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use nota_core::{SessionId, SessionTime, TrackId};
use nota_recorder::fs::StdFs;
use nota_recorder::playback::{Output, OutputStream, Playback, PlaybackError, play_moment};
use nota_recorder::session::SessionDir;
use nota_store::Store;

use crate::library::Library;

/// How often the playback thread looks whether its moment has played out:
/// a moment it no longer plays still holds the recording lock until then.
const POLL: Duration = Duration::from_millis(100);

/// What plays a card's moment for Review.
pub(super) trait Player {
    /// Plays about five seconds of `track` around `at`, in place of any
    /// moment playing. A refusal comes back from [`Player::refused`].
    fn play(&mut self, track: TrackId, at: SessionTime);

    /// Why the last moment asked for couldn't be played, once, if it
    /// couldn't.
    fn refused(&mut self) -> Option<String>;
}

/// A moment to play.
#[derive(Debug, Clone, Copy)]
struct Moment {
    /// The track.
    track: TrackId,
    /// The session time it's around.
    at: SessionTime,
}

/// The playback thread, once it's started.
struct Running {
    /// Where moments are asked for; dropping it ends the thread.
    asks: Sender<Moment>,
    /// The thread, waited for once Review closes.
    thread: JoinHandle<()>,
}

/// Plays a session's moments on the default output, on a thread of its
/// own.
pub(super) struct Moments {
    /// The library the session is in.
    library: Library,
    /// The session.
    id: SessionId,
    /// The thread, once a moment has been asked for.
    running: Option<Running>,
    /// Where the thread sends refusals.
    told: Sender<String>,
    /// Where they're read.
    refusals: Receiver<String>,
}

impl Moments {
    /// A player of session `id`'s moments, in `library`; no thread runs
    /// until a moment is asked for.
    pub(super) fn new(library: &Library, id: SessionId) -> Self {
        let (told, refusals) = mpsc::channel();
        Self {
            library: library.clone(),
            id,
            running: None,
            told,
            refusals,
        }
    }

    /// The thread's sender, starting the thread first if it isn't running.
    fn asks(&mut self) -> Result<&Sender<Moment>, String> {
        if self.running.is_none() {
            let (asks, moments) = mpsc::channel();
            let (library, id, told) = (self.library.clone(), self.id, self.told.clone());
            let thread = thread::Builder::new()
                .name("nota-playback".into())
                .spawn(move || serve(&library, id, &moments, &told))
                .map_err(|e| format!("can't play now: {e}"))?;
            self.running = Some(Running { asks, thread });
        }
        self.running
            .as_ref()
            .map(|running| &running.asks)
            .ok_or_else(|| "can't play now".to_owned())
    }
}

impl Player for Moments {
    fn play(&mut self, track: TrackId, at: SessionTime) {
        let sent = self.asks().and_then(|asks| {
            asks.send(Moment { track, at })
                .map_err(|_| "can't play now: the player stopped".to_owned())
        });
        if let Err(why) = sent {
            // The thread is gone, if it ever ran: start a new one next time.
            self.running = None;
            let _ = self.told.send(why);
        }
    }

    fn refused(&mut self) -> Option<String> {
        self.refusals.try_iter().last()
    }
}

impl Drop for Moments {
    fn drop(&mut self) {
        if let Some(Running { asks, thread }) = self.running.take() {
            // Its sender gone, the thread drops the moment playing, and with
            // it the recording lock, and ends.
            drop(asks);
            let _ = thread.join();
        }
    }
}

/// The playback thread: plays each moment asked for on `moments`, keeping
/// it until it has played out, another is asked for, or the asking side is
/// gone, and sends each refusal to `told`.
fn serve(library: &Library, id: SessionId, moments: &Receiver<Moment>, told: &Sender<String>) {
    let output = output();
    let mut playing = None;
    while let Some(moment) = next(moments, &mut playing) {
        // The last moment's locks go before this one takes them.
        playing = None;
        match play(library, id, moment, &output) {
            Ok(playback) => playing = Some(playback),
            Err(e) => {
                let _ = told.send(e.to_string());
            }
        }
    }
}

/// The next moment asked for, dropping `playing` once it has played out;
/// `None` once the asking side is gone.
fn next<S: OutputStream>(
    moments: &Receiver<Moment>,
    playing: &mut Option<Playback<StdFs, S>>,
) -> Option<Moment> {
    loop {
        match playing {
            Some(playback) if !playback.finished() => match moments.recv_timeout(POLL) {
                Ok(moment) => return Some(moment),
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return None,
            },
            _ => {
                *playing = None;
                return moments.recv().ok();
            }
        }
    }
}

/// Plays `moment` of session `id` in `library` on `output`, reading the
/// library through a connection of its own so the screen's reads don't
/// wait for the decoding.
fn play<O: Output>(
    library: &Library,
    id: SessionId,
    moment: Moment,
    output: &O,
) -> Result<Playback<StdFs, O::Stream>, PlaybackError> {
    let store = Store::open(&library.db_path()).map_err(PlaybackError::Store)?;
    let audio = library.session(id).audio();
    play_moment(
        &library.recordings_on(StdFs),
        &SessionDir::new(id, StdFs, &audio),
        &store,
        moment.track,
        moment.at,
        output,
    )
}

/// The default output device.
#[cfg(target_os = "linux")]
fn output() -> nota_recorder::playback::CpalOutput {
    nota_recorder::playback::CpalOutput::detect()
}

/// No output: playing works on Linux only, so every moment is refused as
/// having no output device.
#[cfg(not(target_os = "linux"))]
const fn output() -> NoOutput {
    NoOutput
}

/// An output with no device, for where nothing plays.
#[cfg(not(target_os = "linux"))]
struct NoOutput;

/// What [`NoOutput`] would play: nothing ever does.
#[cfg(not(target_os = "linux"))]
enum NoStream {}

#[cfg(not(target_os = "linux"))]
impl Output for NoOutput {
    type Stream = NoStream;

    fn start(
        &self,
        _samples: &[i16],
        _rate: nota_core::SampleRate,
    ) -> Result<NoStream, nota_recorder::playback::OutputError> {
        Err(nota_recorder::playback::OutputError::NoDevice)
    }
}

#[cfg(not(target_os = "linux"))]
impl OutputStream for NoStream {
    fn finished(&self) -> bool {
        match *self {}
    }
}
