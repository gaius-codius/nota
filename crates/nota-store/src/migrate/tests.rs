use std::path::Path;

use nota_core::decide::Probability;
use nota_core::{
    Drift, EpochAnchor, EpochId, SampleIndex, SampleRate, SessionId, SessionTime, TrackId,
};
use rusqlite::params;

use super::*;
use crate::packs::{Manifest, PackKind, Review, Source, TermRow};
use crate::test_dir::TestDir;
use crate::tests::{new_session, raw, refused, row};
use crate::vocabulary::RecordedPack;
use crate::{JobKind, JobState, Pack, SegmentRow, SessionState};

/// A per-session store at `path`, as M1 made one, holding `rows`.
fn per_session_store(path: &Path, rows: &[SegmentRow]) {
    let conn = raw(path);
    let mode: String = conn
        .query_row("PRAGMA journal_mode = WAL", [], |r| r.get(0))
        .unwrap();
    assert_eq!(mode, "wal");
    conn.execute_batch(schema::V1).unwrap();
    conn.pragma_update(None, "user_version", 1).unwrap();
    for r in rows {
        conn.execute(
            "INSERT INTO segment VALUES (?1, ?2, ?3, ?4, ?5)",
            params![
                r.track().get(),
                r.epoch().get(),
                i64::try_from(r.range().start().get()).unwrap(),
                i64::try_from(r.range().end().get()).unwrap(),
                r.sha256().as_bytes().as_slice()
            ],
        )
        .unwrap();
    }
}

#[test]
fn a_new_file_gets_the_current_schema() {
    let dir = TestDir::new("fresh");
    let store = Store::open(&dir.db()).unwrap();
    assert_eq!(store.pragma_text("user_version"), VERSION.to_string());
    assert_eq!(STEPS.len(), 20);
    assert_eq!(STEPS.len(), usize::try_from(VERSION - FIRST + 1).unwrap());
    // Opening again changes nothing.
    drop(store);
    let again = Store::open(&dir.db()).unwrap();
    assert_eq!(again.pragma_text("user_version"), VERSION.to_string());
}

#[test]
fn unknown_versions_are_refused_and_left_alone() {
    for version in [VERSION + 1, VERSION + 2, -1] {
        let dir = TestDir::new(&format!("version{version}"));
        raw(&dir.db())
            .pragma_update(None, "user_version", version)
            .unwrap();
        assert!(
            matches!(Store::open(&dir.db()), Err(StoreError::UnknownSchema(v)) if v == version),
            "{version}"
        );
        let found: i64 = raw(&dir.db())
            .query_row("PRAGMA user_version", [], |r| r.get(0))
            .unwrap();
        assert_eq!(found, version);
        // Not even switched to a write-ahead log.
        let mode: String = raw(&dir.db())
            .query_row("PRAGMA journal_mode", [], |r| r.get(0))
            .unwrap();
        assert_eq!(mode, "delete");
    }
}

#[test]
fn a_file_with_tables_but_no_version_is_refused() {
    let dir = TestDir::new("foreign");
    raw(&dir.db())
        .execute_batch("CREATE TABLE notes (body TEXT)")
        .unwrap();
    assert!(matches!(
        Store::open(&dir.db()),
        Err(StoreError::UnknownSchema(0))
    ));
}

#[test]
fn a_per_session_store_is_not_opened_as_the_library() {
    let dir = TestDir::new("notlibrary");
    let path = dir.0.join("nota.db");
    per_session_store(&path, &[row(0, 0, 0, 480, 1)]);
    assert!(matches!(
        Store::open(&path),
        Err(StoreError::PerSessionStore)
    ));
    // And it's left as it was.
    assert_eq!(
        read_per_session(SessionId::new(1), &path).unwrap(),
        [row(0, 0, 0, 480, 1)]
    );
}

#[test]
fn adopting_imports_a_per_session_store_once() {
    let dir = TestDir::new("import");
    let old = dir.0.join("nota.db");
    let rows = [
        row(0, 0, 0, 480, 1),
        row(0, 1, 480, 960, 2),
        row(1, 0, 0, 480, 3),
    ];
    per_session_store(&old, &rows);
    let mut store = Store::open(&dir.db()).unwrap();
    let three = SessionId::new(3);
    assert_eq!(
        store
            .adopt_session(&NewSession::bare(three), Some(&old))
            .unwrap(),
        Adopted::Imported(3)
    );
    assert_eq!(store.segments(three).unwrap(), rows);
    let session = store.session(three).unwrap().unwrap();
    assert_eq!(session.state, SessionState::Stopped);
    assert_eq!(session.title, None);

    // Adopted once: a later change to the old store isn't read.
    raw(&old).execute("DELETE FROM segment", []).unwrap();
    assert_eq!(
        store
            .adopt_session(&NewSession::bare(three), Some(&old))
            .unwrap(),
        Adopted::Known
    );
    assert_eq!(store.segments(three).unwrap(), rows);
}

#[test]
fn adopting_a_session_without_a_store_adds_it_empty() {
    let dir = TestDir::new("nostore");
    let mut store = Store::open(&dir.db()).unwrap();
    let id = SessionId::new(4);
    assert_eq!(
        store.adopt_session(&NewSession::bare(id), None).unwrap(),
        Adopted::Added
    );
    assert_eq!(store.segments(id).unwrap(), vec![]);
    assert_eq!(
        store.adopt_session(&NewSession::bare(id), None).unwrap(),
        Adopted::Known
    );
    // A session made by `nota record` is known too.
    store
        .create_session(&new_session(SessionId::new(5)))
        .unwrap();
    assert_eq!(
        store
            .adopt_session(&NewSession::bare(SessionId::new(5)), None)
            .unwrap(),
        Adopted::Known
    );
}

#[test]
fn adopting_keeps_what_the_disk_kept_of_the_session() {
    let dir = TestDir::new("kept");
    let old = dir.0.join("nota.db");
    let rows = [row(0, 0, 0, 480, 1)];
    per_session_store(&old, &rows);
    let mut store = Store::open(&dir.db()).unwrap();
    let kept = new_session(SessionId::new(7));
    assert_eq!(
        store.adopt_session(&kept, Some(&old)).unwrap(),
        Adopted::Imported(1)
    );
    let session = store.session(kept.id).unwrap().unwrap();
    assert_eq!(session.title, kept.title);
    assert_eq!(session.language, kept.language);
    assert_eq!(session.started_at, kept.started_at);
    assert_eq!(session.state, SessionState::Stopped);
    assert_eq!(store.tracks(kept.id).unwrap(), kept.tracks);
    assert_eq!(store.segments(kept.id).unwrap(), rows);

    // Two tracks with one number add nothing.
    let mut twice = new_session(SessionId::new(8));
    twice.tracks[1].track = twice.tracks[0].track;
    assert!(matches!(
        store.adopt_session(&twice, None),
        Err(StoreError::Sqlite(_))
    ));
    assert_eq!(store.session(twice.id).unwrap(), None);
}

#[test]
fn a_store_created_but_never_given_its_schema_imports_nothing() {
    let dir = TestDir::new("empty");
    let old = dir.0.join("nota.db");
    drop(raw(&old));
    let mut store = Store::open(&dir.db()).unwrap();
    assert_eq!(
        store
            .adopt_session(&NewSession::bare(SessionId::new(1)), Some(&old))
            .unwrap(),
        Adopted::Imported(0)
    );
}

#[test]
fn a_bad_per_session_store_adopts_nothing() {
    let dir = TestDir::new("bad");
    let mut store = Store::open(&dir.db()).unwrap();
    let id = SessionId::new(6);

    let wrong_version = dir.0.join("v2.db");
    per_session_store(&wrong_version, &[]);
    raw(&wrong_version)
        .pragma_update(None, "user_version", 2)
        .unwrap();
    assert!(matches!(
        store.adopt_session(&NewSession::bare(id), Some(&wrong_version)),
        Err(StoreError::UnknownSchema(2))
    ));

    let corrupt = dir.0.join("corrupt.db");
    per_session_store(&corrupt, &[row(0, 0, 0, 480, 1)]);
    raw(&corrupt)
        .execute("UPDATE segment SET epoch = -3", [])
        .unwrap();
    assert!(matches!(
        store.adopt_session(&NewSession::bare(id), Some(&corrupt)),
        Err(StoreError::CorruptRow { session, key, why })
            if session == id && key == crate::RowKey { track: 0, start: 0 } && why.contains("epoch")
    ));

    #[cfg(unix)]
    {
        let link = dir.0.join("link.db");
        #[expect(
            clippy::disallowed_methods,
            reason = "test scaffolding: a symlinked store"
        )]
        std::os::unix::fs::symlink(&wrong_version, &link).unwrap();
        assert!(matches!(
            store.adopt_session(&NewSession::bare(id), Some(&link)),
            Err(StoreError::Sqlite(_))
        ));
    }

    let missing = dir.0.join("missing.db");
    assert!(matches!(
        store.adopt_session(&NewSession::bare(id), Some(&missing)),
        Err(StoreError::Sqlite(_))
    ));
    // Opening it didn't create it.
    assert!(std::fs::metadata(&missing).is_err());

    // Nothing was added, so a later try can still import it.
    assert_eq!(store.session(id).unwrap(), None);
    assert_eq!(store.segments(id).unwrap(), vec![]);
}

