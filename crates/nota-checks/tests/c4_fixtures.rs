//! C4 against the research bench: the term lookup offers the candidates the
//! bench's `lookup.py` `find()` offered.
//!
//! The committed fixture (`fixtures/c4_invented.json`) holds invented chunks
//! and the candidates `find()` offers in each, at full precision; its terms
//! are sorted, so the bench's tie-break (the term listed first) is nota's
//! (the term that sorts first). The bench's own 60 chunks are workshop text
//! and stay in the local bench; their test is ignored here and run by
//! `scripts/bench-fixtures.sh`. The committed file is written by the bench's
//! `fixtures/c4_invented.py`, the local one by `fixtures/export.py`.

// Test code throughout: clippy allows unwraps and panics in it.
#![cfg(test)]

use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use nota_checks::{
    English, HeardWords, Lookup, Matched, Offered, Proposal, Term, Yes, gate, repeats_after,
    repeats_before,
};
use serde_json::Value;

/// English's rules, unpacked once per test process.
static ENGLISH: LazyLock<English> = LazyLock::new(|| English::new().unwrap());

/// One candidate: its window, its term and its score.
type Found = (String, String, f64);

/// The fixture at `path`, parsed.
fn read(path: &Path) -> Value {
    let text = std::fs::read_to_string(path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    serde_json::from_str(&text).expect("fixture is JSON")
}

/// `name` as an English term with no aliases.
fn term(name: &str) -> Term {
    Term {
        term: name.to_owned(),
        aliases: Vec::new(),
        language: "en".to_owned(),
    }
}

/// The candidates a fixture chunk lists.
fn listed(chunk: &Value) -> Vec<Found> {
    chunk["candidates"]
        .as_array()
        .expect("a candidate list")
        .iter()
        .map(|c| {
            (
                c["window"].as_str().expect("a window").to_owned(),
                c["term"].as_str().expect("a term").to_owned(),
                c["score"].as_f64().expect("a score"),
            )
        })
        .collect()
}

/// The candidates `lookup` finds in `text`, as the fixture lists them.
fn found(lookup: &Lookup<'_>, text: &str) -> Vec<Found> {
    lookup
        .find(text, &|_, _| true)
        .iter()
        .map(|c| {
            let Matched::Scored(score) = c.matched() else {
                panic!("{c:?}: no term has aliases")
            };
            (c.window().to_owned(), c.term().to_owned(), score.total)
        })
        .collect()
}

/// Whether `got` is `want`, in order, each score within `tolerance`.
fn same(got: &[Found], want: &[Found], tolerance: f64) -> bool {
    got.len() == want.len()
        && got
            .iter()
            .zip(want)
            .all(|(g, w)| g.0 == w.0 && g.1 == w.1 && (g.2 - w.2).abs() <= tolerance)
}

/// Where `window`, words joined by one space, is in `text`: the bytes from
/// its first word's start to its last word's end. With `at`, the window's
/// first word's index, as the invented fixture records it, it's there;
/// without, its first occurrence (the bench's export records no place). Words are the lookup's, runs of
/// ASCII letters, digits, apostrophes and hyphens.
fn window_place(text: &str, window: &str, at: Option<usize>) -> Option<Range<usize>> {
    let in_word = |c: char| c.is_ascii_alphanumeric() || c == '\'' || c == '-';
    let mut words: Vec<(Range<usize>, &str)> = Vec::new();
    let mut start = None;
    for (i, c) in text.char_indices().chain([(text.len(), ' ')]) {
        match (start, in_word(c)) {
            (None, true) => start = Some(i),
            (Some(s), false) => {
                words.push((s..i, &text[s..i]));
                start = None;
            }
            _ => {}
        }
    }
    let n = window.split(' ').count();
    words
        .windows(n)
        .enumerate()
        .filter(|&(i, _)| at.is_none_or(|at| at == i))
        .find_map(|(_, run)| {
            let joined: Vec<&str> = run.iter().map(|&(_, w)| w).collect();
            (joined.join(" ") == window).then(|| run[0].0.start..run[n - 1].0.end)
        })
}

/// Each candidate's first word's index, as a fixture chunk lists it, if
/// the fixture records one.
fn starts(chunk: &Value) -> Vec<Option<usize>> {
    chunk["candidates"]
        .as_array()
        .expect("a candidate list")
        .iter()
        .map(|c| c["start"].as_u64().and_then(|s| usize::try_from(s).ok()))
        .collect()
}

/// Bench candidates nota doesn't offer because their window is part of a
/// term heard right, by window and term: "sglt2" of "sglt2 inhibitor", for
/// "gliclazide".
const IN_A_TERM: &[(&str, &str)] = &[("sglt2", "gliclazide")];

/// Candidates nota offers that the bench didn't, by window and term, in
/// chunks where it leaves one out as already there: "eu ace inhibitor" no
/// longer takes the "eu" of "cop eu", and "lack insulin glargine" no longer
/// takes one of the chunk's six places.
const FREED: &[(&str, &str)] = &[("cop eu", "copd"), ("ranolol", "atenolol")];

/// Whether `want` lists `found`'s window and term.
fn in_bench(want: &[Found], found: &Found) -> bool {
    want.iter().any(|w| w.0 == found.0 && w.1 == found.1)
}

/// Whether a window and term are in `list`.
fn in_list(list: &[(&str, &str)], found: &Found) -> bool {
    list.contains(&(found.0.as_str(), found.1.as_str()))
}

/// Whether `window` holds `term` already, for the fixtures' terms: its
/// words among others, or with the last one's "s" ("NSAIDs").
fn already_there(window: &str, term: &str) -> bool {
    let words = |s: &str| {
        let lower = s.to_ascii_lowercase();
        let words: Vec<&str> = lower
            .split(|c: char| !c.is_ascii_alphanumeric())
            .filter(|w| !w.is_empty())
            .collect();
        format!(" {} ", words.join(" "))
    };
    let (window, term) = (words(window), words(term));
    (window != term && window.contains(&term)) || window.contains(&format!("{}s ", term.trim_end()))
}

/// How many candidates [`as_nota_offers`] left out, by why.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
struct LeftOut {
    /// Terms that repeat the words just before their window.
    before: usize,
    /// Terms that repeat the words just after it, and not those before.
    after: usize,
    /// Terms the window holds already, or that would replace part of one
    /// heard right ([`IN_A_TERM`]).
    there: usize,
}

/// `want`, the bench's candidates for `text`, without those nota passes
/// over deliberately: a term that starts with the words just before its
/// window and goes on past them ("beta blocker" for "blocker" after
/// "beta"), or ends with the words just after it and has words of its own
/// before them ("chronic kidney disease" for "chronic kidney" before
/// "disease"), which a yes would make read twice; and a term its window
/// holds already ("a heart failure"), which a yes would make lose a word or
/// a plural (the spec, C4, "Ported"). The bench offered them; the counts
/// left out are returned too.
/// `at` gives each candidate's first word's index, where the fixture
/// records it.
fn as_nota_offers(text: &str, want: Vec<Found>, at: &[Option<usize>]) -> (Vec<Found>, LeftOut) {
    let mut left_out = LeftOut::default();
    let kept: Vec<Found> = want
        .into_iter()
        .zip(at.iter().copied().chain(std::iter::repeat(None)))
        .filter(|((window, term, _), at)| {
            let place = window_place(text, window, *at)
                .unwrap_or_else(|| panic!("{window:?} isn't in {text:?} at {at:?}"));
            if repeats_before(&text[..place.start], term) {
                left_out.before += 1;
                false
            } else if repeats_after(&text[place.end..], term) {
                left_out.after += 1;
                false
            } else if already_there(window, term)
                || IN_A_TERM.contains(&(window.as_str(), term.as_str()))
            {
                left_out.there += 1;
                false
            } else {
                true
            }
        })
        .map(|(found, _)| found)
        .collect();
    (kept, left_out)
}

/// Every invented chunk gets the bench's candidates, in its order, with its
/// scores to the last bits, but for those that repeat the words beside
/// their window or are there already, and the ones [`FREED`] by those.
#[test]
fn every_invented_chunk_gets_the_bench_candidates() {
    let fixture =
        read(&Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/c4_invented.json"));
    let terms: Vec<Term> = fixture["terms"]
        .as_array()
        .expect("a term list")
        .iter()
        .map(|t| term(t.as_str().expect("a term")))
        .collect();
    let lookup = Lookup::new(&*ENGLISH, &terms);
    let chunks = fixture["chunks"].as_array().expect("a chunk list");
    let mut wrong = Vec::new();
    let mut full = 0;
    let mut repeats = LeftOut::default();
    let mut freed = 0;
    for chunk in chunks {
        let text = chunk["text"].as_str().expect("a text");
        full += usize::from(listed(chunk).len() == nota_checks::MAX_CANDIDATES);
        let (want, left_out) = as_nota_offers(text, listed(chunk), &starts(chunk));
        repeats.before += left_out.before;
        repeats.after += left_out.after;
        repeats.there += left_out.there;
        let mut got = found(&lookup, text);
        let all = got.len();
        // Only in a chunk that leaves one out, and never one the bench has.
        got.retain(|g| left_out.there == 0 || !in_list(FREED, g) || in_bench(&want, g));
        freed += all - got.len();
        if !same(&got, &want, 1e-12) {
            wrong.push(format!("{text:?}\n  got   {got:?}\n  bench {want:?}"));
        }
    }
    // The fixture reaches the cap of 6 in 22 of its 250 chunks; a fixture
    // that never reached it couldn't show the cap holds.
    let count = chunks.len();
    assert!(count >= 250 && full >= 20, "{count} chunks, {full} full"); // check-bound
    // The bench offered 9 terms that repeat the words before their window
    // ("beta blocker" for "blocker" after "beta"), and 4 that repeat the
    // words after it ("chronic kidney disease" for "chronic kidney" before
    // "disease"); a fixture with none on a side couldn't show they're
    // passed over.
    assert_eq!((repeats.before, repeats.after), (9, 4), "{repeats:?}"); // check-bound
    // And 44 whose term the window holds already, or that are part of one
    // heard right, which free two others.
    assert_eq!((repeats.there, freed), (44, FREED.len())); // check-bound
    assert_eq!(wrong, Vec::<String>::new());
}

/// The local bench fixtures' folder: `NOTA_BENCH_FIXTURES`, which
/// `scripts/bench-fixtures.sh` sets.
fn bench_fixtures() -> PathBuf {
    std::env::var_os("NOTA_BENCH_FIXTURES")
        .map(PathBuf::from)
        .expect(
            "NOTA_BENCH_FIXTURES names the exported bench fixtures; run scripts/bench-fixtures.sh",
        )
}

/// The bench chunks where nota offers another term, deliberately: excerpt,
/// chunk, the bench's term and nota's. Each is in the spec (C4, "Ported").
/// Two terms tie exactly when Double Metaphone drops the digit that tells
/// them apart; the bench kept the one listed first in its term file, and
/// nota keeps the one that sorts first, so the list's order doesn't matter.
const DIFFERENCES: &[(u64, u64, &str, &str)] = &[(1200, 6, "type 2 diabetes", "type 1 diabetes")];

/// `want` with the bench's term swapped for nota's where [`DIFFERENCES`]
/// lists the chunk at `at`.
fn with_differences(at: (u64, u64), mut want: Vec<Found>) -> Vec<Found> {
    for &(excerpt, chunk, bench, nota) in DIFFERENCES {
        if (excerpt, chunk) == at {
            for found in &mut want {
                if found.1 == bench {
                    nota.clone_into(&mut found.1);
                }
            }
        }
    }
    want
}

/// Every chunk of the bench gets the candidates the bench offered, but for
/// the differences the spec explains and those that repeat the words
/// beside their window or are there already.
#[test]
#[ignore = "needs the local bench fixtures"]
fn every_bench_chunk_gets_the_bench_candidates() {
    let fixture = read(&bench_fixtures().join("c4_lookup.json"));
    let terms: Vec<Term> = fixture["terms"]
        .as_array()
        .expect("a term list")
        .iter()
        .map(|t| term(t["term"].as_str().expect("a term")))
        .collect();
    let lookup = Lookup::new(&*ENGLISH, &terms);
    let chunks = fixture["chunks"].as_array().expect("a chunk list");
    let mut wrong = Vec::new();
    let mut offered = 0;
    let mut repeats = LeftOut::default();
    for chunk in chunks {
        let text = chunk["text"].as_str().expect("a text");
        let at = (
            chunk["excerpt"].as_u64().unwrap(),
            chunk["chunk"].as_u64().unwrap(),
        );
        let want = listed(chunk);
        offered += want.len();
        let (want, left_out) = as_nota_offers(text, with_differences(at, want), &starts(chunk));
        repeats.before += left_out.before;
        repeats.after += left_out.after;
        repeats.there += left_out.there;
        let got = found(&lookup, text);
        // The bench's scores are rounded to three places.
        if !same(&got, &want, 0.000_5 + 1e-9) {
            wrong.push(format!("{at:?}\n  got   {got:?}\n  bench {want:?}"));
        }
    }
    // The export holds 74 candidates in 60 chunks (laya/cands.json).
    let count = chunks.len();
    assert!(count == 60 && offered == 74, "{count} chunks, {offered}"); // check-bound
    // The T3 bench's one wrong fix: "type 2 diabetes" for "2 diabetes"
    // after "type" (excerpt 8400, chunk 16), and no term that repeats the
    // words after its window.
    assert_eq!((repeats.before, repeats.after), (1, 0), "{repeats:?}"); // check-bound
    // The terms its windows hold already ("only ankle swelling").
    assert_eq!(repeats.there, 5); // check-bound
    assert_eq!(wrong, Vec::<String>::new());
}

/// The chunk as clean-up revises it from `lookup`'s candidates in `text`,
/// with a yes to each: the window at its place, the term in its stead, and
/// the gate deciding.
fn revised_on_yes(lookup: &Lookup<'_>, text: &str) -> String {
    let found = lookup.find(text, &|_, _| true);
    let offered: Vec<Offered> = found
        .iter()
        .map(|c| Offered {
            window: c.window().to_owned(),
            term: c.term().to_owned(),
        })
        .collect();
    let yeses: Vec<Proposal> = found
        .iter()
        .map(|c| Proposal {
            heard: c.window().to_owned(),
            replacement: c.term().to_owned(),
            at: Some(c.span()),
            words: HeardWords::Suspect,
            yes: Yes::Sure,
        })
        .collect();
    gate(text, &offered, &yeses).text().to_owned()
}

/// The T3 bench's one wrong fix, on invented text: where the chunk already
/// reads "type 2 diabetes", a yes to every candidate leaves it as it was,
/// since "type 2 diabetes" isn't offered for "2 diabetes" after "type".
#[test]
fn type_2_diabetes_heard_right_is_not_made_to_read_type_twice() {
    let terms = [term("type 2 diabetes")];
    let lookup = Lookup::new(&*ENGLISH, &terms);
    let text = "She was told she has type 2 diabetes last year.";
    assert_eq!(revised_on_yes(&lookup, text), text);
}

/// The same term for words with another word before them is offered, and
/// applied on a yes.
#[test]
fn two_diabetes_is_still_fixed_on_a_yes() {
    let terms = [term("type 2 diabetes")];
    let lookup = Lookup::new(&*ENGLISH, &terms);
    assert_eq!(
        revised_on_yes(&lookup, "She was told she has two diabetes last year."),
        "She was told she has type 2 diabetes last year."
    );
}
