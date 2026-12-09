use std::os::unix::process::ExitStatusExt;

use serde_json::json;

use super::*;

/// What a CLI that exited with `code` left on its stdout.
fn ran(code: i32, stdout: &str) -> Ran {
    Ran {
        status: ExitStatus::from_raw(code << 8),
        stdout: stdout.as_bytes().to_vec(),
    }
}

/// Claude's result without a structured answer, or that isn't a result,
/// is an answer that can't be used.
#[test]
fn a_claude_result_without_an_answer_cant_be_used() {
    let cases = [
        (
            r#"{"type":"result","is_error":false}"#,
            "there's no structured answer",
        ),
        (
            r#"{"type":"assistant","is_error":false}"#,
            "it isn't a result",
        ),
    ];
    for (stdout, what) in cases {
        let Err(CliError::Unreadable(Cli::Claude, ReplyError::NotACompletion(said))) =
            claude_answer(&ran(0, stdout), 1)
        else {
            panic!("{stdout}")
        };
        assert_eq!(said, what);
    }
}

/// Claude's error result, or one that doesn't say whether it failed, is
/// an error, with its status only if it's a status.
#[test]
fn a_claude_error_keeps_only_its_status() {
    let cases = [
        (
            r#"{"type":"result","is_error":true,"api_error_status":401}"#,
            Some(401),
        ),
        (
            r#"{"type":"result","is_error":true,"api_error_status":"x"}"#,
            None,
        ),
        (
            r#"{"type":"result","is_error":true,"api_error_status":70000}"#,
            None,
        ),
    ];
    for (stdout, status) in cases {
        let Err(CliError::Refused(Cli::Claude, got)) = claude_answer(&ran(1, stdout), 1) else {
            panic!("{stdout}")
        };
        assert_eq!(got, status, "{stdout}");
    }
}

/// A Claude that exits with an error and leaves no result failed; one
/// that exits cleanly with no result gave an answer that can't be used.
#[test]
fn claude_without_a_result_is_told_by_its_status() {
    for stdout in ["", "not json", r#"{"type":"other"}"#] {
        assert!(
            matches!(claude_answer(&ran(1, stdout), 1), Err(CliError::Exited(Cli::Claude, s)) if s.code() == Some(1)),
            "{stdout}"
        );
    }
    assert!(matches!(
        claude_answer(&ran(0, "not json"), 1),
        Err(CliError::Unreadable(Cli::Claude, ReplyError::NotJson(_)))
    ));
}

/// Codex's answer is read with the space around it trimmed; an answer
/// that isn't text can't be used.
#[test]
fn codex_answer_is_read_trimmed() {
    let answer = "\n {\"decisions\":[{\"id\":1,\"apply\":true}]}\n";
    let decisions = codex_answer(&ran(0, answer), 1).unwrap();
    assert_eq!(
        decisions.iter().map(|d| d.answer).collect::<Vec<_>>(),
        [nota_core::decide::Answer::Yes]
    );
    let not_text = Ran {
        status: ExitStatus::from_raw(0),
        stdout: vec![0xff, 0xfe],
    };
    assert!(matches!(
        codex_answer(&not_text, 1),
        Err(CliError::Unreadable(
            Cli::Codex,
            ReplyError::NotACompletion("the answer isn't text")
        ))
    ));
}

/// Only an answer that can't be used is a failed decision; every other
/// error makes the decider unavailable.
#[test]
fn only_an_unusable_answer_is_a_failed_decision() {
    let failed = [
        CliError::Unreadable(Cli::Codex, ReplyError::CutShort),
        CliError::TooLong(Cli::Codex),
    ];
    for e in failed {
        assert!(matches!(e.into_decide(), DecideError::Failed(_)));
    }
    let unavailable = [
        CliError::Missing(Cli::Codex, PathBuf::from("codex")),
        CliError::NoAnswer(Cli::Codex, Duration::from_secs(1)),
        CliError::Exited(Cli::Codex, ExitStatus::from_raw(256)),
        CliError::Refused(Cli::Claude, None),
        CliError::Io(Cli::Codex, io::Error::other("x")),
    ];
    for e in unavailable {
        assert!(matches!(e.into_decide(), DecideError::Unavailable(_)));
    }
}

/// A schema file is named by its whole path, though its folder was given
/// relative: Codex runs in that folder and would look for it under itself.
#[test]
fn a_schema_file_is_named_by_its_whole_path() {
    // The workspace's build folder, from the crate's, where tests run.
    let file = SchemaFile::write(Path::new("../../target"), &json!({})).unwrap();
    assert!(file.0.is_absolute(), "{}", file.0.display());
    assert!(file.0.exists(), "{}", file.0.display());
    let path = file.0.clone();
    drop(file);
    assert!(!path.exists(), "{} was left", path.display());
}

