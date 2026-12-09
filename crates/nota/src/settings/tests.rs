use std::fs::Permissions;

use super::*;

/// A fresh folder under the system temp dir, removed when dropped.
struct TestDir(PathBuf);

impl TestDir {
    /// A new empty folder named for `name`.
    #[expect(clippy::disallowed_methods, reason = "test scaffolding")]
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("nota-settings-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }

    /// Writes `text` to `name` in the folder, returning its path.
    #[expect(clippy::disallowed_methods, reason = "test scaffolding")]
    fn file(&self, name: &str, text: &str) -> PathBuf {
        let path = self.0.join(name);
        std::fs::write(&path, text).unwrap();
        path
    }

    /// A file named `name` that may be run, as llama-server would be.
    #[expect(clippy::disallowed_methods, reason = "test scaffolding")]
    fn program(&self, name: &str) -> PathBuf {
        let path = self.file(name, "#!/bin/sh\n");
        std::fs::set_permissions(&path, Permissions::from_mode(0o755)).unwrap();
        path
    }

    /// A new empty folder named `name` in the folder, returning its path.
    #[expect(clippy::disallowed_methods, reason = "test scaffolding")]
    fn folder(&self, name: &str) -> PathBuf {
        let path = self.0.join(name);
        std::fs::create_dir(&path).unwrap();
        path
    }

    /// The settings file, `settings.toml`, holding `text`.
    fn settings(&self, text: &str) -> PathBuf {
        self.file(FILE, text)
    }

    /// An environment reading this folder's settings, with `home` as the
    /// home directory, `run` as the runtime folder, no `PATH` and a
    /// `nota` that's found.
    fn env(&self) -> Environment {
        Environment {
            settings: Some(self.0.join(FILE)),
            home: Some(self.0.clone()),
            runtime_dir: Some(self.0.join("run")),
            path: None,
            exe: Ok(PathBuf::from("/usr/bin/nota")),
        }
    }
}

impl Drop for TestDir {
    #[expect(clippy::disallowed_methods, reason = "test scaffolding")]
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// `path` as a TOML literal string, which takes any text but `'` and line
/// breaks as written (Rust's `{:?}` escapes aren't all TOML's).
fn toml_path(path: &Path) -> String {
    let text = path.display().to_string();
    assert!(!text.contains(['\'', '\n', '\r']), "{text}");
    format!("'{text}'")
}

/// The config of a decider that's ready, or a panic naming what it was.
fn ready_config(decider: LocalDecider) -> ServerConfig {
    match decider {
        LocalDecider::Ready(config) => *config,
        other => panic!("not ready: {other:?}"),
    }
}

/// Why a decider is unavailable, or a panic naming what it was.
fn unavailable(decider: LocalDecider) -> Unavailable {
    match decider {
        LocalDecider::Unavailable(why) => why,
        other => panic!("not unavailable: {other:?}"),
    }
}

/// A program, a model and a device in the settings make a config with
/// those three, the socket in the runtime folder, and nota's launcher.
#[test]
fn named_program_model_and_device_make_a_config_with_nota_s_launcher() {
    let dir = TestDir::new("ready");
    let program = dir.program("llama-server");
    let model = dir.file("model.gguf", "");
    dir.settings(&format!(
        "[local_decider]\nprogram = {}\nmodel = {}\ndevice = \"Vulkan0\"\n",
        toml_path(&program),
        toml_path(&model)
    ));

    let config = ready_config(local_decider(&dir.env()));

    assert_eq!(config.program, program);
    assert_eq!(config.model, model);
    assert_eq!(config.device, Device::Gpu(GpuName::new("Vulkan0").unwrap()));
    assert_eq!(config.socket_dir, dir.0.join("run"));
    // Started through nota, so the server ends when nota does.
    assert_eq!(
        config.launcher,
        Some(Launcher {
            program: PathBuf::from("/usr/bin/nota"),
            args: vec!["engine".into(), "llama-server".into()],
        })
    );
}

/// A bare program name is looked for in each `PATH` folder in turn, and
/// the config runs the first one found.
#[test]
fn a_bare_program_name_runs_the_first_one_on_path() {
    let dir = TestDir::new("on-path");
    let model = dir.file("model.gguf", "");
    dir.settings(&format!(
        "[local_decider]\nprogram = \"llama-server\"\nmodel = {}\n",
        toml_path(&model)
    ));
    let mut env = dir.env();
    // The first folder has none; the second and third both have one, and
    // the second's is the one that runs.
    let empty = dir.folder("empty");
    let second = dir.folder("second");
    let third = dir.folder("third");
    dir.program("second/llama-server");
    dir.program("third/llama-server");
    env.path = Some(std::env::join_paths([&empty, &second, &third]).unwrap());

    let config = ready_config(local_decider(&env));

    assert_eq!(config.program, second.join("llama-server"));
}

/// Paths written `~/…` are under the home directory.
#[test]
fn paths_starting_with_a_tilde_are_under_home() {
    let dir = TestDir::new("tilde");
    dir.program("llama-server");
    dir.file("model.gguf", "");
    dir.settings(
        "[local_decider]\nprogram = \"~/llama-server\"\nmodel = \"~/model.gguf\"\n\
         socket_dir = \"~/sockets\"\n",
    );

    let config = ready_config(local_decider(&dir.env()));

    assert_eq!(
        (config.program, config.model, config.socket_dir),
        (
            dir.0.join("llama-server"),
            dir.0.join("model.gguf"),
            dir.0.join("sockets")
        )
    );
}

/// Without a device, the model runs on the CPU.
#[test]
fn no_device_is_the_cpu() {
    let dir = TestDir::new("no-device");
    dir.program("llama-server");
    dir.file("model.gguf", "");
    dir.settings("[local_decider]\nprogram = \"~/llama-server\"\nmodel = \"~/model.gguf\"\n");

    assert_eq!(ready_config(local_decider(&dir.env())).device, Device::Cpu);
}

/// `cpu`, in any case, is the CPU.
#[test]
fn cpu_names_the_cpu() {
    assert_eq!(device(" CPU "), Ok(Device::Cpu));
}

/// A list of devices isn't one device, and is refused with the text.
#[test]
fn a_list_of_devices_is_refused() {
    assert_eq!(
        device("Vulkan0,Vulkan1"),
        Err(
            "local_decider.device must be cpu or one GPU's name, as llama-server lists it: \
             Vulkan0,Vulkan1"
                .to_owned()
        )
    );
}

/// No settings file at all is a decider that isn't set up.
#[test]
fn no_settings_file_is_not_set_up() {
    let dir = TestDir::new("no-file");

    assert!(matches!(local_decider(&dir.env()), LocalDecider::NotSetUp));
}

/// A settings file with no program is a decider that isn't set up, even
/// with a model.
#[test]
fn no_program_is_not_set_up() {
    let dir = TestDir::new("no-program");
    dir.file("model.gguf", "");
    dir.settings("[local_decider]\nmodel = \"~/model.gguf\"\n");

    assert!(matches!(local_decider(&dir.env()), LocalDecider::NotSetUp));
}

/// A settings file with no model is a decider that isn't set up, even
/// with a program.
#[test]
fn no_model_is_not_set_up() {
    let dir = TestDir::new("no-model");
    dir.program("llama-server");
    dir.settings("[local_decider]\nprogram = \"~/llama-server\"\n");

    assert!(matches!(local_decider(&dir.env()), LocalDecider::NotSetUp));
}

/// A program path that holds nothing makes the decider unavailable, naming
/// the path looked at.
#[test]
fn a_missing_program_is_reported_with_its_path() {
    let dir = TestDir::new("missing-program");
    dir.file("model.gguf", "");
    dir.settings("[local_decider]\nprogram = \"~/gone\"\nmodel = \"~/model.gguf\"\n");

    let why = unavailable(local_decider(&dir.env()));

    let path = dir.0.join("gone");
    assert!(
        matches!(&why, Unavailable::ProgramMissing(p) if *p == path),
        "{why:?}"
    );
    assert_eq!(
        why.to_string(),
        format!("there's no llama-server to run at {}", path.display())
    );
}

/// A program path that holds a file nobody may run is missing too.
#[test]
fn a_file_that_cant_be_run_isnt_the_program() {
    let dir = TestDir::new("not-a-program");
    dir.file("llama-server", "");
    dir.file("model.gguf", "");
    dir.settings("[local_decider]\nprogram = \"~/llama-server\"\nmodel = \"~/model.gguf\"\n");

    let why = unavailable(local_decider(&dir.env()));

    assert!(
        matches!(&why, Unavailable::ProgramMissing(p) if *p == dir.0.join("llama-server")),
        "{why:?}"
    );
}

/// A bare name that's in no `PATH` folder makes the decider unavailable,
/// naming the program looked for.
#[test]
fn a_bare_name_not_on_path_is_reported_with_its_name() {
    let dir = TestDir::new("not-on-path");
    dir.file("model.gguf", "");
    dir.settings("[local_decider]\nprogram = \"llama-server\"\nmodel = \"~/model.gguf\"\n");
    let mut env = dir.env();
    // The program is in the folder, but the folder isn't on PATH.
    dir.program("llama-server");
    env.path = Some(dir.0.join("empty").into_os_string());

    let why = unavailable(local_decider(&env));

    assert_eq!(why.to_string(), "llama-server isn't in any PATH folder");
}

/// A relative `PATH` entry (an empty one too) depends on the working
/// folder, so it isn't searched.
#[test]
fn a_relative_path_entry_isnt_searched() {
    let dir = TestDir::new("relative-entry");
    dir.program("llama-server");
    // The folder as reached from the working folder: up to the root, then
    // down. Built from wherever the test runs, so a search of relative
    // entries would find the program, in the repository or in a copy of
    // the crate outside it, without changing the process's working folder.
    let cwd = std::env::current_dir().unwrap();
    let mut relative: PathBuf = cwd.components().skip(1).map(|_| "..").collect();
    relative.push(dir.0.strip_prefix("/").unwrap());
    assert!(relative.is_relative(), "{}", relative.display());
    assert!(is_program(&relative.join("llama-server")));
    let path = std::env::join_paths([Path::new(""), &relative]).unwrap();

    let found = find_program(Path::new("llama-server"), Some(&path));

    assert!(
        matches!(found, Err(Unavailable::ProgramNotOnPath(ref n)) if n == "llama-server"),
        "{found:?}"
    );
}

/// A model path that holds nothing makes the decider unavailable, naming
/// the path looked at.
#[test]
fn a_missing_model_is_reported_with_its_path() {
    let dir = TestDir::new("missing-model");
    dir.program("llama-server");
    dir.settings("[local_decider]\nprogram = \"~/llama-server\"\nmodel = \"~/gone.gguf\"\n");

    let why = unavailable(local_decider(&dir.env()));

    let path = dir.0.join("gone.gguf");
    assert!(
        matches!(&why, Unavailable::ModelMissing(p) if *p == path),
        "{why:?}"
    );
    assert_eq!(
        why.to_string(),
        format!("the model isn't at {}", path.display())
    );
}

/// A model path that names a folder isn't a model.
#[test]
fn a_folder_isnt_a_model() {
    let dir = TestDir::new("folder-model");
    dir.program("llama-server");
    dir.settings("[local_decider]\nprogram = \"~/llama-server\"\nmodel = \"~/\"\n");

    let why = unavailable(local_decider(&dir.env()));

    assert!(matches!(why, Unavailable::ModelMissing(_)), "{why:?}");
}

/// With no socket folder set and no runtime folder, there's nowhere for
/// the socket, and nothing starts.
#[test]
fn no_socket_folder_is_unavailable() {
    let dir = TestDir::new("no-socket");
    dir.program("llama-server");
    dir.file("model.gguf", "");
    dir.settings("[local_decider]\nprogram = \"~/llama-server\"\nmodel = \"~/model.gguf\"\n");
    let mut env = dir.env();
    env.runtime_dir = None;

    let why = unavailable(local_decider(&env));

    assert!(matches!(why, Unavailable::NoSocketDir), "{why:?}");
}

/// Without nota's own program there's no launcher to tie the server to
/// nota, so it isn't started untied.
#[test]
fn no_launcher_is_unavailable() {
    let dir = TestDir::new("no-exe");
    dir.program("llama-server");
    dir.file("model.gguf", "");
    dir.settings("[local_decider]\nprogram = \"~/llama-server\"\nmodel = \"~/model.gguf\"\n");
    let mut env = dir.env();
    env.exe = Err(Arc::new(io::Error::from(io::ErrorKind::NotFound)));

    let why = unavailable(local_decider(&env));

    assert!(
        matches!(&why, Unavailable::NoLauncher(e) if e.kind() == io::ErrorKind::NotFound),
        "{why:?}"
    );
    // The cause is kept, so a log can say why the program wasn't found.
    let cause = why.source().and_then(|e| e.downcast_ref::<io::Error>());
    assert_eq!(cause.map(io::Error::kind), Some(io::ErrorKind::NotFound));
}

/// A key nota doesn't know is an error naming it, not a silent "not set
/// up": a misspelt key would otherwise hide what was meant.
#[test]
fn an_unknown_key_is_refused() {
    let dir = TestDir::new("unknown-key");
    let file = dir.settings("[local_decider]\nport = \"8080\"\n");

    let why = unavailable(local_decider(&dir.env()));

    assert!(
        matches!(&why, Unavailable::Invalid(p, w) if *p == file && w == "nota has no setting local_decider.port"),
        "{why:?}"
    );
}

/// A table nota doesn't know is refused too.
#[test]
fn an_unknown_table_is_refused() {
    assert_eq!(
        parse("[engines]\n", None),
        Err("nota has no setting engines".to_owned())
    );
}

/// A setting that isn't text is refused.
#[test]
fn a_setting_that_isnt_text_is_refused() {
    assert_eq!(
        parse("[local_decider]\nmodel = 3\n", None),
        Err("local_decider.model isn't text".to_owned())
    );
}

/// `local_decider` that isn't a table is refused.
#[test]
fn a_local_decider_that_isnt_a_table_is_refused() {
    assert_eq!(
        parse("local_decider = 1\n", None),
        Err("local_decider isn't a table".to_owned())
    );
}

/// Text that isn't TOML is refused.
#[test]
fn text_that_isnt_toml_is_refused() {
    let parsed = parse("[local_decider\n", None);

    assert!(
        parsed.as_ref().is_err_and(|e| e.starts_with("not TOML: ")),
        "{parsed:?}"
    );
}

/// A relative path would depend on the folder nota was started in, so
/// it's refused.
#[test]
fn a_relative_path_is_refused() {
    assert_eq!(
        parse("[local_decider]\nmodel = \"models/qwen.gguf\"\n", None),
        Err(
            "local_decider.model must be an absolute path or start with ~/: models/qwen.gguf"
                .to_owned()
        )
    );
}

/// A relative program path (with a `/`) is refused, unlike a bare name.
#[test]
fn a_relative_program_path_is_refused() {
    assert_eq!(
        parse("[local_decider]\nprogram = \"bin/llama-server\"\n", None),
        Err(
            "local_decider.program must be an absolute path or start with ~/: \
             bin/llama-server"
                .to_owned()
        )
    );
}

/// An empty program is refused, not looked for.
#[test]
fn an_empty_program_is_refused() {
    assert_eq!(
        parse("[local_decider]\nprogram = \"\"\n", None),
        Err("local_decider.program is empty".to_owned())
    );
}

/// `~/` without a home directory is refused.
#[test]
fn a_tilde_without_home_is_refused() {
    assert_eq!(
        parse("[local_decider]\nmodel = \"~/m.gguf\"\n", None),
        Err("local_decider.model starts with ~/ but there's no home directory".to_owned())
    );
}

/// An empty file sets nothing up.
#[test]
fn an_empty_file_sets_nothing() {
    assert_eq!(
        parse("", None),
        Ok(Settings {
            decider: Written {
                program: None,
                model: None,
                device: Device::Cpu,
                socket_dir: None,
            },
            precheck: Precheck::On,
        })
    );
}

/// A settings file with no clean-up table leaves the pre-check on.
#[test]
fn no_clean_up_table_leaves_the_precheck_on() {
    let dir = TestDir::new("precheck-absent");
    dir.settings("[local_decider]\nprogram = \"llama-server\"\n");

    assert_eq!(precheck(&dir.env()), Precheck::On);
}

/// A clean-up table without `similarity_precheck` leaves the pre-check on.
#[test]
fn a_clean_up_table_without_the_key_leaves_the_precheck_on() {
    let dir = TestDir::new("precheck-no-key");
    dir.settings("[clean_up]\n");

    assert_eq!(precheck(&dir.env()), Precheck::On);
}

/// `similarity_precheck = true` turns the pre-check on.
#[test]
fn a_true_similarity_precheck_turns_it_on() {
    let dir = TestDir::new("precheck-true");
    dir.settings("[clean_up]\nsimilarity_precheck = true\n");

    assert_eq!(precheck(&dir.env()), Precheck::On);
}

/// `similarity_precheck = false` turns the pre-check off.
#[test]
fn a_false_similarity_precheck_turns_it_off() {
    let dir = TestDir::new("precheck-false");
    dir.settings("[clean_up]\nsimilarity_precheck = false\n");

    assert_eq!(precheck(&dir.env()), Precheck::Off);
}

/// With no settings file the pre-check is on, as it is with no key, and
/// so it is with no home directory to hold one.
#[test]
fn no_settings_file_leaves_the_precheck_on() {
    let dir = TestDir::new("precheck-no-file");
    assert_eq!(precheck(&dir.env()), Precheck::On);

    let none = Environment {
        settings: None,
        ..dir.env()
    };
    assert_eq!(precheck(&none), Precheck::On);
}

/// A key the clean-up table doesn't know makes the whole file unusable,
/// so the engines screen names it.
#[test]
fn an_unknown_clean_up_key_is_refused() {
    let dir = TestDir::new("clean-up-unknown-key");
    let file = dir.settings("[clean_up]\nprecheck = true\n");

    let why = unavailable(local_decider(&dir.env()));

    assert!(
        matches!(&why, Unavailable::Invalid(p, w) if *p == file && w == "nota has no setting clean_up.precheck"),
        "{why:?}"
    );
}

/// A pre-check written as anything but `true` or `false` is refused, not
/// read as on or off.
#[test]
fn a_similarity_precheck_that_isnt_a_boolean_is_refused() {
    assert_eq!(
        parse("[clean_up]\nsimilarity_precheck = \"true\"\n", None),
        Err("clean_up.similarity_precheck isn't true or false".to_owned())
    );
}

/// `clean_up` that isn't a table is refused.
#[test]
fn a_clean_up_that_isnt_a_table_is_refused() {
    assert_eq!(
        parse("clean_up = true\n", None),
        Err("clean_up isn't a table".to_owned())
    );
}

/// An unusable clean-up table turns the pre-check off, even with the
/// pre-check turned on beside the mistake: then every candidate is asked
/// about.
#[test]
fn an_invalid_clean_up_table_leaves_the_precheck_off() {
    let dir = TestDir::new("precheck-invalid");
    // On, so only the refusal can turn it off.
    dir.settings("[clean_up]\nsimilarity_precheck = true\nspeed = 1\n");

    assert_eq!(precheck(&dir.env()), Precheck::Off);
}

/// A file that only turns the pre-check on sets no decider up.
#[test]
fn a_file_with_only_a_clean_up_table_leaves_the_decider_not_set_up() {
    let dir = TestDir::new("only-clean-up");
    dir.settings("[clean_up]\nsimilarity_precheck = true\n");

    assert!(matches!(local_decider(&dir.env()), LocalDecider::NotSetUp));
}

/// A settings file over the size limit isn't read.
#[test]
fn a_huge_settings_file_is_refused() {
    let dir = TestDir::new("huge");
    let pad = usize::try_from(MAX_LEN).unwrap() + 1;
    let file = dir.settings(&"#".repeat(pad));

    let why = unavailable(local_decider(&dir.env()));

    assert!(
        matches!(&why, Unavailable::TooLarge(p) if *p == file),
        "{why:?}"
    );
}

/// A settings file over the limit is too big even when the limit cuts
/// through a character.
#[test]
fn a_huge_file_cut_through_a_character_is_too_big() {
    let dir = TestDir::new("huge-utf8");
    let file = dir.settings(&"é".repeat(usize::try_from(MAX_LEN).unwrap()));

    let why = unavailable(local_decider(&dir.env()));

    assert!(
        matches!(&why, Unavailable::TooLarge(p) if *p == file),
        "{why:?}"
    );
}

/// A settings file that isn't UTF-8 text is refused, naming the file.
#[test]
fn a_file_that_isnt_text_is_refused() {
    let dir = TestDir::new("not-utf8");
    let file = dir.0.join(FILE);
    write_bytes(&file, &[0xff, 0xfe]);

    let why = unavailable(local_decider(&dir.env()));

    assert!(
        matches!(&why, Unavailable::Invalid(p, w) if *p == file && w == "not UTF-8 text"),
        "{why:?}"
    );
}

/// Writes `bytes` to `path`.
#[expect(clippy::disallowed_methods, reason = "test scaffolding")]
fn write_bytes(path: &Path, bytes: &[u8]) {
    std::fs::write(path, bytes).unwrap();
}

/// A settings file exactly at the limit is read.
#[test]
fn a_settings_file_at_the_limit_is_read() {
    let dir = TestDir::new("at-limit");
    let pad = usize::try_from(MAX_LEN).unwrap();
    dir.settings(&"#".repeat(pad));

    assert!(matches!(local_decider(&dir.env()), LocalDecider::NotSetUp));
}

/// A settings path that can't be read as a file is reported with its
/// cause.
#[test]
fn an_unreadable_settings_file_is_reported() {
    let dir = TestDir::new("unreadable");
    dir.folder(FILE);

    let why = unavailable(local_decider(&dir.env()));

    assert!(
        matches!(&why, Unavailable::Unreadable(p, _) if *p == dir.0.join(FILE)),
        "{why:?}"
    );
    assert!(why.source().is_some());
}

/// A settings path that can't be opened for a reason other than its
/// absence (here a file stands where a folder should be) is reported, not
/// taken as no settings file.
#[test]
fn a_settings_path_that_cant_be_opened_is_reported() {
    let dir = TestDir::new("not-a-folder");
    let file = dir.file("plain", "");
    let mut env = dir.env();
    env.settings = Some(file.join(FILE));

    let why = unavailable(local_decider(&env));

    assert!(
        matches!(&why, Unavailable::Unreadable(p, _) if *p == file.join(FILE)),
        "{why:?}"
    );
}

/// With no home directory there's no settings file to read.
#[test]
fn no_settings_path_is_unavailable() {
    let dir = TestDir::new("no-path");
    let mut env = dir.env();
    env.settings = None;

    assert!(matches!(
        unavailable(local_decider(&env)),
        Unavailable::NoSettingsFile
    ));
}

/// This process's environment finds its settings in nota's config folder.
#[test]
fn the_current_environment_reads_nota_s_settings_file() {
    let env = Environment::current();

    if let Some(settings) = env.settings {
        assert!(
            settings.ends_with("nota/settings.toml"),
            "{}",
            settings.display()
        );
    }
    assert!(env.exe.is_ok());
    // The socket's default folder is nota's, under XDG_RUNTIME_DIR, which
    // only Linux reads, and only when it's absolute.
    let run = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from);
    if let Some(run) = run.filter(|run| cfg!(target_os = "linux") && run.is_absolute()) {
        assert_eq!(env.runtime_dir, Some(run.join("nota")));
    }
}

/// The user guide to the settings file, `docs/settings.md`.
const GUIDE: &str = include_str!("../../../../docs/settings.md");

/// The TOML in the guide's section `heading`: the first block after it.
fn guide_example(heading: &str) -> &'static str {
    let (_, section) = GUIDE.split_once(heading).unwrap();
    let (_, block) = section.split_once("```toml\n").unwrap();
    block.split_once("```").unwrap().0
}

