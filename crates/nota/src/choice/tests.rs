use std::fmt::Write as _;

use nota_recorder::fs::crash::{CrashCase, CrashTest};
use nota_recorder::fs::fake::{FakeFs, Fault};
use proptest::prelude::*;

use super::*;
use crate::pack::{GlossaryAbout, glossary};

const DIR: &str = "/sessions/1";

fn dir() -> &'static Path {
    Path::new(DIR)
}

/// A glossary pack named `name` at `version`, holding `term`.
fn pack(name: &str, version: &str, term: &str) -> Pack {
    glossary(
        term,
        &GlossaryAbout {
            name: name.to_owned(),
            version: version.to_owned(),
            language: "en".to_owned(),
            author: "a tester".to_owned(),
        },
    )
    .unwrap()
}

fn any_pack() -> impl Strategy<Value = ChosenPack> {
    (any::<String>(), any::<String>(), any::<[u8; 32]>()).prop_map(|(name, version, digest)| {
        ChosenPack {
            name,
            version,
            digest,
        }
    })
}

fn any_choice() -> impl Strategy<Value = SessionChoice> {
    (
        proptest::collection::vec(any_pack(), 0..4),
        proptest::sample::select(Decider::ALL.to_vec()),
        // Any text, spaces and line breaks included, as an address.
        proptest::option::of(any::<String>()),
    )
        .prop_map(|(mut packs, decider, endpoint)| {
            let mut seen = std::collections::BTreeSet::new();
            packs.retain(|p| seen.insert(p.digest));
            SessionChoice {
                packs,
                decider,
                endpoint,
            }
        })
}

proptest! {
    #[test]
    fn what_is_written_reads_back_the_same(choice in any_choice()) {
        let text = encode(&choice);
        prop_assert_eq!(decode(text.as_bytes()), Ok(choice));
    }

    #[test]
    fn any_bytes_parse_or_are_refused_without_a_panic(
        bytes in proptest::collection::vec(any::<u8>(), 0..256),
    ) {
        let _ = decode(&bytes);
        let mut with_header = format!("{HEADER}\n").into_bytes();
        with_header.extend(&bytes);
        let _ = decode(&with_header);
    }
}

/// The format is as the module's doc says: the decider, then each pack's
/// digest, name and version, escaped; unknown lines are skipped.
#[test]
fn the_format_reads_as_documented() {
    let digest = "ab".repeat(32);
    let text = format!(
        "nota choice 1\n\
         decider claude\n\
         pack {digest} pharmacy\\sbasics 2026.11\n\
         later something a later version adds\n"
    );
    assert_eq!(
        decode(text.as_bytes()),
        Ok(SessionChoice {
            packs: vec![ChosenPack {
                name: "pharmacy basics".to_owned(),
                version: "2026.11".to_owned(),
                digest: [0xab; 32],
            }],
            decider: Decider::Claude,
            endpoint: None,
        })
    );
    // No decider line is the local decider, and no pack line is none.
    assert_eq!(decode(b"nota choice 1\n"), Ok(SessionChoice::default()));
}

/// A session that chose the endpoint keeps the address it was chosen at,
/// escaped as the module says.
#[test]
fn the_endpoint_s_address_reads_as_documented() {
    let text = "nota choice 1\ndecider endpoint\nendpoint http://localhost:8002/v1\n";
    assert_eq!(
        decode(text.as_bytes()),
        Ok(SessionChoice {
            packs: Vec::new(),
            decider: Decider::Endpoint,
            endpoint: Some("http://localhost:8002/v1".to_owned()),
        })
    );
    let choice = SessionChoice {
        endpoint: Some("http://a b".to_owned()),
        ..SessionChoice::default()
    };
    assert_eq!(
        encode(&choice),
        "nota choice 1\ndecider local\nendpoint http://a\\sb\n"
    );
}

