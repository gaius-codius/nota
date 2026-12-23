//! One track's audio that the engine hasn't confirmed yet, and the last of
//! what it has: what to send again after a restart, and the checks on the
//! engine's replies about it.
//!
//! Invariants:
//! - entries are in the order the recorder sent them, and every sample in
//!   them is unconfirmed;
//! - text is passed on only once the engine confirms past its end, so a
//!   transcript that the engine dies before confirming is dropped and
//!   redone after the restart, never delivered twice;
//! - confirmed audio is sent again only as context ([`Context`]), which the
//!   engine never answers, and dropped audio isn't sent again at all;
//! - a reply that doesn't fit what was sent (text that doesn't start at
//!   the first unconfirmed sample, a confirmation that goes back, or past
//!   the audio sent, or into a gap between streams) is a protocol
//!   violation.

use std::collections::VecDeque;

use nota_core::messages::{AudioChunk, CONTEXT_STEP, ToEngine, Transcript};
use nota_core::protocol::MAX_AUDIO_SAMPLES;
use nota_core::{SampleCount, SampleIndex, SampleRange, SampleRate, SessionTime, TrackId};

/// One thing to send for the track.
#[derive(Debug)]
enum Entry {
    Audio {
        chunk: AudioChunk,
        /// When the current engine was sent it; `None` if not yet.
        sent_at: Option<SessionTime>,
    },
    /// The end of a stream: the audio after it doesn't follow on.
    Flush { sent: bool },
}

/// A reply about this track that doesn't fit what was sent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Violation(pub(super) &'static str);

/// How much confirmed audio a restarted engine is sent as context, give or
/// take a [`CONTEXT_STEP`]: 30 s, which fits one frame. On two lectures, a
/// detector given 30 s or more found speech in every chunk an
/// uninterrupted one did, and most of its cuts were the same; 60 s was
/// little better.
const CONTEXT_LEN: SampleCount = SampleCount::new(16_000 * 30);

/// The last of the confirmed audio in the stream the engine is working on.
/// The next engine's speech detector hears it first, so that speech it
/// joins partway is still found, and its cuts fall as they would have.
#[derive(Debug)]
struct Context {
    /// The sample after the last one held.
    end: SampleIndex,
    /// The audio up to `end`. Its first sample is a whole number of
    /// [`CONTEXT_STEP`]s after the one the stream's detector started at.
    samples: VecDeque<i16>,
}

impl Context {
    /// Adds the audio of `chunk` before `up_to`, now confirmed, and lets go
    /// of the oldest past [`CONTEXT_LEN`].
    fn confirm(&mut self, chunk: &AudioChunk, up_to: SampleIndex) {
        let start = chunk.range().start();
        let count = usize::try_from(up_to.saturating_count_since(start).get())
            .unwrap_or(usize::MAX)
            .min(chunk.samples().len());
        self.samples.extend(&chunk.samples()[..count]);
        self.end = up_to.min(chunk.range().end());
        let step = CONTEXT_STEP.get();
        let over = (self.samples.len() as u64).saturating_sub(CONTEXT_LEN.get()) / step * step;
        self.samples.drain(..usize::try_from(over).unwrap_or(0));
    }

    /// Lets go of all of it: the stream has ended, or audio was dropped
    /// after it.
    fn clear(&mut self) {
        self.samples.clear();
    }

    /// The message that gives it to an engine about to be sent `next`, or
    /// `None` if there is none or `next` doesn't follow on from it.
    fn before(&self, next: &AudioChunk) -> Option<ToEngine> {
        if self.samples.is_empty() || self.end != next.range().start() {
            return None;
        }
        let start = self
            .end
            .saturating_sub(SampleCount::new(self.samples.len() as u64));
        let samples = self.samples.iter().copied().collect();
        AudioChunk::new(next.track(), start, SampleRate::SPEECH, samples).map(ToEngine::Context)
    }
}

/// The unconfirmed audio of one track.
#[derive(Debug)]
pub(super) struct Replay {
    track: TrackId,
    entries: VecDeque<Entry>,
    /// The confirmed audio just before `entries`, for the next engine.
    context: Context,
    /// The current engine has been sent audio since the last flush it was
    /// sent, so its detector has the stream's context already.
    streaming: bool,
    /// Transcripts waiting for their confirmation, in order.
    held: Vec<Transcript>,
    /// The sample after the last audio pushed.
    next: Option<SampleIndex>,
    /// Samples in `entries`.
    unconfirmed: SampleCount,
    /// Audio has been pushed since the last flush, so the engine may hold
    /// an open stream even when everything is confirmed.
    open: bool,
    /// When the latest audio was pushed.
    last_audio: Option<SessionTime>,
    /// The first unconfirmed sample when the engine last failed, and how
    /// many failures in a row it has stood still for.
    stuck_at: Option<SampleIndex>,
    strikes: u32,
}

