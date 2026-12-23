//! The models, on the official sherpa-onnx crate: Silero VAD as a
//! [`Detector`], Parakeet TDT as a [`Transcriber`].
//!
//! sherpa-onnx is C++ (with onnxruntime) linked statically. Its Rust API is
//! safe, but the code under it can still abort the process on bad input, so
//! everything here runs in the engine child and its inputs are checked
//! first: 16 kHz audio only, model files that exist.

use std::path::{Path, PathBuf};
use std::time::Duration;

use nota_core::{LogProb, SampleCount, SampleIndex, SampleRange, SampleRate};
use sherpa_onnx::{
    OfflineRecognizer, OfflineRecognizerConfig, OfflineRecognizerResult, SileroVadModelConfig,
    VadModelConfig, VoiceActivityDetector,
};

use nota_core::messages::{CONTEXT_STEP, Hotword};

use crate::EngineError;
use crate::child::{Detector, Heard, Models, TimedWord, Transcriber};
use crate::chunker::Labels;
use crate::hotwords::{Tokens as HotwordTokens, prepare};

/// The only rate the models take.
const RATE_HZ: i32 = 16_000;

/// Silero's window: 512 samples (32 ms) at 16 kHz.
const WINDOW: usize = 512;

// The recorder starts a restarted detector's context on this window's step.
const _: () = assert!(CONTEXT_STEP.get() == WINDOW as u64);

/// How far each window Silero reads overlaps the next: 64 samples.
/// sherpa-onnx counts them as part of its window, so it holds back the last
/// 512 samples fed until the next are in.
const CONTEXT: usize = 64;

/// How far the detector's settled silence trails the audio it has seen
/// while it hears no speech, in samples. Speech confirmed later starts at
/// most [`BACKDATE`] (about 0.35 s) before the audio fed by then, so
/// anything older than 0.5 s that isn't in a segment is silence.
const SETTLE_LAG: SampleCount = SampleCount::new(8_000);

/// How long a pause must last before the detector may be reset.
const RESET_PAUSE: SampleCount = SampleCount::new(2 * SETTLE_LAG.get());

/// How far a segment's start is behind the audio fed when sherpa-onnx
/// confirms its speech: the minimum speech (0.25 s) and two of its windows,
/// context included, which it backdates the start by, and the one window it
/// is still holding back.
const BACKDATE: SampleCount =
    SampleCount::new(4_000 + 2 * (WINDOW + CONTEXT) as u64 + WINDOW as u64);

/// Reset the detector, during a pause, once it has counted this many
/// samples, about an hour. sherpa-onnx counts samples in an `i32`, which
/// would overflow after 37 hours.
const RESET_AFTER: SampleCount = SampleCount::new(16_000 * 3_600);

/// How far above zero a token's log-probability may be and still read as
/// zero. The model's log-softmax can round a near-certain token a hair
/// above it; anything further above isn't a log-probability.
const ROUNDING_ABOVE_ZERO: f32 = 1e-4;

/// Where the model files are.
#[derive(Debug, Clone)]
pub struct ModelPaths {
    /// Parakeet TDT 0.6B v3 int8: `encoder.int8.onnx`, `decoder.int8.onnx`,
    /// `joiner.int8.onnx` and `tokens.txt`.
    pub parakeet_dir: PathBuf,
    /// Silero VAD v6 (`silero_vad.onnx`).
    pub vad_model: PathBuf,
    /// Threads for the recogniser.
    pub threads: u16,
}

/// How the hotword pass boosts: the score each hotword's tokens add, and
/// where the engine writes the vocabulary it splits them with.
#[derive(Debug, Clone)]
pub struct BoostSetup {
    /// What each matched hotword token adds to a beam's score
    /// (sherpa-onnx's `hotwords_score`, 0 by default, which boosts
    /// nothing): the bench ran 1.5, 2.0 and 3.0.
    pub score: f32,
    /// The vocabulary file the engine writes for each list (sherpa-onnx
    /// reads it by path when the recogniser is built). It's the engine's
    /// own: rewritten for every list, never read by nota.
    pub vocab: PathBuf,
}

/// Parakeet and Silero, loaded.
#[derive(Debug)]
pub struct SherpaModels {
    recognizer: Parakeet,
    vad: VadModelConfig,
    /// How to rebuild the recogniser for a hotword list; `None` for the
    /// greedy passes, which don't boost.
    boost: Option<Booster>,
}

/// What the hotword pass keeps to rebuild its recogniser for a list.
#[derive(Debug)]
struct Booster {
    /// The beam recogniser's config, without a vocabulary.
    config: OfflineRecognizerConfig,
    /// Parakeet's tokens, which the vocabulary is built from.
    tokens: HotwordTokens,
    /// The score and the vocabulary's path.
    setup: BoostSetup,
}

impl SherpaModels {
    /// Loads the recogniser and checks the VAD model loads.
    ///
    /// # Errors
    ///
    /// [`EngineError::Model`] if a file is missing or sherpa-onnx refuses
    /// it.
    pub fn load(paths: &ModelPaths) -> Result<Self, EngineError> {
        let config = parakeet_config(paths)?;
        let recognizer = create_recognizer(&config)?;
        Ok(Self {
            recognizer: Parakeet {
                recognizer,
                hotwords: None,
            },
            vad: vad_config(paths)?,
            boost: None,
        })
    }

    /// Loads the recogniser for the hotword pass: modified beam search,
    /// boosting nothing until [`Models::boost`] gives it a list, which
    /// rebuilds it with that list's vocabulary.
    ///
    /// # Errors
    ///
    /// As [`SherpaModels::load`], or [`EngineError::Model`] if
    /// `tokens.txt` can't be read or parsed.
    pub fn load_boosted(paths: &ModelPaths, setup: BoostSetup) -> Result<Self, EngineError> {
        let mut config = parakeet_config(paths)?;
        config.decoding_method = Some("modified_beam_search".into());
        config.hotwords_score = setup.score;
        let tokens = read_tokens(&paths.parakeet_dir.join("tokens.txt"))?;
        let recognizer = create_recognizer(&config)?;
        Ok(Self {
            recognizer: Parakeet {
                recognizer,
                hotwords: None,
            },
            vad: vad_config(paths)?,
            boost: Some(Booster {
                config,
                tokens,
                setup,
            }),
        })
    }
}

/// The greedy Parakeet config for the files in `paths`.
fn parakeet_config(paths: &ModelPaths) -> Result<OfflineRecognizerConfig, EngineError> {
    let file = |name: &str| existing(&paths.parakeet_dir.join(name));
    let mut config = OfflineRecognizerConfig::default();
    config.model_config.transducer.encoder = Some(file("encoder.int8.onnx")?);
    config.model_config.transducer.decoder = Some(file("decoder.int8.onnx")?);
    config.model_config.transducer.joiner = Some(file("joiner.int8.onnx")?);
    config.model_config.tokens = Some(file("tokens.txt")?);
    config.model_config.model_type = Some("nemo_transducer".into());
    config.model_config.num_threads = i32::from(paths.threads.max(1));
    config.model_config.provider = Some("cpu".into());
    config.decoding_method = Some("greedy_search".into());
    Ok(config)
}