/// Each line that can't be what it claims refuses the file, rather than
/// leave clean-up to guess what the session chose.
#[test]
fn a_file_that_doesnt_parse_is_refused() {
    let digest = "ab".repeat(32);
    for bad in [
        String::new(),
        "nota choice 2\n".to_owned(),
        "nota choice 1\ndecider gemini\n".to_owned(),
        "nota choice 1\ndecider local\ndecider claude\n".to_owned(),
        "nota choice 1\npack\n".to_owned(),
        format!("nota choice 1\npack {digest} pharmacy\n"),
        format!("nota choice 1\npack {digest} pharmacy 1 extra\n"),
        "nota choice 1\npack abc pharmacy 1\n".to_owned(),
        format!("nota choice 1\npack {} pharmacy 1\n", "zz".repeat(32)),
        format!("nota choice 1\npack {digest} pharm\\acy 1\n"),
        format!("nota choice 1\npack {digest} a 1\npack {digest} b 1\n"),
        "nota choice 1\nendpoint http://a\nendpoint http://b\n".to_owned(),
        "nota choice 1\nendpoint http://a\\x\n".to_owned(),
    ] {
        assert!(decode(bad.as_bytes()).is_err(), "{bad:?}");
    }
}

/// A file naming more packs than any nota writes is refused, so a damaged
/// file can't make clean-up look through an unbounded list.
#[test]
fn a_file_naming_too_many_packs_is_refused() {
    let mut text = format!("{HEADER}\n");
    for n in 0..=MAX_PACKS {
        let mut digest = [0; 32];
        digest[..8].copy_from_slice(&(n as u64).to_be_bytes());
        writeln!(text, "pack {} p{n} 1", hex(&digest)).unwrap();
    }
    assert_eq!(
        decode(text.as_bytes()),
        Err(format!("more than {MAX_PACKS} packs"))
    );
}

/// No file is no choice; a file that can't be read, or is too long, is an
/// error that names it.
#[test]
fn a_missing_file_is_none_and_an_unreadable_one_an_error() {
    let fs = FakeFs::with_dirs([DIR]);
    assert_eq!(read(&fs, dir()), Ok(None));
    write(&fs, dir(), &SessionChoice::default()).unwrap();
    fs.fail_on(
        &dir().join(FILE),
        Fault::Read,
        io::ErrorKind::PermissionDenied,
    );
    let why = read(&fs, dir()).unwrap_err();
    assert!(
        why.starts_with("/sessions/1/choice.txt can't be read"),
        "{why}"
    );

    let fs = FakeFs::with_dirs([DIR]);
    let mut file = fs.create(&dir().join(FILE)).unwrap();
    file.write_all(&vec![b'a'; MAX_LEN + 1]).unwrap();
    drop(file);
    assert_eq!(
        read(&fs, dir()),
        Err(format!(
            "/sessions/1/choice.txt is too big: over {MAX_LEN} bytes"
        ))
    );
}

/// A chosen pack is the installed pack with its name, version and
/// contents: another version, or the same name and version with other
/// terms, isn't it.
#[test]
fn a_chosen_pack_is_only_the_pack_it_was_made_from() {
    let chosen = ChosenPack::of(&pack("pharmacy", "1", "amlodipine"));
    assert!(chosen.is(&pack("pharmacy", "1", "amlodipine")));
    assert!(!chosen.is(&pack("pharmacy", "2", "amlodipine")));
    assert!(!chosen.is(&pack("pharmacy", "1", "bisoprolol")));
    assert!(!chosen.is(&pack("chemistry", "1", "amlodipine")));
}

/// A crash anywhere in the write leaves the whole choice or none.
#[test]
fn a_crash_while_writing_leaves_the_whole_choice_or_none() {
    let choice = SessionChoice {
        packs: vec![ChosenPack::of(&pack("pharmacy", "1", "amlodipine"))],
        decider: Decider::Codex,
        endpoint: None,
    };
    let summary = CrashTest::new(
        |fs: &FakeFs| write(fs, dir(), &choice).is_ok(),
        |fs: &FakeFs| read(fs, dir()),
        |_: &CrashCase, written: &bool, read: &Result<Option<SessionChoice>, String>| match read {
            Ok(Some(got)) if *got == choice => Ok(()),
            Ok(None) if !written => Ok(()),
            other => Err(format!("written: {written}, read: {other:?}")),
        },
    )
    .dirs([DIR])
    .run()
    .unwrap_or_else(|failure| panic!("{failure}"));
    summary.scenario().interrupted_at_least(5); // check-bound
}