impl Replay {
    pub(super) const fn new(track: TrackId) -> Self {
        Self {
            track,
            entries: VecDeque::new(),
            context: Context {
                end: SampleIndex::new(0),
                samples: VecDeque::new(),
            },
            streaming: false,
            held: Vec::new(),
            next: None,
            unconfirmed: SampleCount::ZERO,
            open: false,
            last_audio: None,
            stuck_at: None,
            strikes: 0,
        }
    }

    /// Adds audio. The caller has checked it doesn't start before the end
    /// of the audio pushed before; if it starts after, the stream before is flushed
    /// first. Audio longer than one frame can carry is split.
    pub(super) fn push_audio(&mut self, chunk: &AudioChunk, now: SessionTime) {
        if chunk.samples().is_empty() {
            return;
        }
        self.last_audio = Some(now);
        if self.next.is_some_and(|next| chunk.range().start() > next) {
            self.push_flush();
        }
        let mut at = chunk.range().start();
        for part in chunk.samples().chunks(MAX_AUDIO_SAMPLES) {
            let Some(piece) = AudioChunk::new(self.track, at, chunk.rate(), part.to_vec()) else {
                // Can't happen: the whole chunk's range didn't overflow.
                break;
            };
            at = piece.range().end();
            self.unconfirmed = self.unconfirmed.saturating_add(piece.range().len());
            self.entries.push_back(Entry::Audio {
                chunk: piece,
                sent_at: None,
            });
        }
        self.next = Some(chunk.range().end());
        self.open = true;
    }

    /// Asks the engine to transcribe what it holds now.
    pub(super) fn push_flush(&mut self) {
        if self.open {
            self.entries.push_back(Entry::Flush { sent: false });
            self.open = false;
        }
    }

    /// When the latest audio came, if the stream it's in is still open.
    pub(super) fn idle_since(&self) -> Option<SessionTime> {
        self.last_audio.filter(|_| self.open)
    }

    /// Notes that the engine failed. Returns whether it has now failed
    /// `limit` times in a row on this track's audio: sent to it each time,
    /// with the first unconfirmed sample never moving. A failure with none
    /// of the track's audio sent (an engine that died before hello, say)
    /// says nothing about it, and leaves the count as it was.
    pub(super) fn note_failure(&mut self, limit: u32) -> bool {
        if self.oldest_sent().is_none() {
            return false;
        }
        let first = self.first_unconfirmed();
        if first != self.stuck_at {
            self.strikes = 0;
            self.stuck_at = first;
        }
        self.strikes += 1;
        let poisoned = self.strikes >= limit;
        if poisoned {
            self.strikes = 0;
        }
        poisoned
    }

    /// Counts this track as one failure short of `limit`, still stuck where
    /// it is: the next failure with its first unconfirmed sample unmoved
    /// reaches the limit.
    pub(super) const fn hold_as_suspect(&mut self, limit: u32) {
        self.strikes = limit.saturating_sub(1);
    }

    /// Drops `count` samples of the oldest audio, or all of it if there's
    /// less, splitting the entry the end falls in: the engines keep
    /// failing on it. The context goes with it: what comes next no longer
    /// follows on from it, and it may be what they failed on. Returns the
    /// ranges dropped.
    pub(super) fn skip(&mut self, count: SampleCount) -> Vec<SampleRange> {
        let mut dropped: Vec<SampleRange> = Vec::new();
        let mut left = count.get();
        while left > 0 {
            let Some(front) = self.entries.front_mut() else {
                break;
            };
            self.context.clear();
            if let Entry::Audio { chunk, .. } = front {
                let range = chunk.range();
                if range.len().get() > left {
                    let Some(at) = range.start().checked_add(SampleCount::new(left)) else {
                        break;
                    };
                    let Some(rest) = split_at(chunk, at) else {
                        break;
                    };
                    *chunk = rest;
                    self.unconfirmed = self.unconfirmed.saturating_sub(SampleCount::new(left));
                    if let Some(gone) = SampleRange::new(range.start(), at) {
                        join(&mut dropped, gone);
                    }
                    break;
                }
                self.unconfirmed = self.unconfirmed.saturating_sub(range.len());
                left -= range.len().get();
                join(&mut dropped, range);
            }
            self.entries.pop_front();
        }
        if !dropped.is_empty() {
            self.held.clear();
        }
        dropped
    }

