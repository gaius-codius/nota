//! The real engine child (`nota engine asr`) under the recorder's
//! supervisor: killed with SIGKILL mid-chunk, it's restarted, no audio goes
//! untranscribed, and text resumes within 10 s; killed where a chunk was
//! cut inside speech, it gives the text it would have given. Skips (and
//! says so on stderr) when the test models or the fixture are absent, and
//! fails instead when `NOTA_REQUIRE_TEST_MODELS=1`, as in CI; see
//! `scripts/fetch-test-models.sh`.

// Test code throughout: clippy allows unwraps and panics in it.
#![cfg(test)]

use std::ffi::OsString;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::Duration;

use nota_core::messages::{AudioChunk, Transcript};
use nota_core::{Clock, SampleIndex, SampleRate, SystemClock, TrackId};
use nota_recorder::engine::pass::PassConfig;
use nota_recorder::engine::{
    EngineCommand, EngineConfig, EngineEvent, EngineStatus, EngineSupervisor, OfflineReason,
};

fn test_models() -> Option<PathBuf> {
    let root = std::env::var_os("NOTA_TEST_MODELS")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/share/nota/test-models"))
        })
        .unwrap_or_default();
    let present = root
        .join("parakeet-tdt-0.6b-v3-int8/encoder.int8.onnx")
        .is_file()
        && root.join("silero_vad_v6.onnx").is_file()
        && root.join("fixtures/invented-lecture.wav").is_file();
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
    present.then_some(root)
}

