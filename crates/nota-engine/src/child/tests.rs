//! The child loop's protocol behaviour, with fake models: a detector that
//! calls any non-zero sample speech, and a recogniser that counts it.

use std::io;

use nota_core::protocol::{Frame, FrameReader, encode};
use nota_core::{SampleIndex, SampleRange, SampleRate, TrackId};

use super::*;

#[derive(Debug, Default)]
struct FakeModels {
    transcribed: Vec<usize>,
    stray_words: bool,
    /// The tokens a boosting fake splits hotwords by, as the real engine
    /// does; `None` for one that doesn't boost.
    tokens: Option<crate::hotwords::Tokens>,
}

/// Non-zero samples are speech. A run of them is reported once a zero
/// follows it.
#[derive(Debug)]
struct FakeDetector {
    next: u64,
    run_start: Option<u64>,
}

impl Detector for FakeDetector {
    fn accept(&mut self, samples: &[f32]) -> Labels {
        let mut labels = Labels::default();
        for &s in samples {
            match (s != 0.0, self.run_start) {
                (true, None) => self.run_start = Some(self.next),
                (false, Some(from)) => {
                    labels.segments.push(range(from, self.next));
                    self.run_start = None;
                }
                _ => {}
            }
            self.next += 1;
        }
        labels.silent_until = SampleIndex::new(self.run_start.unwrap_or(self.next));
        labels
    }

    fn flush(&mut self) -> Labels {
        let mut labels = Labels::default();
        if let Some(from) = self.run_start.take() {
            labels.segments.push(range(from, self.next));
        }
        labels.silent_until = SampleIndex::new(self.next);
        labels
    }
}

impl Transcriber for FakeModels {
    /// "N loud", N the speech samples, as two words: "N" over the first
    /// half of the audio and "loud" over the second. With `stray_words`,
    /// the second runs a sample past the audio.
    fn transcribe(&mut self, audio: &[f32]) -> Heard {
        self.transcribed.push(audio.len());
        let loud = audio.iter().filter(|&&s| s != 0.0).count();
        if loud == 0 {
            return Heard::default();
        }
        let len = audio.len() as u64;
        let at = |n: u64| SampleCount::new(n);
        let word = |text: String, from, to| TimedWord {
            text,
            from,
            to,
            log_prob: None,
        };
        let end = len + u64::from(self.stray_words);
        Heard {
            text: format!("{loud} loud"),
            words: vec![
                // The count with a log-probability, the other without.
                TimedWord {
                    log_prob: count_log_prob(),
                    ..word(loud.to_string(), at(0), at(len / 2))
                },
                word("loud".to_owned(), at(len / 2), at(end)),
            ],
        }
    }
}

impl Models for FakeModels {
    type Detector = FakeDetector;
    type Transcriber = Self;

    fn detector(&self, first: SampleIndex) -> Result<FakeDetector, EngineError> {
        Ok(FakeDetector {
            next: first.get(),
            run_start: None,
        })
    }

    fn transcriber(&mut self) -> &mut Self {
        self
    }

    /// Without tokens, boosts nothing and says so; with them, leaves out
    /// what the real engine would ([`crate::hotwords::prepare`]). The
    /// fake's text doesn't depend on the list either way.
    fn boost(&mut self, hotwords: &[Hotword]) -> Result<Option<Vec<Hotword>>, EngineError> {
        Ok(self
            .tokens
            .as_ref()
            .map(|tokens| crate::hotwords::prepare(tokens, hotwords).left_out))
    }
}

fn range(from: u64, to: u64) -> SampleRange {
    SampleRange::new(SampleIndex::new(from), SampleIndex::new(to)).unwrap()
}

const TRACK: TrackId = TrackId::new(3);

/// The log-probability the fake models give the count, their first word.
fn count_log_prob() -> Option<LogProb> {
    LogProb::new(-0.5)
}

fn hello() -> Vec<u8> {
    encode::<ToEngine>(&Frame::Hello(ProtocolVersion::CURRENT)).unwrap()
}

fn audio(first: u64, rate: SampleRate, samples: Vec<i16>) -> Vec<u8> {
    let chunk = AudioChunk::new(TRACK, SampleIndex::new(first), rate, samples).unwrap();
    encode(&Frame::Message(ToEngine::Audio(chunk))).unwrap()
}

fn flush() -> Vec<u8> {
    encode(&Frame::Message(ToEngine::Flush { track: TRACK })).unwrap()
}

