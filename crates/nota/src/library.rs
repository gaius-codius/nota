//! Where sessions live, on disk and in the library database, and
//! salvaging them at start.
//!
//! Every session has a directory under the data directory,
//! `sessions/<number>/`, holding its audio directory (`audio/`: journals,
//! segments, marks), and a row in the library database
//! (`library.db` in the data directory) with its segment rows. Numbers
//! count up from 1 and are never reused: a new session takes the number
//! after the highest on disk or in the database.
//!
//! **Recording never waits on the database.** A new session's row is
//! added by the publisher, before its first segment row (or by the saver
//! of live text, marks and notes, if that writes first), so a database
//! that can't be opened holds up publishing (the journals stay on disk)
//! and never recording. The session's row is also kept in its directory
//! (`sessions/<number>/session.txt`, see [`kept`]) once its tracks have
//! started. The next start adds any session directory the database doesn't
//! have, with the row kept there if it has one, importing its M1
//! per-session store (`sessions/<number>/nota.db`) if it has one, and
//! salvages it.
//!
//! **Findings.** Each start also checks every row of every session by name
//! (the recorder's integrity scan), so a row whose file is gone is found
//! even with no journals left, and copies each session's findings file
//! into the database's findings index. The file, in the session's audio
//! directory, is the record, and what Home reads, so findings recorded
//! since the start show; the index is as of the last start, for queries
//! across the library.

use std::collections::BTreeMap;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use nota_core::{SampleCount, SampleRate, SessionId, TrackId, WallTime};
use nota_recorder::disk::{BALLAST_LEN, Ballast, DiskWatch, Freed, WatchedStore};
use nota_recorder::fs::{Fs, StdFs};
use nota_recorder::journal::JournalId;
use nota_recorder::segment::{
    Depth, DurableSegment, Published, SegmentLength, SegmentStore, needs_salvage, read_findings,
    salvage_start, scan,
};
use nota_recorder::session::{Recordings, SessionDir, SessionStore};
use nota_store::{NewSession, SegmentRow, SessionState, StoreError, Track, Writer};

/// Names under the data directory, and in a session's directory.
const SESSIONS: &str = "sessions";
/// The library database's file name, which the bench also reads.
pub(crate) const LIBRARY_DB: &str = "library.db";
const AUDIO: &str = "audio";
/// M1's per-session store.
const PER_SESSION_STORE: &str = "nota.db";

/// The sessions under one data directory.
#[derive(Debug, Clone)]
pub(crate) struct Library {
    root: PathBuf,
    db: Writer,
}

/// One session's place on disk.
#[derive(Debug, Clone)]
pub(crate) struct SessionPaths {
    pub(crate) id: SessionId,
    pub(crate) dir: PathBuf,
}

impl SessionPaths {
    /// The session's audio directory.
    pub(crate) fn audio(&self) -> PathBuf {
        self.dir.join(AUDIO)
    }

    /// Keeps `session`, this session's row, in its directory, so it can be
    /// adopted with it if the library database never takes it.
    #[cfg(test)]
    pub(crate) fn keep(&self, session: &NewSession) -> io::Result<()> {
        self.keep_on(&StdFs, session)
    }

    /// Keeps the row through the startup disk watch.
    pub(crate) fn keep_on<S: Fs>(&self, fs: &S, session: &NewSession) -> io::Result<()> {
        kept::write(fs, &self.dir, session)
    }

    /// Where an M1 session kept its own store.
    pub(crate) fn per_session_store(&self) -> PathBuf {
        self.dir.join(PER_SESSION_STORE)
    }
}

/// Where session `id` lives in the data directory `data`, whether or not
/// it's there.
pub(crate) fn session_dir(data: &Path, id: SessionId) -> PathBuf {
    data.join(SESSIONS).join(id.get().to_string())
}

/// What salvage did to one session at start.
#[derive(Debug)]
pub(crate) enum Salvaged {
    /// It had journals left, and salvage published them. Also the journals
    /// it set aside as damaged, under their new names (kept, not deleted).
    Done(SessionId, Vec<PathBuf>),
    /// Salvage ran, but left journals it couldn't publish yet (unreadable,
    /// undeletable, or not set aside; held back by a name their segment
    /// can't use, or by a segment that doesn't match its row); the next
    /// start tries again. Also the journals it set aside as damaged, as in
    /// `Done`.
    Left(SessionId, Vec<PathBuf>, Box<Published>),
    /// Another nota is using it; it's left alone.
    InUse(SessionId),
    /// Salvage failed, or couldn't start because the session couldn't be
    /// added to the library database; the journals are still there for the
    /// next start. Also what salvage did before it failed, such as a
    /// journal whose audio it published but couldn't delete; empty if it
    /// never started.
    Failed(SessionId, String, Box<Published>),
}