/// The recogniser for `config`.
fn create_recognizer(config: &OfflineRecognizerConfig) -> Result<OfflineRecognizer, EngineError> {
    OfflineRecognizer::create(config)
        .ok_or_else(|| EngineError::Model("sherpa-onnx refused the Parakeet model".into()))
}

/// Parakeet's tokens, read from `path`.
fn read_tokens(path: &Path) -> Result<HotwordTokens, EngineError> {
    let text = std::fs::read_to_string(path)
        .map_err(|e| EngineError::Model(format!("can't read {}: {e}", path.display())))?;
    HotwordTokens::parse(&text).map_err(|e| EngineError::Model(e.to_string()))
}

/// The Silero config for the model in `paths`, checked to load.
fn vad_config(paths: &ModelPaths) -> Result<VadModelConfig, EngineError> {
    let vad = VadModelConfig {
        silero_vad: SileroVadModelConfig {
            model: Some(existing(&paths.vad_model)?),
            threshold: 0.5,
            // The pause threshold: a pause this long ends a segment.
            min_silence_duration: 0.15,
            min_speech_duration: 0.25,
            window_size: 512,
            // A real value: a huge one silently disables
            // `min_silence_duration` in 1.13.8.
            max_speech_duration: 30.0,
        },
        sample_rate: RATE_HZ,
        num_threads: 1,
        provider: Some("cpu".into()),
        ..VadModelConfig::default()
    };
    // Fail now rather than on the first audio.
    create_vad(&vad)?;
    Ok(vad)
}

impl Models for SherpaModels {
    type Detector = SileroDetector;
    type Transcriber = Parakeet;

    fn detector(&self, first: SampleIndex) -> Result<SileroDetector, EngineError> {
        Ok(SileroDetector {
            vad: create_vad(&self.vad)?,
            base: first,
            processed: SampleCount::ZERO,
            pending: Vec::with_capacity(WINDOW),
            onset: None,
            silent_until: first,
            speech_until: first,
            reset_after: RESET_AFTER,
            reset: false,
            segment_end: first,
        })
    }

    fn transcriber(&mut self) -> &mut Parakeet {
        &mut self.recognizer
    }

    /// Rebuilds the beam recogniser with `hotwords`' vocabulary and boosts
    /// the terms it splits as the model does, giving the rest. The greedy
    /// passes ignore it.
    fn boost(&mut self, hotwords: &[Hotword]) -> Result<Option<Vec<Hotword>>, EngineError> {
        let Some(booster) = &self.boost else {
            return Ok(None);
        };
        let prepared = prepare(&booster.tokens, hotwords);
        write_vocab(&booster.setup.vocab, &prepared.vocab)?;
        let mut config = booster.config.clone();
        config.model_config.modeling_unit = Some("bpe".into());
        config.model_config.bpe_vocab = Some(path_text(&booster.setup.vocab)?);
        let recognizer = OfflineRecognizer::create(&config).ok_or_else(|| {
            EngineError::Model(
                "sherpa-onnx refused the boosted recognizer: its vocabulary or bpe settings".into(),
            )
        })?;
        self.recognizer = Parakeet {
            recognizer,
            hotwords: stream_hotwords(prepared.hotwords),
        };
        Ok(Some(prepared.left_out))
    }
}

/// What each stream boosts for the admitted terms in `hotwords`
/// (sherpa-onnx's per-stream format): `None` when no term was admitted,
/// since an empty list isn't one. The text can't hold a NUL (every
/// hotword was checked at the protocol), so the crate's C string can't
/// fail on it.
fn stream_hotwords(hotwords: String) -> Option<String> {
    Some(hotwords).filter(|h| !h.is_empty())
}

/// Writes the vocabulary `text` to `path`, where sherpa-onnx reads it, as
/// a new file: whatever is at `path` is removed first (a symlink itself,
/// never what it points to), and the file is created only if nothing is
/// there, so the write can't follow a link onto another file.
#[expect(
    clippy::disallowed_methods,
    reason = "the engine's own scratch file, rewritten for every list: neither a recording nor the database"
)]
fn write_vocab(path: &Path, text: &str) -> Result<(), EngineError> {
    let failed =
        |e: std::io::Error| EngineError::Model(format!("can't write {}: {e}", path.display()));
    match std::fs::remove_file(path) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(failed(e)),
    }
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
        .map_err(failed)?;
    std::io::Write::write_all(&mut file, text.as_bytes()).map_err(failed)
}

/// `path` as the UTF-8 text sherpa-onnx's config takes.
fn path_text(path: &Path) -> Result<String, EngineError> {
    path.to_str()
        .map(str::to_owned)
        .ok_or_else(|| EngineError::Model(format!("path isn't UTF-8: {}", path.display())))
}

fn existing(path: &Path) -> Result<String, EngineError> {
    if !path.is_file() {
        return Err(EngineError::Model(format!(
            "model file missing: {}",
            path.display()
        )));
    }
    path.to_str()
        .map(str::to_owned)
        .ok_or_else(|| EngineError::Model(format!("model path isn't UTF-8: {}", path.display())))
}

fn create_vad(config: &VadModelConfig) -> Result<VoiceActivityDetector, EngineError> {
    // A 60 s buffer: segments are at most 30 s.
    VoiceActivityDetector::create(config, 60.0)
        .ok_or_else(|| EngineError::Model("sherpa-onnx refused the Silero VAD model".into()))
}

/// Parakeet TDT 0.6B v3: greedy, or beam search with hotwords.
pub struct Parakeet {
    recognizer: OfflineRecognizer,
    /// The hotwords each chunk's stream boosts, in sherpa-onnx's
    /// per-stream format; `None` boosts nothing.
    hotwords: Option<String>,
}

impl std::fmt::Debug for Parakeet {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Parakeet").finish_non_exhaustive()
    }
}

impl Transcriber for Parakeet {
    fn transcribe(&mut self, audio: &[f32]) -> Heard {
        let stream = match &self.hotwords {
            Some(hotwords) => self.recognizer.create_stream_with_hotwords(hotwords),
            None => self.recognizer.create_stream(),
        };
        stream.accept_waveform(RATE_HZ, audio);
        self.recognizer.decode(&stream);
        stream.get_result().map_or_else(Heard::default, |result| {
            heard_in(&result, SampleCount::new(audio.len() as u64))
        })
    }
}

