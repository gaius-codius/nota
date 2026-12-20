use std::fmt::Write as _;

use nota_recorder::fs::fake::{FakeFs, Fault};
use proptest::prelude::*;

use super::*;

const DIR: &str = "/data";

fn dir() -> &'static Path {
    Path::new(DIR)
}

fn any_listen() -> impl Strategy<Value = Listen> {
    prop_oneof![
        Just(Listen::System),
        Just(Listen::Microphone),
        Just(Listen::Both)
    ]
}

fn any_input() -> impl Strategy<Value = Input> {
    prop_oneof![
        Just(Input::Default),
        any::<String>().prop_filter_map("an empty name is no device", |name| {
            (!name.is_empty()).then_some(Input::Device(name))
        }),
    ]
}

/// A pack whose name and version need no escaping (the choice module's
/// own tests cover escaping).
fn any_pack() -> impl Strategy<Value = ChosenPack> {
    ("[a-z0-9.]{1,12}", "[a-z0-9.]{1,8}", any::<[u8; 32]>()).prop_map(|(name, version, digest)| {
        let hex = digest.iter().fold(String::new(), |mut hex, b| {
            let _ = write!(hex, "{b:02x}");
            hex
        });
        parse_pack(&format!("{hex} {name} {version}")).unwrap()
    })
}

/// A subject: none, or one to four packs, no two with one name.
fn any_subject() -> impl Strategy<Value = Option<Subject>> {
    proptest::option::of(prop_oneof![
        Just(Subject::None),
        proptest::collection::vec(any_pack(), 1..=4).prop_map(Subject::of),
    ])
}

fn any_remembered() -> impl Strategy<Value = Remembered> {
    (
        any_listen(),
        any_input(),
        any_input(),
        any_subject(),
        proptest::sample::select(Decider::ALL.to_vec()),
    )
        .prop_map(
            |(listen, system, microphone, subject, decider)| Remembered {
                listen,
                system,
                microphone,
                subject,
                decider,
            },
        )
}

