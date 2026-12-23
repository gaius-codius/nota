//! The engine child's loop: read audio frames from the recorder, cut them
//! into chunks at pauses, transcribe the chunks with speech, and report text
//! and confirmed positions back.
//!
//! The loop knows the models only through [`Models`], so its protocol
//! behaviour is tested without them.

use std::collections::BTreeMap;
use std::io::{Read, Write};

use nota_core::messages::{
    AudioChunk, FromEngine, HeardWord, Hotword, ProtocolVersion, ToEngine, Transcript,
};
use nota_core::protocol::{Frame, FrameReader, write_frame};
use nota_core::{LogProb, SampleCount, SampleIndex, SampleRange, SampleRate, TrackId};

use crate::EngineError;
use crate::chunker::{Chunk, Chunker, ChunkerConfig, Labels};

/// A voice activity detector over one track's audio.
pub trait Detector {
    /// Feeds the next samples; returns what's newly settled.
    fn accept(&mut self, samples: &[f32]) -> Labels;
    /// Ends the audio: everything fed is settled. The detector isn't fed
    /// again afterwards.
    fn flush(&mut self) -> Labels;
}

/// What a recogniser heard in some audio.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Heard {
    /// The text, trimmed; empty if none.
    pub text: String,
    /// Its words in order, each located from the start of the audio;
    /// empty if the recogniser doesn't time them.
    pub words: Vec<TimedWord>,
}

/// A word, where in the audio it was said, and how sure the recogniser
/// was of it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TimedWord {
    /// The word.
    pub text: String,
    /// Its first sample, from the start of the audio.
    pub from: SampleCount,
    /// The sample after its last.
    pub to: SampleCount,
    /// The lowest log-probability of its tokens, punctuation left out;
    /// `None` if the recogniser didn't give one.
    pub log_prob: Option<LogProb>,
}

/// A speech recogniser.
pub trait Transcriber {
    /// What was said in `audio` (16 kHz, in -1..1).
    fn transcribe(&mut self, audio: &[f32]) -> Heard;
}

/// The loaded models.
pub trait Models {
    /// The detector type.
    type Detector: Detector;
    /// The recogniser type.
    type Transcriber: Transcriber;

    /// A fresh detector for a track whose audio starts at `first`.
    ///
    /// # Errors
    ///
    /// If the detector can't be created.
    fn detector(&self, first: SampleIndex) -> Result<Self::Detector, EngineError>;

    /// The recogniser.
    fn transcriber(&mut self) -> &mut Self::Transcriber;

    /// Boosts `hotwords` in every chunk from now on, in place of any list
    /// given before, and gives the terms of it left out, each as given
    /// (none if all are boosted). Models that can't boost ignore the list
    /// and give `None`, so they never claim to have boosted anything.
    ///
    /// # Errors
    ///
    /// If the boosted recogniser can't be built.
    fn boost(&mut self, hotwords: &[Hotword]) -> Result<Option<Vec<Hotword>>, EngineError>;
}

/// One track's open stream: its detector and chunker.
struct Track<D> {
    detector: D,
    chunker: Chunker,
}

impl<D: Detector> Track<D> {
    /// A stream cut as `chunking` says, whose first audio follows
    /// `context`, which its `detector`, started where the context does,
    /// hears now. What it says of the context is dropped: an earlier
    /// engine has dealt with that audio, and the chunker, which starts at
    /// its end, never sees it.
    fn after(
        context: &AudioChunk,
        chunking: ChunkerConfig,
        mut detector: D,
    ) -> Result<Self, EngineError> {
        detector.accept(&speech_samples(context)?);
        Ok(Self {
            detector,
            chunker: Chunker::new(chunking, context.range().end()),
        })
    }
}