    /// Everything not yet sent to the current engine, in order, marked as
    /// sent at `now`. If that starts partway through a stream the engine
    /// hasn't been sent any of, the stream's context comes first.
    pub(super) fn take_unsent(&mut self, now: SessionTime) -> Vec<ToEngine> {
        let mut out = Vec::new();
        for (k, entry) in self.entries.iter_mut().enumerate() {
            match entry {
                Entry::Audio { chunk, sent_at } if sent_at.is_none() => {
                    *sent_at = Some(now);
                    // Only for the first entry: a flush before the audio
                    // means it starts a stream of its own.
                    if k == 0 && !self.streaming {
                        out.extend(self.context.before(chunk));
                    }
                    self.streaming = true;
                    out.push(ToEngine::Audio(chunk.clone()));
                }
                Entry::Flush { sent } if !*sent => {
                    *sent = true;
                    self.streaming = false;
                    out.push(ToEngine::Flush { track: self.track });
                }
                Entry::Audio { .. } | Entry::Flush { .. } => {}
            }
        }
        out
    }

    /// The engine is gone: nothing has been sent to the next one, and text
    /// it didn't confirm is dropped.
    pub(super) fn reset_sent(&mut self) {
        self.held.clear();
        self.streaming = false;
        for entry in &mut self.entries {
            match entry {
                Entry::Audio { sent_at, .. } => *sent_at = None,
                Entry::Flush { sent } => *sent = false,
            }
        }
    }

    /// When the oldest audio the current engine hasn't confirmed was sent.
    pub(super) fn oldest_sent(&self) -> Option<SessionTime> {
        self.entries.iter().find_map(|entry| match entry {
            Entry::Audio { sent_at, .. } => *sent_at,
            Entry::Flush { .. } => None,
        })
    }

    /// The first unconfirmed sample.
    fn first_unconfirmed(&self) -> Option<SampleIndex> {
        self.entries.iter().find_map(|entry| match entry {
            Entry::Audio { chunk, .. } => Some(chunk.range().start()),
            Entry::Flush { .. } => None,
        })
    }

    /// The end of the stream the engine is working on: the run of sent
    /// audio from the first unconfirmed sample that follows on without a
    /// gap, a flush, or audio not yet sent. Replies can't reach past it.
    fn sent_run_end(&self) -> Option<SampleIndex> {
        let mut end = None;
        for entry in self
            .entries
            .iter()
            .skip_while(|e| matches!(e, Entry::Flush { .. }))
        {
            match entry {
                Entry::Audio {
                    chunk,
                    sent_at: Some(_),
                } if end.is_none_or(|end| end == chunk.range().start()) => {
                    end = Some(chunk.range().end());
                }
                Entry::Audio { .. } | Entry::Flush { .. } => break,
            }
        }
        end
    }

    /// Text from the engine. It's held until confirmed.
    pub(super) fn on_transcript(&mut self, transcript: Transcript) -> Result<(), Violation> {
        let expected = self
            .held
            .last()
            .map(|t| t.range().end())
            .or_else(|| self.first_unconfirmed())
            .ok_or(Violation("text for audio not sent"))?;
        if transcript.range().start() != expected {
            return Err(Violation(
                "text doesn't start at the first unconfirmed sample",
            ));
        }
        let past = self
            .sent_run_end()
            .is_none_or(|end| transcript.range().end() > end);
        if past {
            return Err(Violation("text past the audio sent"));
        }
        self.held.push(transcript);
        Ok(())
    }

    /// The engine confirms everything before `up_to`. Returns the text that
    /// is now final, in order.
    pub(super) fn on_confirmed(
        &mut self,
        up_to: SampleIndex,
    ) -> Result<Vec<Transcript>, Violation> {
        let first = self
            .first_unconfirmed()
            .ok_or(Violation("confirmed audio not sent"))?;
        if up_to <= first {
            return Err(Violation("confirmed position goes back"));
        }
        if self.sent_run_end().is_none_or(|end| up_to > end) {
            return Err(Violation("confirmed past the audio sent"));
        }
        if self.held.iter().any(|t| t.range().end() > up_to) {
            return Err(Violation("text runs past its confirmation"));
        }
        self.confirm(up_to);
        Ok(std::mem::take(&mut self.held))
    }

