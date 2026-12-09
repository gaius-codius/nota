use std::fs::Permissions;
use std::os::unix::fs::PermissionsExt as _;
use std::path::PathBuf;

use super::*;

/// An environment whose settings file isn't there, with `path` as
/// `PATH`, and a runtime folder for the CLIs to run in.
fn env(path: Option<&Path>) -> Environment {
    Environment {
        settings: Some(PathBuf::from("/nonexistent/nota/settings.toml")),
        home: None,
        runtime_dir: Some(PathBuf::from("/nonexistent/run")),
        path: path.map(|p| p.as_os_str().to_owned()),
        exe: Ok(PathBuf::from("/usr/bin/nota")),
    }
}

/// A model file is named by its stem in words, without its quantisation.
#[test]
fn a_model_is_named_without_its_quantisation() {
    for (file, name) in [
        ("/m/Qwen3.5-4B-Q4_K_M.gguf", "qwen3.5 4b"),
        ("/m/gpt-oss-20b-F16.gguf", "gpt oss 20b"),
        ("/m/phi_mini-IQ3_XS.gguf", "phi mini"),
        ("/m/qwen.gguf", "qwen"),
        // A name that's all quantisation keeps its stem.
        ("/m/Q8_0.gguf", "q8_0"),
    ] {
        assert_eq!(model_label(Path::new(file)), name, "{file}");
    }
}

/// With no settings the local decider is `not set up`; a CLI that isn't
/// on `PATH` says so, and one that is shows `☁ cloud`, unless clean-up has
/// no runtime folder to run it in. Every CLI sends the transcript to its
/// company.
#[test]
#[expect(
    clippy::disallowed_methods,
    reason = "test scaffolding outside the recorder's write path"
)]
fn each_decider_shows_where_it_runs_and_its_status() {
    let shown = listed(
        Some("parakeet"),
        &env(None),
        Decider::Claude,
        Decider::Local,
    );
    assert_eq!(shown.transcriber.status, EngineStatus::Ready);
    assert_eq!((shown.chosen, shown.default), (1, 0));
    let [local, claude, codex] = &shown.deciders[..] else {
        panic!("{shown:?}")
    };
    assert_eq!(
        (local.name.as_str(), &local.status, &local.sends_to),
        ("local model", &EngineStatus::NotSetUp, &None)
    );
    assert_eq!(
        claude.status,
        EngineStatus::Problem("claude can't be used: claude isn't in any PATH folder".to_owned())
    );
    assert_eq!(claude.sends_to.as_deref(), Some("Claude"));
    assert_eq!(codex.sends_to.as_deref(), Some("Codex"));
    // Once `claude` is on PATH, it's a cloud engine.
    let dir: PathBuf = std::env::temp_dir().join(format!("nota-engines-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let program = dir.join("claude");
    std::fs::write(&program, "#!/bin/sh\n").unwrap();
    std::fs::set_permissions(&program, Permissions::from_mode(0o755)).unwrap();
    let found = listed(None, &env(Some(&dir)), Decider::Local, Decider::Local);
    let mut no_runtime = env(Some(&dir));
    no_runtime.runtime_dir = None;
    let unrunnable = listed(None, &no_runtime, Decider::Local, Decider::Local);
    let _ = std::fs::remove_dir_all(&dir);
    assert_eq!(found.deciders[1].status, EngineStatus::Cloud);
    assert_eq!(found.transcriber.status, EngineStatus::NotSetUp);
    // Without a runtime folder clean-up can't run it, and Setup says so.
    assert_eq!(
        unrunnable.deciders[1].status,
        EngineStatus::Problem("no folder to run claude in: set XDG_RUNTIME_DIR".to_owned())
    );
}

/// A decider's place in the list and the decider at a place agree, and a
/// place past the list is the local decider.
#[test]
fn places_and_deciders_agree() {
    for decider in Decider::ALL {
        assert_eq!(at(place(decider)), decider);
    }
    assert_eq!(at(9), Decider::Local);
}
