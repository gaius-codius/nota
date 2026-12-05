//! What Setup's engines screen lists: the transcriber, and each decider
//! clean-up can ask ([`Decider`]) with where it runs and its status, read
//! from the settings and `PATH` as Setup opens.
//!
//! Nothing here starts or asks an engine. The local decider's status is
//! what the settings leave it ([`settings::local_decider`]); Claude and
//! Codex are `☁ cloud` when clean-up could run them ([`cli_config`]:
//! their CLI on `PATH`, and a runtime folder), and say why not otherwise.
//! Running either to find out would spend the user's subscription.

#[cfg(unix)]
use std::path::Path;

#[cfg(unix)]
use nota_llm::cli::Cli;
#[cfg(unix)]
use nota_tui::{EngineOption, EngineStatus, Engines};

use crate::choice::Decider;
#[cfg(unix)]
use crate::cleanup::sources::cli_config;
#[cfg(unix)]
use crate::settings::{self, Environment, LocalDecider};

/// The local decider's name while the settings name no model.
#[cfg(unix)]
const LOCAL: &str = "local model";

/// Where the CLIs run, as the screen says it.
#[cfg(unix)]
const CLI_LOGIN: &str = "your CLI login";

/// The engines for Setup: `transcriber` (its name, or `None` with no
/// live text), each [`Decider`] as `env` leaves it, and `chosen` chosen,
/// `default` the default.
#[cfg(unix)]
pub(super) fn listed(
    transcriber: Option<&str>,
    env: &Environment,
    chosen: Decider,
    default: Decider,
) -> Engines {
    Engines {
        transcriber: transcriber_row(transcriber),
        deciders: Decider::ALL.map(|d| decider_row(d, env)).to_vec(),
        chosen: place(chosen),
        default: place(default),
    }
}

/// Where `decider` is listed.
#[cfg(any(unix, test))]
pub(super) fn place(decider: Decider) -> usize {
    Decider::ALL
        .iter()
        .position(|&d| d == decider)
        .unwrap_or_default()
}

/// The decider listed at `at`, the local one for a place past the list.
pub(super) fn at(at: usize) -> Decider {
    Decider::ALL.get(at).copied().unwrap_or_default()
}

/// The transcriber's row: parakeet on the CPU, or not set up without its
/// models.
#[cfg(unix)]
fn transcriber_row(name: Option<&str>) -> EngineOption {
    EngineOption {
        name: name.unwrap_or("parakeet").to_owned(),
        runs_on: "local · cpu".to_owned(),
        status: if name.is_some() {
            EngineStatus::Ready
        } else {
            EngineStatus::NotSetUp
        },
        sends_to: None,
    }
}

/// `decider`'s row, as `env` leaves it now.
#[cfg(unix)]
fn decider_row(decider: Decider, env: &Environment) -> EngineOption {
    match decider {
        Decider::Local => local_row(settings::local_decider(env)),
        Decider::Claude => cli_row(Cli::Claude, "Claude", env),
        Decider::Codex => cli_row(Cli::Codex, "Codex", env),
    }
}

/// The local decider's row: named by its model, on its device.
#[cfg(unix)]
fn local_row(local: LocalDecider) -> EngineOption {
    let (name, runs_on, status) = match local {
        LocalDecider::NotSetUp => (LOCAL.to_owned(), "local".to_owned(), EngineStatus::NotSetUp),
        LocalDecider::Unavailable(why) => (
            LOCAL.to_owned(),
            "local".to_owned(),
            EngineStatus::Problem(why.to_string()),
        ),
        LocalDecider::Ready(config) => {
            let device = match &config.device {
                nota_llm::server::Device::Cpu => "cpu".to_owned(),
                nota_llm::server::Device::Gpu(gpu) => gpu.as_str().to_lowercase(),
            };
            (
                model_label(&config.model),
                format!("local · {device}"),
                EngineStatus::Ready,
            )
        }
    };
    EngineOption {
        name,
        runs_on,
        status,
        sends_to: None,
    }
}

/// `cli`'s row: `☁ cloud` if clean-up could run it, and why not if it
/// couldn't. The transcript is sent to `company` when it's chosen.
#[cfg(unix)]
fn cli_row(cli: Cli, company: &str, env: &Environment) -> EngineOption {
    let status = match cli_config(cli, env) {
        Ok(_) => EngineStatus::Cloud,
        Err(why) => EngineStatus::Problem(why),
    };
    EngineOption {
        name: cli.program().to_owned(),
        runs_on: CLI_LOGIN.to_owned(),
        status,
        sends_to: Some(company.to_owned()),
    }
}

/// A model file's name as the screen shows it: its stem in lower case,
/// words split at `-`, `_` and `.` between them, and the quantisation's
/// part (`Q4_K_M`, `IQ3_XS`, `F16`) and what follows dropped:
/// `Qwen3.5-4B-Q4_K_M.gguf` is `qwen3.5 4b`.
#[cfg(unix)]
fn model_label(path: &Path) -> String {
    let stem = path
        .file_stem()
        .map_or_else(|| path.to_string_lossy(), |s| s.to_string_lossy())
        .to_lowercase();
    let words: Vec<&str> = stem
        .split(['-', '_'])
        .filter(|w| !w.is_empty())
        .take_while(|w| !is_quantisation(w))
        .collect();
    if words.is_empty() {
        stem
    } else {
        words.join(" ")
    }
}

/// Whether `word`, in lower case, starts a model file's quantisation:
/// `q4`, `iq3`, `f16`, `bf16`, `f32`.
#[cfg(unix)]
fn is_quantisation(word: &str) -> bool {
    let digits_after = |prefix: &str| {
        word.strip_prefix(prefix)
            .is_some_and(|rest| rest.starts_with(|c: char| c.is_ascii_digit()))
    };
    digits_after("q") || digits_after("iq") || ["f16", "bf16", "f32"].contains(&word)
}

#[cfg(all(test, unix))]
mod tests;
