use std::fs::Permissions;
use std::os::unix::fs::PermissionsExt;

use nota_core::{FakeClock, SessionTime};

use super::*;
use crate::pack::{GlossaryAbout, glossary};

/// A fresh directory under the system temp dir, removed when dropped.
struct TestDir(PathBuf);

impl TestDir {
    #[expect(
        clippy::disallowed_methods,
        reason = "test scaffolding outside the recorder's write path"
    )]
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("nota-sources-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }

    /// Writes `text` to `name` in the folder, returning its path.
    #[expect(
        clippy::disallowed_methods,
        reason = "test scaffolding outside the recorder's write path"
    )]
    fn file(&self, name: &str, text: &str) -> PathBuf {
        let path = self.0.join(name);
        std::fs::write(&path, text).unwrap();
        path
    }

    /// An environment reading `settings.toml` in the folder.
    fn env(&self) -> Environment {
        Environment {
            settings: Some(self.0.join("settings.toml")),
            home: Some(self.0.clone()),
            runtime_dir: Some(self.0.join("run")),
            path: None,
            exe: Ok(PathBuf::from("/usr/bin/nota")),
        }
    }
}

impl TestDir {
    /// [`Self::env`] with `claude` and `codex` programs in the folder's
    /// `bin`, on a `PATH` that starts with the relative folder `.`.
    #[expect(
        clippy::disallowed_methods,
        reason = "test scaffolding outside the recorder's write path"
    )]
    fn cli_env(&self) -> Environment {
        let bin = self.0.join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        for name in ["claude", "codex"] {
            let program = bin.join(name);
            std::fs::write(&program, "#!/bin/sh\n").unwrap();
            std::fs::set_permissions(&program, Permissions::from_mode(0o755)).unwrap();
        }
        let mut path = std::ffi::OsString::from(".:");
        path.push(&bin);
        Environment {
            path: Some(path),
            ..self.env()
        }
    }
}

impl Drop for TestDir {
    #[expect(
        clippy::disallowed_methods,
        reason = "test scaffolding outside the recorder's write path"
    )]
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// A clock for deciders that are never asked.
fn clock() -> Arc<dyn Clock> {
    Arc::new(FakeClock::new(SessionTime::ZERO))
}

/// A session's choice of `decider`, kept with the endpoint's address
/// `endpoint`, and no packs.
fn chose(decider: Decider, endpoint: Option<&str>) -> SessionChoice {
    SessionChoice {
        packs: Vec::new(),
        decider,
        endpoint: endpoint.map(str::to_owned),
    }
}

/// What a setup is, without its decider.
fn shown(setup: Setup) -> Result<DecidedBy, Option<String>> {
    match setup {
        Setup::NotSetUp => Err(None),
        Setup::Unavailable(why) => Err(Some(why)),
        Setup::Ready(_, by) => Ok(by),
    }
}

/// A model is recorded by its file's name, without the folder.
#[test]
fn a_model_is_named_by_its_file() {
    assert_eq!(
        model_name(Path::new("/models/qwen-4b.gguf")),
        "qwen-4b.gguf"
    );
    assert_eq!(model_name(Path::new("/")), "/");
}

/// No settings file: no decider is set up. One that doesn't parse: the
/// decider can't be used, and says why. A program and a model: a local
/// decider, recorded by the model's file name.
#[test]
#[expect(
    clippy::disallowed_methods,
    reason = "test scaffolding outside the recorder's write path"
)]
fn the_settings_give_the_decider() {
    let dir = TestDir::new("decider");
    assert_eq!(shown(local_decider(&dir.env(), &clock())), Err(None));
    dir.file("settings.toml", "[local_decider\n");
    assert!(matches!(
        shown(local_decider(&dir.env(), &clock())),
        Err(Some(why)) if why.starts_with("the decider can't be used: ")
    ));
    let program = dir.file("llama-server", "#!/bin/sh\n");
    std::fs::set_permissions(&program, Permissions::from_mode(0o755)).unwrap();
    let model = dir.file("qwen.gguf", "");
    dir.file(
        "settings.toml",
        &format!(
            "[local_decider]\nprogram = '{}'\nmodel = '{}'\n",
            program.display(),
            model.display()
        ),
    );
    assert_eq!(
        shown(local_decider(&dir.env(), &clock())),
        Ok(DecidedBy {
            name: "llama-server".to_owned(),
            model: "qwen.gguf".to_owned(),
            place: Place::Local,
        })
    );
}

/// A glossary pack named `name`.
fn pack(name: &str) -> Pack {
    glossary(
        "amlodipine",
        &GlossaryAbout {
            name: name.to_owned(),
            version: "1".to_owned(),
            language: "en".to_owned(),
            author: "a tester".to_owned(),
        },
    )
    .unwrap()
}