/// Claude's result that doesn't say whether it failed, or that gave up on
/// the answer's shape, is an answer that can't be used: a failed decision,
/// not a CLI that can't run.
#[test]
fn a_claude_result_unsure_or_out_of_shape_cant_be_used() {
    let cases = [
        (
            r#"{"type":"result","structured_output":{}}"#,
            ReplyError::NotACompletion("it doesn't say whether it failed"),
        ),
        (
            r#"{"type":"result","is_error":"false","structured_output":{}}"#,
            ReplyError::NotACompletion("it doesn't say whether it failed"),
        ),
        (
            r#"{"type":"result","is_error":true,"subtype":"error_max_structured_output_retries"}"#,
            ReplyError::NotDecisions("it gave up on the answer's shape"),
        ),
    ];
    for (stdout, expected) in cases {
        let Err(CliError::Unreadable(Cli::Claude, got)) = claude_answer(&ran(0, stdout), 1) else {
            panic!("{stdout}")
        };
        assert_eq!(got.to_string(), expected.to_string(), "{stdout}");
    }
}

/// A decider on `config`; these tests never ask it anything.
fn decider(config: CliConfig) -> CliDecider {
    let clock = Arc::new(nota_core::FakeClock::new(nota_core::SessionTime::ZERO));
    CliDecider::new(config, Box::new(crate::prompt::English::new(None)), clock)
}

/// Every error that wraps another gives it as its source, so the reason
/// can be followed to what failed.
#[test]
fn a_wrapped_error_is_the_source() {
    let wrapping = [
        CliError::Spawn(Cli::Claude, io::Error::other("spawn")),
        CliError::Schema(Cli::Codex, io::Error::other("schema")),
        CliError::Io(Cli::Codex, io::Error::other("io")),
        CliError::WorkDir(PathBuf::from("work"), io::Error::other("work dir")),
        CliError::Unreadable(Cli::Claude, ReplyError::CutShort),
    ];
    let sources: Vec<_> = wrapping
        .iter()
        .map(|e| e.source().map(ToString::to_string))
        .collect();
    assert_eq!(
        sources,
        [
            Some("spawn".to_owned()),
            Some("schema".to_owned()),
            Some("io".to_owned()),
            Some("work dir".to_owned()),
            Some(ReplyError::CutShort.to_string()),
        ]
    );
    assert!(CliError::TooLong(Cli::Codex).source().is_none());
}

/// Only a program named by a path, started through a launcher, is looked
/// for before it's run: a bare name is left to the launcher's exec, and
/// without a launcher the spawn itself says it's missing.
#[test]
fn only_a_path_behind_a_launcher_is_checked() {
    let launcher = Launcher {
        program: PathBuf::from("/bin/true"),
        args: Vec::new(),
    };
    let config = |program: &str, launcher: Option<Launcher>| {
        let mut config = CliConfig::new(Cli::Codex, PathBuf::from("work"));
        config.program = PathBuf::from(program);
        config.launcher = launcher;
        config
    };
    // One component: a name the launcher looks for on `PATH`.
    let bare = decider(config("nota-no-such-cli", Some(launcher.clone())));
    assert!(bare.check_program().is_ok());
    // Two components, the fewest a path can have.
    let path = decider(config("/nota-no-such-cli", Some(launcher)));
    assert!(
        matches!(
            path.check_program(),
            Err(CliError::Missing(Cli::Codex, p)) if p == Path::new("/nota-no-such-cli")
        ),
        "{:?}",
        path.check_program()
    );
    let no_launcher = decider(config("/nota-no-such-cli", None));
    assert!(no_launcher.check_program().is_ok());
}

/// A CLI that's there but can't be started is told apart from one that
/// isn't there: only a spawn that found nothing is a missing CLI.
#[test]
fn a_spawn_that_finds_the_program_is_not_missing() {
    let decider = decider(CliConfig::new(Cli::Claude, PathBuf::from("work")));
    let denied = decider.failed(RunFailure::Spawn(io::ErrorKind::PermissionDenied.into()));
    assert!(
        matches!(&denied, Asked::Error(CliError::Spawn(Cli::Claude, e)) if e.kind() == io::ErrorKind::PermissionDenied),
        "{denied:?}"
    );
    let missing = decider.failed(RunFailure::Spawn(io::ErrorKind::NotFound.into()));
    assert!(
        matches!(&missing, Asked::Error(CliError::Missing(Cli::Claude, p)) if p == Path::new("claude")),
        "{missing:?}"
    );
}

/// Neither CLI is given an API key from nota's environment: each runs on
/// the subscription the user signed in to it with, and a key reaches a
/// cloud model only through an endpoint's settings.
#[test]
fn a_cli_is_given_no_api_key() {
    for cli in [Cli::Claude, Cli::Codex] {
        let decider = decider(CliConfig::new(cli, PathBuf::from("work")));
        let command = decider.command(&json!({}), None);
        let removed: Vec<_> = command
            .get_envs()
            .filter(|(_, value)| value.is_none())
            .map(|(name, _)| name.to_string_lossy().into_owned())
            .collect();
        // Spelled out rather than read from the list, so a name dropped
        // from it fails here.
        assert_eq!(
            removed,
            [
                "ANTHROPIC_API_KEY",
                "ANTHROPIC_AUTH_TOKEN",
                "CODEX_API_KEY",
                "OPENAI_API_KEY"
            ],
            "{cli:?}"
        );
    }
}
