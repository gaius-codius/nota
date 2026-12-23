//! Writes the synthetic seeds for the fuzz targets: journals for
//! `journal_reader` into `fuzz/in/`, engine-protocol frames for
//! `engine_protocol` into `fuzz/in-protocol/`, and decider replies for
//! `llm_reply` into `fuzz/in-reply/`. Run from the `fuzz/` directory.
//! Existing seed journals are left alone; the protocol and reply seeds are
//! written afresh each run, so they always carry the current protocol
//! version and the readers' current shapes. With a target's name as its
//! argument, it writes only that target's seeds.
//!
//! The writer names each journal after its id, so each seed is written in
//! `seeds.tmp/`, then copied into `in/` under the seed's name. The protocol
//! seeds are encoded with `nota_core::protocol::encode`. Each protocol seed,
//! and each reply seed a reader in the target takes, is read back by that
//! reader before it is written, so a seed the target would refuse fails
//! here. All file
//! operations go through the recorder's filesystem layer.

use std::io;
use std::path::Path;
use std::sync::Arc;

use nota_core::decide::{Answer, Decision};
use nota_core::messages::{
    AudioChunk, FromEngine, HeardWord, Hotword, ProtocolVersion, ToEngine, Transcript,
};
use nota_core::protocol::{Frame, FrameReader, WireMessage, encode};
use nota_core::{
    Clock, Drift, EpochAnchor, EpochId, LogProb, SampleIndex, SampleRange, SampleRate, SessionTime,
    SystemClock, TrackId,
};
use nota_llm::http::read_response;
use nota_llm::reply::{ReplyError, parse, parse_answer};
use nota_recorder::fs::{Fs, FsFile, StdFile, StdFs};
use nota_recorder::journal::format::{HEADER_LEN, MAX_FRAME_SAMPLES};
use nota_recorder::journal::{JournalHeader, JournalId, JournalWriter};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

/// `len` samples of `i * step` for i = 0, 1, 2..., wrapping.
fn tone(len: usize, step: i16) -> Vec<i16> {
    std::iter::successors(Some(0_i16), |i| Some(i.wrapping_add(1)))
        .take(len)
        .map(|i| i.wrapping_mul(step))
        .collect()
}

/// Makes `dir` unless it's already there.
fn ensure_dir(dir: &Path) -> io::Result<()> {
    match StdFs.create_dir(dir) {
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => Ok(()),
        other => other,
    }
}

/// Writes the seed `name` in `dir` with `fill`, unless it already exists,
/// by way of the journal `header` names in `scratch`.
fn seed(
    dir: &Path,
    scratch: &Path,
    name: &str,
    header: JournalHeader,
    first: u64,
    fill: impl FnOnce(&mut JournalWriter<StdFile>) -> Result<()>,
) -> Result<()> {
    let target = dir.join(name);
    if target.exists() {
        return Ok(());
    }
    // A journal left over from an interrupted run would block the create.
    match StdFs.remove(&scratch.join(header.id().file_name())) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e.into()),
        _ => {}
    }
    let clock: Arc<dyn Clock> = Arc::new(SystemClock::start()?);
    let mut w = JournalWriter::create(&StdFs, scratch, header, SampleIndex::new(first), clock)?;
    fill(&mut w)?;
    let path = w.path().to_path_buf();
    w.finish()?;
    // The layer renames only within a directory: copy, then remove.
    let bytes = StdFs.read(&path)?;
    let mut out = StdFs.create(&target)?;
    out.write_all(&bytes)?;
    out.sync()?;
    StdFs.sync_dir(dir)?;
    StdFs.remove(&path)?;
    Ok(())
}

/// Writes the seeds of the target named as the one argument, or of every
/// target with none. The weekly run seeds only the target it fuzzes, so a
/// seed one target's reader no longer takes can't stop another target's
/// run.
fn main() -> Result<()> {
    // The filesystem layer wants absolute paths.
    let here = std::env::current_dir()?;
    let mut args = std::env::args().skip(1);
    let (target, extra) = (args.next(), args.next());
    if extra.is_some() {
        return Err("give at most one target".into());
    }
    match target.as_deref() {
        None => {
            // The protocol and reply seeds first: they don't depend on in/,
            // so a stale journal seed there can't stop them being written.
            protocol_seeds(&here.join("in-protocol"))?;
            reply_seeds(&here.join("in-reply"))?;
            journal_seeds(&here)
        }
        Some("journal_reader") => journal_seeds(&here),
        Some("engine_protocol") => protocol_seeds(&here.join("in-protocol")),
        Some("llm_reply") => reply_seeds(&here.join("in-reply")),
        Some(other) => Err(format!("no seeds for the target {other:?}").into()),
    }
}