/// The most packs, each with the longest name and version in the widest
/// characters, write a file that still reads back whole: the read limit
/// holds every choice a session can make.
#[test]
fn the_largest_choice_reads_back() {
    let longest = "𝄞".repeat(MAX_TEXT);
    let packs = (0..MAX_PACKS)
        .map(|n| {
            let mut digest = [0; 32];
            digest[..8].copy_from_slice(&(n as u64).to_be_bytes());
            parse_pack(&format!("{} {longest} {longest}", hex(&digest))).unwrap()
        })
        .collect();
    let choice = SessionChoice {
        packs,
        ..SessionChoice::default()
    };
    let fs = FakeFs::with_dirs([DIR]);
    write(&fs, dir(), &choice).unwrap();
    assert_eq!(read(&fs, dir()), Ok(Some(choice)));
}

/// The longest file read, written out: 64 KiB for the few lines, and one
/// line for each of 256 packs, at most 1683 bytes each (`also pack`, the
/// digest, and a name and version of 200 four-byte characters). A
/// literal, so a limit computed wrongly can't move the test with it.
const LIMIT: usize = 64 * 1024 + 256 * (16 + 64 + 2 * 4 * 200 + 3);

/// A choice that says only its decider, padded with a line this version
/// doesn't know so the whole is `len` bytes.
fn padded_choice(len: usize) -> Vec<u8> {
    let mut text = format!("{HEADER}\ndecider claude\nlater ");
    text.push_str(&"a".repeat(len - text.len() - 1));
    text.push('\n');
    text.into_bytes()
}

/// A session's directory holding `bytes` as its choice.
fn holding(bytes: &[u8]) -> FakeFs {
    let fs = FakeFs::with_dirs([DIR]);
    let mut file = fs.create(&dir().join(FILE)).unwrap();
    file.write_all(bytes).unwrap();
    drop(file);
    fs
}

/// A choice exactly as long as the limit is read; a byte more is refused
/// as too big.
#[test]
fn a_choice_at_the_limit_is_read_and_one_byte_more_is_not() {
    // Exactly at the limit: any shorter limit refuses it.
    let fs = holding(&padded_choice(LIMIT));
    assert_eq!(
        read(&fs, dir()),
        Ok(Some(SessionChoice {
            decider: Decider::Claude,
            ..SessionChoice::default()
        }))
    );
    let fs = holding(&padded_choice(LIMIT + 1));
    assert_eq!(
        read(&fs, dir()),
        Err("/sessions/1/choice.txt is too big: over 496384 bytes".to_owned())
    );
}

/// A partial file name that can't be cleared (its removal fails with an
/// error other than not-found) fails the write with that error, rather
/// than writing over a name it couldn't clear.
#[test]
fn a_partial_file_that_cannot_be_removed_fails_the_write() {
    let fs = FakeFs::with_dirs([DIR]);
    // Only the removal fails: were the error let through, the rest of the
    // write would succeed.
    fs.fail_on(
        &dir().join(PARTIAL),
        Fault::Remove,
        io::ErrorKind::PermissionDenied,
    );
    let err = write(&fs, dir(), &SessionChoice::default()).unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::PermissionDenied);
    assert_eq!(read(&fs, dir()), Ok(None));
}

/// Clearing a choice that can't be removed is an error, so the session
/// isn't taken to have kept none while its file is still there.
#[test]
fn a_choice_that_cannot_be_removed_fails_the_clear() {
    let fs = FakeFs::with_dirs([DIR]);
    write(&fs, dir(), &SessionChoice::default()).unwrap();
    // The file is there; only its removal fails.
    fs.fail_on(
        &dir().join(FILE),
        Fault::Remove,
        io::ErrorKind::PermissionDenied,
    );
    let err = clear(&fs, dir()).unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::PermissionDenied);
    assert_eq!(read(&fs, dir()), Ok(Some(SessionChoice::default())));
}