/// The guide's example, with its program and model where it says, makes a
/// ready decider with the program, model and device it names.
#[test]
fn the_guide_s_example_makes_a_ready_decider() {
    let dir = TestDir::new("guide-example");
    dir.folder("llama.cpp");
    dir.folder("llama.cpp/build");
    dir.folder("llama.cpp/build/bin");
    let program = dir.program("llama.cpp/build/bin/llama-server");
    dir.folder("models");
    let model = dir.file("models/decider.gguf", "");
    dir.settings(guide_example("## A complete example"));

    let config = ready_config(local_decider(&dir.env()));

    assert_eq!(config.program, program);
    assert_eq!(config.model, model);
    assert_eq!(config.device, Device::Gpu(GpuName::new("Vulkan0").unwrap()));
    assert_eq!(config.socket_dir, dir.0.join("run"));
}

/// The keys the guide describes in its section `heading`, sorted: each
/// level-three heading in backticks, up to the next section.
fn guide_keys(heading: &str) -> Vec<&'static str> {
    let (_, keys) = GUIDE.split_once(heading).unwrap();
    let keys = keys.split("\n## ").next().unwrap();
    let mut named: Vec<&str> = keys
        .lines()
        .filter_map(|line| line.strip_prefix("### `")?.strip_suffix('`'))
        .collect();
    named.sort_unstable();
    named
}

