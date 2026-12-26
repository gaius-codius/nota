use std::path::PathBuf;
use std::sync::atomic::Ordering;

use nota_core::{SampleRange, WallTime};
use nota_store::{
    Change, Decided, Dropped, FinalText, FinalWord, HeardBy, JobId, NewSession, Outcome,
    RecordedPack, Refusal, Reviewed, RevisionNumber, Verdict,
};

use super::fake::{self, Fake, FakeSources, Gives, Trouble};
use super::*;
use crate::choice::{ChosenPack, Decider as ChosenDecider};
use crate::pack::{GlossaryAbout, glossary};

/// A fresh directory under the system temp dir, removed when dropped.
struct TestDir(PathBuf);

impl TestDir {
    #[expect(
        clippy::disallowed_methods,
        reason = "test scaffolding outside the recorder's write path"
    )]
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("nota-cleanup-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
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

/// Whether a fixture's session has its pack recorded in the library.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Packs {
    /// Recorded, as a session's packs were before Setup chose them.
    Recorded,
    /// Not yet: its kept choice names it.
    Unrecorded,
}

const SESSION: SessionId = SessionId::new(1);
const MIC: TrackId = TrackId::new(0);
/// A chunk's length: 30 s at 16 kHz.
const CHUNK: u64 = 480_000;

/// A library whose session has `chunks` of final text (one per 30 s, on
/// the microphone, words split at spaces), its final pass done, and the
/// glossary pack of `terms` recorded as its pack.
struct Fixture {
    /// Removed at the end.
    dir: TestDir,
    /// The library.
    db: Writer,
    /// The session's pack.
    pack: Pack,
}

impl Fixture {
    fn new(name: &str, chunks: &[&str], terms: &[&str]) -> Self {
        Self::heard(name, chunks, terms, &|_| None)
    }

    /// The fixture, each word of its chunks heard with the log-probability
    /// `log_prob` gives it.
    fn heard(
        name: &str,
        chunks: &[&str],
        terms: &[&str],
        log_prob: &dyn Fn(&str) -> Option<LogProb>,
    ) -> Self {
        Self::built(name, chunks, terms, log_prob, Packs::Recorded)
    }

    /// The fixture, with the session's pack left for its kept choice to
    /// record: the library knows no packs for it yet.
    fn unrecorded(name: &str, chunks: &[&str], terms: &[&str]) -> Self {
        Self::built(name, chunks, terms, &|_| None, Packs::Unrecorded)
    }

    /// The fixture, its pack recorded or not as `packs` says.
    fn built(
        name: &str,
        chunks: &[&str],
        terms: &[&str],
        log_prob: &dyn Fn(&str) -> Option<LogProb>,
        packs: Packs,
    ) -> Self {
        let dir = TestDir::new(name);
        let db = Writer::new(&dir.0.join("library.db"));
        let pack = glossary(
            &terms.join("\n"),
            &GlossaryAbout {
                name: "terms".to_owned(),
                version: "1".to_owned(),
                language: "en".to_owned(),
                author: "a tester".to_owned(),
            },
        )
        .unwrap();
        db.with(|db| {
            db.create_session(&NewSession::bare(SESSION))?;
            if packs == Packs::Recorded {
                db.record_session_packs(SESSION, &[pack.pack_ref()])?;
            }
            db.finish_recording(SESSION, None)?;
            for (i, text) in (0_u64..).zip(chunks) {
                let line = final_text_heard(i * CHUNK, text, log_prob);
                db.add_final_text(SESSION, MIC, line.range.end(), &[line])?;
            }
            Ok(())
        })
        .unwrap();
        let fixture = Self { dir, db, pack };
        fixture.end(JobKind::FinalPass, &JobEnd::Done);
        // The hotword pass ran and heard nothing to compare: the tests
        // that give it text store their own.
        fixture.end(JobKind::HotwordPass, &JobEnd::Done);
        fixture
    }

    /// The session's job of `kind`.
    fn job(&self, kind: JobKind) -> JobId {
        let jobs = self.db.with(|db| db.session_jobs(SESSION)).unwrap();
        jobs.into_iter().find(|j| j.kind == kind).unwrap().id
    }

    /// Ends the session's job of `kind` as `end`.
    fn end(&self, kind: JobKind, end: &JobEnd) {
        let id = self.job(kind);
        self.db.with(|db| db.end_job(id, end)).unwrap();
    }

    /// Clean-up with `gives` as its decider and this session's pack
    /// installed.
    fn clean_up(&self, gives: Gives) -> CleanUp {
        self.clean_up_with(gives, Precheck::Off)
    }

    /// Clean-up with `gives` as its decider, this session's pack
    /// installed, and the pre-check as `precheck` says.
    fn clean_up_with(&self, gives: Gives, precheck: Precheck) -> CleanUp {
        let sources = FakeSources {
            gives,
            packs: vec![self.pack.clone()],
            precheck,
        };
        CleanUp::new(Box::new(sources), SampleRate::SPEECH, Loading::default())
    }

    /// The session's proposals.
    fn proposals(&self) -> Vec<Proposal> {
        self.db.with(|db| db.proposals(SESSION)).unwrap()
    }

    /// The session's newest revision's text, chunk by chunk.
    fn shown(&self) -> Vec<String> {
        let newest = *self
            .db
            .with(|db| db.revisions(SESSION))
            .unwrap()
            .last()
            .unwrap();
        self.db
            .with(|db| db.revision(SESSION, newest))
            .unwrap()
            .into_iter()
            .map(|line| line.text.unwrap_or_default())
            .collect()
    }

    /// The session's revisions.
    fn revisions(&self) -> Vec<RevisionNumber> {
        self.db.with(|db| db.revisions(SESSION)).unwrap()
    }

    /// Stores what the hotword pass heard in each chunk, in order: `None`
    /// for nothing.
    fn boosted(&self, texts: &[Option<&str>]) {
        let range =
            |a: u64, b: u64| SampleRange::new(SampleIndex::new(a), SampleIndex::new(b)).unwrap();
        let rows: Vec<nota_store::HotwordText> = (0_u64..)
            .zip(texts)
            .map(|(i, text)| nota_store::HotwordText {
                track: MIC,
                range: range(i * CHUNK, (i + 1) * CHUNK),
                text: text.map(str::to_owned),
                boost: 3.0,
            })
            .collect();
        let up_to = SampleIndex::new(CHUNK * u64::try_from(texts.len()).unwrap());
        self.db
            .with(|db| db.add_hotword_text(SESSION, MIC, up_to, &rows))
            .unwrap();
    }
}

/// Each question's candidates `fake` was asked, as `heard -> term`.
fn asked(fake: &Fake) -> Vec<Vec<String>> {
    fake.log.candidates.lock().unwrap().clone()
}

/// The final text at sample `start`: `text`'s words spread evenly over
/// [`CHUNK`], each with the log-probability `log_prob` gives it.
fn final_text_heard(
    start: u64,
    text: &str,
    log_prob: &dyn Fn(&str) -> Option<LogProb>,
) -> FinalText {
    let words: Vec<&str> = text.split(' ').collect();
    let step = CHUNK / u64::try_from(words.len()).unwrap();
    let range =
        |a: u64, b: u64| SampleRange::new(SampleIndex::new(a), SampleIndex::new(b)).unwrap();
    FinalText {
        track: MIC,
        range: range(start, start + CHUNK),
        text: Some(text.to_owned()),
        words: (0_u64..)
            .zip(&words)
            .map(|(i, w)| FinalWord {
                text: (*w).to_owned(),
                range: range(start + i * step, start + (i + 1) * step),
                log_prob: log_prob(w),
            })
            .collect(),
        heard_by: HeardBy {
            engine: "sherpa-onnx".to_owned(),
            model: "parakeet".to_owned(),
        },
    }
}

/// Runs `clean_up` on the fixture's session, stopping when `stop` says.
fn run_with(clean_up: &mut CleanUp, fixture: &Fixture, stop: &dyn Fn() -> bool) -> JobEnd {
    let progress = |_| {};
    let answered = || {};
    let engine_down = |_: Option<&str>| {};
    let running = Running {
        stop,
        progress: &progress,
        answered: &answered,
        engine_down: &engine_down,
    };
    clean_up.run(&fixture.db, SESSION, &running)
}

/// Runs `clean_up` on the fixture's session to its end, giving each time
/// it told the runner the decider works, as the number of questions
/// `fake` had been asked then.
fn run_noting_answers(clean_up: &mut CleanUp, fixture: &Fixture, fake: &Fake) -> Vec<usize> {
    let cleared = std::cell::RefCell::new(Vec::new());
    let progress = |_| {};
    let answered = || cleared.borrow_mut().push(fake.questions());
    // Clean-up says the decider works through `answered` alone, which the
    // runner reads as clean-up's engine, not the speech engine.
    let engine_down = |reason: Option<&str>| panic!("engine_down({reason:?})");
    let running = Running {
        stop: &|| false,
        progress: &progress,
        answered: &answered,
        engine_down: &engine_down,
    };
    assert_eq!(clean_up.run(&fixture.db, SESSION, &running), JobEnd::Done);
    cleared.into_inner()
}

/// Runs `clean_up` on the fixture's session to its end.
fn run(clean_up: &mut CleanUp, fixture: &Fixture) -> JobEnd {
    run_with(clean_up, fixture, &|| false)
}

/// A proposal without its number, to compare two runs.
fn unnumbered(p: &Proposal) -> (nota_store::Proposed, Decided, Outcome, Option<Reviewed>) {
    (p.proposed.clone(), p.decided.clone(), p.outcome, p.review)
}

/// Each proposal's heard span, term and outcome.
fn outcomes(fixture: &Fixture) -> Vec<(String, String, Outcome)> {
    fixture
        .proposals()
        .iter()
        .map(|p| (p.proposed.heard.clone(), p.proposed.term.clone(), p.outcome))
        .collect()
}

const AMLODIPINE: &str = "start amylo diping daily";

/// A yes the gate lets through is applied as a new revision, built on the
/// final text, which names the proposal it came from.
#[test]
fn a_yes_the_gate_passes_is_applied_in_a_new_revision() {
    let fixture = Fixture::new("applied", &[AMLODIPINE], &["amlodipine"]);
    let fake = Fake::saying_yes([("amylo diping", "amlodipine")]);
    let mut clean_up = fixture.clean_up(Gives::Fake(fake));
    assert_eq!(run(&mut clean_up, &fixture), JobEnd::Done);
    assert_eq!(fixture.shown(), ["start amlodipine daily"]);
    let one = RevisionNumber::FINAL;
    assert_eq!(fixture.revisions().len(), 2, "{:?}", fixture.revisions());
    let proposals = fixture.proposals();
    let [p] = &proposals[..] else {
        panic!("{proposals:?}")
    };
    assert!(
        matches!(p.outcome, Outcome::Applied(Some(r)) if r != one),
        "{p:?}"
    );
    assert!(matches!(p.decided, Decided::Applied { .. }), "{p:?}");
    assert_eq!(p.proposed.decided_by, fake::fake_by());
    assert_eq!(
        p.proposed.origin,
        Origin::Pack {
            name: "terms".to_owned(),
            version: "1".to_owned(),
            digest: fixture.pack.pack_ref().digest(),
        }
    );
    assert_eq!(p.proposed.thresholds, thresholds(Precheck::Off));
}

/// A no is rejected and logged: nothing changes, and no revision is made.
#[test]
fn a_no_is_rejected_and_logged() {
    let fixture = Fixture::new("no", &[AMLODIPINE], &["amlodipine"]);
    let mut clean_up = fixture.clean_up(Gives::Fake(Fake::saying_yes([])));
    assert_eq!(run(&mut clean_up, &fixture), JobEnd::Done);
    assert_eq!(fixture.revisions(), [RevisionNumber::FINAL]);
    assert_eq!(
        outcomes(&fixture),
        [(
            "amylo diping".to_owned(),
            "amlodipine".to_owned(),
            Outcome::Rejected
        )]
    );
    assert!(matches!(
        fixture.proposals()[0].decided,
        Decided::No { yes: None }
    ));
}

/// A yes the gate refuses (here C1 is below its threshold) is a "to
/// check" card, within the cap, and changes nothing.
#[test]
fn a_yes_the_gate_refuses_is_a_card() {
    let text = "patients with chronic conditions in my consult";
    let fixture = Fixture::new("card", &[text], &["chronic kidney disease"]);
    let fake = Fake::saying_yes([("chronic conditions", "chronic kidney disease")]);
    let mut clean_up = fixture.clean_up(Gives::Fake(fake));
    assert_eq!(run(&mut clean_up, &fixture), JobEnd::Done);
    assert_eq!(fixture.revisions(), [RevisionNumber::FINAL]);
    let proposals = fixture.proposals();
    let [p] = &proposals[..] else {
        panic!("{proposals:?}")
    };
    assert_eq!(p.outcome, Outcome::Card);
    assert!(
        matches!(
            p.decided,
            Decided::Refused {
                rule: Refusal::Dissimilar,
                similarity: Some(s),
                ..
            } if s < SIMILARITY_MIN
        ),
        "{p:?}"
    );
}

/// A question the decider gives no readable answer to logs its
/// candidates as rejected, with the reason, and the job goes on to the
/// next chunk.
#[test]
fn an_unreadable_answer_logs_its_candidates_and_goes_on() {
    let fixture = Fixture::new(
        "unreadable",
        &[AMLODIPINE, "then amylo diping again"],
        &["amlodipine"],
    );
    let fake = Fake::saying_yes([("amylo diping", "amlodipine")]).with_trouble(0, Trouble::Failed);
    let mut clean_up = fixture.clean_up(Gives::Fake(fake));
    assert_eq!(run(&mut clean_up, &fixture), JobEnd::Done);
    let proposals = fixture.proposals();
    let [first, second] = &proposals[..] else {
        panic!("{proposals:?}")
    };
    assert_eq!(
        first.decided,
        Decided::NoAnswer("the decider's answer couldn't be read: garbled".to_owned())
    );
    assert_eq!(first.outcome, Outcome::Rejected);
    assert!(
        matches!(second.outcome, Outcome::Applied(Some(_))),
        "{second:?}"
    );
    assert_eq!(
        fixture.shown(),
        ["start amylo diping daily", "then amlodipine again"]
    );
}

/// With no decider set up the job waits for one, and asks nothing.
#[test]
fn without_a_decider_the_job_waits_for_one() {
    let fixture = Fixture::new("no-decider", &[AMLODIPINE], &["amlodipine"]);
    let mut clean_up = fixture.clean_up(Gives::NotSetUp);
    assert_eq!(clean_up.lacks(&fixture.db, SESSION), Some(Wait::Decider));
    assert_eq!(
        run(&mut clean_up, &fixture),
        JobEnd::Waiting(Some(Wait::Decider))
    );
    assert_eq!(fixture.proposals(), []);
}

/// A decider that can't be used ends the run as an engine failure, with
/// the reason, so it's tried again later.
#[test]
fn an_unusable_decider_ends_the_run_as_an_engine_failure() {
    let fixture = Fixture::new("unusable", &[AMLODIPINE], &["amlodipine"]);
    let mut clean_up = fixture.clean_up(Gives::Unavailable("the model isn't at /m"));
    assert_eq!(clean_up.lacks(&fixture.db, SESSION), None);
    assert_eq!(
        run(&mut clean_up, &fixture),
        JobEnd::EngineDown("the model isn't at /m".to_owned())
    );
}

/// A decider that stops working mid-run ends it as an engine failure;
/// what was committed stays, and the next run carries on from there.
#[test]
fn a_decider_that_stops_working_ends_the_run_keeping_what_it_did() {
    let chunks = [AMLODIPINE, "then amylo diping again"];
    let fixture = Fixture::new("stops-working", &chunks, &["amlodipine"]);
    let fake =
        Fake::saying_yes([("amylo diping", "amlodipine")]).with_trouble(1, Trouble::Unavailable);
    let mut clean_up = fixture.clean_up(Gives::Fake(fake.clone()));
    assert_eq!(
        run(&mut clean_up, &fixture),
        JobEnd::EngineDown("the decider isn't working: no server".to_owned())
    );
    // The first chunk's proposal is stored, not yet applied.
    assert_eq!(
        fixture
            .proposals()
            .iter()
            .map(|p| p.outcome)
            .collect::<Vec<_>>(),
        [Outcome::Applied(None)]
    );
    assert_eq!(fixture.revisions(), [RevisionNumber::FINAL]);
    assert_eq!(run(&mut clean_up, &fixture), JobEnd::Done);
    // Only the second chunk was asked again, after the first, its failed
    // try and the probe that followed it.
    assert_eq!(fake.questions(), 4);
    assert_eq!(
        fixture.shown(),
        ["start amlodipine daily", "then amlodipine again"]
    );
}