/// Writes the `journal_reader` seeds in `here`'s `in/`, by way of
/// `seeds.tmp/`, leaving any already there alone.
fn journal_seeds(here: &Path) -> Result<()> {
    let (dir, scratch) = (&here.join("in"), &here.join("seeds.tmp"));
    ensure_dir(dir)?;
    ensure_dir(scratch)?;
    // Each journal's epoch starts at its first sample, `first`, a second
    // per epoch number into the session; a later epoch is a device 120 ppm
    // slow.
    let speech = |id, track, epoch: u32, first| {
        JournalHeader::new(
            JournalId::new(id),
            TrackId::new(track),
            EpochAnchor {
                id: EpochId::new(epoch),
                start: SessionTime::from_nanos(u64::from(epoch) * 1_000_000_000),
                first_sample: SampleIndex::new(first),
                rate: SampleRate::SPEECH,
                drift: if epoch > 0 {
                    Drift::from_ppb(-120_000).unwrap_or(Drift::ZERO)
                } else {
                    Drift::ZERO
                },
            },
        )
    };

    seed(dir, scratch, "empty.journal", speech(0, 0, 0, 0), 0, |_| {
        Ok(())
    })?;
    seed(
        dir,
        scratch,
        "one_track.journal",
        speech(0, 0, 0, 0),
        0,
        |w| {
            for len in [10, 160, 1] {
                w.append(&tone(len, 7))?;
            }
            Ok(())
        },
    )?;
    // Another track, a later epoch and journal, starting partway in.
    seed(
        dir,
        scratch,
        "later_journal.journal",
        speech(7, 1, 2, 480),
        480,
        |w| {
            for round in 0..3 {
                w.append(&tone(32 + round, 5))?;
            }
            Ok(())
        },
    )?;
    seed(
        dir,
        scratch,
        "split_append.journal",
        speech(1, 0, 0, 0),
        0,
        |w| {
            w.append(&tone(MAX_FRAME_SAMPLES as usize + 500, 11))?;
            Ok(())
        },
    )?;
    older_copy(dir, "one_track.journal", "untimed.journal", 2)?;
    older_copy(dir, "later_journal.journal", "undrifted.journal", 3)
}

/// Writes the engine-protocol seeds in `dir`: the current version's
/// handshake; a hotwords message with two hotwords, `amlodipine` and
/// `varicose veins`; two samples of context; and a transcript of "hi yo"
/// over samples 0..16 whose first word has the log-probability −0.5 and
/// whose second has none, so a run reaches the word fields from the start.
fn protocol_seeds(dir: &Path) -> Result<()> {
    ensure_dir(dir)?;
    frame_seed::<FromEngine>(dir, "hello", &Frame::Hello(ProtocolVersion::CURRENT))?;

    let hotword =
        |text| Hotword::new(text).map_err(|e| format!("the hotwords seed's {text:?}: {e}"));
    let hotwords = vec![hotword("amlodipine")?, hotword("varicose veins")?];
    frame_seed(
        dir,
        "hotwords",
        &Frame::Message(ToEngine::Hotwords(hotwords)),
    )?;

    let context = AudioChunk::new(
        TrackId::new(0),
        SampleIndex::new(512),
        SampleRate::SPEECH,
        vec![1, -2],
    )
    .ok_or("context past the last sample")?;
    frame_seed(dir, "context", &Frame::Message(ToEngine::Context(context)))?;

    let range = |start, end| {
        SampleRange::new(SampleIndex::new(start), SampleIndex::new(end)).ok_or("a reversed range")
    };
    let hi = HeardWord::new("hi".to_owned(), range(0, 8)?)
        .ok_or("a word without text")?
        .with_log_prob(Some(LogProb::new(-0.5).ok_or("not a log-probability")?));
    let yo = HeardWord::new("yo".to_owned(), range(8, 16)?).ok_or("a word without text")?;
    let transcript = Transcript::new(TrackId::new(0), range(0, 16)?, "hi yo".to_owned())
        .ok_or("a transcript over no samples")?
        .with_words(vec![hi, yo])
        .map_err(|_| "words outside the transcript")?;
    frame_seed(
        dir,
        "transcript",
        &Frame::Message(FromEngine::Transcript(transcript)),
    )
}