/// The guide describes, under "The keys", every key the table may hold and
/// no other.
#[test]
fn the_guide_names_every_key_and_no_other() {
    let mut accepted = KEYS.to_vec();
    accepted.sort_unstable();

    assert_eq!(guide_keys("## The keys\n"), accepted);
}

/// The guide describes, under "The clean-up table", every key that table
/// may hold and no other.
#[test]
fn the_guide_names_every_clean_up_key_and_no_other() {
    let mut accepted = CLEAN_UP_KEYS.to_vec();
    accepted.sort_unstable();

    assert_eq!(guide_keys("## The clean-up table\n"), accepted);
}

/// The guide's clean-up section gives the pre-check's default, the one an
/// empty settings file leaves.
#[test]
fn the_guide_gives_the_precheck_s_default() {
    let (_, section) = GUIDE.split_once("## The clean-up table\n").unwrap();
    let section = section.split("\n## ").next().unwrap();
    let says = match parse("", None).map(|s| s.precheck) {
        Ok(Precheck::On) => "On by default",
        Ok(Precheck::Off) => "Off by default",
        Err(why) => panic!("an empty file is refused: {why}"),
    };
    assert!(section.contains(says), "not in the guide: {says}");
}

/// Each reason the decider can be unavailable has its message in the
/// guide, with `<…>` for what it names.
#[test]
fn the_guide_has_every_unavailable_message() {
    let file = PathBuf::from("<file>");
    let reason = || io::Error::other("<reason>");
    let every = [
        Unavailable::NoSettingsFile,
        Unavailable::Unreadable(file.clone(), reason()),
        Unavailable::TooLarge(file.clone()),
        Unavailable::Invalid(file, "<reason>".to_owned()),
        Unavailable::ProgramMissing(PathBuf::from("<path>")),
        Unavailable::ProgramNotOnPath(OsString::from("<name>")),
        Unavailable::ModelMissing(PathBuf::from("<path>")),
        Unavailable::NoSocketDir,
        Unavailable::NoLauncher(Arc::new(reason())),
    ];
    // The guide puts what a message names in code spans.
    let guide = GUIDE.replace('`', "");

    for why in every {
        let message = format!("| {why} |");
        assert!(guide.contains(&message), "not in the guide: {message}");
    }
}