/// The job waits for its session's final pass, and fails, saying why, if
/// that failed.
#[test]
fn the_job_waits_for_the_final_pass() {
    let fixture = Fixture::new("waits-final", &[AMLODIPINE], &["amlodipine"]);
    let fake = Fake::saying_yes([]);
    let mut clean_up = fixture.clean_up(Gives::Fake(fake.clone()));
    fixture.end(JobKind::FinalPass, &JobEnd::Waiting(Some(Wait::Engine)));
    assert_eq!(clean_up.lacks(&fixture.db, SESSION), Some(Wait::FinalText));
    assert_eq!(
        run(&mut clean_up, &fixture),
        JobEnd::Waiting(Some(Wait::FinalText))
    );
    fixture.end(JobKind::FinalPass, &JobEnd::Failed("it broke".to_owned()));
    assert_eq!(clean_up.lacks(&fixture.db, SESSION), None);
    assert_eq!(
        run(&mut clean_up, &fixture),
        JobEnd::Failed("there's no final transcript to fix: it broke".to_owned())
    );
    assert_eq!(fake.questions(), 0);
    // With no decider set up it fails all the same, rather than waiting
    // for one.
    let mut unset = fixture.clean_up(Gives::NotSetUp);
    assert_eq!(unset.lacks(&fixture.db, SESSION), None);
    assert_eq!(
        run(&mut unset, &fixture),
        JobEnd::Failed("there's no final transcript to fix: it broke".to_owned())
    );
}

/// From #153: a recording that starts between two questions stops the
/// job before the second, and the decider (with the server it keeps
/// loaded) is dropped as the run returns. Run again, it carries on.
#[test]
fn a_recording_between_two_questions_drops_the_decider() {
    let chunks = [AMLODIPINE, "then amylo diping again"];
    let fixture = Fixture::new("stop-between", &chunks, &["amlodipine"]);
    let fake = Fake::saying_yes([("amylo diping", "amlodipine")]).flagging_after(1);
    let log = Arc::clone(&fake.log);
    let mut clean_up = fixture.clean_up(Gives::Fake(fake));
    let recording = || log.flag.load(Ordering::SeqCst);
    assert_eq!(
        run_with(&mut clean_up, &fixture, &recording),
        JobEnd::Waiting(None)
    );
    assert_eq!(log.asked.lock().unwrap().len(), 1);
    // The run's decider is gone; only the sources' own copy is left.
    assert_eq!(log.dropped.load(Ordering::SeqCst), 1);
    assert_eq!(run(&mut clean_up, &fixture), JobEnd::Done);
    assert_eq!(log.asked.lock().unwrap().len(), 2);
    assert_eq!(
        fixture.shown(),
        ["start amlodipine daily", "then amlodipine again"]
    );
}

/// A stop once the last chunk is asked leaves the placing to the next run,
/// which places what the first committed.
#[test]
fn a_stop_after_the_last_question_leaves_the_placing_to_the_next_run() {
    let fixture = Fixture::new("stop-placing", &[AMLODIPINE], &["amlodipine"]);
    let fake = Fake::saying_yes([("amylo diping", "amlodipine")]).flagging_after(1);
    let log = Arc::clone(&fake.log);
    let mut clean_up = fixture.clean_up(Gives::Fake(fake));
    let stop = || log.flag.load(Ordering::SeqCst);
    assert_eq!(
        run_with(&mut clean_up, &fixture, &stop),
        JobEnd::Waiting(None)
    );
    assert_eq!(fixture.revisions(), [RevisionNumber::FINAL]);
    assert_eq!(run(&mut clean_up, &fixture), JobEnd::Done);
    assert_eq!(log.asked.lock().unwrap().len(), 1);
    assert_eq!(fixture.shown(), ["start amlodipine daily"]);
}

/// Acceptance: a kill mid-job reruns to the same result. The run is cut
/// off after each number of questions in turn (what a kill leaves is what
/// was committed), and run again to its end; each ends with the same
/// proposals and text as a run never cut off.
#[test]
fn a_run_cut_off_anywhere_reruns_to_the_same_result() {
    let chunks = [
        AMLODIPINE,
        "patients with chronic conditions in my consult",
        "then amylo diping again",
        "nothing here at all",
        "amylo diping twice amylo diping",
    ];
    let terms = ["amlodipine", "chronic kidney disease"];
    let yes = [
        ("amylo diping", "amlodipine"),
        ("chronic conditions", "chronic kidney disease"),
    ];
    let whole = Fixture::new("cut-whole", &chunks, &terms);
    let mut clean_up = whole.clean_up(Gives::Fake(Fake::saying_yes(yes)));
    assert_eq!(run(&mut clean_up, &whole), JobEnd::Done);
    let want: Vec<_> = whole.proposals().iter().map(unnumbered).collect();
    let questions = 4;
    // One proposal per chunk with a candidate, and two in the last.
    assert_eq!(want.len(), 5, "{want:?}"); // check-bound
    for cut in 1..=questions {
        let fixture = Fixture::new(&format!("cut-{cut}"), &chunks, &terms);
        let fake = Fake::saying_yes(yes).flagging_after(cut);
        let log = Arc::clone(&fake.log);
        let mut clean_up = fixture.clean_up(Gives::Fake(fake));
        let stop = || log.flag.load(Ordering::SeqCst);
        assert_eq!(
            run_with(&mut clean_up, &fixture, &stop),
            JobEnd::Waiting(None)
        );
        assert_eq!(
            run(&mut clean_up, &fixture),
            JobEnd::Done,
            "cut after {cut}"
        );
        let got: Vec<_> = fixture.proposals().iter().map(unnumbered).collect();
        assert_eq!(got, want, "cut after {cut}");
        assert_eq!(fixture.shown(), whole.shown(), "cut after {cut}");
        assert_eq!(fixture.revisions(), whole.revisions(), "cut after {cut}");
        assert_eq!(
            log.asked.lock().unwrap().len(),
            questions,
            "cut after {cut}"
        );
    }
}

/// Acceptance: running again on a session with reviewed spans adds
/// nothing to them. A second run with nothing new adds nothing at all; a
/// pair learned since adds a proposal only where no review or fix holds
/// the words.
#[test]
fn a_rerun_adds_nothing_to_reviewed_spans() {
    let chunks = ["taking amylo diping daily", "twice daily"];
    let fixture = Fixture::new("rerun", &chunks, &["amlodipine"]);
    let fake = Fake::saying_yes([
        ("amylo diping", "amlodipine"),
        ("amylo diping", "amlodipinum"),
        ("daily", "DailyMed"),
    ]);
    let mut clean_up = fixture.clean_up(Gives::Fake(fake.clone()));
    assert_eq!(run(&mut clean_up, &fixture), JobEnd::Done);
    let first = fixture.proposals();
    assert_eq!(first.len(), 1, "{first:?}");
    // The user reviews the fix; a second run finds nothing new to ask.
    fixture
        .db
        .with(|db| db.review_proposal(first[0].id, Reviewed::Rejected))
        .unwrap();
    assert_eq!(run(&mut clean_up, &fixture), JobEnd::Done);
    assert_eq!(fake.questions(), 1);
    assert_eq!(fixture.proposals().len(), 1);
    // Pairs learned since offer a term on the reviewed words, and one on
    // words no review holds.
    let at = WallTime::from_unix_seconds(1_762_765_200).unwrap();
    fixture
        .db
        .with(|db| {
            db.learn(
                SESSION,
                "amylo diping",
                "amlodipinum",
                Verdict::Accepted,
                at,
            )?;
            db.learn(SESSION, "daily", "DailyMed", Verdict::Accepted, at)
        })
        .unwrap();
    let revisions = fixture.revisions();
    assert_eq!(run(&mut clean_up, &fixture), JobEnd::Done);
    let proposals = fixture.proposals();
    let added: Vec<(u64, &str, &str)> = proposals[1..]
        .iter()
        .map(|p| {
            let at = &p.proposed;
            (at.chunk.start.get(), at.heard.as_str(), at.term.as_str())
        })
        .collect();
    assert_eq!(
        added,
        [(0, "daily", "DailyMed"), (CHUNK, "daily", "DailyMed")]
    );
    // The reviewed fix is as it was, and no new proposal names its words.
    let mut was = first[0].clone();
    was.review = Some(Reviewed::Rejected);
    assert_eq!(unnumbered(&proposals[0]), unnumbered(&was));
    let held = &proposals[0].proposed;
    assert!(
        proposals[1..]
            .iter()
            .all(|p| p.proposed.chunk != held.chunk || !p.proposed.words.overlaps(held.words)),
        "{proposals:?}"
    );
    assert_eq!(fixture.revisions().len(), revisions.len() + 1);
    assert_eq!(
        fixture.shown(),
        ["taking amlodipine DailyMed", "twice DailyMed"]
    );
}

/// Acceptance: a reviewed card holds its words as a fix does. Two
/// chunks each have a yes the gate refuses; the one card is reviewed,
/// the other went over the cap. A pair learned since offers a new term on
/// both: only the words no review holds get a proposal.
#[test]
fn a_reviewed_card_holds_its_words() {
    let chunks = [
        "patients with chronic conditions here",
        "more chronic conditions here",
    ];
    let fixture = Fixture::new("reviewed-card", &chunks, &["chronic kidney disease"]);
    let fake = Fake::saying_yes([
        ("chronic conditions", "chronic kidney disease"),
        ("chronic conditions", "chronic contusions"),
    ]);
    let mut clean_up = fixture.clean_up(Gives::Fake(fake));
    assert_eq!(run(&mut clean_up, &fixture), JobEnd::Done);
    let first = fixture.proposals();
    let outcomes: Vec<Outcome> = first.iter().map(|p| p.outcome).collect();
    assert_eq!(outcomes, [Outcome::Card, Outcome::OverCap]);
    fixture
        .db
        .with(|db| db.review_proposal(first[0].id, Reviewed::Rejected))
        .unwrap();
    let at = WallTime::from_unix_seconds(1_762_765_200).unwrap();
    fixture
        .db
        .with(|db| {
            db.learn(
                SESSION,
                "chronic conditions",
                "chronic contusions",
                Verdict::Accepted,
                at,
            )
        })
        .unwrap();
    assert_eq!(run(&mut clean_up, &fixture), JobEnd::Done);
    let proposals = fixture.proposals();
    let added: Vec<(u64, &str, Outcome)> = proposals[2..]
        .iter()
        .map(|p| {
            (
                p.proposed.chunk.start.get(),
                p.proposed.term.as_str(),
                p.outcome,
            )
        })
        .collect();
    let written = fixture.revisions()[1];
    assert_eq!(
        added,
        [(CHUNK, "chronic contusions", Outcome::Applied(Some(written)))]
    );
    assert_eq!(
        fixture.shown(),
        [
            "patients with chronic conditions here",
            "more chronic contusions here"
        ]
    );
}

/// Acceptance (#319): a card the user hasn't reviewed, whose words a later
/// run fixes, is no longer a "to check" card and is kept; it takes no
/// place under the cap, so that run's own refused yes becomes the card.
/// Two chunks each have a yes the gate refuses: one card, one over the
/// cap. Pairs learned since apply a fix over both, and offer a yes the
/// gate refuses on other words.
#[test]
fn a_card_a_later_fix_covers_is_superseded() {
    let chunks = [
        "patients with chronic conditions here",
        "more chronic conditions here",
    ];
    let fixture = Fixture::new("superseded-card", &chunks, &["chronic kidney disease"]);
    let fake = Fake::saying_yes([
        ("chronic conditions", "chronic kidney disease"),
        ("chronic conditions", "chronic contusions"),
        ("patients", "haemoglobin"),
    ]);
    let mut clean_up = fixture.clean_up(Gives::Fake(fake));
    assert_eq!(run(&mut clean_up, &fixture), JobEnd::Done);
    let first = fixture.proposals();
    let outcomes: Vec<Outcome> = first.iter().map(|p| p.outcome).collect();
    assert_eq!(outcomes, [Outcome::Card, Outcome::OverCap]);
    let at = WallTime::from_unix_seconds(1_762_765_200).unwrap();
    fixture
        .db
        .with(|db| {
            db.learn(
                SESSION,
                "chronic conditions",
                "chronic contusions",
                Verdict::Accepted,
                at,
            )?;
            db.learn(SESSION, "patients", "haemoglobin", Verdict::Accepted, at)
        })
        .unwrap();
    assert_eq!(run(&mut clean_up, &fixture), JobEnd::Done);
    let proposals = fixture.proposals();
    // The first card is kept as it was recorded, but superseded.
    let mut was = first[0].clone();
    was.outcome = Outcome::Superseded;
    assert_eq!(unnumbered(&proposals[0]), unnumbered(&was));
    let written = fixture.revisions()[1];
    let added: Vec<(u64, &str, Outcome)> = proposals[2..]
        .iter()
        .map(|p| {
            (
                p.proposed.chunk.start.get(),
                p.proposed.term.as_str(),
                p.outcome,
            )
        })
        .collect();
    assert_eq!(
        added,
        [
            (0, "haemoglobin", Outcome::Card),
            (0, "chronic contusions", Outcome::Applied(Some(written))),
            (CHUNK, "chronic contusions", Outcome::Applied(Some(written))),
        ]
    );
    let cards = proposals
        .iter()
        .filter(|p| p.outcome == Outcome::Card)
        .count();
    assert_eq!(cards, 1);
    assert_eq!(
        fixture.shown(),
        [
            "patients with chronic contusions here",
            "more chronic contusions here"
        ]
    );
}

/// Acceptance: words a review holds don't stop the same words elsewhere in
/// the chunk being fixed. One chunk says "chronic conditions" twice; both
/// yeses are refused, the first as a card the user reviews, the second over
/// the cap. A pair learned since offers a new term on both: the reviewed
/// occurrence isn't asked, and the yes on the other is applied there.
#[test]
fn a_review_leaves_the_same_words_elsewhere_free_to_fix() {
    let chunks = ["chronic conditions here and chronic conditions there"];
    let fixture = Fixture::new("held-once", &chunks, &["chronic kidney disease"]);
    let fake = Fake::saying_yes([
        ("chronic conditions", "chronic kidney disease"),
        ("chronic conditions", "chronic contusions"),
    ]);
    let mut clean_up = fixture.clean_up(Gives::Fake(fake));
    assert_eq!(run(&mut clean_up, &fixture), JobEnd::Done);
    let first = fixture.proposals();
    let outcomes: Vec<Outcome> = first.iter().map(|p| p.outcome).collect();
    assert_eq!(outcomes, [Outcome::Card, Outcome::OverCap]);
    fixture
        .db
        .with(|db| db.review_proposal(first[0].id, Reviewed::Rejected))
        .unwrap();
    let at = WallTime::from_unix_seconds(1_762_765_200).unwrap();
    fixture
        .db
        .with(|db| {
            db.learn(
                SESSION,
                "chronic conditions",
                "chronic contusions",
                Verdict::Accepted,
                at,
            )
        })
        .unwrap();
    assert_eq!(run(&mut clean_up, &fixture), JobEnd::Done);
    // Placed at the free occurrence, the yes is applied rather than taken
    // for the reviewed one and stored as covered.
    let written = fixture.revisions()[1];
    let added: Vec<(WordSpan, Outcome)> = fixture.proposals()[2..]
        .iter()
        .map(|p| (p.proposed.words, p.outcome))
        .collect();
    assert_eq!(
        added,
        [(
            WordSpan::new(4, 5).unwrap(),
            Outcome::Applied(Some(written))
        )]
    );
    assert_eq!(
        fixture.shown(),
        ["chronic conditions here and chronic contusions there"]
    );
}

/// The candidates the fake decider was asked about, question by question.
fn asked_candidates(fake: &Fake) -> Vec<Vec<String>> {
    fake.log.candidates.lock().unwrap().clone()
}

/// Acceptance: where a chunk says the same words twice and both are
/// asked, each candidate names which time it's about, so the two read
/// differently.
#[test]
fn the_same_words_twice_are_asked_as_two_times() {
    let chunks = ["chronic conditions here and chronic conditions there"];
    let fixture = Fixture::new("asked-twice", &chunks, &["chronic kidney disease"]);
    let fake = Fake::saying_yes([]);
    let mut clean_up = fixture.clean_up(Gives::Fake(fake.clone()));
    assert_eq!(run(&mut clean_up, &fixture), JobEnd::Done);
    assert_eq!(
        asked_candidates(&fake),
        [[
            "chronic conditions -> chronic kidney disease (1 of 2)",
            "chronic conditions -> chronic kidney disease (2 of 2)",
        ]]
    );
}

/// Acceptance: where a review holds one time the words occur, the one
/// asked about still says it's the second of two, since the decider reads
/// both in the chunk.
#[test]
fn a_time_asked_beside_a_held_one_names_its_place() {
    let chunks = ["chronic conditions here and chronic conditions there"];
    let fixture = Fixture::new("asked-beside-held", &chunks, &["chronic kidney disease"]);
    let fake = Fake::saying_yes([("chronic conditions", "chronic kidney disease")]);
    let mut clean_up = fixture.clean_up(Gives::Fake(fake.clone()));
    assert_eq!(run(&mut clean_up, &fixture), JobEnd::Done);
    let first = fixture.proposals();
    fixture
        .db
        .with(|db| db.review_proposal(first[0].id, Reviewed::Rejected))
        .unwrap();
    let at = WallTime::from_unix_seconds(1_762_765_200).unwrap();
    fixture
        .db
        .with(|db| {
            db.learn(
                SESSION,
                "chronic conditions",
                "chronic contusions",
                Verdict::Accepted,
                at,
            )
        })
        .unwrap();
    assert_eq!(run(&mut clean_up, &fixture), JobEnd::Done);
    // The second run asks only about the time no review holds.
    assert_eq!(
        asked_candidates(&fake).last().unwrap(),
        &["chronic conditions -> chronic contusions (2 of 2)"]
    );
}

