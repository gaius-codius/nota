//! The real models on the invented-lecture fixture: speech the engine has
//! never heard, synthesized from `fixtures/invented-lecture.txt` by
//! `scripts/fetch-test-models.sh`. Skips (and says so on stderr) when the
//! models or the fixture are absent, and fails instead when
//! `NOTA_REQUIRE_TEST_MODELS=1`, as in CI; they're never committed.

// Test code throughout: clippy allows unwraps and panics in it.
#![cfg(test)]

use std::io::Write;
use std::path::{Path, PathBuf};

use nota_core::messages::{AudioChunk, FromEngine, ProtocolVersion, ToEngine};
use nota_core::protocol::{Frame, FrameReader, encode};
use nota_core::{SampleIndex, SampleRate, TrackId};
use nota_engine::child;
use nota_engine::chunker::ChunkerConfig;
use nota_engine::sherpa::{ModelPaths, SherpaModels};

/// The test-models directory, if it holds everything.
fn test_models() -> Option<(ModelPaths, PathBuf)> {
    let root = std::env::var_os("NOTA_TEST_MODELS")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/share/nota/test-models"))
        })
        .unwrap_or_default();
    let paths = ModelPaths {
        parakeet_dir: root.join("parakeet-tdt-0.6b-v3-int8"),
        vad_model: root.join("silero_vad_v6.onnx"),
        threads: 4,
    };
    let wav = root.join("fixtures/invented-lecture.wav");
    let present = paths.parakeet_dir.join("encoder.int8.onnx").is_file()
        && paths.vad_model.is_file()
        && wav.is_file();
    if !present {
        assert!(
            std::env::var_os("NOTA_REQUIRE_TEST_MODELS").is_none_or(|v| v != "1"),
            "NOTA_REQUIRE_TEST_MODELS=1 but no test models in {} (run scripts/fetch-test-models.sh)",
            root.display()
        );
        let _ = writeln!(
            std::io::stderr(),
            "skipped: no test models in {} (run scripts/fetch-test-models.sh)",
            root.display()
        );
    }
    present.then_some((paths, wav))
}

fn words(text: &str) -> Vec<String> {
    text.split_whitespace()
        .map(|w| {
            w.chars()
                .filter(|c| c.is_alphanumeric())
                .collect::<String>()
                .to_lowercase()
        })
        .filter(|w| !w.is_empty())
        .collect()
}

/// Word-level edit distance.
fn distance(a: &[String], b: &[String]) -> usize {
    let mut row: Vec<usize> = (0..=b.len()).collect();
    for (i, x) in a.iter().enumerate() {
        let mut prev = row[0];
        row[0] = i + 1;
        for (j, y) in b.iter().enumerate() {
            let here = (row[j + 1] + 1)
                .min(row[j] + 1)
                .min(prev + usize::from(x != y));
            prev = row[j + 1];
            row[j + 1] = here;
        }
    }
    row[b.len()]
}

/// The fixture's samples.
fn read_wav(wav: &Path) -> Vec<i16> {
    let wave = sherpa_onnx::Wave::read(wav.to_str().unwrap()).unwrap();
    assert_eq!(wave.sample_rate(), 16_000);
    #[expect(
        clippy::cast_possible_truncation,
        reason = "the wave's samples are 16-bit values scaled by 1/32768, clamped back into range"
    )]
    wave.samples()
        .iter()
        .map(|&s| (s * 32_768.0).clamp(-32_768.0, 32_767.0) as i16)
        .collect()
}