#[test]
fn imported_sessions_with_the_same_coordinates_coexist() {
    let dir = TestDir::new("twosessions");
    let rows = [row(0, 0, 0, 480, 1), row(1, 0, 0, 480, 2)];
    let other = [row(0, 0, 0, 480, 7), row(1, 0, 0, 480, 8)];
    let (a, b) = (dir.0.join("a.db"), dir.0.join("b.db"));
    per_session_store(&a, &rows);
    per_session_store(&b, &other);
    let mut store = Store::open(&dir.db()).unwrap();
    store
        .adopt_session(&NewSession::bare(SessionId::new(1)), Some(&a))
        .unwrap();
    store
        .adopt_session(&NewSession::bare(SessionId::new(2)), Some(&b))
        .unwrap();
    assert_eq!(store.segments(SessionId::new(1)).unwrap(), rows);
    assert_eq!(store.segments(SessionId::new(2)).unwrap(), other);
}

/// A version 2 library, as M2's first schema made it, with one session.
fn version_2(path: &Path) {
    let conn = raw(path);
    conn.execute_batch(schema::V2).unwrap();
    conn.pragma_update(None, "user_version", 2).unwrap();
    conn.execute(
        "INSERT INTO session (id, title, language, state) VALUES (1, 'old', NULL, 'stopped')",
        [],
    )
    .unwrap();
}

/// Opened as it is, an older library is refused and left at its version,
/// a missing one isn't made, and a current one opens.
#[test]
fn a_library_opened_as_it_is_is_never_made_or_upgraded() {
    let dir = TestDir::new("as-is");
    assert!(
        matches!(Store::open_as_is(&dir.db()), Err(StoreError::Sqlite(_))),
        "a missing library opened"
    );
    assert!(!dir.db().exists());
    version_2(&dir.db());
    assert!(matches!(
        Store::open_as_is(&dir.db()),
        Err(StoreError::NotCurrent(2))
    ));
    let found: i64 = raw(&dir.db())
        .query_row("PRAGMA user_version", [], |r| r.get(0))
        .unwrap();
    assert_eq!(found, 2);
    drop(Store::open(&dir.db()).unwrap());
    let store = Store::open_as_is(&dir.db()).unwrap();
    assert_eq!(store.pragma_text("user_version"), VERSION.to_string());
    assert_eq!(store.pragma_text("foreign_keys"), "1");
}

/// A version 2 library gains `started_at`, null on the sessions it had,
/// and keeps them; new sessions get their start time.
#[test]
fn version_2_upgrades_to_3_keeping_its_sessions() {
    let dir = TestDir::new("v2");
    version_2(&dir.db());
    let mut store = Store::open(&dir.db()).unwrap();
    assert_eq!(store.pragma_text("user_version"), VERSION.to_string());
    let old = store.session(SessionId::new(1)).unwrap().unwrap();
    assert_eq!(old.title.as_deref(), Some("old"));
    assert_eq!(old.state, SessionState::Stopped);
    assert_eq!(old.started_at, None);
    let new = new_session(SessionId::new(2));
    store.create_session(&new).unwrap();
    let read = store.session(SessionId::new(2)).unwrap().unwrap();
    assert!(read.started_at.is_some());
    assert_eq!(read.started_at, new.started_at);
}

/// An upgrade that fails partway changes nothing: the steps that ran are
/// rolled back with it, and the version stays as it was.
#[test]
fn a_failed_upgrade_changes_nothing() {
    // From an empty file: version 2's step runs, then the next fails.
    let dir = TestDir::new("fails-after-a-step");
    let mut conn = raw(&dir.db());
    let failing = [
        schema::V2,
        "ALTER TABLE no_such_table ADD COLUMN x INTEGER;",
    ];
    assert!(matches!(
        upgrade_with(&mut conn, &failing),
        Err(StoreError::Sqlite(_))
    ));
    let tables: i64 = conn
        .query_row("SELECT count(*) FROM sqlite_schema", [], |r| r.get(0))
        .unwrap();
    assert_eq!(tables, 0, "version 2's tables survived the failed upgrade");
    let version: i64 = conn
        .query_row("PRAGMA user_version", [], |r| r.get(0))
        .unwrap();
    assert_eq!(version, 0);

    // From version 2: the real step fails, and the file keeps what it held.
    let dir = TestDir::new("v2-fails");
    version_2(&dir.db());
    // A column of that name already there makes the V3 step fail.
    raw(&dir.db())
        .execute_batch("ALTER TABLE session ADD COLUMN started_at TEXT;")
        .unwrap();
    assert!(matches!(Store::open(&dir.db()), Err(StoreError::Sqlite(_))));
    let conn = raw(&dir.db());
    let version: i64 = conn
        .query_row("PRAGMA user_version", [], |r| r.get(0))
        .unwrap();
    assert_eq!(version, 2);
    let title: String = conn
        .query_row("SELECT title FROM session WHERE id = 1", [], |r| r.get(0))
        .unwrap();
    assert_eq!(title, "old");
}

/// A start time before 1970 can't be stored, and one that's there anyway
/// (written by something else) is refused on reading, not misread.
#[test]
fn a_start_before_1970_is_refused() {
    let dir = TestDir::new("v3-negative");
    let mut store = Store::open(&dir.db()).unwrap();
    store
        .create_session(&new_session(SessionId::new(1)))
        .unwrap();
    let conn = raw(&dir.db());
    assert!(
        conn.execute("UPDATE session SET started_at = -1 WHERE id = 1", [])
            .is_err()
    );
    conn.execute_batch("PRAGMA ignore_check_constraints = ON;")
        .unwrap();
    conn.execute("UPDATE session SET started_at = -1 WHERE id = 1", [])
        .unwrap();
    drop(conn);
    assert!(matches!(
        store.session(SessionId::new(1)),
        Err(StoreError::Corrupt(_))
    ));
}

/// A version 3 library gains the triggers that keep heard text
/// append-only, and keeps the text it had.
#[test]
fn version_3_upgrades_to_4_and_its_heard_text_becomes_append_only() {
    let dir = TestDir::new("v3");
    {
        let conn = raw(&dir.db());
        conn.execute_batch(schema::V2).unwrap();
        conn.execute_batch(schema::V3).unwrap();
        conn.pragma_update(None, "user_version", 3).unwrap();
        conn.execute_batch(
            "INSERT INTO session (id, state) VALUES (1, 'stopped');
             INSERT INTO utterance (id, session_id, track, start_ns, end_ns, text, engine, model)
             VALUES (1, 1, 0, 0, 10, 'heard before', 'e', 'm');
             UPDATE utterance SET text = 'still changeable at 3' WHERE id = 1;",
        )
        .unwrap();
    }
    let store = Store::open(&dir.db()).unwrap();
    assert_eq!(store.pragma_text("user_version"), VERSION.to_string());
    let heard = store.utterances(SessionId::new(1)).unwrap();
    assert_eq!(heard[0].heard.utterance.text(), "still changeable at 3");
    drop(store);
    assert!(
        raw(&dir.db())
            .execute("UPDATE utterance SET text = 'changed' WHERE id = 1", [])
            .is_err()
    );
}

/// A version 4 library gains the job queue's columns and the final pass's
/// tables, keeping the jobs it had.
#[test]
fn version_4_upgrades_to_5_keeping_its_jobs() {
    let dir = TestDir::new("v4");
    {
        let conn = raw(&dir.db());
        conn.execute_batch(schema::V2).unwrap();
        conn.execute_batch(schema::V3).unwrap();
        conn.execute_batch(schema::V4).unwrap();
        conn.pragma_update(None, "user_version", 4).unwrap();
        conn.execute_batch(
            "INSERT INTO session (id, state) VALUES (1, 'stopped');
             INSERT INTO job (id, session_id, kind, state) VALUES (1, 1, 'final-pass', 'waiting');",
        )
        .unwrap();
    }
    let mut store = Store::open(&dir.db()).unwrap();
    assert_eq!(store.pragma_text("user_version"), VERSION.to_string());
    let jobs = store.jobs().unwrap();
    assert_eq!(jobs.len(), 1);
    assert_eq!(jobs[0].state, JobState::Waiting(None));
    assert_eq!(jobs[0].progress, crate::Progress::default());
    // Stopped again, it keeps its final pass and gains only the hotword
    // pass and the clean-up it lacked.
    store.finish_recording(SessionId::new(1), None).unwrap();
    let kinds: Vec<JobKind> = store.jobs().unwrap().iter().map(|j| j.kind).collect();
    assert_eq!(
        kinds,
        [JobKind::FinalPass, JobKind::HotwordPass, JobKind::CleanUp]
    );
    assert!(store.final_texts(SessionId::new(1)).unwrap().is_empty());
}