/// A run cut off before placing leaves its fixes applied but not yet
/// written; they hold their words all the same, so a term learned since
/// that overlaps one isn't asked, and the next run writes the fix.
#[test]
fn an_unwritten_fix_holds_its_words() {
    let fixture = Fixture::new("unwritten", &["take amylo diping daily"], &["amlodipine"]);
    let fake = Fake::saying_yes([
        ("amylo diping", "amlodipine"),
        ("diping daily", "dipping daily"),
    ])
    .flagging_after(1);
    let log = Arc::clone(&fake.log);
    let mut clean_up = fixture.clean_up(Gives::Fake(fake.clone()));
    let stop = || log.flag.load(Ordering::SeqCst);
    assert_eq!(
        run_with(&mut clean_up, &fixture, &stop),
        JobEnd::Waiting(None)
    );
    assert_eq!(fixture.proposals()[0].outcome, Outcome::Applied(None));
    let at = WallTime::from_unix_seconds(1_762_765_200).unwrap();
    fixture
        .db
        .with(|db| {
            db.learn(
                SESSION,
                "diping daily",
                "dipping daily",
                Verdict::Accepted,
                at,
            )
        })
        .unwrap();
    assert_eq!(run(&mut clean_up, &fixture), JobEnd::Done);
    assert_eq!(fake.questions(), 1);
    assert_eq!(fixture.proposals().len(), 1);
    assert_eq!(fixture.shown(), ["take amlodipine daily"]);
}

/// Acceptance: the card cap holds on a recording with many signals, and
/// the cards are the best ranked. Twenty-two minutes of final text allows
/// five cards; eleven yeses the gate refuses are the signals.
#[test]
fn the_card_cap_holds_on_many_signals() {
    let mut chunks: Vec<String> = (0..44).map(|i| format!("nothing here {i}")).collect();
    let signals = 11;
    for i in 0..signals {
        chunks[i * 4] = format!("chunk {i} with chronic conditions here");
    }
    let chunks: Vec<&str> = chunks.iter().map(String::as_str).collect();
    let fixture = Fixture::new("cap", &chunks, &["chronic kidney disease"]);
    // The same span, term and answer in every chunk, so they rank by
    // place; the ranking's other keys are `cards`' tests.
    let fake =
        Fake::with_probabilities([("chronic conditions", "chronic kidney disease", Some(0.5))]);
    let mut clean_up = fixture.clean_up(Gives::Fake(fake));
    assert_eq!(run(&mut clean_up, &fixture), JobEnd::Done);
    let proposals = fixture.proposals();
    assert_eq!(proposals.len(), signals);
    let cards: Vec<u64> = proposals
        .iter()
        .filter(|p| p.outcome == Outcome::Card)
        .map(|p| p.proposed.chunk.start.get() / CHUNK)
        .collect();
    // 44 chunks of 30 s is 22 minutes: five cards. With every signal
    // equal, the earliest in the session rank first.
    assert_eq!(cards, [0, 4, 8, 12, 16]); // check-bound
    let over = proposals
        .iter()
        .filter(|p| p.outcome == Outcome::OverCap)
        .count();
    assert_eq!(over, signals - 5);
}

/// A session with no final text has nothing to clean up.
#[test]
fn a_session_with_no_final_text_is_done_at_once() {
    let fixture = Fixture::new("empty", &[], &["amlodipine"]);
    let fake = Fake::saying_yes([]);
    let mut clean_up = fixture.clean_up(Gives::Fake(fake.clone()));
    assert_eq!(run(&mut clean_up, &fixture), JobEnd::Done);
    assert_eq!(fake.questions(), 0);
}

/// A pack the session recorded that isn't installed fails the job,
/// naming it.
#[test]
fn a_missing_pack_fails_the_job() {
    let fixture = Fixture::new("missing-pack", &[AMLODIPINE], &["amlodipine"]);
    let sources = FakeSources {
        gives: Gives::Fake(Fake::saying_yes([])),
        packs: Vec::new(),
        precheck: Precheck::Off,
    };
    let mut clean_up = CleanUp::new(Box::new(sources), SampleRate::SPEECH, Loading::default());
    let end = run(&mut clean_up, &fixture);
    assert_eq!(
        end,
        JobEnd::Failed(
            "the library database failed: session 1 used pack terms 1, which is not installed as it was then"
                .to_owned()
        )
    );
}

/// The lookup's terms: a learned pair is an alias of a pack's term, and a
/// term only the learned pairs give comes from them.
#[test]
fn learned_pairs_join_the_vocabulary() {
    let fixture = Fixture::new("vocabulary", &[AMLODIPINE], &["amlodipine"]);
    let at = WallTime::from_unix_seconds(1_762_765_200).unwrap();
    let terms = fixture
        .db
        .with(|db| {
            db.learn(SESSION, "a dlp one", "GLP-1", Verdict::Accepted, at)?;
            db.learn(SESSION, "amylo", "amlodipine", Verdict::Accepted, at)?;
            db.session_terms(SESSION, std::slice::from_ref(&fixture.pack))
        })
        .unwrap();
    let (terms, origins) = vocabulary(&terms, "en");
    let listed: Vec<(&str, Vec<&str>)> = terms
        .iter()
        .map(|t| {
            (
                t.term.as_str(),
                t.aliases.iter().map(String::as_str).collect(),
            )
        })
        .collect();
    assert_eq!(
        listed,
        [
            ("amlodipine", vec![]),
            ("GLP-1", vec!["a dlp one"]),
            ("amlodipine", vec!["amylo"]),
        ]
    );
    assert_eq!(origins.get("GLP-1"), Some(&Origin::Learned));
    assert!(matches!(
        origins.get("amlodipine"),
        Some(Origin::Pack { .. })
    ));
}

/// The recording's length for the cap is the longest track's span of
/// final text.
#[test]
fn the_recording_is_as_long_as_its_longest_track() {
    let fixture = Fixture::new("length", &["a b", "c d", "e f"], &[]);
    let lines = fixture
        .db
        .with(|db| db.revision(SESSION, RevisionNumber::FINAL))
        .unwrap();
    assert_eq!(
        recorded(&lines, SampleRate::SPEECH),
        Duration::from_secs(90)
    );
    assert_eq!(recorded(&[], SampleRate::SPEECH), Duration::ZERO);
}

/// Acceptance (#349): a run notes its local decider loading while its
/// first question is asked, which is when the model loads, and not for the
/// questions after it or once the run is over.
#[test]
fn a_run_notes_its_decider_loading_for_its_first_question() {
    // Two chunks, so the run asks two questions.
    let fixture = Fixture::new("loading", &[AMLODIPINE, AMLODIPINE], &["amlodipine"]);
    let loading = Loading::default();
    let fake = Fake::saying_yes([]).watching(&loading, SESSION);
    let sources = FakeSources {
        gives: Gives::Fake(fake.clone()),
        packs: vec![fixture.pack.clone()],
        precheck: Precheck::Off,
    };
    let mut clean_up = CleanUp::new(Box::new(sources), SampleRate::SPEECH, loading.clone());
    assert_eq!(run(&mut clean_up, &fixture), JobEnd::Done);
    let model = fake::fake_by().model;
    assert_eq!(*fake.log.loading.lock().unwrap(), [Some(model), None]);
    assert_eq!(loading.model(SESSION), None);
}

/// A decider stopped mid-question (a recording started while it
/// answered) ends the run waiting, storing nothing for that chunk, which
/// the next run asks again.
#[test]
fn a_decider_stopped_mid_question_stores_nothing_for_it() {
    let fixture = Fixture::new("stopped-mid", &[AMLODIPINE], &["amlodipine"]);
    let fake = Fake::saying_yes([("amylo diping", "amlodipine")]).with_trouble(0, Trouble::Stopped);
    let mut clean_up = fixture.clean_up(Gives::Fake(fake.clone()));
    assert_eq!(run(&mut clean_up, &fixture), JobEnd::Waiting(None));
    assert_eq!(fixture.proposals(), []);
    assert_eq!(run(&mut clean_up, &fixture), JobEnd::Done);
    assert_eq!(fake.questions(), 2);
    assert_eq!(fixture.shown(), ["start amlodipine daily"]);
}

#[path = "bench.rs"]
mod bench;

#[path = "precheck_tests.rs"]
mod precheck;

/// A decider's earlier failure is cleared once, after its first real
/// answer: not after an answer that couldn't be read, and not again.
#[test]
fn an_earlier_failure_is_cleared_once_the_decider_answers() {
    let chunks = [
        AMLODIPINE,
        "then amylo diping again",
        "amylo diping once more",
    ];
    let fixture = Fixture::new("cleared-once", &chunks, &["amlodipine"]);
    let fake = Fake::saying_yes([("amylo diping", "amlodipine")]).with_trouble(0, Trouble::Failed);
    let mut clean_up = fixture.clean_up(Gives::Fake(fake.clone()));
    assert_eq!(run_noting_answers(&mut clean_up, &fixture, &fake), [2]);
}

/// Each proposal records the thresholds it was decided under.
#[test]
fn proposals_record_their_thresholds() {
    let fixture = Fixture::new("thresholds", &[AMLODIPINE], &["amlodipine"]);
    let fake = Fake::saying_yes([("amylo diping", "amlodipine")]);
    let mut clean_up = fixture.clean_up(Gives::Fake(fake));
    assert_eq!(run(&mut clean_up, &fixture), JobEnd::Done);
    assert_eq!(
        fixture.proposals()[0].proposed.thresholds,
        "similarity_min=0.6;keep=0.58;keep_rare=0.42;max_candidates=6;known_zipf=1.5;yes_min=0.85;card_every_s=300;\
         precheck=off"
    );
}

/// A scored candidate keeps its scores, and whether it cleared the
/// rare-word bar.
#[test]
fn a_scored_candidate_keeps_its_scores_and_bar() {
    let score = |bar| nota_checks::Score {
        total: 0.8,
        sounds: 0.7,
        trigrams: 0.6,
        jaro_winkler: 0.9,
        bar,
    };
    let stored = |rare| nota_store::Found::Scored {
        score: 0.8,
        sounds: 0.7,
        trigrams: 0.6,
        jaro_winkler: 0.9,
        rare,
    };
    assert_eq!(found(Matched::Scored(score(Bar::Rare))), stored(true));
    assert_eq!(found(Matched::Scored(score(Bar::Usual))), stored(false));
    assert_eq!(found(Matched::Alias), nota_store::Found::Alias);
}

const STATINS: &str = "start the stat ins";

/// Acceptance: a difference the hotword pass heard that brings in a term
/// is asked about with the boosted words, gated with them as the
/// replacement, and applied on a yes; its proposal is the diff's, naming
/// the term and the rewritten words.
#[test]
fn a_hotword_offer_is_asked_gated_and_applied() {
    // "sttn" is too short for the lookup to offer, and not a known word, so
    // a yes on it can be applied.
    let fixture = Fixture::new("hotword-applied", &["start the sttn"], &["statins"]);
    fixture.boosted(&[Some("start the Statins")]);
    let fake = Fake::saying_yes([("sttn", "Statins")]);
    let mut clean_up = fixture.clean_up(Gives::Fake(fake.clone()));
    assert_eq!(run(&mut clean_up, &fixture), JobEnd::Done);
    // The lookup offers nothing here: the one question is the diff's.
    assert_eq!(asked(&fake), [["sttn -> Statins"]]);
    assert_eq!(fixture.shown(), ["start the Statins"]);
    let proposals = fixture.proposals();
    let [p] = &proposals[..] else {
        panic!("{proposals:?}")
    };
    assert_eq!(
        (
            p.proposed.heard.as_str(),
            p.proposed.term.as_str(),
            p.proposed.replacement.as_str(),
            p.proposed.found,
        ),
        ("sttn", "statins", "Statins", nota_store::Found::Hotword)
    );
    assert!(matches!(p.outcome, Outcome::Applied(Some(_))), "{p:?}");
    assert!(matches!(
        p.proposed.origin,
        Origin::Pack { ref name, .. } if name == "terms"
    ));
}

/// The gate looks for the term's listed word in a diff's replacement, not
/// the whole term: a term of two words can come in by one.
#[test]
fn a_hotword_offer_of_one_word_of_a_term_passes_the_gate() {
    let fixture = Fixture::new("hotword-word", &["the very coze legs"], &["varicose veins"]);
    fixture.boosted(&[Some("the varicose legs")]);
    let fake = Fake::saying_yes([("very coze", "varicose")]);
    let mut clean_up = fixture.clean_up(Gives::Fake(fake));
    assert_eq!(run(&mut clean_up, &fixture), JobEnd::Done);
    assert_eq!(fixture.shown(), ["the varicose legs"]);
    assert_eq!(fixture.proposals()[0].proposed.term, "varicose veins");
}

/// A yes on a diff's offer that the gate refuses changes nothing: here the
/// lookup's fix on overlapping words, a pair the user taught, is placed
/// first, so the diff's is refused as already changed, and is a card.
#[test]
fn a_hotword_offer_the_gate_refuses_changes_nothing() {
    let fixture = Fixture::new("hotword-refused", &["check the samples now"], &["sampler"]);
    learn(&fixture, "samples now", "sampler");
    fixture.boosted(&[Some("check the sampler now")]);
    let fake = Fake::saying_yes([("samples now", "sampler"), ("samples", "samplers")]);
    let mut clean_up = fixture.clean_up(Gives::Fake(fake.clone()));
    assert_eq!(run(&mut clean_up, &fixture), JobEnd::Done);
    assert_eq!(
        asked(&fake),
        [["samples now -> sampler", "samples -> samplers"]]
    );
    let proposals = fixture.proposals();
    let [lookup, diff] = &proposals[..] else {
        panic!("{proposals:?}")
    };
    assert!(
        matches!(lookup.outcome, Outcome::Applied(Some(_))),
        "{lookup:?}"
    );
    assert_eq!(diff.proposed.found, nota_store::Found::Hotword);
    assert!(
        matches!(
            diff.decided,
            Decided::Refused {
                rule: Refusal::AlreadyChanged,
                ..
            }
        ),
        "{diff:?}"
    );
    assert_eq!(fixture.shown(), ["check the sampler"]);
}

/// A yes on a diff's offer is placed at the words the diff named: here the
/// beam changed the second "sttn" of two, and the fix goes there, not
/// at the first, which the lookup also offered and the decider said no to.
#[test]
fn a_hotword_offer_is_placed_at_its_own_words() {
    let text = "stop the sttn now and start the sttn later";
    let fixture = Fixture::new("hotword-repeated", &[text], &["statins"]);
    fixture.boosted(&[Some("stop the sttn now and start the statins later")]);
    let fake = Fake::saying_yes([("sttn", "statins")]);
    let mut clean_up = fixture.clean_up(Gives::Fake(fake.clone()));
    assert_eq!(run(&mut clean_up, &fixture), JobEnd::Done);
    // The lookup's own offer, on the first "sttn now", is a no.
    assert_eq!(
        asked(&fake),
        [["sttn now -> statins", "sttn -> statins (2 of 2)"]]
    );
    let proposals = fixture.proposals();
    let [_, p] = &proposals[..] else {
        panic!("{proposals:?}")
    };
    assert_eq!(p.proposed.found, nota_store::Found::Hotword);
    assert_eq!(p.proposed.words, WordSpan::new(7, 7).unwrap());
    assert!(matches!(p.outcome, Outcome::Applied(Some(_))), "{p:?}");
    assert_eq!(
        fixture.shown(),
        ["stop the sttn now and start the statins later"]
    );
}

/// A chunk's question holds at most the decider's limit of candidates:
/// the lookup's come first and the diff's fill what's left, so a chunk
/// with more differences is still asked about.
#[test]
fn a_chunks_hotword_offers_fit_one_question() {
    let max = nota_core::decide::MAX_CANDIDATES;
    let heard: Vec<String> = (0..=max).map(|n| format!("w{n} stat ins")).collect();
    let boosted: Vec<String> = (0..=max).map(|n| format!("w{n} statins")).collect();
    let heard = heard.join(" ");
    let fixture = Fixture::new("hotword-many", &[heard.as_str()], &["statins"]);
    fixture.boosted(&[Some(boosted.join(" ").as_str())]);
    let fake = Fake::saying_yes([]);
    let mut clean_up = fixture.clean_up(Gives::Fake(fake.clone()));
    assert_eq!(run(&mut clean_up, &fixture), JobEnd::Done);
    let questions = asked(&fake);
    assert_eq!(questions.len(), 1, "{questions:?}");
    assert_eq!(questions[0].len(), max);
}