/// Runs the loop over `input`; returns its result and the frames it wrote.
fn run_on(input: &[u8]) -> (Result<(), EngineError>, Vec<Frame<FromEngine>>) {
    run_models(input, FakeModels::default())
}

/// Runs the loop over `input` with `models`; returns its result and the
/// frames it wrote.
fn run_models(
    input: &[u8],
    models: FakeModels,
) -> (Result<(), EngineError>, Vec<Frame<FromEngine>>) {
    let mut output = Vec::new();
    let result = run(input, &mut output, live(), || Ok(models));
    let mut reader = FrameReader::new(&output[..]);
    let mut frames = Vec::new();
    while let Some(frame) = reader.read_frame().unwrap() {
        frames.push(frame);
    }
    (result, frames)
}

fn live() -> ChunkerConfig {
    ChunkerConfig::live(SampleRate::SPEECH)
}

/// The transcripts' lengths in samples when 22 s of continuous speech is
/// cut with `chunking`.
fn continuous_speech_cut_by(chunking: ChunkerConfig) -> Vec<u64> {
    let mut input = hello();
    let samples = vec![1_000_i16; 22 * 16_000];
    for (k, part) in samples.chunks(16_000).enumerate() {
        input.extend(audio(k as u64 * 16_000, SampleRate::SPEECH, part.to_vec()));
    }
    input.extend(flush());
    let mut output = Vec::new();
    run(&input[..], &mut output, chunking, || {
        Ok(FakeModels::default())
    })
    .unwrap();
    let mut reader = FrameReader::new(&output[..]);
    let mut lengths = Vec::new();
    while let Some(frame) = reader.read_frame::<FromEngine>().unwrap() {
        if let Frame::Message(FromEngine::Transcript(t)) = frame {
            lengths.push(t.range().len().get());
        }
    }
    lengths
}

/// The final pass's chunks are cut at its own cap, not the live one's.
#[test]
fn the_chunking_given_is_the_one_used() {
    let live = continuous_speech_cut_by(live());
    assert!(
        live.len() >= 3 && live.iter().all(|&n| n <= 160_000),
        "{live:?}"
    );
    let final_pass = continuous_speech_cut_by(ChunkerConfig::final_pass(SampleRate::SPEECH));
    assert_eq!(final_pass.len(), 1, "{final_pass:?}");
    assert_eq!(final_pass[0], 22 * 16_000);
}

/// `speech` samples of speech framed by `silence` samples of silence each
/// side, 16 kHz.
fn speech_between_silence(silence: usize, speech: usize) -> Vec<i16> {
    let mut samples = vec![0_i16; silence];
    samples.extend(std::iter::repeat_n(1_000, speech));
    samples.extend(std::iter::repeat_n(0, silence));
    samples
}

#[test]
fn transcribes_speech_and_confirms_everything_on_flush() {
    // 4 s of silence, 1 s of speech, 4 s of silence, from sample 1000.
    let samples = speech_between_silence(64_000, 16_000);
    let total = samples.len() as u64;
    let mut input = hello();
    for (k, part) in samples.chunks(1_600).enumerate() {
        input.extend(audio(
            1_000 + k as u64 * 1_600,
            SampleRate::SPEECH,
            part.to_vec(),
        ));
    }
    input.extend(flush());

    let (result, frames) = run_on(&input);
    result.unwrap();
    assert_eq!(frames[0], Frame::Hello(ProtocolVersion::CURRENT));

    let mut confirmed = 1_000;
    let mut text = Vec::new();
    let mut words = Vec::new();
    for frame in &frames[1..] {
        match frame {
            Frame::Message(FromEngine::Confirmed { track, up_to }) => {
                assert_eq!(*track, TRACK);
                assert!(up_to.get() > confirmed, "confirmed goes forward");
                confirmed = up_to.get();
            }
            Frame::Message(FromEngine::Transcript(t)) => {
                assert_eq!(t.track(), TRACK);
                assert_eq!(
                    t.range().start().get(),
                    confirmed,
                    "text starts where the last confirmed did"
                );
                text.push((t.range(), t.text().to_owned()));
                words.push((t.range(), t.words().to_vec()));
            }
            Frame::Message(FromEngine::LeftOut(_)) => panic!("left-out terms with no hotwords"),
            Frame::Hello(_) => panic!("second hello"),
        }
    }
    assert_eq!(confirmed, 1_000 + total);
    // One chunk holds all the speech, and only it is transcribed.
    assert_eq!(text.len(), 1, "{text:?}");
    assert_eq!(text[0].1, "16000 loud");
    // Its words, located from the chunk's start.
    let (range, words) = &words[0];
    let mid = range.start().get() + range.len().get() / 2;
    let spans: Vec<_> = words
        .iter()
        .map(|w| (w.text(), w.range().start().get(), w.range().end().get()))
        .collect();
    assert_eq!(
        spans,
        [
            ("16000", range.start().get(), mid),
            ("loud", mid, range.end().get())
        ]
    );
    assert!(text[0].0.contains(SampleIndex::new(1_000 + 64_000)));
    assert!(text[0].0.contains(SampleIndex::new(1_000 + 80_000 - 1)));
}