/// A version 5 library keeps its segment rows, with no audio digest, and
/// gains the findings index; new rows can carry a digest.
#[test]
fn version_5_upgrades_keeping_its_rows_without_a_digest() {
    let dir = TestDir::new("v5");
    {
        let conn = raw(&dir.db());
        for step in [schema::V2, schema::V3, schema::V4, schema::V5] {
            conn.execute_batch(step).unwrap();
        }
        conn.pragma_update(None, "user_version", 5).unwrap();
        conn.execute_batch(
            "INSERT INTO session (id, state) VALUES (1, 'stopped');
             INSERT INTO segment (session_id, track, epoch, start_sample, end_sample, sha256)
             VALUES (1, 0, 0, 0, 480, zeroblob(32));",
        )
        .unwrap();
    }
    let mut store = Store::open(&dir.db()).unwrap();
    assert_eq!(store.pragma_text("user_version"), VERSION.to_string());
    let old = row(0, 0, 0, 480, 0);
    assert_eq!(store.segments(SessionId::new(1)).unwrap(), [old]);
    assert_eq!(old.audio(), None);
    let new = row(0, 0, 480, 960, 1).with_audio(crate::AudioDigest::new([2; 32]));
    store.insert_segment(SessionId::new(1), &new).unwrap();
    assert_eq!(store.segments(SessionId::new(1)).unwrap(), [old, new]);
    assert_eq!(store.findings(SessionId::new(1)).unwrap(), []);
}

/// A version 6 library keeps its epoch rows, read as having no drift, and
/// new rows keep theirs.
#[test]
fn version_6_upgrades_to_7_keeping_its_epochs_with_no_drift() {
    let dir = TestDir::new("v6");
    {
        let conn = raw(&dir.db());
        for step in [schema::V2, schema::V3, schema::V4, schema::V5, schema::V6] {
            conn.execute_batch(step).unwrap();
        }
        conn.pragma_update(None, "user_version", 6).unwrap();
        conn.execute_batch(
            "INSERT INTO session (id, state) VALUES (1, 'stopped');
             INSERT INTO epoch (session_id, track, epoch, first_sample, rate, anchor_ns)
             VALUES (1, 0, 0, 0, 16000, 5);",
        )
        .unwrap();
    }
    let mut store = Store::open(&dir.db()).unwrap();
    assert_eq!(store.pragma_text("user_version"), VERSION.to_string());
    let old = EpochAnchor {
        id: EpochId::new(0),
        start: SessionTime::from_nanos(5),
        first_sample: SampleIndex::ZERO,
        rate: SampleRate::SPEECH,
        drift: Drift::ZERO,
    };
    let new = EpochAnchor {
        id: EpochId::new(1),
        start: SessionTime::from_nanos(1_000_000_000),
        first_sample: SampleIndex::new(16_000),
        drift: Drift::from_ppb(-42_000).unwrap(),
        ..old
    };
    store
        .insert_epoch(SessionId::new(1), TrackId::new(0), &new)
        .unwrap();
    assert_eq!(
        store.epochs(SessionId::new(1)).unwrap(),
        [(TrackId::new(0), old), (TrackId::new(0), new)]
    );
}

