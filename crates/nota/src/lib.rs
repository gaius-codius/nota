//! The `nota` program. Every role is this one executable:
//!
//! - `nota`: the Home screen, which lists the library's sessions and
//!   sets up a new recording with `r`, or records with the last settings
//!   with `R` (see `app`);
//! - `nota record`: records a session, the system audio and the microphone
//!   as two tracks, with live text on the Recording screen (see `record`
//!   for how it stops safely);
//! - `nota engine asr`: the speech engine child, which `nota record`
//!   starts and talks to over stdin and stdout, and the app starts for the
//!   final pass after each recording (see `jobs` and `final_pass`);
//! - `nota engine llama-server PROGRAM ARGS…`: starts the local decider's
//!   llama-server tied to the nota that ran it, so it ends when nota does
//!   (see `nota_llm::lifeline`).
//! - `nota pack`: builds term packs, from the committed lists of a shipped
//!   pack or from a user's glossary, and writes a pack's credits (see
//!   `pack`).
//! - `nota bench`: runs a session's or a fixture's term clean-up
//!   candidates through several deciders and reports the differences side
//!   by side, for development, and compares two runs' logs (see `bench`).
//!
//! The binary's `main` only calls [`main`]; the code is here so its tests
//! can turn on the `fake-capture` feature.
//!
//! The one native library here is libdbus-1, through the `dbus` crate
//! (Linux only, already linked by cpal for rtkit): `nota record` asks
//! logind for a sleep lock over it (see `inhibit`).

use std::ffi::OsString;
use std::io::{self, Write};
use std::path::PathBuf;
use std::process::ExitCode;

use nota_core::SampleRate;
use nota_core::recorder::{self, Input, Setup};
use nota_engine::chunker::ChunkerConfig;
use nota_engine::sherpa::{BoostSetup, ModelPaths};

mod app;
mod bench;
mod choice;
mod cleanup;
#[cfg(feature = "fake-capture")]
mod fake_engine;
mod final_pass;
mod hotword_pass;
mod inhibit;
mod jobs;
mod latency;
mod library;
mod live;
mod pack;
mod record;
#[cfg(unix)]
mod settings;
mod terminal;
#[cfg(feature = "fake-capture")]
mod tone;

use record::RecordArgs;

const USAGE: &str = "\
usage: nota [--data DIR] [--parakeet DIR --vad FILE]
       nota record [--title TEXT] [--data DIR] [--parakeet DIR --vad FILE]
                   [--mic NODE] [--system NODE]
       nota engine asr --parakeet DIR --vad FILE [--threads N] [--pass live|final]
       nota engine asr --parakeet DIR --vad FILE [--threads N] --pass hotword
                       --boost SCORE --vocab FILE
       nota engine llama-server PROGRAM [ARGS...]
       nota pack build DIR --out FILE
       nota pack glossary FILE --out FILE --author NAME [--name NAME]
                          [--version TEXT] [--language CODE]
       nota pack notice FILE
       nota bench --engines NAMES (--session N [--data DIR] | --fixture FILE)
                  [--precheck on|off] [--log DIR]
       nota bench compare OLD NEW";

/// What was asked for.
#[derive(Debug)]
enum Command {
    /// Home, and recordings from it.
    App(RecordArgs),
    Record(RecordArgs),
    /// `nota engine asr`: the speech engine child.
    EngineAsr(EngineSetup),
    /// `nota engine llama-server`: the server program and its arguments.
    EngineLlama(Vec<OsString>),
    /// `nota pack`: builds a pack, or writes its credits.
    Pack(pack::PackCommand),
    /// `nota bench`: runs deciders side by side, or compares two runs'
    /// logs.
    Bench(bench::BenchCommand),
    /// `nota engine fake`: the engine child with stand-in models (tests
    /// only).
    #[cfg(feature = "fake-capture")]
    EngineFake(ChunkerConfig),
}