/// A session as Home lists it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Listed {
    pub(crate) id: SessionId,
    /// Its title from the library database, or the row kept on disk if
    /// there is no database row available.
    pub(crate) title: Option<String>,
    /// When it started, from the database or the row kept on disk if
    /// there is no database row available.
    pub(crate) started_at: Option<WallTime>,
    /// How much audio its longest track has published, if the library
    /// database could be read.
    pub(crate) recorded: Option<Duration>,
    /// Whether it needs the user, and why.
    pub(crate) needs: Needs,
}

/// Whether a session needs the user.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Needs {
    /// Nothing: its audio is published and its rows match their files.
    Nothing,
    /// Another nota holds it: it's being recorded.
    InUse,
    /// The user must act, for the reason given.
    Attention(String),
}

impl Library {
    /// The sessions under `root`, which is created if it's missing. The
    /// library database isn't opened until it's used.
    pub(crate) fn open(root: &Path) -> io::Result<Self> {
        ensure_dir(&root.join(SESSIONS))?;
        Ok(Self {
            root: root.to_path_buf(),
            db: Writer::new(&root.join(LIBRARY_DB)),
        })
    }

    /// The library's recording lock, on `fs`: held shared by every
    /// recording, and exclusively by a moment playing (see
    /// [`nota_recorder::session::Recordings`]).
    pub(crate) fn recordings_on<S: Fs>(&self, fs: S) -> Recordings<S> {
        Recordings::new(fs, &self.root)
    }

    /// The library database's file.
    pub(crate) fn db_path(&self) -> PathBuf {
        self.root.join(LIBRARY_DB)
    }

    /// The library database.
    pub(crate) const fn db(&self) -> &Writer {
        &self.db
    }

    fn sessions(&self) -> PathBuf {
        self.root.join(SESSIONS)
    }

    /// Where session `id` lives on disk, whether or not it's there.
    pub(crate) fn session(&self, id: SessionId) -> SessionPaths {
        SessionPaths {
            id,
            dir: session_dir(&self.root, id),
        }
    }

    /// Whether a session is being recorded, by this nota or another: its
    /// recording counted in the library's recording lock, from before it
    /// makes its session (see [`Recordings::running`]). A moment playing
    /// isn't a recording, and asking keeps out neither a recording nor a
    /// moment. A lock that can't be read is taken for none running, so
    /// the jobs aren't held up for good by it.
    pub(crate) fn recording(&self) -> bool {
        self.recordings_on(StdFs).running(&[]).unwrap_or(false)
    }

    /// Every session on disk, in number order.
    pub(crate) fn existing(&self) -> io::Result<Vec<SessionPaths>> {
        let mut found: Vec<SessionPaths> = StdFs
            .list(&self.sessions())?
            .into_iter()
            .filter_map(|dir| {
                let name = dir.file_name()?.to_str()?;
                let id: u64 = name.parse().ok()?;
                // Only the name a session is given: not `07` or `+7`.
                if id.to_string() != name {
                    return None;
                }
                Some(SessionPaths {
                    id: SessionId::new(id),
                    dir,
                })
            })
            .collect();
        found.sort_by_key(|s| s.id.get());
        Ok(found)
    }

    /// Adds `session` to the library database if it isn't there, with the
    /// row kept in its directory and its per-session store's rows if it has
    /// them. A session directory that can't be listed, or whose kept row is
    /// there but can't be read, isn't added, so the next start can still
    /// import them. A kept row that doesn't parse never will: the session is
    /// added with its number alone rather than holding up its audio.
    fn adopt<S: Fs + Clone>(
        &self,
        session: &SessionPaths,
        watch: &Arc<DiskWatch<S>>,
    ) -> Result<(), String> {
        // Known already: nothing on disk is read again.
        if self
            .db
            .with(|db| db.session(session.id))
            .map_err(|e| e.to_string())?
            .is_some()
        {
            return Ok(());
        }
        let store = session.per_session_store();
        let there = StdFs
            .list(&session.dir)
            .map_err(|e| format!("listing {}: {e}", session.dir.display()))?;
        let per_session = there.contains(&store).then_some(store.as_path());
        let row = kept::read(&StdFs, &session.dir, session.id)
            .map_err(|e| format!("reading its title and tracks: {e}"))?
            .unwrap_or_else(|| NewSession::bare(session.id));
        self.database(watch, |db| db.adopt_session(&row, per_session))
            .map(|_| ())
            .map_err(|e| e.to_string())
    }

