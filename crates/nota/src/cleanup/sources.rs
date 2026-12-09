//! Where the app's clean-up finds its decider and packs: what each session
//! chose in Setup ([`crate::choice`], kept in its directory), the decider
//! that names (the local one the settings describe, [`crate::settings`],
//! the user's own `claude -p` or `codex exec`, or the OpenAI-compatible
//! endpoint the settings name), and the packs installed in the data
//! directory's `packs/` folder.
//!
//! The endpoint is asked only while the settings name the address the
//! session kept when it started: one the user points elsewhere later, to a
//! server on another machine say, never gets a transcript recorded while
//! it pointed here.
//!
//! The settings file is read again at each run (and each look at the
//! queue), so a decider set up while nota is open is used from the next run
//! on. Where it is, and the `PATH` a decider is found on, are taken once,
//! when the app starts. A session that kept no choice uses the local
//! decider. Deciders are set up on unix only; elsewhere none is, and
//! clean-up jobs wait for one.

use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;

#[cfg(unix)]
use nota_core::decide::Place;
use nota_core::{Clock, SessionId};
#[cfg(unix)]
use nota_llm::cli::{Cli, CliConfig, CliDecider};
#[cfg(unix)]
use nota_llm::endpoint::{Endpoint, EndpointDecider};
#[cfg(unix)]
use nota_llm::local::LocalDecider;
#[cfg(unix)]
use nota_llm::server::Launcher;
use nota_recorder::fs::StdFs;
#[cfg(unix)]
use nota_store::DecidedBy;
use nota_store::Pack;

use super::{Precheck, Setup, Sources};
#[cfg(unix)]
use crate::choice::Decider;
use crate::choice::{self, SessionChoice};
use crate::library::session_dir;
#[cfg(unix)]
use crate::settings::{self, Environment};

/// The folder in the data directory that holds the installed packs.
pub(crate) const PACKS: &str = "packs";

/// The most pack files read from the folder: far more than anyone
/// installs, and a bound on what a run reads.
const MAX_PACKS: usize = 256;

/// The app's decider and packs.
pub(crate) struct Installed {
    /// The data directory, which holds each session's choice.
    data: PathBuf,
    /// The installed packs' folder.
    packs: PathBuf,
    /// The clock the decider times its server by (on unix, the only
    /// place a decider is set up).
    #[cfg(unix)]
    clock: Arc<dyn Clock>,
    /// Where the settings are, and what else finding a decider reads: the
    /// user's own, but a test's in the tests.
    #[cfg(unix)]
    env: Environment,
}

impl Installed {
    /// The decider from the user's settings, timed by `clock`, and the
    /// packs installed under the data directory `data`.
    pub(crate) fn new(data: &Path, clock: Arc<dyn Clock>) -> Self {
        // Elsewhere no decider is set up, so nothing is timed.
        #[cfg(not(unix))]
        drop(clock);
        Self {
            data: data.to_path_buf(),
            packs: data.join(PACKS),
            #[cfg(unix)]
            clock,
            #[cfg(unix)]
            env: Environment::current(),
        }
    }

    /// The same, with the settings and the rest read from `env`.
    #[cfg(all(test, unix))]
    pub(crate) fn in_env(data: &Path, clock: Arc<dyn Clock>, env: Environment) -> Self {
        Self {
            data: data.to_path_buf(),
            packs: data.join(PACKS),
            clock,
            env,
        }
    }
}

impl Sources for Installed {
    fn decider(&self, chosen: &SessionChoice) -> Setup {
        #[cfg(unix)]
        let decider = match chosen.decider {
            Decider::Local => local_decider(&self.env, &self.clock),
            Decider::Claude => cli_decider(Cli::Claude, &self.env, &self.clock),
            Decider::Codex => cli_decider(Cli::Codex, &self.env, &self.clock),
            Decider::Endpoint => {
                endpoint_decider(&self.env, &self.clock, chosen.endpoint.as_deref())
            }
        };
        // Deciders are set up on unix only.
        #[cfg(not(unix))]
        let decider = {
            let _ = chosen;
            Setup::NotSetUp
        };
        decider
    }

    fn chosen(&self, session: SessionId) -> Result<Option<SessionChoice>, String> {
        choice::read(&StdFs, &session_dir(&self.data, session))
    }

    fn packs(&self) -> Result<Vec<Pack>, String> {
        installed(&self.packs)
            .map_err(|e| format!("the packs in {} can't be read: {e}", self.packs.display()))
    }

    fn precheck(&self) -> Precheck {
        #[cfg(unix)]
        let precheck = settings::precheck(&self.env);
        // The settings are read on unix only; elsewhere it's the default.
        #[cfg(not(unix))]
        let precheck = Precheck::On;
        precheck
    }
}

/// The local decider the settings in `env` describe, timed by `clock`:
/// clean-up's, and the bench's `local` engine.
#[cfg(unix)]
pub(crate) fn local_decider(env: &Environment, clock: &Arc<dyn Clock>) -> Setup {
    match settings::local_decider(env) {
        settings::LocalDecider::NotSetUp => Setup::NotSetUp,
        settings::LocalDecider::Unavailable(why) => {
            Setup::Unavailable(format!("the decider can't be used: {why}"))
        }
        settings::LocalDecider::Ready(config) => {
            let by = DecidedBy {
                name: "llama-server".to_owned(),
                model: model_name(&config.model),
                place: Place::Local,
            };
            let prompt = Box::new(nota_llm::prompt::English::new(None));
            let decider = LocalDecider::new(*config, prompt, Arc::clone(clock));
            Setup::Ready(Box::new(decider), by)
        }
    }
}

