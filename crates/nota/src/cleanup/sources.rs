//! Where the app's clean-up finds its decider and packs: the local decider
//! the settings describe ([`crate::settings`]), and the packs installed in
//! the data directory's `packs/` folder.
//!
//! The settings file is read again at each run (and each look at the
//! queue), so a decider set up while nota is open is used from the next run
//! on. Where it is, and the `PATH` a decider is found on, are taken once,
//! when the app starts.
//! Until Setup picks a session's decider (#163), every session uses the
//! local one. The settings are read on unix only; elsewhere no decider is
//! set up, and clean-up jobs wait for one.

use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use nota_core::Clock;
#[cfg(unix)]
use nota_core::decide::Place;
#[cfg(unix)]
use nota_llm::local::LocalDecider;
#[cfg(unix)]
use nota_store::DecidedBy;
use nota_store::Pack;

use super::{Precheck, Setup, Sources};
#[cfg(unix)]
use crate::settings::{self, Environment};

/// The folder in the data directory that holds the installed packs.
pub(crate) const PACKS: &str = "packs";

/// The most pack files read from the folder: far more than anyone
/// installs, and a bound on what a run reads.
const MAX_PACKS: usize = 256;

/// The app's decider and packs.
pub(crate) struct Installed {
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
            packs: data.join(PACKS),
            clock,
            env,
        }
    }
}

impl Sources for Installed {
    fn decider(&self) -> Setup {
        #[cfg(unix)]
        let decider = local_decider(&self.env, &self.clock);
        // The settings that describe a decider are read on unix only.
        #[cfg(not(unix))]
        let decider = Setup::NotSetUp;
        decider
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