/// Runs the command in `args` (without the program name).
#[must_use]
pub fn main(args: &[OsString]) -> ExitCode {
    let command = match parse(args) {
        Ok(command) => command,
        Err(err) => return fail(&format!("{err}\n{USAGE}"), 2),
    };
    match command {
        Command::App(args) => {
            let (said, ran) = app::app(&args);
            // What the recordings reported, even if nota then failed.
            if !said.is_empty() {
                say(&said.join("\n"));
            }
            match ran {
                Ok(()) => ExitCode::SUCCESS,
                Err(err) => fail(&format!("nota: {err}"), 1),
            }
        }
        // The child's stderr is the recorder's to route; it never reaches
        // the screen's terminal.
        Command::EngineAsr(setup) => {
            match nota_engine::run_asr(&setup.paths, setup.chunking, setup.boost) {
                Ok(()) => ExitCode::SUCCESS,
                Err(err) => fail(&format!("nota engine asr: {err}"), 1),
            }
        }
        // Returns only if the server couldn't be started in its place.
        Command::EngineLlama(server) => {
            let err = nota_llm::lifeline::exec_tied(&server);
            fail(&format!("nota engine llama-server: {err}"), 1)
        }
        #[cfg(feature = "fake-capture")]
        Command::EngineFake(chunking) => match fake_engine::run(chunking) {
            Ok(()) => ExitCode::SUCCESS,
            Err(err) => fail(&format!("nota engine fake: {err}"), 1),
        },
        // No screen is open: what a pack command prints goes to stdout.
        Command::Pack(command) => match pack::run(&command, &mut io::stdout()) {
            Ok(()) => ExitCode::SUCCESS,
            Err(err) => fail(&format!("nota pack: {err}"), 1),
        },
        // No screen is open: the report goes to stdout.
        Command::Bench(command) => match bench::dispatch(&command, &mut io::stdout()) {
            Ok(()) => ExitCode::SUCCESS,
            Err(err) => fail(&format!("nota bench: {err}"), 1),
        },
        Command::Record(args) => match record::record(&args) {
            Ok(outcome) => {
                let mut text = format!(
                    "nota: recorded to {} ({} segments)",
                    outcome.session.display(),
                    outcome.segments
                );
                for note in &outcome.notes {
                    text.push_str("\n  ");
                    text.push_str(note);
                }
                say(&text);
                if outcome.complete {
                    ExitCode::SUCCESS
                } else {
                    ExitCode::from(1)
                }
            }
            Err(err) => fail(&format!("nota record: {err}"), 1),
        },
    }
}

/// Writes `message` to stderr, once the screen is closed. After a hangup
/// there's nowhere to write it; nothing more can be done.
fn say(message: &str) {
    let _ = writeln!(io::stderr(), "{message}");
}

fn fail(message: &str, code: u8) -> ExitCode {
    say(message);
    ExitCode::from(code)
}

fn parse(args: &[OsString]) -> Result<Command, String> {
    let mut words = args.iter();
    match words.next().and_then(|a| a.to_str()) {
        Some("engine") if words.next().and_then(|a| a.to_str()) == Some("asr") => {
            parse_engine(words.as_slice()).map(Command::EngineAsr)
        }
        Some("engine") if args.get(1).and_then(|a| a.to_str()) == Some("llama-server") => {
            match args.get(2..) {
                Some(server) if !server.is_empty() => Ok(Command::EngineLlama(server.to_vec())),
                _ => Err("nota engine llama-server needs the server's program".into()),
            }
        }
        #[cfg(feature = "fake-capture")]
        Some("engine") if args.get(1).and_then(|a| a.to_str()) == Some("fake") => {
            parse_pass(args.get(2..).unwrap_or_default()).map(Command::EngineFake)
        }
        Some("record") => parse_record(words.as_slice()).map(Command::Record),
        Some("pack") => pack::parse(words.as_slice()).map(Command::Pack),
        Some("bench") => bench::parse(words.as_slice()).map(Command::Bench),
        // No command, or options only: Home.
        None => parse_app(args).map(Command::App),
        Some(word) if word.starts_with("--") => parse_app(args).map(Command::App),
        _ => Err("unknown command".into()),
    }
}