    /// Moves everything before `up_to` to the context, splitting the audio
    /// entry it falls in, and drops any sent flush markers left at the
    /// front, each with the context of the stream it ended.
    fn confirm(&mut self, up_to: SampleIndex) {
        while let Some(front) = self.entries.front_mut() {
            match front {
                Entry::Flush { sent: true } => self.context.clear(),
                Entry::Flush { sent: false } => break,
                Entry::Audio { chunk, .. } => {
                    let range = chunk.range();
                    if range.start() >= up_to {
                        break;
                    }
                    self.context.confirm(chunk, up_to);
                    if range.end() > up_to {
                        if let Some(rest) = split_at(chunk, up_to) {
                            let done = range.len().get() - rest.range().len().get();
                            self.unconfirmed =
                                self.unconfirmed.saturating_sub(SampleCount::new(done));
                            *chunk = rest;
                        }
                        break;
                    }
                    self.unconfirmed = self.unconfirmed.saturating_sub(range.len());
                }
            }
            self.entries.pop_front();
        }
    }

    /// Drops the oldest audio until exactly `keep` samples are left (or
    /// fewer, if there were), splitting the entry the cut falls in, while
    /// no engine is running. Returns the ranges dropped, never transcribed.
    pub(super) fn trim(&mut self, keep: SampleCount) -> Vec<SampleRange> {
        let over = self.unconfirmed.saturating_sub(keep);
        self.skip(over)
    }

    /// How many samples are unconfirmed.
    pub(super) const fn unconfirmed(&self) -> SampleCount {
        self.unconfirmed
    }
}

/// The part of `chunk` from `at` on, if `at` falls inside it.
fn split_at(chunk: &AudioChunk, at: SampleIndex) -> Option<AudioChunk> {
    let range = chunk.range();
    if at <= range.start() || at >= range.end() {
        return None;
    }
    let kept = range.end().checked_count_since(at)?;
    let skip = chunk
        .samples()
        .len()
        .checked_sub(usize::try_from(kept.get()).ok()?)?;
    let rest = chunk.samples().get(skip..)?.to_vec();
    AudioChunk::new(chunk.track(), at, chunk.rate(), rest)
}

/// Adds `range` to `ranges`, merging it into the last if they touch.
fn join(ranges: &mut Vec<SampleRange>, range: SampleRange) {
    if let Some(last) = ranges.last_mut()
        && last.end() == range.start()
        && let Some(joined) = SampleRange::new(last.start(), range.end())
    {
        *last = joined;
        return;
    }
    ranges.push(range);
}

#[cfg(test)]
mod props;

#[cfg(test)]
mod tests {
    use nota_core::SampleRate;

    use super::*;

    const TRACK: TrackId = TrackId::new(1);

    fn chunk(from: u64, len: usize) -> AudioChunk {
        let samples = (0..len).map(|i| i16::try_from(i % 100).unwrap()).collect();
        AudioChunk::new(TRACK, SampleIndex::new(from), SampleRate::SPEECH, samples).unwrap()
    }

    fn at(n: u64) -> SampleIndex {
        SampleIndex::new(n)
    }

    fn t(from: u64, to: u64) -> Transcript {
        Transcript::new(
            TRACK,
            SampleRange::new(at(from), at(to)).unwrap(),
            format!("{from}-{to}"),
        )
        .unwrap()
    }

    fn sent(replay: &mut Replay) -> Vec<ToEngine> {
        replay.take_unsent(SessionTime::ZERO)
    }

    /// The context at the front of `frames`, taken off.
    fn context(frames: &mut Vec<ToEngine>) -> AudioChunk {
        match frames.remove(0) {
            ToEngine::Context(chunk) => chunk,
            other => panic!("no context before {other:?}"),
        }
    }

    fn starts(frames: &[ToEngine]) -> Vec<Option<u64>> {
        frames
            .iter()
            .map(|f| match f {
                ToEngine::Audio(c) => Some(c.range().start().get()),
                ToEngine::Flush { .. } => None,
                ToEngine::Context(c) => panic!("unexpected context {:?}", c.range()),
                ToEngine::Hotwords(_) => panic!("the replay sends no hotwords"),
            })
            .collect()
    }

    #[test]
    fn text_is_released_only_when_confirmed() {
        let mut replay = Replay::new(TRACK);
        replay.push_audio(&chunk(0, 10), SessionTime::ZERO);
        replay.push_audio(&chunk(10, 10), SessionTime::ZERO);
        sent(&mut replay);
        replay.on_transcript(t(0, 15)).unwrap();
        assert_eq!(replay.on_confirmed(at(15)).unwrap(), [t(0, 15)]);
        assert_eq!(replay.unconfirmed().get(), 5);
        assert_eq!(replay.first_unconfirmed(), Some(at(15)));
        // Confirmed silence releases nothing.
        assert_eq!(replay.on_confirmed(at(20)).unwrap(), []);
        assert_eq!(replay.unconfirmed().get(), 0);
        assert_eq!(replay.oldest_sent(), None);
    }

