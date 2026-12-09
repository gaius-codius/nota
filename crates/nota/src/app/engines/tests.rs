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

/// A folder holding a settings file with `text`, removed when dropped.
struct Settings(PathBuf);

impl Settings {
    #[expect(
        clippy::disallowed_methods,
        reason = "test scaffolding outside the recorder's write path"
    )]
    fn new(name: &str, text: &str) -> std::io::Result<Self> {
        let dir = std::env::temp_dir().join(format!("nota-engines-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&dir)?;
        std::fs::write(dir.join("settings.toml"), text)?;
        Ok(Self(dir))
    }

    /// The engines listed with these settings, `chosen` chosen and
    /// `default` the default.
    fn listed(&self, chosen: Decider, default: Decider) -> Engines {
        let env = Environment {
            settings: Some(self.0.join("settings.toml")),
            ..env(None)
        };
        listed(None, &env, chosen, default)
    }
}

impl Drop for Settings {
    #[expect(
        clippy::disallowed_methods,
        reason = "test scaffolding outside the recorder's write path"
    )]
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// The endpoint the settings name, as its row shows it: the fourth and
/// last, if there are four.
fn endpoint_row_of(settings: &Settings) -> Option<EngineOption> {
    let shown = settings.listed(Decider::Local, Decider::Local);
    let [_, _, _, endpoint] = &shown.deciders[..] else {
        return None;
    };
    Some(endpoint.clone())
}

/// Acceptance (#351): an endpoint on this machine is listed last, by its
/// model, with its host and port, ready while something listens there and
/// offline once nothing does; the transcript stays on the machine.
#[test]
fn an_endpoint_here_is_ready_while_it_listens() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let settings = Settings::new(
        "endpoint-here",
        &format!("[endpoint]\nurl = 'http://127.0.0.1:{port}/v1'\nmodel = 'gpt-oss-20b'\n"),
    )
    .unwrap();
    let row = |status| EngineOption {
        name: "gpt-oss-20b".to_owned(),
        runs_on: format!("127.0.0.1:{port}"),
        status,
        sends_to: None,
    };
    assert_eq!(endpoint_row_of(&settings), Some(row(EngineStatus::Ready)));
    // Nothing listens there once the listener is dropped.
    drop(listener);
    assert_eq!(endpoint_row_of(&settings), Some(row(EngineStatus::Offline)));
}

/// Acceptance (#351): an endpoint on another machine is `☁ cloud`, and
/// the transcript goes to its host; one with no model is named `endpoint`.
#[test]
fn an_endpoint_elsewhere_is_cloud_and_sent_to_its_host() {
    let settings = Settings::new(
        "endpoint-cloud",
        "[endpoint]\nurl = 'http://gpu-box.example:8080/v1'\n",
    )
    .unwrap();
    assert_eq!(
        endpoint_row_of(&settings),
        Some(EngineOption {
            name: "endpoint".to_owned(),
            runs_on: "gpu-box.example:8080".to_owned(),
            status: EngineStatus::Cloud,
            sends_to: Some("gpu-box.example".to_owned()),
        })
    );
}

/// An endpoint table that can't be used is listed, saying why.
#[test]
fn an_unusable_endpoint_is_listed_with_its_problem() {
    let settings = Settings::new("endpoint-unusable", "[endpoint]\nmodel = 'm'\n").unwrap();
    let row = endpoint_row_of(&settings).unwrap();
    assert_eq!(
        row.status,
        EngineStatus::Problem(format!(
            "the settings {} aren't usable: endpoint.url is missing",
            settings.0.join("settings.toml").display()
        ))
    );
    assert_eq!((row.name.as_str(), row.sends_to), ("endpoint", None));
}

/// Acceptance (#351): settings that name no endpoint, or that can't be
/// read to tell, list no endpoint row.
#[test]
fn without_an_endpoint_there_is_no_row() {
    for (name, text) in [
        ("endpoint-none", "[local_decider]\nmodel = '/m'\n"),
        ("endpoint-unreadable", "[endpoint\n"),
    ] {
        let settings = Settings::new(name, text).unwrap();
        let shown = settings.listed(Decider::Local, Decider::Local);
        let names: Vec<&str> = shown.deciders.iter().map(|d| d.name.as_str()).collect();
        assert_eq!(names, ["local model", "claude", "codex"], "{text}");
    }
}