/// Acceptance: a version 7 library keeps its heard revisions and
/// proposals, readable and closed; a session with final text gets its
/// revision 0 and can be revised, and its final text becomes append-only.
#[test]
fn version_7_upgrades_to_8_keeping_its_heard_revisions_readable() {
    let dir = TestDir::new("v7");
    {
        let conn = crate::tests::library_at(&dir.db(), 7);
        // Session 1 has heard text, revised once, and a proposal on it;
        // session 2 has final text, one chunk with words and one without.
        conn.execute_batch(
            "INSERT INTO session (id, state) VALUES (1, 'stopped'), (2, 'stopped');
             INSERT INTO utterance (id, session_id, track, start_ns, end_ns, text, engine, model)
             VALUES (1, 1, 0, 0, 10, 'hyperprofen', 'e', 'm');
             INSERT INTO revision VALUES (1, 0, NULL), (1, 1, 0);
             INSERT INTO revision_text VALUES (1, 1, 1, 'ibuprofen');
             INSERT INTO proposal (id, session_id, revision, utterance_id, heard, replacement,
                                   source, state)
             VALUES (1, 1, 0, 1, 'hyperprofen', 'ibuprofen', 'term lookup', 'accepted');
             INSERT INTO final_text VALUES (2, 0, 0, 100, 'hyper profen', 'e', 'm');
             INSERT INTO final_word VALUES (2, 0, 0, 0, 'hyper', 0, 50), (2, 0, 0, 1, 'profen', 50, 100);
             INSERT INTO final_text VALUES (2, 0, 100, 200, NULL, 'e', 'm');",
        )
        .unwrap();
    }
    let mut store = Store::open(&dir.db()).unwrap();
    assert_eq!(store.pragma_text("user_version"), VERSION.to_string());
    let one = SessionId::new(1);
    let two = SessionId::new(2);

    // The heard revision reads as it did, and isn't a final-text revision.
    let shown = store
        .heard_revision(one, crate::HeardRevision::HEARD)
        .unwrap();
    assert_eq!(shown[0].text, "hyperprofen");
    let revised = store.heard_revisions(one).unwrap();
    assert_eq!(revised.len(), 2);
    assert_eq!(
        store.heard_revision(one, revised[1]).unwrap()[0].text,
        "ibuprofen"
    );
    assert!(store.revisions(one).unwrap().is_empty());

    // Session 2's final text is its revision 0, and revises.
    assert_eq!(
        store.revisions(two).unwrap(),
        [crate::RevisionNumber::FINAL]
    );
    let fix = crate::Change {
        chunk: crate::ChunkKey {
            track: TrackId::new(0),
            start: SampleIndex::ZERO,
        },
        words: crate::WordSpan::new(0, 1).unwrap(),
        text: "ibuprofen".to_owned(),
    };
    let fixed = store
        .add_revision(two, crate::RevisionNumber::FINAL, &[fix])
        .unwrap();
    let lines = store.revision(two, fixed).unwrap();
    let texts: Vec<_> = lines.iter().map(|l| l.text.as_deref()).collect();
    assert_eq!(texts, [Some("ibuprofen"), None]);
    drop(store);

    let conn = raw(&dir.db());
    let proposal: (String, String) = conn
        .query_row(
            "SELECT heard, state FROM heard_proposal WHERE id = 1",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!(proposal, ("hyperprofen".to_owned(), "accepted".to_owned()));
    for sql in [
        "INSERT INTO heard_revision VALUES (1, 2, 1)",
        "UPDATE heard_revision SET parent = NULL WHERE number = 1",
        "DELETE FROM heard_revision",
        "INSERT INTO heard_revision_text VALUES (1, 0, 1, 'x')",
        "UPDATE heard_revision_text SET text = 'x'",
        "DELETE FROM heard_revision_text",
        "INSERT INTO heard_proposal (session_id, revision, utterance_id, heard, replacement, \
         source, state) VALUES (1, 1, 1, 'a', 'b', 'c', 'pending')",
        "UPDATE heard_proposal SET state = 'rejected'",
        "DELETE FROM heard_proposal",
        // The final text stored before version 8 is a record too.
        "UPDATE final_text SET text = 'changed'",
        "DELETE FROM final_word",
    ] {
        assert!(refused(&conn, sql), "{sql} was allowed");
    }
    // Every row still names rows that are there.
    let broken: i64 = conn
        .query_row("SELECT count(*) FROM pragma_foreign_key_check", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(broken, 0);
}

/// Acceptance: a version 8 library keeps its sessions, revisions and
/// proposals, and gains empty session packs and learned pairs that new
/// rows go into and read back from.
#[test]
fn version_8_upgrades_to_9_with_no_packs_or_pairs() {
    let dir = TestDir::new("v8");
    {
        let conn = crate::tests::library_at(&dir.db(), 8);
        conn.execute_batch(
            "INSERT INTO session (id, state, language) VALUES (1, 'stopped', 'en');
             INSERT INTO final_text VALUES (1, 0, 0, 100, 'hyper profen', 'e', 'm');
             INSERT INTO final_word VALUES (1, 0, 0, 0, 'hyper', 0, 50), (1, 0, 0, 1, 'profen', 50, 100);
             INSERT INTO revision VALUES (1, 0, NULL);
             INSERT INTO proposal (session_id, revision, track, start_sample, first_word, last_word,
                                   heard, replacement, source, pack_version, state)
             VALUES (1, 0, 0, 0, 0, 1, 'hyper profen', 'ibuprofen', 'pharmacy', '2026.11', 'open');",
        )
        .unwrap();
    }
    let mut store = Store::open(&dir.db()).unwrap();
    assert_eq!(store.pragma_text("user_version"), VERSION.to_string());
    let one = SessionId::new(1);
    assert_eq!(
        store.session(one).unwrap().unwrap().state,
        SessionState::Stopped
    );
    assert_eq!(
        store.revisions(one).unwrap(),
        [crate::RevisionNumber::FINAL]
    );
    assert!(store.session_packs(one).unwrap().is_empty());
    assert!(store.learned().unwrap().history().is_empty());

    // The upgraded library takes new rows of both.
    let pharmacy = pharmacy_pack("2026.11").pack_ref();
    store
        .record_session_packs(one, std::slice::from_ref(&pharmacy))
        .unwrap();
    let at = nota_core::WallTime::from_unix_seconds(1_762_765_200).unwrap();
    store
        .learn(
            one,
            "hyper profen",
            "ibuprofen",
            crate::Verdict::Accepted,
            at,
        )
        .unwrap();
    drop(store);
    let store = Store::open(&dir.db()).unwrap();
    assert_eq!(
        store.session_packs(one).unwrap(),
        [RecordedPack::from(&pharmacy)]
    );
    assert_eq!(
        store.learned().unwrap().accepted_for("hyper profen"),
        ["ibuprofen"]
    );
    drop(store);

    // The proposal stored before is as it was, and every row names rows
    // that are there.
    let conn = raw(&dir.db());
    let proposal: (String, String) = conn
        .query_row(
            "SELECT replacement, pack_version FROM proposal_v8",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!(proposal, ("ibuprofen".to_owned(), "2026.11".to_owned()));
    let broken: i64 = conn
        .query_row("SELECT count(*) FROM pragma_foreign_key_check", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(broken, 0);
}

/// A shipped pack `pharmacy` at `version`, with one reviewed term.
fn pharmacy_pack(version: &str) -> Pack {
    let manifest = Manifest {
        name: "pharmacy".to_owned(),
        version: version.to_owned(),
        language: "en".to_owned(),
        kind: PackKind::Shipped,
        sources: vec![Source {
            id: "rxnorm".to_owned(),
            name: "RxNorm".to_owned(),
            licence: "public domain".to_owned(),
            attribution: "From RxNorm.".to_owned(),
            url: None,
        }],
    };
    let term = TermRow {
        term: "amlodipine".to_owned(),
        source: "rxnorm".to_owned(),
        licence: "public domain".to_owned(),
        review: Review::Reviewed,
    };
    Pack::new(manifest, vec![term], vec![]).unwrap()
}

/// Acceptance (#226): a version 9 library keeps the packs its sessions
/// recorded, with no digest, and refuses each as missing when they're
/// read, since no installed build can be shown to be the one used; a pack
/// recorded after the upgrade has its digest, and one without is refused.
#[test]
fn version_9_upgrades_to_10_refusing_packs_recorded_without_a_digest() {
    let dir = TestDir::new("v9");
    {
        let conn = crate::tests::library_at(&dir.db(), 9);
        conn.execute_batch(
            "INSERT INTO session (id, state, language) VALUES (1, 'stopped', 'en'), (2, 'stopped', 'en');
             INSERT INTO session_packs_chosen VALUES (1);
             INSERT INTO session_pack VALUES (1, 0, 'pharmacy', '2026.11');",
        )
        .unwrap();
    }
    let mut store = Store::open(&dir.db()).unwrap();
    assert_eq!(store.pragma_text("user_version"), VERSION.to_string());
    let (one, two) = (SessionId::new(1), SessionId::new(2));
    let old = RecordedPack {
        name: "pharmacy".to_owned(),
        version: "2026.11".to_owned(),
        digest: None,
    };
    assert_eq!(
        store.session_packs(one).unwrap(),
        std::slice::from_ref(&old)
    );
    // With no digest recorded, nothing shows which build the session used:
    // even a pack of the recorded name and version is refused as missing,
    // alone or beside another build.
    let installed = pharmacy_pack("2026.11");
    for packs in [
        vec![installed.clone()],
        vec![pharmacy_pack("2026.12"), installed.clone()],
        vec![],
    ] {
        let err = store.session_terms(one, &packs).unwrap_err();
        assert!(
            matches!(&err, StoreError::PackMissing { pack, .. } if *pack == old),
            "{err:?}"
        );
        // The message says why: not that the pack is gone.
        assert!(
            err.to_string().contains("before packs had digests"),
            "{err}"
        );
    }

    // A session recorded now keeps its pack's digest.
    store
        .record_session_packs(two, &[installed.pack_ref()])
        .unwrap();
    drop(store);
    let store = Store::open(&dir.db()).unwrap();
    assert_eq!(
        store.session_packs(two).unwrap(),
        [RecordedPack::from(&installed.pack_ref())]
    );
    // And its pack is found again in the upgraded library.
    assert_eq!(
        store
            .session_terms(two, std::slice::from_ref(&installed))
            .unwrap()
            .terms,
        installed.offered()
    );
    drop(store);
    let conn = raw(&dir.db());
    assert!(refused(
        &conn,
        "INSERT INTO session_pack (session_id, position, name, version) VALUES (2, 1, 'law', '1')"
    ));
    let broken: i64 = conn
        .query_row("SELECT count(*) FROM pragma_foreign_key_check", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(broken, 0);
}

/// Acceptance (#157): a version 10 library keeps its heard and final
/// words, which read back with their log-probabilities unknown, never
/// zero; words stored after the upgrade keep theirs.
#[test]
fn version_10_upgrades_to_11_with_old_words_unknown() {
    let dir = TestDir::new("v10");
    {
        let conn = crate::tests::library_at(&dir.db(), 10);
        conn.execute_batch(
            "INSERT INTO session (id, state, language) VALUES (1, 'stopped', 'en');
             INSERT INTO utterance (id, session_id, track, start_ns, end_ns, text, engine, model)
             VALUES (1, 1, 0, 0, 10, 'hyper profen', 'e', 'm');
             INSERT INTO word VALUES (1, 0, 'hyper', 0, 5), (1, 1, 'profen', 5, 10);
             INSERT INTO final_text VALUES (1, 0, 0, 100, 'hyper profen', 'e', 'm');
             INSERT INTO final_word VALUES (1, 0, 0, 0, 'hyper', 0, 50), (1, 0, 0, 1, 'profen', 50, 100);
             INSERT INTO final_progress VALUES (1, 0, 100);",
        )
        .unwrap();
    }
    let mut store = Store::open(&dir.db()).unwrap();
    assert_eq!(store.pragma_text("user_version"), VERSION.to_string());
    let one = SessionId::new(1);
    let heard = store.utterances(one).unwrap();
    let live: Vec<_> = heard[0]
        .heard
        .words
        .iter()
        .map(|w| (w.text(), w.log_prob()))
        .collect();
    assert_eq!(live, [("hyper", None), ("profen", None)]);
    let finals = store.final_texts(one).unwrap();
    let final_words: Vec<_> = finals[0]
        .words
        .iter()
        .map(|w| (w.text.as_str(), w.log_prob))
        .collect();
    assert_eq!(final_words, [("hyper", None), ("profen", None)]);

    // A final text stored after the upgrade keeps its words' values.
    let sure = nota_core::LogProb::new(-0.125);
    let later = crate::FinalText {
        track: TrackId::new(0),
        range: nota_core::SampleRange::new(SampleIndex::new(100), SampleIndex::new(200)).unwrap(),
        text: Some("ibuprofen".to_owned()),
        words: vec![crate::FinalWord {
            text: "ibuprofen".to_owned(),
            range: nota_core::SampleRange::new(SampleIndex::new(100), SampleIndex::new(200))
                .unwrap(),
            log_prob: sure,
        }],
        heard_by: crate::HeardBy {
            engine: "e".to_owned(),
            model: "m".to_owned(),
        },
    };
    store
        .add_final_text(one, TrackId::new(0), SampleIndex::new(200), &[later])
        .unwrap();
    let finals = store.final_texts(one).unwrap();
    assert_eq!(finals[1].words[0].log_prob, sure);
    drop(store);

    // The old words hold NULL, not zero, and still can't be changed.
    let conn = raw(&dir.db());
    let nulls: i64 = conn
        .query_row(
            "SELECT (SELECT count(*) FROM word WHERE log_prob IS NULL) \
                  + (SELECT count(*) FROM final_word WHERE log_prob IS NULL)",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(nulls, 4);
    for sql in [
        "UPDATE word SET log_prob = -1.0",
        "UPDATE final_word SET log_prob = -1.0",
    ] {
        assert!(refused(&conn, sql), "{sql} was allowed");
    }
}

/// Acceptance (#159): a version 11 library keeps its sessions, jobs and
/// final text; its V8 `proposal` table, kept closed with its rows as
/// `proposal_v8`, gives way to clean-up's,
/// which then takes proposals on the old final text; the session already
/// stopped keeps only its final pass (sessions stopped before the upgrade
/// get no clean-up job), and one stopped after it gets both jobs.
#[test]
fn version_11_upgrades_to_12_with_clean_up_proposals() {
    let dir = TestDir::new("v11");
    {
        let conn = crate::tests::library_at(&dir.db(), 11);
        conn.execute_batch(
            "INSERT INTO session (id, state, language) VALUES (1, 'stopped', 'en'), \
                 (2, 'recording', 'en');
             INSERT INTO job (session_id, kind, state) VALUES (1, 'final-pass', 'done');
             INSERT INTO final_text VALUES (1, 0, 0, 100, 'amylo diping', 'e', 'm');
             INSERT INTO revision VALUES (1, 0, NULL);
             INSERT INTO final_word VALUES (1, 0, 0, 0, 'amylo', 0, 50, -0.5), \
                 (1, 0, 0, 1, 'diping', 50, 100, NULL);
             INSERT INTO final_progress VALUES (1, 0, 100);
             INSERT INTO proposal (session_id, revision, track, start_sample, first_word, last_word,
                                   heard, replacement, source, pack_version, state)
             VALUES (1, 0, 0, 0, 0, 1, 'amylo diping', 'amlodipine', 'pharmacy', '1', 'open');",
        )
        .unwrap();
    }
    let mut store = Store::open(&dir.db()).unwrap();
    assert_eq!(store.pragma_text("user_version"), VERSION.to_string());
    let (one, two) = (SessionId::new(1), SessionId::new(2));
    let kinds = |store: &Store, session| -> Vec<(JobKind, JobState)> {
        store
            .session_jobs(session)
            .unwrap()
            .into_iter()
            .map(|job| (job.kind, job.state))
            .collect()
    };
    assert_eq!(kinds(&store, one), [(JobKind::FinalPass, JobState::Done)]);
    store.finish_recording(two, None).unwrap();
    assert_eq!(
        kinds(&store, two),
        [
            (JobKind::FinalPass, JobState::Waiting(None)),
            (JobKind::HotwordPass, JobState::Waiting(None)),
            (JobKind::CleanUp, JobState::Waiting(None))
        ]
    );
    assert_eq!(store.proposals(one).unwrap(), []);
    // A proposal on the old final text goes in, naming its words.
    let chunk = crate::ChunkKey {
        track: TrackId::new(0),
        start: SampleIndex::new(0),
    };
    let words = crate::WordSpan::new(0, 1).unwrap();
    let new = crate::NewProposal {
        proposed: crate::Proposed {
            chunk,
            words,
            offered: words,
            heard: "amylo diping".to_owned(),
            term: "amlodipine".to_owned(),
            replacement: "amlodipine".to_owned(),
            origin: crate::Origin::Learned,
            found: crate::Found::Alias,
            decided_by: crate::DecidedBy {
                name: "llama-server".to_owned(),
                model: "qwen".to_owned(),
                place: nota_core::decide::Place::Local,
            },
            log_prob: nota_core::LogProb::new(-0.5),
            thresholds: "similarity=0.6".to_owned(),
        },
        decided: crate::Decided::No { yes: None },
    };
    store
        .add_proposals(one, std::slice::from_ref(&new))
        .unwrap();
    let read = store.proposals(one).unwrap();
    assert_eq!(read[0].proposed, new.proposed);
    drop(store);
    let conn = raw(&dir.db());
    // The new table's foreign keys hold, and its rows can't be removed.
    let broken: i64 = conn
        .query_row("SELECT count(*) FROM pragma_foreign_key_check", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(broken, 0);
    assert!(refused(&conn, "DELETE FROM proposal"));
    // V8's row is kept, and its table is closed.
    let kept: String = conn
        .query_row("SELECT replacement FROM proposal_v8", [], |r| r.get(0))
        .unwrap();
    assert_eq!(kept, "amlodipine");
    for sql in [
        "INSERT INTO proposal_v8 SELECT * FROM proposal_v8",
        "UPDATE proposal_v8 SET replacement = 'other'",
        "DELETE FROM proposal_v8",
    ] {
        assert!(refused(&conn, sql), "{sql}");
    }
}

/// Acceptance (#278): a version 12 library's proposals read back as they
/// were, none given up on, and the new column is as closed as the rest of
/// the row; a proposal stored after the upgrade can be given up on.
#[test]
fn version_12_upgrades_to_13_with_nothing_given_up() {
    let dir = TestDir::new("v12");
    {
        let conn = crate::tests::library_at(&dir.db(), 12);
        conn.execute_batch(
            "INSERT INTO session (id, state, language) VALUES (1, 'stopped', 'en');
             INSERT INTO final_text VALUES (1, 0, 0, 100, 'amylo diping', 'e', 'm');
             INSERT INTO revision VALUES (1, 0, NULL);
             INSERT INTO final_word VALUES (1, 0, 0, 0, 'amylo', 0, 50, NULL), \
                 (1, 0, 0, 1, 'diping', 50, 100, NULL);
             INSERT INTO proposal (session_id, revision, track, start_sample, first_word,
                 last_word, offered_first, offered_last, heard, term, replacement, source,
                 matched, decider, decider_model, decider_place, answer, no_answer, outcome,
                 rule, thresholds, log_version)
             VALUES (1, 0, 0, 0, 0, 1, 0, 1, 'amylo diping', 'amlodipine', 'amylo diping',
                 'lookup', 'alias', 'llama-server', 'qwen', 'local', 'none', 'cut short',
                 'rejected', 'no-answer', 'similarity=0.6', 1);",
        )
        .unwrap();
    }
    let mut store = Store::open(&dir.db()).unwrap();
    assert_eq!(store.pragma_text("user_version"), VERSION.to_string());
    let one = SessionId::new(1);
    let decided = |store: &Store| -> Vec<crate::Decided> {
        store
            .proposals(one)
            .unwrap()
            .into_iter()
            .map(|p| p.decided)
            .collect()
    };
    assert_eq!(
        decided(&store),
        [crate::Decided::NoAnswer("cut short".to_owned())]
    );
    // A proposal stored now records that clean-up gave up on it.
    let words = crate::WordSpan::new(0, 0).unwrap();
    let new = crate::NewProposal {
        proposed: crate::Proposed {
            chunk: crate::ChunkKey {
                track: TrackId::new(0),
                start: SampleIndex::new(0),
            },
            words,
            offered: words,
            heard: "amylo".to_owned(),
            term: "amylase".to_owned(),
            replacement: "amylase".to_owned(),
            origin: crate::Origin::Learned,
            found: crate::Found::Alias,
            decided_by: crate::DecidedBy {
                name: "llama-server".to_owned(),
                model: "qwen".to_owned(),
                place: nota_core::decide::Place::Local,
            },
            log_prob: None,
            thresholds: "similarity=0.6".to_owned(),
        },
        decided: crate::Decided::GaveUp("no server".to_owned()),
    };
    store
        .add_proposals(one, std::slice::from_ref(&new))
        .unwrap();
    assert_eq!(
        decided(&store),
        [
            crate::Decided::NoAnswer("cut short".to_owned()),
            crate::Decided::GaveUp("no server".to_owned())
        ]
    );
    drop(store);
    // The old row holds 0, and neither row's value can be changed.
    let conn = raw(&dir.db());
    let given_up: Vec<i64> = conn
        .prepare("SELECT gave_up FROM proposal ORDER BY id")
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    assert_eq!(given_up, [0, 1]);
    for sql in [
        "UPDATE proposal SET gave_up = 1 WHERE gave_up = 0",
        "UPDATE proposal SET gave_up = 0 WHERE gave_up = 1",
    ] {
        assert!(refused(&conn, sql), "{sql} was allowed");
    }
}

/// A proposal from the hotword pass on session 1's chunk at 0, over its
/// first two words.
fn hotword_proposal() -> crate::NewProposal {
    let words = crate::WordSpan::new(0, 1).unwrap();
    crate::NewProposal {
        proposed: crate::Proposed {
            chunk: crate::ChunkKey {
                track: TrackId::new(0),
                start: SampleIndex::new(0),
            },
            words,
            offered: words,
            heard: "amylo diping".to_owned(),
            term: "amlodipine".to_owned(),
            replacement: "Amlodipine".to_owned(),
            origin: crate::Origin::Learned,
            found: crate::Found::Hotword,
            decided_by: crate::DecidedBy {
                name: "llama-server".to_owned(),
                model: "qwen".to_owned(),
                place: nota_core::decide::Place::Local,
            },
            log_prob: nota_core::LogProb::new(-0.5),
            thresholds: "similarity=0.6".to_owned(),
        },
        decided: crate::Decided::No { yes: None },
    }
}

/// A version 13 library keeps its clean-up proposals, what each records
/// and whether clean-up gave up on it, when the proposal table is rebuilt
/// to take the hotword pass's, and the rebuilt table's keys and guards
/// hold.
#[test]
fn version_13_upgrades_to_14_keeping_its_proposals() {
    let dir = TestDir::new("v13");
    {
        let conn = crate::tests::library_at(&dir.db(), 13);
        conn.execute_batch(
            "INSERT INTO session (id, state, language) VALUES (1, 'stopped', 'en');
             INSERT INTO job (session_id, kind, state) VALUES (1, 'final-pass', 'done'), \
                 (1, 'clean-up', 'done');
             INSERT INTO final_text VALUES (1, 0, 0, 100, 'amylo diping', 'e', 'm');
             INSERT INTO revision VALUES (1, 0, NULL);
             INSERT INTO final_word VALUES (1, 0, 0, 0, 'amylo', 0, 50, -0.5), \
                 (1, 0, 0, 1, 'diping', 50, 100, NULL);
             INSERT INTO final_progress VALUES (1, 0, 100);
             INSERT INTO proposal (session_id, revision, track, start_sample, first_word,
                                   last_word, offered_first, offered_last, heard, term,
                                   replacement, source, matched, decider, decider_model,
                                   decider_place, answer, outcome, rule, thresholds,
                                   log_version)
             VALUES (1, 0, 0, 0, 0, 1, 0, 1, 'amylo diping', 'amlodipine', 'amlodipine',
                     'lookup', 'alias', 'llama-server', 'qwen', 'local', 'no', 'rejected',
                     'no', 'similarity=0.6', 1);
             INSERT INTO proposal (session_id, revision, track, start_sample, first_word,
                                   last_word, offered_first, offered_last, heard, term,
                                   replacement, source, matched, decider, decider_model,
                                   decider_place, answer, no_answer, outcome, rule,
                                   thresholds, log_version, gave_up)
             VALUES (1, 0, 0, 0, 0, 0, 0, 0, 'amylo', 'amylase', 'amylase', 'lookup',
                     'alias', 'llama-server', 'qwen', 'local', 'none', 'no server',
                     'rejected', 'no-answer', 'similarity=0.6', 1, 1);",
        )
        .unwrap();
    }
    let mut store = Store::open(&dir.db()).unwrap();
    assert_eq!(store.pragma_text("user_version"), VERSION.to_string());
    let one = SessionId::new(1);
    // The old session gets no hotword pass: its clean-up is done.
    let kinds: Vec<JobKind> = store
        .session_jobs(one)
        .unwrap()
        .iter()
        .map(|j| j.kind)
        .collect();
    assert_eq!(kinds, [JobKind::FinalPass, JobKind::CleanUp]);
    let kept = store.proposals(one).unwrap();
    assert_eq!(kept.len(), 2);
    assert_eq!(kept[0].proposed.found, crate::Found::Alias);
    assert_eq!(kept[0].proposed.term, "amlodipine");
    assert_eq!(
        kept[1].decided,
        crate::Decided::GaveUp("no server".to_owned())
    );
    // A hotword proposal goes in beside it and reads back as one.
    let new = hotword_proposal();
    store
        .add_proposals(one, std::slice::from_ref(&new))
        .unwrap();
    let read = store.proposals(one).unwrap();
    assert_eq!(read.len(), 3);
    assert_eq!(read[2].proposed, new.proposed);
    drop(store);
    let conn = raw(&dir.db());
    let sources: Vec<(String, String, i64)> = conn
        .prepare("SELECT source, matched, gave_up FROM proposal ORDER BY id")
        .unwrap()
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    assert_eq!(
        sources,
        [
            ("lookup".to_owned(), "alias".to_owned(), 0),
            ("lookup".to_owned(), "alias".to_owned(), 1),
            ("hotword".to_owned(), "diff".to_owned(), 0)
        ]
    );
    let broken: i64 = conn
        .query_row("SELECT count(*) FROM pragma_foreign_key_check", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(broken, 0);
    for sql in [
        "DELETE FROM proposal",
        "UPDATE proposal SET source = 'hotword' WHERE source = 'lookup'",
        "UPDATE proposal SET matched = 'diff' WHERE matched = 'alias'",
        "UPDATE proposal SET gave_up = 0 WHERE gave_up = 1",
    ] {
        assert!(refused(&conn, sql), "{sql}");
    }
}

/// A version 14 library gains the left-out tables empty (no session's
/// engine has said anything yet, and one can then say) and its jobs no
/// engine-down runs.
#[test]
fn version_14_upgrades_to_15_with_nothing_left_out_or_counted() {
    let dir = TestDir::new("v14");
    {
        let conn = crate::tests::library_at(&dir.db(), 14);
        conn.execute_batch(
            "INSERT INTO session (id, state, language) VALUES (1, 'stopped', 'en');
             INSERT INTO job (session_id, kind, state, detail, waits_for) \
                 VALUES (1, 'hotword-pass', 'waiting', 'stalled', 'engine');",
        )
        .unwrap();
    }
    let mut store = Store::open(&dir.db()).unwrap();
    assert_eq!(store.pragma_text("user_version"), VERSION.to_string());
    let one = SessionId::new(1);
    // A job from before keeps its state, with no engine-down runs counted.
    let jobs = store.session_jobs(one).unwrap();
    let [job] = &jobs[..] else { panic!("{jobs:?}") };
    assert_eq!(
        (&job.state, job.engine_downs),
        (&JobState::EngineDown("stalled".to_owned()), 0)
    );
    assert_eq!(store.hotword_left_out(one).unwrap(), None);
    let said = crate::hotword_text::LeftOut::new(2, vec!["varicose veins".to_owned()]).unwrap();
    store.set_hotword_left_out(one, &said).unwrap();
    assert_eq!(store.hotword_left_out(one).unwrap(), Some(said));
}

/// Every column of every proposal row in the library at `path`, by id.
fn proposal_rows(path: &Path) -> Vec<Vec<rusqlite::types::Value>> {
    let conn = raw(path);
    let mut stmt = conn.prepare("SELECT * FROM proposal ORDER BY id").unwrap();
    let columns = stmt.column_count();
    stmt.query_map([], |r| (0..columns).map(|i| r.get(i)).collect())
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap()
}

/// `rows`, from [`proposal_rows`] of the library at `path`, with proposal
/// `id`'s outcome read as `outcome`.
fn with_outcome(
    path: &Path,
    mut rows: Vec<Vec<rusqlite::types::Value>>,
    id: i64,
    outcome: &str,
) -> Vec<Vec<rusqlite::types::Value>> {
    let conn = raw(path);
    let column = conn
        .prepare("SELECT * FROM proposal")
        .unwrap()
        .column_index("outcome")
        .unwrap();
    let row = rows
        .iter_mut()
        .find(|r| r[0] == rusqlite::types::Value::Integer(id))
        .unwrap();
    row[column] = rusqlite::types::Value::Text(outcome.to_owned());
    rows
}

/// One proposal row per rule and outcome an old library can hold, as SQL
/// values for [`OLD_COLUMNS`]: a no, a chunk given up on, an applied yes,
/// one covered, refused yeses to rank by every old gate rule, as a card and
/// over the cap, one that changed nothing, a scored match and the hotword
/// pass's.
const OLD_ROWS: &[&str] = &[
    "'lookup', 'alias', NULL, NULL, NULL, NULL, NULL, 'no', NULL, 0, NULL, 'rejected', 'no'",
    "'lookup', 'alias', NULL, NULL, NULL, NULL, NULL, 'none', 'no server', 1, NULL, 'rejected', 'no-answer'",
    "'lookup', 'scored', 0.8, 0.9, 0.5, 0.7, 'usual', 'yes', NULL, 0, 'applied', 'applied', NULL",
    "'lookup', 'alias', NULL, NULL, NULL, NULL, NULL, 'yes', NULL, 0, 'applied', 'rejected', 'covered'",
    "'lookup', 'alias', NULL, NULL, NULL, NULL, NULL, 'yes', NULL, 0, 'dissimilar', 'to-rank', NULL",
    "'lookup', 'alias', NULL, NULL, NULL, NULL, NULL, 'yes', NULL, 0, 'already-changed', 'card', NULL",
    "'hotword', 'diff', NULL, NULL, NULL, NULL, NULL, 'yes', NULL, 0, 'window-elsewhere', 'over-cap', NULL",
    "'lookup', 'alias', NULL, NULL, NULL, NULL, NULL, 'yes', NULL, 0, 'empty-span', 'to-rank', NULL",
    "'lookup', 'alias', NULL, NULL, NULL, NULL, NULL, 'yes', NULL, 0, 'span-not-found', 'to-rank', NULL",
    "'lookup', 'alias', NULL, NULL, NULL, NULL, NULL, 'yes', NULL, 0, 'too-long', 'to-rank', NULL",
    "'lookup', 'alias', NULL, NULL, NULL, NULL, NULL, 'yes', NULL, 0, 'not-offered', 'to-rank', NULL",
    "'lookup', 'alias', NULL, NULL, NULL, NULL, NULL, 'yes', NULL, 0, 'applied', 'rejected', 'no-change'",
];

/// The columns each of [`OLD_ROWS`] gives, after those every row shares.
const OLD_COLUMNS: &str = "source, matched, score, sounds, trigrams, jaro_winkler, bar, answer, \
    no_answer, gave_up, gate, outcome, rule";

/// A library at `version` at `path` with one session's chunk and a
/// proposal row for each rule and outcome an old library can hold.
fn old_library_with_proposals(path: &Path, version: usize) {
    let conn = crate::tests::library_at(path, version);
    conn.execute_batch(
        "INSERT INTO session (id, state, language) VALUES (1, 'stopped', 'en');
         INSERT INTO job (session_id, kind, state) VALUES (1, 'final-pass', 'done'), \
             (1, 'clean-up', 'done');
         INSERT INTO final_text VALUES (1, 0, 0, 100, 'amylo diping', 'e', 'm');
         INSERT INTO revision VALUES (1, 0, NULL);
         INSERT INTO final_word VALUES (1, 0, 0, 0, 'amylo', 0, 50, -0.5), \
             (1, 0, 0, 1, 'diping', 50, 100, NULL);
         INSERT INTO final_progress VALUES (1, 0, 100);",
    )
    .unwrap();
    for row in OLD_ROWS {
        conn.execute_batch(&format!(
            "INSERT INTO proposal (session_id, revision, track, start_sample, first_word,
                                   last_word, offered_first, offered_last, heard, term,
                                   replacement, decider, decider_model, decider_place,
                                   yes_probability, similarity, log_prob, thresholds,
                                   log_version, {OLD_COLUMNS})
             VALUES (1, 0, 0, 0, 0, 1, 0, 1, 'amylo diping', 'amlodipine', 'amlodipine',
                     'llama-server', 'qwen', 'local', 0.7, 0.85, -0.5, 'similarity=0.6', 1,
                     {row});"
        ))
        .unwrap();
    }
    // A term from a pack, and the applied yes (row 3) written by revision
    // 0 and reviewed: the columns no row above sets.
    conn.execute_batch(
        "INSERT INTO proposal (session_id, revision, track, start_sample, first_word, last_word,
                               offered_first, offered_last, heard, term, replacement, source,
                               pack_name, pack_version, pack_digest, matched, decider,
                               decider_model, decider_place, answer, outcome, rule,
                               thresholds, log_version)
         VALUES (1, 0, 0, 0, 0, 1, 0, 1, 'amylo diping', 'amlodipine', 'amlodipine', 'lookup',
                 'terms', '1.0', zeroblob(32), 'alias', 'llama-server', 'qwen', 'local', 'no',
                 'rejected', 'no', 'similarity=0.6', 1);
         UPDATE proposal SET applied_in = 0 WHERE id = 3;
         UPDATE proposal SET review = 'accepted' WHERE id = 3;",
    )
    .unwrap();
}

/// A version 15 library keeps every proposal row exactly as it was, each
/// gate rule and outcome among them, when the proposal table is rebuilt to
/// take the read-twice refusal; one then goes in and reads back, and the
/// rebuilt table's keys and guards hold.
#[test]
fn version_15_upgrades_to_16_keeping_its_proposals_unchanged() {
    let dir = TestDir::new("v15");
    old_library_with_proposals(&dir.db(), 15);
    let before = proposal_rows(&dir.db());
    let mut store = Store::open(&dir.db()).unwrap();
    assert_eq!(store.pragma_text("user_version"), VERSION.to_string());
    // Row 6, a card on the applied row 3's words, is superseded by V17.
    let before = with_outcome(&dir.db(), before, 6, "superseded");
    assert_eq!(proposal_rows(&dir.db()), before);
    // A yes refused for reading twice goes in beside them and reads back.
    let one = SessionId::new(1);
    let mut new = hotword_proposal();
    new.decided = crate::Decided::Refused {
        yes: None,
        rule: crate::Refusal::ReadsTwice,
        similarity: Some(0.8),
    };
    store
        .add_proposals(one, std::slice::from_ref(&new))
        .unwrap();
    let read = store.proposals(one).unwrap();
    assert_eq!(read.len(), before.len() + 1);
    assert_eq!(read[before.len()].decided, new.decided);
    drop(store);
    let conn = raw(&dir.db());
    let broken: i64 = conn
        .query_row("SELECT count(*) FROM pragma_foreign_key_check", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(broken, 0);
    for sql in [
        "DELETE FROM proposal",
        "UPDATE proposal SET gate = 'reads-twice' WHERE gate = 'dissimilar'",
        "UPDATE proposal SET outcome = 'applied' WHERE id = 6",
        "INSERT INTO proposal SELECT * FROM proposal WHERE id = 1",
        "UPDATE proposal SET applied_in = NULL WHERE id = 3",
        "UPDATE proposal SET review = 'rejected' WHERE id = 3",
    ] {
        assert!(refused(&conn, sql), "{sql}");
    }
    let index: i64 = conn
        .query_row(
            "SELECT count(*) FROM sqlite_schema WHERE name = 'proposal_by_session'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(index, 1);
}

/// A version 16 library keeps every proposal row as it was when the
/// proposal table is rebuilt to take a superseded card, but for the
/// unreviewed card on an applied fix's words, which is superseded and kept;
/// a reviewed card on those words, and a card in another chunk, stay
/// cards. The rebuilt table's keys and guards hold, the new move's among
/// them.
#[test]
fn version_16_upgrades_to_17_superseding_cards_on_fixed_words() {
    let dir = TestDir::new("v16");
    old_library_with_proposals(&dir.db(), 16);
    raw(&dir.db())
        .execute_batch(
            "INSERT INTO final_text VALUES (1, 0, 100, 200, 'amylo diping', 'e', 'm');
             INSERT INTO final_word VALUES (1, 0, 100, 0, 'amylo', 100, 150, NULL), \
                 (1, 0, 100, 1, 'diping', 150, 200, NULL);
             CREATE TEMP TABLE copied AS SELECT * FROM proposal WHERE id = 6;
             UPDATE copied SET id = 100, start_sample = 100;
             INSERT INTO proposal SELECT * FROM copied;
             UPDATE copied SET id = 101, start_sample = 0, review = 'accepted';
             INSERT INTO proposal SELECT * FROM copied;",
        )
        .unwrap();
    let before = proposal_rows(&dir.db());
    let store = Store::open(&dir.db()).unwrap();
    assert_eq!(store.pragma_text("user_version"), VERSION.to_string());
    let before = with_outcome(&dir.db(), before, 6, "superseded");
    assert_eq!(proposal_rows(&dir.db()), before);
    let read = store.proposals(SessionId::new(1)).unwrap();
    let outcome = |id: i64| read.iter().find(|p| p.id.get() == id).unwrap().outcome;
    assert_eq!(outcome(6), crate::Outcome::Superseded);
    assert_eq!(outcome(100), crate::Outcome::Card);
    assert_eq!(outcome(101), crate::Outcome::Card);
    drop(store);
    let conn = raw(&dir.db());
    let broken: i64 = conn
        .query_row("SELECT count(*) FROM pragma_foreign_key_check", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(broken, 0);
    for sql in [
        "DELETE FROM proposal",
        "UPDATE proposal SET outcome = 'card' WHERE id = 6",
        "UPDATE proposal SET outcome = 'superseded' WHERE outcome = 'to-rank'",
        "UPDATE proposal SET outcome = 'superseded' WHERE outcome = 'over-cap'",
        "UPDATE proposal SET outcome = 'applied' WHERE id = 6",
        "INSERT INTO proposal SELECT * FROM proposal WHERE id = 1",
        "UPDATE proposal SET applied_in = NULL WHERE id = 3",
        "UPDATE proposal SET review = 'rejected' WHERE id = 3",
    ] {
        assert!(refused(&conn, sql), "{sql}");
    }
    let index: i64 = conn
        .query_row(
            "SELECT count(*) FROM sqlite_schema WHERE name = 'proposal_by_session'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(index, 1);
}

/// A version 17 library keeps every proposal row as it was when the
/// proposal table is rebuilt to take a dropped fix, a fix not yet written
/// among them. The new move is open to that fix alone: an applied fix a
/// revision wrote, a dropped fix, and every other outcome stay where they
/// are. The rebuilt table's keys and guards hold.
#[test]
fn version_17_upgrades_to_18_letting_only_an_unwritten_fix_be_dropped() {
    let dir = TestDir::new("v17");
    old_library_with_proposals(&dir.db(), 17);
    // Row 100: row 3's fix as a run stopped before its end leaves it.
    raw(&dir.db())
        .execute_batch(
            "CREATE TEMP TABLE copied AS SELECT * FROM proposal WHERE id = 3;
             UPDATE copied SET id = 100, applied_in = NULL, review = NULL;
             INSERT INTO proposal SELECT * FROM copied;",
        )
        .unwrap();
    let before = proposal_rows(&dir.db());
    let store = Store::open(&dir.db()).unwrap();
    assert_eq!(store.pragma_text("user_version"), VERSION.to_string());
    assert_eq!(proposal_rows(&dir.db()), before);
    drop(store);
    let conn = raw(&dir.db());
    for sql in [
        "DELETE FROM proposal",
        "UPDATE proposal SET outcome = 'overruled' WHERE id = 3",
        "UPDATE proposal SET outcome = 'doubled' WHERE outcome = 'to-rank'",
        "UPDATE proposal SET outcome = 'overruled' WHERE outcome = 'rejected'",
        "UPDATE proposal SET outcome = 'overruled', applied_in = 0 WHERE id = 100",
        "INSERT INTO proposal SELECT * FROM proposal WHERE id = 1",
    ] {
        assert!(refused(&conn, sql), "{sql}");
    }
    // The one move V18 adds, and then it's settled: never applied again.
    conn.execute("UPDATE proposal SET outcome = 'doubled' WHERE id = 100", [])
        .unwrap();
    for sql in [
        "UPDATE proposal SET outcome = 'applied' WHERE id = 100",
        "UPDATE proposal SET outcome = 'overruled' WHERE id = 100",
    ] {
        assert!(refused(&conn, sql), "{sql}");
    }
    // The table's check, not a trigger, keeps a revision off a dropped fix.
    assert!(
        conn.execute("UPDATE proposal SET applied_in = 0 WHERE id = 100", [])
            .is_err()
    );
    let broken: i64 = conn
        .query_row("SELECT count(*) FROM pragma_foreign_key_check", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(broken, 0);
    let index: i64 = conn
        .query_row(
            "SELECT count(*) FROM sqlite_schema WHERE name = 'proposal_by_session'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(index, 1);
}

/// A version 18 library keeps every proposal row as it was, a dropped fix
/// among them, when the proposal table is rebuilt to take the refusal of a
/// term heard already; one then goes in and reads back, and the rebuilt
/// table's keys and guards hold.
#[test]
fn version_18_upgrades_to_19_keeping_its_proposals_unchanged() {
    let dir = TestDir::new("v18");
    old_library_with_proposals(&dir.db(), 18);
    // Rows 100 and 101: row 3's fix as a run stopped before its end leaves
    // it, and one that a run's end dropped.
    raw(&dir.db())
        .execute_batch(
            "CREATE TEMP TABLE copied AS SELECT * FROM proposal WHERE id = 3;
             UPDATE copied SET id = 100, applied_in = NULL, review = NULL;
             INSERT INTO proposal SELECT * FROM copied;
             UPDATE copied SET id = 101, outcome = 'doubled';
             INSERT INTO proposal SELECT * FROM copied;",
        )
        .unwrap();
    let before = proposal_rows(&dir.db());
    let mut store = Store::open(&dir.db()).unwrap();
    assert_eq!(store.pragma_text("user_version"), VERSION.to_string());
    assert_eq!(proposal_rows(&dir.db()), before);
    let one = SessionId::new(1);
    let mut new = hotword_proposal();
    new.decided = crate::Decided::Refused {
        yes: None,
        rule: crate::Refusal::TermHeard,
        similarity: Some(0.8),
    };
    store
        .add_proposals(one, std::slice::from_ref(&new))
        .unwrap();
    let read = store.proposals(one).unwrap();
    assert_eq!(read.len(), before.len() + 1);
    assert_eq!(read[before.len()].decided, new.decided);
    drop(store);
    let conn = raw(&dir.db());
    let broken: i64 = conn
        .query_row("SELECT count(*) FROM pragma_foreign_key_check", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(broken, 0);
    for sql in [
        "DELETE FROM proposal",
        "UPDATE proposal SET gate = 'term-heard' WHERE gate = 'dissimilar'",
        "UPDATE proposal SET outcome = 'overruled' WHERE id = 3",
        "UPDATE proposal SET outcome = 'applied' WHERE id = 101",
        "INSERT INTO proposal SELECT * FROM proposal WHERE id = 1",
        "UPDATE proposal SET applied_in = NULL WHERE id = 3",
        "UPDATE proposal SET review = 'rejected' WHERE id = 3",
    ] {
        assert!(refused(&conn, sql), "{sql}");
    }
    // The moves an outcome may still make: a yes to rank becomes a card, a
    // card is superseded, and an unwritten fix is dropped.
    for sql in [
        "UPDATE proposal SET outcome = 'card' WHERE outcome = 'to-rank'",
        "UPDATE proposal SET outcome = 'superseded' WHERE outcome = 'card' AND review IS NULL",
        "UPDATE proposal SET outcome = 'overruled' WHERE id = 100",
    ] {
        assert!(conn.execute(sql, []).unwrap() > 0, "{sql}");
    }
    let index: i64 = conn
        .query_row(
            "SELECT count(*) FROM sqlite_schema WHERE name = 'proposal_by_session'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(index, 1);
}

/// A version 19 library keeps every proposal row as it was, a dropped fix
/// and a refusal of a term heard already among them, when the proposal
/// table is rebuilt to take the refusal of a yes on known words; one then
/// goes in and reads back, and the rebuilt table's keys and guards hold.
#[test]
fn version_19_upgrades_to_20_keeping_its_proposals_unchanged() {
    let dir = TestDir::new("v19");
    old_library_with_proposals(&dir.db(), 19);
    // Rows 100 and 101: row 3's fix as a run stopped before its end leaves
    // it, and one that a run's end dropped. Row 102: a yes to rank that the
    // gate refused by the rule version 19 added.
    raw(&dir.db())
        .execute_batch(
            "CREATE TEMP TABLE copied AS SELECT * FROM proposal WHERE id = 3;
             UPDATE copied SET id = 100, applied_in = NULL, review = NULL;
             INSERT INTO proposal SELECT * FROM copied;
             UPDATE copied SET id = 101, outcome = 'doubled';
             INSERT INTO proposal SELECT * FROM copied;
             UPDATE copied SET id = 102, gate = 'term-heard', outcome = 'to-rank';
             INSERT INTO proposal SELECT * FROM copied;",
        )
        .unwrap();
    let before = proposal_rows(&dir.db());
    let mut store = Store::open(&dir.db()).unwrap();
    assert_eq!(store.pragma_text("user_version"), VERSION.to_string());
    assert_eq!(proposal_rows(&dir.db()), before);
    let one = SessionId::new(1);
    let mut new = hotword_proposal();
    new.decided = crate::Decided::Refused {
        yes: None,
        rule: crate::Refusal::KnownWords,
        similarity: Some(0.8),
    };
    store
        .add_proposals(one, std::slice::from_ref(&new))
        .unwrap();
    let read = store.proposals(one).unwrap();
    assert_eq!(read.len(), before.len() + 1);
    assert_eq!(read[before.len()].decided, new.decided);
    drop(store);
    let conn = raw(&dir.db());
    let broken: i64 = conn
        .query_row("SELECT count(*) FROM pragma_foreign_key_check", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(broken, 0);
    for sql in [
        "DELETE FROM proposal",
        "UPDATE proposal SET gate = 'known-words' WHERE gate = 'term-heard'",
        "UPDATE proposal SET outcome = 'overruled' WHERE id = 3",
        "UPDATE proposal SET outcome = 'applied' WHERE id = 101",
        "INSERT INTO proposal SELECT * FROM proposal WHERE id = 1",
        "UPDATE proposal SET applied_in = NULL WHERE id = 3",
        "UPDATE proposal SET review = 'rejected' WHERE id = 3",
    ] {
        assert!(refused(&conn, sql), "{sql}");
    }
    // The moves an outcome may still make: a yes to rank becomes a card, a
    // card is superseded, and an unwritten fix is dropped.
    for sql in [
        "UPDATE proposal SET outcome = 'card' WHERE outcome = 'to-rank'",
        "UPDATE proposal SET outcome = 'superseded' WHERE outcome = 'card' AND review IS NULL",
        "UPDATE proposal SET outcome = 'overruled' WHERE id = 100",
    ] {
        assert!(conn.execute(sql, []).unwrap() > 0, "{sql}");
    }
    let index: i64 = conn
        .query_row(
            "SELECT count(*) FROM sqlite_schema WHERE name = 'proposal_by_session'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(index, 1);
}

/// A version 20 library keeps every proposal row as it was, a dropped fix
/// and a refusal of a yes on known words among them, when the proposal table
/// is rebuilt to take the refusal of an unsure yes; one then goes in and
/// reads back, and the rebuilt table's keys and guards hold.
#[test]
fn version_20_upgrades_to_21_keeping_its_proposals_unchanged() {
    let dir = TestDir::new("v20");
    old_library_with_proposals(&dir.db(), 20);
    // Rows 100 and 101: row 3's fix as a run stopped before its end leaves
    // it, and one that a run's end dropped. Row 102: a yes to rank that the
    // gate refused by the rule version 20 added.
    raw(&dir.db())
        .execute_batch(
            "CREATE TEMP TABLE copied AS SELECT * FROM proposal WHERE id = 3;
             UPDATE copied SET id = 100, applied_in = NULL, review = NULL;
             INSERT INTO proposal SELECT * FROM copied;
             UPDATE copied SET id = 101, outcome = 'doubled';
             INSERT INTO proposal SELECT * FROM copied;
             UPDATE copied SET id = 102, gate = 'known-words', outcome = 'to-rank';
             INSERT INTO proposal SELECT * FROM copied;",
        )
        .unwrap();
    let before = proposal_rows(&dir.db());
    let mut store = Store::open(&dir.db()).unwrap();
    assert_eq!(store.pragma_text("user_version"), VERSION.to_string());
    assert_eq!(proposal_rows(&dir.db()), before);
    let one = SessionId::new(1);
    let mut new = hotword_proposal();
    new.decided = crate::Decided::Refused {
        yes: Probability::new(0.7),
        rule: crate::Refusal::UnsureYes,
        similarity: Some(0.8),
    };
    store
        .add_proposals(one, std::slice::from_ref(&new))
        .unwrap();
    let read = store.proposals(one).unwrap();
    assert_eq!(read.len(), before.len() + 1);
    assert_eq!(read[before.len()].decided, new.decided);
    drop(store);
    let conn = raw(&dir.db());
    let broken: i64 = conn
        .query_row("SELECT count(*) FROM pragma_foreign_key_check", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(broken, 0);
    for sql in [
        "DELETE FROM proposal",
        "UPDATE proposal SET gate = 'unsure-yes' WHERE gate = 'known-words'",
        "UPDATE proposal SET outcome = 'overruled' WHERE id = 3",
        "UPDATE proposal SET outcome = 'applied' WHERE id = 101",
        "INSERT INTO proposal SELECT * FROM proposal WHERE id = 1",
        "UPDATE proposal SET applied_in = NULL WHERE id = 3",
        "UPDATE proposal SET review = 'rejected' WHERE id = 3",
    ] {
        assert!(refused(&conn, sql), "{sql}");
    }
    // The moves an outcome may still make: a yes to rank becomes a card, a
    // card is superseded, and an unwritten fix is dropped.
    for sql in [
        "UPDATE proposal SET outcome = 'card' WHERE outcome = 'to-rank'",
        "UPDATE proposal SET outcome = 'superseded' WHERE outcome = 'card' AND review IS NULL",
        "UPDATE proposal SET outcome = 'overruled' WHERE id = 100",
    ] {
        assert!(conn.execute(sql, []).unwrap() > 0, "{sql}");
    }
    let index: i64 = conn
        .query_row(
            "SELECT count(*) FROM sqlite_schema WHERE name = 'proposal_by_session'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(index, 1);
}