    /// Adds every session on disk to the library database, and salvages
    /// every one left with journals, as after a crash or a stop that
    /// couldn't publish everything. A session the database still says is
    /// recording, which no one is, is marked stopped. A session another
    /// nota holds is left alone, in the database as on disk, and so is one
    /// with nothing in it yet (another nota may have just made it).
    ///
    /// A session that can't be added isn't salvaged (salvage would read no
    /// rows for it): if it has journals, that's reported. The next start
    /// tries again. A database that can't be opened is tried once, not
    /// once for each session.
    pub(crate) fn salvage_all(&self, length: SegmentLength) -> io::Result<Vec<Salvaged>> {
        let watch = startup_watch(&StdFs, &self.root, BALLAST_LEN)?;
        self.salvage_watched(length, &watch)
    }

    /// Salvages through a watch that already holds the startup ballast.
    pub(crate) fn salvage_watched<S: Fs + Clone + 'static>(
        &self,
        length: SegmentLength,
        watch: &Arc<DiskWatch<S>>,
    ) -> io::Result<Vec<Salvaged>> {
        let sessions = self.existing()?;
        if let Err(e) = self.database(watch, |_| Ok(())) {
            return Ok(sessions
                .iter()
                .filter(|s| {
                    needs_salvage(&SessionDir::new(s.id, StdFs, &s.audio())).unwrap_or(false)
                })
                .map(|s| {
                    Salvaged::Failed(
                        s.id,
                        format!("the library database can't be opened: {e}"),
                        Box::default(),
                    )
                })
                .collect());
        }
        Ok(sessions
            .iter()
            .filter_map(|session| self.salvage_one(session, length, watch))
            .collect())
    }

    /// Adds `session` to the library database, salvages it if it has
    /// journals left, checks its rows by name, and indexes its findings.
    /// `None` if there was nothing to report.
    ///
    /// The session is locked first, so a session another nota is
    /// recording is never adopted or marked stopped under it.
    fn salvage_one<S: Fs + Clone + 'static>(
        &self,
        session: &SessionPaths,
        length: SegmentLength,
        watch: &Arc<DiskWatch<S>>,
    ) -> Option<Salvaged> {
        // Nothing in it yet, as `create` leaves it, unless the database
        // holds rows for it: then its files are gone, and the scan says so.
        if is_empty(session) && !self.has_rows(session.id) {
            return None;
        }
        let dir = SessionDir::new(session.id, watch.fs(), &session.audio());
        // An audio directory that can't be listed has nothing to salvage now.
        let journals = needs_salvage(&dir).unwrap_or(false);
        let lock = match dir.lock() {
            Ok(lock) => lock,
            Err(e) => {
                return journals.then(|| match e.kind() {
                    io::ErrorKind::WouldBlock => Salvaged::InUse(session.id),
                    _ => Salvaged::Failed(session.id, e.to_string(), Box::default()),
                });
            }
        };
        if let Err(e) = self.adopt(session, watch) {
            return journals.then(|| {
                Salvaged::Failed(
                    session.id,
                    format!("adding it to the library database: {e}"),
                    Box::default(),
                )
            });
        }
        // No one is recording it: whatever the database says, it stopped.
        // If this fails, the next start tries again.
        let _stopped = self.database(watch, |db| db.stop_recording(session.id));
        let store = WatchedStore::new(self.db.clone(), Arc::clone(watch), &self.db_path());
        let mut bound = SessionStore::new(lock, store);
        let salvaged = journals.then(|| salvage_result(&mut bound, &dir, length, watch));
        self.index_checked(&mut bound, &dir, watch);
        salvaged
    }

    /// Checks rows with no journals too, then copies the findings index.
    fn index_checked<S: Fs + Clone + 'static>(
        &self,
        bound: &mut SessionStore<nota_recorder::disk::WatchedFs<S>, WatchedStore<Writer, S>>,
        dir: &SessionDir<nota_recorder::disk::WatchedFs<S>>,
        watch: &Arc<DiskWatch<S>>,
    ) {
        let _scanned = scan(bound, Depth::Names);
        if let Ok(findings) = read_findings(dir) {
            let _indexed =
                self.database(watch, |db| db.index_findings(dir.id(), &findings.indexed()));
        }
    }

    /// Database writes aren't filesystem operations: note SQLite's full-disk
    /// error and retry once after freeing the ballast.
    fn database<S: Fs + Clone, R>(
        &self,
        watch: &Arc<DiskWatch<S>>,
        mut work: impl FnMut(&mut nota_store::Store) -> Result<R, StoreError>,
    ) -> Result<R, StoreError> {
        let first = self.db.with(|db| work(db));
        if first.as_ref().is_err_and(StoreError::is_disk_full) {
            watch.note_full(Some(&self.db_path()));
            if watch.full().is_some_and(|f| f.ballast == Freed::Freed) {
                return self.db.with(|db| work(db));
            }
        }
        first
    }

    /// Whether the library database holds segment rows for `id`, or can't
    /// say (a row that doesn't parse).
    fn has_rows(&self, id: SessionId) -> bool {
        match self.db.with(|db| db.segments(id)) {
            Ok(rows) => !rows.is_empty(),
            Err(StoreError::CorruptRow { .. }) => true,
            Err(_) => false,
        }
    }

    /// Every session, as Home lists it, in number order: each one in the
    /// library database with its title and the audio its rows hold, and
    /// each one on disk that the database doesn't have (or every one, if
    /// the database can't be read: that's said as each one's attention).
    /// Sessions without a database row use their title and start time
    /// from the row kept on disk, if that row can be read.
    /// Audio is counted at `rate`, the rate every track records at.
    pub(crate) fn listing(&self, rate: SampleRate) -> io::Result<Vec<Listed>> {
        let on_disk = self.existing()?;
        let in_db = self.db.with(|db| {
            db.sessions()?
                .into_iter()
                .map(|session| {
                    // A session with a row that doesn't parse is listed
                    // without its length; its findings file names the row.
                    let rows = match db.segments(session.id) {
                        Ok(rows) => Some(rows),
                        Err(StoreError::CorruptRow { .. }) => None,
                        Err(e) => return Err(e),
                    };
                    Ok((session.id, session.title, session.started_at, rows))
                })
                .collect::<Result<Vec<_>, StoreError>>()
        });
        let mut listed: BTreeMap<u64, Listed> = BTreeMap::new();
        let db_error = match in_db {
            Ok(sessions) => {
                for (id, title, started_at, rows) in sessions {
                    let recorded = rows.as_deref().and_then(|rows| longest_track(rows, rate));
                    listed.insert(
                        id.get(),
                        Listed {
                            id,
                            title,
                            started_at,
                            recorded,
                            needs: Needs::Nothing,
                        },
                    );
                }
                None
            }
            Err(e) => Some(format!("the library database can't be read: {e}")),
        };
        for session in &on_disk {
            // One the database holds is listed whatever its directory has.
            if is_empty(session) && !listed.contains_key(&session.id.get()) {
                continue;
            }
            let needs = match (&db_error, needs(&StdFs, session)) {
                (_, needs @ (Needs::InUse | Needs::Attention(_))) => needs,
                (Some(e), Needs::Nothing) => Needs::Attention(e.clone()),
                (None, Needs::Nothing) => Needs::Nothing,
            };
            listed
                .entry(session.id.get())
                .and_modify(|listed| listed.needs = needs.clone())
                .or_insert_with(|| {
                    let row = kept::read(&StdFs, &session.dir, session.id)
                        .ok()
                        .flatten()
                        .unwrap_or_else(|| NewSession::bare(session.id));
                    Listed {
                        id: session.id,
                        title: row.title,
                        started_at: row.started_at,
                        recorded: None,
                        needs,
                    }
                });
        }
        Ok(listed.into_values().collect())
    }

    /// Makes a new session's directories, numbered after every session on
    /// disk and, if the database can be read, every session in it.
    #[cfg(test)]
    pub(crate) fn create(&self) -> io::Result<SessionPaths> {
        self.create_on(&StdFs)
    }

    /// Makes the new session through the startup disk watch.
    pub(crate) fn create_on<S: Fs>(&self, fs: &S) -> io::Result<SessionPaths> {
        let on_disk = self.existing()?.last().map_or(0, |last| last.id.get());
        // A database that can't be read now could hold a number the disk
        // doesn't show only if a session's directory was deleted by hand:
        // nota doesn't delete sessions yet. Rows bound to such a number are
        // refused (`NewSessionRows`), and its journals stay on disk.
        let in_db = self
            .db
            .with(|db| db.sessions())
            .ok()
            .and_then(|sessions| sessions.last().map(|s| s.id.get()))
            .unwrap_or(0);
        let mut next = on_disk.max(in_db).checked_add(1).ok_or_else(no_number)?;
        // Another nota may take the same number first: try the next.
        for _ in 0..16 {
            let dir = self.sessions().join(next.to_string());
            match fs.create_dir(&dir) {
                Ok(()) => {
                    let paths = SessionPaths {
                        id: SessionId::new(next),
                        dir,
                    };
                    if let Err(e) = (|| {
                        fs.sync_dir(&self.sessions())?;
                        fs.create_dir(&paths.audio())?;
                        fs.sync_dir(&paths.dir)
                    })() {
                        discard_empty(fs, &paths);
                        return Err(e);
                    }
                    return Ok(paths);
                }
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                    next = next.checked_add(1).ok_or_else(no_number)?;
                }
                Err(e) => return Err(e),
            }
        }
        Err(no_number())
    }
}