/// A diff's offer too long for the decider's question is left out alone:
/// the chunk's lookup offers are still asked about.
#[test]
fn a_hotword_offer_too_long_to_ask_leaves_the_lookups() {
    let heard: Vec<String> = (0..45).map(|n| format!("k{n:03}")).collect();
    let mut boosted: Vec<String> = (0..44).map(|n| format!("q{n:03}")).collect();
    boosted.push("statins".to_owned());
    let heard = format!("amylo diping {}", heard.join(" "));
    let boosted = format!("amylo diping {}", boosted.join(" "));
    let fixture = Fixture::new(
        "hotword-too-long",
        &[heard.as_str()],
        &["amlodipine", "statins"],
    );
    fixture.boosted(&[Some(boosted.as_str())]);
    let fake = Fake::saying_yes([]);
    let mut clean_up = fixture.clean_up(Gives::Fake(fake.clone()));
    assert_eq!(run(&mut clean_up, &fixture), JobEnd::Done);
    assert_eq!(asked(&fake), [["amylo diping -> amlodipine"]]);
}

/// A difference the lookup offered already (the same words and term) is
/// asked about once, as the lookup's.
#[test]
fn a_hotword_offer_the_lookup_made_is_asked_once() {
    let text = "take the metro pro lol daily";
    let fixture = Fixture::new("hotword-dedup", &[text], &["metoprolol"]);
    fixture.boosted(&[Some("take the metoprolol daily")]);
    let fake = Fake::saying_yes([]);
    let mut clean_up = fixture.clean_up(Gives::Fake(fake.clone()));
    assert_eq!(run(&mut clean_up, &fixture), JobEnd::Done);
    assert_eq!(asked(&fake), [["metro pro lol -> metoprolol"]]);
    let proposals = fixture.proposals();
    let [p] = &proposals[..] else {
        panic!("{proposals:?}")
    };
    assert_ne!(p.proposed.found, nota_store::Found::Hotword);
}

/// A term the user rejected for a span isn't offered there by the diff
/// either.
#[test]
fn a_rejected_pair_isnt_offered_by_the_diff() {
    let fixture = Fixture::new("hotword-rejected", &[STATINS], &["statins"]);
    fixture.boosted(&[Some("start the statins")]);
    let at = WallTime::from_unix_seconds(1_762_765_200).unwrap();
    fixture
        .db
        .with(|db| db.learn(SESSION, "stat ins", "statins", Verdict::Rejected, at))
        .unwrap();
    let fake = Fake::saying_yes([("stat ins", "statins")]);
    let mut clean_up = fixture.clean_up(Gives::Fake(fake.clone()));
    assert_eq!(run(&mut clean_up, &fixture), JobEnd::Done);
    assert_eq!(fake.questions(), 0);
    assert_eq!(fixture.proposals(), []);
}

/// Clean-up waits while the session's hotword pass is still to finish,
/// whatever holds it up, short of no engine at all
/// (`clean_up_goes_on_without_a_hotword_pass_that_has_no_engine`) or one
/// that keeps failing.
#[test]
fn the_job_waits_for_the_hotword_pass() {
    let fixture = Fixture::new("waits-hotword", &[STATINS], &["statins"]);
    let fake = Fake::saying_yes([]);
    let mut clean_up = fixture.clean_up(Gives::Fake(fake.clone()));
    let id = fixture.job(JobKind::HotwordPass);
    let states = [
        JobEnd::Waiting(Some(Wait::FinalText)),
        JobEnd::EngineDown("gone".to_owned()),
    ];
    for end in &states {
        fixture.end(JobKind::HotwordPass, end);
        assert_eq!(
            clean_up.lacks(&fixture.db, SESSION),
            Some(Wait::HotwordText)
        );
        assert_eq!(
            run(&mut clean_up, &fixture),
            JobEnd::Waiting(Some(Wait::HotwordText))
        );
    }
    // Running, and retrying its engine while it runs.
    fixture.end(JobKind::HotwordPass, &JobEnd::Waiting(None));
    fixture.db.with(|db| db.start_job(id)).unwrap();
    assert_eq!(
        clean_up.lacks(&fixture.db, SESSION),
        Some(Wait::HotwordText)
    );
    assert_eq!(
        run(&mut clean_up, &fixture),
        JobEnd::Waiting(Some(Wait::HotwordText))
    );
    fixture.db.with(|db| db.engine_down(id, "gone")).unwrap();
    assert_eq!(
        clean_up.lacks(&fixture.db, SESSION),
        Some(Wait::HotwordText)
    );
    assert_eq!(fake.questions(), 0);
}

/// A failed hotword pass doesn't hold clean-up up: it goes on with the
/// lookup alone, leaving out whatever text the pass stored.
#[test]
fn a_failed_hotword_pass_leaves_only_the_lookup() {
    let fixture = Fixture::new("hotword-failed", &[STATINS], &["statins"]);
    fixture.boosted(&[Some("start the Statins")]);
    fixture.end(JobKind::HotwordPass, &JobEnd::Failed("it broke".to_owned()));
    let fake = Fake::saying_yes([("stat ins", "Statins")]);
    let mut clean_up = fixture.clean_up(Gives::Fake(fake.clone()));
    assert_eq!(clean_up.lacks(&fixture.db, SESSION), None);
    assert_eq!(run(&mut clean_up, &fixture), JobEnd::Done);
    assert_eq!(fake.questions(), 0);
    assert_eq!(fixture.shown(), [STATINS]);
}

/// Acceptance (#297): a hotword pass whose engine keeps failing holds
/// clean-up up only until [`HOTWORD_DOWN_RUNS`] of its runs in a row have
/// ended with its engine down, as the store counts them; then clean-up runs
/// with the lookup alone, its wait and its run agreeing at each count. A
/// pause doesn't count, and a pass that finishes starts the count again.
#[test]
fn clean_up_goes_on_without_a_hotword_pass_whose_engine_keeps_failing() {
    let fixture = Fixture::new("hotword-down", &[AMLODIPINE], &["amlodipine"]);
    let fake = Fake::saying_yes([("amylo diping", "amlodipine")]);
    let mut clean_up = fixture.clean_up(Gives::Fake(fake.clone()));
    let down = JobEnd::EngineDown("stalled".into());
    for _ in 1..HOTWORD_DOWN_RUNS {
        fixture.end(JobKind::HotwordPass, &down);
        // A pause between runs says nothing about the engine.
        fixture.end(JobKind::HotwordPass, &JobEnd::Waiting(None));
        assert_eq!(
            clean_up.lacks(&fixture.db, SESSION),
            Some(Wait::HotwordText)
        );
        assert_eq!(
            run(&mut clean_up, &fixture),
            JobEnd::Waiting(Some(Wait::HotwordText))
        );
    }
    assert_eq!(fake.questions(), 0);
    fixture.end(JobKind::HotwordPass, &down);
    assert_eq!(clean_up.lacks(&fixture.db, SESSION), None);
    // A clean-up made afresh, as after a restart, goes on all the same:
    // the count is the store's.
    let mut fresh = fixture.clean_up(Gives::Fake(fake));
    assert_eq!(run(&mut fresh, &fixture), JobEnd::Done);
    assert_eq!(fixture.shown(), ["start amlodipine daily"]);
    // A pass that finishes starts the count again: a later failing pass
    // is waited for afresh.
    fixture.end(JobKind::HotwordPass, &JobEnd::Done);
    fixture.end(JobKind::HotwordPass, &down);
    assert_eq!(
        clean_up.lacks(&fixture.db, SESSION),
        Some(Wait::HotwordText)
    );
}

/// Acceptance (#297): once a hotword pass clean-up went on without
/// finishes, clean-up runs again and adds the pass's candidates, without
/// proposing a lookup candidate twice, nor a difference the lookup also
/// offers.
#[test]
fn a_hotword_pass_that_finishes_later_adds_only_its_own_candidates() {
    let metoprolol = "take the metro pro lol daily";
    let fixture = Fixture::new(
        "hotword-later",
        &[metoprolol, STATINS],
        &["metoprolol", "statins"],
    );
    for _ in 0..HOTWORD_DOWN_RUNS {
        fixture.end(JobKind::HotwordPass, &JobEnd::EngineDown("stalled".into()));
    }
    let fake = Fake::saying_yes([]);
    let mut clean_up = fixture.clean_up(Gives::Fake(fake.clone()));
    assert_eq!(run(&mut clean_up, &fixture), JobEnd::Done);
    assert_eq!(asked(&fake), [["metro pro lol -> metoprolol"]]);
    fixture.end(JobKind::CleanUp, &JobEnd::Done);

    // The pass finishes: its texts are stored, and it ends done.
    fixture.boosted(&[Some("take the metoprolol daily"), Some("start the statins")]);
    fixture.end(JobKind::HotwordPass, &JobEnd::Done);
    let state = job_state(&fixture.db, SESSION, JobKind::CleanUp);
    assert_eq!(state.unwrap(), Some(JobState::Waiting(None)));
    assert_eq!(clean_up.lacks(&fixture.db, SESSION), None);
    assert_eq!(run(&mut clean_up, &fixture), JobEnd::Done);
    // Only the difference no lookup offered is asked about this time.
    assert_eq!(
        asked(&fake),
        [["metro pro lol -> metoprolol"], ["stat ins -> statins"]]
    );
    let found: Vec<(String, nota_store::Found)> = fixture
        .proposals()
        .into_iter()
        .map(|p| (p.proposed.term, p.proposed.found))
        .collect();
    let [(first, lookup), (second, hotword)] = &found[..] else {
        panic!("{found:?}")
    };
    assert_eq!((first.as_str(), second.as_str()), ("metoprolol", "statins"));
    assert_ne!(*lookup, nota_store::Found::Hotword);
    assert_eq!(*hotword, nota_store::Found::Hotword);
}

/// Teaches the session that `heard` was meant as `term`, as a review
/// would: the lookup offers the pair on the next run.
fn learn(fixture: &Fixture, heard: &str, term: &str) {
    let at = WallTime::from_unix_seconds(1_762_765_200).unwrap();
    fixture
        .db
        .with(|db| db.learn(SESSION, heard, term, Verdict::Accepted, at))
        .unwrap();
}

/// Runs clean-up once over the fixture's session with a decider that says
/// yes to `heard -> term` alone.
fn run_saying_yes(fixture: &Fixture, heard: &str, term: &str) {
    let fake = Fake::saying_yes([(heard, term)]);
    let mut clean_up = fixture.clean_up(Gives::Fake(fake));
    assert_eq!(run(&mut clean_up, fixture), JobEnd::Done);
}

/// The decision stored on the session's proposal of `heard -> term`.
fn decided_on(fixture: &Fixture, heard: &str, term: &str) -> Decided {
    let proposals = fixture.proposals();
    let found = proposals
        .iter()
        .find(|p| p.proposed.heard == heard && p.proposed.term == term);
    found.map_or_else(|| panic!("{proposals:?}"), |p| p.decided.clone())
}

/// Acceptance (#322): a later run's yes that would read words twice beside
/// a fix an earlier run applied is refused for reading twice, and the
/// text is left as the earlier run made it.
#[test]
fn a_later_yes_that_reads_twice_after_an_earlier_fix_is_refused() {
    let fixture = Fixture::new(
        "twice-after",
        &["the tyype two diabetes clinic"],
        &["amlodipine"],
    );
    learn(&fixture, "tyype", "type");
    run_saying_yes(&fixture, "tyype", "type");
    assert_eq!(fixture.shown(), ["the type two diabetes clinic"]);
    // A second run, after a new pair, sees the first run's fix only in
    // the store: it must still read "type" before the new fix.
    learn(&fixture, "two diabetes", "type 2 diabetes");
    run_saying_yes(&fixture, "two diabetes", "type 2 diabetes");
    assert!(
        matches!(
            decided_on(&fixture, "two diabetes", "type 2 diabetes"),
            Decided::Refused {
                rule: Refusal::ReadsTwice,
                ..
            }
        ),
        "{:?}",
        fixture.proposals()
    );
    assert_eq!(fixture.shown(), ["the type two diabetes clinic"]);
}

/// Acceptance (#322), the other order: a later run's fix that would make
/// an earlier run's fix read words twice is refused too, though it reads
/// none twice itself.
#[test]
fn a_later_yes_that_makes_an_earlier_fix_read_twice_is_refused() {
    let fixture = Fixture::new(
        "twice-before",
        &["the tyype two diabetes clinic"],
        &["amlodipine"],
    );
    learn(&fixture, "two diabetes", "type 2 diabetes");
    run_saying_yes(&fixture, "two diabetes", "type 2 diabetes");
    assert_eq!(fixture.shown(), ["the tyype type 2 diabetes clinic"]);
    learn(&fixture, "tyype", "type");
    run_saying_yes(&fixture, "tyype", "type");
    assert!(
        matches!(
            decided_on(&fixture, "tyype", "type"),
            Decided::Refused {
                rule: Refusal::ReadsTwice,
                ..
            }
        ),
        "{:?}",
        fixture.proposals()
    );
    assert_eq!(fixture.shown(), ["the tyype type 2 diabetes clinic"]);
}

/// Acceptance (#322), the twin: the same later yes beside other words
/// than the earlier fix's is applied, with the earlier fix kept.
#[test]
fn a_later_yes_beside_other_words_than_an_earlier_fix_is_applied() {
    let fixture = Fixture::new("twice-apart", &["a tyype of two diabetes"], &["amlodipine"]);
    learn(&fixture, "tyype", "type");
    run_saying_yes(&fixture, "tyype", "type");
    learn(&fixture, "two diabetes", "type 2 diabetes");
    run_saying_yes(&fixture, "two diabetes", "type 2 diabetes");
    assert!(
        matches!(
            decided_on(&fixture, "two diabetes", "type 2 diabetes"),
            Decided::Applied { .. }
        ),
        "{:?}",
        fixture.proposals()
    );
    assert_eq!(fixture.shown(), ["a type of type 2 diabetes"]);
}

/// Whether `fixture`'s proposal of `heard -> term` was refused for
/// reading twice.
fn refused_as_reading_twice(fixture: &Fixture, heard: &str, term: &str) -> bool {
    matches!(
        decided_on(fixture, heard, term),
        Decided::Refused {
            rule: Refusal::ReadsTwice,
            ..
        }
    )
}

/// Acceptance (#331): in one run, a yes opening a chunk that would repeat
/// the word a fix just put at the end of the chunk before it is refused
/// for reading twice: the run reads its own fixes beside the next chunk.
#[test]
fn a_yes_that_reads_twice_after_the_chunk_before_in_one_run_is_refused() {
    let fixture = Fixture::new(
        "twice-across-one-run",
        &["she has tyype", "two diabetes daily"],
        &["amlodipine"],
    );
    learn(&fixture, "tyype", "type");
    learn(&fixture, "two diabetes", "type 2 diabetes");
    let fake = Fake::saying_yes([("tyype", "type"), ("two diabetes", "type 2 diabetes")]);
    let mut clean_up = fixture.clean_up(Gives::Fake(fake));
    assert_eq!(run(&mut clean_up, &fixture), JobEnd::Done);
    assert!(
        refused_as_reading_twice(&fixture, "two diabetes", "type 2 diabetes"),
        "{:?}",
        fixture.proposals()
    );
    assert_eq!(fixture.shown(), ["she has type", "two diabetes daily"]);
}

/// Acceptance (#331), across runs and the other way: a later run's yes
/// at the end of a chunk that would make an earlier run's fix opening the
/// next chunk read twice is refused, though it reads nothing twice itself.
#[test]
fn a_later_yes_that_makes_the_next_chunks_fix_read_twice_is_refused() {
    let fixture = Fixture::new(
        "twice-across-runs",
        &["she has tyype", "two diabetes daily"],
        &["amlodipine"],
    );
    learn(&fixture, "two diabetes", "type 2 diabetes");
    run_saying_yes(&fixture, "two diabetes", "type 2 diabetes");
    assert_eq!(fixture.shown(), ["she has tyype", "type 2 diabetes daily"]);
    learn(&fixture, "tyype", "type");
    run_saying_yes(&fixture, "tyype", "type");
    assert!(
        refused_as_reading_twice(&fixture, "tyype", "type"),
        "{:?}",
        fixture.proposals()
    );
    assert_eq!(fixture.shown(), ["she has tyype", "type 2 diabetes daily"]);
}

/// Acceptance (#331), the twin: the same yeses beside other words across
/// the edge are both applied, in one run.
#[test]
fn yeses_beside_other_words_across_the_edge_are_applied() {
    let fixture = Fixture::new(
        "apart-across",
        &["she has a tyype", "of two diabetes"],
        &["amlodipine"],
    );
    learn(&fixture, "tyype", "type");
    learn(&fixture, "two diabetes", "type 2 diabetes");
    let fake = Fake::saying_yes([("tyype", "type"), ("two diabetes", "type 2 diabetes")]);
    let mut clean_up = fixture.clean_up(Gives::Fake(fake));
    assert_eq!(run(&mut clean_up, &fixture), JobEnd::Done);
    assert_eq!(fixture.shown(), ["she has a type", "of type 2 diabetes"]);
}