/// The boost in a settings file's `text`, or why it's refused.
fn boost(text: &str) -> Result<f64, String> {
    parse_boost(text).map(Boost::get)
}

/// The hotword pass's boost is read as written, a whole number as well as
/// one with a point.
#[test]
fn the_boost_is_read_as_written() {
    assert_eq!(boost("[hotword_pass]\nboost = 2.5\n"), Ok(2.5));
    assert_eq!(boost("[hotword_pass]\nboost = 10\n"), Ok(10.0));
}

/// Without the key, the table or the file, the boost is 2, test 3's
/// choice.
#[test]
fn without_a_boost_it_is_two() {
    assert_eq!(boost(""), Ok(2.0));
    assert_eq!(boost("[hotword_pass]\n"), Ok(2.0));
    assert_eq!(boost("[local_decider]\nmodel = '/m'\n"), Ok(2.0));
    let dir = TestDir::new("no-boost-file");
    assert_eq!(hotword_boost(&dir.env()).map(Boost::get).ok(), Some(2.0));
    let none = Environment {
        settings: None,
        ..dir.env()
    };
    assert_eq!(hotword_boost(&none).map(Boost::get).ok(), Some(2.0));
}

/// A boost of 0 or less, over 10, or not a number at all is refused,
/// naming the setting and the value.
#[test]
fn a_boost_out_of_range_or_not_a_number_is_refused() {
    let out = |value: &str| {
        Err(format!(
            "hotword_pass.boost must be a number above 0 and at most 10: {value}"
        ))
    };
    assert_eq!(boost("[hotword_pass]\nboost = 0\n"), out("0"));
    assert_eq!(boost("[hotword_pass]\nboost = -1.5\n"), out("-1.5"));
    assert_eq!(boost("[hotword_pass]\nboost = 10.5\n"), out("10.5"));
    assert_eq!(boost("[hotword_pass]\nboost = nan\n"), out("NaN"));
    assert_eq!(boost("[hotword_pass]\nboost = inf\n"), out("inf"));
    assert_eq!(
        boost("[hotword_pass]\nboost = 99999999999\n"),
        out("99999999999")
    );
    assert_eq!(
        boost("[hotword_pass]\nboost = \"3\"\n"),
        Err("hotword_pass.boost isn't a number".to_owned())
    );
    assert_eq!(
        boost("[hotword_pass]\nscore = 3\n"),
        Err("nota has no setting hotword_pass.score".to_owned())
    );
    assert_eq!(
        boost("hotword_pass = 3\n"),
        Err("hotword_pass isn't a table".to_owned())
    );
    assert_eq!(
        boost("[engines]\n"),
        Err("nota has no setting engines".to_owned())
    );
}