/// Words a recogniser places outside the audio are dropped, and the text
/// is sent without them.
#[test]
fn words_that_dont_fit_are_dropped_and_the_text_kept() {
    let mut input = hello();
    input.extend(audio(0, SampleRate::SPEECH, vec![1_000; 1_600]));
    input.extend(flush());
    let mut output = Vec::new();
    run(&input[..], &mut output, live(), || {
        Ok(FakeModels {
            stray_words: true,
            ..FakeModels::default()
        })
    })
    .unwrap();
    let mut reader = FrameReader::new(&output[..]);
    let mut texts = Vec::new();
    while let Some(frame) = reader.read_frame::<FromEngine>().unwrap() {
        if let Frame::Message(FromEngine::Transcript(t)) = frame {
            texts.push(t);
        }
    }
    assert_eq!(
        texts,
        [Transcript::new(TRACK, range(0, 1_600), "1600 loud".into()).unwrap()]
    );
}

#[test]
fn silence_is_confirmed_without_transcribing() {
    let mut input = hello();
    for k in 0..100 {
        input.extend(audio(k * 1_600, SampleRate::SPEECH, vec![0; 1_600]));
    }
    let (result, frames) = run_on(&input);
    result.unwrap();
    let confirmed: Vec<u64> = frames[1..]
        .iter()
        .map(|frame| match frame {
            Frame::Message(FromEngine::Confirmed { up_to, .. }) => up_to.get(),
            other => panic!("{other:?}"),
        })
        .collect();
    // 10 s of silence, confirmed without a flush: a silent chunk is cut
    // in the middle of the pause once that's past the 3 s target, so at 3 s
    // and 6 s. The rest is confirmed when stdin closes.
    assert_eq!(confirmed, [48_000, 96_000, 160_000]);
}

#[test]
fn stdin_closing_ends_the_loop_cleanly() {
    let (result, frames) = run_on(&hello());
    result.unwrap();
    assert_eq!(frames, [Frame::Hello(ProtocolVersion::CURRENT)]);

    // Before the hello, too, without loading the models.
    let mut output = Vec::new();
    run(&[][..], &mut output, live(), || -> Result<FakeModels, _> {
        panic!("loaded models with no recorder")
    })
    .unwrap();
    assert!(output.is_empty());
}

#[test]
fn stdin_closing_transcribes_what_each_track_still_holds() {
    let other = TrackId::new(4);
    let mut input = hello();
    input.extend(audio(0, SampleRate::SPEECH, vec![1_000; 1_600]));
    let chunk = AudioChunk::new(other, SampleIndex::new(50), SampleRate::SPEECH, vec![0; 10]);
    input.extend(encode(&Frame::Message(ToEngine::Audio(chunk.unwrap()))).unwrap());
    let (result, frames) = run_on(&input);
    result.unwrap();
    assert_eq!(
        frames[1..],
        [
            Frame::Message(FromEngine::Transcript(
                Transcript::new(TRACK, range(0, 1_600), "1600 loud".into())
                    .unwrap()
                    .with_words(vec![
                        HeardWord::new("1600".into(), range(0, 800))
                            .unwrap()
                            .with_log_prob(count_log_prob()),
                        HeardWord::new("loud".into(), range(800, 1_600)).unwrap(),
                    ])
                    .unwrap()
            )),
            Frame::Message(FromEngine::Confirmed {
                track: TRACK,
                up_to: SampleIndex::new(1_600),
            }),
            Frame::Message(FromEngine::Confirmed {
                track: other,
                up_to: SampleIndex::new(60),
            }),
        ]
    );
}