/// The samples of a 16 kHz mono 16-bit PCM WAV file.
fn read_wav(path: &Path) -> Vec<i16> {
    let bytes = std::fs::read(path).unwrap();
    assert_eq!(&bytes[..4], b"RIFF");
    assert_eq!(&bytes[8..12], b"WAVE");
    let mut at = 12;
    let mut format = None;
    while at + 8 <= bytes.len() {
        let id = &bytes[at..at + 4];
        let len = u32::from_le_bytes(bytes[at + 4..at + 8].try_into().unwrap()) as usize;
        let body = &bytes[at + 8..at + 8 + len];
        if id == b"fmt " {
            let channels = u16::from_le_bytes([body[2], body[3]]);
            let rate = u32::from_le_bytes(body[4..8].try_into().unwrap());
            let bits = u16::from_le_bytes([body[14], body[15]]);
            format = Some((channels, rate, bits));
        } else if id == b"data" {
            assert_eq!(format, Some((1, 16_000, 16)));
            return body
                .as_chunks::<2>()
                .0
                .iter()
                .map(|&p| i16::from_le_bytes(p))
                .collect();
        }
        at += 8 + len + len % 2;
    }
    panic!("no data chunk in {}", path.display());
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

/// The real engine, from this build, with the shipped timings.
fn engine_config(root: &Path) -> EngineConfig {
    EngineConfig::new(engine_command(root, "live"))
}

/// The command for the real engine, from this build, cutting as `pass`
/// does.
fn engine_command(root: &Path, pass: &str) -> EngineCommand {
    EngineCommand {
        program: PathBuf::from(env!("CARGO_BIN_EXE_nota")),
        args: [
            "engine",
            "asr",
            "--parakeet",
            root.join("parakeet-tdt-0.6b-v3-int8").to_str().unwrap(),
            "--vad",
            root.join("silero_vad_v6.onnx").to_str().unwrap(),
            "--threads",
            "2",
            "--pass",
            pass,
        ]
        .into_iter()
        .map(OsString::from)
        .collect(),
    }
}

/// Acceptance (GAI-128) with the real engine.
#[test]
fn killed_mid_chunk_the_real_engine_resumes_without_losing_audio() {
    let Some(root) = test_models() else {
        return;
    };
    let samples = read_wav(&root.join("fixtures/invented-lecture.wav"));
    let track = TrackId::new(0);
    let config = engine_config(&root);
    let clock: Arc<dyn Clock> = Arc::new(SystemClock::start().unwrap());
    let (mut supervisor, events) = EngineSupervisor::start(config, Arc::clone(&clock)).unwrap();
    let mut seen = Vec::new();
    let mut next_event = |within: Duration| {
        let event = events
            .recv_timeout(within)
            .unwrap_or_else(|_| panic!("timed out"));
        seen.push((clock.now(), event.clone()));
        event
    };

    let pid = loop {
        if let EngineEvent::Status(EngineStatus::Online { pid }) =
            next_event(Duration::from_secs(60))
        {
            break pid;
        }
    };

    // The first 8 s, then wait for the first text.
    let pieces: Vec<&[i16]> = samples.chunks(1_600).collect();
    let mut sent = 0;
    let mut feed = |supervisor: &mut EngineSupervisor, k: usize| {
        let chunk = AudioChunk::new(
            track,
            SampleIndex::new(sent),
            SampleRate::SPEECH,
            pieces[k].to_vec(),
        )
        .unwrap();
        sent += pieces[k].len() as u64;
        supervisor.send_audio(chunk).unwrap();
    };
    for k in 0..80 {
        feed(&mut supervisor, k);
    }
    let sent_at_kill = 80 * 1_600;
    // The supervisor sends each text before the confirmation that releases
    // it, so wait for that confirmation too.
    let mut confirmed;
    let mut heard = false;
    loop {
        match next_event(Duration::from_secs(30)) {
            EngineEvent::Transcript(_) => heard = true,
            EngineEvent::Confirmed { up_to, .. } => {
                confirmed = up_to.get();
                if heard {
                    break;
                }
            }
            _ => {}
        }
    }

    // Mid-chunk: the engine holds audio it hasn't confirmed.
    assert!(confirmed < sent_at_kill, "{confirmed}");
    let status = Command::new("kill")
        .args(["-KILL", &pid.to_string()])
        .status()
        .unwrap();
    assert!(status.success());
    let killed_at = clock.now();
    for k in 80..pieces.len() {
        feed(&mut supervisor, k);
    }
    supervisor.flush(track);

    // Down, then up again, then text again.
    let mut resumed = None;
    let mut offline = false;
    let total = samples.len() as u64;
    while confirmed < total {
        match next_event(Duration::from_secs(30)) {
            EngineEvent::Status(EngineStatus::Offline(reason)) => {
                assert!(matches!(reason, OfflineReason::Exited { .. }), "{reason:?}");
                offline = true;
            }
            EngineEvent::Transcript(_) if offline && resumed.is_none() => {
                resumed = Some(clock.now());
            }
            EngineEvent::Confirmed { up_to, .. } => {
                if !offline {
                    // Confirmed by the old engine after the kill was sent.
                    assert!(up_to.get() < sent_at_kill);
                }
                confirmed = up_to.get();
            }
            _ => {}
        }
    }
    assert!(offline);
    // Every sample was dealt with: none skipped, all confirmed.
    assert!(
        !seen
            .iter()
            .any(|(_, e)| matches!(e, EngineEvent::Skipped { .. })),
        "audio skipped"
    );
    let took = resumed.unwrap().checked_duration_since(killed_at).unwrap();
    assert!(
        took < Duration::from_secs(10),
        "text resumed after {took:?}"
    );

    assert_text_reads_as_the_fixture(&seen);
}

/// The text runs in order without overlap and reads as the fixture.
fn assert_text_reads_as_the_fixture(seen: &[(nota_core::SessionTime, EngineEvent)]) {
    let mut last_end = 0;
    let mut text = Vec::new();
    for (_, event) in seen {
        if let EngineEvent::Transcript(t) = event {
            assert!(t.range().start().get() >= last_end, "overlapping text");
            last_end = t.range().end().get();
            text.push(t.text().to_owned());
        }
    }
    let heard = words(&text.join(" "));
    let said = words(include_str!(
        "../../nota-engine/tests/fixtures/invented-lecture.txt"
    ));
    let errors = distance(&heard, &said);
    assert!(errors * 10 <= said.len(), "{errors} errors: {heard:?}");
}

/// A second at 16 kHz.
const S: usize = 16_000;

/// Speech whose first chunk, `cap` seconds long at most, can only be cut
/// inside it: the fixture's second sentence over and over, with no pause,
/// up to a tenth of a second of silence just before the cap, too short for
/// a pause and the quietest place to cut. Then its word "water", a pause,
/// and more speech. The word is 0.2 s long, less than a detector starting
/// there needs to call it speech, and the next cut is in the pause after
/// it, so it's in a chunk of its own.
fn speech_cut_before_a_short_word(fixture: &[i16], cap: usize) -> Vec<i16> {
    assert_eq!(
        fixture.len(),
        282_000,
        "the fixture changed: find its words"
    );
    let sentence = &fixture[87_680..149_440];
    let word = &sentence[8_000..11_200];
    let quiet = S / 10;
    // The word ends 0.05 s before the cap.
    let lead = cap * S - S / 20 - word.len() - quiet;
    // The sentence runs up to the word it's cut before.
    let from = (8_000 + sentence.len() - lead % sentence.len()) % sentence.len();
    let mut samples: Vec<i16> = sentence
        .iter()
        .cycle()
        .skip(from)
        .take(lead)
        .copied()
        .collect();
    samples.resize(lead + quiet, 0);
    samples.extend(word);
    samples.resize(samples.len() + S * 3 / 2, 0);
    samples.extend(sentence.iter().cycle().take((cap + 1) * S));
    samples
}

/// What the engine under `config` hears in `samples`, sent `frame` at a
/// time, and where each chunk ends. Only `cap` seconds are sent until the
/// first is confirmed, so the engine has nothing else to answer; if `kill`,
/// it's killed then, before the rest is sent.
fn hear(
    config: EngineConfig,
    samples: &[i16],
    frame: usize,
    cap: usize,
    kill: bool,
) -> (Vec<Transcript>, Vec<u64>) {
    let track = TrackId::new(0);
    let clock: Arc<dyn Clock> = Arc::new(SystemClock::start().unwrap());
    let (mut supervisor, events) = EngineSupervisor::start(config, clock).unwrap();
    // Longer than nextest lets a test run: a slow machine isn't a failure.
    let next = || events.recv_timeout(Duration::from_mins(5)).unwrap();
    let send = |supervisor: &mut EngineSupervisor, from: usize, to: usize| {
        for (k, part) in samples[from..to].chunks(frame).enumerate() {
            let at = SampleIndex::new((from + k * frame) as u64);
            let chunk = AudioChunk::new(track, at, SampleRate::SPEECH, part.to_vec()).unwrap();
            supervisor.send_audio(chunk).unwrap();
        }
    };
    let pid = loop {
        if let EngineEvent::Status(EngineStatus::Online { pid }) = next() {
            break pid;
        }
    };
    let mut texts = Vec::new();
    send(&mut supervisor, 0, cap * S);
    let mut cuts = loop {
        match next() {
            EngineEvent::Transcript(text) => texts.push(text),
            EngineEvent::Confirmed { up_to, .. } => break vec![up_to.get()],
            other => panic!("{other:?}"),
        }
    };
    if kill {
        let status = Command::new("kill")
            .args(["-KILL", &pid.to_string()])
            .status()
            .unwrap();
        assert!(status.success());
        let down = next();
        assert!(
            matches!(down, EngineEvent::Status(EngineStatus::Offline(_))),
            "{down:?}"
        );
    }
    send(&mut supervisor, cap * S, samples.len());
    supervisor.flush(track);
    let mut restarts = 0;
    while cuts.last() != Some(&(samples.len() as u64)) {
        match next() {
            EngineEvent::Transcript(text) => texts.push(text),
            EngineEvent::Confirmed { up_to, .. } => cuts.push(up_to.get()),
            EngineEvent::Status(EngineStatus::Online { .. }) => restarts += 1,
            other => panic!("{other:?}"),
        }
    }
    assert_eq!(restarts, usize::from(kill));
    (texts, cuts)
}

/// An engine under `config` killed right after a cut inside speech gives
/// the same chunks and text as one left alone, with the word after the cut
/// among them.
fn killed_at_a_cut_in_speech_it_hears_the_same(
    root: &Path,
    mut config: EngineConfig,
    frame: usize,
    cap: usize,
) {
    // A slow machine mustn't have the wait for the cut taken for the end of
    // the audio, or its decode for a hang.
    config.idle_flush = Duration::from_hours(1);
    config.request_timeout = Duration::from_hours(1);
    let fixture = read_wav(&root.join("fixtures/invented-lecture.wav"));
    let samples = speech_cut_before_a_short_word(&fixture, cap);
    let (alone, cuts) = hear(config.clone(), &samples, frame, cap, false);
    // The first cut is in the short silence before the word, and the chunk
    // after it holds the word: otherwise this shows nothing.
    let quiet_ends = (cap * S - S / 20 - 3_200) as u64;
    let quiet = quiet_ends - 1_600..=quiet_ends;
    assert!(quiet.contains(&cuts[0]), "{cuts:?}");
    let word = alone.iter().find(|t| t.range().start().get() == cuts[0]);
    let word = word.unwrap_or_else(|| panic!("no text from the cut at {}: {alone:?}", cuts[0]));
    assert_eq!(words(word.text()), ["water"]);

    let killed = hear(config, &samples, frame, cap, true);
    assert_eq!(killed, (alone, cuts));
}

/// The final pass, sent a second at a time and cut at 25 s at most.
#[test]
fn a_final_pass_killed_at_a_cut_in_speech_gives_the_same_text() {
    let Some(root) = test_models() else {
        return;
    };
    let config = PassConfig::final_pass(engine_command(&root, "final")).engine;
    killed_at_a_cut_in_speech_it_hears_the_same(&root, config, S, 25);
}

/// The live pass, sent a tenth of a second at a time and cut at 10 s at
/// most.
#[test]
fn a_live_engine_killed_at_a_cut_in_speech_gives_the_same_text() {
    let Some(root) = test_models() else {
        return;
    };
    killed_at_a_cut_in_speech_it_hears_the_same(&root, engine_config(&root), S / 10, 10);
}