/// A yes the decider turned down puts nothing in place: the chunk after
/// it is gated beside the words as heard, so a yes there that would have
/// repeated the fix turned down is applied.
#[test]
fn a_yes_after_a_no_in_the_chunk_before_is_applied() {
    let fixture = Fixture::new(
        "no-then-yes",
        &["she has tyype", "two diabetes daily"],
        &["amlodipine"],
    );
    learn(&fixture, "tyype", "type");
    learn(&fixture, "two diabetes", "type 2 diabetes");
    // Both are offered; only the second is said yes to.
    run_saying_yes(&fixture, "two diabetes", "type 2 diabetes");
    assert!(
        matches!(decided_on(&fixture, "tyype", "type"), Decided::No { .. }),
        "{:?}",
        fixture.proposals()
    );
    assert_eq!(fixture.shown(), ["she has tyype", "type 2 diabetes daily"]);
}

/// The outcome of `fixture`'s proposal of `heard -> term`.
fn outcome_of(fixture: &Fixture, heard: &str, term: &str) -> Outcome {
    let proposals = fixture.proposals();
    let found = proposals
        .iter()
        .find(|p| p.proposed.heard == heard && p.proposed.term == term);
    found.map_or_else(|| panic!("{proposals:?}"), |p| p.outcome)
}

/// Runs clean-up twice over the chunks `chunks`: first saying yes to "tapir
/// -> type", which the gate refuses as too unlike to apply, so it is shown
/// as a card at the end of the first chunk; then, with a new pair, saying
/// yes to "two diabetes -> type 2 diabetes" in the second.
fn card_then_fix_beside(name: &str, chunks: &[&str]) -> Fixture {
    let fixture = Fixture::new(name, chunks, &["amlodipine"]);
    learn(&fixture, "tapir", "type");
    run_saying_yes(&fixture, "tapir", "type");
    assert_eq!(outcome_of(&fixture, "tapir", "type"), Outcome::Card);
    learn(&fixture, "two diabetes", "type 2 diabetes");
    run_saying_yes(&fixture, "two diabetes", "type 2 diabetes");
    fixture
}

/// Acceptance (#333), through runs: a card the user hasn't reviewed whose
/// reading a later run's fix just across the chunk's edge would make read
/// words twice ("type" before "type 2 diabetes") is superseded at that
/// run's end.
#[test]
fn a_card_a_later_runs_fix_beside_it_would_make_read_twice_is_superseded() {
    let fixture = card_then_fix_beside("card-beside", &["she has tapir", "two diabetes daily"]);
    assert_eq!(fixture.shown(), ["she has tapir", "type 2 diabetes daily"]);
    assert_eq!(outcome_of(&fixture, "tapir", "type"), Outcome::Superseded);
}

/// Acceptance (#333), the twin: with a word between the card and the
/// later fix, the card reads nothing twice and stays shown.
#[test]
fn a_card_apart_from_a_later_runs_fix_stays_shown() {
    let fixture = card_then_fix_beside("card-apart", &["she has tapir", "of two diabetes"]);
    assert_eq!(fixture.shown(), ["she has tapir", "of type 2 diabetes"]);
    assert_eq!(outcome_of(&fixture, "tapir", "type"), Outcome::Card);
}

/// Every fix of one change records its words and text, so earlier runs'
/// changes are held once each: the gate gets each change once, which it
/// could not take twice (two changes on the same words overlap).
#[test]
fn a_change_of_two_fixes_is_held_once() {
    let fixture = Fixture::new("held-once", &[AMLODIPINE], &["amlodipine"]);
    run_saying_yes(&fixture, "amylo diping", "amlodipine");
    let proposals = fixture.proposals();
    let [fix] = &proposals[..] else {
        panic!("{proposals:?}")
    };
    // A second fix of the same change, as two fixes sharing a word store,
    // neither written yet: the text doesn't show them, so both count.
    let mut unwritten = fix.clone();
    unwritten.outcome = Outcome::Applied(None);
    let both = [unwritten.clone(), unwritten];
    let held = Held::new(&both, &settle::settle(&[], &both));
    assert_eq!(
        held.applied.of(fix.proposed.chunk),
        [chunk::Change {
            words: fix.proposed.words,
            text: "amlodipine".to_owned(),
        }]
    );
    assert_eq!(
        held.blocked(fix.proposed.chunk),
        [fix.proposed.words, fix.proposed.words]
    );
}

/// Acceptance (#326): the hotword diff's offer of a listed term that
/// doubles a word, which the beam's words hold whole, is applied on a
/// yes: the gate looks for the whole term, which holds the doubled word.
#[test]
fn a_hotword_offer_of_a_doubled_term_is_applied() {
    let fixture = Fixture::new(
        "hotword-doubled",
        &["she had ma hhie ma hhie once"],
        &["mahi mahi"],
    );
    fixture.boosted(&[Some("she had mahi mahi once")]);
    let fake = Fake::saying_yes([("ma hhie ma hhie", "mahi mahi")]);
    let mut clean_up = fixture.clean_up(Gives::Fake(fake.clone()));
    assert_eq!(run(&mut clean_up, &fixture), JobEnd::Done);
    // The yes is on the diff's offer, not the lookup's on three of the
    // words: the lookup's term was always the whole term.
    assert_eq!(
        asked(&fake),
        [["ma hhie ma -> mahi mahi", "ma hhie ma hhie -> mahi mahi"]]
    );
    assert!(
        matches!(
            decided_on(&fixture, "ma hhie ma hhie", "mahi mahi"),
            Decided::Applied { .. }
        ),
        "{:?}",
        fixture.proposals()
    );
    assert_eq!(fixture.shown(), ["she had mahi mahi once"]);
}

/// Acceptance (#332): a beam's words that double a word the listed term
/// doesn't ("type type 2 diabetes" for "type 2 diabetes") aren't offered
/// at all: the gate would refuse them for reading twice (#326), so the
/// decider isn't asked and no refused yes is left.
#[test]
fn a_hotword_offer_that_doubles_a_word_outside_its_term_is_not_asked() {
    let heard = "the tie per two die a beat us clinic";
    let fixture = Fixture::new("hotword-doubles", &[heard], &["type 2 diabetes"]);
    fixture.boosted(&[Some("the type type 2 diabetes clinic")]);
    let fake = Fake::saying_yes([("tie per two die a beat us", "type type 2 diabetes")]);
    let mut clean_up = fixture.clean_up(Gives::Fake(fake.clone()));
    assert_eq!(run(&mut clean_up, &fixture), JobEnd::Done);
    assert_eq!(asked(&fake), Vec::<Vec<String>>::new());
    assert_eq!(fixture.proposals(), []);
    assert_eq!(fixture.shown(), [heard]);
}

/// Acceptance (#306): a hotword pass waiting for an engine this nota
/// hasn't got (the runner marks it so) doesn't hold clean-up up: it runs
/// with the lookup alone, its wait and its run agreeing. A pass waiting
/// for anything else is still waited for. Once an engine runs the pass to
/// the end, clean-up runs again and adds only the pass's candidates.
#[test]
fn clean_up_goes_on_without_a_hotword_pass_that_has_no_engine() {
    let metoprolol = "take the metro pro lol daily";
    let fixture = Fixture::new(
        "hotword-no-engine",
        &[metoprolol, STATINS],
        &["metoprolol", "statins"],
    );
    let fake = Fake::saying_yes([]);
    let mut clean_up = fixture.clean_up(Gives::Fake(fake.clone()));
    for waits in [None, Some(Wait::FinalText)] {
        fixture.end(JobKind::HotwordPass, &JobEnd::Waiting(waits));
        assert_eq!(
            clean_up.lacks(&fixture.db, SESSION),
            Some(Wait::HotwordText)
        );
        assert_eq!(
            run(&mut clean_up, &fixture),
            JobEnd::Waiting(Some(Wait::HotwordText))
        );
    }
    fixture.end(JobKind::HotwordPass, &JobEnd::Waiting(Some(Wait::Engine)));
    assert_eq!(clean_up.lacks(&fixture.db, SESSION), None);
    assert_eq!(run(&mut clean_up, &fixture), JobEnd::Done);
    assert_eq!(asked(&fake), [["metro pro lol -> metoprolol"]]);
    fixture.end(JobKind::CleanUp, &JobEnd::Done);

    // An engine is back, and the pass finishes.
    fixture.boosted(&[Some("take the metoprolol daily"), Some("start the statins")]);
    fixture.end(JobKind::HotwordPass, &JobEnd::Done);
    assert_eq!(clean_up.lacks(&fixture.db, SESSION), None);
    assert_eq!(run(&mut clean_up, &fixture), JobEnd::Done);
    assert_eq!(
        asked(&fake),
        [["metro pro lol -> metoprolol"], ["stat ins -> statins"]]
    );
}

/// A session stopped before nota had the hotword pass has no such job:
/// clean-up runs with the lookup alone.
#[test]
#[expect(
    clippy::disallowed_methods,
    reason = "test scaffolding: a session from before the hotword pass"
)]
fn a_session_without_a_hotword_pass_goes_on() {
    let fixture = Fixture::new("hotword-absent", &[AMLODIPINE], &["amlodipine"]);
    let conn = rusqlite::Connection::open(fixture.dir.0.join("library.db")).unwrap();
    conn.execute("DELETE FROM job WHERE kind = 'hotword-pass'", [])
        .unwrap();
    drop(conn);
    let fake = Fake::saying_yes([("amylo diping", "amlodipine")]);
    let mut clean_up = fixture.clean_up(Gives::Fake(fake));
    assert_eq!(clean_up.lacks(&fixture.db, SESSION), None);
    assert_eq!(run(&mut clean_up, &fixture), JobEnd::Done);
    assert_eq!(fixture.shown(), ["start amlodipine daily"]);
}

/// The chunk the poison-chunk tests' decider always fails on.
const POISON: &str = "the amylo diping that never answers";

/// The probe question's words, as clean-up asks them.
fn probe_text() -> String {
    probe().unwrap().current().to_owned()
}

/// Runs `clean_up` on the fixture's session `times` times, giving how
/// each run ended.
fn runs(clean_up: &mut CleanUp, fixture: &Fixture, times: usize) -> Vec<JobEnd> {
    (0..times).map(|_| run(clean_up, fixture)).collect()
}

/// The ends of runs that find the decider down.
fn down(times: usize) -> Vec<JobEnd> {
    vec![JobEnd::EngineDown("the decider isn't working: no server".to_owned()); times]
}

/// Each proposal's chunk text and how it was decided.
fn decisions(fixture: &Fixture, chunks: &[&str]) -> Vec<(String, &'static str)> {
    let starts: Vec<SampleIndex> = (0_u64..)
        .take(chunks.len())
        .map(|i| SampleIndex::new(i * CHUNK))
        .collect();
    fixture
        .proposals()
        .iter()
        .map(|p| {
            let at = starts
                .iter()
                .position(|s| *s == p.proposed.chunk.start)
                .unwrap();
            let kind = match p.decided {
                Decided::Applied { .. } => "applied",
                Decided::GaveUp(_) => "given up",
                _ => "other",
            };
            (chunks[at].to_owned(), kind)
        })
        .collect()
}

/// Acceptance (#278): a chunk whose question finds the decider down on
/// every run, while the decider answers the probe after it, is given up
/// on at the third run: its candidates are logged as given up on, and the
/// rest of the session is fixed and placed.
#[test]
fn a_chunk_the_decider_always_fails_on_is_given_up_on() {
    let chunks = [AMLODIPINE, POISON, "then amylo diping again"];
    let fixture = Fixture::new("poison", &chunks, &["amlodipine"]);
    let fake = Fake::saying_yes([("amylo diping", "amlodipine")])
        .with_trouble_in(POISON, Trouble::Unavailable);
    let mut clean_up = fixture.clean_up(Gives::Fake(fake.clone()));
    let mut ends = down(2);
    ends.push(JobEnd::Done);
    assert_eq!(runs(&mut clean_up, &fixture, 3), ends);
    // The bad chunk is asked after the last on later runs, each failure
    // followed by the probe.
    let probe = probe_text();
    assert_eq!(
        *fake.log.asked.lock().unwrap(),
        [
            AMLODIPINE,
            POISON,
            &probe,
            "then amylo diping again",
            POISON,
            &probe,
            POISON,
            &probe
        ]
    );
    assert_eq!(
        decisions(&fixture, &chunks),
        [
            (AMLODIPINE.to_owned(), "applied"),
            ("then amylo diping again".to_owned(), "applied"),
            (POISON.to_owned(), "given up"),
        ]
    );
    assert_eq!(
        fixture.proposals()[2].decided,
        Decided::GaveUp("the decider isn't working: no server".to_owned())
    );
    assert_eq!(
        fixture.shown(),
        ["start amlodipine daily", POISON, "then amlodipine again"]
    );
}

/// Acceptance (#278): a session whose only chunk always fails is given up
/// on too: the probe shows the decider works.
#[test]
fn a_lone_chunk_the_decider_always_fails_on_is_given_up_on() {
    let fixture = Fixture::new("lone-poison", &[POISON], &["amylo dipine"]);
    let fake = Fake::saying_yes([]).with_trouble_in(POISON, Trouble::Unavailable);
    let mut clean_up = fixture.clean_up(Gives::Fake(fake));
    let mut ends = down(2);
    ends.push(JobEnd::Done);
    assert_eq!(runs(&mut clean_up, &fixture, 3), ends);
    assert_eq!(
        decisions(&fixture, &[POISON]),
        [(POISON.to_owned(), "given up")]
    );
}

/// Two bad chunks are each given up on in turn, and the session is
/// placed.
#[test]
fn two_chunks_the_decider_always_fails_on_are_both_given_up_on() {
    let second = "amylo diping fails here too";
    let chunks = [AMLODIPINE, POISON, second];
    let fixture = Fixture::new("two-poison", &chunks, &["amlodipine"]);
    let fake = Fake::saying_yes([("amylo diping", "amlodipine")])
        .with_trouble_in(POISON, Trouble::Unavailable)
        .with_trouble_in(second, Trouble::Unavailable);
    let mut clean_up = fixture.clean_up(Gives::Fake(fake));
    let ends = runs(&mut clean_up, &fixture, 8);
    // Each bad chunk fails three times, the second first tried in the
    // second run; the run that gives up on the first carries on to the
    // second, and the fifth gives up on it and places the session.
    let mut want = down(4);
    want.extend(vec![JobEnd::Done; 4]);
    assert_eq!(ends, want);
    assert_eq!(
        decisions(&fixture, &chunks),
        [
            (AMLODIPINE.to_owned(), "applied"),
            (POISON.to_owned(), "given up"),
            (second.to_owned(), "given up"),
        ]
    );
}

/// A decider down for every question, the probe included, never costs a
/// chunk its answer: run after run ends as an engine failure, storing
/// nothing, and once it works again every chunk is decided.
#[test]
fn a_decider_down_for_every_question_gives_up_on_none() {
    let chunks = [AMLODIPINE, "then amylo diping again"];
    let fixture = Fixture::new("all-down", &chunks, &["amlodipine"]);
    let fake = Fake::saying_yes([("amylo diping", "amlodipine")]);
    fake.set_down(true);
    let mut clean_up = fixture.clean_up(Gives::Fake(fake.clone()));
    assert_eq!(runs(&mut clean_up, &fixture, 8), down(8));
    assert_eq!(fixture.proposals(), []);
    fake.set_down(false);
    assert_eq!(run(&mut clean_up, &fixture), JobEnd::Done);
    assert_eq!(
        decisions(&fixture, &chunks),
        [
            (AMLODIPINE.to_owned(), "applied"),
            ("then amylo diping again".to_owned(), "applied"),
        ]
    );
}

/// A decider that goes down while the last chunk is asked, after earlier
/// chunks were answered in the same run, costs that chunk nothing: its
/// failures don't count while the probe fails too.
#[test]
fn an_outage_after_answers_costs_the_next_chunk_nothing() {
    let chunks = [AMLODIPINE, "then amylo diping again"];
    let fixture = Fixture::new("outage-mid-run", &chunks, &["amlodipine"]);
    let fake = Fake::saying_yes([("amylo diping", "amlodipine")]).flagging_after(1);
    let mut clean_up = fixture.clean_up(Gives::Fake(fake.clone()));
    // The decider goes down once the first question is answered.
    let log = Arc::clone(&fake.log);
    let progress = |_| {};
    let answered = || fake.set_down(log.flag.load(Ordering::SeqCst));
    let running = Running {
        stop: &|| false,
        progress: &progress,
        answered: &answered,
        engine_down: &|_| {},
    };
    let ends: Vec<JobEnd> = (0..6)
        .map(|_| clean_up.run(&fixture.db, SESSION, &running))
        .collect();
    assert_eq!(ends, down(6));
    fake.set_down(false);
    assert_eq!(run(&mut clean_up, &fixture), JobEnd::Done);
    assert_eq!(
        decisions(&fixture, &chunks),
        [
            (AMLODIPINE.to_owned(), "applied"),
            ("then amylo diping again".to_owned(), "applied"),
        ]
    );
}