#[test]
fn a_mismatched_or_missing_hello_is_refused_before_loading() {
    let refuse = |input: &[u8]| {
        let mut output = Vec::new();
        let result = run(input, &mut output, live(), || -> Result<FakeModels, _> {
            panic!("loaded models before a good hello")
        });
        assert!(output.is_empty());
        result.unwrap_err()
    };
    let other = encode::<ToEngine>(&Frame::Hello(ProtocolVersion::new(9))).unwrap();
    assert!(matches!(refuse(&other), EngineError::Version(v) if v.get() == 9));
    // A recorder from before words carried log-probabilities would misread
    // this engine's words, so it's refused, and the message names both.
    let old = encode::<ToEngine>(&Frame::Hello(ProtocolVersion::WITHOUT_LOG_PROBS)).unwrap();
    let err = refuse(&old);
    assert!(
        matches!(err, EngineError::Version(v) if v.get() == 1),
        "{err:?}"
    );
    assert_eq!(
        err.to_string(),
        "the recorder speaks protocol v1, this engine v5"
    );
    assert!(matches!(refuse(&flush()), EngineError::Protocol(_)));
    assert!(matches!(refuse(&[1, 2]), EngineError::Read(_)));
}

#[test]
fn protocol_errors_stop_the_engine() {
    let check = |tail: Vec<u8>, want: &str| {
        let mut input = hello();
        input.extend(audio(0, SampleRate::SPEECH, vec![0; 10]));
        input.extend(tail);
        let (result, _) = run_on(&input);
        match result {
            Err(EngineError::Protocol(what)) => assert_eq!(what, want),
            other => panic!("{other:?}"),
        }
    };
    check(
        audio(11, SampleRate::SPEECH, vec![0; 10]),
        "audio doesn't follow on",
    );
    check(
        audio(9, SampleRate::SPEECH, vec![0; 10]),
        "audio doesn't follow on",
    );
    check(
        audio(10, SampleRate::new(48_000).unwrap(), vec![0; 10]),
        "audio not at 16 kHz",
    );
    check(hello(), "second hello");
}

#[test]
fn after_a_flush_a_track_starts_afresh() {
    let mut input = hello();
    input.extend(audio(0, SampleRate::SPEECH, vec![1_000; 10]));
    input.extend(flush());
    // A new run of audio, anywhere.
    input.extend(audio(500, SampleRate::SPEECH, vec![1_000; 10]));
    input.extend(flush());
    // A flush of a track with nothing buffered says nothing.
    input.extend(flush());
    let (result, frames) = run_on(&input);
    result.unwrap();
    let confirmed: Vec<_> = frames
        .iter()
        .filter_map(|f| match f {
            Frame::Message(FromEngine::Confirmed { up_to, .. }) => Some(up_to.get()),
            _ => None,
        })
        .collect();
    assert_eq!(confirmed, [10, 510]);
}