/// What the recogniser's `result` heard in `len` samples of audio: its
/// text, and its words if it gave the tokens' times.
fn heard_in(result: &OfflineRecognizerResult, len: SampleCount) -> Heard {
    let words = match (&result.timestamps, &result.durations) {
        (Some(starts), durations) => {
            let tokens = Tokens {
                text: &result.tokens,
                starts,
                durations: durations.as_deref(),
                log_probs: result.ys_log_probs.as_deref(),
            };
            words_of(&tokens, len)
        }
        (None, _) => Vec::new(),
    };
    Heard {
        text: result.text.trim().to_owned(),
        words,
    }
}

/// A recogniser's tokens, with what it gives for each, one for one.
struct Tokens<'a> {
    /// Each token's text; a leading space starts a word.
    text: &'a [String],
    /// When each starts, in seconds from the start of the audio.
    starts: &'a [f32],
    /// How long each lasts, in seconds, if the recogniser says.
    durations: Option<&'a [f32]>,
    /// Each one's log-probability, if the recogniser says.
    log_probs: Option<&'a [f32]>,
}

/// The words in a recogniser's `tokens`, each started at its first token's
/// time and ended at its last token's time plus its duration (both in
/// seconds from the start of `len` samples of audio), or, without
/// durations, where the next word starts. A token after a space (its own,
/// or a token that is only a space) starts a word; punctuation stays with
/// the word before. Words are kept inside the audio, in order and not
/// overlapping. Empty if the times don't match the tokens one for one.
///
/// Each word's log-probability is its tokens' lowest ([`Lowest`]), as T10
/// (gaius-codius/nota#149) scored them. Log-probabilities that don't
/// match the tokens one for one leave every word's unknown, and its times
/// as they are.
fn words_of(tokens: &Tokens<'_>, len: SampleCount) -> Vec<TimedWord> {
    let Tokens {
        text: tokens,
        starts,
        durations,
        log_probs,
    } = *tokens;
    if starts.len() != tokens.len() || durations.is_some_and(|d| d.len() != tokens.len()) {
        return Vec::new();
    }
    let log_probs = log_probs.filter(|l| l.len() == tokens.len());
    let sample = |seconds: f32| {
        if seconds.is_nan() || seconds <= 0.0 {
            SampleCount::ZERO
        } else {
            at_seconds(seconds).unwrap_or(len).min(len)
        }
    };
    let mut words: Vec<TimedWord> = Vec::new();
    // Each word's lowest log-probability so far, beside it.
    let mut lowest: Vec<Lowest> = Vec::new();
    // Whether the next token with text starts a word: the first does, and
    // so does any after a space, even a space on its own (Parakeet's lone
    // `▁`, before a number's digits).
    let mut new_word = true;
    for (k, token) in tokens.iter().enumerate() {
        new_word |= token.starts_with(char::is_whitespace);
        let trimmed = token.trim();
        if trimmed.is_empty() {
            continue;
        }
        let end = durations.map(|d| sample(starts[k] + d[k]));
        let log_prob = log_probs.and_then(|l| token_log_prob(l[k]));
        match words.last_mut() {
            Some(word) if !new_word => {
                word.text.push_str(trimmed);
                if let Some(end) = end {
                    word.to = word.to.max(end);
                }
                if let Some(score) = lowest.last_mut() {
                    score.add(trimmed, log_prob);
                }
            }
            last => {
                let floor = last.map_or(SampleCount::ZERO, |word| word.to);
                let from = sample(starts[k]).max(floor);
                words.push(TimedWord {
                    text: trimmed.to_owned(),
                    from,
                    to: end.unwrap_or(from).max(from),
                    log_prob: None,
                });
                let mut score = Lowest::default();
                score.add(trimmed, log_prob);
                lowest.push(score);
            }
        }
        new_word = false;
    }
    for (word, score) in words.iter_mut().zip(&lowest) {
        word.log_prob = score.get();
    }
    // Without durations, each word runs on to the next, and the last to
    // the end of the audio.
    if durations.is_none() {
        let mut next = len;
        for word in words.iter_mut().rev() {
            word.to = next.max(word.from);
            next = word.from;
        }
    }
    words
}

/// A token's log-probability as the recogniser gave it: `None` if it
/// isn't one (NaN, infinite, or above zero by more than rounding), and
/// zero if it is above zero by no more than [`ROUNDING_ABOVE_ZERO`].
fn token_log_prob(value: f32) -> Option<LogProb> {
    // NaN fails the comparison; `min` takes a value just above zero to zero
    // and leaves every other one.
    if value <= ROUNDING_ABOVE_ZERO {
        LogProb::new(value.min(0.0))
    } else {
        None
    }
}

/// A word's score, built a token at a time: the lowest log-probability of
/// its tokens with a letter or digit, so punctuation glued to the word
/// doesn't count (as T10 left it out), not even when its value is missing.
/// A word of punctuation alone is scored by all its tokens.
#[derive(Debug, Clone, Copy, Default)]
struct Lowest {
    /// The tokens with a letter or digit.
    of_text: Least,
    /// All the tokens.
    of_all: Least,
}

impl Lowest {
    /// Adds `token`, whose log-probability is `log_prob`: `None` if the
    /// recogniser gave none, or gave a value that isn't one.
    fn add(&mut self, token: &str, log_prob: Option<LogProb>) {
        self.of_all.add(log_prob);
        if token.chars().any(char::is_alphanumeric) {
            self.of_text.add(log_prob);
        }
    }

    /// The word's score: its text tokens', or all its tokens' if it has
    /// none with text; `None` if one of those had no value.
    fn get(self) -> Option<LogProb> {
        if self.of_text.seen {
            self.of_text.get()
        } else {
            self.of_all.get()
        }
    }
}

/// The lowest of some tokens' log-probabilities.
#[derive(Debug, Clone, Copy, Default)]
struct Least {
    /// The lowest value so far.
    lowest: Option<LogProb>,
    /// Whether a token had no value: the lowest is then unknown, since
    /// the one missing might have been lower.
    missing: bool,
    /// Whether any token was added.
    seen: bool,
}

impl Least {
    /// Adds a token whose log-probability is `log_prob`; `None` if it had
    /// none.
    fn add(&mut self, log_prob: Option<LogProb>) {
        self.seen = true;
        match log_prob {
            Some(value) => self.lowest = Some(self.lowest.map_or(value, |l| l.min(value))),
            None => self.missing = true,
        }
    }

    /// The lowest; `None` if a token had no value, or none was added.
    fn get(self) -> Option<LogProb> {
        if self.missing { None } else { self.lowest }
    }
}

/// The sample `seconds` into the audio, to the nearest; `None` if negative,
/// not a number, or too far for a [`Duration`].
fn at_seconds(seconds: f32) -> Option<SampleCount> {
    let half_sample = Duration::from_nanos(31_250);
    let elapsed = Duration::try_from_secs_f32(seconds)
        .ok()?
        .checked_add(half_sample)?;
    SampleCount::started_within(elapsed, SampleRate::SPEECH)
}