/// `--flag value` pairs, in order.
fn pairs(args: &[OsString]) -> Result<Vec<(&str, &OsString)>, String> {
    let mut out = Vec::new();
    let mut args = args.iter();
    while let Some(flag) = args.next() {
        let name = flag
            .to_str()
            .ok_or_else(|| format!("unknown option {}", flag.display()))?;
        let value = args.next().ok_or_else(|| format!("{name} needs a value"))?;
        out.push((name, value));
    }
    Ok(out)
}

/// How `nota engine asr` runs: its models, how it cuts the audio, and how
/// it boosts hotwords (the hotword pass only).
#[derive(Debug)]
struct EngineSetup {
    /// The model files and threads.
    paths: ModelPaths,
    /// Where it cuts chunks.
    chunking: ChunkerConfig,
    /// The boost score and vocabulary file, for `--pass hotword`.
    boost: Option<BoostSetup>,
}

/// Which pass `--pass` names.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Pass {
    /// The live pass, the default.
    Live,
    /// The final pass after a recording stops.
    Final,
    /// The hotword pass: the final pass's chunks again, boosted.
    Hotword,
}

/// `engine asr` and its options: the models, and how to cut the audio
/// (`--pass live`, the default, `--pass final` or `--pass hotword`, which
/// alone takes `--boost` and `--vocab`, and needs both).
fn parse_engine(args: &[OsString]) -> Result<EngineSetup, String> {
    let (mut parakeet, mut vad, mut threads) = (None, None, 4_u16);
    let (mut which, mut score, mut vocab) = (Pass::Live, None, None);
    for (flag, value) in pairs(args)? {
        match flag {
            "--parakeet" => parakeet = Some(PathBuf::from(value)),
            "--vad" => vad = Some(PathBuf::from(value)),
            "--threads" => {
                threads = value
                    .to_str()
                    .and_then(|v| v.parse().ok())
                    .filter(|&n| n > 0)
                    .ok_or("--threads takes a positive number")?;
            }
            "--pass" => which = pass(value)?,
            "--boost" => score = Some(boost_score(value)?),
            "--vocab" => vocab = Some(PathBuf::from(value)),
            _ => return Err(format!("unknown option {flag}")),
        }
    }
    let paths = ModelPaths {
        parakeet_dir: parakeet.ok_or("--parakeet is required")?,
        vad_model: vad.ok_or("--vad is required")?,
        threads,
    };
    let (chunking, boost) = match (which, score, vocab) {
        (Pass::Hotword, Some(score), Some(vocab)) => (
            ChunkerConfig::hotword_pass(SampleRate::SPEECH),
            Some(BoostSetup { score, vocab }),
        ),
        (Pass::Hotword, _, _) => return Err("--pass hotword needs --boost and --vocab".into()),
        (_, Some(_), _) | (_, _, Some(_)) => {
            return Err("--boost and --vocab are for --pass hotword".into());
        }
        (Pass::Live, None, None) => (ChunkerConfig::live(SampleRate::SPEECH), None),
        (Pass::Final, None, None) => (ChunkerConfig::final_pass(SampleRate::SPEECH), None),
    };
    Ok(EngineSetup {
        paths,
        chunking,
        boost,
    })
}

/// `--pass`'s value: which pass the engine runs.
fn pass(value: &OsString) -> Result<Pass, String> {
    match value.to_str() {
        Some("live") => Ok(Pass::Live),
        Some("final") => Ok(Pass::Final),
        Some("hotword") => Ok(Pass::Hotword),
        _ => Err("--pass takes live, final or hotword".into()),
    }
}

/// `--boost`'s value: a hotword score above 0 and at most 10.
fn boost_score(value: &OsString) -> Result<f32, String> {
    value
        .to_str()
        .and_then(|v| v.parse::<f32>().ok())
        .filter(|s| *s > 0.0 && *s <= 10.0)
        .ok_or_else(|| "--boost takes a number above 0 and at most 10".into())
}