    #[test]
    fn a_restart_resends_from_the_first_unconfirmed_sample() {
        let mut replay = Replay::new(TRACK);
        replay.push_audio(&chunk(0, 10), SessionTime::ZERO);
        replay.push_audio(&chunk(10, 10), SessionTime::ZERO);
        assert_eq!(starts(&sent(&mut replay)), [Some(0), Some(10)]);
        replay.on_confirmed(at(4)).unwrap();
        // Text the engine didn't confirm before dying is dropped.
        replay.on_transcript(t(4, 12)).unwrap();
        replay.reset_sent();
        let mut resent = sent(&mut replay);
        // What was confirmed comes first, as context.
        assert_eq!(context(&mut resent).samples(), &chunk(0, 10).samples()[..4]);
        assert_eq!(starts(&resent), [Some(4), Some(10)]);
        let ToEngine::Audio(first) = &resent[0] else {
            panic!()
        };
        assert_eq!(first.samples(), &chunk(0, 10).samples()[4..]);
        // The redone text comes back once.
        replay.on_transcript(t(4, 20)).unwrap();
        assert_eq!(replay.on_confirmed(at(20)).unwrap(), [t(4, 20)]);
    }

    /// Each engine gets the context once, before the stream's first audio,
    /// even if everything was confirmed when the last one died.
    #[test]
    fn each_new_engine_gets_the_context_once() {
        let mut replay = Replay::new(TRACK);
        replay.push_audio(&chunk(100, 10), SessionTime::ZERO);
        sent(&mut replay);
        replay.on_confirmed(at(110)).unwrap();
        // The engine running has heard it.
        replay.push_audio(&chunk(110, 10), SessionTime::ZERO);
        assert_eq!(starts(&sent(&mut replay)), [Some(110)]);
        replay.on_confirmed(at(120)).unwrap();
        for _ in 0..2 {
            replay.reset_sent();
            assert!(sent(&mut replay).is_empty(), "context with no audio");
        }
        replay.push_audio(&chunk(120, 10), SessionTime::ZERO);
        let mut resent = sent(&mut replay);
        let given = context(&mut resent);
        assert_eq!(given.range(), SampleRange::new(at(100), at(120)).unwrap());
        assert_eq!(starts(&resent), [Some(120)]);
        replay.push_audio(&chunk(130, 10), SessionTime::ZERO);
        assert_eq!(starts(&sent(&mut replay)), [Some(130)]);
    }

    /// The context never crosses a flush: the stream after one starts
    /// afresh, even where its audio follows on.
    #[test]
    fn a_flush_ends_the_context() {
        let mut replay = Replay::new(TRACK);
        replay.push_audio(&chunk(0, 10), SessionTime::ZERO);
        sent(&mut replay);
        replay.on_confirmed(at(10)).unwrap();
        replay.push_flush();
        replay.push_audio(&chunk(10, 10), SessionTime::ZERO);
        // Not yet sent the flush, the engine dies.
        replay.reset_sent();
        assert_eq!(starts(&sent(&mut replay)), [None, Some(10)]);
        replay.on_confirmed(at(15)).unwrap();
        replay.reset_sent();
        let mut resent = sent(&mut replay);
        let given = context(&mut resent);
        assert_eq!(given.range(), SampleRange::new(at(10), at(15)).unwrap());
        assert_eq!(starts(&resent), [Some(15)]);
    }

    /// Dropped audio takes the context with it; a trim that drops nothing
    /// leaves it.
    #[test]
    fn a_skip_drops_the_context() {
        let mut replay = Replay::new(TRACK);
        replay.push_audio(&chunk(0, 20), SessionTime::ZERO);
        sent(&mut replay);
        replay.on_confirmed(at(5)).unwrap();
        replay.reset_sent();
        assert_eq!(replay.trim(SampleCount::new(15)), []);
        let mut resent = sent(&mut replay);
        assert_eq!(context(&mut resent).range().start(), at(0));
        replay.reset_sent();
        replay.skip(SampleCount::new(1));
        assert_eq!(starts(&sent(&mut replay)), [Some(6)]);
    }