#[test]
fn the_fixture_transcribes() {
    let Some((paths, wav)) = test_models() else {
        return;
    };
    let samples = read_wav(&wav);

    // As the recorder sends it: 100 ms at a time, from a non-zero position.
    let track = TrackId::new(0);
    let first = 48_000_u64;
    let mut input = encode::<ToEngine>(&Frame::Hello(ProtocolVersion::CURRENT)).unwrap();
    for (k, part) in samples.chunks(1_600).enumerate() {
        let at = SampleIndex::new(first + k as u64 * 1_600);
        let chunk = AudioChunk::new(track, at, SampleRate::SPEECH, part.to_vec()).unwrap();
        input.extend(encode(&Frame::Message(ToEngine::Audio(chunk))).unwrap());
    }
    input.extend(encode(&Frame::Message(ToEngine::Flush { track })).unwrap());

    let mut output = Vec::new();
    child::run(
        &input[..],
        &mut output,
        ChunkerConfig::live(SampleRate::SPEECH),
        || SherpaModels::load(&paths),
    )
    .unwrap();

    let mut reader = FrameReader::new(&output[..]);
    assert_eq!(
        reader.read_frame::<FromEngine>().unwrap(),
        Some(Frame::Hello(ProtocolVersion::CURRENT))
    );
    let mut texts = Vec::new();
    let mut confirmed = first;
    while let Some(frame) = reader.read_frame::<FromEngine>().unwrap() {
        match frame {
            Frame::Message(FromEngine::Transcript(t)) => {
                assert_eq!(t.range().start().get(), confirmed);
                assert!(
                    t.range().len().get() <= 160_000,
                    "a chunk over the 10 s cap"
                );
                // Its words, in order, inside its range, spelling its text.
                let words = t.words();
                assert!(!words.is_empty(), "no words for {:?}", t.text());
                let mut from = t.range().start();
                for word in words {
                    assert!(word.range().start() >= from, "{words:?}");
                    assert!(word.range().end() <= t.range().end(), "{words:?}");
                    from = word.range().end();
                }
                let spelt: Vec<&str> = words
                    .iter()
                    .map(nota_core::messages::HeardWord::text)
                    .collect();
                assert_eq!(spelt.join(" "), t.text());
                // Timed through the chunk, not bunched at its start: the
                // last word ends in the second half of the speech.
                let last = words[words.len() - 1].range();
                let first_word = words[0].range().start();
                assert!(
                    last.end().get() - first_word.get()
                        >= (t.range().end().get() - first_word.get()) / 2,
                    "{words:?}"
                );
                texts.push(t.into_text());
            }
            Frame::Message(FromEngine::Confirmed { up_to, .. }) => confirmed = up_to.get(),
            Frame::Message(FromEngine::LeftOut(_)) => panic!("left-out terms with no hotwords"),
            Frame::Hello(_) => panic!("second hello"),
        }
    }
    assert_eq!(confirmed, first + samples.len() as u64);
    // 17.6 s of speech with a 10 s cap: cut at least once.
    assert!(texts.len() >= 2, "{texts:?}");

    let heard = words(&texts.join(" "));
    let said = words(include_str!("fixtures/invented-lecture.txt"));
    let errors = distance(&heard, &said);
    // At most one word in twenty wrong.
    assert!(errors * 20 <= said.len(), "{errors} errors: {heard:?}");
}

/// The words of the first text a new engine gives for `audio`, which starts
/// at `at` and is sent 100 ms at a time, given `context`.
fn first_heard(
    paths: &ModelPaths,
    context: Option<AudioChunk>,
    at: SampleIndex,
    audio: &[i16],
) -> Vec<String> {
    let track = TrackId::new(0);
    let mut messages: Vec<ToEngine> = context.map(ToEngine::Context).into_iter().collect();
    for (k, part) in audio.chunks(1_600).enumerate() {
        let at = SampleIndex::new(at.get() + k as u64 * 1_600);
        let chunk = AudioChunk::new(track, at, SampleRate::SPEECH, part.to_vec()).unwrap();
        messages.push(ToEngine::Audio(chunk));
    }
    messages.push(ToEngine::Flush { track });
    let mut input = encode::<ToEngine>(&Frame::Hello(ProtocolVersion::CURRENT)).unwrap();
    for message in messages {
        input.extend(encode(&Frame::Message(message)).unwrap());
    }
    let mut output = Vec::new();
    child::run(
        &input[..],
        &mut output,
        ChunkerConfig::live(SampleRate::SPEECH),
        || SherpaModels::load(paths),
    )
    .unwrap();
    let mut reader = FrameReader::new(&output[..]);
    while let Some(frame) = reader.read_frame::<FromEngine>().unwrap() {
        if let Frame::Message(FromEngine::Transcript(t)) = frame {
            return words(t.text());
        }
    }
    panic!("no text");
}

/// 45 s into speech without a pause, the context is only its last 30 s,
/// and starts inside a word. A word too short to be found on its own is
/// still heard after it.
#[test]
fn a_short_word_is_heard_after_context_that_starts_mid_speech() {
    let Some((paths, wav)) = test_models() else {
        return;
    };
    let fixture = read_wav(&wav);
    assert_eq!(
        fixture.len(),
        282_000,
        "the fixture changed: find its words"
    );
    // The second sentence, and its word "water", 0.2 s long.
    let sentence = &fixture[87_680..149_440];
    let word = &sentence[8_000..11_200];
    // Speech, a cut in the middle of 0.1 s of silence, the word, a pause,
    // and speech enough that the next cut is in that pause.
    let mut stream: Vec<i16> = sentence.iter().cycle().take(45 * 16_000).copied().collect();
    stream.resize(stream.len() + 800, 0);
    let cut = stream.len();
    let mut rest = vec![0; 800];
    rest.extend(word);
    rest.resize(rest.len() + 24_000, 0);
    rest.extend(sentence.iter().cycle().take(10 * 16_000));

    let from = (cut - 480_000).next_multiple_of(512);
    let context = AudioChunk::new(
        TrackId::new(0),
        SampleIndex::new(from as u64),
        SampleRate::SPEECH,
        stream[from..].to_vec(),
    );
    assert!(context.is_some());
    let at = SampleIndex::new(cut as u64);
    assert_eq!(first_heard(&paths, context, at, &rest), ["water"]);
    // Without it the word is lost: otherwise this shows nothing.
    let cold = first_heard(&paths, None, at, &rest);
    assert!(!cold.is_empty() && cold[0] != "water", "{cold:?}");
}