/// `engine fake`'s only option, `--pass`.
#[cfg(feature = "fake-capture")]
fn parse_pass(args: &[OsString]) -> Result<ChunkerConfig, String> {
    let mut chunking = ChunkerConfig::live(SampleRate::SPEECH);
    for (flag, value) in pairs(args)? {
        match flag {
            "--pass" => {
                chunking = match pass(value)? {
                    Pass::Live => ChunkerConfig::live(SampleRate::SPEECH),
                    Pass::Final => ChunkerConfig::final_pass(SampleRate::SPEECH),
                    Pass::Hotword => ChunkerConfig::hotword_pass(SampleRate::SPEECH),
                };
            }
            _ => return Err(format!("unknown option {flag}")),
        }
    }
    Ok(chunking)
}

/// Home's options: where the library is, and the engine's models. The
/// recording options that Setup will choose (`--title`, `--mic`,
/// `--system`) and the latency log are `nota record`'s alone.
fn parse_app(args: &[OsString]) -> Result<RecordArgs, String> {
    for (flag, _) in pairs(args)? {
        if matches!(flag, "--title" | "--mic" | "--system" | "--latency-log") {
            return Err(format!("{flag} is an option of nota record"));
        }
    }
    parse_record(args)
}

/// `record` and its options. Without `--data`, sessions go in the
/// platform's data directory (`~/.local/share/nota` on Linux).
fn parse_record(args: &[OsString]) -> Result<RecordArgs, String> {
    let mut setup = Setup {
        title: "Recording".to_owned(),
        mic: Some(Input::Default),
        system: Some(Input::Default),
    };
    // Only the test and measurement builds take the options that set these.
    #[cfg(feature = "fake-capture")]
    let (mut tone, mut fake_engine) = (false, false);
    #[cfg(not(feature = "fake-capture"))]
    let (tone, fake_engine) = (false, false);
    #[cfg(feature = "latency-log")]
    let mut latency_log = None;
    #[cfg(not(feature = "latency-log"))]
    let latency_log = None;
    let (mut data, mut parakeet, mut vad) = (None, None, None);
    for (flag, value) in pairs(args)? {
        let text = || {
            value
                .to_str()
                .map(str::to_owned)
                .ok_or_else(|| format!("{flag} takes text"))
        };
        match flag {
            "--title" => setup.title = text()?,
            "--data" => data = Some(PathBuf::from(value)),
            "--parakeet" => parakeet = Some(PathBuf::from(value)),
            "--vad" => vad = Some(PathBuf::from(value)),
            "--mic" => setup.mic = Some(Input::Device(text()?)),
            "--system" => setup.system = Some(Input::Device(text()?)),
            #[cfg(feature = "fake-capture")]
            "--tone" => tone = text()? == "yes",
            #[cfg(feature = "fake-capture")]
            "--fake-engine" => fake_engine = text()? == "yes",
            #[cfg(feature = "latency-log")]
            "--latency-log" => latency_log = Some(PathBuf::from(value)),
            _ => return Err(format!("unknown option {flag}")),
        }
    }
    let models = match (parakeet, vad) {
        (Some(p), Some(v)) => Some((p, v)),
        (None, None) => None,
        _ => return Err("--parakeet and --vad go together".into()),
    };
    Ok(RecordArgs {
        data: data_dir(data)?,
        start: recorder::Command::Start(setup),
        models,
        tone,
        latency_log,
        fake_engine,
        // `nota record` has no Setup: no packs, and the local decider.
        choice: None,
    })
}

/// The data directory `--data` gives, made absolute, or without it the
/// platform's (`~/.local/share/nota` on Linux).
fn data_dir(given: Option<PathBuf>) -> Result<PathBuf, String> {
    match given {
        // Absolute, so every directory in it has a parent to make it in.
        Some(dir) => {
            std::path::absolute(&dir).map_err(|e| format!("--data {}: {e}", dir.display()))
        }
        None => Ok(directories::ProjectDirs::from("", "", "nota")
            .ok_or("no home directory to keep sessions in; pass --data")?
            .data_dir()
            .to_path_buf()),
    }
}

#[cfg(test)]
mod tests;