/// Silero VAD over one track, reporting in track samples.
pub struct SileroDetector {
    vad: VoiceActivityDetector,
    /// The track sample the detector's own count starts at.
    base: SampleIndex,
    /// Samples fed to the detector since `base`.
    processed: SampleCount,
    /// Samples waiting to fill a window.
    pending: Vec<f32>,
    /// Where (in the detector's count) speech was first detected, while it
    /// still is.
    onset: Option<SampleCount>,
    silent_until: SampleIndex,
    /// The end of the latest speech seen, in track samples.
    speech_until: SampleIndex,
    /// [`RESET_AFTER`], or less in tests.
    reset_after: SampleCount,
    /// Whether the detector has been reset since it started.
    reset: bool,
    /// The end of the latest segment reported, in track samples.
    segment_end: SampleIndex,
}

impl std::fmt::Debug for SileroDetector {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SileroDetector")
            .field("base", &self.base)
            .field("processed", &self.processed)
            .field("onset", &self.onset)
            .field("silent_until", &self.silent_until)
            .finish_non_exhaustive()
    }
}

impl SileroDetector {
    fn feed_window(&mut self, window: &[f32], labels: &mut Labels) {
        self.vad.accept_waveform(window);
        self.processed = self
            .processed
            .saturating_add(SampleCount::new(window.len() as u64));
        if self.vad.detected() {
            self.onset.get_or_insert(self.processed);
        } else {
            self.onset = None;
        }
        self.drain(labels);
        let now = self.base.saturating_add(self.processed);
        if self.onset.is_some() {
            self.speech_until = now;
        }
        // In track samples, so a reset (which zeroes `processed`) can't
        // move it.
        let settled = match self.onset {
            // The speech being heard starts here, so a pause before it is
            // settled now. Left until its segment is finished, a short
            // pause would be known only when this speech ends, and the
            // chunker couldn't cut in it before then.
            Some(onset) => self.segment_start(onset.saturating_sub(BACKDATE)),
            None => now.saturating_sub(SETTLE_LAG),
        };
        self.silent_until = self.silent_until.max(settled);
        // Reset only well into a pause: a speech candidate the model hasn't
        // confirmed yet would otherwise be forgotten.
        let in_pause = now.saturating_count_since(self.speech_until) >= RESET_PAUSE;
        if self.onset.is_none()
            && self.vad.is_empty()
            && in_pause
            && self.processed >= self.reset_after
        {
            self.vad.reset();
            self.reset = true;
            self.base = self.base.saturating_add(self.processed);
            self.processed = SampleCount::ZERO;
        }
    }

    fn drain(&mut self, labels: &mut Labels) {
        while let Some(segment) = self.vad.front() {
            let start = SampleCount::new(u64::try_from(segment.start()).unwrap_or(0));
            let len = SampleCount::new(u64::try_from(segment.n()).unwrap_or(0));
            let from = self.segment_start(start);
            let to = self.base.saturating_add(start).saturating_add(len);
            self.segment_end = self.segment_end.max(to);
            self.speech_until = self.speech_until.max(to);
            if let Some(range) = SampleRange::new(from, to) {
                labels.segments.push(range);
            }
            self.vad.pop();
        }
    }

    /// The track sample a segment starts at, from its `start` in
    /// sherpa-onnx's count. After a reset, sherpa-onnx clamps a backdated
    /// start to where it was reset; the speech may have begun up to
    /// [`BACKDATE`] earlier, though not before the speech before it.
    fn segment_start(&self, start: SampleCount) -> SampleIndex {
        let from = self.base.saturating_add(start);
        if start == SampleCount::ZERO && self.reset {
            from.saturating_sub(BACKDATE).max(self.segment_end)
        } else {
            from
        }
    }

    fn labels(&self, mut labels: Labels) -> Labels {
        labels.silent_until = self.silent_until;
        labels
    }
}

impl Detector for SileroDetector {
    fn accept(&mut self, samples: &[f32]) -> Labels {
        let mut labels = Labels::default();
        self.pending.extend_from_slice(samples);
        let pending = std::mem::take(&mut self.pending);
        let (windows, rest) = pending.as_chunks::<WINDOW>();
        for window in windows {
            self.feed_window(window, &mut labels);
        }
        self.pending = rest.to_vec();
        self.labels(labels)
    }

    fn flush(&mut self) -> Labels {
        let mut labels = Labels::default();
        // Pad the last part-window with silence, then add a whole window of
        // it: the model keeps some of each window as context, so without
        // the extra one the last samples would never be looked at.
        let mut tail = std::mem::take(&mut self.pending);
        tail.resize(WINDOW * 2, 0.0);
        let (windows, _) = tail.as_chunks::<WINDOW>();
        for window in windows {
            self.feed_window(window, &mut labels);
        }
        self.vad.flush();
        self.drain(&mut labels);
        // Settled silence stays where the windows put it; the chunker
        // treats anything after as possible speech.
        self.labels(labels)
    }
}

#[cfg(test)]
mod tests {
    use std::io::Write as _;
    use std::path::PathBuf;

    use super::*;