/// A remembered endpoint the settings no longer name gives way to the
/// local decider, so the screen shows what a recording would keep.
#[test]
fn an_endpoint_that_is_not_listed_gives_way_to_the_local_decider() {
    let settings = Settings::new("endpoint-gone", "").unwrap();
    let shown = settings.listed(Decider::Endpoint, Decider::Endpoint);
    assert_eq!((shown.chosen, shown.default), (0, 0));
    assert_eq!(at(shown.chosen), Decider::Local);
    // Listed, it's chosen where it is.
    let settings = Settings::new("endpoint-there", "[endpoint]\nurl = 'http://gpu-box'\n").unwrap();
    let shown = settings.listed(Decider::Endpoint, Decider::Local);
    assert_eq!((shown.chosen, shown.default), (3, 0));
    assert_eq!(at(shown.chosen), Decider::Endpoint);
}

/// A choice of the endpoint keeps the address the screen showed it at.
#[test]
fn a_choice_of_the_endpoint_keeps_the_address_shown() {
    let choice = SessionChoice {
        decider: Decider::Endpoint,
        ..SessionChoice::default()
    };
    let shown = Shown {
        address: "http://localhost:8002/v1".to_owned(),
        place: Place::Local,
    };
    let (kept, note) = keep_shown(choice, Some(&shown));
    assert_eq!(kept.endpoint.as_deref(), Some("http://localhost:8002/v1"));
    assert_eq!((kept.decider, note), (Decider::Endpoint, None));
}

/// A choice of an endpoint the screen didn't show as usable keeps the
/// local decider instead, and says so: never an endpoint with no address.
#[test]
fn a_choice_of_an_endpoint_not_shown_keeps_the_local_decider() {
    let choice = SessionChoice {
        decider: Decider::Endpoint,
        ..SessionChoice::default()
    };
    let (kept, note) = keep_shown(choice, None);
    assert_eq!((kept.decider, kept.endpoint), (Decider::Local, None));
    assert_eq!(
        note.as_deref(),
        Some("the endpoint can't be used, so the local decider fixes this recording's terms")
    );
    assert_eq!(kept_decider(Decider::Endpoint, None), Decider::Local);
}

/// Another decider's choice is kept as it is, with no address.
#[test]
fn another_decider_s_choice_is_kept_as_it_is() {
    let choice = SessionChoice {
        decider: Decider::Claude,
        ..SessionChoice::default()
    };
    let shown = Shown {
        address: "http://h:80".to_owned(),
        place: Place::Cloud,
    };
    let (kept, note) = keep_shown(choice.clone(), Some(&shown));
    assert_eq!((kept, note), (choice, None));
    assert_eq!(kept_decider(Decider::Claude, None), Decider::Claude);
}

/// The listing gives the endpoint as its row shows it: its address and
/// place for one that can be used, none for one that can't.
#[test]
fn the_listing_gives_the_endpoint_as_shown() {
    let settings =
        Settings::new("endpoint-shown", "[endpoint]\nurl = 'http://gpu-box/v1/'\n").unwrap();
    let named = Environment {
        settings: Some(settings.0.join("settings.toml")),
        ..env(None)
    };
    let (_, shown) = listed_showing(None, &named, Decider::Local, Decider::Local);
    assert_eq!(
        shown,
        Some(Shown {
            address: "http://gpu-box:80/v1".to_owned(),
            place: Place::Cloud,
        })
    );
    let unusable = Settings::new("endpoint-shown-unusable", "[endpoint]\nmodel = 'm'\n").unwrap();
    let broken = Environment {
        settings: Some(unusable.0.join("settings.toml")),
        ..env(None)
    };
    assert_eq!(
        listed_showing(None, &broken, Decider::Local, Decider::Local).1,
        None
    );
}