/// A bad boost in the file is reported naming the file.
#[test]
fn a_bad_boost_names_the_file() {
    let dir = TestDir::new("bad-boost");
    let file = dir.settings("[hotword_pass]\nboost = 12\n");
    let why = hotword_boost(&dir.env()).unwrap_err();
    assert!(
        matches!(&why, Unavailable::Invalid(p, w) if *p == file
            && w == "hotword_pass.boost must be a number above 0 and at most 10: 12"),
        "{why:?}"
    );
}

/// The hotword pass's table beside the decider's leaves the decider ready.
#[test]
fn a_hotword_table_leaves_the_decider_ready() {
    let dir = TestDir::new("both-tables");
    let program = dir.program("llama-server");
    let model = dir.file("model.gguf", "");
    dir.settings(&format!(
        "[local_decider]\nprogram = {}\nmodel = {}\n\n[hotword_pass]\nboost = 2\n",
        toml_path(&program),
        toml_path(&model)
    ));
    let config = ready_config(local_decider(&dir.env()));
    assert_eq!((config.program, config.model), (program, model));
    assert_eq!(hotword_boost(&dir.env()).map(Boost::get).ok(), Some(2.0));
}

/// The guide's hotword section gives an example at the default boost,
/// gives the default, names every key of the table and no other, and has
/// every reason a boost is refused.
#[test]
fn the_guide_describes_the_hotword_pass() {
    let default = Boost::DEFAULT.get();
    assert_eq!(boost(guide_example("## The hotword pass")), Ok(default));
    let (_, section) = GUIDE.split_once("## The hotword pass\n").unwrap();
    let section = section.split("\n## ").next().unwrap();
    let says = format!("nota uses {default}.");
    assert!(section.contains(&says), "not in the guide: {says}");
    let named: Vec<&str> = section
        .lines()
        .filter_map(|line| line.strip_prefix("### `")?.strip_suffix('`'))
        .collect();
    assert_eq!(named, HOTWORD_KEYS);
    let reasons = [
        "hotword_pass isn't a table".to_owned(),
        "nota has no setting hotword_pass.<key>".to_owned(),
        "hotword_pass.boost isn't a number".to_owned(),
        "hotword_pass.boost must be a number above 0 and at most 10: <value>".to_owned(),
    ];
    let section = section.replace('`', "");
    for reason in reasons {
        let row = format!("| {reason} |");
        assert!(section.contains(&row), "not in the guide: {row}");
    }
}

