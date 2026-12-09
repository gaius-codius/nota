//! What Setup's engines screen lists: the transcriber, and each decider
//! clean-up can ask ([`Decider`]) with where it runs and its status, read
//! from the settings and `PATH` as Setup opens.
//!
//! Nothing here starts or asks an engine. The local decider's status is
//! what the settings leave it ([`settings::local_decider`]); Claude and
//! Codex are `☁ cloud` when clean-up could run them ([`cli_config`]:
//! their CLI on `PATH`, and a runtime folder), and say why not otherwise.
//! Running either to find out would spend the user's subscription.
//!
//! The endpoint is listed only when the settings name one
//! ([`settings::endpoint`]), last, so the others keep their places. One on
//! another machine is `☁ cloud`, and isn't contacted. One on this machine
//! is tried with a connection that sends nothing, closed at once, so the
//! screen can say `○ offline` when nothing listens there; on this machine
//! that takes no time, where a host elsewhere could hold Setup up.

#[cfg(unix)]
use std::path::Path;

#[cfg(unix)]
use std::time::Duration;

use nota_core::decide::Place;
#[cfg(unix)]
use nota_llm::cli::Cli;
#[cfg(unix)]
use nota_llm::endpoint::Endpoint;
#[cfg(unix)]
use nota_tui::{EngineOption, EngineStatus, Engines};

use crate::choice::{Decider, SessionChoice};
#[cfg(unix)]
use crate::cleanup::sources::cli_config;
#[cfg(unix)]
use crate::settings::{self, EndpointSetting, Environment, LocalDecider};

/// The local decider's name while the settings name no model.
#[cfg(unix)]
const LOCAL: &str = "local model";

/// Where the CLIs run, as the screen says it.
#[cfg(unix)]
const CLI_LOGIN: &str = "your CLI login";

/// The endpoint's name when the settings name no model, or one that can't
/// be used.
#[cfg(unix)]
const ENDPOINT: &str = "endpoint";

/// How long an endpoint on this machine has to take a connection before
/// it's shown offline: a server listening takes one at once.
#[cfg(unix)]
const PROBE: Duration = Duration::from_millis(250);

/// The endpoint as a screen showed it: the address a recording that
/// chooses it keeps, and where it runs, for the ☁ mark.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Shown {
    /// Its address, as the settings named it when it was shown.
    pub(crate) address: String,
    /// Whether it's on this machine.
    pub(crate) place: Place,
}

/// `choice` as a recording keeps it, after a screen showed the endpoint
/// as `shown`: with the endpoint's address, if it chose the endpoint. One
/// that chose an endpoint the screen didn't show as usable (the settings
/// name none now, or one that can't be used) keeps the local decider
/// instead, with a note saying so, so it never keeps an endpoint with no
/// address that clean-up could match.
pub(crate) fn keep_shown(
    mut choice: SessionChoice,
    shown: Option<&Shown>,
) -> (SessionChoice, Option<String>) {
    if choice.decider != Decider::Endpoint {
        return (choice, None);
    }
    let Some(shown) = shown else {
        choice.decider = Decider::Local;
        let note = "the endpoint can't be used, so the local decider fixes this \
                    recording's terms";
        return (choice, Some(note.to_owned()));
    };
    choice.endpoint = Some(shown.address.clone());
    (choice, None)
}

/// The decider a choice of `decider` keeps once the endpoint is shown as
/// `shown`: the local one in place of an endpoint that isn't usable, as
/// [`keep_shown`] does.
pub(crate) fn kept_decider(decider: Decider, shown: Option<&Shown>) -> Decider {
    if decider == Decider::Endpoint && shown.is_none() {
        Decider::Local
    } else {
        decider
    }
}

/// The engines alone, as `listed_showing` gives them.
#[cfg(all(unix, test))]
pub(super) fn listed(
    transcriber: Option<&str>,
    env: &Environment,
    chosen: Decider,
    default: Decider,
) -> Engines {
    listed_showing(transcriber, env, chosen, default).0
}