    /// Past its length the context loses whole steps from its front, so it
    /// still starts on the stream's own step, and it fits a frame.
    #[test]
    fn a_long_context_starts_on_the_streams_step() {
        let (len, step) = (CONTEXT_LEN.get(), CONTEXT_STEP.get());
        let first = 7;
        let mut replay = Replay::new(TRACK);
        let total = usize::try_from(len + 2 * step).unwrap();
        replay.push_audio(&chunk(first, total), SessionTime::ZERO);
        // A sample short of two steps over: only one goes.
        for (over, dropped) in [(step - 1, 0), (2 * step - 1, 1)] {
            sent(&mut replay);
            let up_to = first + len + over;
            replay.on_confirmed(at(up_to)).unwrap();
            replay.reset_sent();
            let given = context(&mut sent(&mut replay));
            let from = first + dropped * step;
            assert_eq!(
                given.range(),
                SampleRange::new(at(from), at(up_to)).unwrap()
            );
            let skip = usize::try_from(from - first).unwrap();
            assert_eq!(
                given.samples(),
                &chunk(first, total).samples()[skip..][..given.samples().len()]
            );
            assert!(given.samples().len() <= MAX_AUDIO_SAMPLES);
            replay.reset_sent();
        }
    }

    #[test]
    fn only_new_audio_is_sent_while_running() {
        let mut replay = Replay::new(TRACK);
        replay.push_audio(&chunk(0, 10), SessionTime::ZERO);
        assert_eq!(starts(&sent(&mut replay)), [Some(0)]);
        replay.push_audio(&chunk(10, 10), SessionTime::ZERO);
        replay.push_flush();
        replay.push_flush();
        assert_eq!(starts(&sent(&mut replay)), [Some(10), None]);
        assert!(sent(&mut replay).is_empty());
    }

    #[test]
    fn a_jump_flushes_the_stream_before_it() {
        let mut replay = Replay::new(TRACK);
        replay.push_audio(&chunk(0, 10), SessionTime::ZERO);
        replay.push_audio(&chunk(50, 10), SessionTime::ZERO);
        assert_eq!(replay.next, Some(at(60)));
        assert_eq!(starts(&sent(&mut replay)), [Some(0), None, Some(50)]);
        // Text or a confirmation reaching into the gap, or across it into
        // the next stream, is a violation.
        assert!(replay.on_confirmed(at(30)).is_err());
        assert!(replay.on_confirmed(at(55)).is_err());
        assert!(replay.on_transcript(t(0, 55)).is_err());
        assert!(replay.on_transcript(t(0, 12)).is_err());
        replay.on_confirmed(at(10)).unwrap();
        // The sent flush goes with the stream it ended; the next stream's
        // text starts at its own first sample.
        assert_eq!(replay.first_unconfirmed(), Some(at(50)));
        replay.on_transcript(t(50, 60)).unwrap();
        assert_eq!(replay.on_confirmed(at(60)).unwrap(), [t(50, 60)]);
        assert!(replay.entries.is_empty());
    }

    #[test]
    fn a_jump_after_everything_is_confirmed_still_flushes() {
        let mut replay = Replay::new(TRACK);
        replay.push_audio(&chunk(0, 10), SessionTime::ZERO);
        sent(&mut replay);
        replay.on_confirmed(at(10)).unwrap();
        // The engine may still hold the stream open at 10.
        replay.push_audio(&chunk(50, 10), SessionTime::ZERO);
        assert_eq!(starts(&sent(&mut replay)), [None, Some(50)]);
        // A flush with nothing pushed since the last one sends nothing.
        replay.push_flush();
        replay.push_flush();
        assert_eq!(starts(&sent(&mut replay)), [None]);
        assert!(sent(&mut replay).is_empty());
    }

    #[test]
    fn a_track_that_stands_still_through_failures_is_skipped() {
        let mut replay = Replay::new(TRACK);
        // Nothing sent: failures don't count against the track.
        replay.push_audio(&chunk(0, 10), SessionTime::ZERO);
        assert!(!replay.note_failure(2));
        assert!(!replay.note_failure(2));
        sent(&mut replay);
        assert!(!replay.note_failure(2));
        replay.reset_sent();
        // Progress resets the count.
        sent(&mut replay);
        replay.on_confirmed(at(5)).unwrap();
        assert!(!replay.note_failure(2));
        replay.reset_sent();
        sent(&mut replay);
        assert!(replay.note_failure(2));
        replay.reset_sent();
        replay.push_audio(&chunk(10, 10), SessionTime::ZERO);
        replay.push_audio(&chunk(20, 10), SessionTime::ZERO);
        // 8 samples from 5, splitting the entry at 10..20: 5..13.
        assert_eq!(
            replay.skip(SampleCount::new(8)),
            [SampleRange::new(at(5), at(13)).unwrap()]
        );
        assert_eq!(replay.first_unconfirmed(), Some(at(13)));
        assert_eq!(replay.unconfirmed().get(), 17);
        let resent = sent(&mut replay);
        assert_eq!(starts(&resent), [Some(13), Some(20)]);
        let ToEngine::Audio(rest) = &resent[0] else {
            panic!()
        };
        assert_eq!(rest.samples(), &chunk(10, 10).samples()[3..]);
    }