/// What the settings in `text` leave the endpoint as: its URL and model,
/// or the reason it can't be used (`Err(Some)`), or none (`Err(None)`).
fn endpoint_in(text: &str) -> Result<(String, Option<String>), Option<String>> {
    let dir = TestDir::new("endpoint");
    let file = dir.settings(text);
    match endpoint(&dir.env()) {
        EndpointSetting::Ready(config) => Ok((config.endpoint.to_string(), config.model)),
        EndpointSetting::Unusable(why) => Err(Some(why.to_string().replace(
            &format!("the settings {} aren't usable: ", file.display()),
            "",
        ))),
        EndpointSetting::None => Err(None),
        EndpointSetting::Unreadable(why) => panic!("unreadable: {why}"),
    }
}

/// An `[endpoint]` table gives the server's URL and the model to ask for,
/// or the server's own model without one.
#[test]
fn an_endpoint_table_gives_its_url_and_model() {
    assert_eq!(
        endpoint_in("[endpoint]\nurl = 'http://localhost:8002/v1'\nmodel = 'gpt-oss-20b'\n"),
        Ok((
            "http://localhost:8002/v1".to_owned(),
            Some("gpt-oss-20b".to_owned())
        ))
    );
    assert_eq!(
        endpoint_in("[endpoint]\nurl = 'http://gpu-box:8080'\n"),
        Ok(("http://gpu-box:8080".to_owned(), None))
    );
}