/// Writes `frame`, encoded, to `name` in `dir`, in place of anything
/// there. Fails if the protocol's reader doesn't read the bytes back as
/// exactly that one frame: AFL takes a seed the target refuses without a
/// word, so a bad seed fails here instead.
fn frame_seed<M: WireMessage + PartialEq>(dir: &Path, name: &str, frame: &Frame<M>) -> Result<()> {
    let bytes = encode(frame).map_err(|e| format!("the {name} seed doesn't encode: {e}"))?;
    let mut input = bytes.as_slice();
    let read = FrameReader::new(&mut input)
        .read_frame::<M>()
        .map_err(|e| format!("the {name} seed doesn't read back: {e}"))?;
    if read.as_ref() != Some(frame) || !input.is_empty() {
        return Err(format!("the {name} seed doesn't read back as its frame").into());
    }
    replace_seed(dir, name, &bytes)
}

/// Writes `bytes` to `name` in `dir`, in place of anything there.
fn replace_seed(dir: &Path, name: &str, bytes: &[u8]) -> Result<()> {
    let target = dir.join(name);
    match StdFs.remove(&target) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e.into()),
        _ => {}
    }
    let mut out = StdFs.create(&target)?;
    out.write_all(bytes)?;
    out.sync()?;
    StdFs.sync_dir(dir)?;
    Ok(())
}

/// The real reply llama-server gave to a question about two candidates,
/// with its token probabilities: yes to the first, no to the second.
const LLAMA_REPLY: &[u8] = include_bytes!("../../../crates/nota-llm/src/reply/llama_reply.json");

/// An OpenAI-compatible endpoint's reply to a question about three
/// candidates, in the shape such servers give: no to the first, yes to the
/// others, and no token probabilities.
const ENDPOINT_REPLY: &str = r#"{"id":"chatcmpl-seed","object":"chat.completion","created":1765324800,"model":"local-model","choices":[{"index":0,"message":{"role":"assistant","content":"{\"decisions\":[{\"id\":1,\"apply\":false},{\"id\":2,\"apply\":true},{\"id\":3,\"apply\":true}]}","refusal":null},"logprobs":null,"finish_reason":"stop"}],"usage":{"prompt_tokens":412,"completion_tokens":31,"total_tokens":443},"system_fingerprint":"fp_seed"}"#;

/// A CLI's bare answer to a question about four candidates, as `codex
/// exec` prints it, with its newline.
const CODEX_ANSWER: &str = "{\"decisions\":[{\"id\":1,\"apply\":true},{\"id\":2,\"apply\":true},{\"id\":3,\"apply\":false},{\"id\":4,\"apply\":true}]}\n";

/// The answer inside the Claude seed: yes to its one candidate.
const CLAUDE_ANSWER: &str = r#"{"decisions":[{"id":1,"apply":true}]}"#;

/// Writes the `llm_reply` seeds in `dir`, each a shape the decider reads:
/// - `llama`, llama-server's real reply in an HTTP response with a length
/// - `endpoint`, an OpenAI-compatible endpoint's reply, chunked
/// - `codex`, a CLI's bare answer
/// - `claude`, Claude's JSON result around its structured answer
///
/// Each but `claude` is read back first as its decider reads it, and must
/// give the answers written in it, so a seed the target would refuse fails
/// here. No reader in the target takes `claude`, since nota-llm keeps
/// Claude's reader to itself: it is checked to be JSON, with the answer in
/// it readable, and gives the fuzzer a CLI's result to mutate.
fn reply_seeds(dir: &Path) -> Result<()> {
    ensure_dir(dir)?;
    let (yes, no) = (Answer::Yes, Answer::No);

    let llama = with_length(LLAMA_REPLY);
    expect_completion("llama", &llama, &[yes, no], true)?;
    replace_seed(dir, "llama", &llama)?;

    let endpoint = chunked(ENDPOINT_REPLY.as_bytes());
    expect_completion("endpoint", &endpoint, &[no, yes, yes], false)?;
    replace_seed(dir, "endpoint", &endpoint)?;

    expect_answer("codex", CODEX_ANSWER, &[yes, yes, no, yes])?;
    replace_seed(dir, "codex", CODEX_ANSWER.as_bytes())?;

    // Nothing in the target reads Claude's wrapper (nota-llm keeps that
    // reader to itself), so the answer inside it is checked, and the whole
    // must be JSON that the bare-answer reader refuses for its shape alone.
    expect_answer("claude", CLAUDE_ANSWER, &[yes])?;
    let result = format!(
        r#"{{"type":"result","subtype":"success","is_error":false,"duration_ms":2310,"num_turns":2,"result":"{}","session_id":"00000000-0000-4000-8000-000000000000","structured_output":{CLAUDE_ANSWER}}}"#,
        CLAUDE_ANSWER.replace('"', "\\\""),
    );
    match parse_answer(&result, 1) {
        Err(ReplyError::NotDecisions(_)) => {}
        other => return Err(format!("the claude seed isn't a JSON result: {other:?}").into()),
    }
    replace_seed(dir, "claude", result.as_bytes())
}