/// Reports both unfinished publication and files kept for cleanup.
fn salvage_result<S: Fs + Clone + 'static, T: SegmentStore>(
    bound: &mut SessionStore<nota_recorder::disk::WatchedFs<S>, T>,
    dir: &SessionDir<nota_recorder::disk::WatchedFs<S>>,
    length: SegmentLength,
    watch: &DiskWatch<S>,
) -> Salvaged {
    match salvage_start(bound, length, watch) {
        Ok(published) => {
            let aside = published.quarantined().to_vec();
            if needs_salvage(dir).unwrap_or(true) || !published.temps_kept().is_empty() {
                Salvaged::Left(dir.id(), aside, Box::new(published))
            } else {
                Salvaged::Done(dir.id(), aside)
            }
        }
        Err(stopped) => {
            let why = stopped.to_string();
            let (_, done) = stopped.into_parts();
            Salvaged::Failed(dir.id(), why, Box::new(done))
        }
    }
}

/// Holds the existing ballast before startup can write anything, unless
/// a live recording owns it. Shared until the watch starts recording: a
/// recording that starts meanwhile claims it, and it isn't freed.
pub(crate) fn startup_watch<S: Fs + Clone + 'static>(
    fs: &S,
    root: &Path,
    len: u64,
) -> io::Result<Arc<DiskWatch<S>>> {
    let watch = DiskWatch::new(fs.clone());
    // Recovery mustn't spend a live recording's finishing room.
    if recording_elsewhere(fs, root, &[])? {
        return Ok(watch);
    }
    if let Some(ballast) = Ballast::find(fs, root, len)? {
        watch.hold(ballast);
        // Recovery takes a while: look again before freeing it, past the
        // recording this start may have counted by then. A lock that can't
        // be read may hide a recording, so it keeps it.
        let (fs, root) = (fs.clone(), root.to_path_buf());
        watch.share(move |own| recording_elsewhere(&fs, &root, own).unwrap_or(true));
    }
    Ok(watch)
}