    #[test]
    fn a_suspect_held_back_reaches_the_limit_on_its_next_failure_unless_it_moved() {
        let mut replay = Replay::new(TRACK);
        replay.push_audio(&chunk(0, 10), SessionTime::ZERO);
        sent(&mut replay);
        assert!(replay.note_failure(1));
        replay.hold_as_suspect(3);
        replay.reset_sent();
        sent(&mut replay);
        assert!(replay.note_failure(3));
        // Held again, but it confirms some audio before the next failure:
        // a fresh count.
        replay.hold_as_suspect(3);
        replay.reset_sent();
        sent(&mut replay);
        replay.on_confirmed(at(5)).unwrap();
        assert!(!replay.note_failure(3));
    }

    #[test]
    fn a_skip_ending_on_an_entry_boundary_takes_whole_entries() {
        let mut replay = Replay::new(TRACK);
        replay.push_audio(&chunk(0, 10), SessionTime::ZERO);
        replay.push_flush();
        replay.push_audio(&chunk(10, 10), SessionTime::ZERO);
        replay.push_audio(&chunk(20, 10), SessionTime::ZERO);
        // The flush between goes with the audio before it.
        assert_eq!(
            replay.skip(SampleCount::new(20)),
            [SampleRange::new(at(0), at(20)).unwrap()]
        );
        assert_eq!(replay.unconfirmed().get(), 10);
        assert_eq!(starts(&sent(&mut replay)), [Some(20)]);
        // More than is left takes everything.
        assert_eq!(
            replay.skip(SampleCount::new(1_000)),
            [SampleRange::new(at(20), at(30)).unwrap()]
        );
        assert_eq!(replay.unconfirmed().get(), 0);
        assert!(replay.entries.is_empty());
    }

    #[test]
    fn a_failure_with_nothing_sent_leaves_the_count() {
        let mut replay = Replay::new(TRACK);
        replay.push_audio(&chunk(0, 10), SessionTime::ZERO);
        sent(&mut replay);
        assert!(!replay.note_failure(2));
        replay.reset_sent();
        // An engine that failed before anything was sent to it.
        assert!(!replay.note_failure(2));
        sent(&mut replay);
        assert!(replay.note_failure(2));
    }

    #[test]
    fn a_chunk_splits_only_inside_it() {
        let whole = chunk(10, 10);
        assert!(split_at(&whole, at(10)).is_none());
        assert!(split_at(&whole, at(20)).is_none());
        assert!(split_at(&whole, at(5)).is_none());
        let rest = split_at(&whole, at(13)).unwrap();
        assert_eq!(rest.range(), SampleRange::new(at(13), at(20)).unwrap());
        assert_eq!(rest.samples(), &whole.samples()[3..]);
    }

    #[test]
    fn a_skip_keeps_the_flush_after_it() {
        let mut replay = Replay::new(TRACK);
        replay.push_audio(&chunk(0, 10), SessionTime::ZERO);
        replay.push_audio(&chunk(50, 10), SessionTime::ZERO);
        // The stream after the gap still starts with its flush, or the
        // next engine would get audio that doesn't follow on.
        assert_eq!(
            replay.skip(SampleCount::new(10)),
            [SampleRange::new(at(0), at(10)).unwrap()]
        );
        assert_eq!(starts(&sent(&mut replay)), [None, Some(50)]);
    }

    /// Text held for audio that a skip drops goes with it: it's never
    /// released, and the next text starts where the skip ended.
    #[test]
    fn a_skip_drops_the_text_held_for_it() {
        let mut replay = Replay::new(TRACK);
        replay.push_audio(&chunk(0, 10), SessionTime::ZERO);
        replay.push_audio(&chunk(10, 10), SessionTime::ZERO);
        sent(&mut replay);
        replay.on_transcript(t(0, 5)).unwrap();
        assert_eq!(
            replay.skip(SampleCount::new(10)),
            [SampleRange::new(at(0), at(10)).unwrap()]
        );
        // Held text for 0..5 would make this one start in the wrong place,
        // and be released with it.
        replay.on_transcript(t(10, 15)).unwrap();
        assert_eq!(replay.on_confirmed(at(15)).unwrap(), [t(10, 15)]);
    }

    #[test]
    fn a_track_is_idle_from_its_latest_audio_until_flushed() {
        let mut replay = Replay::new(TRACK);
        assert_eq!(replay.idle_since(), None);
        replay.push_audio(&chunk(0, 10), SessionTime::from_nanos(5));
        replay.push_audio(&chunk(10, 10), SessionTime::from_nanos(9));
        assert_eq!(replay.idle_since(), Some(SessionTime::from_nanos(9)));
        replay.push_flush();
        assert_eq!(replay.idle_since(), None);
    }