/// Acceptance (#278): a run cut off after giving up on a chunk leaves what
/// it committed, the given-up candidates included, for the next run to
/// place.
#[test]
fn a_run_cut_off_after_giving_up_leaves_the_placing_to_the_next() {
    let chunks = [AMLODIPINE, POISON];
    let fixture = Fixture::new("poison-cut", &chunks, &["amlodipine"]);
    // Asked: the first chunk, then the bad one and the probe three times:
    // the stop comes once the last probe is asked.
    let fake = Fake::saying_yes([("amylo diping", "amlodipine")])
        .with_trouble_in(POISON, Trouble::Unavailable)
        .flagging_after(7);
    let log = Arc::clone(&fake.log);
    let mut clean_up = fixture.clean_up(Gives::Fake(fake));
    let stop = || log.flag.load(Ordering::SeqCst);
    let ends: Vec<JobEnd> = (0..3)
        .map(|_| run_with(&mut clean_up, &fixture, &stop))
        .collect();
    let mut want = down(2);
    want.push(JobEnd::Waiting(None));
    assert_eq!(ends, want);
    assert_eq!(fixture.revisions(), [RevisionNumber::FINAL]);
    assert_eq!(
        decisions(&fixture, &chunks),
        [
            (AMLODIPINE.to_owned(), "applied"),
            (POISON.to_owned(), "given up"),
        ]
    );
    assert_eq!(run(&mut clean_up, &fixture), JobEnd::Done);
    assert_eq!(log.asked.lock().unwrap().len(), 7);
    assert_eq!(fixture.shown(), ["start amlodipine daily", POISON]);
}

/// A decider set up in place of one whose failures were counted starts
/// from nothing: its own failures are counted again from the first.
#[test]
fn another_decider_counts_failures_from_nothing() {
    let fixture = Fixture::new("poison-new-decider", &[POISON], &["amylo dipine"]);
    let fake = Fake::saying_yes([]).with_trouble_in(POISON, Trouble::Unavailable);
    let mut clean_up = fixture.clean_up(Gives::Fake(fake.clone()));
    assert_eq!(runs(&mut clean_up, &fixture, 2), down(2));
    // The same fake, recorded as another model.
    clean_up.sources = Box::new(Renamed(FakeSources {
        gives: Gives::Fake(fake),
        packs: vec![fixture.pack.clone()],
        precheck: Precheck::Off,
    }));
    assert_eq!(runs(&mut clean_up, &fixture, 2), down(2));
    assert_eq!(fixture.proposals(), []);
    assert_eq!(run(&mut clean_up, &fixture), JobEnd::Done);
}

/// Sources giving the decider another source gives, recorded as another
/// model.
struct Renamed(FakeSources);

impl Sources for Renamed {
    fn decider(&self, chosen: &SessionChoice) -> Setup {
        match self.0.decider(chosen) {
            Setup::Ready(decider, mut by) => {
                by.model = "another.gguf".to_owned();
                Setup::Ready(decider, by)
            }
            other => other,
        }
    }

    fn chosen(&self, session: SessionId) -> Result<Option<SessionChoice>, String> {
        self.0.chosen(session)
    }

    fn packs(&self) -> Result<Vec<Pack>, String> {
        self.0.packs()
    }

    fn precheck(&self) -> Precheck {
        self.0.precheck()
    }
}

/// The hotword list holds the session's terms each once, in its order, up
/// to the most a list carries; a term that can't be a hotword, and any
/// past the most, is refused rather than dropped, so it's counted.
#[test]
fn terms_that_cant_be_hotwords_are_refused() {
    let about = GlossaryAbout {
        name: "terms".to_owned(),
        version: "1".to_owned(),
        language: "en".to_owned(),
        author: "a tester".to_owned(),
    };
    let pack = glossary("a", &about).unwrap();
    let offered = |term: &str| nota_store::packs::Offered {
        term: term.to_owned(),
        aliases: Vec::new(),
        language: "en".to_owned(),
        pack: pack.pack_ref(),
        sources: Vec::new(),
        reviewed: true,
    };
    let mut terms: Vec<_> = (0..MAX_HOTWORDS)
        .map(|i| offered(&format!("term {i}")))
        .collect();
    terms.insert(1, offered("TMP/SMX"));
    terms.insert(2, offered("term 0"));
    terms.push(offered("one too many"));
    let found = hotwords(&SessionTerms {
        terms,
        learned: nota_store::Learned::default(),
    });
    assert_eq!(found.list.len(), MAX_HOTWORDS);
    assert_eq!(
        found.list[..2],
        [
            Hotword::new("term 0").unwrap(),
            Hotword::new("term 1").unwrap()
        ]
    );
    assert_eq!(found.refused, ["TMP/SMX", "one too many"]);
    assert_eq!(found.terms(), MAX_HOTWORDS + 2);
}

/// Sources that kept `choice` for the session, and note each decider
/// asked for.
struct Chose {
    /// Everything else.
    inner: FakeSources,
    /// What the session kept, or why it can't be read.
    choice: Result<Option<SessionChoice>, String>,
    /// The deciders asked for, in order.
    asked: Arc<std::sync::Mutex<Vec<ChosenDecider>>>,
}

impl Sources for Chose {
    fn decider(&self, chosen: &SessionChoice) -> Setup {
        self.asked.lock().unwrap().push(chosen.decider);
        self.inner.decider(chosen)
    }

    fn chosen(&self, _session: SessionId) -> Result<Option<SessionChoice>, String> {
        self.choice.clone()
    }

    fn packs(&self) -> Result<Vec<Pack>, String> {
        self.inner.packs()
    }

    fn precheck(&self) -> Precheck {
        self.inner.precheck()
    }
}

/// Clean-up over `fixture` with `fake` as every decider, the session
/// having kept `choice`; and the deciders it asks for.
fn chose(
    fixture: &Fixture,
    fake: Fake,
    choice: Result<Option<SessionChoice>, String>,
) -> (CleanUp, Arc<std::sync::Mutex<Vec<ChosenDecider>>>) {
    let asked = Arc::default();
    let sources = Chose {
        inner: FakeSources {
            gives: Gives::Fake(fake),
            packs: vec![fixture.pack.clone()],
            precheck: Precheck::Off,
        },
        choice,
        asked: Arc::clone(&asked),
    };
    (
        CleanUp::new(Box::new(sources), SampleRate::SPEECH, Loading::default()),
        asked,
    )
}

/// Acceptance (#163): a session's run asks the decider its kept choice
/// names, and the library records the pack it chose, with its version,
/// before the terms are read, so the pack's term is fixed.
#[test]
fn a_run_asks_the_chosen_decider_and_records_the_chosen_pack() {
    let fixture = Fixture::unrecorded("chosen", &[AMLODIPINE], &["amlodipine"]);
    let choice = SessionChoice {
        packs: vec![ChosenPack::of(&fixture.pack)],
        decider: ChosenDecider::Claude,
        endpoint: None,
    };
    let fake = Fake::saying_yes([("amylo diping", "amlodipine")]);
    let (mut clean_up, asked) = chose(&fixture, fake, Ok(Some(choice)));
    assert_eq!(run(&mut clean_up, &fixture), JobEnd::Done);
    assert_eq!(*asked.lock().unwrap(), [ChosenDecider::Claude]);
    let recorded = fixture.db.with(|db| db.session_packs(SESSION)).unwrap();
    assert_eq!(
        recorded,
        [RecordedPack {
            name: "terms".to_owned(),
            version: "1".to_owned(),
            digest: Some(fixture.pack.pack_ref().digest()),
        }]
    );
    // Without the pack recorded there'd be no term to offer.
    assert_eq!(fixture.shown(), ["start amlodipine daily"]);
    // A second run finds them recorded and goes on.
    assert_eq!(run(&mut clean_up, &fixture), JobEnd::Done);
}

/// The hotword list, read before clean-up runs, records the chosen packs
/// too: the hotword pass boosts the session's terms first.
#[test]
fn the_hotword_list_records_the_chosen_pack() {
    let fixture = Fixture::unrecorded("hotword-chosen", &[AMLODIPINE], &["amlodipine"]);
    let choice = SessionChoice {
        packs: vec![ChosenPack::of(&fixture.pack)],
        decider: ChosenDecider::Local,
        endpoint: None,
    };
    let (clean_up, _) = chose(&fixture, Fake::saying_yes([]), Ok(Some(choice)));
    let hotwords = clean_up.hotwords(&fixture.db, SESSION).unwrap();
    let terms: Vec<&str> = hotwords.list.iter().map(Hotword::as_str).collect();
    assert_eq!(terms, ["amlodipine"]);
}

/// A session that kept no choice asks the local decider and records no
/// packs, as every session did before Setup chose them.
#[test]
fn a_session_with_no_kept_choice_asks_the_local_decider() {
    let fixture = Fixture::unrecorded("unchosen", &[AMLODIPINE], &["amlodipine"]);
    let fake = Fake::saying_yes([("amylo diping", "amlodipine")]);
    let (mut clean_up, asked) = chose(&fixture, fake, Ok(None));
    assert_eq!(run(&mut clean_up, &fixture), JobEnd::Done);
    assert_eq!(*asked.lock().unwrap(), [ChosenDecider::Local]);
    assert_eq!(fixture.db.with(|db| db.session_packs(SESSION)).unwrap(), []);
    assert_eq!(fixture.shown(), [AMLODIPINE]);
}

/// Clean-up names the decider a session's run asks, with the endpoint's
/// kept address, so the job runner spaces its retries per decider (#354):
/// the local one when no choice was kept, none when it can't be read.
#[test]
fn clean_up_names_the_decider_each_session_asks() {
    let fixture = Fixture::unrecorded("named", &[AMLODIPINE], &["amlodipine"]);
    let endpoint = "http://127.0.0.1:8080/v1".to_owned();
    let kept = SessionChoice {
        packs: Vec::new(),
        decider: ChosenDecider::Endpoint,
        endpoint: Some(endpoint.clone()),
    };
    let named = |choice| {
        chose(&fixture, Fake::saying_yes([]), choice)
            .0
            .decider(SESSION)
    };
    assert_eq!(
        named(Ok(Some(kept))),
        Some(Asks::new(ChosenDecider::Endpoint, Some(endpoint)))
    );
    assert_eq!(named(Ok(None)), Some(Asks::new(ChosenDecider::Local, None)));
    assert_eq!(named(Err("unreadable".to_owned())), None);
}

/// A chosen pack that's no longer installed fails the run with its name
/// and version, rather than fix the session with no terms.
#[test]
fn a_chosen_pack_that_isnt_installed_fails_the_run() {
    let fixture = Fixture::unrecorded("gone", &[AMLODIPINE], &["amlodipine"]);
    let other = glossary(
        "bisoprolol",
        &GlossaryAbout {
            name: "cardiology".to_owned(),
            version: "2".to_owned(),
            language: "en".to_owned(),
            author: "a tester".to_owned(),
        },
    )
    .unwrap();
    let choice = SessionChoice {
        packs: vec![ChosenPack::of(&other)],
        decider: ChosenDecider::Local,
        endpoint: None,
    };
    let (mut clean_up, _) = chose(&fixture, Fake::saying_yes([]), Ok(Some(choice)));
    assert_eq!(
        run(&mut clean_up, &fixture),
        JobEnd::Failed("the session's pack cardiology 2 isn't installed".to_owned())
    );
    assert_eq!(fixture.db.with(|db| db.session_packs(SESSION)).unwrap(), []);
}

/// A kept choice that can't be read fails the run with the reason, and
/// the queue's look doesn't hold the job waiting for a decider meanwhile.
#[test]
fn a_choice_that_cant_be_read_fails_the_run() {
    let fixture = Fixture::unrecorded("unreadable", &[AMLODIPINE], &["amlodipine"]);
    let (mut clean_up, _) = chose(
        &fixture,
        Fake::saying_yes([]),
        Err("choice.txt can't be read".to_owned()),
    );
    assert_eq!(clean_up.lacks(&fixture.db, SESSION), None);
    assert_eq!(
        run(&mut clean_up, &fixture),
        JobEnd::Failed("choice.txt can't be read".to_owned())
    );
}

/// A stand-in for an OpenAI-compatible server on this machine, answering
/// every question with `content`; and each request it was sent.
#[cfg(unix)]
fn endpoint_server(content: &'static str) -> (u16, std::sync::mpsc::Receiver<String>) {
    use std::io::{Read as _, Write as _};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let mut stream = stream.unwrap();
            // The request's head, then the body its length gives.
            let mut read = Vec::new();
            let mut buf = [0_u8; 4_096];
            let request = loop {
                let n = stream.read(&mut buf).unwrap();
                read.extend_from_slice(&buf[..n]);
                let text = String::from_utf8_lossy(&read).into_owned();
                let Some((head, body)) = text.split_once("\r\n\r\n") else {
                    continue;
                };
                let length: usize = head
                    .lines()
                    .find_map(|l| l.strip_prefix("Content-Length: "))
                    .map_or(0, |l| l.parse().unwrap());
                if body.len() >= length || n == 0 {
                    break text;
                }
            };
            let _ = tx.send(request);
            let reply = format!(
                r#"{{"choices":[{{"finish_reason":"stop","message":{{"content":{}}}}}]}}"#,
                serde_json::to_string(content).unwrap()
            );
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{reply}",
                reply.len()
            );
            let _ = stream.write_all(response.as_bytes());
        }
    });
    (port, rx)
}