/// Whether a recording runs in the library at `root` on `fs`, besides
/// those whose recording-lock entries are in `own`: the directories the
/// caller's [`DiskWatch`] holds itself, its own recording among them. A
/// moment playing and another nota's salvage aren't recordings.
///
/// # Errors
///
/// [`LockUnreadable`], of the kind of its cause, if the lock can't be read.
pub(crate) fn recording_elsewhere<S: Fs + Clone>(
    fs: &S,
    root: &Path,
    own: &[PathBuf],
) -> io::Result<bool> {
    let recordings = Recordings::new(fs.clone(), root);
    recordings.running(own).map_err(|source| {
        let kind = source.kind();
        io::Error::new(
            kind,
            LockUnreadable {
                dir: recordings.dir().to_path_buf(),
                source,
            },
        )
    })
}

/// The library's recording lock couldn't be read, so whether a recording
/// runs isn't known: its directory, and why.
#[derive(Debug)]
pub(crate) struct LockUnreadable {
    /// The lock's directory, for the user to look at.
    dir: PathBuf,
    /// Why it couldn't be read.
    source: io::Error,
}

impl std::fmt::Display for LockUnreadable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "the library's recording lock {} can't be read: {}",
            self.dir.display(),
            self.source
        )
    }
}

impl std::error::Error for LockUnreadable {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.source)
    }
}