    #[test]
    fn replies_that_dont_fit_are_violations() {
        let mut replay = Replay::new(TRACK);
        assert!(replay.on_confirmed(at(1)).is_err(), "nothing sent");
        assert!(replay.on_transcript(t(0, 1)).is_err(), "nothing sent");
        replay.push_audio(&chunk(100, 10), SessionTime::ZERO);
        assert!(replay.on_confirmed(at(105)).is_err(), "pushed but not sent");
        sent(&mut replay);
        // Audio pushed after the engine was last sent some isn't covered.
        replay.push_audio(&chunk(110, 10), SessionTime::ZERO);
        assert!(
            replay.on_confirmed(at(115)).is_err(),
            "confirmed audio not yet sent"
        );
        assert!(replay.on_confirmed(at(100)).is_err(), "goes nowhere");
        assert!(replay.on_confirmed(at(99)).is_err(), "goes back");
        assert!(replay.on_confirmed(at(111)).is_err(), "past the audio");
        assert!(replay.on_transcript(t(101, 105)).is_err(), "wrong start");
        assert!(replay.on_transcript(t(100, 111)).is_err(), "past the audio");
        let empty = SampleRange::new(at(100), at(100)).unwrap();
        assert_eq!(Transcript::new(TRACK, empty, "x".into()), None, "empty");
        replay.on_transcript(t(100, 104)).unwrap();
        replay.on_transcript(t(104, 108)).unwrap();
        assert!(
            replay.on_confirmed(at(106)).is_err(),
            "text past its confirmation"
        );
        assert_eq!(
            replay.on_confirmed(at(108)).unwrap(),
            [t(100, 104), t(104, 108)]
        );
    }

    #[test]
    fn long_audio_is_split_into_frames() {
        let mut replay = Replay::new(TRACK);
        replay.push_audio(&chunk(7, MAX_AUDIO_SAMPLES * 2 + 1), SessionTime::ZERO);
        let frames = sent(&mut replay);
        let lens: Vec<_> = frames
            .iter()
            .map(|f| match f {
                ToEngine::Audio(c) => c.samples().len(),
                ToEngine::Flush { .. } => 0,
                ToEngine::Context(c) => panic!("unexpected context {:?}", c.range()),
                ToEngine::Hotwords(_) => panic!("the replay sends no hotwords"),
            })
            .collect();
        assert_eq!(lens, [MAX_AUDIO_SAMPLES, MAX_AUDIO_SAMPLES, 1]);
        assert_eq!(replay.unconfirmed().get(), MAX_AUDIO_SAMPLES as u64 * 2 + 1);
    }

    #[test]
    fn trimming_drops_the_oldest_audio_and_says_what() {
        let mut replay = Replay::new(TRACK);
        replay.push_audio(&chunk(0, 10), SessionTime::ZERO);
        replay.push_audio(&chunk(10, 10), SessionTime::ZERO);
        replay.push_audio(&chunk(40, 10), SessionTime::ZERO);
        replay.push_audio(&chunk(50, 10), SessionTime::ZERO);
        assert_eq!(replay.trim(SampleCount::new(40)), []);
        let dropped = replay.trim(SampleCount::new(15));
        assert_eq!(
            dropped,
            [
                SampleRange::new(at(0), at(20)).unwrap(),
                SampleRange::new(at(40), at(45)).unwrap()
            ]
        );
        assert_eq!(replay.unconfirmed().get(), 15);
        assert_eq!(starts(&sent(&mut replay)), [Some(45), Some(50)]);
        assert_eq!(replay.trim(SampleCount::new(15)), []);
        assert_eq!(
            replay.trim(SampleCount::new(0)),
            [SampleRange::new(at(45), at(60)).unwrap()]
        );
        assert_eq!(replay.unconfirmed().get(), 0);
    }

    #[test]
    fn oldest_sent_is_the_first_audio_still_unconfirmed() {
        let mut replay = Replay::new(TRACK);
        replay.push_audio(&chunk(0, 10), SessionTime::ZERO);
        replay.take_unsent(SessionTime::from_nanos(5));
        replay.push_audio(&chunk(10, 10), SessionTime::ZERO);
        replay.take_unsent(SessionTime::from_nanos(9));
        assert_eq!(replay.oldest_sent(), Some(SessionTime::from_nanos(5)));
        replay.on_confirmed(at(10)).unwrap();
        assert_eq!(replay.oldest_sent(), Some(SessionTime::from_nanos(9)));
        replay.reset_sent();
        assert_eq!(replay.oldest_sent(), None);
    }
}
