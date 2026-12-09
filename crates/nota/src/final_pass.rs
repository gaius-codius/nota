//! The final pass: the first job after a stop.
//!
//! The session's published segments are read back (each proven against
//! its row, as salvage proves it), cut by the engine's voice activity detector at pauses
//! with a 25 s cap (`nota engine asr --pass final`), and transcribed by the
//! engine child under the supervisor, so each request has its timeout and
//! a hung engine is restarted, as on the live path (see
//! [`nota_recorder::engine::pass`]). The text is stored as the final
//! pass's, beside the heard text and never in it
//! ([`nota_store::final_text`]), with how far each track has got, so a
//! pass stopped for a recording, or by a crash, carries on from there and
//! covers each published sample once. A segment that can't be read back
//! (its file gone or not matching its row) is stored as text-less, as
//! audio the engine couldn't transcribe is, and the rest goes on. Its
//! progress counts samples.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;

use nota_core::messages::{Hotword, Transcript};
use nota_core::{Clock, SampleIndex, SampleRange, SessionId, TrackId};
use nota_recorder::engine::EngineCommand;
use nota_recorder::engine::pass::{PassConfig, PassEnd, PassSink, Skip, TrackAudio, transcribe};
use nota_recorder::fs::StdFs;
use nota_recorder::segment::{needs_salvage, read_segment};
use nota_recorder::session::SessionDir;
use nota_store::{
    FinalText, FinalWord, HeardBy, Job, JobEnd, JobKind, Progress, SegmentRow, StoreError, Wait,
    Writer,
};

use crate::choice::Decider;
use crate::cleanup::CleanUp;
use crate::hotword_pass::{self, BoostSource, HotwordEngine};
use crate::jobs::{Running, Worker};
use crate::library::Library;
use crate::record::RATE;

/// The engine the final pass runs, what to store as having heard its
/// text, and how the hotword pass runs the same models.
#[derive(Debug, Clone)]
pub(crate) struct Engine {
    /// Starts the engine child cutting at the final pass's cap.
    pub(crate) command: EngineCommand,
    /// Its engine and model.
    pub(crate) heard_by: HeardBy,
    /// Starts the hotword pass's engine, with the same models.
    pub(crate) hotword: HotwordEngine,
}

/// Runs the jobs queued after a stop: the final pass, the hotword pass
/// ([`crate::hotword_pass`]), then term clean-up ([`crate::cleanup`]).
pub(crate) struct Jobs {
    library: Library,
    /// `None` without a speech engine: its jobs wait for one.
    engine: Option<Engine>,
    clock: Arc<dyn Clock>,
    /// Runs term clean-up, and gives the hotword pass its hotwords.
    clean_up: CleanUp,
    /// Gives the hotword pass its boost, at each run.
    boost: BoostSource,
}

impl Jobs {
    /// The jobs of `library`: the final pass and hotword pass run by
    /// `engine` (if there is one) and timed by `clock`, the hotword pass
    /// boosting by what `boost` gives, and clean-up run by `clean_up`.
    pub(crate) fn new(
        library: Library,
        engine: Option<Engine>,
        clock: Arc<dyn Clock>,
        clean_up: CleanUp,
        boost: BoostSource,
    ) -> Self {
        Self {
            library,
            engine,
            clock,
            clean_up,
            boost,
        }
    }

    /// What the hotword pass needs from these jobs.
    fn hotword_pass(&self) -> hotword_pass::Pass<'_> {
        hotword_pass::Pass {
            library: &self.library,
            engine: self.engine.as_ref().map(|engine| &engine.hotword),
            clock: &self.clock,
            clean_up: &self.clean_up,
            boost: &*self.boost,
        }
    }
}