/// Acceptance (#351): a session that chose the endpoint has its clean-up
/// ask the server the settings name, and each proposal records it as the
/// decider, by its address and model.
#[cfg(unix)]
#[test]
#[expect(
    clippy::disallowed_methods,
    reason = "test scaffolding outside the recorder's write path"
)]
fn a_session_that_chose_the_endpoint_asks_it_and_records_it() {
    let fixture = Fixture::new("endpoint", &[AMLODIPINE], &["amlodipine"]);
    let (port, requests) = endpoint_server(r#"{"decisions":[{"id":1,"apply":true}]}"#);
    let data = &fixture.dir.0;
    let url = format!("http://127.0.0.1:{port}/v1");
    std::fs::write(
        data.join("settings.toml"),
        format!("[endpoint]\nurl = '{url}'\nmodel = 'qwen3'\n"),
    )
    .unwrap();
    let packs = data.join(sources::PACKS);
    std::fs::create_dir_all(&packs).unwrap();
    fixture.pack.write(&packs.join("terms.pack")).unwrap();
    let session = crate::library::session_dir(data, SESSION);
    std::fs::create_dir_all(&session).unwrap();
    let choice = SessionChoice {
        packs: Vec::new(),
        decider: ChosenDecider::Endpoint,
        endpoint: Some(url.clone()),
    };
    crate::choice::write(&nota_recorder::fs::StdFs, &session, &choice).unwrap();
    let env = crate::settings::Environment {
        settings: Some(data.join("settings.toml")),
        home: Some(data.clone()),
        runtime_dir: Some(data.join("run")),
        path: None,
        exe: Ok(PathBuf::from("/usr/bin/nota")),
    };
    let clock: Arc<dyn nota_core::Clock> =
        Arc::new(nota_core::FakeClock::new(nota_core::SessionTime::ZERO));
    let installed = sources::Installed::in_env(data, clock, env);
    let mut clean_up = CleanUp::new(Box::new(installed), SampleRate::SPEECH, Loading::default());

    assert_eq!(run(&mut clean_up, &fixture), JobEnd::Done);
    // The server was asked, for the model the settings name.
    let request = requests.try_recv().unwrap();
    assert!(request.contains(r#""model":"qwen3""#), "{request}");
    assert_eq!(fixture.shown(), ["start amlodipine daily"]);
    let proposals = fixture.proposals();
    let [p] = &proposals[..] else {
        panic!("{proposals:?}")
    };
    assert_eq!(
        p.proposed.decided_by,
        DecidedBy {
            name: url,
            model: "qwen3".to_owned(),
            place: nota_core::decide::Place::Local,
        }
    );
}

/// What the user does on Review to the proposal of `heard -> term`, as
/// the Review screen writes it ([`crate::app::review`]): the change it
/// makes, if any, and the review it gives.
#[derive(Debug, Clone, Copy)]
enum OnReview<'a> {
    /// Accepts it: its replacement in place of its words.
    Accept,
    /// Answers it with this word in place of its term.
    Type(&'a str),
    /// Keeps its words as heard: no change.
    Keep,
    /// Undoes it, a fix: its words read as heard again.
    Undo,
}

/// Does `review` to `fixture`'s proposal of `heard -> term` as Review
/// writes it, with clean-up not running.
fn on_review(fixture: &Fixture, heard: &str, term: &str, review: OnReview<'_>) {
    let proposals = fixture.proposals();
    let p = proposals
        .iter()
        .find(|p| p.proposed.heard == heard && p.proposed.term == term)
        .unwrap_or_else(|| panic!("{proposals:?}"));
    let change = |text: &str| Change {
        chunk: p.proposed.chunk,
        words: p.proposed.words,
        text: text.to_owned(),
    };
    let (change, verdict) = match review {
        OnReview::Accept => (Some(change(&p.proposed.replacement)), Reviewed::Accepted),
        OnReview::Type(word) => (Some(change(word)), Reviewed::Accepted),
        OnReview::Keep => (None, Reviewed::Rejected),
        OnReview::Undo => (Some(change(heard)), Reviewed::Rejected),
    };
    let correction = nota_store::Correction {
        change,
        reviews: vec![(p.id, verdict)],
        pairs: Vec::new(),
    };
    let at = WallTime::from_unix_seconds(1_762_765_200).unwrap();
    fixture
        .db
        .with(|db| db.correct(SESSION, &correction, at))
        .unwrap();
}

/// The diff's "statins daily" for "stat ins daelly", on the term
/// "statins", which the lookup doesn't offer: its heard words and term.
/// Its text starts with "statins" and goes on, so just after a "statins"
/// it reads that word twice.
const STATIN: (&str, &str) = ("stat ins daelly", "statins");

/// The text the diff's [`STATIN`] puts in, which the decider is asked
/// about.
const STATIN_TEXT: &str = "statins daily";

/// Runs clean-up over one chunk `heard` as a session whose hotword pass
/// finishes late does (#360): a first run without the pass, saying yes
/// to the learned pair `first`; then `review` on Review; then the pass
/// finishes, hearing `boosted`, and a second run says yes to the diff's
/// [`STATIN`] just after the reviewed words.
fn review_then_hotword(
    name: &str,
    heard: &str,
    first: (&str, &str),
    review: OnReview<'_>,
    boosted: &str,
) -> Fixture {
    let fixture = Fixture::new(name, &[heard], &[STATIN.1]);
    for _ in 0..HOTWORD_DOWN_RUNS {
        fixture.end(JobKind::HotwordPass, &JobEnd::EngineDown("stalled".into()));
    }
    learn(&fixture, first.0, first.1);
    run_saying_yes(&fixture, first.0, first.1);
    fixture.end(JobKind::CleanUp, &JobEnd::Done);
    on_review(&fixture, first.0, first.1, review);
    // The pass finishes: clean-up waits again, and runs over its text.
    fixture.boosted(&[Some(boosted)]);
    fixture.end(JobKind::HotwordPass, &JobEnd::Done);
    let fake = Fake::saying_yes([(STATIN.0, STATIN_TEXT)]);
    let mut clean_up = fixture.clean_up(Gives::Fake(fake.clone()));
    assert_eq!(run(&mut clean_up, &fixture), JobEnd::Done);
    assert_eq!(
        asked(&fake),
        [["stat ins daelly -> statins daily"]],
        "{:?}",
        outcomes(&fixture)
    );
    fixture
}

/// Acceptance (#360): a card the user accepted on Review is in place for
/// a later run's rule 5, so the hotword diff's "statins daily" just
/// after the accepted "statins" is refused for reading twice.
#[test]
fn a_later_yes_after_a_card_accepted_on_review_is_refused_as_reading_twice() {
    let fixture = review_then_hotword(
        "review-accept",
        "start tapir stat ins daelly today",
        ("tapir", "statins"),
        OnReview::Accept,
        "start tapir statins daily today",
    );
    assert!(
        refused_as_reading_twice(&fixture, STATIN.0, STATIN.1),
        "{:?}",
        fixture.proposals()
    );
    assert_eq!(fixture.shown(), ["start statins stat ins daelly today"]);
}

/// Acceptance (#360): a word the user typed on a card is in place for a
/// later run's rule 5, not the card's own term: "statins" typed for the
/// card "tableau" makes the diff's "statins daily" after it read twice.
#[test]
fn a_later_yes_after_a_word_typed_on_review_is_refused_as_reading_twice() {
    let fixture = review_then_hotword(
        "review-typed",
        "start tapir stat ins daelly today",
        ("tapir", "tableau"),
        OnReview::Type("statins"),
        "start tapir statins daily today",
    );
    assert!(
        refused_as_reading_twice(&fixture, STATIN.0, STATIN.1),
        "{:?}",
        fixture.proposals()
    );
    assert_eq!(fixture.shown(), ["start statins stat ins daelly today"]);
}

/// Acceptance (#360): a fix the user undid on Review is no longer in
/// place for a later run's rule 5: with "statinz" back, the diff's
/// "statins daily" after it reads nothing twice and is applied.
#[test]
fn a_later_yes_after_a_fix_undone_on_review_is_applied() {
    let fixture = review_then_hotword(
        "review-undo",
        "start statinz stat ins daelly today",
        ("statinz", "statins"),
        OnReview::Undo,
        "start statinz statins daily today",
    );
    assert!(
        matches!(
            decided_on(&fixture, STATIN.0, STATIN.1),
            Decided::Applied { .. }
        ),
        "{:?}",
        fixture.proposals()
    );
    assert_eq!(fixture.shown(), ["start statinz statins daily today"]);
}

/// The twin (#360): a card kept as heard on Review changes no word, so
/// the diff's "statins daily" after the heard "tapir" is applied.
#[test]
fn a_later_yes_after_a_card_kept_on_review_is_applied() {
    let fixture = review_then_hotword(
        "review-keep",
        "start tapir stat ins daelly today",
        ("tapir", "statins"),
        OnReview::Keep,
        "start tapir statins daily today",
    );
    assert!(
        matches!(
            decided_on(&fixture, STATIN.0, STATIN.1),
            Decided::Applied { .. }
        ),
        "{:?}",
        fixture.proposals()
    );
    assert_eq!(fixture.shown(), ["start tapir statins daily today"]);
}

/// Acceptance (#360), the card placing: a shown card is checked against
/// the text Review left. A fix of "statins" to "stating" lets the card
/// "take statins" for "tapir" be shown just before it; once the user
/// undoes the fix, the card would read "statins" twice, so a later run's
/// end supersedes it.
#[test]
fn a_card_a_fix_undone_on_review_would_make_read_twice_is_superseded() {
    let fixture = Fixture::new(
        "undo-beside-card",
        &["she has tapir", "statins daily"],
        &["amlodipine"],
    );
    learn(&fixture, "statins", "stating");
    run_saying_yes(&fixture, "statins", "stating");
    learn(&fixture, "tapir", "take statins");
    run_saying_yes(&fixture, "tapir", "take statins");
    assert_eq!(
        fixture.shown(),
        ["she has tapir", "stating daily"],
        "{:?}",
        outcomes(&fixture)
    );
    assert_eq!(outcome_of(&fixture, "tapir", "take statins"), Outcome::Card);
    on_review(&fixture, "statins", "stating", OnReview::Undo);
    // A run with nothing new to ask still places the cards again.
    run_saying_yes(&fixture, "tapir", "take statins");
    assert_eq!(fixture.shown(), ["she has tapir", "statins daily"]);
    assert_eq!(
        outcome_of(&fixture, "tapir", "take statins"),
        Outcome::Superseded
    );
}

/// The changes in place (#360) are what the newest revision shows, a
/// word typed on Review included, and Review's word wins over a fix not
/// yet written on the same words (#367): the gate of a later run reads
/// the user's word, not the fix its end would drop.
#[test]
fn a_word_typed_on_review_wins_over_an_unwritten_fix_on_its_words() {
    let fixture = Fixture::new("in-place", &[AMLODIPINE], &["amlodipine"]);
    run_saying_yes(&fixture, "amylo diping", "amlodipine");
    on_review(
        &fixture,
        "amylo diping",
        "amlodipine",
        OnReview::Type("amlodipinum"),
    );
    let newest = *fixture.revisions().last().unwrap();
    let lines = fixture.db.with(|db| db.revision(SESSION, newest)).unwrap();
    let proposals = fixture.proposals();
    let [fix] = &proposals[..] else {
        panic!("{proposals:?}")
    };
    let change = |text: &str| Change {
        chunk: fix.proposed.chunk,
        words: fix.proposed.words,
        text: text.to_owned(),
    };
    assert_eq!(
        settle::settle(&lines, &proposals).in_place,
        [change("amlodipinum")]
    );
    // The same fix as a run stopped before placing would leave it: the
    // word typed on its words came after it, so the word stays in place.
    let mut unwritten = fix.clone();
    unwritten.outcome = Outcome::Applied(None);
    assert_eq!(
        settle::settle(&lines, &[unwritten]).in_place,
        [change("amlodipinum")]
    );
}

/// Unwritten fixes count once per chunk and words (#360): fixes on the
/// same words of two chunks are two changes, and so are fixes on two
/// runs of words in one chunk.
#[test]
fn unwritten_fixes_are_one_change_per_chunk_and_words() {
    let fixture = Fixture::new("unwritten-each", &[AMLODIPINE, AMLODIPINE], &["amlodipine"]);
    run_saying_yes(&fixture, "amylo diping", "amlodipine");
    let mut proposals = fixture.proposals();
    for p in &mut proposals {
        p.outcome = Outcome::Applied(None);
    }
    let [first, second] = &proposals[..] else {
        panic!("{proposals:?}")
    };
    assert_ne!(first.proposed.chunk, second.proposed.chunk);
    assert_eq!(first.proposed.words, second.proposed.words);
    let keys = |changes: Vec<Change>| -> Vec<(ChunkKey, WordSpan)> {
        changes.iter().map(|c| (c.chunk, c.words)).collect()
    };
    assert_eq!(
        keys(settle::settle(&[], &proposals).in_place),
        [
            (first.proposed.chunk, first.proposed.words),
            (second.proposed.chunk, second.proposed.words)
        ]
    );
    // The second fix moved onto other words of the first's chunk.
    let mut beside = second.clone();
    beside.proposed.chunk = first.proposed.chunk;
    beside.proposed.words = WordSpan::new(3, 3).unwrap();
    assert_eq!(
        keys(settle::settle(&[], &[first.clone(), beside.clone()]).in_place),
        [
            (first.proposed.chunk, first.proposed.words),
            (first.proposed.chunk, beside.proposed.words)
        ]
    );
}

/// Runs clean-up on `fixture` with `fake` as the decider until the decider
/// has answered one question, then stops it, as a recording starting
/// would: the run ends waiting, before its end placed anything, so the
/// fixes it applied are stored but not yet written.
fn run_stopped_before_placing(fixture: &Fixture, fake: Fake) {
    let fake = fake.flagging_after(1);
    let log = Arc::clone(&fake.log);
    let mut clean_up = fixture.clean_up(Gives::Fake(fake));
    let stop = || log.flag.load(Ordering::SeqCst);
    assert_eq!(
        run_with(&mut clean_up, fixture, &stop),
        JobEnd::Waiting(None)
    );
}

/// Runs clean-up on `fixture` once more with nothing new to ask: its end
/// places what earlier runs left, a stopped run's fixes among them.
fn run_to_its_end(fixture: &Fixture) {
    let mut clean_up = fixture.clean_up(Gives::Fake(Fake::saying_yes([])));
    assert_eq!(run(&mut clean_up, fixture), JobEnd::Done);
}

/// A session whose first run the decider turned "amlodipine" down in,
/// and whose second run, stopped before placing, applied the learned
/// "amlodipinum" on the same words: a fix not yet written there.
fn unwritten_fix_on_rejected_words(name: &str) -> Fixture {
    let fixture = Fixture::new(name, &["take amylo diping daily"], &["amlodipine"]);
    run_to_its_end(&fixture);
    assert_eq!(
        outcome_of(&fixture, "amylo diping", "amlodipine"),
        Outcome::Rejected
    );
    learn(&fixture, "amylo diping", "amlodipinum");
    run_stopped_before_placing(
        &fixture,
        Fake::saying_yes([("amylo diping", "amlodipinum")]),
    );
    assert_eq!(
        outcome_of(&fixture, "amylo diping", "amlodipinum"),
        Outcome::Applied(None)
    );
    fixture
}

/// Acceptance (#367): a term the user accepted on Review over the words
/// of a fix not yet written wins. The next run's end doesn't write the
/// fix over it, and logs the fix as overruled.
#[test]
fn a_review_accept_on_an_unwritten_fixs_words_is_kept() {
    let fixture = unwritten_fix_on_rejected_words("unwritten-accept-on");
    // Accepted from Terms: the word the decider turned down.
    on_review(&fixture, "amylo diping", "amlodipine", OnReview::Accept);
    run_to_its_end(&fixture);
    assert_eq!(fixture.shown(), ["take amlodipine daily"]);
    assert_eq!(
        outcome_of(&fixture, "amylo diping", "amlodipinum"),
        Outcome::Dropped(Dropped::Overruled)
    );
}

/// Acceptance (#367): an undo on Review writes the words as heard over a
/// fix not yet written's words, and it wins too: the heard words stay.
#[test]
fn a_review_undo_on_an_unwritten_fixs_words_is_kept() {
    let fixture = unwritten_fix_on_rejected_words("unwritten-undo-on");
    on_review(&fixture, "amylo diping", "amlodipine", OnReview::Accept);
    on_review(&fixture, "amylo diping", "amlodipine", OnReview::Undo);
    assert_eq!(fixture.shown(), ["take amylo diping daily"]);
    run_to_its_end(&fixture);
    assert_eq!(fixture.shown(), ["take amylo diping daily"]);
    assert_eq!(
        outcome_of(&fixture, "amylo diping", "amlodipinum"),
        Outcome::Dropped(Dropped::Overruled)
    );
}

/// Acceptance (#367): a term accepted on Review just before a fix not yet
/// written, which would make it read "statins" twice, wins as well: the
/// next run's end puts the fix to rule 5 with the text Review left, and
/// drops it rather than write "statins statins daily".
#[test]
fn an_unwritten_fix_that_now_reads_twice_beside_a_review_accept_is_dropped() {
    let fixture = Fixture::new(
        "unwritten-accept-beside",
        &["start tapir stat ins daelly today"],
        &["amlodipine"],
    );
    learn(&fixture, "tapir", "statins");
    run_to_its_end(&fixture);
    learn(&fixture, STATIN.0, STATIN_TEXT);
    run_stopped_before_placing(&fixture, Fake::saying_yes([(STATIN.0, STATIN_TEXT)]));
    assert_eq!(
        outcome_of(&fixture, STATIN.0, STATIN_TEXT),
        Outcome::Applied(None)
    );
    on_review(&fixture, "tapir", "statins", OnReview::Accept);
    run_to_its_end(&fixture);
    assert_eq!(fixture.shown(), ["start statins stat ins daelly today"]);
    assert_eq!(
        outcome_of(&fixture, STATIN.0, STATIN_TEXT),
        Outcome::Dropped(Dropped::ReadsTwice)
    );
}

/// With no Review write between them, a stopped run's fix and the next
/// run's end agree: nothing is dropped, and the fix is written.
#[test]
fn an_unwritten_fix_nobody_touched_is_written() {
    let fixture = unwritten_fix_on_rejected_words("unwritten-untouched");
    run_to_its_end(&fixture);
    assert_eq!(fixture.shown(), ["take amlodipinum daily"]);
    assert!(matches!(
        outcome_of(&fixture, "amylo diping", "amlodipinum"),
        Outcome::Applied(Some(_))
    ));
}

/// A card answered "keep as heard" writes no change, but it is the user's
/// word on those words: a fix not yet written on them is overruled, and
/// the text keeps the words heard.
#[test]
fn a_reviewed_proposal_on_an_unwritten_fixs_words_overrules_it() {
    let fixture = unwritten_fix_on_rejected_words("unwritten-kept");
    let lines = fixture
        .db
        .with(|db| db.revision(SESSION, RevisionNumber::FINAL))
        .unwrap();
    let mut proposals = fixture.proposals();
    let fix = proposals[1].id;
    // As a card answered "keep as heard" stores it: a review, no change.
    proposals[0].review = Some(Reviewed::Rejected);
    let settled = settle::settle(&lines, &proposals);
    assert_eq!(settled.dropped, [(fix, Dropped::Overruled)]);
    assert_eq!(settled.in_place, []);
    // Without the review, nothing touched it: it stays in place.
    proposals[0].review = None;
    let settled = settle::settle(&lines, &proposals);
    assert_eq!(settled.dropped, []);
    assert_eq!(settled.in_place.len(), 1, "{settled:?}");
}

/// Rule 5 reads across a chunk's edge, so a Review write in the next chunk
/// moves the text a fix not yet written reads: "type 2 diabetes" accepted
/// at the start of the next chunk makes the fix "type" at the end of this
/// one read twice, and the run's end drops it.
#[test]
fn a_review_accept_in_the_next_chunk_drops_a_fix_that_now_reads_twice() {
    let fixture = Fixture::new(
        "unwritten-next-chunk",
        &["she has tyype", "two diabetes daily"],
        &["amlodipine"],
    );
    learn(&fixture, "two diabetes", "type 2 diabetes");
    run_to_its_end(&fixture);
    assert_eq!(
        outcome_of(&fixture, "two diabetes", "type 2 diabetes"),
        Outcome::Rejected
    );
    learn(&fixture, "tyype", "type");
    run_stopped_before_placing(&fixture, Fake::saying_yes([("tyype", "type")]));
    assert_eq!(
        outcome_of(&fixture, "tyype", "type"),
        Outcome::Applied(None)
    );
    on_review(
        &fixture,
        "two diabetes",
        "type 2 diabetes",
        OnReview::Accept,
    );
    run_to_its_end(&fixture);
    assert_eq!(fixture.shown(), ["she has tyype", "type 2 diabetes daily"]);
    assert_eq!(
        outcome_of(&fixture, "tyype", "type"),
        Outcome::Dropped(Dropped::ReadsTwice)
    );
}

/// A fix on words that end as a plural writes the term's plural (#393),
/// whole-word or split, and keeps the punctuation after it. The question
/// asks about the text a yes writes, and the proposal keeps the term as
/// the pack lists it.
#[test]
fn a_fix_on_a_plural_writes_the_terms_plural() {
    let fixture = Fixture::new(
        "plural",
        &["you saw the priopulids, near the angia sperms today"],
        &["priapulid", "angiosperm"],
    );
    // A yes to either form, so only the written form is under test.
    let fake = Fake::saying_yes([
        ("priopulids", "priapulid"),
        ("priopulids", "priapulids"),
        ("angia sperms", "angiosperm"),
        ("angia sperms", "angiosperms"),
    ]);
    let mut clean_up = fixture.clean_up(Gives::Fake(fake));
    assert_eq!(run(&mut clean_up, &fixture), JobEnd::Done);
    assert_eq!(
        fixture.shown(),
        ["you saw the priapulids, near the angiosperms today"]
    );
    let mut terms: Vec<String> = fixture
        .proposals()
        .into_iter()
        .filter(|p| matches!(p.outcome, Outcome::Applied(Some(_))))
        .map(|p| p.proposed.term)
        .collect();
    terms.sort();
    assert_eq!(terms, ["angiosperm", "priapulid"]);
}

/// What a clean-up of `chunk`, with `term` in the session's pack, leaves
/// it as after a yes to `yes` alone (the heard words, and the text it was
/// asked about putting there).
fn text_after(name: &str, chunk: &str, term: &str, yes: (&str, &str)) -> String {
    let fixture = Fixture::new(name, &[chunk], &[term]);
    run_saying_yes(&fixture, yes.0, yes.1);
    fixture.shown().remove(0)
}

/// Words that aren't a plural, a possessive among them, and a term that's
/// plural already or whose plural is irregular, put the term in as it's
/// listed.
#[test]
fn a_fix_on_other_words_writes_the_term_as_listed() {
    let cases = [
        ("one priopulid here", "priopulid", "priapulid"),
        ("a priopulid\u{2019}s here", "priopulid", "priapulid"),
        ("both cryterions here", "cryterions", "criterion"),
        ("two tectites here", "tectites", "tektites"),
    ];
    let texts = cases
        .map(|(chunk, heard, term)| text_after("plural-as-listed", chunk, term, (heard, term)));
    assert_eq!(
        texts,
        [
            "one priapulid here",
            "a priapulid\u{2019}s here",
            "both criterion here",
            "two tektites here",
        ]
    );
}

/// A plural that changes the term's last letter is asked about, passes the
/// gate and is written.
#[test]
fn a_plural_in_ies_passes_the_gate() {
    let text = text_after(
        "plural-ies",
        "two filogenies here",
        "phylogeny",
        ("filogenies", "phylogenies"),
    );
    assert_eq!(text, "two phylogenies here");
}

/// The hotword diff's boosted words take the plural too when they end in
/// the listed term, keeping the words and punctuation around it; boosted
/// words that end in another word are written as the pass heard them.
#[test]
fn a_hotword_offer_on_a_plural_writes_the_terms_plural() {
    let english = English::new().unwrap();
    let offered_by = |word: &str, heard: &str, boosted: &str| {
        boosted_text(&english, heard, boosted, ("ankle splint", word))
    };
    let offered = |heard: &str, boosted: &str| offered_by("ankle", heard, boosted);
    assert_eq!(offered("uncle splints,", "ankle splint,"), "ankle splints,");
    assert_eq!(offered("uncle splint,", "ankle splint,"), "ankle splint,");
    assert_eq!(
        offered("uncle splints", "ankle splint now"),
        "ankle splint now"
    );
    assert_eq!(offered("uncle splints", "rankle splint"), "rankle splint");
    assert_eq!(offered("uncle splints", "splint"), "splint");
    assert_eq!(
        offered("bad uncle splints", "bad Ankle Splint"),
        "bad Ankle Splints"
    );
    // One word of the term takes the plural only if it's the last.
    assert_eq!(offered_by("splint", "splents", "Splint."), "Splints.");
    assert_eq!(offered_by("ankle", "uncles", "ankle"), "ankle");
}

/// A hotword offer on a plural is asked, gated and written in the plural.
#[test]
fn a_hotword_fix_on_a_plural_is_written_in_the_plural() {
    let fixture = Fixture::new("plural-hotword", &["start the stns"], &["statin"]);
    fixture.boosted(&[Some("start the Statin")]);
    let fake = Fake::saying_yes([("stns", "Statins")]);
    let mut clean_up = fixture.clean_up(Gives::Fake(fake));
    assert_eq!(run(&mut clean_up, &fixture), JobEnd::Done);
    assert_eq!(fixture.shown(), ["start the Statins"]);
}

/// A word only the user's pair gives is written as the pair has it when
/// those words come again, though they end as a plural; a pack's term they
/// accepted takes its plural.
#[test]
fn a_learned_word_is_written_as_typed() {
    let fixture = Fixture::new(
        "plural-learned",
        &["the ankel fractchurs and the priopulids"],
        &["priapulid"],
    );
    learn(&fixture, "ankel fractchurs", "ankle fracture");
    learn(&fixture, "priopulids", "priapulid");
    let fake = Fake::saying_yes([
        ("ankel fractchurs", "ankle fracture"),
        ("priopulids", "priapulids"),
    ]);
    let mut clean_up = fixture.clean_up(Gives::Fake(fake));
    assert_eq!(run(&mut clean_up, &fixture), JobEnd::Done);
    assert_eq!(fixture.shown(), ["the ankle fracture and the priapulids"]);
}

/// The rule each of `fixture`'s proposals was refused by, with its heard
/// words and outcome; none for one the gate let through or never saw.
fn refusals(fixture: &Fixture) -> Vec<(String, Option<Refusal>, Outcome)> {
    fixture
        .proposals()
        .into_iter()
        .map(|p| {
            let rule = match p.decided {
                Decided::Refused { rule, .. } => Some(rule),
                _ => None,
            };
            (p.proposed.heard, rule, p.outcome)
        })
        .collect()
}

/// Acceptance (#396): a yes to a scored candidate whose heard words are all
/// known changes nothing and is a card, stored with that as its reason.
#[test]
fn a_yes_on_known_words_is_a_card() {
    let fixture = Fixture::new("known-scored", &["use the nailer twice"], &["inhaler"]);
    run_saying_yes(&fixture, "nailer", "inhaler");
    assert_eq!(fixture.shown(), ["use the nailer twice"]);
    assert_eq!(
        refusals(&fixture),
        [(
            "nailer".to_owned(),
            Some(Refusal::KnownWords),
            Outcome::Card
        )]
    );
}

/// Acceptance (#396): so is a yes to the hotword diff's offer on words that
/// are all known.
#[test]
fn a_hotword_yes_on_known_words_is_a_card() {
    let fixture = Fixture::new("known-hotword", &[STATINS], &["statins"]);
    fixture.boosted(&[Some("start the Statins")]);
    run_saying_yes(&fixture, "stat ins", "Statins");
    assert_eq!(fixture.shown(), [STATINS]);
    assert_eq!(
        refusals(&fixture),
        [(
            "stat ins".to_owned(),
            Some(Refusal::KnownWords),
            Outcome::Card
        )]
    );
}

/// Acceptance (#396): one nearly unknown word among the heard ones is
/// enough for a yes to be applied, as before.
#[test]
fn a_yes_with_one_unknown_word_is_applied() {
    let fixture = Fixture::new(
        "known-mixed",
        &["start amylo dipping daily"],
        &["amlodipine"],
    );
    let english = English::new().unwrap();
    assert_eq!(heard_words(&english, "dipping"), HeardWords::AllKnown);
    run_saying_yes(&fixture, "amylo dipping", "amlodipine");
    assert_eq!(fixture.shown(), ["start amlodipine daily"]);
}

/// Acceptance (#396): a yes to a listed mishearing is applied though its
/// words are all known: a pair the user taught, or an alias in the pack.
#[test]
fn a_yes_on_a_listed_mishearing_of_known_words_is_applied() {
    let taught = Fixture::new("known-taught", &["use the nailer twice"], &["inhaler"]);
    learn(&taught, "nailer", "inhaler");
    let listed = Fixture::new(
        "known-alias",
        &["use the nailer twice"],
        &["inhaler\tnailer"],
    );
    for fixture in [taught, listed] {
        run_saying_yes(&fixture, "nailer", "inhaler");
        assert_eq!(
            fixture.proposals()[0].proposed.found,
            nota_store::Found::Alias
        );
        assert_eq!(fixture.shown(), ["use the inhaler twice"]);
    }
}

/// A learned term matched by its sound on other words than the pair's is a
/// scored candidate like any other, so known words stop it.
#[test]
fn a_learned_term_scored_on_other_known_words_is_a_card() {
    let fixture = Fixture::new("known-learned", &["use the nailer twice"], &["amlodipine"]);
    learn(&fixture, "in hailer", "inhaler");
    run_saying_yes(&fixture, "nailer", "inhaler");
    assert_eq!(fixture.proposals()[0].proposed.origin, Origin::Learned);
    assert_eq!(fixture.shown(), ["use the nailer twice"]);
    assert_eq!(
        refusals(&fixture),
        [(
            "nailer".to_owned(),
            Some(Refusal::KnownWords),
            Outcome::Card
        )]
    );
}

/// The lookup's yes and the hotword diff's on overlapping known words ask
/// about one place: with room for two cards, the likelier is a card and the
/// other isn't.
#[test]
fn two_yeses_on_the_same_known_words_make_one_card() {
    // 6.5 minutes: room for two.
    let mut chunks = vec!["check the samples now"];
    chunks.extend(["the end"; 12]);
    let fixture = Fixture::new("known-overlap", &chunks, &["sampler"]);
    fixture.boosted(&[Some("check the sampler now")]);
    let fake = Fake::with_probabilities([
        ("samples now", "sampler", Some(0.8)),
        ("samples", "samplers", Some(0.9)),
    ]);
    let mut clean_up = fixture.clean_up(Gives::Fake(fake));
    assert_eq!(run(&mut clean_up, &fixture), JobEnd::Done);
    let known = Some(Refusal::KnownWords);
    assert_eq!(
        refusals(&fixture),
        [
            ("samples now".to_owned(), known, Outcome::OverCap),
            ("samples".to_owned(), known, Outcome::Card),
        ]
    );
}

/// Acceptance (#396): cards for known words share the cap with the rest: a
/// session with room for one shows the first of two equal yeses and stores
/// the other as over it, its reason kept.
#[test]
fn cards_for_known_words_keep_to_the_cap() {
    let fixture = Fixture::new(
        "known-cap",
        &["use the nailer twice", "the nailer again"],
        &["inhaler"],
    );
    run_saying_yes(&fixture, "nailer", "inhaler");
    let known = Some(Refusal::KnownWords);
    assert_eq!(
        refusals(&fixture),
        [
            ("nailer".to_owned(), known, Outcome::Card),
            ("nailer".to_owned(), known, Outcome::OverCap),
        ]
    );
}

/// Runs clean-up on `fixture` with a decider that says yes to `term` for
/// `heard`, with the probability `yes`.
fn run_saying_yes_at(fixture: &Fixture, heard: &str, term: &str, yes: Option<f64>) {
    let fake = Fake::with_probabilities([(heard, term, yes)]);
    let mut clean_up = fixture.clean_up(Gives::Fake(fake));
    assert_eq!(run(&mut clean_up, fixture), JobEnd::Done);
}

/// Acceptance (#412): a yes to a scored candidate below the bar changes
/// nothing and is a card, stored with that as its reason and with the
/// probability it was given.
#[test]
fn an_unsure_yes_is_a_card() {
    let fixture = Fixture::new("unsure-scored", &[AMLODIPINE], &["amlodipine"]);
    run_saying_yes_at(&fixture, "amylo diping", "amlodipine", Some(0.849));
    assert_eq!(fixture.shown(), [AMLODIPINE]);
    let unsure = Some(Refusal::UnsureYes);
    assert_eq!(
        refusals(&fixture),
        [("amylo diping".to_owned(), unsure, Outcome::Card)]
    );
    let Decided::Refused { yes, .. } = fixture.proposals()[0].decided else {
        panic!("{:?}", fixture.proposals());
    };
    assert_eq!(yes, nota_core::decide::Probability::new(0.849));
}

/// Acceptance (#412): so is an unsure yes to the hotword diff's offer.
#[test]
fn an_unsure_hotword_yes_is_a_card() {
    let fixture = Fixture::new("unsure-hotword", &["start the stns"], &["statin"]);
    fixture.boosted(&[Some("start the Statin")]);
    run_saying_yes_at(&fixture, "stns", "Statins", Some(0.849));
    assert_eq!(fixture.shown(), ["start the stns"]);
    let unsure = Some(Refusal::UnsureYes);
    assert_eq!(
        refusals(&fixture),
        [("stns".to_owned(), unsure, Outcome::Card)]
    );
}

/// Acceptance (#412): a yes at the bar is applied, and so is one with no
/// probability (the CLI deciders give none).
#[test]
fn a_yes_at_the_bar_or_with_no_probability_is_applied() {
    for (name, yes) in [("bar-at", Some(0.85)), ("bar-none", None)] {
        let fixture = Fixture::new(name, &[AMLODIPINE], &["amlodipine"]);
        run_saying_yes_at(&fixture, "amylo diping", "amlodipine", yes);
        assert_eq!(fixture.shown(), ["start amlodipine daily"], "{yes:?}");
    }
}

/// Acceptance (#412): a listed mishearing isn't held to the bar: a pair the
/// user taught, or an alias in the pack.
#[test]
fn an_unsure_yes_on_a_listed_mishearing_is_applied() {
    let taught = Fixture::new("unsure-taught", &[AMLODIPINE], &["amlodipine"]);
    learn(&taught, "amylo diping", "amlodipine");
    let listed = Fixture::new("unsure-alias", &[AMLODIPINE], &["amlodipine\tamylo diping"]);
    for fixture in [taught, listed] {
        run_saying_yes_at(&fixture, "amylo diping", "amlodipine", Some(0.5));
        assert_eq!(
            fixture.proposals()[0].proposed.found,
            nota_store::Found::Alias
        );
        assert_eq!(fixture.shown(), ["start amlodipine daily"]);
    }
}

/// A learned term matched by its sound on other words than the pair's is a
/// scored candidate like any other, so an unsure yes on it is a card.
#[test]
fn an_unsure_yes_on_a_learned_term_scored_elsewhere_is_a_card() {
    let fixture = Fixture::new("unsure-learned", &[AMLODIPINE], &["semaglutide"]);
    learn(&fixture, "am lodi pin", "amlodipine");
    run_saying_yes_at(&fixture, "amylo diping", "amlodipine", Some(0.8));
    assert_eq!(fixture.proposals()[0].proposed.origin, Origin::Learned);
    let unsure = Some(Refusal::UnsureYes);
    assert_eq!(
        refusals(&fixture),
        [("amylo diping".to_owned(), unsure, Outcome::Card)]
    );
}

/// Acceptance (#412): cards for unsure yeses share the cap with the rest,
/// the likeliest first: a session with room for one shows the later, surer
/// yes and stores the other as over it, its reason kept.
#[test]
fn cards_for_unsure_yeses_keep_to_the_cap() {
    let fixture = Fixture::new(
        "unsure-cap",
        &[AMLODIPINE, "the semaglotide dose"],
        &["amlodipine", "semaglutide"],
    );
    let fake = Fake::with_probabilities([
        ("amylo diping", "amlodipine", Some(0.6)),
        ("semaglotide", "semaglutide", Some(0.8)),
    ]);
    let mut clean_up = fixture.clean_up(Gives::Fake(fake));
    assert_eq!(run(&mut clean_up, &fixture), JobEnd::Done);
    let unsure = Some(Refusal::UnsureYes);
    assert_eq!(
        refusals(&fixture),
        [
            ("amylo diping".to_owned(), unsure, Outcome::OverCap),
            ("semaglotide".to_owned(), unsure, Outcome::Card),
        ]
    );
}