#[test]
fn a_failed_write_stops_the_engine() {
    struct Closed;
    impl Write for Closed {
        fn write(&mut self, _: &[u8]) -> io::Result<usize> {
            Err(io::Error::from(io::ErrorKind::BrokenPipe))
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    let result = run(&hello()[..], Closed, live(), || Ok(FakeModels::default()));
    assert!(matches!(result, Err(EngineError::Write(_))));
}

#[test]
fn a_model_failure_is_returned() {
    let result = run(
        &hello()[..],
        Vec::new(),
        live(),
        || -> Result<FakeModels, _> { Err(EngineError::Model("no model".into())) },
    );
    assert!(matches!(result, Err(EngineError::Model(_))));
}

/// A tiny invented `tokens.txt`: "abc" splits as the model does once the
/// vocabulary is trained, and "z" isn't a piece, so "abz" can't be said.
const TOKENS: &str = "<unk> 0\n▁a 1\nbc 2\n▁ab 3\n▁ 5\na 6\nb 7\nc 8\n";

/// `texts` as a hotwords frame.
fn hotwords(texts: &[&str]) -> Vec<u8> {
    let list = texts.iter().map(|t| Hotword::new(t).unwrap()).collect();
    encode(&Frame::Message(ToEngine::Hotwords(list))).unwrap()
}

/// A boosting engine answers a hotwords list by naming the term it can't
/// split as the model does, as given, and not the one it can.
#[test]
fn a_boosting_engine_names_the_terms_it_left_out() {
    let models = FakeModels {
        tokens: Some(crate::hotwords::Tokens::parse(TOKENS).unwrap()),
        ..FakeModels::default()
    };
    let input = [hello(), hotwords(&["abc", "Abz"])].concat();
    let (result, frames) = run_models(&input, models);
    result.unwrap();
    let left_out = vec![Hotword::new("Abz").unwrap()];
    assert_eq!(
        frames,
        [
            Frame::Hello(ProtocolVersion::CURRENT),
            Frame::Message(FromEngine::LeftOut(left_out)),
        ]
    );
}

/// A boosting engine that boosts every term still answers, with none, so
/// the recorder can tell "all boosted" from "not told".
#[test]
fn a_boosting_engine_that_boosts_them_all_says_so() {
    let models = FakeModels {
        tokens: Some(crate::hotwords::Tokens::parse(TOKENS).unwrap()),
        ..FakeModels::default()
    };
    let input = [hello(), hotwords(&["abc"])].concat();
    let (result, frames) = run_models(&input, models);
    result.unwrap();
    assert_eq!(
        frames,
        [
            Frame::Hello(ProtocolVersion::CURRENT),
            Frame::Message(FromEngine::LeftOut(Vec::new())),
        ]
    );
}

/// An engine that doesn't boost says nothing of a hotwords list, rather
/// than claiming every term was boosted.
#[test]
fn an_engine_that_does_not_boost_says_nothing_of_hotwords() {
    let input = [hello(), hotwords(&["abc", "abz"])].concat();
    let (result, frames) = run_on(&input);
    result.unwrap();
    assert_eq!(frames, [Frame::Hello(ProtocolVersion::CURRENT)]);
}

/// `samples` as context from sample `first`, at `rate`.
fn context(first: u64, rate: SampleRate, samples: Vec<i16>) -> Vec<u8> {
    let chunk = AudioChunk::new(TRACK, SampleIndex::new(first), rate, samples).unwrap();
    encode(&Frame::Message(ToEngine::Context(chunk))).unwrap()
}

/// The transcripts' ranges and texts in `frames`, and the confirmations.
fn answers(frames: &[Frame<FromEngine>]) -> (Vec<(SampleRange, &str)>, Vec<u64>) {
    let mut texts = Vec::new();
    let mut confirmed = Vec::new();
    for frame in frames {
        match frame {
            Frame::Message(FromEngine::Transcript(t)) => texts.push((t.range(), t.text())),
            Frame::Message(FromEngine::Confirmed { up_to, .. }) => confirmed.push(up_to.get()),
            _ => {}
        }
    }
    (texts, confirmed)
}

/// The engine answers only the audio after the context, from where the
/// context ends, though the context holds speech too.
#[test]
fn context_is_never_answered() {
    let mut input = hello();
    input.extend(context(1_000, SampleRate::SPEECH, vec![1_000; 1_024]));
    input.extend(audio(2_024, SampleRate::SPEECH, vec![1_000; 1_600]));
    input.extend(flush());
    let (result, frames) = run_on(&input);
    result.unwrap();
    assert_eq!(
        answers(&frames),
        (vec![(range(2_024, 3_624), "1600 loud")], vec![3_624])
    );
}

/// The detector starts where the context does and hears all of it: the
/// speech it finds at the end of the context runs on into the audio.
#[test]
fn the_detector_hears_the_context() {
    let detector = FakeModels::default()
        .detector(SampleIndex::new(1_000))
        .unwrap();
    let mut samples = vec![0_i16; 100];
    samples.extend([1_000; 50]);
    let chunk =
        AudioChunk::new(TRACK, SampleIndex::new(1_000), SampleRate::SPEECH, samples).unwrap();
    let mut track = Track::after(&chunk, live(), detector).unwrap();
    assert_eq!(track.chunker.next_sample(), SampleIndex::new(1_150));
    assert_eq!(
        track.detector.accept(&[0.0]).segments,
        [range(1_100, 1_150)]
    );
}

/// Context that the next audio doesn't follow on from, that isn't at
/// 16 kHz, or that comes while the track's stream is open breaks the
/// protocol.
#[test]
fn context_that_doesnt_fit_is_refused() {
    let speech = SampleRate::SPEECH;
    let refused = |frames: &[Vec<u8>], want: &str| {
        let mut input = hello();
        input.extend(frames.concat());
        let (result, _) = run_on(&input);
        assert!(
            matches!(result, Err(EngineError::Protocol(what)) if what == want),
            "{want}: {result:?}"
        );
    };
    refused(
        &[
            context(0, speech, vec![0; 512]),
            audio(513, speech, vec![0]),
        ],
        "audio doesn't follow on",
    );
    refused(
        &[context(0, SampleRate::new(8_000).unwrap(), vec![0; 512])],
        "audio not at 16 kHz",
    );
    refused(
        &[
            audio(0, speech, vec![0; 512]),
            context(512, speech, vec![0]),
        ],
        "context for an open stream",
    );
}