/// Runs the protocol on `input` and `output` until `input` ends, cutting
/// each track's audio as `chunking` says (at 16 kHz): the live pass's
/// config, the final pass's or the hotword pass's.
///
/// The recorder's `Hello` must come first; `load` is then called to load
/// the models, and the engine's `Hello` tells the recorder it's ready.
/// Every chunk is answered with its text (if any) and then a
/// [`FromEngine::Confirmed`] up to its end; a hotwords list, by a
/// boosting engine, with the terms it left out
/// ([`FromEngine::LeftOut`]). A [`ToEngine::Context`] is never answered:
/// it only sets up the detector for the audio after it. When `input` ends,
/// every track still open is transcribed as if flushed, so the tail's text
/// isn't lost.
///
/// # Errors
///
/// The first protocol error, write failure or model failure. The recorder
/// restarts the engine on any of them, so nothing is retried here.
pub fn run<M: Models>(
    input: impl Read,
    mut output: impl Write,
    chunking: ChunkerConfig,
    load: impl FnOnce() -> Result<M, EngineError>,
) -> Result<(), EngineError> {
    let mut reader = FrameReader::new(input);
    match reader.read_frame::<ToEngine>()? {
        Some(Frame::Hello(version)) if version == ProtocolVersion::CURRENT => {}
        Some(Frame::Hello(version)) => return Err(EngineError::Version(version)),
        Some(Frame::Message(_)) => return Err(EngineError::Protocol("message before hello")),
        None => return Ok(()),
    }
    let mut models = load()?;
    send(&mut output, &Frame::Hello(ProtocolVersion::CURRENT))?;

    let mut tracks: BTreeMap<TrackId, Track<M::Detector>> = BTreeMap::new();
    while let Some(frame) = reader.read_frame::<ToEngine>()? {
        match frame {
            Frame::Hello(_) => return Err(EngineError::Protocol("second hello")),
            Frame::Message(ToEngine::Audio(chunk)) => {
                let track = match tracks.entry(chunk.track()) {
                    std::collections::btree_map::Entry::Occupied(entry) => entry.into_mut(),
                    std::collections::btree_map::Entry::Vacant(entry) => entry.insert(Track {
                        detector: models.detector(chunk.range().start())?,
                        chunker: Chunker::new(chunking, chunk.range().start()),
                    }),
                };
                let done = accept(track, &chunk)?;
                answer(&mut output, models.transcriber(), chunk.track(), done)?;
            }
            Frame::Message(ToEngine::Flush { track: id }) => {
                if let Some(track) = tracks.remove(&id) {
                    finish(&mut output, models.transcriber(), id, track)?;
                }
            }
            Frame::Message(ToEngine::Context(context)) => {
                let std::collections::btree_map::Entry::Vacant(entry) =
                    tracks.entry(context.track())
                else {
                    return Err(EngineError::Protocol("context for an open stream"));
                };
                let detector = models.detector(context.range().start())?;
                entry.insert(Track::after(&context, chunking, detector)?);
            }
            Frame::Message(ToEngine::Hotwords(hotwords)) => {
                // Told before any audio decoded with the list, so the
                // recorder knows which terms never had a chance.
                if let Some(left_out) = models.boost(&hotwords)? {
                    send(&mut output, &Frame::Message(FromEngine::LeftOut(left_out)))?;
                }
            }
        }
    }
    for (id, track) in tracks {
        finish(&mut output, models.transcriber(), id, track)?;
    }
    Ok(())
}

/// Ends a track's stream: transcribes and reports everything it holds.
fn finish<D: Detector>(
    output: &mut impl Write,
    transcriber: &mut impl Transcriber,
    id: TrackId,
    mut track: Track<D>,
) -> Result<(), EngineError> {
    let labels = track.detector.flush();
    let done = track.chunker.finish(&labels);
    answer(output, transcriber, id, done)
}

/// Feeds a chunk of audio to its track.
fn accept<D: Detector>(
    track: &mut Track<D>,
    chunk: &AudioChunk,
) -> Result<Vec<Chunk>, EngineError> {
    let samples = speech_samples(chunk)?;
    if chunk.range().start() != track.chunker.next_sample() {
        return Err(EngineError::Protocol("audio doesn't follow on"));
    }
    let labels = track.detector.accept(&samples);
    Ok(track.chunker.push(&samples, &labels))
}

/// The audio of `chunk` as the models take it, in -1..1.
///
/// # Errors
///
/// [`EngineError::Protocol`] if it isn't at 16 kHz.
fn speech_samples(chunk: &AudioChunk) -> Result<Vec<f32>, EngineError> {
    if chunk.rate() != SampleRate::SPEECH {
        return Err(EngineError::Protocol("audio not at 16 kHz"));
    }
    let samples = chunk.samples().iter();
    Ok(samples.map(|&s| f32::from(s) / 32_768.0).collect())
}

/// Transcribes `chunks` and reports each, in order.
fn answer(
    output: &mut impl Write,
    transcriber: &mut impl Transcriber,
    track: TrackId,
    chunks: Vec<Chunk>,
) -> Result<(), EngineError> {
    for chunk in chunks {
        if chunk.has_speech() {
            let heard = transcriber.transcribe(chunk.audio());
            // A chunk is never empty, so the transcript always builds.
            let transcript = Transcript::new(track, chunk.range(), heard.text)
                .map(|t| with_words(t, heard.words));
            if let Some(transcript) = transcript.filter(|t| !t.text().is_empty()) {
                send(output, &Frame::Message(FromEngine::Transcript(transcript)))?;
            }
        }
        let confirmed = FromEngine::Confirmed {
            track,
            up_to: chunk.range().end(),
        };
        send(output, &Frame::Message(confirmed))?;
    }
    Ok(())
}

/// `transcript` with `words`, located from its start, each with its
/// log-probability. If they don't fit it (a word with no text, outside the
/// audio, or out of order), it goes without them: the text is what
/// matters, and the recogniser's timing is then not to be trusted.
fn with_words(transcript: Transcript, words: Vec<TimedWord>) -> Transcript {
    let start = transcript.range().start();
    let words: Option<Vec<HeardWord>> = words
        .into_iter()
        .map(|word| {
            let from = start.checked_add(word.from)?;
            let to = start.checked_add(word.to)?;
            let heard = HeardWord::new(word.text, SampleRange::new(from, to)?)?;
            Some(heard.with_log_prob(word.log_prob))
        })
        .collect();
    match words {
        Some(words) => transcript
            .with_words(words)
            .unwrap_or_else(|without| without),
        None => transcript,
    }
}

fn send(output: &mut impl Write, frame: &Frame<FromEngine>) -> Result<(), EngineError> {
    write_frame(output, frame).map_err(EngineError::Write)
}

#[cfg(test)]
mod tests;