/// The engines for Setup: `transcriber` (its name, or `None` with no
/// live text), each [`Decider`] as `env` leaves it, and `chosen` chosen,
/// `default` the default; and the endpoint as they show it, from the same
/// read of the settings, which a recording that chooses it keeps. A
/// decider that isn't listed (the endpoint, when the settings no longer
/// name one) gives way to the local one, so the screen shows the decider a
/// recording would keep.
#[cfg(unix)]
pub(super) fn listed_showing(
    transcriber: Option<&str>,
    env: &Environment,
    chosen: Decider,
    default: Decider,
) -> (Engines, Option<Shown>) {
    let endpoint = settings::endpoint(env);
    let deciders: Vec<EngineOption> = Decider::ALL
        .into_iter()
        .filter_map(|d| decider_row(d, env, &endpoint))
        .collect();
    let listed = |decider| Some(place(decider)).filter(|&at| at < deciders.len());
    let engines = Engines {
        transcriber: transcriber_row(transcriber),
        chosen: listed(chosen).unwrap_or_default(),
        default: listed(default).unwrap_or_default(),
        deciders,
    };
    (engines, shown(&endpoint))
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

/// `decider`'s row, as `env` leaves it now, the endpoint as `endpoint`
/// says; none for an endpoint the settings don't name.
#[cfg(unix)]
fn decider_row(
    decider: Decider,
    env: &Environment,
    endpoint: &EndpointSetting,
) -> Option<EngineOption> {
    match decider {
        Decider::Local => Some(local_row(settings::local_decider(env))),
        Decider::Claude => Some(cli_row(Cli::Claude, "Claude", env)),
        Decider::Codex => Some(cli_row(Cli::Codex, "Codex", env)),
        Decider::Endpoint => endpoint_row(endpoint),
    }
}

/// The endpoint's row, named by its model, with its host and port: none
/// if the settings name none, or can't be read to tell.
#[cfg(unix)]
fn endpoint_row(setting: &EndpointSetting) -> Option<EngineOption> {
    let config = match setting {
        EndpointSetting::None | EndpointSetting::Unreadable(_) => return None,
        EndpointSetting::Unusable(why) => {
            return Some(EngineOption {
                name: ENDPOINT.to_owned(),
                runs_on: "settings".to_owned(),
                status: EngineStatus::Problem(why.to_string()),
                sends_to: None,
            });
        }
        EndpointSetting::Ready(config) => config,
    };
    let (status, sends_to) = reach(&config.endpoint);
    Some(EngineOption {
        name: config.model.clone().unwrap_or_else(|| ENDPOINT.to_owned()),
        runs_on: config.endpoint.authority(),
        status,
        sends_to,
    })
}

/// Whether `endpoint` can be asked, and who the transcript goes to: on
/// this machine, ready while something listens there; elsewhere, `☁
/// cloud`, sent to its host, which isn't contacted.
#[cfg(unix)]
fn reach(endpoint: &Endpoint) -> (EngineStatus, Option<String>) {
    match endpoint.place() {
        Place::Local if endpoint.takes_connections(PROBE) => (EngineStatus::Ready, None),
        Place::Local => (EngineStatus::Offline, None),
        Place::Cloud => (EngineStatus::Cloud, Some(endpoint.host().to_owned())),
    }
}

/// The endpoint the settings in `env` name, as a screen shows it now, if
/// they name one that can be used.
#[cfg(unix)]
pub(super) fn endpoint_shown(env: &Environment) -> Option<Shown> {
    shown(&settings::endpoint(env))
}

/// The endpoint `setting` describes, as a screen shows it, if it can be
/// used.
#[cfg(unix)]
fn shown(setting: &EndpointSetting) -> Option<Shown> {
    match setting {
        EndpointSetting::Ready(config) => Some(Shown {
            address: config.endpoint.to_string(),
            place: config.endpoint.place(),
        }),
        _ => None,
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