/// Without a file, or without the table, the settings name no endpoint.
#[test]
fn without_an_endpoint_table_there_is_none() {
    assert_eq!(endpoint_in("[local_decider]\nmodel = '/m'\n"), Err(None));
    let dir = TestDir::new("endpoint-no-file");
    assert!(matches!(endpoint(&dir.env()), EndpointSetting::None));
    let no_home = Environment {
        settings: None,
        ..dir.env()
    };
    assert!(matches!(endpoint(&no_home), EndpointSetting::None));
}

/// An endpoint table nota can't use says why, naming the key.
#[test]
fn an_unusable_endpoint_says_why() {
    let why = |text: &str| endpoint_in(text).unwrap_err().unwrap();
    assert_eq!(why("[endpoint]\nmodel = 'm'\n"), "endpoint.url is missing");
    assert_eq!(
        why("[endpoint]\nurl = 'https://api.example.com/v1'\n"),
        "endpoint.url can't be used: https isn't supported yet: use an http:// address"
    );
    assert_eq!(
        why("[endpoint]\nurl = 'http://a'\nmodel = ''\n"),
        "endpoint.model is empty"
    );
    assert_eq!(why("[endpoint]\nurl = 3\n"), "endpoint.url isn't text");
    assert_eq!(
        why("[endpoint]\nurl = 'http://a'\nkey = 'k'\n"),
        "nota has no setting endpoint.key"
    );
    assert_eq!(why("endpoint = 'http://a'\n"), "endpoint isn't a table");
}