    /// The vocabulary is written as a new file: a symlink at its path is
    /// replaced, never followed, so the file it points to (a recording,
    /// say) is left as it was; a file there is replaced.
    #[cfg(unix)]
    #[test]
    #[expect(
        clippy::disallowed_methods,
        reason = "test scaffolding: a scratch directory, not a recording or the database"
    )]
    fn the_vocabulary_never_follows_a_link() {
        let dir = std::env::temp_dir().join(format!("nota-vocab-link-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let other = dir.join("segment-000001.flac");
        std::fs::write(&other, b"audio").unwrap();
        let vocab = dir.join("hotword-vocab.txt");
        std::os::unix::fs::symlink(&other, &vocab).unwrap();
        write_vocab(&vocab, "a 0\n").unwrap();
        assert_eq!(std::fs::read(&other).unwrap(), b"audio");
        assert!(!std::fs::symlink_metadata(&vocab).unwrap().is_symlink());
        assert_eq!(std::fs::read_to_string(&vocab).unwrap(), "a 0\n");
        write_vocab(&vocab, "b 0\n").unwrap();
        assert_eq!(std::fs::read_to_string(&vocab).unwrap(), "b 0\n");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A vocabulary written where nothing is creates the file, holding
    /// exactly the text.
    #[test]
    #[expect(
        clippy::disallowed_methods,
        reason = "test scaffolding: a scratch directory, not a recording or the database"
    )]
    fn the_vocabulary_is_written_where_nothing_was() {
        let dir = std::env::temp_dir().join(format!("nota-vocab-fresh-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let vocab = dir.join("hotword-vocab.txt");
        write_vocab(&vocab, "a\t-1.0\n").unwrap();
        assert_eq!(std::fs::read_to_string(&vocab).unwrap(), "a\t-1.0\n");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Anything at the path that can't be removed, a directory here, stops
    /// the write with the removal's own error, not a later one's.
    #[test]
    #[expect(
        clippy::disallowed_methods,
        reason = "test scaffolding: a scratch directory, not a recording or the database"
    )]
    fn a_vocabulary_path_that_cannot_be_cleared_fails_with_why() {
        let dir = std::env::temp_dir().join(format!("nota-vocab-dir-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let vocab = dir.join("hotword-vocab.txt");
        std::fs::create_dir_all(&vocab).unwrap();
        // The error removing a directory gives on this system (EISDIR on
        // Linux, EPERM on macOS); creating the file would fail differently.
        let removing = std::fs::remove_file(&vocab).unwrap_err();
        let Err(EngineError::Model(why)) = write_vocab(&vocab, "a\t-1.0\n") else {
            panic!("a directory at the vocabulary's path was written over");
        };
        assert_eq!(why, format!("can't write {}: {removing}", vocab.display()));
        assert!(vocab.is_dir());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// The admitted terms are boosted as they are; with none admitted,
    /// nothing is.
    #[test]
    fn only_admitted_terms_are_boosted() {
        assert_eq!(
            stream_hotwords("amlodipine/bisoprolol".to_owned()).as_deref(),
            Some("amlodipine/bisoprolol")
        );
        assert_eq!(stream_hotwords(String::new()), None);
    }

    /// A UTF-8 path is given to sherpa-onnx as it is.
    #[test]
    fn a_utf8_path_is_its_text() {
        let path = Path::new("/run/nota/hotword-vocab-é.txt");
        assert_eq!(path_text(path).unwrap(), "/run/nota/hotword-vocab-é.txt");
    }

    /// Parakeet's config names each of its files in the folder, and asks
    /// for the transducer, the CPU, greedy search and the threads given.
    /// The files here are empty stand-ins: the config only checks they
    /// exist, and nothing here hands them to sherpa-onnx.
    #[test]
    #[expect(
        clippy::disallowed_methods,
        reason = "test scaffolding: a scratch directory, not a recording or the database"
    )]
    fn the_parakeet_config_names_its_files() {
        let dir = std::env::temp_dir().join(format!("nota-parakeet-cfg-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let names = [
            "encoder.int8.onnx",
            "decoder.int8.onnx",
            "joiner.int8.onnx",
            "tokens.txt",
        ];
        // Created new, so a link left at a name is refused, never followed.
        for name in names {
            std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(dir.join(name))
                .unwrap();
        }
        let paths = ModelPaths {
            parakeet_dir: dir.clone(),
            vad_model: dir.join("silero_vad_v6.onnx"),
            threads: 3,
        };
        let config = parakeet_config(&paths).unwrap();
        let in_dir = |name: &str| Some(dir.join(name).to_str().unwrap().to_owned());
        let model = &config.model_config;
        assert_eq!(model.transducer.encoder, in_dir(names[0]));
        assert_eq!(model.transducer.decoder, in_dir(names[1]));
        assert_eq!(model.transducer.joiner, in_dir(names[2]));
        assert_eq!(model.tokens, in_dir(names[3]));
        assert_eq!(model.model_type.as_deref(), Some("nemo_transducer"));
        assert_eq!(model.num_threads, 3);
        assert_eq!(model.provider.as_deref(), Some("cpu"));
        assert_eq!(config.decoding_method.as_deref(), Some("greedy_search"));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A VAD model that isn't there is refused, naming its path, before
    /// sherpa-onnx is asked to load anything.
    #[test]
    fn a_missing_vad_model_is_refused_by_name() {
        // Inside a file, so nothing can ever be there.
        let missing = Path::new(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml/silero_vad_v6.onnx");
        let paths = ModelPaths {
            parakeet_dir: missing.with_file_name("parakeet"),
            vad_model: missing.clone(),
            threads: 1,
        };
        let Err(EngineError::Model(why)) = vad_config(&paths) else {
            panic!("a missing VAD model gave a config");
        };
        assert_eq!(why, format!("model file missing: {}", missing.display()));
    }

    /// The model files in the test models' folder, or `None` (said on
    /// stderr) if they, or the `extra` files there, are absent. Fails
    /// instead when `NOTA_REQUIRE_TEST_MODELS=1`.
    fn test_models(extra: &[&str]) -> Option<(PathBuf, ModelPaths)> {
        let root = std::env::var_os("NOTA_TEST_MODELS")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .or_else(|| {
                std::env::var_os("HOME")
                    .map(|h| PathBuf::from(h).join(".local/share/nota/test-models"))
            })
            .unwrap_or_default();
        let paths = ModelPaths {
            parakeet_dir: root.join("parakeet-tdt-0.6b-v3-int8"),
            vad_model: root.join("silero_vad_v6.onnx"),
            threads: 2,
        };
        if !paths.vad_model.is_file() || !extra.iter().all(|file| root.join(file).is_file()) {
            assert!(
                std::env::var_os("NOTA_REQUIRE_TEST_MODELS").is_none_or(|v| v != "1"),
                "NOTA_REQUIRE_TEST_MODELS=1 but no test models in {}",
                root.display()
            );
            let _ = writeln!(
                std::io::stderr(),
                "skipped: no test models in {}",
                root.display()
            );
            return None;
        }
        Some((root, paths))
    }

    /// The models and the fixture's audio, or `None` (said on stderr) if
    /// they're absent. Fails instead when `NOTA_REQUIRE_TEST_MODELS=1`.
    fn models_and_fixture() -> Option<(SherpaModels, Vec<f32>)> {
        let wav = "fixtures/invented-lecture.wav";
        let (root, paths) = test_models(&[wav])?;
        let models = SherpaModels::load(&paths).unwrap();
        let wave = sherpa_onnx::Wave::read(root.join(wav).to_str().unwrap()).unwrap();
        Some((models, wave.samples().to_vec()))
    }

    /// Boosting writes the list's vocabulary where the setup says and
    /// boosts the terms it admits in every stream; an empty list then
    /// boosts nothing.
    #[test]
    #[expect(
        clippy::disallowed_methods,
        reason = "test scaffolding: a scratch directory, not a recording or the database"
    )]
    fn boosting_writes_the_vocabulary_and_boosts_its_terms() {
        let Some((_, paths)) = test_models(&[]) else {
            return;
        };
        let dir = std::env::temp_dir().join(format!("nota-vocab-boost-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let setup = BoostSetup {
            score: 2.0,
            vocab: dir.join("hotword-vocab.txt"),
        };
        let mut models = SherpaModels::load_boosted(&paths, setup.clone()).unwrap();
        let list = ["amlodipine", "Bisoprolol"].map(|t| Hotword::new(t).unwrap());
        let left_out = models.boost(&list).unwrap();
        let tokens = read_tokens(&paths.parakeet_dir.join("tokens.txt")).unwrap();
        let prepared = prepare(&tokens, &list);
        assert_eq!(left_out, Some(prepared.left_out.clone()));
        assert_eq!(
            std::fs::read_to_string(&setup.vocab).unwrap(),
            prepared.vocab
        );
        assert_ne!(prepared.admitted, Vec::<String>::new());
        assert_eq!(
            models.recognizer.hotwords.as_deref(),
            Some(prepared.hotwords.as_str())
        );
        // An empty list boosts nothing, rather than an empty term.
        assert_eq!(models.boost(&[]).unwrap(), Some(Vec::new()));
        assert_eq!(models.recognizer.hotwords, None);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Runs a detector from `first` over `audio` in 100 ms pieces; returns
    /// every segment and the final `silent_until`, checking the contract on
    /// the way.
    fn detect(mut detector: SileroDetector, first: u64, audio: &[f32]) -> (Vec<(u64, u64)>, u64) {
        let mut segments = Vec::new();
        let mut silent = first;
        let mut fed = first;
        let mut collect = |labels: Labels, reset, fed: u64, segments: &mut Vec<(u64, u64)>| {
            assert!(
                labels.silent_until.get() >= silent,
                "silent_until went back"
            );
            assert!(
                labels.silent_until.get() <= fed,
                "silent_until past the audio"
            );
            for s in labels.segments {
                let (from, to) = (s.start().get(), s.end().get());
                // A start widened to cover what a reset hid may reach back
                // over silence already reported, by at most the widening.
                let widened = if reset { BACKDATE.get() } else { 0 };
                assert!(
                    from + widened >= silent,
                    "{from}..{to} was called silence up to {silent}"
                );
                assert!(
                    from >= first && to <= fed + 2 * WINDOW as u64,
                    "{from}..{to}"
                );
                assert!(
                    segments.last().is_none_or(|&(_, end)| end <= from),
                    "out of order"
                );
                segments.push((from, to));
            }
            silent = labels.silent_until.get();
        };
        for piece in audio.chunks(1_600) {
            fed += piece.len() as u64;
            let labels = detector.accept(piece);
            collect(labels, detector.reset, fed, &mut segments);
        }
        let labels = detector.flush();
        collect(labels, detector.reset, fed, &mut segments);
        (segments, silent)
    }

    #[test]
    fn segments_and_settled_silence_fit_the_speech() {
        let Some((models, audio)) = models_and_fixture() else {
            return;
        };
        let first = 48_000;
        let detector = models.detector(SampleIndex::new(first)).unwrap();
        assert!(format!("{detector:?}").starts_with("SileroDetector"));
        assert!(format!("{models:?}").contains("Parakeet"));
        let (segments, silent) = detect(detector, first, &audio);
        // Four sentences; the 0.2 s pause may or may not split two.
        assert!((3..=4).contains(&segments.len()), "{segments:?}");
        // 0.5 s of silence leads.
        assert!(segments[0].0 >= first + 4_000, "{segments:?}");
        // Every loud 30 ms frame is in a segment or past settled silence.
        let end = first + audio.len() as u64;
        assert!(silent + 2 * SETTLE_LAG.get() >= end, "{silent}");
        for (k, frame) in audio.chunks(480).enumerate() {
            // Mean power over 0.01 (an RMS of 0.1), in a whole frame.
            let energy: f32 = frame.iter().map(|s| s * s).sum();
            let at = first + k as u64 * 480;
            if energy > 4.8 {
                let covered = at >= silent
                    || segments
                        .iter()
                        .any(|&(from, to)| from <= at + 480 && at < to);
                assert!(covered, "loud frame at {at} marked silent; {segments:?}");
            }
        }
    }

    /// A pause too short to settle on its own (0.25 s, under the 0.5 s
    /// lag) is settled when the speech after it is confirmed, exactly up to
    /// where that speech's segment will start, not when that speech ends.
    #[test]
    fn a_short_pause_is_settled_once_speech_resumes() {
        let Some((models, audio)) = models_and_fixture() else {
            return;
        };
        let (sentences, _) = detect(models.detector(SampleIndex::ZERO).unwrap(), 0, &audio);
        let sentence = |k: usize| {
            let (from, to) = sentences[k];
            &audio[usize::try_from(from).unwrap()..usize::try_from(to).unwrap()]
        };
        let (pause, tail) = (vec![0.0; 4_000], vec![0.0; 16_000]);
        let joined = [sentence(0), &pause, sentence(1), &tail].concat();
        let (segments, _) = detect(models.detector(SampleIndex::ZERO).unwrap(), 0, &joined);
        let [_, (resumed, ended)] = segments[..] else {
            panic!("{segments:?}");
        };

        // What's settled halfway through the second sentence.
        let halfway = usize::try_from(u64::midpoint(resumed, ended)).unwrap();
        let mut detector = models.detector(SampleIndex::ZERO).unwrap();
        let settled = detector.accept(&joined[..halfway]).silent_until;
        assert_eq!(settled.get(), resumed, "{segments:?}");
    }

    /// The detector is told the rate, threads and provider outright. With
    /// any of them left unset, sherpa-onnx's own default detects the same
    /// segments in the fixture, so only this test notices one going. It
    /// checks Silero's model, window and longest segment too.
    #[test]
    fn the_detector_is_configured_outright() {
        let Some((models, _)) = models_and_fixture() else {
            return;
        };
        assert_eq!(models.vad.sample_rate, RATE_HZ);
        assert_eq!(models.vad.num_threads, 1);
        assert_eq!(models.vad.provider.as_deref(), Some("cpu"));
        // Silero's model, window and longest segment are the ones given.
        let silero = &models.vad.silero_vad;
        assert!(
            silero
                .model
                .as_deref()
                .is_some_and(|m| m.ends_with("silero_vad_v6.onnx")),
            "{:?}",
            silero.model
        );
        assert_eq!(silero.window_size, 512);
        assert!((silero.max_speech_duration - 30.0).abs() < f32::EPSILON);
    }

    /// With the real model, every word comes with a log-probability: the
    /// linked library's result gives one per token, and the patched crate
    /// reads them, one for one with the tokens.
    #[test]
    fn parakeet_gives_every_word_a_log_probability() {
        let Some((mut models, audio)) = models_and_fixture() else {
            return;
        };
        // The first 15 s is enough speech, and keeps the test quick.
        let heard = models
            .transcriber()
            .transcribe(&audio[..audio.len().min(15 * 16_000)]);
        assert!(!heard.words.is_empty(), "{heard:?}");
        let unknown: Vec<_> = heard
            .words
            .iter()
            .filter(|w| w.log_prob.is_none())
            .collect();
        assert!(unknown.is_empty(), "{unknown:?}");
        // Not every word certain: the values are the model's, not a default.
        let unsure = heard
            .words
            .iter()
            .filter(|w| w.log_prob < Some(LogProb::CERTAIN))
            .count();
        assert!(unsure > 0, "{:?}", heard.words);
    }

    #[test]
    fn a_reset_in_a_pause_changes_nothing() {
        let Some((models, audio)) = models_and_fixture() else {
            return;
        };
        let (plain, plain_silent) = detect(models.detector(SampleIndex::ZERO).unwrap(), 0, &audio);
        let mut resetting = models.detector(SampleIndex::ZERO).unwrap();
        resetting.reset_after = SampleCount::new(8_000);
        let (reset, reset_silent) = detect(resetting, 0, &audio);
        assert_eq!(plain.len(), reset.len(), "{plain:?} vs {reset:?}");
        // The same speech, starts possibly widened to cover what a reset
        // hid.
        for (a, b) in plain.iter().zip(&reset) {
            assert!(b.0 <= a.0 + 2 * WINDOW as u64, "{plain:?} vs {reset:?}");
            assert!(a.0 <= b.0 + BACKDATE.get(), "{plain:?} vs {reset:?}");
            assert!(
                a.1.abs_diff(b.1) <= 2 * WINDOW as u64,
                "{plain:?} vs {reset:?}"
            );
        }
        assert!(plain_silent.abs_diff(reset_silent) <= 2 * WINDOW as u64);
    }

    /// Only a start clamped to a reset is widened: not one later in the
    /// audio, nor one at the start of the track.
    #[test]
    fn only_a_start_clamped_to_a_reset_is_widened() {
        let Some((models, _)) = models_and_fixture() else {
            return;
        };
        let mut detector = models.detector(SampleIndex::ZERO).unwrap();
        detector.base = SampleIndex::new(100_000);
        let start = |detector: &SileroDetector, start| {
            detector.segment_start(SampleCount::new(start)).get()
        };
        assert_eq!(start(&detector, 0), 100_000);

        detector.reset = true;
        assert_eq!(start(&detector, 20_000), 120_000);
        assert_eq!(start(&detector, 0), 100_000 - BACKDATE.get());
        // Not before the end of the speech before it.
        detector.segment_end = SampleIndex::new(98_000);
        assert_eq!(start(&detector, 0), 98_000);
    }

    fn tokens(tokens: &[&str]) -> Vec<String> {
        tokens.iter().map(|&t| t.to_owned()).collect()
    }

    /// The words in `t`, timed by `starts` and `durations`, with no
    /// log-probabilities.
    fn timed_words(
        t: &[String],
        starts: &[f32],
        durations: Option<&[f32]>,
        len: SampleCount,
    ) -> Vec<TimedWord> {
        let tokens = Tokens {
            text: t,
            starts,
            durations,
            log_probs: None,
        };
        words_of(&tokens, len)
    }

    /// The words' log-probabilities, `None` for unknown.
    fn scores(words: &[TimedWord]) -> Vec<Option<f32>> {
        words.iter().map(|w| w.log_prob.map(LogProb::get)).collect()
    }

    /// Each word is scored by its lowest token log-probability, not the
    /// mean, and punctuation glued to it doesn't count.
    #[test]
    fn a_word_is_scored_by_its_least_sure_token() {
        // "amylodian." as T10 saw it: one bad token among sure ones.
        let t = tokens(&[" amy", "lo", "dian", ".", " is"]);
        let starts = [0.0, 0.1, 0.2, 0.3, 0.4];
        let log_probs = [-0.2, -1.954, -0.05, -3.0, -0.01];
        let tokens = Tokens {
            text: &t,
            starts: &starts,
            durations: None,
            log_probs: Some(&log_probs),
        };
        let words = words_of(&tokens, SampleCount::new(16_000));
        // The full stop is surer of nothing, but isn't the word's.
        assert_eq!(scores(&words), [Some(-1.954), Some(-0.01)]);
        assert_eq!(words[0].text, "amylodian.");
    }

    /// A word of punctuation alone, which only the first can be, is scored
    /// by its punctuation; a lone space token, in no word, counts for none.
    #[test]
    fn punctuation_alone_and_lone_spaces_are_scored_as_they_should_be() {
        let t = tokens(&["\"", " ", "1", "9", " ok"]);
        let starts = [0.0, 0.1, 0.1, 0.2, 0.3];
        let log_probs = [-0.7, -5.0, -0.3, -0.2, -0.1];
        let tokens = Tokens {
            text: &t,
            starts: &starts,
            durations: None,
            log_probs: Some(&log_probs),
        };
        let words = words_of(&tokens, SampleCount::new(16_000));
        let texts: Vec<_> = words.iter().map(|w| w.text.as_str()).collect();
        assert_eq!(texts, ["\"", "19", "ok"]);
        assert_eq!(scores(&words), [Some(-0.7), Some(-0.3), Some(-0.1)]);
    }

    /// A token whose value isn't a log-probability leaves its word
    /// unknown, not scored by the rest; a hair above zero is zero.
    #[test]
    fn a_token_without_a_log_probability_leaves_its_word_unknown() {
        let t = tokens(&[" a", "b", " c", " d", " e", " f"]);
        let starts = [0.0, 0.1, 0.2, 0.3, 0.4, 0.5];
        let log_probs = [-0.1, f32::NAN, 0.5, f32::NEG_INFINITY, 5e-5, -0.0];
        let tokens = Tokens {
            text: &t,
            starts: &starts,
            durations: None,
            log_probs: Some(&log_probs),
        };
        let words = words_of(&tokens, SampleCount::new(16_000));
        assert_eq!(scores(&words), [None, None, None, Some(0.0), Some(0.0)]);
        // Zero is the one zero, whatever its sign came as.
        assert_eq!(words[4].log_prob.map(LogProb::to_bits), Some(0));
    }

    /// The rounding allowance ends at [`ROUNDING_ABOVE_ZERO`]: that value is
    /// zero, and the next `f32` above it isn't a log-probability.
    #[test]
    fn rounding_above_zero_stops_at_its_bound() {
        let past = f32::from_bits(ROUNDING_ABOVE_ZERO.to_bits() + 1);
        assert_eq!(token_log_prob(ROUNDING_ABOVE_ZERO), Some(LogProb::CERTAIN));
        assert_eq!(token_log_prob(past), None);
    }

    /// Values either side of zero: the smallest above it counts as zero,
    /// both zeros are the one zero, and the largest below it is kept.
    #[test]
    fn token_log_probs_either_side_of_zero() {
        let tiny = f32::from_bits(1);
        assert_eq!(token_log_prob(tiny), Some(LogProb::CERTAIN));
        assert_eq!(token_log_prob(0.0).map(LogProb::to_bits), Some(0));
        assert_eq!(token_log_prob(-0.0).map(LogProb::to_bits), Some(0));
        assert_eq!(token_log_prob(-tiny).map(LogProb::get), Some(-tiny));
        for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, 1.0] {
            assert_eq!(token_log_prob(bad), None, "{bad}");
        }
    }

    /// A recogniser's result gives its trimmed text and its words, each
    /// with its score; without the tokens' times, the text alone.
    #[test]
    fn a_result_gives_its_text_and_words() {
        let mut result = OfflineRecognizerResult {
            text: " hi amylo ".to_owned(),
            tokens: tokens(&[" hi", " amy", "lo"]),
            timestamps: Some(vec![0.0, 0.25, 0.5]),
            durations: Some(vec![0.25, 0.25, 0.25]),
            ys_log_probs: Some(vec![-0.1, -0.2, -1.954]),
        };
        let heard = heard_in(&result, SampleCount::new(16_000));
        assert_eq!(heard.text, "hi amylo");
        let words: Vec<_> = heard.words.iter().map(|w| w.text.as_str()).collect();
        assert_eq!(words, ["hi", "amylo"]);
        assert_eq!(heard.words[1].from, SampleCount::new(4_000));
        assert_eq!(heard.words[1].to, SampleCount::new(12_000));
        assert_eq!(scores(&heard.words), [Some(-0.1), Some(-1.954)]);

        result.timestamps = None;
        let heard = heard_in(&result, SampleCount::new(16_000));
        assert_eq!(heard.text, "hi amylo");
        assert!(heard.words.is_empty(), "{heard:?}");
    }

    /// Punctuation without a value doesn't take its word's score away,
    /// since punctuation doesn't count toward it; in a word of punctuation
    /// alone, it does.
    #[test]
    fn punctuation_without_a_value_leaves_its_words_score() {
        let t = tokens(&[" amy", "lo", ".", " ?"]);
        let starts = [0.0, 0.1, 0.2, 0.3];
        let log_probs = [-0.2, -1.954, f32::NAN, f32::NAN];
        let tokens = Tokens {
            text: &t,
            starts: &starts,
            durations: None,
            log_probs: Some(&log_probs),
        };
        let words = words_of(&tokens, SampleCount::new(16_000));
        assert_eq!(scores(&words), [Some(-1.954), None]);
    }

    /// Log-probabilities that don't match the tokens one for one, or none
    /// at all, leave every word unknown and keep its times.
    #[test]
    fn mismatched_log_probabilities_keep_the_words_without_scores() {
        let t = tokens(&[" a", " b"]);
        let starts = [0.0, 0.5];
        let len = SampleCount::new(16_000);
        let timed = timed_words(&t, &starts, None, len);
        for log_probs in [Some(&[-0.1][..]), Some(&[-0.1, -0.2, -0.3][..]), None] {
            let tokens = Tokens {
                text: &t,
                starts: &starts,
                durations: None,
                log_probs,
            };
            let words = words_of(&tokens, len);
            assert_eq!(words, timed, "{log_probs:?}");
            assert_eq!(scores(&words), [None, None], "{log_probs:?}");
        }
    }

    /// The words as (text, from, to) in samples.
    fn spans(words: &[TimedWord]) -> Vec<(&str, u64, u64)> {
        words
            .iter()
            .map(|w| (w.text.as_str(), w.from.get(), w.to.get()))
            .collect()
    }

    #[test]
    fn words_are_grouped_from_parakeets_tokens() {
        // As Parakeet gives them for "Today we look at the sea. When".
        let t = tokens(&[
            " Toda", "y", " we", " look", " at", " the", " se", "a", ".", " W", "hen",
        ]);
        let starts = [
            0.4, 0.72, 0.96, 1.2, 1.44, 1.6, 1.76, 2.08, 2.24, 2.48, 2.64,
        ];
        let durations = [
            0.32, 0.24, 0.24, 0.24, 0.16, 0.16, 0.32, 0.16, 0.24, 0.16, 0.08,
        ];
        let len = SampleCount::new(48_000);
        let words = timed_words(&t, &starts, Some(&durations), len);
        assert_eq!(
            spans(&words),
            [
                ("Today", 6_400, 15_360),
                ("we", 15_360, 19_200),
                ("look", 19_200, 23_040),
                ("at", 23_040, 25_600),
                ("the", 25_600, 28_160),
                ("sea.", 28_160, 39_680),
                ("When", 39_680, 43_520),
            ]
        );
        // Without durations, each word runs to the next, the last to the
        // end of the audio.
        let words = timed_words(&t[..4], &starts[..4], None, len);
        assert_eq!(
            spans(&words),
            [
                ("Today", 6_400, 15_360),
                ("we", 15_360, 19_200),
                ("look", 19_200, 48_000)
            ]
        );
    }

    #[test]
    fn words_stay_in_the_audio_in_order() {
        let len = SampleCount::new(16_000);
        // A first token without a space starts a word; a token of only
        // space is skipped; times before the start, past the end, or going
        // back are kept in place.
        let t = tokens(&["Hi", " ", " there", " now", " end"]);
        let starts = [-0.5, 0.1, 0.2, 0.05, 2.0];
        let durations = [0.7, 0.0, 0.3, 0.1, 1.0];
        let words = timed_words(&t, &starts, Some(&durations), len);
        assert_eq!(
            spans(&words),
            [
                ("Hi", 0, 3_200),
                ("there", 3_200, 8_000),
                ("now", 8_000, 8_000),
                ("end", 16_000, 16_000),
            ]
        );
        // A space on its own, as Parakeet gives one before a number's
        // digits, starts a word too.
        let t = tokens(&[" in", " ", "1", "9", "9", "0", "."]);
        let starts = [0.1, 0.3, 0.3, 0.4, 0.5, 0.6, 0.7];
        let words = timed_words(&t, &starts, None, len);
        assert_eq!(
            spans(&words),
            [("in", 1_600, 4_800), ("1990.", 4_800, 16_000)]
        );
        // A time that isn't a number is the start.
        let words = timed_words(&tokens(&[" a", " b"]), &[f32::NAN, 0.5], None, len);
        assert_eq!(spans(&words), [("a", 0, 8_000), ("b", 8_000, 16_000)]);
        // Times that don't match the tokens give no words.
        assert!(timed_words(&t, &starts[..4], None, len).is_empty());
        assert!(timed_words(&t, &starts, Some(&durations[..2]), len).is_empty());
        assert!(timed_words(&[], &[], None, len).is_empty());
        // A huge time is the end of the audio.
        assert_eq!(at_seconds(f32::MAX), None);
        let words = timed_words(&tokens(&[" x"]), &[f32::MAX], None, len);
        assert_eq!(spans(&words), [("x", 16_000, 16_000)]);
        // Seconds to the nearest sample, whatever f32 makes of them.
        assert_eq!(at_seconds(0.72), Some(SampleCount::new(11_520)));
        assert_eq!(at_seconds(0.0), Some(SampleCount::ZERO));
        assert_eq!(at_seconds(-1.0), None);
    }

    #[test]
    fn reset_after_is_an_hour_and_backdate_matches_sherpa() {
        assert_eq!(RESET_AFTER.get(), 57_600_000);
        // sherpa-onnx: start = tail - 2 * window - min_speech_samples, its
        // window being 576 samples and its tail 512 behind the audio fed.
        assert_eq!(BACKDATE.get(), 5_664);
        assert_eq!(RESET_PAUSE.get(), 16_000);
        assert!(SETTLE_LAG.get() > BACKDATE.get() + 2 * WINDOW as u64);
    }
}