/// The installed packs are the folder's valid `.pack` files, in file
/// name order: other files, and a `.pack` that isn't one, are passed
/// over. No folder means none installed; a folder that can't be listed is
/// an error.
#[test]
fn the_installed_packs_are_the_folders_valid_pack_files() {
    let dir = TestDir::new("packs");
    let packs = dir.0.join(PACKS);
    assert_eq!(installed(&packs).unwrap(), []);
    dir.file(PACKS, "not a folder");
    assert!(installed(&packs).is_err());
    let packs = dir.0.join("installed");
    #[expect(
        clippy::disallowed_methods,
        reason = "test scaffolding outside the recorder's write path"
    )]
    std::fs::create_dir(&packs).unwrap();
    pack("second").write(&packs.join("b.pack")).unwrap();
    pack("first").write(&packs.join("a.pack")).unwrap();
    pack("other").write(&packs.join("c.txt")).unwrap();
    dir.file("installed/broken.pack", "not a pack");
    let names: Vec<String> = installed(&packs)
        .unwrap()
        .iter()
        .map(|p| p.pack_ref().name().to_owned())
        .collect();
    assert_eq!(names, ["first", "second"]);
}

/// The app's sources give the packs in the data directory's `packs/`
/// folder, and say which folder couldn't be read.
#[test]
fn the_app_reads_packs_from_the_data_directory() {
    let dir = TestDir::new("app-packs");
    let app = Installed::new(&dir.0, clock());
    assert_eq!(app.packs(), Ok(Vec::new()));
    #[expect(
        clippy::disallowed_methods,
        reason = "test scaffolding outside the recorder's write path"
    )]
    std::fs::create_dir(dir.0.join(PACKS)).unwrap();
    pack("pharmacy")
        .write(&dir.0.join(PACKS).join("pharmacy.pack"))
        .unwrap();
    assert_eq!(app.packs(), Ok(vec![pack("pharmacy")]));
    let blocked = TestDir::new("app-packs-blocked");
    blocked.file(PACKS, "not a folder");
    let app = Installed::new(&blocked.0, clock());
    assert!(matches!(
        app.packs(),
        Err(why) if why.starts_with(&format!("the packs in {} can't be read: ", blocked.0.join(PACKS).display()))
    ));
}

/// The app's sources take the pre-check from the settings: on without the
/// key, and off when they turn it off.
#[test]
fn the_app_takes_the_pre_check_from_the_settings() {
    let dir = TestDir::new("app-precheck");
    dir.file("settings.toml", "[clean_up]\n");
    let app = Installed::in_env(&dir.0, clock(), dir.env());
    assert_eq!(app.precheck(), Precheck::On);

    let off = TestDir::new("app-precheck-off");
    off.file("settings.toml", "[clean_up]\nsimilarity_precheck = false\n");
    let app = Installed::in_env(&off.0, clock(), off.env());
    assert_eq!(app.precheck(), Precheck::Off);
}

/// A session's kept choice is read from its own directory in the data
/// directory: none before one is kept, and what was kept after.
#[test]
#[expect(
    clippy::disallowed_methods,
    reason = "test scaffolding outside the recorder's write path"
)]
fn a_session_s_choice_is_read_from_its_directory() {
    let dir = TestDir::new("chosen");
    let installed = Installed::in_env(&dir.0, clock(), dir.env());
    let session = SessionId::new(3);
    assert_eq!(installed.chosen(session), Ok(None));
    let at = session_dir(&dir.0, session);
    std::fs::create_dir_all(&at).unwrap();
    let kept = SessionChoice {
        packs: vec![choice::ChosenPack::of(&pack("pharmacy"))],
        decider: Decider::Codex,
        endpoint: None,
    };
    choice::write(&StdFs, &at, &kept).unwrap();
    assert_eq!(installed.chosen(session), Ok(Some(kept)));
    // Another session's directory holds no choice.
    assert_eq!(installed.chosen(SessionId::new(4)), Ok(None));
}

/// Claude and Codex are recorded by their command and as cloud, whatever
/// the local settings say; each needs a runtime folder to run in, and its
/// program on `PATH`.
#[test]
fn a_cli_decider_is_recorded_as_cloud() {
    let dir = TestDir::new("cli");
    let installed = Installed::in_env(&dir.0, clock(), dir.cli_env());
    let cloud = |name: &str| DecidedBy {
        name: name.to_owned(),
        model: "default".to_owned(),
        place: Place::Cloud,
    };
    assert_eq!(
        shown(installed.decider(&chose(Decider::Claude, None))),
        Ok(cloud("claude -p"))
    );
    assert_eq!(
        shown(installed.decider(&chose(Decider::Codex, None))),
        Ok(cloud("codex exec"))
    );
    // The local one is still the settings' own: none here.
    assert_eq!(
        shown(installed.decider(&chose(Decider::Local, None))),
        Err(None)
    );
    let mut env = dir.cli_env();
    env.runtime_dir = None;
    assert_eq!(
        shown(cli_decider(Cli::Claude, &env, &clock())),
        Err(Some(
            "no folder to run claude in: set XDG_RUNTIME_DIR".to_owned()
        ))
    );
    assert_eq!(
        shown(cli_decider(Cli::Codex, &dir.env(), &clock())),
        Err(Some(
            "codex can't be used: codex isn't in any PATH folder".to_owned()
        ))
    );
}