/// `body` in an HTTP 200 response that gives its length.
fn with_length(body: &[u8]) -> Vec<u8> {
    let mut bytes = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n",
        body.len()
    )
    .into_bytes();
    bytes.extend_from_slice(body);
    bytes
}

/// `body` in a chunked HTTP 200 response, in chunks of at most 128 bytes.
fn chunked(body: &[u8]) -> Vec<u8> {
    let mut bytes =
        b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nTransfer-Encoding: chunked\r\n\r\n"
            .to_vec();
    for chunk in body.chunks(128) {
        bytes.extend_from_slice(format!("{:x}\r\n", chunk.len()).as_bytes());
        bytes.extend_from_slice(chunk);
        bytes.extend_from_slice(b"\r\n");
    }
    bytes.extend_from_slice(b"0\r\n\r\n");
    bytes
}

/// Fails unless `response`, the seed `name`, reads as an HTTP response
/// whose body is a chat completion giving `want`, with a probability for
/// every answer if `probabilities`, or for none.
fn expect_completion(
    name: &str,
    response: &[u8],
    want: &[Answer],
    probabilities: bool,
) -> Result<()> {
    let read = read_response(&mut &response[..])
        .map_err(|e| format!("the {name} seed isn't a response: {e}"))?;
    let decisions = parse(&read.body, want.len())
        .map_err(|e| format!("the {name} seed's reply isn't read: {e}"))?;
    expect_decisions(name, &decisions, want, probabilities)
}

/// Fails unless `text`, the seed `name`, trimmed, reads as a CLI's bare
/// answer giving `want`.
fn expect_answer(name: &str, text: &str, want: &[Answer]) -> Result<()> {
    let decisions = parse_answer(text.trim(), want.len())
        .map_err(|e| format!("the {name} seed's answer isn't read: {e}"))?;
    expect_decisions(name, &decisions, want, false)
}

/// Fails unless `decisions` give `want`, with a probability on each if
/// `probabilities`, or on none.
fn expect_decisions(
    name: &str,
    decisions: &[Decision],
    want: &[Answer],
    probabilities: bool,
) -> Result<()> {
    let answers: Vec<Answer> = decisions.iter().map(|d| d.answer).collect();
    if answers != want {
        return Err(format!("the {name} seed reads as {answers:?}, not {want:?}").into());
    }
    if !decisions.iter().all(|d| d.yes.is_some() == probabilities) {
        return Err(format!("the {name} seed's probabilities aren't as written").into());
    }
    Ok(())
}

/// Writes the seed `name` in `dir` as the journal of `version` an older
/// nota wrote: the seed `from` with its header cut to the fields that
/// version had (version 3 has no drift, bytes 46..50 of version 4;
/// version 2 no anchor, bytes 30..50), and the CRC over the fields left.
/// The frames are as they were.
fn older_copy(dir: &Path, from: &str, name: &str, version: u16) -> Result<()> {
    let target = dir.join(name);
    if target.exists() {
        return Ok(());
    }
    let fields = match version {
        3 => 46,
        2 => 30,
        _ => return Err(format!("no older version {version}").into()),
    };
    let timed = StdFs.read(&dir.join(from))?;
    // A seed left by a run before version 4 would cut wrongly.
    if timed.get(8..10) != Some(&4_u16.to_le_bytes()[..]) {
        return Err(format!("{from} isn't a version 4 journal: delete in/ and run again").into());
    }
    let (Some(kept), Some(frames)) = (timed.get(..fields), timed.get(HEADER_LEN..)) else {
        return Err(format!("{from} is shorter than a header").into());
    };
    let mut bytes = kept.to_vec();
    bytes[8..10].copy_from_slice(&version.to_le_bytes());
    let crc = crc32fast::hash(&bytes);
    bytes.extend_from_slice(&crc.to_le_bytes());
    bytes.extend_from_slice(frames);
    let mut out = StdFs.create(&target)?;
    out.write_all(&bytes)?;
    out.sync()?;
    StdFs.sync_dir(dir)?;
    Ok(())
}