impl Worker for Jobs {
    fn run(&mut self, job: &Job, running: &Running<'_>) -> JobEnd {
        match job.kind {
            JobKind::FinalPass => match &self.engine {
                Some(engine) => {
                    final_pass(&self.library, engine, &self.clock, job.session, running)
                }
                None => JobEnd::Waiting(Some(Wait::Engine)),
            },
            JobKind::HotwordPass => hotword_pass::run(&self.hotword_pass(), job.session, running),
            JobKind::CleanUp => self.clean_up.run(self.library.db(), job.session, running),
        }
    }

    fn lacks(&self, job: &Job) -> Option<Wait> {
        match job.kind {
            // Journals left unpublished (a crash, a disk error at the
            // stop) hold audio the rows don't have yet: salvage publishes
            // them at the next start, and the pass waits so it covers
            // them. One whose directory can't be read is taken to have
            // some; one that's gone has none (and no audio to pass over).
            JobKind::FinalPass => {
                let paths = self.library.session(job.session);
                let dir = SessionDir::new(job.session, StdFs, &paths.audio());
                let journals = match needs_salvage(&dir) {
                    Ok(journals) => journals,
                    Err(e) => e.kind() != std::io::ErrorKind::NotFound,
                };
                if journals {
                    Some(Wait::Audio)
                } else {
                    self.engine.is_none().then_some(Wait::Engine)
                }
            }
            JobKind::HotwordPass => hotword_pass::lacks(&self.hotword_pass(), job.session),
            JobKind::CleanUp => self.clean_up.lacks(self.library.db(), job.session),
        }
    }

    fn decider(&self, job: &Job) -> Option<Decider> {
        match job.kind {
            JobKind::CleanUp => self.clean_up.decider(job.session),
            JobKind::FinalPass | JobKind::HotwordPass => None,
        }
    }
}

/// Runs the final pass over `session` until it's done or `running` says to
/// stop.
fn final_pass(
    library: &Library,
    engine: &Engine,
    clock: &Arc<dyn Clock>,
    session: SessionId,
    running: &Running<'_>,
) -> JobEnd {
    let db = library.db();
    let found = db.with(|db| Ok((db.segments(session)?, db.final_progress(session)?)));
    let (rows, from) = match found {
        Ok(found) => found,
        Err(e) => return stored(&e),
    };
    let tracks = tracks(rows, &from);
    let mut sink = Stored::new(
        db.clone(),
        session,
        engine.heard_by.clone(),
        &tracks,
        running,
    );
    (running.progress)(sink.progress());
    let audio: PathBuf = library.session(session).audio();
    let ended = transcribe(
        &tracks,
        |row| read_segment(&StdFs, &audio, row, RATE),
        &PassConfig::final_pass(engine.command.clone()),
        clock,
        &mut sink,
        running.stop,
    );
    pass_end(ended)
}

/// Engine failures keep committed text and wait for a working engine,
/// with the reason the pass gives, so Processing can tell a nota that
/// can't be started from a model that doesn't load. An engine that can't
/// start ends the run as soon as the pass sees it, so the runner goes on to
/// other sessions' jobs and tries this one again later.
pub(crate) fn pass_end(ended: PassEnd<StoreError>) -> JobEnd {
    match ended {
        PassEnd::Done => JobEnd::Done,
        PassEnd::Stopped => JobEnd::Waiting(None),
        PassEnd::Sink(e) => stored(&e),
        down @ (PassEnd::Stalled(_) | PassEnd::CantStart(_) | PassEnd::Engine(_)) => {
            JobEnd::EngineDown(down.to_string())
        }
    }
}

/// How a job ends on a store error: waiting for space if the disk is
/// full, failed otherwise.
pub(crate) fn stored(e: &StoreError) -> JobEnd {
    if e.is_disk_full() {
        JobEnd::Waiting(Some(Wait::Space))
    } else {
        JobEnd::Failed(format!("the library database failed: {e}"))
    }
}

