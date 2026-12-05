//! Playing a card's moment from Review: about five seconds of the track
//! around its word.
//!
//! **Off the drawing thread.** [`play_moment`] reads and decodes whole
//! segments and may wait on the audio server, so [`Moments`] does it on a
//! thread of its own (`nota-playback`), started at the first `space`. The
//! thread keeps the moment playing ([`Playback`]) until it has played out,
//! another moment is asked for, it's told to stop (its card closed), or
//! Review closes, and sends any refusal back for the screen to show. Asks
//! that queued while it was busy are passed over for the newest.
//!
//! **The recording lock.** A [`Playback`] holds the library's recording
//! lock, so no recording can start while it's kept. Dropping [`Moments`]
//! (Review closing) waits for the thread to let it go, so `r` on Home
//! right after `esc` isn't refused.

use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender, TryRecvError};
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

    /// Stops the moment playing, if one is, letting its recording lock go.
    fn stop(&mut self);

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

/// What the playback thread is asked to do.
#[derive(Debug, Clone, Copy)]
enum Ask {
    /// Play this moment, in place of any playing.
    Play(Moment),
    /// Stop the moment playing.
    Stop,
}

/// The playback thread, once it's started.
struct Running {
    /// Where moments are asked for; dropping it ends the thread.
    asks: Sender<Ask>,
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
    fn asks(&mut self) -> Result<&Sender<Ask>, String> {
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
            asks.send(Ask::Play(Moment { track, at }))
                .map_err(|_| "can't play now: the player stopped".to_owned())
        });
        if let Err(why) = sent {
            // The thread is gone, if it ever ran: start a new one next time.
            self.running = None;
            let _ = self.told.send(why);
        }
    }

    fn stop(&mut self) {
        // With no thread, nothing plays: don't start one to say so.
        let Some(running) = &self.running else {
            return;
        };
        if running.asks.send(Ask::Stop).is_err() {
            self.running = None;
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

/// The playback thread: plays each moment asked for on `asks`, keeping it
/// until it has played out, another is asked for, it's told to stop, or
/// the asking side is gone, and sends each refusal to `told`.
fn serve(library: &Library, id: SessionId, asks: &Receiver<Ask>, told: &Sender<String>) {
    let output = output();
    let mut playing = None;
    while let Some(ask) = next(asks, &mut playing) {
        // The last moment's locks go before another takes them.
        playing = None;
        let Ask::Play(moment) = ask else {
            continue;
        };
        match play(library, id, moment, &output) {
            Ok(playback) => playing = Some(playback),
            Err(e) => {
                let _ = told.send(e.to_string());
            }
        }
    }
}

/// The next thing asked on `asks`, dropping `playing` once it has played
/// out; `None` once the asking side is gone.
fn next<S: OutputStream>(
    asks: &Receiver<Ask>,
    playing: &mut Option<Playback<StdFs, S>>,
) -> Option<Ask> {
    loop {
        let ask = match playing {
            Some(playback) if !playback.finished() => match asks.recv_timeout(POLL) {
                Ok(ask) => ask,
                Err(RecvTimeoutError::Timeout) => continue,
                Err(RecvTimeoutError::Disconnected) => return None,
            },
            _ => {
                *playing = None;
                asks.recv().ok()?
            }
        };
        return newest(asks, ask);
    }
}

/// The newest of `ask` and what's queued after it on `asks`: a moment
/// asked for while another was being read and decoded is passed over for
/// a later one. `None` if the asking side is gone, so nothing queued is
/// played as Review closes.
fn newest<T>(asks: &Receiver<T>, mut ask: T) -> Option<T> {
    loop {
        match asks.try_recv() {
            Ok(later) => ask = later,
            Err(TryRecvError::Empty) => return Some(ask),
            Err(TryRecvError::Disconnected) => return None,
        }
    }
}

/// Plays `moment` of session `id` in `library` on `output`, reading the
/// library through a connection of its own so the screen's reads don't
/// wait for the decoding. The connection is opened as the library is,
/// never creating or upgrading it: playing only reads.
fn play<O: Output>(
    library: &Library,
    id: SessionId,
    moment: Moment,
    output: &O,
) -> Result<Playback<StdFs, O::Stream>, PlaybackError> {
    let store = Store::open_as_is(&library.db_path()).map_err(PlaybackError::Store)?;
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

#[cfg(test)]
mod tests {
    use super::*;

    /// Asks queued behind the one read are passed over for the newest.
    #[test]
    fn the_newest_ask_queued_wins() {
        let (asks, queue) = mpsc::channel();
        for n in [2, 3] {
            asks.send(n).unwrap();
        }
        assert_eq!(newest(&queue, 1), Some(3));
    }

    /// Once the asking side is gone, nothing queued is played.
    #[test]
    fn nothing_queued_plays_once_the_asking_side_is_gone() {
        let (asks, queue) = mpsc::channel();
        asks.send(2).unwrap();
        drop(asks);
        assert_eq!(newest(&queue, 1), None);
    }
}