/// A file that isn't TOML may name an endpoint or not: it's unreadable,
/// not none. A mistake in the endpoint's table leaves the local decider
/// as it was.
#[test]
fn a_bad_endpoint_table_leaves_the_local_decider_alone() {
    let dir = TestDir::new("endpoint-broken-file");
    dir.settings("[endpoint\n");
    assert!(matches!(
        endpoint(&dir.env()),
        EndpointSetting::Unreadable(Unavailable::Invalid(..))
    ));
    let dir = TestDir::new("endpoint-bad-table");
    dir.settings("[endpoint]\nurl = 'ftp://a'\n");
    assert!(matches!(local_decider(&dir.env()), LocalDecider::NotSetUp));
}

/// The guide describes, under "The endpoint", every key its table may
/// hold and no other.
#[test]
fn the_guide_names_every_endpoint_key_and_no_other() {
    let mut accepted = ENDPOINT_KEYS.to_vec();
    accepted.sort_unstable();

    assert_eq!(guide_keys("## The endpoint\n"), accepted);
}

/// The guide's endpoint example is one nota can ask.
#[test]
fn the_guide_s_endpoint_example_is_ready() {
    let dir = TestDir::new("endpoint-guide");
    dir.settings(guide_example("## The endpoint\n"));
    assert!(matches!(endpoint(&dir.env()), EndpointSetting::Ready(_)));
}