proptest! {
    #[test]
    fn what_is_written_reads_back_the_same(remembered in any_remembered()) {
        prop_assert_eq!(decode(encode(&remembered).as_bytes()), Ok(remembered));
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

/// The format reads as the module's docs show it, skipping a line this
/// version doesn't know.
#[test]
fn the_format_reads_as_documented() {
    let text = "nota setup 1\n\
                listen both\n\
                system default\n\
                microphone device alsa_input.usb-Seiren_Mini\n\
                later something a later version adds\n";
    assert_eq!(
        decode(text.as_bytes()),
        Ok(Remembered {
            listen: Listen::Both,
            system: Input::Default,
            microphone: Input::Device("alsa_input.usb-Seiren_Mini".to_owned()),
            subject: None,
            decider: Decider::Local,
        })
    );
}

/// A line that's missing is the default: the system audio on the default
/// devices.
#[test]
fn a_missing_line_is_the_default() {
    assert_eq!(
        decode(b"nota setup 1\n"),
        Ok(Remembered {
            listen: Listen::System,
            system: Input::Default,
            microphone: Input::Default,
            subject: None,
            decider: Decider::Local,
        })
    );
}

/// A file that's wrong in any way is refused, not half read.
#[test]
fn a_file_that_is_wrong_is_refused() {
    for text in [
        "",
        "nota setup 2\n",
        "nota setup 1\nlisten everything\n",
        "nota setup 1\nlisten both\nlisten both\n",
        "nota setup 1\nsystem device\n",
        "nota setup 1\nsystem device \\x\n",
        "nota setup 1\nmicrophone pinned mic\n",
    ] {
        assert!(decode(text.as_bytes()).is_err(), "{text:?}");
    }
}

/// A device named like the old display names stays a device: the choice
/// is kept, not a name to guess from.
#[test]
fn a_device_named_mic_is_not_the_default() {
    let remembered = Remembered {
        listen: Listen::Microphone,
        system: Input::Device("system audio".to_owned()),
        microphone: Input::Device("mic".to_owned()),
        ..Remembered::both()
    };
    let fs = FakeFs::with_dirs([DIR]);
    write(&fs, dir(), &remembered).unwrap();
    assert_eq!(read(&fs, dir()).unwrap(), Some(remembered));
}

/// Nothing there is none, a newer write replaces an older, and a file
/// that can't be read is an error, not none.
#[test]
fn a_file_is_read_back_after_the_last_write() {
    let fs = FakeFs::with_dirs([DIR]);
    assert_eq!(read(&fs, dir()).unwrap(), None);
    let mut remembered = Remembered::both();
    write(&fs, dir(), &remembered).unwrap();
    remembered.listen = Listen::System;
    write(&fs, dir(), &remembered).unwrap();
    assert_eq!(read(&fs, dir()).unwrap(), Some(remembered));
    fs.fail_on(
        &dir().join(FILE),
        Fault::Read,
        io::ErrorKind::PermissionDenied,
    );
    assert!(read(&fs, dir()).is_err());
}

/// A file longer than any nota writes is taken as none.
#[test]
fn a_file_longer_than_any_nota_writes_is_taken_as_none() {
    let fs = FakeFs::with_dirs([DIR]);
    let mut file = fs.create(&dir().join(FILE)).unwrap();
    let mut text = format!("{HEADER}\nsystem device ");
    text.push_str(&"a".repeat(MAX_LEN));
    file.write_all(text.as_bytes()).unwrap();
    drop(file);
    assert_eq!(read(&fs, dir()).unwrap(), None);
}

/// A source not listened to has no track.
#[test]
fn only_the_sources_listened_to_have_tracks() {
    let remembered = |listen| Remembered {
        listen,
        system: Input::Device("speakers".to_owned()),
        microphone: Input::Device("usb-mic".to_owned()),
        ..Remembered::both()
    };
    let tracks = |listen| {
        let setup = remembered(listen).setup("T".to_owned());
        (setup.mic, setup.system)
    };
    let (mic, system) = (
        Some(Input::Device("usb-mic".to_owned())),
        Some(Input::Device("speakers".to_owned())),
    );
    assert_eq!(tracks(Listen::System), (None, system.clone()));
    assert_eq!(tracks(Listen::Microphone), (mic.clone(), None));
    assert_eq!(tracks(Listen::Both), (mic, system));
}

/// The subject and decider read as the module's docs show them: a pack
/// as a session's choice names it, or none.
#[test]
fn the_subject_and_decider_read_as_documented() {
    let digest = "3f".repeat(32);
    let text = format!(
        "nota setup 1\n\
         subject pack {digest} pharmacy 2026.11\n\
         decider claude\n"
    );
    let read = decode(text.as_bytes()).unwrap();
    let Some(Subject::Packs(packs)) = &read.subject else {
        panic!("{read:?}")
    };
    let [pack] = &packs[..] else {
        panic!("{packs:?}")
    };
    assert_eq!(
        (pack.name.as_str(), pack.version.as_str()),
        ("pharmacy", "2026.11")
    );
    assert_eq!(read.decider, Decider::Claude);
    let none = decode(b"nota setup 1\nsubject none\n").unwrap();
    assert_eq!(none.subject, Some(Subject::None));
    for bad in [
        "nota setup 1\nsubject chemistry\n",
        "nota setup 1\nsubject pack 12 a b\n",
        "nota setup 1\ndecider gemini\n",
        "nota setup 1\ndecider local\ndecider codex\n",
    ] {
        assert!(decode(bad.as_bytes()).is_err(), "{bad:?}");
    }
}

/// What a session keeps of the remembered choice is its pack, if it chose
/// one, and its decider.
#[test]
fn the_session_keeps_the_remembered_pack_and_decider() {
    let pack = parse_pack(&format!("{} pharmacy 1", "3f".repeat(32))).unwrap();
    let chose = |subject| Remembered {
        subject,
        decider: Decider::Codex,
        ..Remembered::both()
    };
    let choice = chose(Some(Subject::Packs(vec![pack.clone()]))).choice();
    assert_eq!(
        choice,
        SessionChoice {
            packs: vec![pack],
            decider: Decider::Codex,
            endpoint: None,
        }
    );
    for subject in [Some(Subject::None), None] {
        assert_eq!(chose(subject).choice().packs, []);
    }
}

/// The default decider is none until `d` keeps one, then the last kept;
/// a file that doesn't parse is none, and one that can't be read an
/// error.
#[test]
fn the_default_decider_is_the_last_kept() {
    let fs = FakeFs::with_dirs([DIR]);
    assert_eq!(read_default(&fs, dir()).unwrap(), None);
    write_default(&fs, dir(), Decider::Claude).unwrap();
    write_default(&fs, dir(), Decider::Codex).unwrap();
    assert_eq!(read_default(&fs, dir()).unwrap(), Some(Decider::Codex));
    // It's its own file: the last choice doesn't touch it.
    write(&fs, dir(), &Remembered::both()).unwrap();
    assert_eq!(read_default(&fs, dir()).unwrap(), Some(Decider::Codex));
    for bad in [
        "",
        "nota engines 2\ndecider claude\n",
        "nota engines 1\n",
        "nota engines 1\ndecider x\n",
    ] {
        assert!(decode_default(bad.as_bytes()).is_err(), "{bad:?}");
    }
    fs.fail_on(
        &dir().join(DEFAULT_FILE),
        Fault::Read,
        io::ErrorKind::PermissionDenied,
    );
    assert!(read_default(&fs, dir()).is_err());
}

/// A pack line as a session's choice writes it, for `digest` (two hex
/// digits, repeated) and `name`, version 1.
fn pack_line(digest: &str, name: &str) -> String {
    format!("pack {} {name} 1", digest.repeat(32))
}

/// Several packs read back in order, the first from the `subject` line and
/// the rest from `also` lines, and the session keeps every one with its
/// version.
#[test]
fn several_packs_read_in_order_and_the_session_keeps_them_all() {
    let text = format!(
        "nota setup 1\nsubject {}\nalso {}\nalso {}\n",
        pack_line("3f", "pharmacy"),
        pack_line("8a", "chemistry"),
        pack_line("01", "law"),
    );
    let read = decode(text.as_bytes()).unwrap();
    let packs = read.choice().packs;
    let named: Vec<_> = packs
        .iter()
        .map(|p| (p.name.as_str(), p.version.as_str()))
        .collect();
    assert_eq!(named, [("pharmacy", "1"), ("chemistry", "1"), ("law", "1")]);
    // Written again, the first pack is on the `subject` line, which a
    // version that knows one pack reads, and the rest follow in order.
    let lines = encode(&read);
    let lines: Vec<&str> = lines.lines().filter(|l| !l.starts_with("listen")).collect();
    assert_eq!(&lines[3..6], text.lines().skip(1).collect::<Vec<_>>());
}

/// `also` lines need a subject of packs before them in meaning, name each
/// pack once, and name a pack.
#[test]
fn also_lines_that_make_no_sense_are_refused() {
    let pharmacy = pack_line("3f", "pharmacy");
    let chemistry = pack_line("8a", "chemistry");
    for bad in [
        format!("nota setup 1\nalso {chemistry}\n"),
        format!("nota setup 1\nsubject none\nalso {chemistry}\n"),
        format!("nota setup 1\nsubject {pharmacy}\nalso {pharmacy}\n"),
        format!("nota setup 1\nsubject {pharmacy}\nalso {chemistry}\nalso {chemistry}\n"),
        format!("nota setup 1\nsubject {pharmacy}\nalso none\n"),
    ] {
        assert!(decode(bad.as_bytes()).is_err(), "{bad:?}");
    }
}

/// A file naming more packs than a session may have is refused, rather
/// than read without bound.
#[test]
fn too_many_packs_are_refused() {
    let mut text = format!("nota setup 1\nsubject {}\n", pack_line("00", "p0"));
    for at in 1..MAX_PACKS {
        let _ = writeln!(text, "also pack {at:064x} p{at} 1");
    }
    assert_eq!(
        decode(text.as_bytes()).unwrap().choice().packs.len(),
        MAX_PACKS
    );
    let _ = writeln!(text, "also pack {MAX_PACKS:064x} last 1");
    assert_eq!(
        decode(text.as_bytes()),
        Err(format!("more than {MAX_PACKS} packs"))
    );
}

/// The most packs, each with the longest name and version in the widest
/// characters, are remembered and read back whole.
#[test]
fn the_largest_subject_reads_back() {
    let longest = "𝄞".repeat(nota_store::packs::MAX_TEXT);
    // Names differ, as no name comes twice, in their first characters.
    let name = |n: usize| format!("{n:03}{}", "𝄞".repeat(nota_store::packs::MAX_TEXT - 3));
    let packs = (0..MAX_PACKS)
        .map(|n| parse_pack(&format!("{n:064x} {} {longest}", name(n))).unwrap())
        .collect();
    let remembered = Remembered {
        subject: Some(Subject::Packs(packs)),
        ..Remembered::both()
    };
    let fs = FakeFs::with_dirs([DIR]);
    write(&fs, dir(), &remembered).unwrap();
    assert_eq!(read(&fs, dir()).unwrap(), Some(remembered));
}

/// A subject made from packs keeps one version of each pack, the first
/// chosen, since a session uses one version of a pack.
#[test]
fn a_subject_keeps_one_version_of_each_pack() {
    let pack = |digest: &str, version: &str| {
        parse_pack(&format!("{} pharmacy {version}", digest.repeat(32))).unwrap()
    };
    let law = parse_pack(&format!("{} law 1", "01".repeat(32))).unwrap();
    let subject = Subject::of(vec![pack("3f", "1"), law.clone(), pack("8a", "2")]);
    assert_eq!(subject, Subject::Packs(vec![pack("3f", "1"), law]));
    assert_eq!(Subject::of(Vec::new()), Subject::None);
    let text = format!(
        "nota setup 1\nsubject pack {} pharmacy 1\nalso pack {} pharmacy 2\n",
        "3f".repeat(32),
        "8a".repeat(32)
    );
    assert_eq!(
        decode(text.as_bytes()),
        Err("pack pharmacy twice".to_owned())
    );
}

/// The longest file read, written out: 16 KiB for the few lines, and one
/// line for each of [`MAX_PACKS`] packs, at most 1683 bytes each. A
/// literal, so a limit computed wrongly can't move the test with it.
const LIMIT: usize = 16 * 1024 + 256 * 1683;

/// `head`, then a line this version doesn't know, padded so the whole is
/// `len` bytes.
fn padded(head: &str, len: usize) -> Vec<u8> {
    let mut text = format!("{head}later ");
    text.push_str(&"a".repeat(len - text.len() - 1));
    text.push('\n');
    text.into_bytes()
}

/// A data directory holding `bytes` at `name`.
fn holding(name: &str, bytes: &[u8]) -> FakeFs {
    let fs = FakeFs::with_dirs([DIR]);
    let mut file = fs.create(&dir().join(name)).unwrap();
    file.write_all(bytes).unwrap();
    drop(file);
    fs
}

/// A last choice exactly as long as the limit is read; a byte more is
/// taken as none.
#[test]
fn a_choice_file_at_the_limit_is_read_and_one_byte_more_is_not() {
    let head = "nota setup 1\nlisten microphone\n";
    // Exactly at the limit: any shorter limit refuses it.
    let fs = holding(FILE, &padded(head, LIMIT));
    assert_eq!(
        read(&fs, dir()).unwrap(),
        Some(Remembered {
            listen: Listen::Microphone,
            ..Remembered::both()
        })
    );
    let fs = holding(FILE, &padded(head, LIMIT + 1));
    assert_eq!(read(&fs, dir()).unwrap(), None);
}

/// A default decider's file exactly as long as the limit is read; a byte
/// more is taken as none, so the local decider stands in.
#[test]
fn a_default_file_at_the_limit_is_read_and_one_byte_more_is_not() {
    let head = "nota engines 1\ndecider codex\n";
    // Exactly at the limit: a limit one byte short refuses it.
    let fs = holding(DEFAULT_FILE, &padded(head, LIMIT));
    assert_eq!(read_default(&fs, dir()).unwrap(), Some(Decider::Codex));
    let fs = holding(DEFAULT_FILE, &padded(head, LIMIT + 1));
    assert_eq!(read_default(&fs, dir()).unwrap(), None);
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
        &dir().join(partial_name(FILE)),
        Fault::Remove,
        io::ErrorKind::PermissionDenied,
    );
    let err = write(&fs, dir(), &Remembered::both()).unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::PermissionDenied);
    assert_eq!(read(&fs, dir()).unwrap(), None);
}

/// A write is made under a name of this process's own, which a write that
/// failed at the rename leaves behind.
#[test]
fn a_write_is_made_under_this_process_s_own_partial_name() {
    let fs = FakeFs::with_dirs([DIR]);
    // The rename fails, so the partial file stays where a test can see
    // its name.
    fs.fail_on(&dir().join(FILE), Fault::Rename, io::ErrorKind::Other);
    assert!(write(&fs, dir(), &Remembered::both()).is_err());
    let partial = format!("setup.txt.{}.partial", std::process::id());
    assert_eq!(fs.paths(), [dir().join(partial)]);
}

/// A device line naming no device, only the word and its space, is
/// refused rather than read as a device with an empty name.
#[test]
fn a_device_with_an_empty_name_is_refused() {
    assert_eq!(
        decode(b"nota setup 1\nsystem device \n"),
        Err("not an input: \"device \"".to_owned())
    );
}