/// Removes only empty scaffolding that this start just created. Never
/// removes audio, journals or a session made by another start.
pub(crate) fn discard_empty<S: Fs>(fs: &S, paths: &SessionPaths) {
    let audio = paths.audio();
    // No row is discarded once audio or anything unknown is there.
    match fs.list(&audio) {
        Ok(files)
            if files
                .iter()
                .all(|p| p.file_name().is_some_and(|n| n == "session-marks.tmp")) =>
        {
            for path in files {
                let _removed = fs.remove(&path);
            }
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        _ => return,
    }
    for name in [kept::KEPT_PARTIAL, kept::KEPT] {
        let _row = fs.remove(&paths.dir.join(name));
    }
    let _audio = fs.remove_dir(&audio);
    let _contents = fs.sync_dir(&paths.dir);
    let _session = fs.remove_dir(&paths.dir);
    if let Some(parent) = paths.dir.parent() {
        let _synced = fs.sync_dir(parent);
    }
}

/// Whether `session`'s directory on `fs` shows it needs the user: rows
/// whose files didn't prove them (or that didn't parse) when they were last
/// checked, still unresolved, or journals left unpublished. Journals another
/// nota is still writing are a recording, not a problem.
fn needs<S: Fs + Clone>(fs: &S, session: &SessionPaths) -> Needs {
    let dir = SessionDir::new(session.id, fs.clone(), &session.audio());
    match read_findings(&dir).map(|f| f.unresolved()) {
        Ok(0) => {}
        Ok(n) => {
            let (rows, verb, files) = if n == 1 {
                ("segment", "doesn't", "its file brings it")
            } else {
                ("segments", "don't", "their files bring them")
            };
            // With journals left, salvage keeps their audio and repairs what
            // they hold; with none, only the user can bring the files back.
            return Needs::Attention(if needs_salvage(&dir).unwrap_or(true) {
                format!("{n} {rows} {verb} match the library · nothing is deleted")
            } else {
                format!("{n} {rows} missing or changed · only {files} back")
            });
        }
        Err(e) => return Needs::Attention(e.to_string()),
    }
    match set_aside(fs, &session.audio()) {
        Ok(0) => {}
        Ok(n) => {
            let journals = if n == 1 { "journal" } else { "journals" };
            return Needs::Attention(format!(
                "{n} damaged {journals} set aside · audio salvage couldn't read is kept"
            ));
        }
        Err(e) => return Needs::Attention(format!("its audio can't be checked: {e}")),
    }
    match needs_salvage(&dir) {
        Ok(false) => Needs::Nothing,
        Ok(true) => match dir.lock() {
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => Needs::InUse,
            _ => {
                Needs::Attention("audio still to save · nota tries again when it starts".to_owned())
            }
        },
        Err(e) => Needs::Attention(format!("its audio can't be checked: {e}")),
    }
}

/// How many journals salvage has set aside in `audio` on `fs` as damaged: renamed
/// to a journal's name with `.unreadable` after it. What salvage could
/// read of them is published; the rest may hold audio it couldn't.
fn set_aside<S: Fs>(fs: &S, audio: &Path) -> io::Result<usize> {
    Ok(fs
        .list(audio)?
        .iter()
        .filter_map(|path| path.file_name()?.to_str()?.strip_suffix(".unreadable"))
        .filter(|journal| JournalId::from_file_name(std::ffi::OsStr::new(journal)).is_some())
        .count())
}

/// How long the longest track's audio in `rows` is, at `rate`. `None`
/// with no rows.
fn longest_track(rows: &[SegmentRow], rate: SampleRate) -> Option<Duration> {
    let mut per_track: BTreeMap<TrackId, SampleCount> = BTreeMap::new();
    for row in rows {
        let total = per_track.entry(row.track()).or_insert(SampleCount::new(0));
        *total = total.saturating_add(row.range().len());
    }
    per_track
        .into_values()
        .max_by_key(|count| count.get())
        .and_then(|count| count.duration_at(rate))
}

/// Whether `session` holds nothing yet: an empty audio directory and no
/// per-session store, as `create` leaves it, or with only its kept row.
/// One that can't be listed isn't taken for empty.
fn is_empty(session: &SessionPaths) -> bool {
    let kept = [kept::KEPT, kept::KEPT_PARTIAL].map(|name| session.dir.join(name));
    let only_audio = StdFs.list(&session.dir).is_ok_and(|there| {
        there.contains(&session.audio())
            && there
                .iter()
                .all(|path| *path == session.audio() || kept.contains(path))
    });
    only_audio
        && StdFs
            .list(&session.audio())
            .is_ok_and(|audio| audio.is_empty())
}

fn no_number() -> io::Error {
    io::Error::other("couldn't find a free session number")
}

/// A new session's rows in the library database, as the recorder's store:
/// the session's own row is added before anything else is read or written,
/// when the database is first there to take it. Clones share the row: it's
/// added once, by whichever writes first (the publisher, or the saver of
/// live text, marks and notes).
#[derive(Debug, Clone)]
pub(crate) struct NewSessionRows {
    id: SessionId,
    db: Writer,
    /// The session's row, until it's added.
    pending: Arc<Mutex<Option<NewSession>>>,
}

impl NewSessionRows {
    /// `session`'s rows in `db`. Does no I/O.
    pub(crate) fn new(db: Writer, session: NewSession) -> Self {
        Self {
            id: session.id,
            db,
            pending: Arc::new(Mutex::new(Some(session))),
        }
    }

    /// The library database.
    pub(crate) const fn db(&self) -> &Writer {
        &self.db
    }

    /// Names `tracks` as the session's, if its row isn't added yet: the
    /// tracks whose streams started, of those it was made with. Returns
    /// whether the row took them.
    pub(crate) fn set_tracks(&self, tracks: &[Track]) -> bool {
        let mut pending = self.pending.lock().unwrap_or_else(PoisonError::into_inner);
        match &mut *pending {
            Some(new) => {
                new.tracks = tracks.to_vec();
                true
            }
            None => false,
        }
    }

    /// Adds the session's row if it isn't added yet. Refuses a call for any
    /// other session.
    pub(crate) fn added(&self, session: SessionId) -> Result<(), StoreError> {
        if session != self.id {
            return Err(StoreError::NoSession(session));
        }
        // Nothing panics while holding it; the row is added or it isn't.
        let mut pending = self.pending.lock().unwrap_or_else(PoisonError::into_inner);
        let Some(new) = &*pending else {
            return Ok(());
        };
        self.db.with(|db| match db.create_session(new) {
            // Added by an earlier call whose answer was lost: the same
            // session, as long as it's still the same row.
            Err(StoreError::SessionExists(id)) => match db.session(id)? {
                Some(s) if s.title == new.title && s.state == SessionState::Recording => Ok(()),
                _ => Err(StoreError::SessionExists(id)),
            },
            done => done,
        })?;
        *pending = None;
        Ok(())
    }
}

impl SegmentStore for NewSessionRows {
    type Error = StoreError;

    fn rows(&mut self, session: SessionId) -> Result<Vec<SegmentRow>, StoreError> {
        self.added(session)?;
        self.db.rows(session)
    }

    fn insert(&mut self, session: SessionId, segment: &DurableSegment) -> Result<(), StoreError> {
        self.added(session)?;
        self.db.insert(session, segment)
    }

    fn is_disk_full(error: &StoreError) -> bool {
        error.is_disk_full()
    }
}

/// Makes `dir` and any missing parents, each durably.
fn ensure_dir(dir: &Path) -> io::Result<()> {
    match StdFs.list(dir) {
        Ok(_) => return Ok(()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(e),
    }
    let parent = parent_of(dir)
        .ok_or_else(|| io::Error::other(format!("{} has no parent", dir.display())))?;
    ensure_dir(parent)?;
    match StdFs.create_dir(dir) {
        Ok(()) => StdFs.sync_dir(parent),
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => Ok(()),
        Err(e) => Err(e),
    }
}

/// The directory `dir` is in: for a relative path with one part, the
/// working directory. `None` for a root.
fn parent_of(dir: &Path) -> Option<&Path> {
    match dir.parent()? {
        p if p.as_os_str().is_empty() => Some(Path::new(".")),
        p => Some(p),
    }
}

#[cfg(test)]
pub(crate) mod held;
pub(crate) mod kept;

#[cfg(test)]
mod tests;