/// The endpoint the settings in `env` name, timed by `clock`, as long as
/// it's the one at `kept`, the address the session kept when it started.
/// It isn't set up while the settings name none; it can't be used while
/// they name one that can't be, or one at another address.
#[cfg(unix)]
pub(crate) fn endpoint_decider(
    env: &Environment,
    clock: &Arc<dyn Clock>,
    kept: Option<&str>,
) -> Setup {
    let config = match settings::endpoint(env) {
        settings::EndpointSetting::None => return Setup::NotSetUp,
        settings::EndpointSetting::Unreadable(why) | settings::EndpointSetting::Unusable(why) => {
            return Setup::Unavailable(format!("the endpoint can't be used: {why}"));
        }
        settings::EndpointSetting::Ready(config) => config,
    };
    // The kept address is the one a screen showed, as `Endpoint` writes
    // it, so it's compared with the settings' written the same way: a
    // slash at the end, or the port written or left as 80, isn't a
    // change. It isn't parsed again: `:80` written in can take a URL at
    // the parser's length limit past it.
    if kept != Some(config.endpoint.to_string().as_str()) {
        return Setup::Unavailable(moved(kept, &config.endpoint));
    }
    let by = DecidedBy {
        name: config.endpoint.to_string(),
        model: config.model.clone().unwrap_or_else(|| "default".to_owned()),
        place: config.endpoint.place(),
    };
    let prompt = Box::new(nota_llm::prompt::English::new(None));
    Setup::Ready(
        Box::new(EndpointDecider::new(config, prompt, Arc::clone(clock))),
        by,
    )
}

/// Why a session that chose the endpoint at `kept` isn't sent to the one
/// the settings name now, at `now`.
#[cfg(unix)]
fn moved(kept: Option<&str>, now: &Endpoint) -> String {
    match kept {
        Some(kept) => format!(
            "this recording chose the endpoint at {kept}, and the settings now name {now}: \
             its transcript isn't sent to another server"
        ),
        None => format!(
            "this recording chose the endpoint when the settings named none: \
             its transcript isn't sent to {now}"
        ),
    }
}

/// The folder in nota's runtime folder that the CLIs run in, empty but
/// for a question's schema.
#[cfg(unix)]
const CLI_FOLDER: &str = "cli";

/// The user's own `cli`, with its own default model, started through
/// nota's shim so it ends with nota, as clean-up and the bench ask it.
/// Building it starts nothing; a CLI that isn't on `PATH`, or no folder to
/// run it in, makes the decider unavailable, with the reason.
#[cfg(unix)]
pub(crate) fn cli_decider(cli: Cli, env: &Environment, clock: &Arc<dyn Clock>) -> Setup {
    let config = match cli_config(cli, env) {
        Ok(config) => config,
        Err(why) => return Setup::Unavailable(why),
    };
    let prompt = Box::new(nota_llm::prompt::English::new(None));
    let by = DecidedBy {
        name: cli_name(cli).to_owned(),
        model: "default".to_owned(),
        place: Place::Cloud,
    };
    Setup::Ready(
        Box::new(CliDecider::new(config, prompt, Arc::clone(clock))),
        by,
    )
}

/// How `cli` is run: the program Setup's engines screen found on `PATH`,
/// by its full path, so a relative `PATH` folder can't name another one
/// once it runs in nota's runtime folder; or why it can't be.
#[cfg(unix)]
pub(crate) fn cli_config(cli: Cli, env: &Environment) -> Result<CliConfig, String> {
    let runtime = env
        .runtime_dir
        .as_ref()
        .ok_or_else(|| format!("no folder to run {} in: set XDG_RUNTIME_DIR", cli.program()))?;
    let exe = env
        .exe
        .as_ref()
        .map_err(|e| format!("nota's own program can't be found: {e}"))?;
    let program = settings::program_on_path(Path::new(cli.program()), env)
        .map_err(|why| format!("{} can't be used: {why}", cli.program()))?;
    let mut config = CliConfig::new(cli, runtime.join(CLI_FOLDER));
    config.program = program;
    // The shim execs whatever program it's given, tied to this nota, as
    // it does llama-server.
    config.launcher = Some(Launcher {
        program: exe.clone(),
        args: vec!["engine".into(), "llama-server".into()],
    });
    Ok(config)
}

/// How a proposal records `cli` as its decider.
#[cfg(unix)]
const fn cli_name(cli: Cli) -> &'static str {
    match cli {
        Cli::Claude => "claude -p",
        Cli::Codex => "codex exec",
    }
}

/// A model's name, for the record: its file's name without the folder.
#[cfg(unix)]
fn model_name(path: &Path) -> String {
    path.file_name()
        .unwrap_or(path.as_os_str())
        .to_string_lossy()
        .into_owned()
}

/// The packs in `dir` (`*.pack` files, at most [`MAX_PACKS`]), in file
/// name order; none if the folder isn't there. A file that isn't a valid
/// pack is passed over: a session that chose it finds it missing, and
/// says so.
fn installed(dir: &Path) -> io::Result<Vec<Pack>> {
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e),
    };
    let mut paths: Vec<PathBuf> = entries
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "pack"))
        .collect();
    paths.sort();
    paths.truncate(MAX_PACKS);
    Ok(paths.iter().filter_map(|p| Pack::open(p).ok()).collect())
}

#[cfg(test)]
#[cfg(unix)]
mod tests;