/// Each track's segments, from where the pass got to on it.
fn tracks(rows: Vec<SegmentRow>, from: &BTreeMap<TrackId, SampleIndex>) -> Vec<TrackAudio> {
    let mut by_track: BTreeMap<TrackId, Vec<SegmentRow>> = BTreeMap::new();
    for row in rows {
        by_track.entry(row.track()).or_default().push(row);
    }
    by_track
        .into_iter()
        .map(|(track, mut segments)| {
            segments.sort_by_key(|row| row.range().start());
            TrackAudio {
                track,
                segments,
                from: from.get(&track).copied().unwrap_or(SampleIndex::ZERO),
                until: None,
            }
        })
        .collect()
}

/// The final pass's results, stored as they're confirmed.
struct Stored<'a> {
    db: Writer,
    session: SessionId,
    heard_by: HeardBy,
    /// Each track's published samples, and how far the pass has got.
    tracks: BTreeMap<TrackId, (Vec<SampleRange>, SampleIndex)>,
    report: &'a dyn Fn(Progress),
    /// Tells the runner the engine has answered.
    answered: &'a dyn Fn(),
    /// Tells the runner why the engine is down now, or that it's back.
    engine_down: &'a dyn Fn(Option<&str>),
    /// Whether it has been told yet: once is enough.
    told: bool,
}

impl<'a> Stored<'a> {
    fn new(
        db: Writer,
        session: SessionId,
        heard_by: HeardBy,
        tracks: &[TrackAudio],
        running: &'a Running<'a>,
    ) -> Self {
        Self {
            db,
            session,
            heard_by,
            tracks: tracks
                .iter()
                .map(|t| {
                    let ranges = t.segments.iter().map(SegmentRow::range).collect();
                    (t.track, (ranges, t.from))
                })
                .collect(),
            report: running.progress,
            answered: running.answered,
            engine_down: running.engine_down,
            told: false,
        }
    }

    /// The published samples done, of all of them.
    fn progress(&self) -> Progress {
        let mut progress = Progress::default();
        for (ranges, up_to) in self.tracks.values() {
            for range in ranges {
                let len = range.len().get();
                progress.total = progress.total.saturating_add(len);
                let done = up_to.saturating_count_since(range.start()).get().min(len);
                progress.done = progress.done.saturating_add(done);
            }
        }
        progress
    }
}

impl PassSink for Stored<'_> {
    type Error = StoreError;

    fn confirmed(
        &mut self,
        track: TrackId,
        up_to: SampleIndex,
        texts: Vec<Transcript>,
        skipped: Option<Skip>,
    ) -> Result<(), StoreError> {
        // With nothing skipped, the engine itself confirmed this audio:
        // it works, whatever stopped an earlier run. Audio skipped for
        // either reason is stored the same way, text-less.
        let engine_answered = skipped.is_none();
        let heard = texts.into_iter().map(|text| {
            let range = text.range();
            let (text, words) = text.into_text_and_words();
            FinalText {
                track,
                range,
                text: Some(text),
                words: words
                    .into_iter()
                    .map(|word| FinalWord {
                        text: word.text().to_owned(),
                        range: word.range(),
                        log_prob: word.log_prob(),
                    })
                    .collect(),
                heard_by: self.heard_by.clone(),
            }
        });
        let lost = skipped.map(Skip::range).into_iter().map(|range| FinalText {
            track,
            range,
            text: None,
            words: Vec::new(),
            heard_by: self.heard_by.clone(),
        });
        let mut finals: Vec<FinalText> = heard.chain(lost).collect();
        finals.sort_by_key(|text| text.range.start());
        self.db
            .with(|db| db.add_final_text(self.session, track, up_to, &finals))?;
        if let Some((_, done)) = self.tracks.get_mut(&track) {
            *done = (*done).max(up_to);
        }
        (self.report)(self.progress());
        if engine_answered && !self.told {
            (self.answered)();
            self.told = true;
        }
        Ok(())
    }

    fn engine_down(&mut self, why: Option<&str>) {
        (self.engine_down)(why);
    }

    /// The final pass sends no hotwords, so it's never told.
    fn left_out(&mut self, _: Vec<Hotword>) -> Result<(), StoreError> {
        Ok(())
    }
}

#[cfg(test)]
mod tests;
