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

use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender, TryRecvError};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use nota_core::{SessionId, SessionTime, TrackId};
use nota_recorder::fs::StdFs;
use nota_recorder::playback::{Output, Playback, PlaybackError, play_moment};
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

/// What the playback thread runs: it serves the moments asked for on its
/// first argument and sends each refusal to its second, until the asking
/// side is gone.
type Serve = dyn Fn(&Receiver<Ask>, &Sender<String>) + Send + Sync;

/// Plays a session's moments on the default output, on a thread of its
/// own.
pub(super) struct Moments {
    /// What the thread runs, each time one is started.
    serve: Arc<Serve>,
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
        let library = library.clone();
        Self::serving(Arc::new(move |asks, told| run(&library, id, asks, told)))
    }

    /// A player whose thread runs `serve`; no thread runs until a moment
    /// is asked for.
    fn serving(serve: Arc<Serve>) -> Self {
        let (told, refusals) = mpsc::channel();
        Self {
            serve,
            running: None,
            told,
            refusals,
        }
    }

    /// The thread's sender, starting the thread first if it isn't running.
    fn asks(&mut self) -> Result<&Sender<Ask>, String> {
        if self.running.is_none() {
            let (asks, moments) = mpsc::channel();
            let (serve, told) = (Arc::clone(&self.serve), self.told.clone());
            let thread = thread::Builder::new()
                .name("nota-playback".into())
                .spawn(move || serve(&moments, &told))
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

/// The playback thread of session `id` in `library`: plays each moment
/// asked for on `asks` on the default output, and sends each refusal to
/// `told`.
fn run(library: &Library, id: SessionId, asks: &Receiver<Ask>, told: &Sender<String>) {
    let output = output();
    serve(
        asks,
        told,
        |moment| play(library, id, moment, &output),
        Playback::finished,
    );
}

/// Serves `asks`: plays each moment asked for with `play`, keeping what it
/// gives until `finished` says it has played out, another is asked for,
/// it's told to stop, or the asking side is gone, and sends each refusal
/// to `told`.
fn serve<P>(
    asks: &Receiver<Ask>,
    told: &Sender<String>,
    mut play: impl FnMut(Moment) -> Result<P, PlaybackError>,
    finished: impl Fn(&P) -> bool,
) {
    let mut playing = None;
    while let Some(ask) = next(asks, &mut playing, &finished) {
        // The last moment's locks go before another takes them.
        playing = None;
        let Ask::Play(moment) = ask else {
            continue;
        };
        match play(moment) {
            Ok(playback) => playing = Some(playback),
            Err(e) => {
                let _ = told.send(e.to_string());
            }
        }
    }
}

/// The next thing asked on `asks`, dropping `playing` once `finished` says
/// it has played out; `None` once the asking side is gone.
fn next<P>(
    asks: &Receiver<Ask>,
    playing: &mut Option<P>,
    finished: impl Fn(&P) -> bool,
) -> Option<Ask> {
    loop {
        let ask = match playing {
            Some(playback) if !finished(playback) => match asks.recv_timeout(POLL) {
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
/// having no output device, once its audio has been read.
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

// Each method carries its own cfg as well as its impl's, so the mutants
// they make, which no Linux build has, can be pinned in
// .cargo/mutants.toml (scripts/check-mutants-pins.sh reads a function's
// own attributes).
#[cfg(not(target_os = "linux"))]
impl Output for NoOutput {
    type Stream = NoStream;

    #[cfg(not(target_os = "linux"))]
    fn start(
        &self,
        _samples: &[i16],
        _rate: nota_core::SampleRate,
    ) -> Result<NoStream, nota_recorder::playback::OutputError> {
        Err(nota_recorder::playback::OutputError::NoDevice)
    }
}

#[cfg(not(target_os = "linux"))]
impl nota_recorder::playback::OutputStream for NoStream {
    #[cfg(not(target_os = "linux"))]
    fn finished(&self) -> bool {
        match *self {}
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc::RecvTimeoutError;

    use nota_core::{
        Clock, Drift, EpochAnchor, EpochId, SampleIndex, SampleRange, SampleRate, SystemClock,
    };
    use nota_store::{NewSession, SegmentRow, Sha256Digest};

    use super::*;
    use crate::app::tests::TestDir;

    const MIC: TrackId = TrackId::new(0);

    /// How long a test waits for the playback thread before failing.
    const BOUND: Duration = Duration::from_secs(10);

    /// What a [`Fake`] moment saw happen to it.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum Seen {
        /// It started playing.
        Started,
        /// It was asked whether it had played out.
        Asked,
        /// It was dropped, its locks let go.
        Dropped,
    }

    /// A moment playing that tells the test what happens to it.
    struct Fake {
        /// What it answers when asked whether it has played out.
        finished: bool,
        /// How long its drop takes, standing in for a sound stopping.
        slow: Option<Duration>,
        /// Where it says what happened.
        seen: Sender<Seen>,
    }

    impl Drop for Fake {
        fn drop(&mut self) {
            if let Some(slow) = self.slow {
                pause(slow);
            }
            let _ = self.seen.send(Seen::Dropped);
        }
    }

    /// Waits on a channel nothing sends on: a pause that isn't a sleep.
    fn pause(d: Duration) {
        let (_keep, never) = mpsc::channel::<()>();
        let _ = never.recv_timeout(d);
    }

    /// A player whose moments are [`Fake`]s answering `finished`, each
    /// taking `slow` to drop, with what they see.
    fn fakes(finished: bool, slow: Option<Duration>) -> (Moments, Receiver<Seen>) {
        let (seen, events) = mpsc::channel();
        let serve_fakes = move |asks: &Receiver<Ask>, told: &Sender<String>| {
            let start = |_: Moment| {
                let _ = seen.send(Seen::Started);
                Ok(Fake {
                    finished,
                    slow,
                    seen: seen.clone(),
                })
            };
            let ask = |fake: &Fake| {
                let _ = fake.seen.send(Seen::Asked);
                fake.finished
            };
            serve(asks, told, start, ask);
        };
        (Moments::serving(Arc::new(serve_fakes)), events)
    }

    /// What `events` says until `want` has been seen `times` times, failing
    /// if that takes longer than [`BOUND`].
    fn until(events: &Receiver<Seen>, want: Seen, times: usize) -> Vec<Seen> {
        let clock = SystemClock::start().unwrap();
        let mut seen = Vec::new();
        while seen.iter().filter(|&&s| s == want).count() < times {
            let left = BOUND.saturating_sub(clock.now().elapsed());
            match events.recv_timeout(left) {
                Ok(s) => seen.push(s),
                Err(RecvTimeoutError::Timeout | RecvTimeoutError::Disconnected) => {
                    panic!("never saw {want:?} {times} times: {seen:?}")
                }
            }
        }
        seen
    }

    /// Asks `moments` for its refusal until one comes, failing after
    /// [`BOUND`].
    fn refusal(moments: &mut Moments) -> String {
        let clock = SystemClock::start().unwrap();
        loop {
            if let Some(why) = moments.refused() {
                return why;
            }
            assert!(clock.now().elapsed() < BOUND, "no refusal came");
            pause(Duration::from_millis(20));
        }
    }

    /// `secs` seconds into the session.
    const fn secs(secs: u64) -> SessionTime {
        SessionTime::from_nanos(secs * 1_000_000_000)
    }

    /// A library in `dir` with one session whose microphone recorded ten
    /// seconds from the start, listed but with no file saved.
    fn unsaved(dir: &TestDir) -> (Library, SessionId) {
        let library = Library::open(&dir.0).unwrap();
        let id = library.create().unwrap().id;
        let anchor = EpochAnchor {
            id: EpochId::new(0),
            start: SessionTime::ZERO,
            first_sample: SampleIndex::ZERO,
            rate: SampleRate::SPEECH,
            drift: Drift::ZERO,
        };
        let ten_seconds = u64::from(SampleRate::SPEECH.hz()) * 10;
        let segment = SegmentRow::new(
            MIC,
            EpochId::new(0),
            SampleRange::new(SampleIndex::ZERO, SampleIndex::new(ten_seconds)).unwrap(),
            Sha256Digest::new([0; 32]),
        )
        .unwrap();
        library
            .db()
            .with(|db| {
                db.create_session(&NewSession::bare(id))?;
                db.insert_epoch(id, MIC, &anchor)?;
                db.insert_segment(id, &segment)
            })
            .unwrap();
        (library, id)
    }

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

    /// A moment whose audio isn't saved is refused on the screen once, with
    /// why, by the player Review uses. It fails on reading the audio, so
    /// nothing reaches the output.
    #[test]
    fn a_moment_whose_audio_isnt_saved_is_refused_once() {
        let dir = TestDir::new("play-unsaved");
        let (library, id) = unsaved(&dir);
        let mut moments = Moments::new(&library, id);
        moments.play(MIC, secs(5));
        assert_eq!(
            refusal(&mut moments),
            "a saved segment can't be played: couldn't be read: No such file or directory (os error 2)"
        );
        // The refusal is given once: the next look finds none.
        assert_eq!(moments.refused(), None);
    }

    /// A moment that has played out is let go without another ask, so its
    /// recording lock doesn't outlast the sound.
    #[test]
    fn a_moment_played_out_is_let_go() {
        let (mut moments, events) = fakes(true, None);
        moments.play(MIC, secs(5));
        assert_eq!(
            until(&events, Seen::Dropped, 1),
            [Seen::Started, Seen::Asked, Seen::Dropped]
        );
    }

    /// A moment still playing is kept while the thread waits for the next
    /// ask: it's asked again and again whether it has played out.
    #[test]
    fn a_moment_still_playing_is_kept() {
        let (mut moments, events) = fakes(false, None);
        moments.play(MIC, secs(5));
        // A second look means the thread kept it through a whole wait.
        assert_eq!(
            until(&events, Seen::Asked, 2),
            [Seen::Started, Seen::Asked, Seen::Asked]
        );
    }

    /// Stopping lets the moment playing go, though it hasn't played out.
    #[test]
    fn stopping_lets_the_moment_go() {
        let (mut moments, events) = fakes(false, None);
        moments.play(MIC, secs(5));
        until(&events, Seen::Asked, 1);
        moments.stop();
        // The wait is the check: unfinished, the moment is dropped only
        // because it was told to stop, and `until` fails if it never is.
        until(&events, Seen::Dropped, 1);
    }

    /// Dropping the player (Review closing) returns only once the moment
    /// playing is let go, so a recording started right after isn't
    /// refused.
    #[test]
    fn closing_waits_for_the_moment_to_be_let_go() {
        let (mut moments, events) = fakes(false, Some(Duration::from_secs(1)));
        moments.play(MIC, secs(5));
        until(&events, Seen::Asked, 1);
        drop(moments);
        // The moment's drop takes a second: had the player not waited for
        // it, it wouldn't be done yet.
        let left: Vec<Seen> = events.try_iter().collect();
        assert_eq!(left.last(), Some(&Seen::Dropped), "{left:?}");
    }
}