/// The CLI run is the one found in an absolute `PATH` folder, by its full
/// path: a relative folder, which would be nota's runtime folder once it
/// runs there, is passed over, as Setup's engines screen passes it over.
#[test]
fn the_cli_run_is_the_one_setup_found_on_path() {
    let dir = TestDir::new("cli-path");
    let config = cli_config(Cli::Claude, &dir.cli_env()).unwrap();
    assert_eq!(config.program, dir.0.join("bin/claude"));
    assert_eq!(
        settings::program_on_path(Path::new("claude"), &dir.cli_env()).ok(),
        Some(config.program)
    );
}

/// The endpoint is recorded by its address and model, on this machine or
/// in the cloud as its host says, and isn't set up while the settings
/// name none.
#[test]
fn an_endpoint_is_recorded_by_its_address_and_model() {
    let dir = TestDir::new("endpoint");
    let installed = Installed::in_env(&dir.0, clock(), dir.env());
    let local = "http://localhost:8002/v1";
    assert_eq!(
        shown(installed.decider(&chose(Decider::Endpoint, Some(local)))),
        Err(None)
    );
    dir.file(
        "settings.toml",
        "[endpoint]\nurl = 'http://localhost:8002/v1/'\nmodel = 'gpt-oss-20b'\n",
    );
    // A slash at the end is the same address.
    assert_eq!(
        shown(installed.decider(&chose(Decider::Endpoint, Some(local)))),
        Ok(DecidedBy {
            name: local.to_owned(),
            model: "gpt-oss-20b".to_owned(),
            place: Place::Local,
        })
    );
    dir.file("settings.toml", "[endpoint]\nurl = 'http://gpu-box:8080'\n");
    assert_eq!(
        shown(installed.decider(&chose(Decider::Endpoint, Some("http://gpu-box:8080")))),
        Ok(DecidedBy {
            name: "http://gpu-box:8080".to_owned(),
            model: "default".to_owned(),
            place: Place::Cloud,
        })
    );
}

/// A session that chose the endpoint at one address isn't sent to another
/// the settings name later, nor to one when they named none as it
/// started: the decider can't be used, and says why.
#[test]
fn an_endpoint_at_another_address_is_not_asked() {
    let dir = TestDir::new("endpoint-moved");
    dir.file(
        "settings.toml",
        "[endpoint]\nurl = 'http://gpu-box:8080/v1'\n",
    );
    let installed = Installed::in_env(&dir.0, clock(), dir.env());
    let kept = "http://localhost:8002/v1";
    assert_eq!(
        shown(installed.decider(&chose(Decider::Endpoint, Some(kept)))),
        Err(Some(
            "this recording chose the endpoint at http://localhost:8002/v1, and the settings \
             now name http://gpu-box:8080/v1: its transcript isn't sent to another server"
                .to_owned()
        ))
    );
    assert_eq!(
        shown(installed.decider(&chose(Decider::Endpoint, None))),
        Err(Some(
            "this recording chose the endpoint when the settings named none: its transcript \
             isn't sent to http://gpu-box:8080/v1"
                .to_owned()
        ))
    );
}

/// An endpoint table that can't be used makes the decider unavailable,
/// with the settings' reason.
#[test]
fn an_unusable_endpoint_is_unavailable() {
    let dir = TestDir::new("endpoint-unusable");
    dir.file("settings.toml", "[endpoint]\nmodel = 'm'\n");
    let installed = Installed::in_env(&dir.0, clock(), dir.env());
    assert_eq!(
        shown(installed.decider(&chose(Decider::Endpoint, Some("http://a")))),
        Err(Some(format!(
            "the endpoint can't be used: the settings {} aren't usable: endpoint.url is missing",
            dir.0.join("settings.toml").display()
        )))
    );
}

/// An address as long as the settings take still matches as kept, though
/// writing in its port takes it past the parser's limit.
#[test]
fn a_long_kept_address_still_matches() {
    let dir = TestDir::new("endpoint-long");
    let url = format!(
        "http://h/{}",
        "a".repeat(nota_llm::endpoint::MAX_URL_LEN - "http://h/".len())
    );
    dir.file("settings.toml", &format!("[endpoint]\nurl = '{url}'\n"));
    let installed = Installed::in_env(&dir.0, clock(), dir.env());
    let kept = url.replacen("http://h/", "http://h:80/", 1);
    assert!(kept.len() > nota_llm::endpoint::MAX_URL_LEN);
    assert!(matches!(
        installed.decider(&chose(Decider::Endpoint, Some(&kept))),
        Setup::Ready(..)
    ));
}
